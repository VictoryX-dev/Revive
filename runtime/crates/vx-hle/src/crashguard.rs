//! Guards in the title's code against objects the PC's memory no longer
//! holds as the console's would (`VICTORYX_CHILD_GUARD`), and against an
//! object the title frees twice (`VICTORYX_SR_DESTROY_GUARD`, [`install_sr_destroy`]).
//!
//! A composite entity (children in an array at +0x170, their count at
//! +0x16C) passes its state on to each child with a virtual call
//! (title+0xDA_B0F1, `call [rax+28h]`, `rax = [child]`) and later asks each
//! child what it is (title+0xDA_B162 and on, `call [rax+90h]`). When a
//! child's first eight bytes are zero (the object is gone and its memory
//! given back and cleared, which on the console, where freed memory keeps
//! its contents, does not show) both read a null vtable and the title faults
//! reading 0x28. Such a child is skipped instead: nothing is called on it and
//! nothing written to it. A child with a vtable gets the very same call.
//!
//! Every site's bytes are compared with the retail build's before anything
//! is written; another build places nothing.
//!
//! Ported from larp-more-better/larp-more-better 2f3d9c9
//! (`crates/larp-hle/src/crashguard.rs`, and of `crates/larp-hle/src/rtultra.rs`
//! its destroy guard alone; GPL-3.0-or-later).

/// The one build whose bytes these are.
const KNOWN_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// `mov rax, [r15]; call [rax+28h]`, in the loop that passes state on.
const PASS_ON: usize = 0x00DA_B0EE;
const PASS_ON_OLD: [u8; 6] = [0x49, 0x8B, 0x07, 0xFF, 0x50, 0x28];
/// In its place (called, so the return address is the instruction after
/// the site): a child with a null vtable returns to the loop's test at
/// title+0xDA_B11F, past the copy of the state into it; any other jumps to
/// its function, which so returns where the title's call would have.
///
/// ```text
///     mov  rax, [r15]
///     test rax, rax
///     jz   skip
///     jmp  [rax+28h]
/// skip:
///     add  qword [rsp], 2Ch
///     ret
/// ```
const PASS_ON_STUB: [u8; 17] = [
    0x49, 0x8B, 0x07, 0x48, 0x85, 0xC0, 0x74, 0x03, 0xFF, 0x60, 0x28, 0x48, 0x83, 0x04, 0x24, 0x2C, 0xC3,
];

/// `mov edx, 1D458290h`, before the first of the three questions put to
/// each child (`call [rax+90h]` at title+0xDA_B162).
const ASK: usize = 0x00DA_B157;
const ASK_OLD: [u8; 5] = [0xBA, 0x90, 0x82, 0x45, 0x1D];
/// In its place: a child with a null vtable returns to title+0xDA_B196,
/// the next child; any other gets the `mov` and goes on.
///
/// ```text
///     cmp  qword [rdi], 0
///     je   skip
///     mov  edx, 1D458290h
///     ret
/// skip:
///     add  qword [rsp], 3Ah
///     ret
/// ```
const ASK_STUB: [u8; 18] = [
    0x48, 0x83, 0x3F, 0x00, 0x74, 0x06, 0xBA, 0x90, 0x82, 0x45, 0x1D, 0xC3, 0x48, 0x83, 0x04, 0x24, 0x3A, 0xC3,
];

/// Whether a switch is on: unless `0` or an off word.
fn on(value: Option<&str>) -> bool {
    !matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
}

/// Places the child guard (`VICTORYX_CHILD_GUARD`, on unless `0`).
///
/// # Safety
/// `base` is the mapped title image of the build `blake3_hex` names, and no
/// title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !on(std::env::var("VICTORYX_CHILD_GUARD").ok().as_deref()) {
        tracing::info!("child guard: off (VICTORYX_CHILD_GUARD=0)");
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(KNOWN_BLAKE3) {
        tracing::debug!("child guard: none for this build");
        return;
    }
    // SAFETY: the caller's; `call_stub` compares each site's bytes with the
    // retail build's before it writes, and the stubs keep every register
    // the loop reads after them.
    let pass_on = unsafe { vx_loader::call_stub(base + PASS_ON, &PASS_ON_OLD, &PASS_ON_STUB) };
    // SAFETY: as above.
    let ask = unsafe { vx_loader::call_stub(base + ASK, &ASK_OLD, &ASK_STUB) };
    match (pass_on, ask) {
        (Ok(()), Ok(())) => tracing::info!("child guard: a child entity with no vtable is skipped"),
        (a, b) => tracing::warn!(pass_on = ?a, ask = ?b, "child guard: not placed at both sites"),
    }
}

/// The stochastic reflections' destroy (`sr_destroy`, title+0x358_D170):
/// for each of three slots it frees the reflection tiles' buffer of list A
/// (title+0x876_E640) and of list B (+0x876_E680) with the buffer free, and
/// their views (+0x876_E660, +0x876_E6A0) with the view free, then clears
/// the four. When a setting change or a reset left list A naming the very
/// same object as list B (seen with global illumination at Ultra), the
/// second free is of freed memory, and the title crashes there or later.
const SR_DESTROY: usize = 0x0358_D170;
/// Its first instructions: six pushes and `sub rsp, 28h`.
const SR_DESTROY_ENTRY: [u8; 16] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28,
];
/// The pairs of lists (A, B) whose slots are freed alike, three slots of a
/// pointer each.
const TILE_LISTS: [(usize, usize); 2] = [(0x0876_E640, 0x0876_E680), (0x0876_E660, 0x0876_E6A0)];
const SLOTS: usize = 3;

static SR_BASE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static SR_CLEARED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Clears every slot of list A that names the same object as list B's,
/// so that object is freed once (by B); `A` and `B` are read and written
/// through `slot` (list, index). Returns how many were cleared.
fn clear_aliases(mut slot: impl FnMut(usize, usize, Option<u64>) -> u64) -> u32 {
    let mut cleared = 0;
    for (a, b) in TILE_LISTS {
        for k in 0..SLOTS {
            let first = slot(a, k, None);
            if first != 0 && first == slot(b, k, None) {
                slot(a, k, Some(0));
                cleared += 1;
            }
        }
    }
    cleared
}

/// At the destroy's entry, on the thread that runs it.
unsafe extern "C" fn sr_destroying(_: *mut vx_loader::callhook::Regs) {
    use std::sync::atomic::Ordering::Relaxed;
    let base = SR_BASE.load(Relaxed);
    let cleared = clear_aliases(|list, k, write| {
        let at = (base + list + k * 8) as *mut u64;
        // SAFETY: globals of the retail image's data, the destroy's own,
        // read and written on the thread about to free what they name.
        unsafe {
            match write {
                Some(value) => {
                    at.write_volatile(value);
                    value
                }
                None => at.read_volatile(),
            }
        }
    });
    if cleared > 0 && SR_CLEARED.fetch_add(1, Relaxed) < 4 {
        tracing::info!(cleared, "subrender destroy guard: a reflection tile object named twice is freed once");
    }
}

/// Places the subrender destroy guard (`VICTORYX_SR_DESTROY_GUARD`, on
/// unless `0`).
///
/// # Safety
/// `base` is the mapped title image of the build `blake3_hex` names, and no
/// title thread runs yet.
pub unsafe fn install_sr_destroy(blake3_hex: &str, base: usize) {
    if !on(std::env::var("VICTORYX_SR_DESTROY_GUARD").ok().as_deref()) {
        tracing::info!("subrender destroy guard: off (VICTORYX_SR_DESTROY_GUARD=0)");
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(KNOWN_BLAKE3) {
        tracing::debug!("subrender destroy guard: none for this build");
        return;
    }
    SR_BASE.store(base, std::sync::atomic::Ordering::Relaxed);
    // SAFETY: the caller's; `hook_entry` compares the entry's bytes (whole,
    // position-independent instructions no branch enters) first.
    match unsafe { vx_loader::callhook::hook_entry(base + SR_DESTROY, &SR_DESTROY_ENTRY, sr_destroying) } {
        Ok(()) => tracing::info!("subrender destroy guard: an object both reflection tile lists name is freed once"),
        Err(e) => tracing::warn!("subrender destroy guard: not placed ({e})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guard_is_on_unless_turned_off() {
        assert!(on(None));
        assert!(on(Some("")));
        assert!(on(Some("1")));
        assert!(!on(Some("0")));
        assert!(!on(Some(" off ")));
    }

    #[test]
    fn the_stubs_skip_to_where_the_title_goes_on() {
        // The pass-on site's call returns to +5 (a no-op fills the sixth
        // byte); the skip goes on at the loop's test.
        assert_eq!(PASS_ON + 5 + usize::from(PASS_ON_STUB[15]), 0x00DA_B11F);
        assert_eq!(PASS_ON_STUB[..3], PASS_ON_OLD[..3]);
        assert_eq!(PASS_ON_STUB[8..11], [0xFF, 0x60, 0x28], "a jump through the same slot");
        // The question's site is exactly the call's five bytes; the skip goes
        // on at the next child.
        assert_eq!(ASK + 5 + usize::from(ASK_STUB[16]), 0x00DA_B196);
        assert_eq!(ASK_STUB[6..11], ASK_OLD);
        assert_eq!(PASS_ON_STUB.last(), Some(&0xC3));
        assert_eq!(ASK_STUB.last(), Some(&0xC3));
    }

    /// Only a slot of list A equal to list B's and not null is cleared;
    /// list B, which frees it, is never touched.
    #[test]
    fn only_aliased_slots_of_list_a_are_cleared() {
        let mut lists = std::collections::HashMap::new();
        for (i, (a, b)) in TILE_LISTS.into_iter().enumerate() {
            let i = i as u64 * 0x100;
            lists.insert(a, [0x1000 + i, 0, 0x3000 + i]);
            lists.insert(b, [0x1000 + i, 0, 0x3333 + i]);
        }
        let before = lists.clone();
        let cleared = clear_aliases(|list, k, write| {
            let slot = &mut lists.get_mut(&list).expect("a list of the table")[k];
            if let Some(value) = write {
                *slot = value;
            }
            *slot
        });
        assert_eq!(cleared, 2, "slot 0 of each pair; slot 1 is null in both, slot 2 differs");
        for (a, b) in TILE_LISTS {
            assert_eq!(lists[&a], [0, 0, before[&a][2]]);
            assert_eq!(lists[&b], before[&b]);
        }
    }

    /// The pairs are the ones the destroy frees alike: the buffers' lists
    /// and the views' lists, each B 0x40 past its A.
    #[test]
    fn the_pairs_are_buffers_with_buffers_and_views_with_views() {
        assert_eq!(TILE_LISTS.map(|(a, b)| b - a), [0x40, 0x40]);
        assert_eq!(TILE_LISTS[1].0 - TILE_LISTS[0].0, 0x20);
        assert!(SLOTS * 8 <= 0x20);
    }

    /// A page of ours holding `code`, run as `(rcx) -> rax` and released
    /// when dropped.
    struct Page(*mut u8);

    impl Page {
        fn new(code: &[u8]) -> Self {
            use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
            assert!(code.len() <= 4096);
            // SAFETY: a fresh page of ours, `code` copied into it whole.
            unsafe {
                let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
                assert!(!page.is_null());
                std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
                Self(page)
            }
        }

        fn run(&self, rcx: usize) -> u64 {
            // SAFETY: each test's code is written for this signature and
            // keeps the registers the ABI asks it to.
            let run: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(self.0) };
            run(rcx)
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            // SAFETY: the page `new` allocated, no longer run.
            unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
        }
    }

    /// The pass-on stub, run behind a call as the title's site makes it: a
    /// child with a vtable is called, one without is skipped by the right
    /// distance.
    #[test]
    fn a_null_vtable_child_is_skipped_and_others_are_called() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLED: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn pass_on(child: usize) {
            CALLED.store(child, Ordering::Relaxed);
        }
        // run(child): push r15; mov r15, rcx; call stub; <skip lands at +0x2C
        // past the call>: rax = 1 called / 2 skipped; pop r15; ret.
        //   00 41 57          push r15
        //   02 49 89 CF       mov r15, rcx
        //   05 48 83 EC 20    sub rsp, 20h
        //   09 E8 rel32       call STUB
        //   0E B8 01 00 00 00 mov eax, 1
        //   13 EB 05          jmp end (+0x1A)
        //   ...               (the skip's landing at 0x0E + 0x2C = 0x3A)
        //   3A B8 02 00 00 00 mov eax, 2
        //   3F EB D9          jmp end (0x1A)
        //   1A 48 83 C4 20    add rsp, 20h
        //   1E 41 5F          pop r15
        //   20 C3             ret
        const STUB: usize = 0x80;
        let mut code = vec![0xCCu8; STUB + PASS_ON_STUB.len()];
        code[..9].copy_from_slice(&[0x41, 0x57, 0x49, 0x89, 0xCF, 0x48, 0x83, 0xEC, 0x20]);
        code[9] = 0xE8;
        code[10..14].copy_from_slice(&((STUB - 0x0E) as i32).to_le_bytes());
        code[0x0E..0x15].copy_from_slice(&[0xB8, 0x01, 0x00, 0x00, 0x00, 0xEB, 0x05]);
        code[0x1A..0x21].copy_from_slice(&[0x48, 0x83, 0xC4, 0x20, 0x41, 0x5F, 0xC3]);
        code[0x3A..0x41].copy_from_slice(&[0xB8, 0x02, 0x00, 0x00, 0x00, 0xEB, (0x1A_i32 - 0x41) as u8]);
        code[STUB..].copy_from_slice(&PASS_ON_STUB);
        // A child: its vtable's +0x28 slot names `pass_on`.
        let mut vtable = [0usize; 8];
        vtable[5] = pass_on as *const () as usize;
        let child = [&raw const vtable as usize];
        let dead = [0usize];
        let page = Page::new(&code);
        assert_eq!(page.run(child.as_ptr() as usize), 1);
        assert_eq!(CALLED.load(Ordering::Relaxed), child.as_ptr() as usize, "called with the child in rcx");
        assert_eq!(page.run(dead.as_ptr() as usize), 2);
    }

    /// The question's stub, run behind a call as the title's site makes
    /// it: a child with a vtable gets the `mov edx` and goes on after the
    /// call, one without is skipped to the next child with `edx` untouched.
    #[test]
    fn a_null_vtable_child_is_not_asked() {
        // run(child) -> rdx << 32 | 1 asked / 2 skipped: push rdi;
        // mov rdi, rcx; xor edx, edx; call stub; <skip lands at +0x3A past
        // the call>.
        //   00 57             push rdi
        //   01 48 89 CF       mov rdi, rcx
        //   04 48 83 EC 20    sub rsp, 20h
        //   08 31 D2          xor edx, edx
        //   0A E8 rel32       call STUB
        //   0F B8 01 00 00 00 mov eax, 1
        //   14 48 C1 E2 20    shl rdx, 20h
        //   18 48 09 D0       or rax, rdx
        //   1B EB 00          jmp end (0x1D)
        //   1D 48 83 C4 20    add rsp, 20h
        //   21 5F             pop rdi
        //   22 C3             ret
        //   ...               (the skip's landing at 0x0F + 0x3A = 0x49)
        //   49 B8 02 00 00 00 mov eax, 2
        //   4E 48 C1 E2 20    shl rdx, 20h
        //   52 48 09 D0       or rax, rdx
        //   55 EB C6          jmp end (0x1D)
        const STUB: usize = 0x80;
        const ASKED: usize = 0x0F;
        const END: usize = 0x1D;
        const TAIL: [u8; 7] = [0x48, 0xC1, 0xE2, 0x20, 0x48, 0x09, 0xD0];
        let mut code = vec![0xCCu8; STUB + ASK_STUB.len()];
        code[..0x0A].copy_from_slice(&[0x57, 0x48, 0x89, 0xCF, 0x48, 0x83, 0xEC, 0x20, 0x31, 0xD2]);
        code[0x0A] = 0xE8;
        code[0x0B..ASKED].copy_from_slice(&((STUB - ASKED) as i32).to_le_bytes());
        code[ASKED..ASKED + 5].copy_from_slice(&[0xB8, 0x01, 0x00, 0x00, 0x00]);
        code[0x14..0x1B].copy_from_slice(&TAIL);
        code[0x1B..END].copy_from_slice(&[0xEB, 0x00]);
        code[END..0x23].copy_from_slice(&[0x48, 0x83, 0xC4, 0x20, 0x5F, 0xC3]);
        let skip = ASKED + usize::from(ASK_STUB[16]);
        assert_eq!(skip, 0x49);
        code[skip..skip + 5].copy_from_slice(&[0xB8, 0x02, 0x00, 0x00, 0x00]);
        code[skip + 5..skip + 12].copy_from_slice(&TAIL);
        code[skip + 12..skip + 14].copy_from_slice(&[0xEB, (END as i32 - (skip + 14) as i32) as u8]);
        code[STUB..].copy_from_slice(&ASK_STUB);
        // A child's first word is its vtable; only whether it is zero counts.
        let child = [0x1234_5678usize];
        let dead = [0usize];
        let page = Page::new(&code);
        assert_eq!(page.run(child.as_ptr() as usize), 0x1D45_8290_0000_0001, "asked, with edx = 1D458290h");
        assert_eq!(page.run(dead.as_ptr() as usize), 2, "skipped, edx untouched");
    }
}
