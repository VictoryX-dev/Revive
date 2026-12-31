//! The title's fence poll asleep on the fence (`REVIVE_FENCE_POLL_SLEEP`,
//! on by default; `0` leaves the title's `Sleep(0)` spin).
//!
//! Where the title's render thread ends a frame it polls a fence's memory
//! until the card has reached a value: the poll function at title+0x4fb0ad0
//! tests the value through a comparison function (title+0x10a330, in r12;
//! the fence's value address in rdi, the target in rsi, r14 zero for a plain
//! poll) and between tests calls `Sleep(0)` (the call at title+0x4fb0c22 to
//! the title's `Sleep(0)` thunk at title+0x4fb0e90). On a PC whose card is
//! the bottleneck that thread spins on `Sleep(0)` tens of thousands of times
//! a frame, holding a hardware thread and flooding the kernel scheduler.
//!
//! With the switch on, the call goes to a stub of ours instead. For a plain
//! poll with that comparison it asks a routine of ours ([`Wait`]) to spin
//! briefly in user mode and then sleep on the fence until it reaches the
//! target (`vx_gpu::fence::wait_polled`: only if a signal of that value was
//! already submitted, woken directly by `WakeByAddressAll` with a 1 ms
//! safety re-poll slice, for at most 8 ms per pass).
//! When the routine says the value was reached, the stub returns to the
//! poll, which tests the value again and goes on as it would; otherwise it
//! goes on to the title's `Sleep(0)` as before. The poll still makes every
//! test it made, and it sees the same values in the same order: only how
//! long the thread waits between tests changes.
//!
//! The whole poll function is compared first (BLAKE3 of its 0x161 bytes),
//! and the comparison function, the `Sleep(0)` thunk, the call itself, and
//! the spin loop's `monitorx` (`+0x4fb0bd7`) and `mwaitx` (`+0x4fb0c00`)
//! byte for byte; anything else and nothing is placed (said in the log).
//! On hosts whose CPU lacks `MWAITX` (`CPUID.80000001H:ECX[bit 29]`, e.g.
//! Intel CPUs), those verified 3-byte `monitorx` and `mwaitx` instructions
//! are patched up-front before title execution begins (`nop dword ptr [rax]`
//! and `pause; nop`, unless `REVIVE_PATCH_MWAITX=0`), avoiding boot and
//! render-fence `#UD` faults.
//!
//! Ported from PengVIn (rad:z2K8fticzSEZb5PF9YDFk2GHY3V3b) bd66bed
//! `crates/pengvin-loader/src/fence_polls.rs` (GPL-3.0-or-later): the
//! places, the registers and the hash; the stub is written fresh.

use anyhow::{Result, bail};

/// The poll function and its length.
const POLL: usize = 0x04fb_0ad0;
const POLL_LEN: usize = 0x161;
/// BLAKE3 of the poll function's bytes as the title ships them.
const POLL_BLAKE3: &str = "c485c725dad27f105203124e85fa25ec9a3ab85031718859db1fa8090179ad72";
/// The comparison of a plain fence poll: `sub rcx, rdx; bt rcx, 55; setae al; ret`.
const REACHED: usize = 0x0010_a330;
const REACHED_BYTES: [u8; 12] = [
    0x48, 0x29, 0xd1, 0x48, 0x0f, 0xba, 0xe1, 0x37, 0x0f, 0x93, 0xc0, 0xc3,
];
/// The title's `Sleep(0)` thunk: `xor ecx, ecx; jmp [Sleep]`.
const SLEEP_0: usize = 0x04fb_0e90;
const SLEEP_0_BYTES: [u8; 9] = [0x31, 0xc9, 0x48, 0xff, 0x25, 0xff, 0x2c, 0x7e, 0x01];
/// The poll's call of it.
const YIELD: usize = 0x04fb_0c22;
const YIELD_BYTES: [u8; 5] = [0xe8, 0x69, 0x02, 0x00, 0x00];
/// The poll spin loop's `monitorx` (`0F 01 FA`) and `mwaitx` (`0F 01 FB`).
const MONITORX: usize = 0x04fb_0bd7;
const MONITORX_BYTES: [u8; 3] = [0x0f, 0x01, 0xfa];
/// Canonical 3-byte `nop dword ptr [rax]` (no memory read, register, or flag effect).
const MONITORX_NOP: [u8; 3] = [0x0f, 0x1f, 0x00];
const MWAITX: usize = 0x04fb_0c00;
const MWAITX_BYTES: [u8; 3] = [0x0f, 0x01, 0xfb];
/// 3-byte `pause; nop` (`F3 90 90`): hardware spin-wait hint with no register or flag effect.
const MWAITX_PAUSE: [u8; 3] = [0xf3, 0x90, 0x90];
/// The place in the title its `Sleep(0)` is called from (the return
/// address after the call, which the thunk's `jmp` keeps): where our sleeps
/// on the fence are counted too, so the time the render thread stands at
/// the fence reads the same with and without the switch.
pub const SLEEP_PLACE: usize = YIELD + YIELD_BYTES.len();

/// Whether the host x86-64 processor supports AMD `MONITORX`/`MWAITX`
/// (`CPUID.80000001H:ECX[bit 29]`).
#[cfg(target_arch = "x86_64")]
pub fn host_has_mwaitx() -> bool {
    let max_ext = std::arch::x86_64::__cpuid(0x8000_0000).eax;
    max_ext >= 0x8000_0001 && (std::arch::x86_64::__cpuid(0x8000_0001).ecx & (1 << 29)) != 0
}

#[cfg(not(target_arch = "x86_64"))]
pub fn host_has_mwaitx() -> bool {
    false
}

/// Our routine: sleeps until the fence whose value is at the first
/// argument reaches the second; true if it has.
pub type Wait = extern "C" fn(u64, u64) -> bool;

/// `mov rax, imm64`.
fn mov_rax(value: u64) -> [u8; 10] {
    let mut out = [0x48, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0];
    out[2..].copy_from_slice(&value.to_le_bytes());
    out
}

/// The stub the poll's call goes to. At a call the volatile registers
/// and the flags are the callee's (as for `Sleep`), so none is saved; the
/// poll's own registers (rdi, rsi, r12, r14) are only read.
///
/// ```text
///     test r14, r14          ; not a plain poll:
///     jnz sleep              ;   the title's Sleep(0)
///     mov rax, reached
///     cmp r12, rax           ; another comparison:
///     jne sleep              ;   the title's Sleep(0)
///     sub rsp, 0x28          ; shadow space, rsp 16-aligned at the call
///     mov rcx, rdi           ; the fence's value address
///     mov rdx, rsi           ; the target
///     mov rax, wait
///     call rax
///     add rsp, 0x28
///     test al, al
///     jz sleep               ; not reached: the title's Sleep(0)
///     ret                    ; reached: back to the poll's next test
/// sleep:
///     mov rax, sleep_0
///     jmp rax                ; returns to the poll as the call would
/// ```
fn stub(base: usize, wait: Wait) -> Vec<u8> {
    let mut asleep = vec![0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xf9, 0x48, 0x89, 0xf2];
    asleep.extend(mov_rax(wait as usize as u64));
    asleep.extend([
        0xff, 0xd0, 0x48, 0x83, 0xc4, 0x28, 0x84, 0xc0, 0x74, 0x01, 0xc3,
    ]);
    let mut compared = mov_rax((base + REACHED) as u64).to_vec();
    compared.extend([0x49, 0x39, 0xc4, 0x75, asleep.len() as u8]);
    let to_sleep = (compared.len() + asleep.len()) as u8;
    let mut code = vec![0x4d, 0x85, 0xf6, 0x75, to_sleep];
    code.extend(compared);
    code.extend(asleep);
    code.extend(mov_rax((base + SLEEP_0) as u64));
    code.extend([0xff, 0xe0]);
    code
}

/// Whether the image at `base` (`size` bytes) holds the known poll and the
/// places the stub relies on; why not otherwise.
///
/// # Safety
/// `base..base + size` is the mapped title image.
unsafe fn known(base: usize, size: usize) -> Result<()> {
    if POLL + POLL_LEN > size {
        bail!("the image is too small");
    }
    // SAFETY: inside the mapped image (checked above).
    let bytes = |at: usize, len: usize| unsafe {
        std::slice::from_raw_parts((base + at) as *const u8, len)
    };
    let hash = blake3::hash(bytes(POLL, POLL_LEN));
    if !hash.to_hex().eq_ignore_ascii_case(POLL_BLAKE3) {
        bail!("the poll function at title+{POLL:#x} is not the known one");
    }
    for (what, at, want) in [
        ("the comparison", REACHED, &REACHED_BYTES[..]),
        ("the Sleep(0) thunk", SLEEP_0, &SLEEP_0_BYTES[..]),
        ("the poll's call", YIELD, &YIELD_BYTES[..]),
        ("the poll's monitorx", MONITORX, &MONITORX_BYTES[..]),
        ("the poll's mwaitx", MWAITX, &MWAITX_BYTES[..]),
    ] {
        if bytes(at, want.len()) != want {
            bail!("{what} at title+{at:#x} is not the known bytes");
        }
    }
    Ok(())
}

/// Replaces the verified fence poll's `monitorx` (`0F 01 FA`) and `mwaitx`
/// (`0F 01 FB`) instructions at `base + MONITORX` and `base + MWAITX` with
/// `nop dword ptr [rax]` (`0F 1F 00`) and `pause; nop` (`F3 90 90`) when the
/// host processor lacks `MWAITX` and `patch_enabled` (`REVIVE_PATCH_MWAITX`)
/// is active.
///
/// # Safety
/// `base` maps an image already verified by [`known`], and no title thread
/// runs yet.
unsafe fn patch_spin_mwaitx_if_needed(
    base: usize,
    has_mwaitx: bool,
    patch_enabled: bool,
) -> Result<bool> {
    if has_mwaitx || !patch_enabled {
        return Ok(false);
    }
    // SAFETY: `known` verified exact bytes at both sites; `patch_bytes` re-verifies.
    unsafe {
        crate::callhook::patch_bytes(base + MONITORX, &MONITORX_BYTES, &MONITORX_NOP)?;
        crate::callhook::patch_bytes(base + MWAITX, &MWAITX_BYTES, &MWAITX_PAUSE)?;
    }
    Ok(true)
}

/// Sends the title's fence poll's `Sleep(0)` through [`stub`] with `wait`,
/// and on hosts lacking `MWAITX` patches its spin loop's `monitorx` and
/// `mwaitx` up-front to `nop` / `pause`, if every byte is the known build's;
/// nothing is changed otherwise. Says what was done in the log either way.
///
/// # Safety
/// `base..base + size` is the mapped title image and no title thread runs
/// yet.
pub unsafe fn install(base: usize, size: usize, wait: Wait) {
    // SAFETY: the caller's promise.
    if let Err(e) = unsafe { known(base, size) } {
        tracing::warn!(
            "fence poll (REVIVE_FENCE_POLL_SLEEP): not placed, the poll spins as before: {e}"
        );
        return;
    }
    // SAFETY: `known` succeeded; no title thread runs yet.
    let placed = (|| -> Result<()> {
        let at = crate::callhook::place(base + YIELD, &stub(base, wait))?;
        let rel = i32::try_from(at as i64 - (base + YIELD + 5) as i64)?;
        let mut call = vec![0xe8];
        call.extend(rel.to_le_bytes());
        unsafe { crate::callhook::patch_bytes(base + YIELD, &YIELD_BYTES, &call) }
    })();
    match placed {
        Ok(()) => tracing::info!(
            "fence poll (REVIVE_FENCE_POLL_SLEEP): the title's render thread sleeps on the fence instead of spinning Sleep(0) (REVIVE_FENCE_POLL_SLEEP=0 disables)"
        ),
        Err(e) => tracing::warn!(
            "fence poll (REVIVE_FENCE_POLL_SLEEP): not placed, the poll spins as before: {e}"
        ),
    }
    let has_mwaitx = host_has_mwaitx();
    let patch_enabled = vx_core::switch::on_unless_off("REVIVE_PATCH_MWAITX");
    // SAFETY: `known` verified the exact poll function; no title thread runs yet.
    match unsafe { patch_spin_mwaitx_if_needed(base, has_mwaitx, patch_enabled) } {
        Ok(true) => tracing::info!(
            "fence poll: host CPU lacks MWAITX; patched spin loop monitorx/mwaitx at title+{MONITORX:#x} and title+{MWAITX:#x} to nop/pause before boot"
        ),
        Ok(false) => {}
        Err(e) => tracing::warn!(
            "fence poll: spin loop monitorx/mwaitx not patched before boot (VEH fallback active): {e}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" fn reached(_address: u64, _target: u64) -> bool {
        true
    }

    #[test]
    fn the_poll_call_and_mwaitx_sites_lie_inside_the_verified_function() {
        use iced_x86::{Decoder, DecoderOptions, Mnemonic};

        let rel = i32::from_le_bytes(YIELD_BYTES[1..].try_into().unwrap());
        assert_eq!((YIELD as i64 + 5 + i64::from(rel)) as usize, SLEEP_0);
        assert!(crate::callhook::is_call_to(&YIELD_BYTES, YIELD, SLEEP_0));
        const {
            assert!(YIELD > POLL && YIELD + 5 <= POLL + POLL_LEN);
            assert!(MONITORX >= POLL && MONITORX + 3 <= POLL + POLL_LEN);
            assert!(MWAITX >= POLL && MWAITX + 3 <= POLL + POLL_LEN);
        }
        assert_eq!(
            SLEEP_PLACE, 0x04fb_0c27,
            "Sleep sees the return address after the call"
        );

        let dec_one = |bytes: &[u8]| -> Vec<Mnemonic> {
            Decoder::with_ip(64, bytes, 0x1_4000_0000, DecoderOptions::NONE)
                .iter()
                .map(|i| {
                    assert!(!i.is_invalid());
                    i.mnemonic()
                })
                .collect()
        };
        assert_eq!(dec_one(&MONITORX_BYTES), [Mnemonic::Monitorx]);
        assert_eq!(dec_one(&MONITORX_NOP), [Mnemonic::Nop]);
        assert_eq!(dec_one(&MWAITX_BYTES), [Mnemonic::Mwaitx]);
        assert_eq!(dec_one(&MWAITX_PAUSE), [Mnemonic::Pause, Mnemonic::Nop]);
    }

    #[cfg(windows)]
    #[test]
    fn pre_boot_mwaitx_patch_replaces_spin_sites_only_when_cpu_lacks_mwaitx_and_enabled() {
        // Build a synthetic buffer covering `MONITORX..MWAITX + 3` at those relative offsets.
        let span_base = MONITORX;
        let span_len = (MWAITX + 3) - span_base;
        let mut buf = vec![0x90u8; span_len];
        buf[0..3].copy_from_slice(&MONITORX_BYTES);
        buf[MWAITX - span_base..MWAITX - span_base + 3].copy_from_slice(&MWAITX_BYTES);
        let fake_base = (buf.as_mut_ptr() as usize).wrapping_sub(span_base);

        // 1. CPU has MWAITX -> untouched.
        // SAFETY: `fake_base + MONITORX` and `fake_base + MWAITX` lie inside `buf`.
        assert!(!unsafe { patch_spin_mwaitx_if_needed(fake_base, true, true).unwrap() });
        assert_eq!(&buf[0..3], &MONITORX_BYTES);
        assert_eq!(
            &buf[MWAITX - span_base..MWAITX - span_base + 3],
            &MWAITX_BYTES
        );

        // 2. Patch disabled (`REVIVE_PATCH_MWAITX=0`) -> untouched.
        // SAFETY: as above.
        assert!(!unsafe { patch_spin_mwaitx_if_needed(fake_base, false, false).unwrap() });
        assert_eq!(&buf[0..3], &MONITORX_BYTES);
        assert_eq!(
            &buf[MWAITX - span_base..MWAITX - span_base + 3],
            &MWAITX_BYTES
        );

        // 3. CPU lacks MWAITX (Intel) and patch enabled -> patched cleanly to nop / pause; nop!
        // SAFETY: as above.
        assert!(unsafe { patch_spin_mwaitx_if_needed(fake_base, false, true).unwrap() });
        assert_eq!(&buf[0..3], &MONITORX_NOP);
        assert_eq!(
            &buf[MWAITX - span_base..MWAITX - span_base + 3],
            &MWAITX_PAUSE
        );
    }

    #[test]
    fn the_stub_decodes_as_written_and_its_jumps_land_on_the_sleep() {
        use iced_x86::{Decoder, DecoderOptions, Mnemonic};
        let base = 0x1_4000_0000usize;
        let code = stub(base, reached);
        let ip = 0x7ff0_0000_0000u64;
        let mut decoder = Decoder::with_ip(64, &code, ip, DecoderOptions::NONE);
        let all: Vec<_> = decoder.iter().collect();
        let mnemonics: Vec<_> = all.iter().map(|i| i.mnemonic()).collect();
        assert_eq!(
            mnemonics,
            [
                Mnemonic::Test,
                Mnemonic::Jne,
                Mnemonic::Mov,
                Mnemonic::Cmp,
                Mnemonic::Jne,
                Mnemonic::Sub,
                Mnemonic::Mov,
                Mnemonic::Mov,
                Mnemonic::Mov,
                Mnemonic::Call,
                Mnemonic::Add,
                Mnemonic::Test,
                Mnemonic::Je,
                Mnemonic::Ret,
                Mnemonic::Mov,
                Mnemonic::Jmp,
            ]
        );
        let sleep = all[14].ip();
        for k in [1, 4, 12] {
            assert_eq!(
                all[k].near_branch_target(),
                sleep,
                "branch {k} goes to the sleep"
            );
        }
        assert_eq!(all[2].immediate64(), (base + REACHED) as u64);
        assert_eq!(all[8].immediate64(), (reached as Wait) as usize as u64);
        assert_eq!(all[14].immediate64(), (base + SLEEP_0) as u64);
        assert!(all.iter().all(|i| !i.is_invalid()));
        assert_eq!(
            all.last().map(|i| i.next_ip()),
            Some(ip + code.len() as u64),
            "nothing after the jump"
        );
    }

    #[test]
    fn an_unknown_image_is_left_alone() {
        let image = vec![0u8; POLL + POLL_LEN];
        // SAFETY: a buffer of that size standing for an image.
        assert!(unsafe { known(image.as_ptr() as usize, image.len()) }.is_err());
        // SAFETY: as above.
        assert!(
            unsafe { known(image.as_ptr() as usize, POLL) }.is_err(),
            "too small"
        );
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn the_stub_calls_wait_only_for_a_plain_poll_and_falls_back_to_sleep_otherwise() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        static WAIT_CALLS: AtomicU64 = AtomicU64::new(0);
        static LAST_ADDR: AtomicU64 = AtomicU64::new(0);
        static LAST_TARGET: AtomicU64 = AtomicU64::new(0);
        static SLEEP_CALLS: AtomicU64 = AtomicU64::new(0);

        extern "C" fn wait_true(addr: u64, target: u64) -> bool {
            WAIT_CALLS.fetch_add(1, Ordering::Relaxed);
            LAST_ADDR.store(addr, Ordering::Relaxed);
            LAST_TARGET.store(target, Ordering::Relaxed);
            true
        }

        extern "C" fn wait_false(addr: u64, target: u64) -> bool {
            WAIT_CALLS.fetch_add(1, Ordering::Relaxed);
            LAST_ADDR.store(addr, Ordering::Relaxed);
            LAST_TARGET.store(target, Ordering::Relaxed);
            false
        }

        extern "C" fn fake_sleep() {
            SLEEP_CALLS.fetch_add(1, Ordering::Relaxed);
        }

        // Build a tiny executable page holding `[stub]` at +0x00 and a
        // stand-in `SLEEP_0` (`mov rax, fake_sleep; jmp rax`) at +0x100,
        // pretending `base` is such that `base + SLEEP_0` lands at `page + 0x100`.
        // SAFETY: fresh RWX page freed before returning.
        unsafe {
            let page = VirtualAlloc(
                std::ptr::null(),
                0x1000,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as usize;
            assert_ne!(page, 0);
            let fake_base = (page + 0x100).wrapping_sub(SLEEP_0);
            let mut sleep_thunk = mov_rax(fake_sleep as *const () as usize as u64).to_vec();
            sleep_thunk.extend([0xff, 0xe0]);
            std::ptr::copy_nonoverlapping(
                sleep_thunk.as_ptr(),
                (page + 0x100) as *mut u8,
                sleep_thunk.len(),
            );

            let run_stub = |wait: Wait, rdi: u64, rsi: u64, r12: u64, r14: u64| {
                let code = stub(fake_base, wait);
                assert!(code.len() < 0x100);
                std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
                std::arch::asm!(
                    "sub rsp, 0x20",
                    "call {stub}",
                    "add rsp, 0x20",
                    stub = in(reg) page,
                    in("rdi") rdi,
                    in("rsi") rsi,
                    in("r12") r12,
                    in("r14") r14,
                    clobber_abi("C"),
                );
            };

            let reached_fn = (fake_base.wrapping_add(REACHED)) as u64;

            // 1. Plain poll (`r14 == 0`, `r12 == base + REACHED`), `wait` returns true -> no Sleep(0).
            WAIT_CALLS.store(0, Ordering::Relaxed);
            SLEEP_CALLS.store(0, Ordering::Relaxed);
            run_stub(wait_true, 0xABCD_0008, 42, reached_fn, 0);
            assert_eq!(WAIT_CALLS.load(Ordering::Relaxed), 1);
            assert_eq!(SLEEP_CALLS.load(Ordering::Relaxed), 0);
            assert_eq!(LAST_ADDR.load(Ordering::Relaxed), 0xABCD_0008);
            assert_eq!(LAST_TARGET.load(Ordering::Relaxed), 42);

            // 2. Plain poll, `wait` returns false -> falls back to Sleep(0).
            WAIT_CALLS.store(0, Ordering::Relaxed);
            SLEEP_CALLS.store(0, Ordering::Relaxed);
            run_stub(wait_false, 0xABCD_0008, 99, reached_fn, 0);
            assert_eq!(WAIT_CALLS.load(Ordering::Relaxed), 1);
            assert_eq!(SLEEP_CALLS.load(Ordering::Relaxed), 1);

            // 3. Non-zero `r14` -> skips `wait`, goes straight to Sleep(0).
            WAIT_CALLS.store(0, Ordering::Relaxed);
            SLEEP_CALLS.store(0, Ordering::Relaxed);
            run_stub(wait_true, 0xABCD_0008, 42, reached_fn, 1);
            assert_eq!(WAIT_CALLS.load(Ordering::Relaxed), 0);
            assert_eq!(SLEEP_CALLS.load(Ordering::Relaxed), 1);

            // 4. Different comparison in `r12` -> skips `wait`, goes straight to Sleep(0).
            WAIT_CALLS.store(0, Ordering::Relaxed);
            SLEEP_CALLS.store(0, Ordering::Relaxed);
            run_stub(wait_true, 0xABCD_0008, 42, reached_fn ^ 0x10, 0);
            assert_eq!(WAIT_CALLS.load(Ordering::Relaxed), 0);
            assert_eq!(SLEEP_CALLS.load(Ordering::Relaxed), 1);

            assert_ne!(VirtualFree(page as *mut _, 0, MEM_RELEASE), 0);
        }
    }
}
