//! A take from one of the title's element pools that comes back empty
//! instead of trapping (`VICTORYX_POOL_EMPTY_SOFT`).
//!
//! The take (title+0xC3_2580) pops the pool's lock-free free list and makes
//! an element in the slot. When the list is empty (head 0x1FFFE) or the
//! pool's storage was never made, it runs the `int3` at title+0xC3_2642 and
//! the process ends with `0x80000003`. Its other way out, taken for a key it
//! does not know, returns 0, and every caller already tests for that: the
//! four calls at title+0x66_5418, +0x66_55F4, +0x1BD_8CCD and +0x549_D228
//! test the result before they touch it, and the one that hands it on
//! (title+0x1BD_8C90) has a caller (+0x1BD_8C2A) that tests it too. So the
//! trap becomes a short jump to that return: what the console reaches does
//! not change, and a path that ended the run becomes one the title handles.
//!
//! The take is also detoured to count the empty returns that met a full or
//! unbacked pool, said at the 1st, 2nd, 4th, 8th and so on with the pool's
//! count and elements in use, since nothing else would show them.
//!
//! Nothing is placed unless both sites hold the bytes the table names.
//!
//! Ported from larp-more-better/larp-more-better 2f3d9c9
//! (`apps/larp/src/poolfull.rs`, GPL-3.0-or-later).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use vx_game::hooks::PoolFull;

struct At {
    base: usize,
    pool: PoolFull,
}

static AT: OnceLock<At> = OnceLock::new();
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static EMPTY_TAKES: AtomicU64 = AtomicU64::new(0);

/// `take(kind, source, key, flag, extra) -> element or 0`: four register
/// arguments and one on the stack (`[rsp+80h]` behind its frame).
type Take = extern "system" fn(u32, usize, *const usize, usize, u32) -> usize;

/// The pool's header as the take reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    storage: usize,
    count: u32,
    in_use: u32,
    head: u32,
}

/// Why a take came back empty, when the pool is the reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    Full { count: u32, in_use: u32 },
    Unbacked { count: u32 },
}

impl Why {
    fn of(h: Header, empty: u32) -> Option<Self> {
        if h.storage == 0 {
            Some(Self::Unbacked { count: h.count })
        } else if h.head == empty {
            Some(Self::Full { count: h.count, in_use: h.in_use })
        } else {
            None
        }
    }

    fn text(self) -> String {
        match self {
            Self::Full { count, in_use } => format!("every element taken ({in_use} in use of {count})"),
            Self::Unbacked { count } => format!("the pool's storage for {count} elements was never made"),
        }
    }
}

/// `VICTORYX_POOL_EMPTY_SOFT`: on unless `0` or an off word.
fn enabled(value: Option<&str>) -> bool {
    !matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
}

/// The header of the pool the global at `global` points at, or `None`
/// before the pool is made.
///
/// # Safety
/// `global` is a readable pointer-sized global, and a pool it points at has
/// the layout `p` gives.
unsafe fn header(global: usize, p: &PoolFull) -> Option<Header> {
    // SAFETY: the caller's.
    let pool = unsafe { (global as *const usize).read_volatile() };
    if pool == 0 {
        return None;
    }
    // SAFETY: the caller's: the pool object's fields.
    let u32_at = |offset: usize| unsafe { ((pool + offset) as *const u32).read_volatile() };
    Some(Header {
        // SAFETY: as above.
        storage: unsafe { ((pool + p.storage_at) as *const usize).read_volatile() },
        count: u32_at(p.count_at),
        in_use: u32_at(p.in_use_at),
        head: u32_at(p.head_at),
    })
}

fn note_empty() {
    let Some(at) = AT.get() else { return };
    // SAFETY: the title's global of this build's table, in the mapped image.
    let Some(h) = (unsafe { header(at.base + at.pool.pool, &at.pool) }) else { return };
    let Some(why) = Why::of(h, at.pool.empty) else { return };
    let n = EMPTY_TAKES.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::warn!(
            "pool full: a take from the title's pool (title+{:#x}) came back empty instead of trapping: {}; {n} so far",
            at.pool.pool,
            why.text(),
        );
    }
}

extern "system" fn take(kind: u32, source: usize, key: *const usize, flag: usize, extra: u32) -> usize {
    // SAFETY: the take as it was, published before the detour was placed.
    let original: Take = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let got = original(kind, source, key, flag, extra);
    // A null key (or one whose first word is 0) returns 0 by design.
    // SAFETY: the title's key, read as the take itself read it.
    if got == 0 && !key.is_null() && unsafe { key.read() } != 0 {
        note_empty();
    }
    got
}

/// What was placed.
#[derive(Debug, PartialEq, Eq)]
enum Placed {
    Nothing(String),
    TrapOnly(String),
    TrapAndCount,
}

/// Compares both sites, publishes [`AT`], turns the trap, then detours the
/// take. A byte that differs places nothing; a failed detour keeps the
/// turned trap, which stands alone, without the count.
fn place(
    take_bytes: &[u8],
    trap_bytes: &[u8],
    p: &PoolFull,
    publish: impl FnOnce(),
    turn_trap: impl FnOnce() -> Result<(), String>,
    detour_take: impl FnOnce() -> Result<(), String>,
) -> Placed {
    if take_bytes != p.take.entry {
        return Placed::Nothing(format!("title+{:#x} (the take) is not the code the table names", p.take.rva));
    }
    if trap_bytes != p.trap.old {
        return Placed::Nothing(format!("title+{:#x} (the trap) is not the code the table names", p.trap.rva));
    }
    publish();
    if let Err(e) = turn_trap() {
        return Placed::Nothing(format!("the trap at title+{:#x} not turned: {e}", p.trap.rva + 7));
    }
    match detour_take() {
        Ok(()) => Placed::TrapAndCount,
        Err(e) => Placed::TrapOnly(format!("the take at title+{:#x} not detoured: {e}", p.take.rva)),
    }
}

/// Turns the pool take's trap into its empty return and counts the empty
/// takes, in the image at `base`, if it is the build the table is for.
/// Call before the title runs.
pub fn install(hash: &str, base: usize) {
    if !enabled(std::env::var("VICTORYX_POOL_EMPTY_SOFT").ok().as_deref()) {
        tracing::info!("pool full: an empty take still traps (VICTORYX_POOL_EMPTY_SOFT=0)");
        return;
    }
    let Some(p) = vx_game::hooks::hooks(hash).and_then(|h| h.pool_full) else {
        tracing::debug!("hook: none for this build (pool full)");
        return;
    };
    // SAFETY: offsets of this exact image's code, mapped at `base`.
    let (take_bytes, trap_bytes) = unsafe {
        (
            std::slice::from_raw_parts((base + p.take.rva) as *const u8, p.take.entry.len()),
            std::slice::from_raw_parts((base + p.trap.rva) as *const u8, p.trap.old.len()),
        )
    };
    let placed = place(
        take_bytes,
        trap_bytes,
        &p,
        || {
            let _ = AT.set(At { base, pool: p });
        },
        // SAFETY: whole instructions of this image, compared by `patch`; no
        // title code runs yet.
        || unsafe { vx_loader::patch(base + p.trap.rva, p.trap.old, p.trap.new) }.map_err(|e| e.to_string()),
        || {
            // SAFETY: the take's first whole instructions (pushes, no branch
            // target), and a hook of its signature; no title code runs yet.
            unsafe { vx_loader::detour(base + p.take.rva, p.take.entry, p.take.rip_relative, take as *const () as usize, &ORIGINAL) }
                .map_err(|e| e.to_string())
        },
    );
    match placed {
        Placed::TrapAndCount => {
            tracing::info!("pool full: a spent pool's take returns empty instead of trapping; empty takes are counted")
        }
        Placed::TrapOnly(why) => {
            tracing::warn!("pool full: a spent pool's take returns empty instead of trapping, but {why}; empty takes are not counted")
        }
        Placed::Nothing(why) => tracing::warn!("pool full: {why}; a spent pool's take still traps"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> PoolFull {
        vx_game::hooks::hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|h| h.pool_full)
            .expect("the retail build's pool")
    }

    #[test]
    fn the_switch_is_on_unless_turned_off() {
        assert!(enabled(None));
        assert!(enabled(Some("1")));
        assert!(enabled(Some("")));
        assert!(!enabled(Some("0")));
        assert!(!enabled(Some(" off ")));
    }

    #[test]
    fn why_tells_a_full_pool_from_an_unbacked_one() {
        let h = Header { storage: 0x1000, count: 8, in_use: 8, head: 0x1_FFFE };
        assert_eq!(Why::of(h, 0x1_FFFE), Some(Why::Full { count: 8, in_use: 8 }));
        assert_eq!(Why::of(Header { storage: 0, ..h }, 0x1_FFFE), Some(Why::Unbacked { count: 8 }));
        assert_eq!(Why::of(Header { head: 3, ..h }, 0x1_FFFE), None);
        assert!(Why::Full { count: 8, in_use: 8 }.text().contains("8 in use of 8"));
    }

    #[test]
    fn the_header_is_read_from_the_pool_the_global_names() {
        let p = table();
        let mut pool = [0u64; 8];
        pool[0] = 0xABC0;
        pool[1] = 0x0000_0010_0000_0130;
        pool[2] = 7;
        pool[4] = 0x0004_0000_0001_FFFE;
        let global = pool.as_mut_ptr() as usize;
        let none = 0usize;
        // SAFETY: globals of ours naming a pool of ours, or nothing.
        let got = unsafe { header(&raw const global as usize, &p) };
        assert_eq!(got, Some(Header { storage: 0xABC0, count: 0x10, in_use: 7, head: 0x1_FFFE }));
        assert_eq!(unsafe { header(&raw const none as usize, &p) }, None);
    }

    #[test]
    fn retail_bytes_place_both_in_order_and_publish_first() {
        let p = table();
        let steps = std::cell::RefCell::new(Vec::new());
        let placed = place(
            p.take.entry,
            p.trap.old,
            &p,
            || steps.borrow_mut().push("publish"),
            || {
                steps.borrow_mut().push("trap");
                Ok(())
            },
            || {
                steps.borrow_mut().push("detour");
                Ok(())
            },
        );
        assert_eq!(placed, Placed::TrapAndCount);
        assert_eq!(*steps.borrow(), ["publish", "trap", "detour"]);
    }

    #[test]
    fn other_bytes_at_either_site_place_nothing() {
        let p = table();
        let mut take = p.take.entry.to_vec();
        take[0] ^= 1;
        let mut trap = p.trap.old.to_vec();
        trap[2] = 0x90;
        // Already turned (a second install) is other bytes too.
        for (take_bytes, trap_bytes) in [(&take[..], p.trap.old), (p.take.entry, &trap[..]), (p.take.entry, p.trap.new)] {
            let steps = std::cell::RefCell::new(Vec::<&str>::new());
            let placed = place(
                take_bytes,
                trap_bytes,
                &p,
                || steps.borrow_mut().push("publish"),
                || {
                    steps.borrow_mut().push("trap");
                    Ok(())
                },
                || {
                    steps.borrow_mut().push("detour");
                    Ok(())
                },
            );
            assert!(matches!(placed, Placed::Nothing(_)), "{placed:?}");
            assert!(steps.borrow().is_empty());
        }
    }

    #[test]
    fn a_failed_detour_keeps_the_turned_trap_and_a_failed_turn_stops_there() {
        let p = table();
        let placed = place(p.take.entry, p.trap.old, &p, || {}, || Ok(()), || Err("no room".into()));
        assert!(matches!(placed, Placed::TrapOnly(ref why) if why.contains("no room")), "{placed:?}");
        let detoured = std::cell::Cell::new(false);
        let placed = place(
            p.take.entry,
            p.trap.old,
            &p,
            || {},
            || Err("protect".into()),
            || {
                detoured.set(true);
                Ok(())
            },
        );
        assert!(matches!(placed, Placed::Nothing(ref why) if why.contains("protect")), "{placed:?}");
        assert!(!detoured.get());
    }

    /// The turned window, run in a take of the title's shape reduced to
    /// what the window needs: an empty pool branches to the trap, a full
    /// one to the epilogue with its element.
    mod run {
        use super::*;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        /// Where the table's ten bytes lie, and the epilogue their
        /// `jmp rel32` (`E9 A6 00 00 00`, after `xor edi, edi`) lands on.
        const WINDOW: usize = 0x11;
        const DONE: usize = WINDOW + 7 + 0xA6;

        /// `take(element) -> element or 0`:
        ///
        /// ```text
        /// 00  mov rdi, rcx
        /// 03  test rcx, rcx
        /// 06  je WINDOW+7          ; no element: the trap
        /// 0C  jmp DONE
        /// 11  WINDOW               ; xor edi, edi; jmp DONE; int3; xor edi, edi
        /// ..  int3
        /// DONE mov rax, rdi; ret
        /// ```
        fn fixture(window: &[u8]) -> Vec<u8> {
            let mut code = vec![0xCCu8; DONE + 4];
            code[..6].copy_from_slice(&[0x48, 0x89, 0xCF, 0x48, 0x85, 0xC9]);
            code[6..8].copy_from_slice(&[0x0F, 0x84]);
            code[8..12].copy_from_slice(&((WINDOW + 7 - 12) as i32).to_le_bytes());
            code[12] = 0xE9;
            code[13..17].copy_from_slice(&((DONE - 17) as i32).to_le_bytes());
            code[WINDOW..WINDOW + window.len()].copy_from_slice(window);
            code[DONE..].copy_from_slice(&[0x48, 0x89, 0xF8, 0xC3]);
            code
        }

        /// Runs the fixture with its window turned by `vx_loader::patch`, as
        /// `install` does.
        fn take_turned(element: usize) -> usize {
            let p = table();
            let code = fixture(p.trap.old);
            assert_eq!(code[WINDOW + 7], 0xCC, "unturned, the empty branch lands on the trap");
            // SAFETY: a page of ours, written, turned, run and released.
            unsafe {
                let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
                assert!(!page.is_null());
                std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
                vx_loader::patch(page as usize + WINDOW, p.trap.old, p.trap.new).expect("the window holds the old bytes");
                let run: extern "system" fn(usize) -> usize = std::mem::transmute(page);
                let got = run(element);
                VirtualFree(page.cast(), 0, MEM_RELEASE);
                got
            }
        }

        #[test]
        fn a_turned_trap_returns_empty_and_an_element_still_comes_back() {
            assert_eq!(take_turned(0), 0);
            assert_eq!(take_turned(0x1234_5670), 0x1234_5670);
        }
    }
}
