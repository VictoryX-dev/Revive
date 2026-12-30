//! Native plain-store replacement for the title's GPU batch-list 32-bit fill
//! loop (`REVIVE_BATCH_LIST_FILL`, on by default; `0` leaves the title's loop;
//! build 1.0.2.1 only).
//!
//! For each batch the GPU culls, the title writes one 32-bit value `N` times
//! (once per 64 instances) into a write-combined batch list in GPU memory.
//! Its compiler emitted a single 8-wide loop at `title+0x25D88CD` using
//! `vpmaskmovd [r14+rax*4], ymm2, ymm0` on every iteration — even when all 8
//! lanes are enabled. On AMD processors `vpmaskmovd` is microcoded (~42 uops)
//! and breaks write-combined bursts into GPU memory.
//!
//! The replacement loop fits directly inside the first 50 bytes of the
//! original 84-byte loop (`title+0x25D88CD..0x25D88FF`) with zero call or
//! trampoline overhead: it writes 8 lanes per iteration with plain `vmovdqu`
//! while at least 8 dwords remain, writes the `0..7` tail dwords with plain
//! `vmovd`, preserves every live register (`rcx`, `r14`, `ymm0`, `xmm6..15`),
//! and branches to the exact post-loop instruction at `title+0x25D8925`.
//!
//! Before writing anything, the retail build's BLAKE3 hash and all 157 bytes
//! of surrounding setup, loop body, and exit (`title+0x25D8888..0x25D8925`)
//! are verified byte-for-byte; any mismatch leaves the title's code untouched.
//!
//! Ported from `shadowdev002/EngineHook`
//! (`crates/enginehook-adapter/src/batch_list_fill`, GPL-3.0-or-later); see
//! `CREDITS.md`.

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SWITCH: &str = "REVIVE_BATCH_LIST_FILL";

/// Start of the setup block preceding the loop.
const SET_UP_RVA: usize = 0x025D_8888;
const SET_UP_BYTES: [u8; 58] = [
    0x44, 0x89, 0xE1, 0xC5, 0xFE, 0x6F, 0x7C, 0x24, 0x70, 0xC4, 0xE2, 0x7D, 0x22, 0x25, 0x66, 0xAF,
    0x96, 0x03, 0xC4, 0xE2, 0x7D, 0x22, 0x2D, 0x61, 0xAF, 0x96, 0x03, 0xC4, 0x41, 0x3D, 0x76, 0xC0,
    0x4C, 0x8D, 0x41, 0xFF, 0x48, 0x8D, 0x51, 0x07, 0xC4, 0xC1, 0xF9, 0x6E, 0xC0, 0x48, 0x83, 0xE2,
    0xF8, 0xC4, 0xE2, 0x7D, 0x59, 0xC8, 0xC5, 0xF9, 0x6E, 0xC0,
];

/// Final 11 bytes of setup (`xor eax, eax; vpbroadcastd ymm0, xmm0; vpxor ymm1, ymm1, ymm7`)
/// followed by the 50 whole-instruction bytes at `PATCH_RVA` replaced by [`plain_loop`].
const LOOP_SITE_RVA: usize = 0x025D_88C2;
const LOOP_SITE_BYTES: [u8; 61] = [
    0x31, 0xC0, 0xC4, 0xE2, 0x7D, 0x58, 0xC0, 0xC5, 0xF5, 0xEF, 0xCF, 0xC4, 0xE1, 0xF9, 0x6E, 0xD0,
    0xC4, 0xE2, 0x7D, 0x59, 0xD2, 0xC5, 0xED, 0xEB, 0xDC, 0xC5, 0xED, 0xEB, 0xD5, 0xC5, 0xED, 0xEF,
    0xD7, 0xC5, 0xE5, 0xEF, 0xDF, 0xC4, 0xE2, 0x6D, 0x37, 0xD1, 0xC4, 0xE2, 0x65, 0x37, 0xD9, 0xC5,
    0xE5, 0x6B, 0xD2, 0xC5, 0xBD, 0xEF, 0xD2, 0xC4, 0xE3, 0x7D, 0x39, 0xD3, 0x01,
];

/// Remainder of the original `vpmaskmovd` loop plus its `jmp +2; xor ecx, ecx` exit.
const LOOP_END_RVA: usize = 0x025D_88FF;
const LOOP_END_BYTES: [u8; 38] = [
    0xC5, 0xE9, 0x6B, 0xD3, 0xC5, 0xF9, 0x70, 0xD2, 0xD8, 0xC4, 0xE2, 0x7D, 0x33, 0xD2, 0xC5, 0xED,
    0x72, 0xF2, 0x1F, 0xC4, 0xC2, 0x6D, 0x8E, 0x04, 0x86, 0x48, 0x83, 0xC0, 0x08, 0x48, 0x39, 0xC2,
    0x75, 0xAC, 0xEB, 0x02, 0x31, 0xC9,
];

/// Original loop length (bytes) and the overwritten prefix length (whole instructions).
#[cfg(test)]
const LOOP_LEN: usize = 84;
const WRITTEN: usize = 50;
const PATCH_RVA: usize = LOOP_END_RVA - WRITTEN;
const AFTER_RVA: usize = LOOP_END_RVA + LOOP_END_BYTES.len();
const FILL: u8 = 0xCC;

/// Plain-store loop body at `PATCH_RVA` (`title+0x25D88CD`):
/// `ymm0` holds `[value; 8]`, `rcx` holds `N >= 1` (zero-extended), `r14` holds
/// the destination pointer, and `rax` is `0`. Writes 8 dwords per turn with
/// `vmovdqu`, then any remaining `0..7` dwords with `vmovd`, jumping directly
/// to `AFTER_RVA` (`title+0x25D8925`).
const PLAIN: [u8; 45] = [
    0x48, 0x89, 0xCA, // mov rdx, rcx
    0x48, 0x83, 0xE2, 0xF8, // and rdx, -8
    0x74, 0x0F, // je rest
    0xC4, 0xC1, 0x7E, 0x7F, 0x04, 0x86, // eight: vmovdqu [r14+rax*4], ymm0
    0x48, 0x83, 0xC0, 0x08, // add rax, 8
    0x48, 0x39, 0xD0, // cmp rax, rdx
    0x75, 0xF1, // jne eight
    0x48, 0x39, 0xC8, // rest: cmp rax, rcx
    0x74, 0x3B, // je after (PATCH_RVA + 29 + 0x3B == AFTER_RVA)
    0xC4, 0xC1, 0x79, 0x7E, 0x04, 0x86, // one: vmovd [r14+rax*4], xmm0
    0x48, 0xFF, 0xC0, // inc rax
    0x48, 0x39, 0xC8, // cmp rax, rcx
    0x75, 0xF2, // jne one
    0xEB, 0x2B, // jmp after (PATCH_RVA + 45 + 0x2B == AFTER_RVA)
];

/// Returns the 50-byte replacement written at `PATCH_RVA`.
pub(crate) fn plain_loop() -> [u8; WRITTEN] {
    let mut out = [FILL; WRITTEN];
    out[..PLAIN.len()].copy_from_slice(&PLAIN);
    out
}

/// Checks all three contiguous spans (`SET_UP_RVA..AFTER_RVA`, 157 bytes) in
/// `base..base + size`; returns `Some(rva)` on the first mismatch or bounds
/// failure without writing anything.
///
/// # Safety
/// `base..base + size` is readable mapped memory.
unsafe fn mismatch(base: usize, size: usize) -> Option<usize> {
    if base == 0 || base.checked_add(size).is_none() || AFTER_RVA > size {
        return Some(SET_UP_RVA);
    }
    for (rva, expected) in [
        (SET_UP_RVA, &SET_UP_BYTES[..]),
        (LOOP_SITE_RVA, &LOOP_SITE_BYTES[..]),
        (LOOP_END_RVA, &LOOP_END_BYTES[..]),
    ] {
        // SAFETY: `rva + expected.len() <= AFTER_RVA <= size` checked above.
        let found = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if let Some(off) = found.iter().zip(expected).position(|(a, b)| a != b) {
            return Some(rva + off);
        }
    }
    None
}

/// Verifies the image and writes [`plain_loop`] over `PATCH_RVA..LOOP_END_RVA`.
///
/// # Safety
/// `base..base + size` is the mapped title image and no title thread runs yet.
unsafe fn place_in(blake3_hex: &str, base: usize, size: usize) -> Result<(), String> {
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        return Err("unsupported build".to_owned());
    }
    // SAFETY: forwarded from caller.
    if let Some(at) = unsafe { mismatch(base, size) } {
        return Err(format!("unexpected bytes or bounds at title+{at:#x}"));
    }
    let old = &LOOP_SITE_BYTES[LOOP_SITE_BYTES.len() - WRITTEN..];
    // SAFETY: whole instructions verified above; no title thread runs yet.
    unsafe { vx_loader::patch(base + PATCH_RVA, old, &plain_loop()) }
        .map_err(|e| format!("patch at title+{PATCH_RVA:#x} failed: {e}"))
}

/// Installs the inline plain-store batch-list fill loop on retail build
/// 1.0.2.1 when `REVIVE_BATCH_LIST_FILL` is enabled (default on; `0`
/// disables). Never aborts: logs one line and leaves the title's code intact on
/// any mismatch or when switched off.
///
/// # Safety
/// `base..base + size` is the mapped title image and no title thread runs yet.
pub(crate) unsafe fn install(blake3_hex: &str, base: usize, size: usize) {
    if !vx_core::switch::on_unless_off(SWITCH) {
        tracing::info!("batch lists: keeping the title's masked-store fill ({SWITCH}=0)");
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        tracing::info!(
            "batch lists: not for this build (1.0.2.1 only), keeping the title's fill"
        );
        return;
    }
    // SAFETY: forwarded from caller.
    match unsafe { place_in(blake3_hex, base, size) } {
        Ok(()) => tracing::info!(
            "batch lists: GPU batch-list 32-bit fill uses plain AVX2 stores ({SWITCH}=0 disables)"
        ),
        Err(reason) => tracing::warn!(
            "batch lists: not placed, keeping the title's fill: {reason}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_title_span() -> Vec<u8> {
        let mut all = Vec::with_capacity(AFTER_RVA - SET_UP_RVA);
        all.extend_from_slice(&SET_UP_BYTES);
        all.extend_from_slice(&LOOP_SITE_BYTES);
        all.extend_from_slice(&LOOP_END_BYTES);
        all
    }

    #[test]
    fn site_spans_are_contiguous_match_site_hashes_and_decode_cleanly() {
        const {
            assert!(SET_UP_RVA + SET_UP_BYTES.len() == LOOP_SITE_RVA);
            assert!(LOOP_SITE_RVA + LOOP_SITE_BYTES.len() == LOOP_END_RVA);
            assert!(PATCH_RVA == 0x025D_88CD);
            assert!(AFTER_RVA == 0x025D_8925);
            assert!(PATCH_RVA + LOOP_LEN + 4 == AFTER_RVA);
        }
        assert_eq!(
            blake3::hash(&SET_UP_BYTES).to_hex().as_str(),
            "f2c71dcb34cbd1fb851fc3ce1b026d80c54602210e9fbeeaadc481f887b9e5f6"
        );
        assert_eq!(
            blake3::hash(&LOOP_SITE_BYTES).to_hex().as_str(),
            "fe0be636f9a8b7a39ba017b3b2c9e194c3932ec9ab24f50359a8d07cbe1170d4"
        );
        assert_eq!(
            blake3::hash(&LOOP_END_BYTES).to_hex().as_str(),
            "94659f44d4f7ecad6bf9e58866b2d9807f323b6aec32332c1a18d87e40633e9e"
        );

        let all = full_title_span();
        // Original loop ends in `jne -84` back to `PATCH_RVA`, followed by `jmp +2; xor ecx, ecx`.
        let loop_end_idx = PATCH_RVA - SET_UP_RVA + LOOP_LEN;
        assert_eq!(&all[loop_end_idx - 2..loop_end_idx], &[0x75, 0u8.wrapping_sub(LOOP_LEN as u8)]);
        assert_eq!(&all[loop_end_idx..], &[0xEB, 0x02, 0x31, 0xC9]);

        // Decode `PLAIN` with `iced_x86` and check every branch target.
        use iced_x86::{Decoder, DecoderOptions, Mnemonic};
        let mut dec = Decoder::with_ip(64, &PLAIN, PATCH_RVA as u64, DecoderOptions::NONE);
        let insns: Vec<_> = dec.iter().collect();
        assert!(insns.iter().all(|i| !i.is_invalid()));
        assert_eq!(insns.last().map(|i| i.next_ip()), Some((PATCH_RVA + PLAIN.len()) as u64));
        let mnemonics: Vec<_> = insns.iter().map(|i| i.mnemonic()).collect();
        assert_eq!(
            mnemonics,
            [
                Mnemonic::Mov,
                Mnemonic::And,
                Mnemonic::Je,
                Mnemonic::Vmovdqu,
                Mnemonic::Add,
                Mnemonic::Cmp,
                Mnemonic::Jne,
                Mnemonic::Cmp,
                Mnemonic::Je,
                Mnemonic::Vmovd,
                Mnemonic::Inc,
                Mnemonic::Cmp,
                Mnemonic::Jne,
                Mnemonic::Jmp,
            ]
        );
        // `je rest` -> `cmp rax, rcx` (instruction 7)
        assert_eq!(insns[2].near_branch_target(), insns[7].ip());
        // `jne eight` -> `vmovdqu` (instruction 3)
        assert_eq!(insns[6].near_branch_target(), insns[3].ip());
        // `je after` -> `AFTER_RVA`
        assert_eq!(insns[8].near_branch_target(), AFTER_RVA as u64);
        // `jne one` -> `vmovd` (instruction 9)
        assert_eq!(insns[12].near_branch_target(), insns[9].ip());
        // `jmp after` -> `AFTER_RVA`
        assert_eq!(insns[13].near_branch_target(), AFTER_RVA as u64);
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    mod live {
        use std::ffi::c_void;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READWRITE,
            PAGE_WRITECOMBINE, VirtualAlloc, VirtualFree,
        };

        use super::*;

        struct Pages {
            base: usize,
            len: usize,
        }

        impl Pages {
            fn new(len: usize, protection: u32) -> Self {
                // SAFETY: fresh private allocation.
                let base =
                    unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, protection) }
                        as usize;
                assert_ne!(base, 0);
                Self { base, len }
            }

            fn put(&self, at: usize, bytes: &[u8]) {
                assert!(at + bytes.len() <= self.len);
                // SAFETY: within `base..base + len`.
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), (self.base + at) as *mut u8, bytes.len());
                }
            }

            fn bytes(&self) -> &[u8] {
                // SAFETY: committed allocation `base..base + len`.
                unsafe { std::slice::from_raw_parts(self.base as *const u8, self.len) }
            }
        }

        impl Drop for Pages {
            fn drop(&mut self) {
                // SAFETY: allocated in `Pages::new`.
                unsafe { VirtualFree(self.base as *mut c_void, 0, MEM_RELEASE) };
            }
        }

        fn code_page(bytes: &[u8]) -> Pages {
            let page = Pages::new(0x1000, PAGE_EXECUTE_READWRITE);
            page.put(0, bytes);
            page.put(bytes.len(), &[0xC3]); // ret at `AFTER_RVA`
            page
        }

        fn both_loops() -> (Pages, Pages) {
            let old = full_title_span().split_off(PATCH_RVA - SET_UP_RVA);
            let mut new = old.clone();
            new[..WRITTEN].copy_from_slice(&plain_loop());
            (code_page(&old), code_page(&new))
        }

        /// Executes a loop page with the exact registers the title's setup
        /// establishes before `PATCH_RVA`, returning `(rcx, r14, xmm6_low)`.
        #[inline(never)]
        fn run_loop(code: &Pages, to: usize, n: u32, value: u32) -> (u64, usize, u64) {
            let last = u64::from(n).wrapping_sub(1) ^ (1 << 63);
            let (sign, last) = ([1u64 << 63; 4], [last; 4]);
            let (low, high, ones, values) =
                ([0u64, 1, 2, 3], [4u64, 5, 6, 7], [u64::MAX; 4], [value; 8]);
            let mark = 0x0123_4567_89AB_CDEFu64;
            let (rcx, r14, live): (u64, usize, u64);
            // SAFETY: leaf loop ending in `ret`, given all expected registers.
            unsafe {
                std::arch::asm!(
                    "vmovdqu ymm0, [{values}]",
                    "vmovdqu ymm1, [{last}]",
                    "vmovdqu ymm4, [{low}]",
                    "vmovdqu ymm5, [{high}]",
                    "vmovdqu ymm7, [{sign}]",
                    "vmovdqu ymm8, [{ones}]",
                    "vmovq xmm6, {mark}",
                    "call {code}",
                    "vmovq {live}, xmm6",
                    "vzeroupper",
                    values = in(reg) values.as_ptr(),
                    last = in(reg) last.as_ptr(),
                    low = in(reg) low.as_ptr(),
                    high = in(reg) high.as_ptr(),
                    sign = in(reg) sign.as_ptr(),
                    ones = in(reg) ones.as_ptr(),
                    mark = in(reg) mark,
                    code = in(reg) code.base,
                    live = lateout(reg) live,
                    inout("rcx") u64::from(n) => rcx,
                    inout("r14") to => r14,
                    inout("rax") 0u64 => _,
                    inout("rdx") (u64::from(n) + 7) & !7 => _,
                    out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _,
                    out("xmm4") _, out("xmm5") _, out("xmm6") _, out("xmm7") _, out("xmm8") _,
                );
            }
            (rcx, r14, live)
        }

        #[test]
        fn plain_loop_matches_title_loop_across_counts_and_alignments() {
            if !std::arch::is_x86_feature_detected!("avx2") {
                return;
            }
            const GUARD: u32 = 0xA5A5_5A5A;
            let (old, new) = both_loops();
            let counts =
                (1..=300u32).chain([1000, 1023, 1024, 1025, 4095, 4096, 4097, 65_535, 65_543]);
            for n in counts {
                for shift in [0usize, 4, 8, 12, 20, 28, 60, 1, 7] {
                    let value = 0x8000_0001 ^ n.wrapping_mul(0x9E37_79B9);
                    let filled = |code: &Pages| {
                        let mut words = vec![GUARD; n as usize + 64];
                        let to = words.as_mut_ptr() as usize + 64 + shift;
                        assert_eq!(
                            run_loop(code, to, n, value),
                            (u64::from(n), to, 0x0123_4567_89AB_CDEF),
                            "n={n} shift={shift}"
                        );
                        words
                    };
                    let (a, b) = (filled(&old), filled(&new));
                    assert_eq!(a, b, "n={n} shift={shift}");
                    let bytes: Vec<u8> = b.iter().flat_map(|w| w.to_le_bytes()).collect();
                    let (from, to) = (64 + shift, 64 + shift + n as usize * 4);
                    assert!(
                        bytes[from..to].chunks_exact(4).all(|w| w == value.to_le_bytes()),
                        "n={n} shift={shift}"
                    );
                    let guard: Vec<u8> = GUARD.to_le_bytes().repeat(b.len());
                    assert_eq!(&bytes[..from], &guard[..from], "n={n} shift={shift}");
                    assert_eq!(&bytes[to..], &guard[to..], "n={n} shift={shift}");
                }
            }
        }

        #[test]
        fn mock_image_refuses_every_single_byte_flip_and_patches_only_the_loop() {
            const FIRST: usize = SET_UP_RVA & !0xFFF;
            const END: usize = (AFTER_RVA + 0x1000) & !0xFFF;
            let page = Pages::new(END - FIRST, PAGE_READWRITE);
            let span = full_title_span();
            let offset = SET_UP_RVA - FIRST;
            page.put(offset, &span);
            let base = page.base.wrapping_sub(FIRST);
            let before = page.bytes().to_vec();

            // 1. Wrong build hash -> refused, untouched.
            assert!(unsafe { place_in(&"0".repeat(64), base, END) }.is_err());
            assert_eq!(page.bytes(), &before[..]);

            // 2. Too-small image -> refused, untouched.
            assert!(unsafe { place_in(RETAIL_BUILD, base, AFTER_RVA - 1) }.is_err());
            assert_eq!(page.bytes(), &before[..]);

            // 3. Flip every single one of the 157 verified bytes -> refused, untouched.
            for idx in 0..span.len() {
                let ptr = (page.base + offset + idx) as *mut u8;
                // SAFETY: within `page`.
                unsafe {
                    ptr.write(ptr.read() ^ 0x01);
                    let err = place_in(RETAIL_BUILD, base, END)
                        .expect_err("mutated byte must refuse patch");
                    let expected_rva = SET_UP_RVA + idx;
                    assert!(
                        err.contains(&format!("{expected_rva:#x}")),
                        "expected {expected_rva:#x} in {err}"
                    );
                    ptr.write(ptr.read() ^ 0x01);
                }
                assert_eq!(page.bytes(), &before[..]);
            }

            // 4. Valid retail bytes -> writes `plain_loop()` at `PATCH_RVA..PATCH_RVA+WRITTEN`
            //    and leaves every surrounding byte untouched.
            unsafe { place_in(RETAIL_BUILD, base, END) }.expect("valid mock installs");
            let mut wanted = before;
            let patch_off = PATCH_RVA - FIRST;
            wanted[patch_off..patch_off + WRITTEN].copy_from_slice(&plain_loop());
            assert_eq!(page.bytes(), &wanted[..]);
        }

        #[test]
        #[ignore = "microbenchmark; run alone in --release"]
        fn bench_the_two_loops() {
            let (old, new) = both_loops();
            for (name, protection) in [
                ("ordinary RAM", PAGE_READWRITE),
                ("write-combined RAM", PAGE_READWRITE | PAGE_WRITECOMBINE),
            ] {
                let list = Pages::new(16 << 10, protection);
                for n in [1u32, 2, 3, 4, 7, 8, 9, 16, 31, 64, 256] {
                    let fills = 4096 / n as usize;
                    let time = |code: &Pages| {
                        let start = std::time::Instant::now();
                        for round in 0..200u32 {
                            for i in 0..fills {
                                run_loop(code, list.base + i * n as usize * 4, n, round);
                            }
                            // SAFETY: store fence.
                            unsafe { std::arch::x86_64::_mm_sfence() };
                        }
                        start.elapsed().as_secs_f64() * 1e9 / (200 * fills) as f64
                    };
                    let mut best = [f64::MAX; 2];
                    for _ in 0..9 {
                        best = [best[0].min(time(&old)), best[1].min(time(&new))];
                    }
                    println!("{name}: N={n}: title {:.1} ns, plain {:.1} ns", best[0], best[1]);
                }
            }
        }
    }

    #[test]
    #[ignore = "needs the title's executable, outside the repository"]
    fn the_sites_are_those_of_the_retail_image() {
        let path = std::env::var_os("REVIVE_TEST_TITLE_EXE")
            .expect("REVIVE_TEST_TITLE_EXE names the executable");
        let file = std::fs::read(&path).expect("the title's executable is read");
        assert_eq!(blake3::hash(&file).to_hex().as_str(), RETAIL_BUILD, "another build");
        let image = vx_pe::ImageInfo::parse(&file).expect("a PE image");
        let bytes = |at: usize, len: usize| {
            let off = image.rva_to_file_offset(at as u32).expect("inside a section") as usize;
            &file[off..off + len]
        };
        assert_eq!(bytes(SET_UP_RVA, SET_UP_BYTES.len()), SET_UP_BYTES);
        assert_eq!(bytes(LOOP_SITE_RVA, LOOP_SITE_BYTES.len()), LOOP_SITE_BYTES);
        assert_eq!(bytes(LOOP_END_RVA, LOOP_END_BYTES.len()), LOOP_END_BYTES);
    }
}
