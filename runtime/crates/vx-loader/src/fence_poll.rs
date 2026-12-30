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
//! and the comparison function, the `Sleep(0)` thunk and the call itself
//! byte for byte; anything else and nothing is placed (said in the log).
//! The poll's `monitorx` and `mwaitx` (title+0x4fb0bd7, title+0x4fb0c00) are
//! not touched: on a host without them they are done in software as before
//! (`crate::console_insn`).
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
const REACHED_BYTES: [u8; 12] = [0x48, 0x29, 0xd1, 0x48, 0x0f, 0xba, 0xe1, 0x37, 0x0f, 0x93, 0xc0, 0xc3];
/// The title's `Sleep(0)` thunk: `xor ecx, ecx; jmp [Sleep]`.
const SLEEP_0: usize = 0x04fb_0e90;
const SLEEP_0_BYTES: [u8; 9] = [0x31, 0xc9, 0x48, 0xff, 0x25, 0xff, 0x2c, 0x7e, 0x01];
/// The poll's call of it.
const YIELD: usize = 0x04fb_0c22;
const YIELD_BYTES: [u8; 5] = [0xe8, 0x69, 0x02, 0x00, 0x00];
/// The place in the title its `Sleep(0)` is called from (the return
/// address after the call, which the thunk's `jmp` keeps): where our sleeps
/// on the fence are counted too, so the time the render thread stands at
/// the fence reads the same with and without the switch.
pub const SLEEP_PLACE: usize = YIELD + YIELD_BYTES.len();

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
    asleep.extend([0xff, 0xd0, 0x48, 0x83, 0xc4, 0x28, 0x84, 0xc0, 0x74, 0x01, 0xc3]);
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
    let bytes = |at: usize, len: usize| unsafe { std::slice::from_raw_parts((base + at) as *const u8, len) };
    let hash = blake3::hash(bytes(POLL, POLL_LEN));
    if !hash.to_hex().eq_ignore_ascii_case(POLL_BLAKE3) {
        bail!("the poll function at title+{POLL:#x} is not the known one");
    }
    for (what, at, want) in [
        ("the comparison", REACHED, &REACHED_BYTES[..]),
        ("the Sleep(0) thunk", SLEEP_0, &SLEEP_0_BYTES[..]),
        ("the poll's call", YIELD, &YIELD_BYTES[..]),
    ] {
        if bytes(at, want.len()) != want {
            bail!("{what} at title+{at:#x} is not the known bytes");
        }
    }
    Ok(())
}

/// Sends the title's fence poll's `Sleep(0)` through [`stub`] with `wait`,
/// if every byte is the known build's; nothing is changed otherwise. Says
/// what was done in the log either way.
///
/// # Safety
/// `base..base + size` is the mapped title image and no title thread runs
/// yet.
pub unsafe fn install(base: usize, size: usize, wait: Wait) {
    // SAFETY: the caller's promise.
    let placed = unsafe { known(base, size) }.and_then(|()| {
        let at = crate::callhook::place(base + YIELD, &stub(base, wait))?;
        let rel = i32::try_from(at as i64 - (base + YIELD + 5) as i64)?;
        let mut call = vec![0xe8];
        call.extend(rel.to_le_bytes());
        // SAFETY: the caller's promise; the bytes are compared again.
        unsafe { crate::callhook::patch_bytes(base + YIELD, &YIELD_BYTES, &call) }
    });
    match placed {
        Ok(()) => tracing::info!(
            "fence poll (REVIVE_FENCE_POLL_SLEEP): the title's render thread sleeps on the fence instead of spinning Sleep(0) (REVIVE_FENCE_POLL_SLEEP=0 disables)"
        ),
        Err(e) => tracing::warn!("fence poll (REVIVE_FENCE_POLL_SLEEP): not placed, the poll spins as before: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" fn reached(_address: u64, _target: u64) -> bool {
        true
    }

    #[test]
    fn the_poll_call_goes_to_the_sleep_thunk() {
        let rel = i32::from_le_bytes(YIELD_BYTES[1..].try_into().unwrap());
        assert_eq!((YIELD as i64 + 5 + i64::from(rel)) as usize, SLEEP_0);
        assert!(crate::callhook::is_call_to(&YIELD_BYTES, YIELD, SLEEP_0));
        assert!(YIELD > POLL && YIELD + 5 <= POLL + POLL_LEN, "the call is inside the compared function");
        assert_eq!(SLEEP_PLACE, 0x04fb_0c27, "Sleep sees the return address after the call");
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
        assert_eq!(mnemonics, [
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
        ]);
        let sleep = all[14].ip();
        for k in [1, 4, 12] {
            assert_eq!(all[k].near_branch_target(), sleep, "branch {k} goes to the sleep");
        }
        assert_eq!(all[2].immediate64(), (base + REACHED) as u64);
        assert_eq!(all[8].immediate64(), (reached as Wait) as usize as u64);
        assert_eq!(all[14].immediate64(), (base + SLEEP_0) as u64);
        assert!(all.iter().all(|i| !i.is_invalid()));
        assert_eq!(all.last().map(|i| i.next_ip()), Some(ip + code.len() as u64), "nothing after the jump");
    }

    #[test]
    fn an_unknown_image_is_left_alone() {
        let image = vec![0u8; POLL + POLL_LEN];
        // SAFETY: a buffer of that size standing for an image.
        assert!(unsafe { known(image.as_ptr() as usize, image.len()) }.is_err());
        // SAFETY: as above.
        assert!(unsafe { known(image.as_ptr() as usize, POLL) }.is_err(), "too small");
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
            let page = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
            assert_ne!(page, 0);
            let fake_base = (page + 0x100).wrapping_sub(SLEEP_0);
            let mut sleep_thunk = mov_rax(fake_sleep as *const () as usize as u64).to_vec();
            sleep_thunk.extend([0xff, 0xe0]);
            std::ptr::copy_nonoverlapping(sleep_thunk.as_ptr(), (page + 0x100) as *mut u8, sleep_thunk.len());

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
