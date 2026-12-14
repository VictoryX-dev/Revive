//! Native replacement for the title's large-object `CLZERO` clearing routine
//! (`VICTORYX_NATIVE_CLEARING`, ported from `iamsandakelum/ravana` `cf162094`,
//! GPL-3.0-or-later).
//!
//! The title zeroes a large object using five `CLZERO` loops over its 64-byte
//! lines from `+0x40` to `+0x7440`, followed by two 32-byte zero stores at
//! `+0xDA40` and `+0xDAC0`, `sfence`, and storing `0xFF_FFFF_FFFF` at `+0x20`.
//! On CPUs lacking hardware `CLZERO` (Intel), each loop triggers a `#UD` VEH
//! fault (~2,000 faults/frame). Replacing the function natively avoids those
//! faults completely while producing identical stores in the same order.

use std::sync::atomic::AtomicUsize;

use vx_game::hooks::Zeroing;

/// The bytes of a line `CLZERO` zeroes.
const LINE: usize = 64;

/// The runs the five loops zero, from and to, as offsets from the object.
const RUNS: [(usize, usize); 5] = [
    (0x40, 0x39C0),
    (0x39C0, 0x5540),
    (0x5540, 0x6200),
    (0x6200, 0x70C0),
    (0x70C0, 0x7440),
];

/// The 32-byte runs zeroed after the loops, as offsets from the object.
const PAIRS: [usize; 2] = [0xDA40, 0xDAC0];

/// The bytes of each of them.
const PAIR_BYTES: usize = 32;

/// Where the mask goes, as an offset from the object.
const MASK_AT: usize = 0x20;

/// The mask.
const MASK: u64 = 0xFF_FFFF_FFFF;

/// `CLZERO` opcode bytes.
const CLZERO: [u8; 3] = [0x0F, 0x01, 0xFC];

/// Original trampoline slot (unused because `clear` replaces the function whole).
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// Whether this CPU supports AMD's hardware `CLZERO` instruction
/// (`CPUID 0x80000008`, `EBX` bit 0).
#[cfg(target_arch = "x86_64")]
pub(crate) fn host_has_clzero() -> bool {
    let max_ext = std::arch::x86_64::__cpuid(0x8000_0000).eax;
    if max_ext < 0x8000_0008 {
        return false;
    }
    let leaf = std::arch::x86_64::__cpuid(0x8000_0008);
    (leaf.ebx & 1) != 0
}

#[cfg(not(target_arch = "x86_64"))]
pub(crate) fn host_has_clzero() -> bool {
    false
}

/// The lines a loop from `object + from` to `object + to` zeroes, as the
/// title's does with `CLZERO` at each 64-byte step of its pointer from the
/// start while below the end, at least once: the first line's address and
/// the bytes; none where the end passes the top of the address space.
pub(crate) fn lines(object: usize, (from, to): (usize, usize)) -> Option<(usize, usize)> {
    let start = object.wrapping_add(from);
    let end = start.checked_add(to - from)?;
    let steps = (end - start).div_ceil(LINE).max(1);
    Some((start & !(LINE - 1), steps * LINE))
}

/// Writes `bytes` zeros from `at`.
///
/// # Safety
/// `[at, at + bytes)` is memory the caller may write.
unsafe fn zero(at: usize, bytes: usize) {
    unsafe { std::ptr::write_bytes(std::ptr::with_exposed_provenance_mut::<u8>(at), 0, bytes) };
}

/// A store fence, then the mask at `at`.
///
/// # Safety
/// The eight bytes at `at` are memory the caller may write.
unsafe fn fenced_mask(at: usize) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
    unsafe { std::ptr::with_exposed_provenance_mut::<u64>(at).write_unaligned(MASK) };
}

/// Native replacement for the title's `clear(object)`: zeroes the five runs'
/// 64-byte cache lines in order, the two 32-byte runs, `sfence`, and mask.
///
/// # Safety
/// `object` points to a valid title object as expected by the title's routine.
pub(crate) unsafe extern "system" fn clear(object: usize) {
    for run in RUNS {
        if let Some((first, bytes)) = lines(object, run) {
            unsafe { zero(first, bytes) };
        }
    }
    for at in PAIRS {
        unsafe { zero(object.wrapping_add(at), PAIR_BYTES) };
    }
    unsafe { fenced_mask(object.wrapping_add(MASK_AT)) };
}

/// Whether `base + offset` holds `expected`.
///
/// # Safety
/// `base + offset` lies inside the mapped title executable image.
unsafe fn holds(base: usize, offset: usize, expected: &[u8]) -> bool {
    let slice = unsafe { std::slice::from_raw_parts((base + offset) as *const u8, expected.len()) };
    slice == expected
}

/// Whether the clearing function at `base` matches the known signature bytes:
/// entry prologue, all five `CLZERO` instructions, and the post-loop tail.
unsafe fn known(base: usize, site: &Zeroing) -> bool {
    unsafe {
        holds(base, site.clear.rva, site.clear.entry)
            && site.loops.iter().all(|&at| holds(base, at, &CLZERO))
            && holds(base, site.tail, site.tail_bytes)
    }
}

/// Whether native clearing is active for this run:
/// - `VICTORYX_NATIVE_CLEARING=0` forces off, `=1` forces on.
/// - Default: on on CPUs lacking hardware `CLZERO` (Intel), off on CPUs with
///   hardware `CLZERO` (AMD) unless benchmarks show native beats hardware.
fn enabled() -> bool {
    match std::env::var("VICTORYX_NATIVE_CLEARING").ok().as_deref() {
        Some("0" | "false" | "off") => false,
        Some("1" | "true" | "on") => true,
        _ => !host_has_clzero(),
    }
}

/// Installs the native clearing detour if enabled and verified against the
/// mapped executable bytes. Call before title code runs.
pub fn install(blake3_hex: &str, base: usize) {
    let has_clzero = host_has_clzero();
    if !enabled() {
        tracing::debug!(has_clzero, "zeroing: native clearing inactive (VICTORYX_NATIVE_CLEARING=1 overrides)");
        return;
    }
    let Some(site) = vx_game::hooks::hooks(blake3_hex).and_then(|h| h.zeroing) else {
        return;
    };
    // SAFETY: mapped title image before title execution begins.
    if !unsafe { known(base, &site) } {
        tracing::warn!("zeroing: clearing routine bytes differ from expected build; leaving CLZERO loops intact");
        return;
    }
    let hook = clear as *const () as usize;
    // SAFETY: verified entry bytes and no title code is running yet.
    match unsafe { vx_loader::detour(base + site.clear.rva, site.clear.entry, site.clear.rip_relative, hook, &ORIGINAL) }
    {
        Ok(()) => {
            tracing::info!(
                has_clzero,
                "zeroing: large-object clearing runs natively (VICTORYX_NATIVE_CLEARING=0 disables)"
            );
        }
        Err(error) => {
            tracing::warn!(%error, "zeroing: could not detour clearing routine; leaving CLZERO loops intact");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLEAR_RVA: u32 = 0x4E8_AA10;
    const CLEAR_LEN: usize = 433;
    const SPAN: usize = 0xDB00;
    const BEFORE: usize = 0x100;

    #[test]
    fn lines_follow_the_loops_steps() {
        assert_eq!(lines(0x1_0000, (0x40, 0x39C0)), Some((0x1_0040, 0x3980)));
        assert_eq!(lines(0x1_0020, (0x40, 0x39C0)), Some((0x1_0040, 0x3980)));
        assert_eq!(lines(0x1_0020, (0x70C0, 0x7440)), Some((0x1_70C0, 0x380)));
        assert_eq!(lines(usize::MAX - 0x100, (0x40, 0x39C0)), None);
        assert_eq!(lines(0x1_0000, (0x40, 0x41)), Some((0x1_0040, 0x40)));
    }

    fn object_in(buffer: &mut [u8], offset: usize) -> usize {
        let base = buffer.as_mut_ptr().expose_provenance();
        (base + BEFORE).next_multiple_of(64) + offset
    }

    #[test]
    #[ignore = "microbenchmark: native clear() vs title hardware CLZERO routine on this CPU"]
    fn bench_native_clearing_vs_title_clzero() {
        use std::time::{Duration, Instant};
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        let Some(exe_path) = std::env::var_os("VX_BENCH_TITLE_EXE") else {
            println!("set VX_BENCH_TITLE_EXE to run clearing benchmark");
            return;
        };
        let data = std::fs::read(&exe_path).unwrap();
        let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        let half = |at: usize| usize::from(u16::from_le_bytes(data[at..at + 2].try_into().unwrap()));
        let header = usize::try_from(word(0x3C)).unwrap();
        let table = header + 24 + half(header + 20);
        let code = (0..half(header + 6))
            .find_map(|index| {
                let entry = table + 40 * index;
                let (address, size, raw) = (word(entry + 12), word(entry + 16), word(entry + 20));
                (address..address + size).contains(&CLEAR_RVA).then(|| {
                    let at = usize::try_from(raw + CLEAR_RVA - address).unwrap();
                    data[at..at + CLEAR_LEN].to_vec()
                })
            })
            .unwrap();

        let page = unsafe { VirtualAlloc(std::ptr::null(), 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) };
        assert!(!page.is_null());
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), page.cast::<u8>(), code.len()) };
        let title_fn: unsafe extern "system" fn(usize) = unsafe { std::mem::transmute(page) };

        // First verify exact byte-for-byte equivalence for both aligned (0) and unaligned (+32) objects!
        for (offset, fill) in [(0usize, 0xA5u8), (32, 0x5A), (0, 0xFF)] {
            let mut theirs = vec![fill; SPAN + 2 * BEFORE + 128];
            let mut ours = vec![fill; SPAN + 2 * BEFORE + 128];
            let t_at = object_in(&mut theirs, offset);
            let o_at = object_in(&mut ours, offset);
            unsafe { title_fn(t_at) };
            unsafe { clear(o_at) };
            assert_eq!(theirs, ours, "native clear() differed from hardware CLZERO at offset {offset}");
        }

        // Paired benchmark: 4000 calls alternating order.
        let mut buffer = vec![0x11u8; SPAN + 2 * BEFORE + 128];
        let at = object_in(&mut buffer, 0);
        let mut hw_times: Vec<Duration> = Vec::with_capacity(4000);
        let mut nat_times: Vec<Duration> = Vec::with_capacity(4000);
        for i in 0..4000 {
            if i % 2 == 0 {
                let t0 = Instant::now();
                unsafe { title_fn(at) };
                hw_times.push(t0.elapsed());
                let t1 = Instant::now();
                unsafe { clear(at) };
                nat_times.push(t1.elapsed());
            } else {
                let t1 = Instant::now();
                unsafe { clear(at) };
                nat_times.push(t1.elapsed());
                let t0 = Instant::now();
                unsafe { title_fn(at) };
                hw_times.push(t0.elapsed());
            }
        }
        hw_times.sort_unstable();
        nat_times.sort_unstable();
        let pct = |v: &[Duration], p: usize| v[(v.len() - 1) * p / 100].as_secs_f64() * 1e6;
        println!(
            "clearing (host_has_clzero={}): title_clzero median={:.3} us (p90={:.3} us) | native median={:.3} us (p90={:.3} us) | ratio={:.2}x",
            host_has_clzero(),
            pct(&hw_times, 50),
            pct(&hw_times, 90),
            pct(&nat_times, 50),
            pct(&nat_times, 90),
            pct(&hw_times, 50) / pct(&nat_times, 50).max(0.001),
        );
        unsafe { VirtualFree(page, 0, MEM_RELEASE) };
    }
}
