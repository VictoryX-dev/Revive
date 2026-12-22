//! Where the title's own threads are when it stops making frames.
//!
//! The stall observer (`vx_gpu`'s `stall`) says what *our* threads wait
//! for, and prints every thread's unwound stack only at three times
//! `VICTORYX_STALL_S` (60 s by default), once a run. Neither ties a stall to
//! title code: title functions often have no unwind data, so an unwound
//! stack stops at the first of them, and a player has usually closed the
//! game long before a minute has passed. Four of our runs ended at the
//! title's watchdog after 20 s without a frame, with nothing that said which
//! title job had stopped.
//!
//! [`sample_title_threads`] looks once at every thread of the process: it
//! stops the thread, reads its instruction pointer, its stack pointer and up
//! to [`STACK_WORDS`] words of its stack, and lets it go on. Of those words
//! it keeps the ones that point just after a call instruction in the title
//! image, the return addresses a walk without unwind data cannot find. Each
//! thread that is in title code, or has title return addresses on its
//! stack, gets one line: `title+rva` for each, with the names of the title
//! functions we know to be involved in hangs ([`KNOWN`]). The names are given
//! only when the title lock's first bytes are the known build's, checked
//! when the title is mapped: another build gets bare offsets, never a
//! wrong name.
//!
//! It costs nothing until a stall: the observer calls it once per stall,
//! after a few seconds without a frame.
//!
//! The named functions are from larp-more-better/larp-more-better 2f3d9c9
//! (GPL-3.0-or-later), whose `vehfree.rs` found a title job spinning 22 s
//! in the pool's free-list walk until the title's watchdog ended the
//! process, and from PengVIn (rad:z2K8fticzSEZb5PF9YDFk2GHY3V3b) bd66bed
//! (GPL-3.0-or-later), whose `vehicle_pool.rs` names the per-object update
//! and the title lock's acquire. Ported: the addresses and what they are;
//! the sampler is written fresh.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use windows_sys::Wdk::System::Threading::{NtQueryInformationThread, ThreadBasicInformation};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_CONTROL_AMD64, GetThreadContext, ReadProcessMemory, RtlLookupFunctionEntry,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread,
    THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::stacks::{WALK, name_of, thread_ids};

/// The stack words read from a thread's stack pointer up: 512 bytes, the
/// frames of the few innermost title functions, which is where a spinning
/// or waiting job shows.
pub const STACK_WORDS: usize = 64;

/// The title's executable image, `base..end` (0 before it is mapped). Kept
/// in plain atomics so a crash handler can read them without a lock.
static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static TITLE_END: AtomicUsize = AtomicUsize::new(0);

/// Whether the mapped title is the build [`KNOWN`]'s offsets are of: its
/// lock function's first bytes are checked when it is mapped. Another build
/// gets `title+rva` only, never a wrong name.
static NAMES_HOLD: AtomicBool = AtomicBool::new(false);

/// The title lock's first bytes in the build [`KNOWN`] is of (`push r15`,
/// `push r14`, `push rsi`, `push rdi`, `push rbp`, `push rbx`, `sub rsp,
/// 0x28`), as larp-more-better checks them before its own hook there.
const LOCK_AT: usize = 0x4b40;
const LOCK_ENTRY: [u8; 12] = [
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28,
];

/// The title exe is mapped at `base`, `size` bytes (`crate::windows::load`).
pub(crate) fn title_mapped(base: usize, size: usize) {
    TITLE_END.store(0, Relaxed);
    TITLE_BASE.store(base, Relaxed);
    TITLE_END.store(base.saturating_add(size), Relaxed);
    let mut entry = [0u8; LOCK_ENTRY.len()];
    let mut read = 0usize;
    // SAFETY: reads our own process's memory into a local, through the
    // kernel (fails where nothing is mapped instead of faulting).
    let ok = size > LOCK_AT + entry.len()
        && unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                (base + LOCK_AT) as *const c_void,
                entry.as_mut_ptr().cast(),
                entry.len(),
                &mut read,
            )
        } != 0
        && read == entry.len();
    let hold = names_hold(ok.then_some(&entry));
    NAMES_HOLD.store(hold, Relaxed);
    if !hold {
        tracing::info!(
            "title code at +{LOCK_AT:#x} is not the build the stall samples' names are for: \
             samples and crash reports give offsets only"
        );
    }
}

/// Whether `entry` (the bytes at [`LOCK_AT`], `None` if unreadable) is the
/// known build's.
fn names_hold(entry: Option<&[u8; 12]>) -> bool {
    entry == Some(&LOCK_ENTRY)
}

/// `address`'s offset in the title exe, if it lies there.
pub(crate) fn title_rva(address: usize) -> Option<usize> {
    let (base, end) = (TITLE_BASE.load(Relaxed), TITLE_END.load(Relaxed));
    (base != 0 && address >= base && address < end).then(|| address - base)
}

/// A title function we name in stall samples and crash reports.
struct Known {
    /// Its first byte's offset in the title exe.
    begin: usize,
    /// One past its last byte, when known; otherwise the function is told
    /// by the title's unwind data (the entry that covers an address begins
    /// at `begin`).
    end: Option<usize>,
    name: &'static str,
}

/// Title functions that LMB's and PengVIn's vehicle-pool fixes, and our own
/// watchdog logs, put near the title's hangs: the two-layer vehicle buffer
/// pool's allocate, free and per-object update (whose separately locked
/// steps race, larp-more-better `vehfree.rs`), and the title's
/// critical-section lock, which a thread spinning on that pool's lock sits
/// in.
const KNOWN: [Known; 4] = [
    Known {
        begin: 0x262_6830,
        end: Some(0x262_69e8),
        name: "vehicle pool alloc",
    },
    Known {
        begin: 0xad_5100,
        end: Some(0xad_5396),
        name: "vehicle pool free",
    },
    Known {
        begin: 0xbc_0380,
        end: None,
        name: "vehicle pool update",
    },
    Known {
        begin: 0x4b40,
        end: None,
        name: "title CS lock",
    },
];

/// The name of the known title function at `rva` ([`KNOWN`]), given the
/// offset of the start of the function the title's unwind data has for
/// it, if any.
fn known_at(rva: usize, function_begin: Option<usize>) -> Option<&'static str> {
    KNOWN.iter().find_map(|k| {
        let inside = match k.end {
            Some(end) => rva >= k.begin && rva < end,
            None => function_begin == Some(k.begin),
        };
        inside.then_some(k.name)
    })
}

/// The offset of the start of the title function containing `address`, by
/// the unwind data Windows registered for the title image.
fn function_begin(address: usize) -> Option<usize> {
    let base = TITLE_BASE.load(Relaxed);
    let mut image = 0u64;
    // SAFETY: looks up a registered function table entry; reads no memory
    // at `address`.
    let entry = unsafe { RtlLookupFunctionEntry(address as u64, &mut image, std::ptr::null_mut()) };
    if entry.is_null() || image as usize != base {
        return None;
    }
    // SAFETY: a non-null entry of the image's function table.
    Some(unsafe { (*entry).BeginAddress } as usize)
}

/// The name of the known title function at `address`, if it is one
/// ([`KNOWN`]). Takes no lock of ours, as the crash report's own unwind.
pub(crate) fn known_title_code(address: usize) -> Option<&'static str> {
    if !NAMES_HOLD.load(Relaxed) {
        return None;
    }
    let rva = title_rva(address)?;
    known_at(rva, function_begin(address))
}

/// ` [name]` for an address in a known title function ([`KNOWN`]), else
/// nothing: appended to a crash report's `module+rva`, so an access
/// violation or a frame inside the vehicle pool says so at once.
pub(crate) fn known_suffix(address: usize) -> String {
    known_title_code(address)
        .map(|name| format!(" [{name}]"))
        .unwrap_or_default()
}

/// `title+rva` for an address in the title exe, with its known name;
/// `module+rva` otherwise.
pub(crate) fn title_located(address: usize) -> String {
    match title_rva(address) {
        Some(rva) => match known_title_code(address) {
            Some(name) => format!("title+{rva:#x} ({name})"),
            None => format!("title+{rva:#x}"),
        },
        None => crate::crash::locate(address),
    }
}

/// Whether the eight bytes before a return address end in a call: `e8
/// rel32`, or `ff /2` with any of its operand forms (register, memory,
/// RIP-relative, with SIB and displacement). A word on the stack that
/// points into title code but not after a call is data, or a stale
/// pointer: dropped.
pub fn follows_call(before: &[u8; 8]) -> bool {
    if before[3] == 0xe8 {
        return true;
    }
    // `ff` at `8 - len`, its ModRM after it, an instruction of `len` bytes.
    (2..=7).any(|len| {
        let at = 8 - len;
        before[at] == 0xff && ff_call_len(before[at + 1], before.get(at + 2).copied()) == Some(len)
    })
}

/// The length of an `ff /2` (near indirect call) with ModRM `modrm` and,
/// if it has one, SIB byte `sib`; `None` if `modrm` is not a call's.
fn ff_call_len(modrm: u8, sib: Option<u8>) -> Option<usize> {
    let (md, reg, rm) = (modrm >> 6, (modrm >> 3) & 7, modrm & 7);
    if reg != 2 {
        return None;
    }
    if md == 3 {
        return Some(2);
    }
    let has_sib = rm == 4;
    let disp = match md {
        0 if rm == 5 => 4,
        0 if has_sib && sib? & 7 == 5 => 4,
        0 => 0,
        1 => 1,
        _ => 4,
    };
    Some(2 + usize::from(has_sib) + disp)
}

/// The words of `stack` that are return addresses into the title exe
/// (`title`), in stack order and once each. `before` reads the eight bytes
/// before an address (`None` where they cannot be read).
fn title_returns(
    stack: &[u64],
    title: std::ops::Range<usize>,
    before: impl Fn(usize) -> Option<[u8; 8]>,
) -> Vec<usize> {
    let mut found = Vec::new();
    for &word in stack {
        let address = word as usize;
        if !title.contains(&address) || found.contains(&address) {
            continue;
        }
        if before(address).is_some_and(|b| follows_call(&b)) {
            found.push(address);
        }
    }
    found
}

/// Eight bytes before `address`, read through the kernel (fails where
/// memory is missing instead of faulting).
fn bytes_before(address: usize) -> Option<[u8; 8]> {
    let mut bytes = [0u8; 8];
    let mut read = 0usize;
    // SAFETY: reads our own process's memory into a local buffer.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address.checked_sub(8)? as *const c_void,
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            &mut read,
        )
    } != 0;
    (ok && read == bytes.len()).then_some(bytes)
}

/// The title return addresses among the [`STACK_WORDS`] words from `rsp`
/// up on the calling thread's own stack (a crash report's), as `title+rva`
/// words; `None` without a title or without any.
pub(crate) fn title_returns_here(rsp: usize) -> Option<String> {
    use windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits;
    let title = TITLE_BASE.load(Relaxed)..TITLE_END.load(Relaxed);
    if title.start == 0 {
        return None;
    }
    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: writes the calling thread's stack bounds.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    if rsp < low || rsp >= high {
        return None;
    }
    let mut stack = [0u64; STACK_WORDS];
    let bytes = (high - rsp).min(STACK_WORDS * 8) & !7;
    let mut read = 0usize;
    // SAFETY: reads this thread's own stack through the kernel into a local.
    unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            rsp as *const c_void,
            stack.as_mut_ptr().cast(),
            bytes,
            &mut read,
        )
    };
    let returns = title_returns(&stack[..read / 8], title, bytes_before);
    (!returns.is_empty()).then(|| {
        returns
            .into_iter()
            .map(title_located)
            .collect::<Vec<_>>()
            .join(" ")
    })
}

/// `THREAD_BASIC_INFORMATION` (ntddk): the TEB, for the stack's bounds.
#[repr(C)]
struct BasicInfo {
    exit_status: i32,
    teb: *const usize,
    client_id: [usize; 2],
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

/// `GetThreadContext` wants a 16-byte aligned context.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

/// One look at a stopped thread.
struct Look {
    rip: u64,
    rsp: u64,
    stack: [u64; STACK_WORDS],
    words: usize,
}

/// Stops `thread`, reads its instruction and stack pointers and up to
/// [`STACK_WORDS`] words of its stack, and lets it go on. Nothing between
/// the stop and the go-on allocates or takes a lock the thread could hold;
/// the stack is read through the kernel, bounded by the TEB's stack base.
fn look(thread: HANDLE) -> Option<Look> {
    let mut info = BasicInfo {
        exit_status: 0,
        teb: std::ptr::null(),
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
    // SAFETY: writes `info`, whose layout and size are the system's.
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            (&raw mut info).cast(),
            size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || info.teb.is_null() {
        return None;
    }
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
    let mut look = Look {
        rip: 0,
        rsp: 0,
        stack: [0; STACK_WORDS],
        words: 0,
    };
    // One walker at a time: two could stop each other for good.
    let walk = WALK.lock().unwrap_or_else(|e| e.into_inner());
    if crate::threads::exiting() {
        return None;
    }
    let mut got = false;
    // SAFETY: stops, reads and restarts a thread that is not this one;
    // only system calls and stores into locals in between.
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return None;
        }
        if GetThreadContext(thread, &mut context.0) != 0 {
            got = true;
            look.rip = context.0.Rip;
            look.rsp = context.0.Rsp;
            // The stack's base (highest address) is at TEB +8.
            let mut high = 0usize;
            ReadProcessMemory(
                GetCurrentProcess(),
                info.teb.add(1).cast(),
                (&raw mut high).cast(),
                size_of::<usize>(),
                std::ptr::null_mut(),
            );
            let rsp = look.rsp as usize;
            let bytes = high.saturating_sub(rsp).min(STACK_WORDS * 8) & !7;
            let mut read = 0usize;
            if bytes > 0 {
                ReadProcessMemory(
                    GetCurrentProcess(),
                    rsp as *const c_void,
                    look.stack.as_mut_ptr().cast(),
                    bytes,
                    &mut read,
                );
            }
            look.words = read / 8;
        }
        ResumeThread(thread);
    }
    drop(walk);
    got.then_some(look)
}

/// Samples every other thread of the process once (see the module's
/// documentation) and returns a line for each thread that is in title
/// code or has title return addresses on its stack, then one that counts
/// the rest. Empty when the title exe is not mapped yet.
pub fn sample_title_threads() -> Vec<String> {
    if TITLE_BASE.load(Relaxed) == 0 {
        return Vec::new();
    }
    // SAFETY: a plain query.
    let me = unsafe { GetCurrentThreadId() };
    let ids = thread_ids(me);
    let mut lines = Vec::new();
    let mut elsewhere = 0usize;
    for id in &ids {
        // SAFETY: opens a thread of our own process.
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                *id,
            )
        };
        if thread.is_null() {
            continue;
        }
        let looked = look(thread);
        let name = name_of(thread);
        // SAFETY: we opened it.
        unsafe { CloseHandle(thread) };
        let Some(look) = looked else { continue };
        let title = TITLE_BASE.load(Relaxed)..TITLE_END.load(Relaxed);
        let returns = title_returns(&look.stack[..look.words], title, bytes_before);
        let in_title = title_rva(look.rip as usize).is_some();
        if !in_title && returns.is_empty() {
            elsewhere += 1;
            continue;
        }
        let returns: Vec<String> = returns.into_iter().map(title_located).collect();
        lines.push(format!(
            "thread {id} \"{name}\": at {} (rsp {:#x}); title returns on its stack: {}",
            title_located(look.rip as usize),
            look.rsp,
            if returns.is_empty() {
                "none".to_owned()
            } else {
                returns.join(" ")
            }
        ));
    }
    lines.push(format!(
        "{} of {} threads were in title code or had it on their stacks; {elsewhere} had neither",
        lines.len(),
        ids.len()
    ));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The eight bytes ending in `tail`, padded in front with `0x90`.
    fn ending(tail: &[u8]) -> [u8; 8] {
        let mut b = [0x90; 8];
        b[8 - tail.len()..].copy_from_slice(tail);
        b
    }

    #[test]
    fn direct_and_register_calls_are_calls() {
        // call rel32
        assert!(follows_call(&ending(&[0xe8, 1, 2, 3, 4])));
        // call rax; call r11 (41 ff d3)
        assert!(follows_call(&ending(&[0xff, 0xd0])));
        assert!(follows_call(&ending(&[0x41, 0xff, 0xd3])));
    }

    #[test]
    fn memory_calls_of_every_form_are_calls() {
        // call [rip+disp32]
        assert!(follows_call(&ending(&[0xff, 0x15, 1, 2, 3, 4])));
        // call [rax]
        assert!(follows_call(&ending(&[0xff, 0x10])));
        // call [rax+8]
        assert!(follows_call(&ending(&[0xff, 0x50, 0x08])));
        // call [rax+disp32]
        assert!(follows_call(&ending(&[0xff, 0x90, 1, 2, 3, 4])));
        // call [rsp] (SIB), [rsp+8], [rsp+disp32]
        assert!(follows_call(&ending(&[0xff, 0x14, 0x24])));
        assert!(follows_call(&ending(&[0xff, 0x54, 0x24, 0x08])));
        assert!(follows_call(&ending(&[0xff, 0x94, 0x24, 1, 2, 3, 4])));
        // call [disp32 + rcx*8] (SIB with no base: a jump table)
        assert!(follows_call(&ending(&[0xff, 0x14, 0xcd, 1, 2, 3, 4])));
    }

    #[test]
    fn other_instructions_are_not_calls() {
        assert!(!follows_call(&[0x90; 8]));
        // jmp rax (ff /4), push [rax] (ff /6), inc dword [rax] (ff /0)
        assert!(!follows_call(&ending(&[0xff, 0xe0])));
        assert!(!follows_call(&ending(&[0xff, 0x30])));
        assert!(!follows_call(&ending(&[0xff, 0x00])));
        // ff 15 whose displacement is cut short: not a whole call
        assert!(!follows_call(&ending(&[0xff, 0x15, 1, 2, 3])));
        // a call [rax+8] whose instruction would end one byte early
        assert!(!follows_call(&ending(&[0xff, 0x50, 0x08, 0x90])));
    }

    #[test]
    fn names_hold_only_for_the_known_builds_lock_entry() {
        assert!(names_hold(Some(&LOCK_ENTRY)));
        let mut other = LOCK_ENTRY;
        other[11] = 0x38; // sub rsp, 0x38: another build
        assert!(!names_hold(Some(&other)));
        assert!(!names_hold(None));
    }

    #[test]
    fn known_functions_by_range_and_by_unwind_entry() {
        assert_eq!(known_at(0x262_6830, None), Some("vehicle pool alloc"));
        assert_eq!(known_at(0x262_69e7, None), Some("vehicle pool alloc"));
        assert_eq!(known_at(0x262_69e8, None), None);
        assert_eq!(known_at(0xad_5200, None), Some("vehicle pool free"));
        // Start-only entries need the unwind data's function start.
        assert_eq!(
            known_at(0xbc_03c1, Some(0xbc_0380)),
            Some("vehicle pool update")
        );
        assert_eq!(known_at(0xbc_03c1, None), None);
        assert_eq!(known_at(0x4b52, Some(0x4b40)), Some("title CS lock"));
        assert_eq!(known_at(0x4b52, Some(0x4b00)), None);
    }

    #[test]
    fn title_returns_keep_calls_into_the_title_once_in_stack_order() {
        let title = 0x1_4000_0000..0x1_5000_0000;
        let call = ending(&[0xe8, 0, 0, 0, 0]);
        let stack = [
            0x1_4000_2000,    // after a call: kept
            0x7ff0_0000_0000, // outside the title
            0x1_4000_3000,    // not after a call: dropped
            0x1_4000_2000,    // again: once
            0x1_4800_0000,    // after a call: kept
        ];
        let found = title_returns(&stack, title, |a| {
            Some(if a == 0x1_4000_3000 { [0x90; 8] } else { call })
        });
        assert_eq!(found, vec![0x1_4000_2000, 0x1_4800_0000]);
    }

    #[test]
    fn without_a_title_nothing_is_title_code_and_nothing_is_sampled() {
        // Unit tests map no title image: no thread is stopped.
        assert_eq!(title_rva(0x1_4000_2000), None);
        assert_eq!(known_title_code(0x1_4000_4b40), None);
        assert!(sample_title_threads().is_empty());
    }

    #[test]
    fn a_look_at_another_thread_reads_its_pointers_and_stack() {
        // A parked thread of the test: stopped, read and let go on.
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let (id_tx, id_rx) = std::sync::mpsc::channel();
        let parked = std::thread::spawn(move || {
            // SAFETY: a plain query.
            id_tx.send(unsafe { GetCurrentThreadId() }).unwrap();
            rx.recv().unwrap();
        });
        let id = id_rx.recv().unwrap();
        // SAFETY: opens a thread of this process; closed below.
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                id,
            )
        };
        assert!(!thread.is_null());
        let seen = look(thread).expect("a live thread can be looked at");
        // SAFETY: we opened it.
        unsafe { CloseHandle(thread) };
        assert_ne!(seen.rip, 0);
        assert_ne!(seen.rsp, 0);
        assert!(seen.words > 0 && seen.words <= STACK_WORDS);
        tx.send(()).unwrap();
        parked.join().unwrap();
    }
}
