//! Instructions of the console's processor that the host's may lack, done in
//! software.
//!
//! The title was compiled for the console's processor (Zen 2) and uses some
//! of its instructions that other processors do not have: `clzero`, `rdpru`,
//! `monitorx` and `mwaitx`, SSE4a's `extrq` and `insertq`, and `rdpid` and
//! `clwb`, which older processors lack. On a host without one, the
//! instruction raises an illegal-instruction exception; [`emulate`], called
//! by the crate's vectored handler on the faulting thread, does its work on
//! the thread's context and steps over it. Everything else is left to the
//! caller (`ud2`, the title's own trap, among it).
//!
//! The handler runs very often: the title zeroes memory with a `clzero` loop
//! all through a frame, one exception per 64-byte line. So that loop is
//! recognised and done whole in one exception, and Windows is asked as little
//! as possible. Whether memory may be written is asked once per region and
//! remembered per thread ([`Regions`]): a `VirtualQuery` walks the pages of
//! the region it answers for and takes milliseconds in the title's large
//! heaps. Whether the page after the faulting instruction's may be read, once
//! per instruction address ([`Answers`]). Nothing on the path of every
//! exception allocates or blocks.
//!
//! The decoding, the bit-field arithmetic and the loop's arithmetic touch no
//! Windows interface; the rest is compiled for Windows only.

use iced_x86::{Code, Decoder, DecoderError, DecoderOptions, OpKind, Register};

#[cfg(windows)]
mod insertq_thunk;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, FlushInstructionCache, M128A};
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_IMAGE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOCACHE, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOMBINE, PAGE_WRITECOPY, VirtualProtect, VirtualQuery,
};
#[cfg(windows)]
use windows_sys::Win32::System::Performance::QueryPerformanceCounter;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessorNumber};

/// The host's page size: the faulting instruction's page is readable, the
/// next one need not be.
const PAGE: u64 = 0x1000;
/// The line `clzero` zeroes.
const LINE: u64 = 64;
/// The bytes decoded at `Rip`: the zeroing loop's four instructions at their
/// longest (15 bytes each).
const WINDOW: usize = 64;
/// The most bytes one exception zeroes in a loop; the loop resumes with the
/// next exception.
const ZERO_BUDGET: u64 = 1 << 30;
/// The answers a remembered region gives before it is forgotten, so that a
/// region freed or protected meanwhile does not stay writable for long.
const REGION_USES: u32 = 4096;
/// The lengths a `clwb` with a memory operand can have.
const CLWB_LEN: std::ops::RangeInclusive<u64> = 4..=15;
/// The bytes left in the faulting instruction's page from which the caller
/// tells a `clwb` (it reads no further than the page).
const CALLER_READS: u64 = 15;
/// The emulated count from which every power of two is reported.
const REPORT_FROM: u64 = 1 << 16;

/// The arithmetic flags in RFLAGS.
const CF: u32 = 1 << 0;
const PF: u32 = 1 << 2;
const AF: u32 = 1 << 4;
const ZF: u32 = 1 << 6;
const SF: u32 = 1 << 7;
const OF: u32 = 1 << 11;
const ARITHMETIC: u32 = CF | PF | AF | ZF | SF | OF;

/// The instructions handled, by what they do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// `clzero`; with an address-size prefix the address is EAX.
    Clzero {
        addr32: bool,
    },
    /// The title's zeroing loop at `Rip`: `clzero` (64-bit address), `add rax,
    /// 40h`, `cmp rax, limit`, `jb` back to the `clzero`. `limit` is a general
    /// register's number.
    ZeroLoop {
        limit: usize,
    },
    Rdpru,
    /// `rdpid`, into the general register of this number.
    Rdpid {
        reg: usize,
    },
    Monitorx,
    Mwaitx,
    /// `clwb`. `plain`: encoded as the caller's own handling knows it (`66`,
    /// a REX prefix or none, `0F AE`).
    Clwb {
        plain: bool,
    },
    /// SSE4a `extrq` on XMM register `dst`.
    Extrq {
        dst: usize,
        field: Field,
    },
    /// SSE4a `insertq` of XMM register `src`'s low bits into `dst`.
    Insertq {
        dst: usize,
        src: usize,
        field: Field,
    },
    /// A short jump where an instruction faulted: another thread put it over
    /// a `clwb` ([`jump_over`]) after this one faulted on it, so the thread
    /// resumes at the same address. Only the jump that function writes
    /// counts: two bytes, to the end of an instruction a `clwb` can be.
    Replaced,
}

/// Where an `extrq` or `insertq` takes its field's length and index from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    /// The two immediates, length first.
    Immediate { len: u8, index: u8 },
    /// The source register: its low quadword for `extrq`, its high one for
    /// `insertq` (see [`field_of`]).
    Register(usize),
}

impl Op {
    /// The name in the log, and the bit that says it was logged once.
    fn kind(self) -> (&'static str, u32) {
        match self {
            Op::Clzero { .. } => ("clzero", 1 << 0),
            Op::ZeroLoop { .. } => ("clzero loop", 1 << 1),
            Op::Rdpru => ("rdpru", 1 << 2),
            Op::Rdpid { .. } => ("rdpid", 1 << 3),
            Op::Monitorx => ("monitorx", 1 << 4),
            Op::Mwaitx => ("mwaitx", 1 << 5),
            Op::Clwb { .. } => ("clwb", 1 << 6),
            Op::Extrq { .. } => ("extrq", 1 << 7),
            Op::Insertq { .. } => ("insertq", 1 << 8),
            Op::Replaced => ("replaced clwb", 1 << 9),
        }
    }
}

/// What the bytes at an address are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Decoded {
    /// None: nothing of this module's.
    op: Option<Op>,
    /// The address after the instruction, or after the loop's `jb`.
    next: u64,
    /// The bytes ended before the answer was certain: the instruction at
    /// the address, or the loop that may follow a `clzero`, runs past them.
    short: bool,
}

/// What the bytes at `ip` are, decoded in 64-bit mode.
fn classify(bytes: &[u8], ip: u64) -> Decoded {
    let mut decoder = Decoder::with_ip(64, bytes, ip, DecoderOptions::NONE);
    let ins = decoder.decode();
    let short = decoder.last_error() == DecoderError::NoMoreBytes;
    let next = ins.next_ip();
    let xmm = |i: u32| xmm_number(ins.op_register(i));
    let op = match ins.code() {
        Code::Clzeroq => match zero_loop(&mut decoder, ip) {
            Tail::Loop { limit, end } => {
                return Decoded {
                    op: Some(Op::ZeroLoop { limit }),
                    next: end,
                    short: false,
                };
            }
            Tail::Not => Some(Op::Clzero { addr32: false }),
            Tail::Short => {
                return Decoded {
                    op: Some(Op::Clzero { addr32: false }),
                    next,
                    short: true,
                };
            }
        },
        Code::Clzerod => Some(Op::Clzero { addr32: true }),
        Code::Rdpru => Some(Op::Rdpru),
        Code::Rdpid_r64 => gpr_number(ins.op0_register()).map(|reg| Op::Rdpid { reg }),
        Code::Monitorxq | Code::Monitorxd => Some(Op::Monitorx),
        Code::Mwaitx => Some(Op::Mwaitx),
        Code::Clwb_m8 if ins.op0_kind() == OpKind::Memory => Some(Op::Clwb {
            plain: matches!(
                bytes,
                [0x66, 0x0f, 0xae, ..] | [0x66, 0x40..=0x4f, 0x0f, 0xae, ..]
            ),
        }),
        Code::Extrq_xmm_imm8_imm8 => xmm(0).map(|dst| Op::Extrq {
            dst,
            field: Field::Immediate {
                len: ins.immediate8(),
                index: ins.immediate8_2nd(),
            },
        }),
        Code::Extrq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Extrq {
                dst,
                field: Field::Register(src),
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm_imm8_imm8 => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Insertq {
                dst,
                src,
                field: Field::Immediate {
                    len: ins.immediate8(),
                    index: ins.immediate8_2nd(),
                },
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Insertq {
                dst,
                src,
                field: Field::Register(src),
            }),
            _ => None,
        },
        Code::Jmp_rel8_64
            if ins.len() == 2 && CLWB_LEN.contains(&ins.near_branch_target().wrapping_sub(ip)) =>
        {
            Some(Op::Replaced)
        }
        _ => None,
    };
    Decoded { op, next, short }
}

/// Per-thread instruction cache. A full window signature makes code changes
/// invalidate the entry without coordinating with code patchers.
#[cfg(any(windows, test))]
#[derive(Clone, Copy)]
struct DecodeEntry {
    rip: u64,
    bytes: [u8; WINDOW],
    decoded: Decoded,
}

#[cfg(any(windows, test))]
struct DecodeCache {
    slots: [Option<DecodeEntry>; 16],
}

#[cfg(any(windows, test))]
impl DecodeCache {
    const EMPTY: Self = Self { slots: [None; 16] };
    fn slot(rip: u64) -> usize {
        ((rip >> 2) as usize) & 15
    }
    fn get(&self, rip: u64, bytes: &[u8; WINDOW]) -> Option<Decoded> {
        let entry = self.slots[Self::slot(rip)]?;
        (entry.rip == rip && entry.bytes == *bytes).then_some(entry.decoded)
    }
    fn put(&mut self, rip: u64, bytes: [u8; WINDOW], decoded: Decoded) {
        let eligible = !decoded.short
            && matches!(
                decoded.op,
                Some(
                    Op::ZeroLoop { .. }
                        | Op::Rdpru
                        | Op::Rdpid { .. }
                        | Op::Monitorx
                        | Op::Mwaitx
                        | Op::Extrq { .. }
                        | Op::Insertq { .. }
                )
            );
        let slot = Self::slot(rip);
        self.slots[slot] = eligible.then_some(DecodeEntry {
            rip,
            bytes,
            decoded,
        });
    }
}

/// What follows a `clzero`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tail {
    /// The zeroing loop, with its limit register's number and the address
    /// after its `jb`.
    Loop {
        limit: usize,
        end: u64,
    },
    Not,
    /// The bytes end before the loop could be told from other code.
    Short,
}

/// Whether the instructions after the `clzero` at `at` (the decoder is past
/// it) are the rest of the zeroing loop.
fn zero_loop(decoder: &mut Decoder<'_>, at: u64) -> Tail {
    // Each step decodes one instruction and checks it; the bytes running out
    // at any step leave the answer open.
    let mut next = || {
        let ins = decoder.decode();
        (decoder.last_error() != DecoderError::NoMoreBytes).then_some(ins)
    };
    let Some(add) = next() else {
        return Tail::Short;
    };
    let adds = matches!(
        add.code(),
        Code::Add_rm64_imm8 | Code::Add_rm64_imm32 | Code::Add_RAX_imm32
    ) && add.op0_kind() == OpKind::Register
        && add.op0_register() == Register::RAX
        && add.try_immediate(1).is_ok_and(|v| v == LINE);
    if !adds {
        return Tail::Not;
    }
    let Some(cmp) = next() else {
        return Tail::Short;
    };
    let limit = match cmp.code() {
        Code::Cmp_rm64_r64 | Code::Cmp_r64_rm64
            if cmp.op0_kind() == OpKind::Register
                && cmp.op1_kind() == OpKind::Register
                && cmp.op0_register() == Register::RAX
                && cmp.op1_register() != Register::RAX =>
        {
            gpr_number(cmp.op1_register())
        }
        _ => None,
    };
    let Some(limit) = limit else { return Tail::Not };
    let Some(jb) = next() else { return Tail::Short };
    if matches!(jb.code(), Code::Jb_rel8_64 | Code::Jb_rel32_64) && jb.near_branch_target() == at {
        Tail::Loop {
            limit,
            end: jb.next_ip(),
        }
    } else {
        Tail::Not
    }
}

/// A 64-bit general register's number in the encoding (RAX 0 to R15 15).
fn gpr_number(reg: Register) -> Option<usize> {
    reg.is_gpr64().then(|| reg.number())
}

/// An XMM register's number, for the 16 a context holds.
fn xmm_number(reg: Register) -> Option<usize> {
    (reg.is_xmm() && reg.number() < 16).then(|| reg.number())
}

/// The mask of a field of this length (six bits; 0 means 64).
fn field_mask(len: u8) -> u64 {
    match len & 63 {
        0 => u64::MAX,
        n => (1 << n) - 1,
    }
}

/// `extrq`: the field of `value` at `index`, moved down to bit 0 and
/// zero-extended. A field that runs past bit 63 gives the bits up to 63.
fn extrq(value: u64, len: u8, index: u8) -> u64 {
    (value >> (index & 63)) & field_mask(len)
}

/// `insertq`: `dst` with its field at `index` replaced by the low bits of
/// `src`. The bits of a field that would run past bit 63 are dropped.
fn insertq(dst: u64, src: u64, len: u8, index: u8) -> u64 {
    let mask = field_mask(len);
    let at = index & 63;
    (dst & !(mask << at)) | ((src & mask) << at)
}

/// A field's length and index as a register holds them: bits 5:0 and 13:8
/// of the quadword (`extrq`'s source's low one, `insertq`'s source's high
/// one).
fn field_of(control: u64) -> (u8, u8) {
    ((control & 63) as u8, ((control >> 8) & 63) as u8)
}

/// The arithmetic flags of `cmp a, b` (of `a - b`).
fn cmp_flags(a: u64, b: u64) -> u32 {
    let r = a.wrapping_sub(b);
    let mut flags = 0;
    if a < b {
        flags |= CF;
    }
    if (r as u8).count_ones().is_multiple_of(2) {
        flags |= PF;
    }
    if (a ^ b ^ r) & 0x10 != 0 {
        flags |= AF;
    }
    if r == 0 {
        flags |= ZF;
    }
    if r >> 63 != 0 {
        flags |= SF;
    }
    if ((a ^ b) & (a ^ r)) >> 63 != 0 {
        flags |= OF;
    }
    flags
}

/// A stretch of the zeroing loop's iterations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    /// Iterations run, 1 or more.
    iterations: u64,
    /// RAX after them.
    rax: u64,
    /// The arithmetic flags of the last one's `cmp`.
    flags: u32,
    /// That `cmp` found RAX below the limit: the loop goes on.
    more: bool,
}

/// The loop's next iterations from `rax`, `max` (1 or more) at most, as the
/// processor runs them: iteration k zeroes the line of `rax + 64k`, then
/// compares `rax + 64(k + 1)` with `limit`, going on while it is below. The
/// lines zeroed are the `iterations` lines from `rax`'s.
fn zero_loop_run(rax: u64, limit: u64, max: u64) -> Run {
    let start = u128::from(rax);
    let line = u128::from(LINE);
    // The iteration whose `cmp` first finds RAX not below, counted without
    // wrapping. RAX cannot wrap before it (a wrap passes every limit), only
    // at it: then the wrapped value is compared, as the processor does, and
    // the loop may go on from there.
    let until_end = (u128::from(limit).saturating_sub(start))
        .div_ceil(line)
        .max(1);
    let iterations = until_end.min(u128::from(max.max(1)));
    let after = (start + line * iterations) as u64;
    Run {
        iterations: iterations as u64,
        rax: after,
        flags: cmp_flags(after, limit),
        more: after < limit,
    }
}

/// Writable regions Windows named, remembered by a thread.
#[derive(Debug, Clone, Copy)]
struct Regions {
    /// Start, end, answers left (0: the slot is empty).
    slots: [(u64, u64, u32); 4],
    /// The slot the next region takes.
    next: usize,
}

impl Regions {
    const EMPTY: Regions = Regions {
        slots: [(0, 0, 0); 4],
        next: 0,
    };

    /// The end of a remembered region that holds `at`; each answer is one of
    /// the region's [`REGION_USES`].
    fn find(&mut self, at: u64) -> Option<u64> {
        let slot = self
            .slots
            .iter_mut()
            .find(|(start, end, uses)| *uses > 0 && *start <= at && at < *end)?;
        slot.2 -= 1;
        Some(slot.1)
    }

    fn remember(&mut self, start: u64, end: u64) {
        let i = self
            .slots
            .iter()
            .position(|s| s.2 == 0)
            .unwrap_or(self.next % self.slots.len());
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = (start, end, REGION_USES);
        }
        self.next = (i + 1) % self.slots.len();
    }
}

/// Answers Windows gave a thread about the page after an instruction's: the
/// instruction's address, and whether that page is readable.
#[derive(Debug, Clone, Copy)]
struct Answers {
    slots: [Option<(u64, bool)>; 4],
    next: usize,
}

impl Answers {
    const EMPTY: Answers = Answers {
        slots: [None; 4],
        next: 0,
    };

    fn get(&self, at: u64) -> Option<bool> {
        self.slots
            .iter()
            .flatten()
            .find(|(a, _)| *a == at)
            .map(|(_, readable)| *readable)
    }

    fn put(&mut self, at: u64, readable: bool) {
        let i = self.next % self.slots.len();
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = Some((at, readable));
        }
        self.next = (i + 1) % self.slots.len();
    }
}

#[cfg(windows)]
thread_local! {
    static DECODES: std::cell::RefCell<DecodeCache> = const { std::cell::RefCell::new(DecodeCache::EMPTY) };
    static REGIONS: std::cell::Cell<Regions> = const { std::cell::Cell::new(Regions::EMPTY) };
    static ANSWERS: std::cell::Cell<Answers> = const { std::cell::Cell::new(Answers::EMPTY) };
}

/// Configured before registering the exception handler, so no environment
/// lookup, allocation, or initialization lock is needed on the fault path.
#[cfg(windows)]
static DECODE_CACHE_ENABLED: AtomicBool = AtomicBool::new(true);
/// Whether plain 3-byte `monitorx` and `mwaitx` sites in mapped image code are
/// patched atomically in place (`REVIVE_PATCH_MWAITX`, on by default).
#[cfg(windows)]
static PATCH_MWAITX_ENABLED: AtomicBool = AtomicBool::new(true);

#[cfg(windows)]
pub(crate) fn configure_decode_cache() {
    let enabled = std::env::var_os("REVIVE_INSN_CACHE").is_none_or(|value| value != "0");
    DECODE_CACHE_ENABLED.store(enabled, Relaxed);
    PATCH_MWAITX_ENABLED.store(
        vx_core::switch::on_unless_off(mwaitx_patch::SWITCH),
        Relaxed,
    );
    insertq_thunk::configure();
}

/// Exceptions handled (diagnostics).
#[cfg(windows)]
static EMULATED: AtomicU64 = AtomicU64::new(0);
/// Questions to Windows about memory (diagnostics).
#[cfg(windows)]
static QUERIES: AtomicU64 = AtomicU64::new(0);
/// Bytes the zeroing loops zeroed (diagnostics).
#[cfg(windows)]
static ZEROED: AtomicU64 = AtomicU64::new(0);
/// The kinds of [`Op`] logged once, by [`Op::kind`]'s bits.
#[cfg(windows)]
static LOGGED: AtomicU32 = AtomicU32::new(0);
/// A thread is replacing a `clwb` (see [`jump_over`]).
#[cfg(windows)]
static REPLACING: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
fn is_patched_mwaitx(rip: u64, room: usize) -> bool {
    if room < 3 {
        return false;
    }
    // SAFETY: `room >= 3` bytes from `Rip` lie inside its page, which the
    // processor fetched the faulting instruction from.
    let b = unsafe {
        [
            std::ptr::read_volatile(rip as *const u8),
            std::ptr::read_volatile((rip as *const u8).add(1)),
            std::ptr::read_volatile((rip as *const u8).add(2)),
        ]
    };
    matches!(b, mwaitx_patch::MONITORX_NEW | mwaitx_patch::MWAITX_NEW) && mwaitx_patch::resumes(rip)
}

/// Does the work of the instruction at `ctx.Rip` if it is one the console's
/// processor has and this one may lack. Returns -1
/// (`EXCEPTION_CONTINUE_EXECUTION`) when it did, `ctx` then holding the
/// state the instruction would have left; 0 when it did not, `ctx`
/// unchanged.
///
/// # Safety
/// `ctx` is the faulting thread's context, from the exception being dispatched.
#[cfg(windows)]
pub(crate) unsafe fn emulate(ctx: &mut CONTEXT) -> i32 {
    let rip = ctx.Rip;
    let room = (PAGE - (rip & (PAGE - 1))).min(WINDOW as u64) as usize;
    // A site being replaced with a call to an SSE2 thunk (`insertq_thunk`) or
    // patched in place (`mwaitx_patch`) may still fault on a thread that saw
    // the old instruction before the patch: if the replacement is already in
    // place, resume at `ctx.Rip`.
    // SAFETY: `rip` is the faulting instruction's address, readable by the CPU.
    if (unsafe { std::ptr::read_volatile(rip as *const u8) } == 0xE8 && insertq_thunk::resumes(rip))
        || is_patched_mwaitx(rip, room)
    {
        return -1;
    }
    let mut bytes = [0u8; WINDOW];
    // SAFETY: `room` bytes from `Rip` stay inside its page, which the
    // processor fetched the instruction from. Volatile byte loads prevent the
    // compiler from reordering any byte read past the post-read check.
    for (i, dst) in bytes[..room].iter_mut().enumerate() {
        *dst = unsafe { std::ptr::read_volatile((rip as *const u8).add(i)) };
    }
    // Re-check `rip` after reading `bytes[..room]`: under x86-64 TSO,
    // `insertq_thunk` and `mwaitx_patch` commit all replacement bytes
    // atomically via `LOCK CMPXCHG` / `LOCK CMPXCHG16B` after publishing
    // `resumes(rip) == true`. If the patch committed between the initial fast
    // check and the end of the window read, this ordered load observes the
    // replacement, discarding any post-patch or torn window before decoding or
    // caching and resuming straight at `ctx.Rip`.
    if (unsafe { std::ptr::read_volatile(rip as *const u8) } == 0xE8 && insertq_thunk::resumes(rip))
        || is_patched_mwaitx(rip, room)
    {
        return -1;
    }
    // Cache only full same-page windows: no stale next-page readability assumption.
    // try_borrow avoids panicking if an exception re-enters this handler.
    let cache_enabled = room == WINDOW && DECODE_CACHE_ENABLED.load(Relaxed);
    let cached = if cache_enabled {
        DECODES
            .try_with(|c| c.try_borrow().ok().and_then(|c| c.get(rip, &bytes)))
            .ok()
            .flatten()
    } else {
        None
    };
    let mut decoded = cached.unwrap_or_else(|| classify(bytes.get(..room).unwrap_or(&[]), rip));
    if cache_enabled && cached.is_none() {
        let _ = DECODES.try_with(|c| {
            if let Ok(mut c) = c.try_borrow_mut() {
                c.put(rip, bytes, decoded);
            }
        });
    }
    if decoded.short && room < WINDOW && next_page_readable(rip) {
        // SAFETY: the rest of the window lies in the page after `Rip`'s,
        // which Windows said is readable.
        unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, bytes.as_mut_ptr(), WINDOW) };
        decoded = classify(&bytes, rip);
    }
    let Some(op) = decoded.op else { return 0 };
    // SAFETY: forwarded from the caller.
    if !unsafe { apply(ctx, op, decoded.next) } {
        return 0;
    }
    let (name, bit) = op.kind();
    if LOGGED.load(Relaxed) & bit == 0 && LOGGED.fetch_or(bit, Relaxed) & bit == 0 {
        tracing::debug!(
            at = format_args!("{rip:#x}"),
            "console instruction: emulating {name}"
        );
    }
    let count = EMULATED.fetch_add(1, Relaxed) + 1;
    if count >= REPORT_FROM && count.is_power_of_two() {
        tracing::debug!(
            emulated = count,
            memory_queries = QUERIES.load(Relaxed),
            zeroed_mib = ZEROED.load(Relaxed) >> 20,
            "console instructions"
        );
    }
    -1
}

/// Does `op`'s work on `ctx`, `next` the address after it. False when it
/// cannot be done (memory that may not be written), `ctx` then unchanged.
///
/// # Safety
/// As [`emulate`].
#[cfg(windows)]
unsafe fn apply(ctx: &mut CONTEXT, op: Op, next: u64) -> bool {
    match op {
        Op::Clzero { addr32 } => {
            let address = if addr32 {
                ctx.Rax & 0xffff_ffff
            } else {
                ctx.Rax
            };
            let line = address & !(LINE - 1);
            if writable_end(line).is_none() {
                return false;
            }
            // SAFETY: the line lies in a region Windows said is writable
            // (lines are aligned, regions are whole pages).
            unsafe { std::ptr::write_bytes(line as *mut u8, 0, LINE as usize) };
        }
        Op::ZeroLoop { limit } => {
            let Some(limit) = gpr(ctx, limit).map(|r| *r) else {
                return false;
            };
            // SAFETY: forwarded from the caller.
            return unsafe { zero(ctx, limit, next) };
        }
        Op::Rdpru => {
            // MPERF and APERF; any other register reads as zero.
            let value = if ctx.Rcx as u32 <= 1 {
                let mut count = 0i64;
                // SAFETY: writes the counter to a local.
                unsafe { QueryPerformanceCounter(&mut count) };
                count as u64
            } else {
                0
            };
            ctx.Rax = value & 0xffff_ffff;
            ctx.Rdx = value >> 32;
        }
        Op::Rdpid { reg } => {
            // SAFETY: no arguments; reads the thread's processor number.
            let processor = unsafe { GetCurrentProcessorNumber() };
            let Some(r) = gpr(ctx, reg) else { return false };
            *r = u64::from(processor);
        }
        Op::Monitorx => {
            // SAFETY: `ctx.Rip..next` is the faulting instruction.
            unsafe { mwaitx_patch::patch(ctx.Rip, next, mwaitx_patch::Kind::Monitorx) };
        }
        Op::Mwaitx => {
            // SAFETY: `ctx.Rip..next` is the faulting instruction.
            unsafe { mwaitx_patch::patch(ctx.Rip, next, mwaitx_patch::Kind::Mwaitx) };
            std::hint::spin_loop();
        }
        Op::Clwb { plain } => {
            let len = next.saturating_sub(ctx.Rip) as usize;
            // SAFETY: the instruction's bytes, which the processor fetched.
            let replaced = unsafe { jump_over(ctx.Rip, len) };
            // One that stays faults at every execution, and the title
            // writes whole buffers back with a loop of them: the caller
            // does such a loop in one exception, so it is left to the
            // caller wherever the caller knows it: in its plain encoding,
            // with enough of the page left for the caller to read.
            if !replaced && plain && PAGE - (ctx.Rip & (PAGE - 1)) >= CALLER_READS {
                return false;
            }
        }
        Op::Extrq { dst, field } => {
            // SAFETY: an exception's context carries the XMM registers.
            let xmm = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let (len, index) = match field {
                Field::Immediate { len, index } => {
                    // Patch `>= 5`-byte immediate-form `extrq` to a native SSE2
                    // thunk so subsequent executions never fault into VEH.
                    // SAFETY: `ctx.Rip..next` is the faulting instruction.
                    unsafe {
                        insertq_thunk::patch_op(
                            ctx.Rip,
                            next,
                            insertq_thunk::ThunkOp::ExtrqImm { dst, len, index },
                        );
                    }
                    (len, index)
                }
                Field::Register(src) => {
                    let Some(s) = xmm.get(src) else {
                        return false;
                    };
                    let pair = field_of(s.Low);
                    // Patch REX-prefixed (`>= 5`-byte) register-form `extrq`
                    // to a native SSE2 thunk (`< 5`-byte sites stay emulated).
                    // SAFETY: `ctx.Rip..next` is the faulting instruction.
                    unsafe {
                        insertq_thunk::patch_op(
                            ctx.Rip,
                            next,
                            insertq_thunk::ThunkOp::ExtrqReg { dst, src },
                        );
                    }
                    pair
                }
            };
            let Some(d) = xmm.get_mut(dst) else {
                return false;
            };
            *d = M128A {
                Low: extrq(d.Low, len, index),
                High: 0,
            };
        }
        Op::Insertq { dst, src, field } => {
            // SAFETY: as above.
            let xmm = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let Some(&s) = xmm.get(src) else { return false };
            let (len, index) = match field {
                Field::Immediate { len, index } => {
                    // Patch immediate-form `insertq` to a native SSE2 thunk so
                    // future executions skip the exception handler entirely.
                    // SAFETY: `ctx.Rip..next` is the faulting instruction.
                    unsafe {
                        insertq_thunk::patch_op(
                            ctx.Rip,
                            next,
                            insertq_thunk::ThunkOp::InsertqImm {
                                dst,
                                src,
                                len,
                                index,
                            },
                        );
                    }
                    (len, index)
                }
                Field::Register(_) => {
                    // Patch REX-prefixed (`>= 5`-byte) register-form `insertq`
                    // to a native SSE2 thunk (`< 5`-byte sites stay emulated).
                    // SAFETY: `ctx.Rip..next` is the faulting instruction.
                    unsafe {
                        insertq_thunk::patch_op(
                            ctx.Rip,
                            next,
                            insertq_thunk::ThunkOp::InsertqReg { dst, src },
                        );
                    }
                    field_of(s.High as u64)
                }
            };
            let Some(d) = xmm.get_mut(dst) else {
                return false;
            };
            *d = M128A {
                Low: insertq(d.Low, s.Low, len, index),
                High: 0,
            };
        }
        Op::Replaced => return true,
    }
    ctx.Rip = next;
    true
}

/// The zeroing loop at `ctx.Rip`, `end` the address after its `jb`: runs
/// it to its end, region by region, or until a line that may not be written
/// or [`ZERO_BUDGET`]; then `Rip` stays at the `clzero` and the loop goes on
/// from there (with a fault of the processor's own at a line it may not
/// write). False when not even the first line may be written.
///
/// # Safety
/// As [`emulate`].
#[cfg(windows)]
unsafe fn zero(ctx: &mut CONTEXT, limit: u64, end: u64) -> bool {
    let mut rax = ctx.Rax;
    let mut flags = None;
    let mut zeroed = 0u64;
    let mut done = false;
    while zeroed < ZERO_BUDGET {
        let line = rax & !(LINE - 1);
        let Some(region_end) = writable_end(line) else {
            break;
        };
        let fits = region_end.saturating_sub(line) / LINE;
        let run = zero_loop_run(rax, limit, fits.min((ZERO_BUDGET - zeroed) / LINE));
        let bytes = run.iterations * LINE;
        // SAFETY: `run.iterations` lines from `line`'s, which fit in the
        // writable region that holds it.
        unsafe { std::ptr::write_bytes(line as *mut u8, 0, bytes as usize) };
        zeroed += bytes;
        rax = run.rax;
        flags = Some(run.flags);
        if !run.more {
            done = true;
            break;
        }
    }
    let Some(flags) = flags else { return false };
    ZEROED.fetch_add(zeroed, Relaxed);
    ctx.Rax = rax;
    ctx.EFlags = (ctx.EFlags & !ARITHMETIC) | flags;
    if done {
        ctx.Rip = end;
    }
    true
}

/// The general register of this number in `ctx`.
#[cfg(windows)]
fn gpr(ctx: &mut CONTEXT, number: usize) -> Option<&mut u64> {
    Some(match number {
        0 => &mut ctx.Rax,
        1 => &mut ctx.Rcx,
        2 => &mut ctx.Rdx,
        3 => &mut ctx.Rbx,
        4 => &mut ctx.Rsp,
        5 => &mut ctx.Rbp,
        6 => &mut ctx.Rsi,
        7 => &mut ctx.Rdi,
        8 => &mut ctx.R8,
        9 => &mut ctx.R9,
        10 => &mut ctx.R10,
        11 => &mut ctx.R11,
        12 => &mut ctx.R12,
        13 => &mut ctx.R13,
        14 => &mut ctx.R14,
        15 => &mut ctx.R15,
        _ => return None,
    })
}

/// What Windows says of the region that holds `at`.
#[cfg(windows)]
fn query(at: u64) -> Option<MEMORY_BASIC_INFORMATION> {
    QUERIES.fetch_add(1, Relaxed);
    // SAFETY: the structure is plain data, which VirtualQuery fills.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
    // SAFETY: asks about an address, any address, into a local.
    (unsafe { VirtualQuery(at as *const _, &mut info, size) } != 0).then_some(info)
}

/// The end of the writable region that holds `at`, or None if `at` may not
/// be written. Writable: committed, read-write or execute-read-write (a
/// caching modifier aside; a guard page is not). Asks Windows only when the
/// thread remembers no such region.
#[cfg(windows)]
fn writable_end(at: u64) -> Option<u64> {
    let remembered = REGIONS.try_with(|r| {
        let mut regions = r.get();
        let end = regions.find(at);
        r.set(regions);
        end
    });
    if let Ok(Some(end)) = remembered {
        return Some(end);
    }
    let info = query(at)?;
    let protect = info.Protect & !(PAGE_NOCACHE | PAGE_WRITECOMBINE);
    if info.State != MEM_COMMIT || (protect != PAGE_READWRITE && protect != PAGE_EXECUTE_READWRITE)
    {
        return None;
    }
    let start = info.BaseAddress as u64;
    let end = start.saturating_add(info.RegionSize as u64);
    let _ = REGIONS.try_with(|r| {
        let mut regions = r.get();
        regions.remember(start, end);
        r.set(regions);
    });
    Some(end)
}

/// Whether the page after the one holding `rip` is readable, asked once per
/// address and thread.
#[cfg(windows)]
fn next_page_readable(rip: u64) -> bool {
    if let Ok(Some(readable)) = ANSWERS.try_with(|a| a.get().get(rip)) {
        return readable;
    }
    let page = (rip & !(PAGE - 1)).wrapping_add(PAGE);
    let readable = query(page).is_some_and(|info| {
        let readable = [
            PAGE_READONLY,
            PAGE_READWRITE,
            PAGE_WRITECOPY,
            PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE,
            PAGE_EXECUTE_WRITECOPY,
        ];
        info.State == MEM_COMMIT
            && info.Protect & PAGE_GUARD == 0
            && readable.contains(&(info.Protect & 0xff))
    });
    let _ = ANSWERS.try_with(|a| {
        let mut answers = a.get();
        answers.put(rip, readable);
        a.set(answers);
    });
    readable
}

/// Puts a short jump to the next instruction over the first two bytes of
/// the `len`-byte instruction at `at`, so that a `clwb` there does not fault
/// again. Another thread may be running the same code, so the two bytes
/// change in one atomic store, which it sees whole or not at all (one that
/// faulted before it finds the jump and resumes: [`Op::Replaced`]); that
/// needs them inside one aligned 8-byte word, as they are at seven addresses
/// of eight. One thread replaces at a time, so that each gives the page back
/// the protection it found. False where any of this cannot be had: the
/// instruction is as it was.
///
/// # Safety
/// `len` bytes at `at` are code of the process.
#[cfg(windows)]
unsafe fn jump_over(at: u64, len: usize) -> bool {
    let word = at & !7;
    let shift = 8 * (at - word);
    // `EB rel8`: the displacement counts from the jump's end.
    let Some(Ok(displacement)) = len.checked_sub(2).map(i8::try_from) else {
        return false;
    };
    if shift > 48 {
        return false;
    }
    if REPLACING.swap(true, std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let jump = (0xeb | u64::from(displacement as u8) << 8) << shift;
    let mask = 0xffff << shift;
    let mut old = 0;
    // SAFETY: an aligned word of code, made writable while it changes and
    // given its protection back; the store is atomic, so a thread running
    // the code sees the old instruction or the jump.
    let replaced = unsafe {
        let writable = VirtualProtect(word as *const _, 8, PAGE_EXECUTE_READWRITE, &mut old) != 0;
        if writable {
            let cell = AtomicU64::from_ptr(word as *mut u64);
            let _ = cell.fetch_update(Relaxed, Relaxed, |v| Some((v & !mask) | jump));
            VirtualProtect(word as *const _, 8, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), at as *const _, 2);
        }
        writable
    };
    REPLACING.store(false, std::sync::atomic::Ordering::Release);
    replaced
}

/// Naturally aligned 8- or 16-byte span holding a 3-byte instruction at `at`:
/// `(start, width)`. Returns `None` when `at..at + 3` crosses a 16-byte
/// boundary (`(at & 15) >= 14`), leaving those rare sites to decode-cached
/// emulation so another thread never fetches a torn instruction.
fn span3(at: u64) -> Option<(u64, usize)> {
    if (at & 7) <= 5 {
        Some((at & !7, 8))
    } else if (at & 15) <= 13 {
        Some((at & !15, 16))
    } else {
        None
    }
}

#[cfg(windows)]
mod mwaitx_patch {
    use super::{
        AtomicU64, FlushInstructionCache, GetCurrentProcess, MEM_COMMIT, MEM_IMAGE,
        MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY, PATCH_MWAITX_ENABLED, REPLACING, VirtualProtect, VirtualQuery,
        span3,
    };
    use std::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};

    pub(super) const SWITCH: &str = "REVIVE_PATCH_MWAITX";
    const SITES: usize = 256;

    pub(super) const MONITORX_OLD: [u8; 3] = [0x0F, 0x01, 0xFA];
    /// Canonical 3-byte `nop dword ptr [rax]`: no memory access, register, or flag effect.
    pub(super) const MONITORX_NEW: [u8; 3] = [0x0F, 0x1F, 0x00];
    pub(super) const MWAITX_OLD: [u8; 3] = [0x0F, 0x01, 0xFB];
    /// `pause; nop` (3 bytes): matches `std::hint::spin_loop()` with no register or flag effect.
    pub(super) const MWAITX_NEW: [u8; 3] = [0xF3, 0x90, 0x90];

    #[derive(Clone, Copy)]
    pub(super) enum Kind {
        Monitorx,
        Mwaitx,
    }

    impl Kind {
        fn bytes(self) -> (&'static str, [u8; 3], [u8; 3]) {
            match self {
                Kind::Monitorx => ("monitorx", MONITORX_OLD, MONITORX_NEW),
                Kind::Mwaitx => ("mwaitx", MWAITX_OLD, MWAITX_NEW),
            }
        }
    }

    /// Sites tried: `at << 1 | patched` (`0` when free).
    static PATCHED_MWAITX: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];

    pub(super) fn tried_in(table: &[AtomicU64], at: u64) -> Option<bool> {
        if at == 0 {
            return None;
        }
        table
            .iter()
            .map(|s| s.load(Acquire))
            .find(|&v| v != 0 && v >> 1 == at)
            .map(|v| v & 1 == 1)
    }

    fn has_free_slot_in(table: &[AtomicU64]) -> bool {
        table.iter().any(|s| s.load(Acquire) == 0)
    }

    fn remember_in(table: &[AtomicU64], at: u64, patched: bool) -> bool {
        if at == 0 {
            return false;
        }
        let value = (at << 1) | u64::from(patched);
        let mut free: Option<&AtomicU64> = None;
        for slot in table {
            let cur = slot.load(Acquire);
            if cur == 0 {
                if free.is_none() {
                    free = Some(slot);
                }
            } else if cur >> 1 == at {
                slot.store(value, Release);
                return true;
            }
        }
        let Some(slot) = free else {
            return false;
        };
        slot.store(value, Release);
        true
    }

    fn forget_patch_in(table: &[AtomicU64], at: u64) {
        if at == 0 {
            return;
        }
        for s in table {
            let _ = s.compare_exchange((at << 1) | 1, at << 1, Release, Relaxed);
        }
    }

    /// True when `at` was patched in place by this module, so a concurrent
    /// thread whose `#UD` was raised before the atomic swap can resume at `at`.
    pub(super) fn resumes(at: u64) -> bool {
        PATCH_MWAITX_ENABLED.load(Relaxed) && tried_in(&PATCHED_MWAITX, at) == Some(true)
    }

    /// Atomically patches plain 3-byte `monitorx` or `mwaitx` at `at` in mapped
    /// image code. Tried at most once per site.
    ///
    /// # Safety
    /// `at..next` is the faulting instruction fetched by the processor.
    pub(super) unsafe fn patch(at: u64, next: u64, kind: Kind) {
        if !PATCH_MWAITX_ENABLED.load(Relaxed)
            || next.wrapping_sub(at) != 3
            || tried_in(&PATCHED_MWAITX, at).is_some()
            || !has_free_slot_in(&PATCHED_MWAITX)
        {
            return;
        }
        if REPLACING.swap(true, Acquire) {
            return;
        }
        if tried_in(&PATCHED_MWAITX, at).is_none() && has_free_slot_in(&PATCHED_MWAITX) {
            let (name, expected, replacement) = kind.bytes();
            // SAFETY: forwarded from the caller; this thread holds `REPLACING`.
            match unsafe { replace_in(&PATCHED_MWAITX, at, expected, replacement) } {
                Ok(()) => tracing::debug!(
                    at = format_args!("{at:#x}"),
                    "console instruction: {name} patched in place"
                ),
                Err(why) => {
                    remember_in(&PATCHED_MWAITX, at, false);
                    tracing::debug!(
                        at = format_args!("{at:#x}"),
                        "console instruction: {name} left to emulation: {why}"
                    );
                }
            }
        }
        REPLACING.store(false, Release);
    }

    unsafe fn replace_in(
        table: &[AtomicU64],
        at: u64,
        expected: [u8; 3],
        replacement: [u8; 3],
    ) -> Result<(), &'static str> {
        let (start, width) = span3(at).ok_or("its bytes cross a 16-byte boundary")?;
        if width == 16 && !std::arch::is_x86_feature_detected!("cmpxchg16b") {
            return Err("no 16-byte compare-exchange");
        }
        if !in_image_code(at) {
            return Err("not code of a mapped image");
        }
        if !has_free_slot_in(table) {
            return Err("no slot left to remember it");
        }
        let mut old = [0u8; 3];
        // SAFETY: the whole aligned 8- or 16-byte span lies on `at`'s executable page.
        unsafe { std::ptr::copy_nonoverlapping(at as *const u8, old.as_mut_ptr(), 3) };
        if old != expected {
            return Err("the instruction changed");
        }
        // Publish `resumes(at) == true` before the atomic exchange so any
        // concurrent `#UD` thread reading the patched bytes resumes at `at`.
        if !remember_in(table, at, true) {
            return Err("no slot left to remember it");
        }
        // SAFETY: `start..start + width` holds `at..at + 3` in mapped image code.
        let written =
            unsafe { exchange(start, width, (at - start) as usize, &expected, &replacement) };
        if written.is_err() {
            forget_patch_in(table, at);
        }
        written
    }

    fn in_image_code(at: u64) -> bool {
        // SAFETY: `MEMORY_BASIC_INFORMATION` is plain data.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a writable `MEMORY_BASIC_INFORMATION`.
        let got = unsafe {
            VirtualQuery(
                at as *const _,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        got != 0
            && info.State == MEM_COMMIT
            && info.Type == MEM_IMAGE
            && matches!(
                info.Protect & 0xFF,
                PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
            )
    }

    unsafe fn exchange(
        start: u64,
        width: usize,
        offset: usize,
        old: &[u8; 3],
        new: &[u8; 3],
    ) -> Result<(), &'static str> {
        let word = start as *mut u8;
        let mut was = 0;
        // SAFETY: `start..start + width` lies inside one executable image page.
        if unsafe { VirtualProtect(word.cast(), width, PAGE_EXECUTE_READWRITE, &mut was) } == 0 {
            return Err("its protection cannot be changed");
        }
        let swap = |now: u128, next: u128| -> u128 {
            if width == 8 {
                // SAFETY: 8-byte aligned, mapped, and temporarily writable.
                let cell = unsafe { AtomicU64::from_ptr(word.cast()) };
                u128::from(
                    cell.compare_exchange(now as u64, next as u64, SeqCst, SeqCst)
                        .unwrap_or_else(|v| v),
                )
            } else {
                // SAFETY: 16-byte aligned, mapped, and temporarily writable.
                unsafe { std::arch::x86_64::cmpxchg16b(word.cast(), now, next, SeqCst, SeqCst) }
            }
        };
        let now = swap(0, 0);
        let mut bytes = now.to_le_bytes();
        let result = if bytes[offset..offset + 3] != *old {
            Err("its bytes are not the instruction's")
        } else {
            bytes[offset..offset + 3].copy_from_slice(new);
            if swap(now, u128::from_le_bytes(bytes)) == now {
                Ok(())
            } else {
                Err("its bytes changed meanwhile")
            }
        };
        // SAFETY: restore the page's prior executable protection and flush I-cache.
        unsafe {
            VirtualProtect(word.cast(), width, was, &mut was);
            FlushInstructionCache(GetCurrentProcess(), word.cast(), width);
        }
        result
    }
}

#[cfg(test)]
mod decode_cache_tests {
    use super::*;
    #[test]
    #[ignore = "release microbenchmark"]
    fn bench_instruction_decode_cache() {
        use std::{hint::black_box, time::Instant};
        let count = 500_000;
        let rip = 0x1000u64;
        let mut bytes = [0u8; WINDOW];
        // CLZERO; add rax, 64; cmp rax, rcx; jb back.
        bytes[..12].copy_from_slice(&[
            0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xc8, 0x72, 0xf4,
        ]);
        let decoded = classify(&bytes, rip);
        assert!(matches!(decoded.op, Some(Op::ZeroLoop { .. })));
        let mut cache = DecodeCache::EMPTY;
        cache.put(rip, bytes, decoded);
        for round in 0..5 {
            let start = Instant::now();
            for _ in 0..count {
                black_box(classify(black_box(&bytes), black_box(rip)));
            }
            let uncached = start.elapsed().as_nanos();
            let start = Instant::now();
            for _ in 0..count {
                black_box(cache.get(black_box(rip), black_box(&bytes)));
            }
            let cached = start.elapsed().as_nanos();
            eprintln!(
                "decode round {}: uncached={:.1} ns cached={:.1} ns",
                round + 1,
                uncached as f64 / count as f64,
                cached as f64 / count as f64
            );
        }
    }

    #[test]
    fn decode_cache_matches_signature_and_invalidates_changed_bytes() {
        let mut c = DecodeCache::EMPTY;
        let rip = 0x1000;
        let mut bytes = [0u8; WINDOW];
        bytes[..3].copy_from_slice(&[0x0f, 0x01, 0xfb]);
        let decoded = classify(&bytes, rip);
        assert_eq!(decoded.op, Some(Op::Mwaitx));
        c.put(rip, bytes, decoded);
        assert_eq!(c.get(rip, &bytes), Some(decoded));
        bytes[1] ^= 1;
        assert_eq!(c.get(rip, &bytes), None);
        assert_eq!(c.get(rip + 64, &bytes), None);
        c.put(
            rip,
            bytes,
            Decoded {
                op: Some(Op::Replaced),
                next: rip + 2,
                short: false,
            },
        );
        assert_eq!(c.get(rip, &bytes), None);
    }

    #[test]
    fn span3_selects_qword_oword_or_none_across_all_16_alignments() {
        for off in 0..16u64 {
            let at = 0x1000 + off;
            let got = span3(at);
            match off {
                0..=5 => assert_eq!(got, Some((0x1000, 8)), "offset {off}"),
                6 | 7 => assert_eq!(got, Some((0x1000, 16)), "offset {off}"),
                8..=13 => assert_eq!(got, Some((0x1008, 8)), "offset {off}"),
                14 | 15 => assert_eq!(got, None, "offset {off}"),
                _ => unreachable!(),
            }
        }
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn concurrent_24_thread_mwaitx_and_monitorx_faults_patch_atomically_and_honor_switch() {
        use std::sync::atomic::Ordering::{Acquire, SeqCst};

        #[unsafe(naked)]
        extern "system" fn fixture() {
            core::arch::naked_asm!(
                "int3",
                // k = 0 (+0): 8-byte aligned monitorx (+0) & mwaitx (+3), ret (+6)
                ".p2align 4, 0xcc",
                ".byte 0x0f, 0x01, 0xfa",
                ".byte 0x0f, 0x01, 0xfb",
                "ret",
                // k = 1 (+16): 8-byte edge monitorx (+5), ret (+8)
                ".p2align 4, 0xcc",
                ".rept 5",
                "nop",
                ".endr",
                ".byte 0x0f, 0x01, 0xfa",
                "ret",
                // k = 2 (+32): upper-qword 8-byte mwaitx (+11), ret (+14)
                ".p2align 4, 0xcc",
                ".rept 11",
                "nop",
                ".endr",
                ".byte 0x0f, 0x01, 0xfb",
                "ret",
                // k = 3 (+48): cross-8-byte offset 6 monitorx (+6), ret (+9)
                ".p2align 4, 0xcc",
                ".rept 6",
                "nop",
                ".endr",
                ".byte 0x0f, 0x01, 0xfa",
                "ret",
                // k = 4 (+64): cross-8-byte offset 6 mwaitx (+6), ret (+9)
                ".p2align 4, 0xcc",
                ".rept 6",
                "nop",
                ".endr",
                ".byte 0x0f, 0x01, 0xfb",
                "ret",
                // k = 5 (+80): cross-8-byte offset 7 monitorx (+7), ret (+10)
                ".p2align 4, 0xcc",
                ".rept 7",
                "nop",
                ".endr",
                ".byte 0x0f, 0x01, 0xfa",
                "ret",
                // k = 6 (+96): cross-8-byte offset 7 mwaitx (+7), ret (+10)
                ".p2align 4, 0xcc",
                ".rept 7",
                "nop",
                ".endr",
                ".byte 0x0f, 0x01, 0xfb",
                "ret",
                // k = 7..8 (+112, 32 bytes): cross-16-byte offset 14 monitorx (+14), ret (+17)
                ".p2align 4, 0xcc",
                ".rept 14",
                "nop",
                ".endr",
                ".byte 0x0f, 0x01, 0xfa",
                "ret",
                // k = 9..10 (+144, 32 bytes): cross-16-byte offset 15 mwaitx (+15), ret (+18)
                ".p2align 4, 0xcc",
                ".rept 15",
                "nop",
                ".endr",
                ".byte 0x0f, 0x01, 0xfb",
                "ret",
                // k = 11 (+176): disabled-switch sites (`REVIVE_PATCH_MWAITX=0`)
                ".p2align 4, 0xcc",
                ".byte 0x0f, 0x01, 0xfa",
                ".byte 0x0f, 0x01, 0xfb",
                ".byte 0x0f, 0x01, 0xfb",
                "ret",
            )
        }

        struct RestoreSwitch(bool);
        impl Drop for RestoreSwitch {
            fn drop(&mut self) {
                PATCH_MWAITX_ENABLED.store(self.0, SeqCst);
            }
        }

        let first = (fixture as *const () as u64 + 1).next_multiple_of(16);
        let has_cmpxchg16b = std::arch::is_x86_feature_detected!("cmpxchg16b");

        let fault_at = |at: u64| -> u64 {
            let mut ctx = CONTEXT {
                Rip: at,
                ..Default::default()
            };
            // SAFETY: synthetic fault context pointing at mapped executable fixture bytes.
            let handled = unsafe { emulate(&mut ctx) };
            assert_eq!(handled, -1, "emulate failed at {at:#x}");
            ctx.Rip
        };

        // 1. Test `REVIVE_PATCH_MWAITX=0` opt-out under 24-thread oversubscription first.
        let prev = PATCH_MWAITX_ENABLED.swap(false, SeqCst);
        let _restore = RestoreSwitch(prev);
        for (at, expected_old) in [
            (first + 176, mwaitx_patch::MONITORX_OLD),
            (first + 176 + 3, mwaitx_patch::MWAITX_OLD),
            (first + 176 + 6, mwaitx_patch::MWAITX_OLD),
        ] {
            // SAFETY: readable 3-byte instruction in `fixture`.
            let before = unsafe { std::slice::from_raw_parts(at as *const u8, 3) };
            assert_eq!(before, expected_old);
            let barrier = std::sync::Barrier::new(24);
            std::thread::scope(|scope| {
                for _ in 0..24 {
                    scope.spawn(|| {
                        barrier.wait();
                        assert_eq!(fault_at(at), at + 3);
                    });
                }
            });
            assert!(!mwaitx_patch::resumes(at));
            // SAFETY: all 24 threads joined; bytes must remain untouched when disabled.
            let after = unsafe { std::slice::from_raw_parts(at as *const u8, 3) };
            assert_eq!(after, expected_old);
        }

        // 2. Enable `REVIVE_PATCH_MWAITX=1` and stress 8-byte, cross-8-byte, and cross-16-byte sites.
        PATCH_MWAITX_ENABLED.store(true, SeqCst);
        let cases: [(u64, [u8; 3], [u8; 3], bool); 9] = [
            (
                first,
                mwaitx_patch::MONITORX_OLD,
                mwaitx_patch::MONITORX_NEW,
                true,
            ),
            (
                first + 3,
                mwaitx_patch::MWAITX_OLD,
                mwaitx_patch::MWAITX_NEW,
                true,
            ),
            (
                first + 16 + 5,
                mwaitx_patch::MONITORX_OLD,
                mwaitx_patch::MONITORX_NEW,
                true,
            ),
            (
                first + 32 + 11,
                mwaitx_patch::MWAITX_OLD,
                mwaitx_patch::MWAITX_NEW,
                true,
            ),
            (
                first + 48 + 6,
                mwaitx_patch::MONITORX_OLD,
                mwaitx_patch::MONITORX_NEW,
                has_cmpxchg16b,
            ),
            (
                first + 64 + 6,
                mwaitx_patch::MWAITX_OLD,
                mwaitx_patch::MWAITX_NEW,
                has_cmpxchg16b,
            ),
            (
                first + 80 + 7,
                mwaitx_patch::MONITORX_OLD,
                mwaitx_patch::MONITORX_NEW,
                has_cmpxchg16b,
            ),
            (
                first + 96 + 7,
                mwaitx_patch::MWAITX_OLD,
                mwaitx_patch::MWAITX_NEW,
                has_cmpxchg16b,
            ),
            // Cross-16-byte sites (`(at & 15) >= 14`) stay unpatched so no thread ever sees torn bytes.
            (
                first + 112 + 14,
                mwaitx_patch::MONITORX_OLD,
                mwaitx_patch::MONITORX_OLD,
                false,
            ),
        ];

        for (at, expected_old, expected_after, should_patch) in cases {
            // SAFETY: readable 3-byte instruction in `fixture`.
            let before = unsafe { std::slice::from_raw_parts(at as *const u8, 3) };
            assert_eq!(before, expected_old, "fixture mismatch at {at:#x}");

            let barrier = std::sync::Barrier::new(24);
            std::thread::scope(|scope| {
                for _ in 0..24 {
                    scope.spawn(|| {
                        barrier.wait();
                        let next_rip = fault_at(at);
                        if should_patch {
                            assert!(
                                next_rip == at || next_rip == at + 3,
                                "unexpected Rip {next_rip:#x} for {at:#x}"
                            );
                        } else {
                            assert_eq!(next_rip, at + 3);
                        }
                    });
                }
            });

            // If another parallel test held `REPLACING` throughout the 24-thread burst,
            // wait until `REPLACING` clears and trigger one clean fault to finalize the site.
            if should_patch && !mwaitx_patch::resumes(at) {
                while REPLACING.load(Acquire) {
                    std::thread::yield_now();
                }
                let _ = fault_at(at);
            }

            assert_eq!(
                mwaitx_patch::resumes(at),
                should_patch,
                "resumes mismatch at {at:#x}"
            );
            assert_eq!(
                fault_at(at),
                if should_patch { at } else { at + 3 },
                "late fault behavior at {at:#x}"
            );
            // SAFETY: all writers have finished.
            let after = unsafe { std::slice::from_raw_parts(at as *const u8, 3) };
            assert_eq!(after, expected_after, "patched bytes mismatch at {at:#x}");
        }

        // Also check cross-16-byte `mwaitx` at offset 15 (`first + 144 + 15`).
        let cross16_mwaitx = first + 144 + 15;
        let barrier = std::sync::Barrier::new(24);
        std::thread::scope(|scope| {
            for _ in 0..24 {
                scope.spawn(|| {
                    barrier.wait();
                    assert_eq!(fault_at(cross16_mwaitx), cross16_mwaitx + 3);
                });
            }
        });
        assert!(!mwaitx_patch::resumes(cross16_mwaitx));

        // 3. Execute patched leaf blocks natively on the CPU (`rax = 0` proves
        // `0F 1F 00` `nop dword ptr [rax]` never dereferences `rax`, and flags/RSP stay intact).
        if has_cmpxchg16b {
            for entry in [
                first,
                first + 16,
                first + 32,
                first + 48,
                first + 64,
                first + 80,
                first + 96,
            ] {
                let (mut rax, mut rcx) = (0u64, 0x1234_5678_9ABC_DEF0u64);
                let (flags_in, flags_out, rsp_in, rsp_out): (u64, u64, u64, u64);
                // SAFETY: each block is `nop* -> patched monitorx/mwaitx -> ret`.
                unsafe {
                    std::arch::asm!(
                        "stc",
                        "pushfq",
                        "pop {fi}",
                        "mov {ri}, rsp",
                        "call {target}",
                        "mov {ro}, rsp",
                        "pushfq",
                        "pop {fo}",
                        target = in(reg) entry,
                        inout("rax") rax,
                        inout("rcx") rcx,
                        fi = out(reg) flags_in,
                        fo = out(reg) flags_out,
                        ri = out(reg) rsp_in,
                        ro = out(reg) rsp_out,
                    );
                }
                assert_eq!(rax, 0);
                assert_eq!(rcx, 0x1234_5678_9ABC_DEF0);
                assert_eq!(flags_out, flags_in);
                assert_eq!(rsp_out, rsp_in);
            }
        }
    }
}
