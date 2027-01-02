//! Constants of a script that follow the frame time.
//!
//! The interpreter has a code for each instruction and jumps through a table of pointers; some
//! codes no script uses. Two of them lead here: they put a value of [`SLOTS`] on the stack, which
//! the title's own instruction of the same length would put there as a constant. A row changes
//! that instruction and names the slot. Once a frame, before the scripts run, the slots of the
//! scripts loaded so far get their value ([`super::clock`]).

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use super::clock::{Clock, Rule};

/// A value that follows the frame time: a row names it by its number.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Slot {
    pub(super) number: u8,
    pub(super) rule: Rule,
    /// What the script loads at 30 frames a second.
    pub(super) constant: f32,
}

/// A place in the title and the code that stands there.
pub(super) struct Site {
    at: usize,
    code: &'static [u8],
}

/// The one call that runs all scripts for a frame, and what it calls.
const UPDATE_CALL: usize = 0x29E_D097;
const UPDATE_CALL_CODE: [u8; 5] = [0xE8, 0x74, 0xF0, 0x3F, 0x01];
const UPDATE: usize = 0x3DE_C110;
/// The interpreter's table of pointers, and the game's step in seconds (`f32`).
const CODE_TABLE: usize = 0x655_3900;
const FRAME_STEP: usize = 0xA94_3774;
/// Where the interpreter goes on after an instruction of 3 and of 6 bytes.
const NEXT_3: usize = 0x3DE_263C;
const NEXT_6: usize = 0x3DE_6FB7;
/// The code and the place of the two spare instructions, of 3 and 6 bytes.
const SPARE: [(usize, usize); 2] = [(264, 0x3DE_365D), (411, 0x3DE_3EC1)];

/// All the code the clock goes by.
pub(super) const SITES: [Site; 7] = [
    Site { at: UPDATE_CALL, code: &UPDATE_CALL_CODE },
    // lea r12, [CODE_TABLE]
    Site { at: 0x3DE_25D7, code: &[0x4C, 0x8D, 0x25, 0x22, 0x13, 0x77, 0x02] },
    // mov ebp, [FRAME_STEP]
    Site { at: 0x14_12F0, code: &[0x8B, 0x2D, 0x7E, 0x24, 0x80, 0x0A] },
    Site { at: NEXT_3, code: &[0xC5, 0xFB, 0x10, 0x46, 0x03, 0x49, 0x89, 0xF7] },
    Site { at: NEXT_6, code: &[0x49, 0x83, 0x45, 0x00, 0x08, 0xE9, 0xDE, 0x22, 0x00, 0x00] },
    Site { at: SPARE[0].1, code: &[0x48, 0x8B, 0x45, 0x48, 0x49, 0x89, 0xF7] },
    Site { at: SPARE[1].1, code: &[0x0F, 0xB7, 0x44, 0x24, 0x30, 0x49, 0x8B, 0x4D, 0x00] },
];

/// The value of each slot in this frame. An operand is one byte, so a read is always inside.
static SLOTS: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];
/// The slots of the scripts loaded so far.
static USED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static NEXT_OF_3: AtomicUsize = AtomicUsize::new(0);
static NEXT_OF_6: AtomicUsize = AtomicUsize::new(0);

/// An instruction of 3 bytes: puts slot `[rsp+30h]` on the stack as 64 bits. The interpreter jumps
/// here: `r13` leads to the stack's end, `rax`, `rcx` and the flags are free, the rest is the
/// interpreter's own.
#[unsafe(naked)]
extern "system" fn load_of_3() {
    core::arch::naked_asm!(
        "movzx eax, byte ptr [rsp + 0x30]",
        "lea rcx, [rip + {slots}]",
        "mov eax, dword ptr [rcx + rax*4]",
        "mov rcx, qword ptr [r13]",
        "mov qword ptr [rcx], rax",
        "add qword ptr [r13], 8",
        "jmp qword ptr [rip + {next}]",
        slots = sym SLOTS,
        next = sym NEXT_OF_3,
    )
}

/// An instruction of 6 bytes: the same as 32 bits; the title's code it goes on with moves the
/// stack's end.
#[unsafe(naked)]
extern "system" fn load_of_6() {
    core::arch::naked_asm!(
        "movzx eax, byte ptr [rsp + 0x30]",
        "lea rcx, [rip + {slots}]",
        "mov eax, dword ptr [rcx + rax*4]",
        "mov rcx, qword ptr [r13]",
        "mov dword ptr [rcx], eax",
        "jmp qword ptr [rip + {next}]",
        slots = sym SLOTS,
        next = sym NEXT_OF_6,
    )
}

type Update = extern "system" fn(u64) -> u64;

struct Running {
    update: Update,
    /// Address of the game's step.
    step: usize,
    clock: Mutex<Clock>,
}

static RUNNING: OnceLock<Running> = OnceLock::new();

/// In place of the title's one call that runs all scripts for a frame.
extern "system" fn update(flag: u64) -> u64 {
    let running = RUNNING.get().expect("set before the call was changed");
    // SAFETY: a `f32` of the loaded image, named by the code compared. The title's timer wrote it
    // before it raised the frame number that starts this work.
    let step = unsafe { (running.step as *const f32).read_volatile() };
    let mut clock = running.clock.lock().unwrap_or_else(PoisonError::into_inner);
    clock.add(step);
    for slot in super::table::SLOTS {
        if USED[usize::from(slot.number / 64)].load(Ordering::Relaxed) >> (slot.number % 64) & 1 == 1 {
            let place = &SLOTS[usize::from(slot.number)];
            place.store(slot.rule.bits(slot.constant, place.load(Ordering::Relaxed), &clock), Ordering::Relaxed);
        }
    }
    drop(clock);
    (running.update)(flag)
}

/// A script that reads slot `number` is loaded. Until the next frame it reads its own constant.
pub(super) fn used(number: u8) {
    USED[usize::from(number / 64)].fetch_or(1 << (number % 64), Ordering::Relaxed);
}

/// Compares everything the clock goes by, then puts the clock and the two instructions in.
///
/// # Safety
/// `base..base + size` is the mapped title image and no title thread runs yet.
pub(super) unsafe fn install(base: usize, size: usize) -> Result<(), String> {
    for site in &SITES {
        // SAFETY: forwarded from the caller.
        unsafe { super::compare(base, size, site.at, site.code) }?;
    }
    for (code, rva) in SPARE {
        let at = CODE_TABLE + code * 8;
        // SAFETY: as above; a pointer of the interpreter's table.
        unsafe { super::compare(base, size, at, &(base + rva).to_le_bytes()) }?;
    }
    for slot in super::table::SLOTS {
        SLOTS[usize::from(slot.number)].store(slot.rule.plain(slot.constant), Ordering::Relaxed);
    }
    NEXT_OF_3.store(base + NEXT_3, Ordering::Release);
    NEXT_OF_6.store(base + NEXT_6, Ordering::Release);
    // SAFETY: the function the compared call names; it takes one flag.
    let title = unsafe { std::mem::transmute::<usize, Update>(base + UPDATE) };
    RUNNING
        .set(Running { update: title, step: base + FRAME_STEP, clock: Mutex::new(Clock::new()) })
        .map_err(|_| "already placed".to_owned())?;
    // SAFETY: the bytes just compared, a whole call; the hook has the signature of what it stands
    // for and passes the call on.
    unsafe { vx_loader::call_site(base + UPDATE_CALL, &UPDATE_CALL_CODE, update as *const () as usize) }
        .map_err(|e| format!("the scripts' update at title+{UPDATE_CALL:#x}: {e}"))?;
    for ((code, rva), ours) in SPARE.into_iter().zip([load_of_3 as *const () as usize, load_of_6 as *const () as usize]) {
        let at = base + CODE_TABLE + code * 8;
        // SAFETY: a pointer of the table, just compared; no script runs before the title starts.
        unsafe { vx_loader::patch(at, &(base + rva).to_le_bytes(), &ours.to_le_bytes()) }
            .map_err(|e| format!("the interpreter's code {code}: {e}"))?;
    }
    Ok(())
}
