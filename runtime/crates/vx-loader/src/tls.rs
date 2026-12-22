//! Static TLS of an executable mapped as a DLL.
//!
//! An exe always gets TLS index 0, so title code reaches its thread-local
//! block as `mov r64, gs:[0x58]` (the thread's TLS array) followed by
//! `[r64]`, without reading `_tls_index`. Mapped as a DLL, the image gets
//! another index. Every such load is turned into a call to a thunk that
//! yields `&array[index]` instead, and the image's `_tls_index` (which CRT
//! code does read, and adds to the array pointer) is set to 0.

use std::ffi::c_void;

use anyhow::{Result, bail};
use vx_pe::ImageInfo;
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS,
    PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const TLS64_ADDRESS_OF_INDEX: usize = 16;
/// `mov r64, gs:[0x58]` is `65 REX 8B ModRM 25 58 00 00 00`.
const LOAD_LEN: usize = 9;
const THUNK_SIZE: usize = 32;

/// The TLS index the OS gave the title's image (`u32::MAX`: none yet).
static TITLE_INDEX: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

/// The slot of the thread's TLS array that holds the title's static TLS
/// block (`gs:[0x58]` then `[index]`): what the title's `[gs:58h][0]`
/// reads once its loads are redirected. `None` before the image is mapped,
/// or if it has no static TLS.
pub fn title_tls_index() -> Option<u32> {
    let index = TITLE_INDEX.load(std::sync::atomic::Ordering::Relaxed);
    (index != u32::MAX).then_some(index)
}

/// The calling thread's block of the title's static TLS: what the title's
/// redirected `[gs:58h][0]` loads reach, taken from the slot
/// [`title_tls_index`] names. `None` before the image is mapped, if it has
/// no static TLS, or on a thread whose TLS array or block is not allocated;
/// never another slot, since slot 0 belongs to another module and a title
/// offset there lands past that module's block.
pub fn title_tls_block() -> Option<usize> {
    let index = title_tls_index()?;
    let array: usize;
    // SAFETY: the thread's TLS array pointer (TEB+0x58), a plain load.
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags))
    };
    if array == 0 {
        return None;
    }
    // SAFETY: the array has a slot for every TLS index of the process, and
    // `index` is the one the OS gave the title's image.
    let block = unsafe { ((array + index as usize * 8) as *const usize).read() };
    (block != 0).then_some(block)
}

/// Whether `c` starts with a TLS-array load [`patch`] rewrites
/// (`mov r64, gs:[0x58]`, not into rsp).
fn is_tls_load(c: &[u8]) -> bool {
    if c.len() < LOAD_LEN {
        return false;
    }
    let rex = c[1];
    let reg = usize::from((c[3] >> 3) & 7) | if rex & 4 != 0 { 8 } else { 0 };
    c[0] == 0x65
        && (rex == 0x48 || rex == 0x4C)
        && c[2] == 0x8B
        && c[3] & 0xC7 == 0x04
        && c[4..LOAD_LEN] == [0x25, 0x58, 0, 0, 0]
        && reg != 4
}

/// Whether `c` starts with what [`patch`] writes in place of such a load
/// (`call thunk; nop4`).
fn is_redirected_load(c: &[u8]) -> bool {
    c.len() >= LOAD_LEN && c[0] == 0xE8 && c[5..LOAD_LEN] == [0x0F, 0x1F, 0x40, 0x00]
}

/// Whether `live` (title code as it is in memory) holds `expected` (its
/// bytes in the file), each TLS-array load of `expected` taken either as
/// it is or as [`patch`] rewrote it. For byte checks of title code (the
/// benchmark harness, `vx_hle::bench`).
pub fn same_code(live: &[u8], expected: &[u8]) -> bool {
    if live.len() != expected.len() {
        return false;
    }
    let mut i = 0;
    while i < expected.len() {
        if is_tls_load(&expected[i..])
            && (live[i..i + LOAD_LEN] == expected[i..i + LOAD_LEN]
                || is_redirected_load(&live[i..]))
        {
            i += LOAD_LEN;
        } else if live[i] == expected[i] {
            i += 1;
        } else {
            return false;
        }
    }
    true
}

/// Redirects the image's TLS-array loads if the OS gave it an index other
/// than 0. Returns the number of loads patched.
///
/// # Safety
/// `base` is the image `info` describes, mapped and not yet running.
pub(crate) unsafe fn redirect(base: usize, info: &ImageInfo) -> Result<usize> {
    let Some(tls) = &info.tls else { return Ok(0) };
    // SAFETY: the TLS directory and the index it points to are in the image;
    // the OS relocated the pointer and wrote the index.
    let index_at = unsafe {
        ((base + tls.directory_rva as usize + TLS64_ADDRESS_OF_INDEX) as *const usize).read()
    } as *mut u32;
    // SAFETY: as above.
    let index = unsafe { index_at.read() };
    TITLE_INDEX.store(index, std::sync::atomic::Ordering::Relaxed);
    if index == 0 {
        return Ok(0);
    }
    let thunks = thunks(near(base, info.size_of_image as usize)?, index)?;
    let mut patched = 0;
    for section in info
        .sections
        .iter()
        .filter(|s| s.characteristics & SCN_MEM_EXECUTE != 0)
    {
        let start = base + section.rva as usize;
        let len = section.virtual_size as usize;
        let mut old = 0;
        // SAFETY: the section is part of the mapped image.
        if unsafe { VirtualProtect(start as _, len, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
            bail!(
                "VirtualProtect(code) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        // SAFETY: writable now, and no title code runs yet.
        let code = unsafe { std::slice::from_raw_parts_mut(start as *mut u8, len) };
        let patched_here = patch(code, start, thunks);
        // SAFETY: restoring the protection we changed; flushing our own code.
        unsafe {
            VirtualProtect(start as _, len, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), start as _, len);
        }
        patched += patched_here?;
    }
    // SAFETY: see `index_at`; `.data` is writable.
    unsafe { index_at.write(0) };
    tracing::debug!(index, patched, "static TLS: redirected");
    Ok(patched)
}

/// Rewrites each `mov r64, gs:[0x58]` in `code` (at address `at`) as
/// `call thunks[r]; nop4`. `thunks` must be within 2 GiB of `code`; if a
/// thunk is out of `rel32` reach, bails before writing that site's bytes
/// (sites patched earlier in `code` stay patched).
fn patch(code: &mut [u8], at: usize, thunks: usize) -> Result<usize> {
    let mut count = 0;
    let mut i = 0;
    while i + LOAD_LEN <= code.len() {
        let c = &code[i..i + LOAD_LEN];
        let rex = c[1];
        let reg = usize::from((c[3] >> 3) & 7) | if rex & 4 != 0 { 8 } else { 0 };
        // shortcut: a byte match, not a decode. In the title all
        // 53,246 hits are instruction starts and none is missed (checked
        // against a full disassembly); decode .text if a title shows one.
        if c[0] == 0x65
            && (rex == 0x48 || rex == 0x4C)
            && c[2] == 0x8B
            && c[3] & 0xC7 == 0x04
            && c[4..] == [0x25, 0x58, 0, 0, 0]
            && reg != 4
        {
            let rel = (thunks + reg * THUNK_SIZE) as i64 - (at + i + 5) as i64;
            let Ok(rel) = i32::try_from(rel) else {
                bail!("TLS thunk out of rel32 reach");
            };
            code[i] = 0xE8;
            code[i + 1..i + 5].copy_from_slice(&rel.to_le_bytes());
            code[i + 5..i + 9].copy_from_slice(&[0x0F, 0x1F, 0x40, 0x00]);
            count += 1;
            i += LOAD_LEN;
        } else {
            i += 1;
        }
    }
    Ok(count)
}

/// Fills `block` with one thunk per register: `mov r, gs:[0x58];
/// lea r, [r + index * 8]; ret` (flags untouched, like the load it replaces).
fn thunks(block: *mut u8, index: u32) -> Result<usize> {
    let disp = (index * 8).to_le_bytes();
    for reg in 0..16u8 {
        let (r, low) = (reg >> 3, reg & 7);
        let mut code = vec![0x65, 0x48 | r << 2, 0x8B, low << 3 | 4, 0x25, 0x58, 0, 0, 0];
        code.extend([0x48 | r << 2 | r, 0x8D, 0x80 | low << 3 | low]);
        if low == 4 {
            code.push(0x24); // SIB: [r12 + disp32]
        }
        code.extend(disp);
        code.push(0xC3);
        // SAFETY: `block` holds 16 thunks and is still writable.
        unsafe {
            std::ptr::copy_nonoverlapping(
                code.as_ptr(),
                block.add(usize::from(reg) * THUNK_SIZE),
                code.len(),
            )
        };
    }
    let mut old = 0;
    // SAFETY: `block` is our allocation of one page.
    if unsafe { VirtualProtect(block as _, 4096, PAGE_EXECUTE_READ, &mut old) } == 0 {
        bail!(
            "VirtualProtect(TLS thunks) failed: {}",
            std::io::Error::last_os_error()
        );
    }
    // The block now contains executable code; flush it before the first call.
    unsafe {
        FlushInstructionCache(GetCurrentProcess(), block as _, 4096);
    }
    Ok(block as usize)
}

/// One writable page within `rel32` reach of `[base, base + size)`. Leaked:
/// title code calls into it for the life of the process (these thunks, and
/// the blocks of `crate::detour`).
pub(crate) fn near(base: usize, size: usize) -> Result<*mut u8> {
    near_block(base, size, 4096)
}

/// Address space held next to the main image from the moment it is
/// mapped, from which [`near_block`] hands out pages before it searches.
/// Everything the process maps later (heaps, the driver's, the title's own
/// memory) can fill the 2 GiB around the image before all hooks are in;
/// their pages then come from here, not from a search that may find
/// nothing (`NoRoom`) or probe thousands of addresses first. Pages are
/// also packed 4 KiB at a time, not one 64 KiB granule each.
///
/// Ported from MrEikka/jaxe c3a9cd2 (GPL-3.0-or-later).
static RESERVE: std::sync::Mutex<Reserve> = std::sync::Mutex::new(Reserve {
    start: 0,
    end: 0,
    used: 0,
});

/// How much address space [`reserve_near`] holds (reserved only: nothing
/// is committed until a page is handed out).
const RESERVE_LEN: usize = 32 << 20;

/// Address space reserved as `[start, end)`, of which the first `used`
/// bytes are handed out. Empty (`start` 0) when nothing is held.
struct Reserve {
    start: usize,
    end: usize,
    used: usize,
}

impl Reserve {
    /// Commits `len` bytes (whole pages) of the held space, if they are
    /// left and lie within `rel32` reach of `[base, base + size)`: the
    /// search's reach, 1 GiB each side of the image.
    fn take(&mut self, base: usize, size: usize, len: usize) -> Option<*mut u8> {
        let at = self.start + self.used;
        let room = len.next_multiple_of(4096);
        let fits = self.start != 0
            && at + room <= self.end
            && at >= base.saturating_sub(1 << 30)
            && at + room <= base + size + (1 << 30);
        if !fits {
            return None;
        }
        // SAFETY: pages of our own reservation, not handed out before.
        let p = unsafe { VirtualAlloc(at as *const c_void, room, MEM_COMMIT, PAGE_READWRITE) };
        if p.is_null() {
            return None;
        }
        self.used += room;
        Some(p.cast())
    }
}

/// Reserves (commits nothing) [`RESERVE_LEN`] bytes near the image at
/// `[base, base + size)` for [`near_block`]. Called right after the image
/// is mapped, before anything else takes the space around it. Without
/// room nothing is held and pages are searched for as before.
pub(crate) fn reserve_near(base: usize, size: usize) {
    if size >= 1 << 30 {
        return;
    }
    match search(base, size, RESERVE_LEN, MEM_RESERVE, PAGE_NOACCESS) {
        Ok(p) => {
            let start = p as usize;
            *RESERVE.lock().unwrap_or_else(|e| e.into_inner()) = Reserve {
                start,
                end: start + RESERVE_LEN,
                used: 0,
            };
            tracing::debug!(
                at = format_args!("{p:p}"),
                "image: room for our pages held near it"
            );
        }
        Err(e) => tracing::warn!("image: no room held near it for our pages: {e}"),
    }
}

/// `len` writable, zeroed bytes within `rel32` reach of `[base, base +
/// size)`, leaked like [`near`]'s page: from the room held near the main
/// image ([`reserve_near`]) when it is in reach and has some left, else
/// from a free spot searched for.
pub(crate) fn near_block(base: usize, size: usize, len: usize) -> Result<*mut u8> {
    // The search spans 1 GiB each side, so every call site stays in reach.
    if size >= 1 << 30 {
        bail!("image too large for a page of ours within rel32 reach");
    }
    if let Some(p) = RESERVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take(base, size, len)
    {
        return Ok(p);
    }
    search(base, size, len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
}

/// The first free `len` bytes found within 1 GiB of `[base, base + size)`,
/// allocated as `kind` with `protect`.
fn search(base: usize, size: usize, len: usize, kind: u32, protect: u32) -> Result<*mut u8> {
    const GRANULE: usize = 0x1_0000;
    let above = (base + size).next_multiple_of(GRANULE);
    for k in 0..(1usize << 14) {
        for hint in [
            base.checked_sub(len.next_multiple_of(GRANULE) + k * GRANULE),
            Some(above + k * GRANULE),
        ] {
            let Some(hint) = hint else { continue };
            // SAFETY: a fresh allocation at a free address, or null.
            let p = unsafe { VirtualAlloc(hint as *const c_void, len, kind, protect) };
            if !p.is_null() {
                return Ok(p.cast());
            }
        }
    }
    bail!("no free page near the image")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `mov rax, gs:[0x58]` (REX.W), the load `patch` rewrites.
    const LOAD: [u8; LOAD_LEN] = [0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0, 0, 0];

    fn buffer() -> Vec<u8> {
        let mut code = vec![0xCC; 16];
        code[..LOAD_LEN].copy_from_slice(&LOAD);
        code
    }

    /// Pages come from the room held near an image, in reach of it, each
    /// new; an image out of reach, or a block larger than what is left,
    /// gets none. A room of its own, so pages other tests free are never
    /// carved from the shared one (ported from MrEikka/jaxe c3a9cd2,
    /// GPL-3.0-or-later).
    #[test]
    fn near_pages_come_from_the_room_held() {
        // A stand-in image: this function's code.
        let base = near_pages_come_from_the_room_held as *const () as usize;
        let len = 1 << 20;
        let start = search(base, 0x1000, len, MEM_RESERVE, PAGE_NOACCESS).unwrap() as usize;
        let mut room = Reserve {
            start,
            end: start + len,
            used: 0,
        };
        let a = room.take(base, 0x1000, 100).unwrap() as usize;
        let b = room.take(base, 0x1000, 0x1_0000).unwrap() as usize;
        for p in [a, b] {
            assert!((start..start + len).contains(&p), "{p:#x} in the room");
            assert!(p.abs_diff(base) < 1 << 31, "in rel32 reach");
        }
        assert_eq!(b, a + 4096, "whole pages, not handed out twice");
        // SAFETY: committed read-write by `take`.
        unsafe { (a as *mut u8).write(1) };
        assert!(room.take(base, 0x1000, len).is_none(), "more than is left");
        assert!(
            room.take(base.wrapping_add(8 << 30), 0x1000, 4096)
                .is_none(),
            "out of reach"
        );
        let empty = Reserve {
            start: 0,
            end: 0,
            used: 0,
        }
        .take(base, 0x1000, 4096);
        assert!(empty.is_none(), "nothing held");
    }

    #[test]
    fn patch_rewrites_load_within_reach() {
        let at = 0x0000_7FF6_8000_0000;
        let thunks = 0x0000_7FF6_9000_0000;
        let mut code = buffer();
        let count = patch(&mut code, at, thunks).unwrap();
        assert_eq!(count, 1);
        assert_eq!(code[0], 0xE8);
        let rel = (thunks + 0 * THUNK_SIZE) as i64 - (at + 5) as i64;
        assert_eq!(code[1..5], i32::try_from(rel).unwrap().to_le_bytes());
        assert_eq!(code[5..9], [0x0F, 0x1F, 0x40, 0x00]);
    }

    #[test]
    fn patch_bails_without_writing_when_thunk_out_of_reach() {
        let at = 0x0000_7FF6_8000_0000;
        let thunks = 0x0000_01A0_0000_0000; // |rel| > 2^31
        let mut code = buffer();
        let before = code.clone();
        let err = patch(&mut code, at, thunks).unwrap_err();
        assert!(err.to_string().contains("rel32"), "{err}");
        assert_eq!(code, before, "code must be untouched on bail");
    }

    #[test]
    fn same_code_takes_a_load_as_it_is_or_as_redirected() {
        // `push rbx ; mov rdx, gs:[0x58] ; ret`
        let expected = [0x53, 0x65, 0x48, 0x8B, 0x14, 0x25, 0x58, 0, 0, 0, 0xC3];
        assert!(same_code(&expected, &expected));
        let mut live = expected;
        assert_eq!(patch(&mut live, 0x1000, 0x2000).unwrap(), 1);
        assert_ne!(live, expected);
        assert!(
            same_code(&live, &expected),
            "the redirected load is the same code"
        );
        let mut other = live;
        other[10] = 0xCC;
        assert!(
            !same_code(&other, &expected),
            "a byte outside the load differs"
        );
        assert!(!same_code(&live[..10], &expected));
    }
}
