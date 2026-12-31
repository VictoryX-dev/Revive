// Adapted from skuza-oss/vodka v0.8.0 and larp-more-better v0.7.0 (GPL-3.0-or-later);
// configured from `crash::report_crashes` before title code runs.
//
//! SSE4a `insertq` and `extrq` done natively on hosts lacking SSE4a (Intel):
//! where a `>= 5`-byte instruction first faults, it becomes a `call rel32` to a
//! native legacy-SSE2 thunk that computes the exact bit-field operation without
//! touching any GPR, `RFLAGS`, other XMM registers, or live upper YMM/ZMM bits.
//!
//! The title runs SSE4a bit-field instructions in code that executes every
//! frame: on an Intel host without SSE4a each unpatched execution raises a
//! `#UD` kernel exception into VEH. Immediate-form `insertq` and `extrq` are
//! 6 or 7 bytes, and REX-prefixed register-form `insertq` and `extrq` are 5
//! bytes, so a 5-byte `call rel32` (plus canonical multi-byte NOPs for bytes
//! past 5) fits strictly within the faulting instruction's own boundary.
//! Instructions shorter than 5 bytes (4-byte unprefixed register `extrq` /
//! `insertq`) are never patched so nothing past the instruction boundary is
//! ever touched.
//!
//! Every instruction emitted inside a thunk uses legacy SSE2 prefixes (`66` /
//! `F3`), never VEX/EVEX, so upper YMM/ZMM bits `[MAXVL-1:128]` remain
//! unmodified on every XMM register (matching hardware legacy SSE4a semantics),
//! and `RFLAGS` is never touched.
//!
//! A site is patched where it faults, never found by scanning. The bytes change
//! in one atomic compare-exchange of the aligned 8 or 16 bytes holding them, so
//! concurrent threads see either the old instruction or the call, never torn
//! bytes; a thread that faulted on the old one and later observes `0xE8`
//! resumes at the same address ([`resumes`]).
//!
//! Each thunk carries Windows x64 unwind data ([`Layout`]), so stack walks
//! inside one find the caller's frame. `REVIVE_PATCH_INSERTQ=0` disables all
//! SSE4a thunk patching and leaves every execution to VEH emulation.

/// The switch that turns SSE4a native thunk patching off.
const SWITCH: &str = "REVIVE_PATCH_INSERTQ";

/// Bytes of a thunk page one thunk, its aligned 16-byte constant, its unwind
/// info, and its two `RUNTIME_FUNCTION` entries occupy (`4096 / 256 = 16`
/// thunks per 4 KiB page).
const SLOT: usize = 256;

/// Sites remembered (patched or refused); past this, sites stay emulated.
const SITES: usize = 1024;

/// Shortest and longest instruction lengths eligible for in-place `call rel32`
/// replacement (`< 5` bytes can never fit a 5-byte `call rel32`).
const MIN_SITE_LEN: usize = 5;
const MAX_SITE_LEN: usize = 15;

/// SSE4a operations supported by the native legacy-SSE2 JIT thunk emitter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ThunkOp {
    /// `extrq xmm<dst>, len, index` (`66 [REX] 0F 78 /0 ib ib`, 6–7 bytes).
    ExtrqImm { dst: usize, len: u8, index: u8 },
    /// `extrq xmm<dst>, xmm<src>` (`66 REX 0F 79 /r`, 5+ bytes).
    ExtrqReg { dst: usize, src: usize },
    /// `insertq xmm<dst>, xmm<src>, len, index` (`F2 [REX] 0F 78 /r ib ib`, 6–7 bytes).
    InsertqImm {
        dst: usize,
        src: usize,
        len: u8,
        index: u8,
    },
    /// `insertq xmm<dst>, xmm<src>` (`F2 REX 0F 79 /r`, 5+ bytes).
    InsertqReg { dst: usize, src: usize },
}

impl ThunkOp {
    #[cfg(any(windows, test))]
    fn kind_name(self) -> &'static str {
        match self {
            Self::ExtrqImm { .. } => "extrq (imm)",
            Self::ExtrqReg { .. } => "extrq (reg)",
            Self::InsertqImm { .. } => "insertq (imm)",
            Self::InsertqReg { .. } => "insertq (reg)",
        }
    }

    #[cfg(any(windows, test))]
    fn expected_op(self) -> super::Op {
        match self {
            Self::ExtrqImm { dst, len, index } => super::Op::Extrq {
                dst,
                field: super::Field::Immediate { len, index },
            },
            Self::ExtrqReg { dst, src } => super::Op::Extrq {
                dst,
                field: super::Field::Register(src),
            },
            Self::InsertqImm {
                dst,
                src,
                len,
                index,
            } => super::Op::Insertq {
                dst,
                src,
                field: super::Field::Immediate { len, index },
            },
            Self::InsertqReg { dst, src } => super::Op::Insertq {
                dst,
                src,
                field: super::Field::Register(src),
            },
        }
    }
}

/// Where a thunk's parts sit in its slot, from the slot's start (aligned to
/// 16, as the constant must be for `pand`). The slot ends with room for its
/// two `RUNTIME_FUNCTION` entries, written when it is placed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Layout {
    /// The slot's bytes: code, 16-byte aligned constant, unwind data.
    bytes: Vec<u8>,
    /// Offset of `ret`, the last byte of code: the first function ends there,
    /// and a second (no unwind codes: the return address sits at `[rsp]`)
    /// covers `ret` itself.
    ret: usize,
    /// Offset of the `UNWIND_INFO` covering `0..ret` and `ret..ret + 1`.
    unwind: usize,
    unwind_ret: usize,
    /// Offset of the two 12-byte `RUNTIME_FUNCTION` entries.
    functions: usize,
}

/// `lea rsp, [rsp - alloc]` and `lea rsp, [rsp + alloc]` (5 bytes each, no flag
/// modifications), plus the 8-byte `UNWIND_INFO` (`UWOP_ALLOC_SMALL`).
fn frame_prolog_epilog(alloc: u8) -> ([u8; 5], [u8; 5], [u8; 8]) {
    debug_assert!((8..=128).contains(&alloc) && alloc.is_multiple_of(8));
    let prolog = [0x48, 0x8D, 0x64, 0x24, (-(alloc as i8)) as u8];
    let epilog = [0x48, 0x8D, 0x64, 0x24, alloc];
    let op_info = (alloc - 8) / 8;
    let unwind = [0x01, 5, 1, 0, 5, (op_info << 4) | 2, 0, 0];
    (prolog, epilog, unwind)
}

/// Picks `N` distinct scratch XMM registers in `xmm0..xmm7` avoiding `a` and `b`.
/// Choosing `< 8` avoids REX prefixes on stack spills and scratch-only ops.
fn pick_scratches<const N: usize>(a: usize, b: usize) -> Option<[u8; N]> {
    let mut out = [0u8; N];
    let mut found = 0usize;
    for reg in 0..8u8 {
        let r = usize::from(reg);
        if r != a && r != b {
            out[found] = reg;
            found += 1;
            if found == N {
                return Some(out);
            }
        }
    }
    None
}

/// Legacy SSE encoding helper: `prefix [REX] 0F op ModRM`, never VEX/EVEX.
fn emit_sse(code: &mut Vec<u8>, prefix: u8, op: u8, reg: u8, rm: u8, mode: u8) {
    code.push(prefix);
    let rex = 0x40 | ((reg >> 3) << 2) | (rm >> 3);
    if rex != 0x40 {
        code.push(rex);
    }
    code.extend_from_slice(&[0x0F, op, mode | ((reg & 7) << 3) | (rm & 7)]);
}

/// Emits `movdqu [rsp + offset], xmm<s>` (`s < 8`, `offset` in `0, 16, 32, 48`).
fn emit_save_xmm(code: &mut Vec<u8>, s: u8, offset: u8) {
    debug_assert!(s < 8);
    if offset == 0 {
        emit_sse(code, 0xF3, 0x7F, s, 4, 0x00);
        code.push(0x24);
    } else {
        emit_sse(code, 0xF3, 0x7F, s, 4, 0x40);
        code.extend_from_slice(&[0x24, offset]);
    }
}

/// Emits `movdqu xmm<s>, [rsp + offset]` (`s < 8`, `offset` in `0, 16, 32, 48`).
fn emit_restore_xmm(code: &mut Vec<u8>, s: u8, offset: u8) {
    debug_assert!(s < 8);
    if offset == 0 {
        emit_sse(code, 0xF3, 0x6F, s, 4, 0x00);
        code.push(0x24);
    } else {
        emit_sse(code, 0xF3, 0x6F, s, 4, 0x40);
        code.extend_from_slice(&[0x24, offset]);
    }
}

/// Emits `pand xmm<reg>, [rip + disp32]` and records the 4-byte displacement offset.
fn emit_pand_rip(code: &mut Vec<u8>, reg: u8, disps: &mut Vec<usize>) {
    emit_sse(code, 0x66, 0xDB, reg, 5, 0x00);
    disps.push(code.len());
    code.extend_from_slice(&[0; 4]);
}

/// Finalizes a thunk slot with its 16-byte aligned `[const_lo, 0]` constant,
/// patches all RIP-relative `pand` displacements, and appends unwind tables.
fn finish_layout(
    mut code: Vec<u8>,
    ret: usize,
    const_lo: u64,
    const_disps: &[usize],
    unwind_bytes: &[u8],
) -> Option<Layout> {
    code.resize(code.len().next_multiple_of(16), 0xCC);
    let const_at = code.len();
    code.extend_from_slice(&const_lo.to_le_bytes());
    code.extend_from_slice(&0u64.to_le_bytes());
    for &disp_at in const_disps {
        let disp = i32::try_from(const_at as isize - (disp_at + 4) as isize).ok()?;
        code[disp_at..disp_at + 4].copy_from_slice(&disp.to_le_bytes());
    }
    let unwind = code.len();
    code.extend_from_slice(unwind_bytes);
    let unwind_ret = code.len();
    code.extend_from_slice(&[0x01, 0, 0, 0]);
    let functions = code.len();
    (functions + 2 * 12 <= SLOT).then_some(Layout {
        bytes: code,
        ret,
        unwind,
        unwind_ret,
        functions,
    })
}

/// Builds the native legacy-SSE2 thunk [`Layout`] for any [`ThunkOp`], handling
/// all `len` (`0..=64`), all `index` (`0..=63`), `len + index > 64`, and
/// `dst == src` with bit-exact equivalence to [`super::extrq`] / [`super::insertq`].
fn layout_for(op: ThunkOp) -> Option<Layout> {
    let mut code = Vec::with_capacity(SLOT);
    let mut disps = Vec::with_capacity(2);

    match op {
        ThunkOp::ExtrqImm { dst, len, index } => {
            if dst > 15 {
                return None;
            }
            let d = dst as u8;
            let mask = super::field_mask(len);
            let at = index & 63;
            if at != 0 {
                // psrlq xmm<dst>, at
                emit_sse(&mut code, 0x66, 0x73, 2, d, 0xC0);
                code.push(at);
            }
            // pand xmm<dst>, [rip + mask_const] (masks low qword and zeroes high qword)
            emit_pand_rip(&mut code, d, &mut disps);
            let ret = code.len();
            code.push(0xC3);
            finish_layout(code, ret, mask, &disps, &[0x01, 0, 0, 0])
        }

        ThunkOp::InsertqImm {
            dst,
            src,
            len,
            index,
        } => {
            if dst > 15 || src > 15 {
                return None;
            }
            let [s] = pick_scratches::<1>(dst, src)?;
            let (d, from) = (dst as u8, src as u8);
            let mask = super::field_mask(len);
            let at = index & 63;
            // `(dst & !(mask << at)) | ((src & mask) << at)` equals
            // `dst ^ (((src << at) ^ dst) & (mask << at))` for all `len` and `at`,
            // including when `len + at > 64` (bits shifted past 63 drop cleanly).
            let field = mask << u32::from(at);
            let (prolog, epilog, unwind) = frame_prolog_epilog(16);

            code.extend_from_slice(&prolog);
            emit_save_xmm(&mut code, s, 0);
            // movdqa xmm<s>, xmm<src>
            emit_sse(&mut code, 0x66, 0x6F, s, from, 0xC0);
            if at != 0 {
                // psllq xmm<s>, at
                emit_sse(&mut code, 0x66, 0x73, 6, s, 0xC0);
                code.push(at);
            }
            // pxor xmm<s>, xmm<dst>
            emit_sse(&mut code, 0x66, 0xEF, s, d, 0xC0);
            // pand xmm<s>, [rip + field_const] (`[field, 0]`)
            emit_pand_rip(&mut code, s, &mut disps);
            // movq xmm<dst>, xmm<dst> (zeroes dst[127:64], preserves YMM/ZMM[MAXVL-1:128])
            emit_sse(&mut code, 0xF3, 0x7E, d, d, 0xC0);
            // pxor xmm<dst>, xmm<s>
            emit_sse(&mut code, 0x66, 0xEF, d, s, 0xC0);
            emit_restore_xmm(&mut code, s, 0);
            code.extend_from_slice(&epilog);
            let ret = code.len();
            code.push(0xC3);
            finish_layout(code, ret, field, &disps, &unwind)
        }

        ThunkOp::ExtrqReg { dst, src } => {
            if dst > 15 || src > 15 {
                return None;
            }
            let [s1, s2] = pick_scratches::<2>(dst, src)?;
            let (d, from) = (dst as u8, src as u8);
            let (prolog, epilog, unwind) = frame_prolog_epilog(32);

            code.extend_from_slice(&prolog);
            emit_save_xmm(&mut code, s1, 0);
            emit_save_xmm(&mut code, s2, 16);

            // Capture control = xmm<src>.lo before modifying xmm<dst> (safe when dst == src).
            emit_sse(&mut code, 0x66, 0x6F, s1, from, 0xC0); // movdqa s1, src
            emit_sse(&mut code, 0x66, 0x6F, s2, s1, 0xC0); // movdqa s2, s1
            emit_sse(&mut code, 0x66, 0x73, 2, s2, 0xC0); // psrlq s2, 8
            code.push(8);
            emit_pand_rip(&mut code, s2, &mut disps); // pand s2, [63, 0] -> index
            emit_sse(&mut code, 0x66, 0xD3, d, s2, 0xC0); // psrlq dst, s2

            // rshift = (0 - control) & 63 -> 0 when len==0 (mask = u64::MAX), else 64 - len.
            emit_sse(&mut code, 0x66, 0xEF, s2, s2, 0xC0); // pxor s2, s2
            emit_sse(&mut code, 0x66, 0xFB, s2, s1, 0xC0); // psubq s2, s1
            emit_pand_rip(&mut code, s2, &mut disps); // pand s2, [63, 0] -> rshift

            emit_sse(&mut code, 0x66, 0x76, s1, s1, 0xC0); // pcmpeqd s1, s1
            emit_sse(&mut code, 0xF3, 0x7E, s1, s1, 0xC0); // movq s1, s1 -> [u64::MAX, 0]
            emit_sse(&mut code, 0x66, 0xD3, s1, s2, 0xC0); // psrlq s1, s2 -> [field_mask(len), 0]
            emit_sse(&mut code, 0x66, 0xDB, d, s1, 0xC0); // pand dst, s1 (masks lo, zeroes hi)

            emit_restore_xmm(&mut code, s1, 0);
            emit_restore_xmm(&mut code, s2, 16);
            code.extend_from_slice(&epilog);
            let ret = code.len();
            code.push(0xC3);
            finish_layout(code, ret, 63, &disps, &unwind)
        }

        ThunkOp::InsertqReg { dst, src } => {
            if dst > 15 || src > 15 {
                return None;
            }
            let [s1, s2, s3, s4] = pick_scratches::<4>(dst, src)?;
            let (d, from) = (dst as u8, src as u8);
            let (prolog, epilog, unwind) = frame_prolog_epilog(64);

            code.extend_from_slice(&prolog);
            emit_save_xmm(&mut code, s1, 0);
            emit_save_xmm(&mut code, s2, 16);
            emit_save_xmm(&mut code, s3, 32);
            emit_save_xmm(&mut code, s4, 48);

            // Capture src.lo (value) in s3 and src.hi (control) in s1 before touching dst.
            emit_sse(&mut code, 0x66, 0x6F, s1, from, 0xC0); // movdqa s1, src
            emit_sse(&mut code, 0xF3, 0x7E, s3, s1, 0xC0); // movq s3, s1 -> [src_lo, 0]
            emit_sse(&mut code, 0x66, 0x73, 3, s1, 0xC0); // psrldq s1, 8 -> [control, 0]
            code.push(8);

            // s2 = (0 - control) & 63 (rshift for field_mask(len)).
            emit_sse(&mut code, 0x66, 0xEF, s2, s2, 0xC0); // pxor s2, s2
            emit_sse(&mut code, 0x66, 0xFB, s2, s1, 0xC0); // psubq s2, s1
            emit_pand_rip(&mut code, s2, &mut disps); // pand s2, [63, 0]

            // s1 = (control >> 8) & 63 (bit index `at`).
            emit_sse(&mut code, 0x66, 0x73, 2, s1, 0xC0); // psrlq s1, 8
            code.push(8);
            emit_pand_rip(&mut code, s1, &mut disps); // pand s1, [63, 0]

            // s3.lo = (src_lo << at) ^ dst_lo.
            emit_sse(&mut code, 0x66, 0xF3, s3, s1, 0xC0); // psllq s3, s1
            emit_sse(&mut code, 0x66, 0xEF, s3, d, 0xC0); // pxor s3, dst

            // s4 = [(u64::MAX >> rshift) << at, 0] = [field, 0].
            emit_sse(&mut code, 0x66, 0x76, s4, s4, 0xC0); // pcmpeqd s4, s4
            emit_sse(&mut code, 0xF3, 0x7E, s4, s4, 0xC0); // movq s4, s4 -> [u64::MAX, 0]
            emit_sse(&mut code, 0x66, 0xD3, s4, s2, 0xC0); // psrlq s4, s2 -> [mask, 0]
            emit_sse(&mut code, 0x66, 0xF3, s4, s1, 0xC0); // psllq s4, s1 -> [field, 0]

            // Merge into dst and clear dst[127:64].
            emit_sse(&mut code, 0x66, 0xDB, s3, s4, 0xC0); // pand s3, s4
            emit_sse(&mut code, 0xF3, 0x7E, d, d, 0xC0); // movq dst, dst -> [dst_lo, 0]
            emit_sse(&mut code, 0x66, 0xEF, d, s3, 0xC0); // pxor dst, s3

            emit_restore_xmm(&mut code, s1, 0);
            emit_restore_xmm(&mut code, s2, 16);
            emit_restore_xmm(&mut code, s3, 32);
            emit_restore_xmm(&mut code, s4, 48);
            code.extend_from_slice(&epilog);
            let ret = code.len();
            code.push(0xC3);
            finish_layout(code, ret, 63, &disps, &unwind)
        }
    }
}

/// Convenience wrapper for immediate-form `insertq` layout construction.
#[cfg(test)]
fn layout(dst: usize, src: usize, len: u8, index: u8) -> Option<Layout> {
    layout_for(ThunkOp::InsertqImm {
        dst,
        src,
        len,
        index,
    })
}

/// The bytes a site of `n` bytes (`5..=15`) becomes: 5-byte `call rel32` to the
/// thunk followed by canonical Intel multi-byte NOPs covering `5..n`.
/// Returns `None` if `n < 5` (never overwrites past the faulting instruction!)
/// or `n > 15`.
fn site_bytes(rel: i32, n: usize) -> Option<[u8; MAX_SITE_LEN]> {
    if !(MIN_SITE_LEN..=MAX_SITE_LEN).contains(&n) {
        return None;
    }
    let mut new = [0u8; MAX_SITE_LEN];
    new[0] = 0xE8;
    new[1..5].copy_from_slice(&rel.to_le_bytes());
    let nop: &[u8] = match n - 5 {
        0 => &[],
        1 => &[0x90],
        2 => &[0x66, 0x90],
        3 => &[0x0F, 0x1F, 0x00],
        4 => &[0x0F, 0x1F, 0x40, 0x00],
        5 => &[0x0F, 0x1F, 0x44, 0x00, 0x00],
        6 => &[0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00],
        7 => &[0x0F, 0x1F, 0x80, 0x00, 0x00, 0x00, 0x00],
        8 => &[0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        9 => &[0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        10 => &[0x66, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        _ => return None,
    };
    new[5..n].copy_from_slice(nop);
    Some(new)
}

/// The naturally aligned 8 or 16 bytes holding `n` bytes at `at`: `(start,
/// width)`. `None` when they cross a 16-byte boundary.
fn span(at: u64, n: usize) -> Option<(u64, usize)> {
    [8usize, 16].into_iter().find_map(|width| {
        let start = at & !(width as u64 - 1);
        (at + n as u64 <= start + width as u64).then_some((start, width))
    })
}

#[cfg(windows)]
pub(super) use host::{configure, patch_op, resumes};

#[cfg(windows)]
mod host {
    use super::{
        Layout, MAX_SITE_LEN, MIN_SITE_LEN, SITES, SLOT, SWITCH, ThunkOp, layout_for, site_bytes,
        span,
    };
    use std::sync::atomic::{
        AtomicBool, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        FlushInstructionCache, IMAGE_RUNTIME_FUNCTION_ENTRY, IMAGE_RUNTIME_FUNCTION_ENTRY_0,
        RtlAddFunctionTable,
    };
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_IMAGE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY, VirtualProtect, VirtualQuery,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// Current thunk page and the bytes taken from it (mutated only while
    /// `REPLACING` is held).
    pub(super) struct Pool {
        pub(super) page: AtomicU64,
        pub(super) used: AtomicU64,
    }

    impl Pool {
        pub(super) const fn new() -> Self {
            Self {
                page: AtomicU64::new(0),
                used: AtomicU64::new(0),
            }
        }

        /// Writes `slot` into a thunk page within `rel32` reach of `at`, and
        /// registers its two functions' unwind data. Returns the thunk's address.
        ///
        /// # Safety
        /// The caller serializes mutations to this pool (e.g. holds `REPLACING`).
        pub(super) unsafe fn place(&self, at: u64, slot: &Layout) -> Result<u64, &'static str> {
            let reach = |page: u64| page.abs_diff(at) < (1u64 << 31) - 4096;
            let mut page = self.page.load(Relaxed);
            let mut used = self.used.load(Relaxed) as usize;
            let fresh_page = page == 0 || !reach(page) || used + SLOT > 4096;
            if fresh_page {
                let fresh = crate::tls::near_block(at as usize & !0xFFFF, 0x1_0000, 4096)
                    .map_err(|_| "no free page near it")?;
                page = fresh as u64;
                used = 0;
            }
            let thunk = page + used as u64;
            let rva = |offset: usize| (thunk - page) as u32 + offset as u32;
            let entry = |begin: usize, end: usize, unwind: usize| IMAGE_RUNTIME_FUNCTION_ENTRY {
                BeginAddress: rva(begin),
                EndAddress: rva(end),
                Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 {
                    UnwindInfoAddress: rva(unwind),
                },
            };
            let table = [
                entry(0, slot.ret, slot.unwind),
                entry(slot.ret, slot.ret + 1, slot.unwind_ret),
            ];
            let functions = (thunk + slot.functions as u64) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY;
            let mut was = 0;
            // SAFETY: our page; the slot from `used` on is unused, and
            // `functions` is 4-aligned within it. Existing pages already hold
            // live thunks that other threads may be executing, so keep execute
            // permission while writing (`PAGE_EXECUTE_READWRITE`); fresh pages
            // from `near_block` are already `PAGE_READWRITE` and unreachable.
            unsafe {
                if !fresh_page
                    && VirtualProtect(page as _, 4096, PAGE_EXECUTE_READWRITE, &mut was) == 0
                {
                    return Err("its thunk page cannot be written");
                }
                std::ptr::copy_nonoverlapping(
                    slot.bytes.as_ptr(),
                    thunk as *mut u8,
                    slot.bytes.len(),
                );
                std::ptr::copy_nonoverlapping(table.as_ptr(), functions, 2);
                if VirtualProtect(page as _, 4096, PAGE_EXECUTE_READ, &mut was) == 0
                    || FlushInstructionCache(GetCurrentProcess(), thunk as _, SLOT) == 0
                {
                    return Err("its thunk cannot be published");
                }
            }
            if fresh_page {
                self.page.store(page, Relaxed);
            }
            self.used.store((used + SLOT) as u64, Relaxed);
            // SAFETY: the entries stay in the page, which holds their code.
            if !unsafe { RtlAddFunctionTable(functions, 2, page) } {
                return Err("its unwind data was refused");
            }
            Ok(thunk)
        }
    }

    pub(super) struct State<'a> {
        pub(super) pool: &'a Pool,
        pub(super) tried: &'a [AtomicU64],
    }

    /// Whether sites are patched (read once, before the title runs).
    static ON: AtomicBool = AtomicBool::new(false);
    /// Sites tried: the address shifted left by one, the low bit set when
    /// its bytes are (being) replaced by the call; 0 when free.
    static TRIED: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
    /// The thunk page in use, and the bytes of it taken (only the thread
    /// holding `REPLACING` touches them).
    static POOL: Pool = Pool::new();

    /// Reads [`SWITCH`] once: on unless it says off.
    pub(in super::super) fn configure() {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            let on = std::env::var_os(SWITCH).is_none() || vx_core::switch::on(SWITCH);
            ON.store(on, Relaxed);
        });
    }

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

    pub(super) fn has_free_slot_in(table: &[AtomicU64]) -> bool {
        table.iter().any(|s| s.load(Acquire) == 0)
    }

    /// Records `at`'s outcome, updating an existing entry in place so a
    /// rolled-back site never claims a second slot. Caller holds `REPLACING`.
    pub(super) fn remember_in(table: &[AtomicU64], at: u64, patched: bool) -> bool {
        if at == 0 {
            return false;
        }
        let value = at << 1 | u64::from(patched);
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

    pub(super) fn forget_patch_in(table: &[AtomicU64], at: u64) {
        if at == 0 {
            return;
        }
        for s in table {
            let _ = s.compare_exchange(at << 1 | 1, at << 1, Release, Relaxed);
        }
    }

    /// Whether the `0xE8` instruction at `at` is a site this module patched:
    /// a thread that faulted on its SSE4a instruction and read the bytes after
    /// they changed runs the call by resuming there.
    pub(in super::super) fn resumes(at: u64) -> bool {
        ON.load(Relaxed) && tried_in(&TRIED, at) == Some(true)
    }

    /// Replaces a `>= 5`-byte SSE4a `extrq` or `insertq` at `at`, ending at
    /// `next`, with a `call rel32` to its native SSE2 thunk ([`layout_for`]).
    /// Sites shorter than 5 bytes (4-byte unprefixed register forms) return
    /// immediately without consuming a `TRIED` slot or writing memory.
    ///
    /// # Safety
    /// `at` is the address of an instruction the processor ran, `next` the
    /// address after it.
    pub(in super::super) unsafe fn patch_op(at: u64, next: u64, op: ThunkOp) {
        let n = next.wrapping_sub(at) as usize;
        if !(MIN_SITE_LEN..=MAX_SITE_LEN).contains(&n)
            || !ON.load(Relaxed)
            || tried_in(&TRIED, at).is_some()
            || !has_free_slot_in(&TRIED)
        {
            return;
        }
        if super::super::REPLACING.swap(true, Acquire) {
            return;
        }
        if tried_in(&TRIED, at).is_none() && has_free_slot_in(&TRIED) {
            let state = State {
                pool: &POOL,
                tried: &TRIED,
            };
            let kind = op.kind_name();
            // SAFETY: forwarded from the caller; this thread holds `REPLACING`.
            match unsafe { replace_with(&state, at, next, op) } {
                Ok(()) => tracing::debug!(
                    at = format_args!("{at:#x}"),
                    "console instruction: {kind} calls a native thunk"
                ),
                Err(why) => {
                    remember_in(&TRIED, at, false);
                    tracing::debug!(
                        at = format_args!("{at:#x}"),
                        "console instruction: {kind} left to emulation: {why}"
                    );
                }
            }
        }
        super::super::REPLACING.store(false, Release);
    }

    /// [`patch_op`]'s work against explicit pool/table state, `REPLACING` held.
    pub(super) unsafe fn replace_with(
        state: &State<'_>,
        at: u64,
        next: u64,
        op: ThunkOp,
    ) -> Result<(), &'static str> {
        let n = next.wrapping_sub(at) as usize;
        if !(MIN_SITE_LEN..=MAX_SITE_LEN).contains(&n) {
            return Err("fewer than 5 or more than 15 bytes");
        }
        let (start, width) = span(at, n).ok_or("its bytes cross a 16-byte boundary")?;
        if width == 16 && !std::arch::is_x86_feature_detected!("cmpxchg16b") {
            return Err("no 16-byte compare-exchange");
        }
        if !in_image_code(at) {
            return Err("not code of a mapped image");
        }
        let slot = layout_for(op).ok_or("invalid register encoding")?;
        if !has_free_slot_in(state.tried) {
            return Err("no slot left to remember it");
        }
        // Recheck the instruction under the writer lock. A modified site
        // must not be overwritten using a stale exception's operands.
        let mut old = [0u8; MAX_SITE_LEN];
        // SAFETY: the whole aligned span lies on the executable image page.
        unsafe { std::ptr::copy_nonoverlapping(at as *const u8, old.as_mut_ptr(), n) };
        let decoded = super::super::classify(&old[..n], at);
        if decoded.next != next || decoded.op != Some(op.expected_op()) {
            return Err("the instruction changed");
        }
        // SAFETY: this thread holds `REPLACING`.
        let thunk = unsafe { state.pool.place(at, &slot) }?;
        let rel =
            i32::try_from(thunk as i64 - (at as i64 + 5)).map_err(|_| "its thunk out of reach")?;
        let new = site_bytes(rel, n).ok_or("fewer than 5 or more than 15 bytes")?;
        // Remembered before the bytes change, so that a thread reading them
        // after resumes ([`resumes`]).
        if !remember_in(state.tried, at, true) {
            return Err("no slot left to remember it");
        }
        // SAFETY: `start..start + width` holds the site, in an image's code.
        let written =
            unsafe { exchange(start, width, (at - start) as usize, &old[..n], &new[..n]) };
        if written.is_err() {
            forget_patch_in(state.tried, at);
        }
        written
    }

    fn in_image_code(at: u64) -> bool {
        // SAFETY: MEMORY_BASIC_INFORMATION is plain data.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a writable MEMORY_BASIC_INFORMATION.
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

    /// Replaces `old` with `new` at `offset` in the aligned `width` bytes at
    /// `start`, in one compare-exchange.
    ///
    /// # Safety
    /// `start..start + width` is code of the process.
    unsafe fn exchange(
        start: u64,
        width: usize,
        offset: usize,
        old: &[u8],
        new: &[u8],
    ) -> Result<(), &'static str> {
        use std::sync::atomic::Ordering::SeqCst;
        let word = start as *mut u8;
        let mut was = 0;
        // SAFETY: code of the process (whole pages are protected).
        if unsafe { VirtualProtect(word.cast(), width, PAGE_EXECUTE_READWRITE, &mut was) } == 0 {
            return Err("its protection cannot be changed");
        }
        let swap = |now: u128, next: u128| -> u128 {
            if width == 8 {
                // SAFETY: aligned, mapped and now writable.
                let cell = unsafe { AtomicU64::from_ptr(word.cast()) };
                u128::from(
                    cell.compare_exchange(now as u64, next as u64, SeqCst, SeqCst)
                        .unwrap_or_else(|v| v),
                )
            } else {
                // SAFETY: as above, aligned to 16.
                unsafe { std::arch::x86_64::cmpxchg16b(word.cast(), now, next, SeqCst, SeqCst) }
            }
        };
        // Exchanging 0 for 0 reads the span whole.
        let now = swap(0, 0);
        let mut bytes = now.to_le_bytes();
        let result = if bytes[offset..offset + old.len()] != *old {
            Err("its bytes are not the instruction's")
        } else {
            bytes[offset..offset + new.len()].copy_from_slice(new);
            if swap(now, u128::from_le_bytes(bytes)) == now {
                Ok(())
            } else {
                Err("its bytes changed meanwhile")
            }
        };
        // SAFETY: restoring the protection found; flushing what changed.
        unsafe {
            VirtualProtect(word.cast(), width, was, &mut was);
            FlushInstructionCache(GetCurrentProcess(), word.cast(), width);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_SITE_LEN, SITES, SLOT, ThunkOp, frame_prolog_epilog, layout, layout_for, site_bytes,
        span,
    };

    #[test]
    fn site_capacity_is_1024_and_sites_under_5_bytes_are_never_patched() {
        assert_eq!(SITES, 1024);
        for short in 0..5 {
            assert_eq!(site_bytes(0, short), None, "length {short} must fail");
        }
        assert_eq!(site_bytes(0, MAX_SITE_LEN + 1), None);

        let b5 = site_bytes(0x1122_3344, 5).expect("5-byte site");
        assert_eq!(&b5[..5], &[0xE8, 0x44, 0x33, 0x22, 0x11]);

        let b6 = site_bytes(0x1234, 6).expect("6-byte site");
        assert_eq!(&b6[..6], &[0xE8, 0x34, 0x12, 0, 0, 0x90]);

        let b7 = site_bytes(-5, 7).expect("7-byte site");
        assert_eq!(&b7[..7], &[0xE8, 0xFB, 0xFF, 0xFF, 0xFF, 0x66, 0x90]);

        // Every supported length 5..=15 decodes to `call` + zero or more valid `nop`s.
        for n in 5..=MAX_SITE_LEN {
            let bytes = site_bytes(0x40, n).expect("valid site");
            let mut dec = iced_x86::Decoder::with_ip(
                64,
                &bytes[..n],
                0x1_4000_0000,
                iced_x86::DecoderOptions::NONE,
            );
            let call = dec.decode();
            assert_eq!(call.code(), iced_x86::Code::Call_rel32_64);
            assert_eq!(call.len(), 5);
            if n > 5 {
                let nop = dec.decode();
                assert!(!nop.is_invalid(), "trailing nop invalid for len {n}");
                assert_eq!(nop.mnemonic(), iced_x86::Mnemonic::Nop);
                assert_eq!(nop.len(), n - 5);
            }
        }
    }

    #[test]
    fn a_span_holds_the_site_or_there_is_none() {
        assert_eq!(span(0x1000, 5), Some((0x1000, 8)));
        assert_eq!(span(0x1003, 5), Some((0x1000, 8)));
        assert_eq!(span(0x1004, 5), Some((0x1000, 16)));
        assert_eq!(span(0x100C, 5), None);
        assert_eq!(span(0x1000, 7), Some((0x1000, 8)));
        assert_eq!(span(0x1003, 6), Some((0x1000, 16)));
        assert_eq!(span(0x1006, 6), Some((0x1000, 16)));
        assert_eq!(span(0x100A, 6), Some((0x1008, 8)));
        assert_eq!(span(0x100B, 6), None);
    }

    #[test]
    fn all_fields_including_past_bit_63_build_valid_legacy_sse2_thunks() {
        assert!(layout(1, 2, 16, 56).is_some());
        assert!(layout(1, 2, 0, 1).is_some());
        assert!(layout(1, 2, 0, 0).is_some());
        assert!(layout(16, 2, 8, 0).is_none());
        assert!(
            layout_for(ThunkOp::ExtrqImm {
                dst: 16,
                len: 8,
                index: 0
            })
            .is_none()
        );
        assert!(layout_for(ThunkOp::ExtrqReg { dst: 0, src: 16 }).is_none());
        assert!(layout_for(ThunkOp::InsertqReg { dst: 16, src: 0 }).is_none());

        // Decode every thunk kind and verify zero invalid instructions and zero VEX/EVEX encodings.
        let ops = [
            ThunkOp::ExtrqImm {
                dst: 15,
                len: 16,
                index: 56,
            },
            ThunkOp::ExtrqImm {
                dst: 0,
                len: 0,
                index: 0,
            },
            ThunkOp::ExtrqReg { dst: 14, src: 14 },
            ThunkOp::InsertqImm {
                dst: 9,
                src: 13,
                len: 16,
                index: 56,
            },
            ThunkOp::InsertqReg { dst: 15, src: 15 },
        ];
        for op in ops {
            let slot = layout_for(op).expect("valid thunk");
            assert!(slot.functions + 24 <= SLOT);
            assert_eq!(
                (slot.unwind % 4, slot.unwind_ret % 4, slot.functions % 4),
                (0, 0, 0)
            );
            let mut dec = iced_x86::Decoder::with_ip(
                64,
                &slot.bytes[..=slot.ret],
                0x7FF0_0000_0000,
                iced_x86::DecoderOptions::NONE,
            );
            for ins in &mut dec {
                assert!(!ins.is_invalid(), "invalid instruction in {op:?}: {ins:?}");
                assert_eq!(
                    ins.encoding(),
                    iced_x86::EncodingKind::Legacy,
                    "non-legacy (VEX/EVEX) instruction would clobber upper YMM/ZMM in {op:?}: {ins:?}"
                );
            }
        }
    }

    /// Unwind data matches the exact stack allocation of every thunk kind.
    #[test]
    fn the_unwind_data_matches_the_prolog_for_all_four_thunk_kinds() {
        for (dst, src) in [(1, 2), (9, 14), (0, 0), (15, 15)] {
            // 1. ExtrqImm: leaf with 0 stack allocation.
            let s_ei = layout_for(ThunkOp::ExtrqImm {
                dst,
                len: 8,
                index: 4,
            })
            .unwrap();
            assert_eq!(s_ei.bytes[s_ei.ret], 0xC3);
            assert_eq!(&s_ei.bytes[s_ei.unwind..s_ei.unwind + 4], &[0x01, 0, 0, 0]);
            assert_eq!(
                &s_ei.bytes[s_ei.unwind_ret..s_ei.unwind_ret + 4],
                &[0x01, 0, 0, 0]
            );

            // 2. InsertqImm (16B), ExtrqReg (32B), InsertqReg (64B).
            for (op, alloc) in [
                (
                    ThunkOp::InsertqImm {
                        dst,
                        src,
                        len: 8,
                        index: 0,
                    },
                    16u8,
                ),
                (ThunkOp::ExtrqReg { dst, src }, 32),
                (ThunkOp::InsertqReg { dst, src }, 64),
            ] {
                let (prolog, epilog, unwind) = frame_prolog_epilog(alloc);
                let slot = layout_for(op).expect("a thunk");
                assert_eq!(slot.bytes[..5], prolog);
                assert_eq!(slot.bytes[slot.ret], 0xC3);
                assert_eq!(slot.bytes[slot.ret - 5..slot.ret], epilog);
                assert_eq!(slot.bytes[slot.unwind..slot.unwind + 8], unwind);
                assert_eq!(
                    slot.bytes[slot.unwind_ret..slot.unwind_ret + 4],
                    [0x01, 0, 0, 0]
                );
                assert!(slot.functions + 24 <= SLOT);
            }
        }
    }

    /// Exhaustively executes generated machine-code thunks on real executable
    /// pages across:
    /// - all `len` (`0..=64`) and `index` (`0..=63`), including `len + index > 64`,
    /// - all 256 `(dst, src)` combinations (`xmm0..xmm15`, including `dst == src`),
    /// - live `RFLAGS` with `CF|PF|AF|ZF|SF|OF` (`0x8D5`) ALL SET and ALL CLEAR,
    /// - all GPRs and all non-destination XMM registers preserved bit-for-bit,
    /// - upper YMM `[255:128]` bits preserved bit-for-bit when AVX is available.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn all_four_sse4a_thunk_kinds_match_reference_across_full_grid_xmm_pairs_flags_and_ymm() {
        use std::arch::x86_64::__m128i;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc,
            VirtualFree, VirtualProtect,
        };

        const ARITH_FLAGS: u64 = (1 << 0) | (1 << 2) | (1 << 4) | (1 << 6) | (1 << 7) | (1 << 11);

        // Allocate an executable test page (transitioned RW -> RX like real Pages).
        // SAFETY: allocates a private 4 KiB virtual page freed at the end of the test.
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        } as *mut u8;
        assert!(!page.is_null());

        let publish = |slot: &super::Layout| {
            let mut old = 0u32;
            // SAFETY: single-threaded test page transitions RW -> copy -> RX.
            unsafe {
                assert_ne!(
                    VirtualProtect(page.cast(), 4096, PAGE_READWRITE, &mut old),
                    0
                );
                std::ptr::copy_nonoverlapping(slot.bytes.as_ptr(), page, slot.bytes.len());
                assert_ne!(
                    VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old),
                    0
                );
            }
        };

        let to_m128 = |v: [u64; 2]| -> __m128i {
            // SAFETY: plain 16-byte bit pattern.
            unsafe { std::mem::transmute(v) }
        };
        let from_m128 = |v: __m128i| -> [u64; 2] {
            // SAFETY: plain 16-byte bit pattern.
            unsafe { std::mem::transmute(v) }
        };

        // Call `page` with all 16 XMMs, controlled arithmetic RFLAGS (`set_flags`),
        // and sentinel GPRs, returning `(flags_in, flags_out, rsp_in, rsp_out)`.
        let invoke_all_xmm = |x: &mut [__m128i; 16], set_flags: bool| -> (u64, u64) {
            let mask: u64 = if set_flags { ARITH_FLAGS } else { 0 };
            let clear: u64 = !ARITH_FLAGS;
            let (mut rax, mut rcx, mut rdx, mut r8, mut r9, mut r10, mut r11) = (
                0x1111_2222_3333_4444u64,
                0x5555_6666_7777_8888u64,
                0x9999_AAAA_BBBB_CCCCu64,
                0xDDDD_EEEE_FFFF_0001u64,
                0x0102_0304_0506_0708u64,
                0xF0E1_D2C3_B4A5_9687u64,
                0xCAFE_BABE_DEAD_BEEFu64,
            );
            let (flags_in, flags_out, rsp_in, rsp_out): (u64, u64, u64, u64);
            // SAFETY: calls our RX thunk which preserves all GPRs, RSP, and RFLAGS.
            unsafe {
                std::arch::asm!(
                    "pushfq",
                    "and qword ptr [rsp], {clear}",
                    "or qword ptr [rsp], {mask}",
                    "popfq",
                    "pushfq",
                    "pop {fi}",
                    "mov {ri}, rsp",
                    "call {thunk}",
                    "mov {ro}, rsp",
                    "pushfq",
                    "pop {fo}",
                    thunk = in(reg) page,
                    clear = in(reg) clear,
                    mask = in(reg) mask,
                    fi = lateout(reg) flags_in,
                    fo = lateout(reg) flags_out,
                    ri = lateout(reg) rsp_in,
                    ro = lateout(reg) rsp_out,
                    inout("rax") rax,
                    inout("rcx") rcx,
                    inout("rdx") rdx,
                    inout("r8") r8,
                    inout("r9") r9,
                    inout("r10") r10,
                    inout("r11") r11,
                    inout("xmm0") x[0], inout("xmm1") x[1], inout("xmm2") x[2], inout("xmm3") x[3],
                    inout("xmm4") x[4], inout("xmm5") x[5], inout("xmm6") x[6], inout("xmm7") x[7],
                    inout("xmm8") x[8], inout("xmm9") x[9], inout("xmm10") x[10], inout("xmm11") x[11],
                    inout("xmm12") x[12], inout("xmm13") x[13], inout("xmm14") x[14], inout("xmm15") x[15],
                );
            }
            assert_eq!(rsp_out, rsp_in, "RSP altered");
            assert_eq!(rax, 0x1111_2222_3333_4444, "RAX altered");
            assert_eq!(rcx, 0x5555_6666_7777_8888, "RCX altered");
            assert_eq!(rdx, 0x9999_AAAA_BBBB_CCCC, "RDX altered");
            assert_eq!(r8, 0xDDDD_EEEE_FFFF_0001, "R8 altered");
            assert_eq!(r9, 0x0102_0304_0506_0708, "R9 altered");
            assert_eq!(r10, 0xF0E1_D2C3_B4A5_9687, "R10 altered");
            assert_eq!(r11, 0xCAFE_BABE_DEAD_BEEF, "R11 altered");
            assert_eq!(
                flags_in & ARITH_FLAGS,
                if set_flags { ARITH_FLAGS } else { 0 }
            );
            (flags_in, flags_out)
        };

        let d0 = 0xA5F0_0123_4567_89ABu64;
        let s0 = 0x5EC3_FEDC_BA98_7654u64;

        // 1. Full 65 x 64 `(len: 0..=64, index: 0..=63)` exhaustive grid (4,160 field shapes,
        // including every `len + index > 64` combination):
        // - Register forms (`ExtrqReg`, `InsertqReg`): one compiled thunk per `(dst, src)`
        //   tested across ALL 4,160 `(len, index)` pairs with non-zero unused control bits!
        // - Immediate forms (`ExtrqImm`, `InsertqImm`): tested across ALL 4,160 `(len, index)`
        //   pairs on real RX memory with alternating all-set / all-clear RFLAGS and `dst == src`!
        let reg_extrq = layout_for(ThunkOp::ExtrqReg { dst: 9, src: 12 }).unwrap();
        publish(&reg_extrq);
        for len in 0..=64u8 {
            for index in 0..=63u8 {
                let ctrl = 0xDEAD_BEEF_0000_0000u64
                    | (u64::from(index) << 8)
                    | u64::from(len & 63)
                    | 0xC040; // set reserved bits 6..7 and 14..15 to verify 6-bit masking
                let mut regs = [[0u64; 2]; 16];
                for (r, v) in regs.iter_mut().enumerate() {
                    *v = [0x0101_0101_0101_0101 * (r as u64 + 1), !(r as u64)];
                }
                regs[9] = [d0, 0x5555_AAAA_5555_AAAA];
                regs[12] = [ctrl, 0x9999_8888_7777_6666];
                let (eff_len, eff_idx) = super::super::field_of(ctrl);
                let want = super::super::extrq(d0, eff_len, eff_idx);
                let mut x = regs.map(to_m128);
                let (fi, fo) = invoke_all_xmm(&mut x, ((len ^ index) & 1) == 0);
                assert_eq!(fo, fi, "RFLAGS changed in ExtrqReg len={len} index={index}");
                for (r, v) in x.into_iter().map(from_m128).enumerate() {
                    let exp = if r == 9 { [want, 0] } else { regs[r] };
                    assert_eq!(v, exp, "ExtrqReg xmm{r} len={len} index={index}");
                }
            }
        }

        let reg_insertq = layout_for(ThunkOp::InsertqReg { dst: 11, src: 3 }).unwrap();
        publish(&reg_insertq);
        for len in 0..=64u8 {
            for index in 0..=63u8 {
                let ctrl = 0xFEED_FACE_0000_0000u64
                    | (u64::from(index) << 8)
                    | u64::from(len & 63)
                    | 0xC040;
                let mut regs = [[0u64; 2]; 16];
                for (r, v) in regs.iter_mut().enumerate() {
                    *v = [0x0202_0202_0202_0202 * (r as u64 + 1), !(r as u64)];
                }
                regs[11] = [d0, 0xAAAA_5555_AAAA_5555];
                regs[3] = [s0, ctrl];
                let (eff_len, eff_idx) = super::super::field_of(ctrl);
                let want = super::super::insertq(d0, s0, eff_len, eff_idx);
                let mut x = regs.map(to_m128);
                let (fi, fo) = invoke_all_xmm(&mut x, ((len ^ index) & 1) != 0);
                assert_eq!(
                    fo, fi,
                    "RFLAGS changed in InsertqReg len={len} index={index}"
                );
                for (r, v) in x.into_iter().map(from_m128).enumerate() {
                    let exp = if r == 11 { [want, 0] } else { regs[r] };
                    assert_eq!(v, exp, "InsertqReg xmm{r} len={len} index={index}");
                }
            }
        }

        // Full 65 x 64 immediate-form `ExtrqImm` and `InsertqImm` grid on executable RX page.
        for len in 0..=64u8 {
            for index in 0..=63u8 {
                let dst = (usize::from(len) + usize::from(index)) % 16;
                let src = (usize::from(len) * 3 + usize::from(index)) % 16;
                let set_flags = ((len.wrapping_add(index)) & 1) == 0;

                // ExtrqImm
                let slot_e = layout_for(ThunkOp::ExtrqImm { dst, len, index }).unwrap();
                publish(&slot_e);
                let mut regs = [[0u64; 2]; 16];
                for (r, v) in regs.iter_mut().enumerate() {
                    *v = [d0.rotate_left(r as u32), 0xF00D_CAFE_0000_0000 | r as u64];
                }
                let want_e = super::super::extrq(regs[dst][0], len, index);
                let mut x = regs.map(to_m128);
                let (fi, fo) = invoke_all_xmm(&mut x, set_flags);
                assert_eq!(fo, fi, "RFLAGS ExtrqImm len={len} index={index}");
                for (r, v) in x.into_iter().map(from_m128).enumerate() {
                    let exp = if r == dst { [want_e, 0] } else { regs[r] };
                    assert_eq!(v, exp, "ExtrqImm xmm{r} dst={dst} len={len} index={index}");
                }

                // InsertqImm
                let slot_i = layout_for(ThunkOp::InsertqImm {
                    dst,
                    src,
                    len,
                    index,
                })
                .unwrap();
                publish(&slot_i);
                let want_i = super::super::insertq(regs[dst][0], regs[src][0], len, index);
                let mut x = regs.map(to_m128);
                let (fi, fo) = invoke_all_xmm(&mut x, !set_flags);
                assert_eq!(fo, fi, "RFLAGS InsertqImm len={len} index={index}");
                for (r, v) in x.into_iter().map(from_m128).enumerate() {
                    let exp = if r == dst { [want_i, 0] } else { regs[r] };
                    assert_eq!(
                        v, exp,
                        "InsertqImm xmm{r} dst={dst} src={src} len={len} index={index}"
                    );
                }
            }
        }

        // 2. All 256 `(dst, src)` combinations (`0..16 x 0..16`, including every `dst == src`)
        // across all 4 thunk kinds with both normal and `len + index > 64` fields and both
        // all-set / all-clear `RFLAGS`.
        for dst in 0..16usize {
            for src in 0..16usize {
                for &(len, index) in &[(16u8, 24u8), (20, 52), (0, 0), (0, 9)] {
                    let ctrl = (u64::from(index) << 8) | u64::from(len & 63);
                    let mut regs = [[0u64; 2]; 16];
                    for (r, v) in regs.iter_mut().enumerate() {
                        *v = [d0 ^ ((r as u64) * 0x1111_1111_1111_1111), !(r as u64)];
                    }
                    regs[src] = [s0 ^ ctrl, ctrl];
                    if dst != src {
                        regs[dst] = [d0, 0x7777_8888_9999_AAAA];
                    }

                    for (op, want) in [
                        (
                            ThunkOp::ExtrqImm { dst, len, index },
                            super::super::extrq(regs[dst][0], len, index),
                        ),
                        (ThunkOp::ExtrqReg { dst, src }, {
                            let (l, i) = super::super::field_of(regs[src][0]);
                            super::super::extrq(regs[dst][0], l, i)
                        }),
                        (
                            ThunkOp::InsertqImm {
                                dst,
                                src,
                                len,
                                index,
                            },
                            super::super::insertq(regs[dst][0], regs[src][0], len, index),
                        ),
                        (ThunkOp::InsertqReg { dst, src }, {
                            let (l, i) = super::super::field_of(regs[src][1]);
                            super::super::insertq(regs[dst][0], regs[src][0], l, i)
                        }),
                    ] {
                        let slot = layout_for(op).unwrap();
                        publish(&slot);
                        for set_flags in [false, true] {
                            let mut x = regs.map(to_m128);
                            let (fi, fo) = invoke_all_xmm(&mut x, set_flags);
                            assert_eq!(fo, fi, "RFLAGS {op:?} set_flags={set_flags}");
                            for (r, v) in x.into_iter().map(from_m128).enumerate() {
                                let exp = if r == dst { [want, 0] } else { regs[r] };
                                assert_eq!(v, exp, "{op:?} xmm{r}");
                            }
                        }
                    }
                }
            }
        }

        // 3. Live AVX upper-YMM `[255:128]` preservation check: verify legacy SSE2
        // thunks never zero or dirty upper 128 bits of any YMM register (including dst,
        // src, and scratch registers).
        if std::arch::is_x86_feature_detected!("avx") {
            #[target_feature(enable = "avx")]
            unsafe fn verify_ymm_upper_preserved(page: *const u8, dst: usize, want_lo: u64) {
                #[repr(align(32))]
                struct YmmBuf([[u64; 4]; 16]);
                let mut init = YmmBuf([[0; 4]; 16]);
                for r in 0..16 {
                    let tag = (r as u64 + 1) * 0x0102_0304_0506_0708;
                    init.0[r] = [
                        0x0123_4567_89AB_CDEF ^ tag,
                        0x0000_0000_0000_1808, // len=8, index=24
                        0xAAAA_BBBB_CCCC_0000 | r as u64,
                        0xDDDD_EEEE_FFFF_0000 | r as u64,
                    ];
                }
                let mut out = YmmBuf([[0; 4]; 16]);
                // SAFETY: AVX verified at runtime; loads all 16 YMMs, calls thunk, stores all 16 YMMs.
                unsafe {
                    std::arch::asm!(
                        "vmovdqa ymm0, [{inp} + 0*32]",
                        "vmovdqa ymm1, [{inp} + 1*32]",
                        "vmovdqa ymm2, [{inp} + 2*32]",
                        "vmovdqa ymm3, [{inp} + 3*32]",
                        "vmovdqa ymm4, [{inp} + 4*32]",
                        "vmovdqa ymm5, [{inp} + 5*32]",
                        "vmovdqa ymm6, [{inp} + 6*32]",
                        "vmovdqa ymm7, [{inp} + 7*32]",
                        "vmovdqa ymm8, [{inp} + 8*32]",
                        "vmovdqa ymm9, [{inp} + 9*32]",
                        "vmovdqa ymm10, [{inp} + 10*32]",
                        "vmovdqa ymm11, [{inp} + 11*32]",
                        "vmovdqa ymm12, [{inp} + 12*32]",
                        "vmovdqa ymm13, [{inp} + 13*32]",
                        "vmovdqa ymm14, [{inp} + 14*32]",
                        "vmovdqa ymm15, [{inp} + 15*32]",
                        "call {thunk}",
                        "vmovdqa [{outp} + 0*32], ymm0",
                        "vmovdqa [{outp} + 1*32], ymm1",
                        "vmovdqa [{outp} + 2*32], ymm2",
                        "vmovdqa [{outp} + 3*32], ymm3",
                        "vmovdqa [{outp} + 4*32], ymm4",
                        "vmovdqa [{outp} + 5*32], ymm5",
                        "vmovdqa [{outp} + 6*32], ymm6",
                        "vmovdqa [{outp} + 7*32], ymm7",
                        "vmovdqa [{outp} + 8*32], ymm8",
                        "vmovdqa [{outp} + 9*32], ymm9",
                        "vmovdqa [{outp} + 10*32], ymm10",
                        "vmovdqa [{outp} + 11*32], ymm11",
                        "vmovdqa [{outp} + 12*32], ymm12",
                        "vmovdqa [{outp} + 13*32], ymm13",
                        "vmovdqa [{outp} + 14*32], ymm14",
                        "vmovdqa [{outp} + 15*32], ymm15",
                        "vzeroupper",
                        inp = in(reg) init.0.as_ptr(),
                        outp = in(reg) out.0.as_mut_ptr(),
                        thunk = in(reg) page,
                        out("ymm0") _, out("ymm1") _, out("ymm2") _, out("ymm3") _,
                        out("ymm4") _, out("ymm5") _, out("ymm6") _, out("ymm7") _,
                        out("ymm8") _, out("ymm9") _, out("ymm10") _, out("ymm11") _,
                        out("ymm12") _, out("ymm13") _, out("ymm14") _, out("ymm15") _,
                    );
                }
                for r in 0..16 {
                    if r == dst {
                        assert_eq!(out.0[r][0], want_lo, "ymm{r}[63:0]");
                        assert_eq!(out.0[r][1], 0, "ymm{r}[127:64]");
                        assert_eq!(out.0[r][2..4], init.0[r][2..4], "ymm{r}[255:128] dirtied!");
                    } else {
                        assert_eq!(out.0[r], init.0[r], "ymm{r} modified!");
                    }
                }
            }

            let d_val = 0x0123_4567_89AB_CDEF ^ (9u64 * 0x0102_0304_0506_0708);
            let s_val = 0x0123_4567_89AB_CDEF ^ (13u64 * 0x0102_0304_0506_0708);
            for (op, want) in [
                (
                    ThunkOp::ExtrqImm {
                        dst: 8,
                        len: 8,
                        index: 24,
                    },
                    super::super::extrq(d_val, 8, 24),
                ),
                (
                    ThunkOp::InsertqImm {
                        dst: 8,
                        src: 12,
                        len: 8,
                        index: 24,
                    },
                    super::super::insertq(d_val, s_val, 8, 24),
                ),
                (
                    ThunkOp::InsertqReg { dst: 8, src: 12 },
                    super::super::insertq(d_val, s_val, 8, 24),
                ),
                (ThunkOp::ExtrqReg { dst: 8, src: 12 }, {
                    let (l, i) = super::super::field_of(s_val);
                    super::super::extrq(d_val, l, i)
                }),
            ] {
                let slot = layout_for(op).unwrap();
                publish(&slot);
                // SAFETY: AVX feature checked above.
                unsafe { verify_ymm_upper_preserved(page, 8, want) };
            }
        }

        // SAFETY: frees the test page.
        unsafe { VirtualFree(page as _, 0, MEM_RELEASE) };
    }

    #[cfg(windows)]
    #[test]
    fn tried_table_updates_in_place_and_stops_at_capacity() {
        use super::host::{forget_patch_in, has_free_slot_in, remember_in, tried_in};
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

        let table = [const { AtomicU64::new(0) }; 4];
        let count_used = || table.iter().filter(|s| s.load(Relaxed) != 0).count();

        // Address 0 must never collide with the empty-slot sentinel.
        assert_eq!(tried_in(&table, 0), None);
        assert!(!remember_in(&table, 0, true));
        assert_eq!(count_used(), 0);

        let addr1 = 0x1_4000_1000u64;
        assert!(remember_in(&table, addr1, true));
        assert_eq!(tried_in(&table, addr1), Some(true));
        assert_eq!(count_used(), 1);

        forget_patch_in(&table, addr1);
        assert_eq!(tried_in(&table, addr1), Some(false));
        assert_eq!(count_used(), 1);

        assert!(remember_in(&table, addr1, false));
        assert_eq!(tried_in(&table, addr1), Some(false));
        assert_eq!(count_used(), 1);

        for addr in [0x1_4000_2000u64, 0x1_4000_3000, 0x1_4000_4000] {
            assert!(has_free_slot_in(&table));
            assert!(remember_in(&table, addr, true));
        }
        assert!(!has_free_slot_in(&table));
        assert_eq!(count_used(), 4);
        assert!(!remember_in(&table, 0x1_4000_5000, true));
        assert_eq!(tried_in(&table, 0x1_4000_5000), None);
        assert!(remember_in(&table, 0x1_4000_2000, false));
        assert_eq!(tried_in(&table, 0x1_4000_2000), Some(false));
    }

    #[cfg(windows)]
    #[test]
    fn replace_rejects_short_or_full_table_before_placing() {
        use super::host::{Pool, State, remember_in, replace_with};
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

        fn anchor() {}
        let at = (anchor as *const () as usize as u64) & !0xF;
        let op = ThunkOp::InsertqImm {
            dst: 1,
            src: 2,
            len: 8,
            index: 0,
        };

        // A 4-byte site (`< 5` bytes, such as unprefixed `66 0F 79 /r` or `F2 0F 79 /r`)
        // must be rejected BEFORE allocating a thunk slot/page.
        let pool = Pool::new();
        let empty = [const { AtomicU64::new(0) }; 2];
        let state = State {
            pool: &pool,
            tried: &empty,
        };
        // SAFETY: `at` is inside this image's `.text`; fails before reading or writing it.
        let err = unsafe { replace_with(&state, at, at + 4, op) }.unwrap_err();
        assert_eq!(err, "fewer than 5 or more than 15 bytes");
        assert_eq!(pool.page.load(Relaxed), 0);
        assert_eq!(pool.used.load(Relaxed), 0);

        // The original instruction must still match the faulting operands.
        // SAFETY: the aligned anchor is readable image code, not an INSERTQ.
        let err = unsafe { replace_with(&state, at, at + 6, op) }.unwrap_err();
        assert_eq!(err, "the instruction changed");
        assert_eq!(pool.page.load(Relaxed), 0);
        assert_eq!(pool.used.load(Relaxed), 0);

        // A full `tried` table must also bail BEFORE calling `place`.
        let full = [const { AtomicU64::new(0) }; 2];
        assert!(remember_in(&full, 0x1_4000_1000, true));
        assert!(remember_in(&full, 0x1_4000_2000, true));
        let full_state = State {
            pool: &pool,
            tried: &full,
        };
        // SAFETY: `at` is inside this image's `.text`; fails before placing or patching.
        let err = unsafe { replace_with(&full_state, at, at + 6, op) }.unwrap_err();
        assert_eq!(err, "no slot left to remember it");
        assert_eq!(pool.page.load(Relaxed), 0);
        assert_eq!(pool.used.load(Relaxed), 0);
    }

    /// Placing additional thunks into a live thunk page must never drop execute
    /// permission from earlier thunks that another thread is actively calling.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn placing_more_thunks_keeps_existing_thunks_executable_concurrently() {
        use super::host::Pool;
        use std::arch::x86_64::__m128i;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use windows_sys::Win32::System::Diagnostics::Debug::{
            IMAGE_RUNTIME_FUNCTION_ENTRY, RtlDeleteFunctionTable,
        };
        use windows_sys::Win32::System::Memory::{
            MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, VirtualQuery,
        };

        let protect_of = |addr: u64| -> u32 {
            // SAFETY: plain zeroed query struct.
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: querying our live thunk page.
            let got = unsafe {
                VirtualQuery(
                    addr as *const _,
                    &mut info,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            assert_ne!(got, 0);
            info.Protect
        };

        let anchor = placing_more_thunks_keeps_existing_thunks_executable_concurrently as *const ()
            as usize as u64;
        let pool = Pool::new();
        let slot0 = layout(1, 2, 8, 0x18).expect("slot0");
        // SAFETY: serialized access to `pool`.
        let thunk0 = unsafe { pool.place(anchor, &slot0) }.expect("first thunk");
        let page0 = pool.page.load(Ordering::Relaxed);
        assert_eq!(thunk0, page0);
        assert_eq!(protect_of(page0), PAGE_EXECUTE_READ);

        let mut registered =
            vec![(thunk0 + slot0.functions as u64) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY];

        let stop = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicU64::new(0));
        let worker_stop = Arc::clone(&stop);
        let worker_calls = Arc::clone(&calls);

        let worker = std::thread::spawn(move || {
            let d0 = 0x0123_4567_89AB_CDEFu64;
            let s0 = 0xFEDC_BA98_7654_3210u64;
            let want = super::super::insertq(d0, s0, 8, 0x18);
            while !worker_stop.load(Ordering::Acquire) {
                // SAFETY: plain 16-byte values.
                let mut x1: __m128i = unsafe { std::mem::transmute([d0, 0x5555u64]) };
                let x2: __m128i = unsafe { std::mem::transmute([s0, 0x7777u64]) };
                // SAFETY: `thunk0` stays live and executable until `worker` joins.
                unsafe {
                    std::arch::asm!(
                        "call {thunk}",
                        thunk = in(reg) thunk0,
                        inout("xmm1") x1,
                        in("xmm2") x2,
                    );
                }
                // SAFETY: plain 16-byte value.
                let got: [u64; 2] = unsafe { std::mem::transmute(x1) };
                assert_eq!(got, [want, 0]);
                worker_calls.fetch_add(1, Ordering::Relaxed);
            }
        });

        while calls.load(Ordering::Relaxed) < 1_000 {
            std::thread::yield_now();
        }

        // Fill the remaining slots of `page0` while `worker` executes `thunk0`.
        for i in 1..(4096 / SLOT) {
            let before = calls.load(Ordering::Relaxed);
            let slot = layout(1, 2, 8, ((i % 7) * 8) as u8).expect("slot");
            // SAFETY: serialized access to `pool`.
            let thunk = unsafe { pool.place(anchor, &slot) }.expect("reuse thunk page");
            assert_eq!(thunk, page0 + (i * SLOT) as u64);
            assert_eq!(pool.page.load(Ordering::Relaxed), page0);
            assert_eq!(pool.used.load(Ordering::Relaxed), ((i + 1) * SLOT) as u64);
            assert_eq!(protect_of(page0), PAGE_EXECUTE_READ);
            registered.push((thunk + slot.functions as u64) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY);
            while calls.load(Ordering::Relaxed) == before {
                std::thread::yield_now();
            }
        }

        // The next thunk rolls over cleanly to a second executable page.
        let slot_next = layout(1, 2, 16, 0).expect("rollover slot");
        // SAFETY: serialized access to `pool`.
        let thunk_next = unsafe { pool.place(anchor, &slot_next) }.expect("second thunk page");
        let page1 = pool.page.load(Ordering::Relaxed);
        assert_ne!(page1, page0);
        assert_eq!(thunk_next, page1);
        assert_eq!(pool.used.load(Ordering::Relaxed), SLOT as u64);
        assert_eq!(protect_of(page1), PAGE_EXECUTE_READ);
        registered
            .push((thunk_next + slot_next.functions as u64) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY);

        stop.store(true, Ordering::Release);
        worker.join().expect("worker executed thunk0 without fault");
        assert!(calls.load(Ordering::Relaxed) >= 1_000);

        // SAFETY: worker has joined; remove test function tables.
        unsafe {
            for table in registered {
                RtlDeleteFunctionTable(table);
            }
        }
    }

    /// Feed simultaneous stale faults through the real exception path across
    /// `insertq imm` (6B), `extrq imm` (6B), REX `insertq reg` (5B), REX
    /// `extrq reg` (5B), and 4-byte unprefixed `extrq reg` / `insertq reg`
    /// (which must NEVER overwrite past the 4-byte boundary!).
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn concurrent_faults_patch_all_5plus_byte_sse4a_forms_and_keep_4byte_forms_unpatched() {
        use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, RtlLookupFunctionEntry};

        #[unsafe(naked)]
        extern "system" fn fixture() {
            core::arch::naked_asm!(
                "int3",
                // 0 (+0): 6-byte `insertq xmm1, xmm2, 8, 24` (`F2 0F 78 CA 08 18`), `ret`
                ".p2align 4, 0xcc",
                ".byte 0xf2, 0x0f, 0x78, 0xca, 8, 24",
                "ret",
                // 1 (+16): 6-byte `extrq xmm1, 8, 24` (`66 0F 78 C1 08 18`), `ret`
                ".p2align 4, 0xcc",
                ".byte 0x66, 0x0f, 0x78, 0xc1, 8, 24",
                "ret",
                // 2 (+32): 5-byte REX `insertq xmm9, xmm2` (`F2 44 0F 79 CA`), `ret`
                ".p2align 4, 0xcc",
                ".byte 0xf2, 0x44, 0x0f, 0x79, 0xca",
                "ret",
                // 3 (+48): 5-byte REX `extrq xmm9, xmm2` (`66 44 0F 79 CA`), `ret`
                ".p2align 4, 0xcc",
                ".byte 0x66, 0x44, 0x0f, 0x79, 0xca",
                "ret",
                // 4 (+64): 4-byte unprefixed `extrq xmm1, xmm2` (`66 0F 79 CA`), `ret` (MUST NOT PATCH!)
                ".p2align 4, 0xcc",
                ".byte 0x66, 0x0f, 0x79, 0xca",
                "ret",
                // 5 (+80): 4-byte unprefixed `insertq xmm1, xmm2` (`F2 0F 79 CA`), `ret` (MUST NOT PATCH!)
                ".p2align 4, 0xcc",
                ".byte 0xf2, 0x0f, 0x79, 0xca",
                "ret",
            )
        }

        super::configure();
        let enabled =
            std::env::var_os(super::SWITCH).is_none() || vx_core::switch::on(super::SWITCH);
        let first = (fixture as *const () as u64 + 1).next_multiple_of(16);

        // Test the four `>= 5`-byte sites under 24-thread contention.
        let patchable = [
            (first, 6usize, 1usize, 0xAB00_0000u64),
            (first + 16, 6, 1, 0x56),
            (first + 32, 5, 9, 0xAB00_0000),
            (first + 48, 5, 9, 0x56),
        ];
        for (at, len, dst_reg, expected_val) in patchable {
            let fault = || {
                let mut ctx = CONTEXT {
                    Rip: at,
                    ..Default::default()
                };
                // SAFETY: synthetic fault context pointing at mapped executable fixture bytes.
                unsafe {
                    ctx.Anonymous.FltSave.XmmRegisters[dst_reg].Low = 0x1234_5600_0000;
                    ctx.Anonymous.FltSave.XmmRegisters[2].Low = 0x0000_1808; // extrq reg ctrl (len=8, idx=24) & low=0x08 -> wait: for insertq, set Low=0xAB when dst==9? Let's check!
                    if at == first || at == first + 32 {
                        ctx.Anonymous.FltSave.XmmRegisters[dst_reg].Low = 0;
                        ctx.Anonymous.FltSave.XmmRegisters[2].Low = 0xAB;
                        ctx.Anonymous.FltSave.XmmRegisters[2].High = 0x1808;
                    }
                    assert_eq!(super::super::emulate(&mut ctx), -1);
                    let low = ctx.Anonymous.FltSave.XmmRegisters[dst_reg].Low;
                    if ctx.Rip == at {
                        assert!(enabled);
                    } else {
                        assert_eq!((ctx.Rip, low), (at + len as u64, expected_val));
                    }
                }
                ctx.Rip
            };

            let start = std::sync::Barrier::new(24);
            std::thread::scope(|scope| {
                for _ in 0..24 {
                    scope.spawn(|| {
                        start.wait();
                        fault();
                    });
                }
            });

            if enabled && !super::resumes(at) {
                while super::super::REPLACING.load(std::sync::atomic::Ordering::Acquire) {
                    std::thread::yield_now();
                }
                let _ = fault();
            }

            assert_eq!(fault(), if enabled { at } else { at + len as u64 });
            assert_eq!(super::resumes(at), enabled);

            // SAFETY: all writers joined; inspect `len + 1` bytes including trailing `ret` (`0xC3`).
            let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, len + 1) };
            assert_eq!(
                bytes[len], 0xC3,
                "trailing `ret` past site boundary overwritten!"
            );
            if enabled {
                assert_eq!(bytes[0], 0xE8);
                if len == 6 {
                    assert_eq!(bytes[5], 0x90);
                }
                let rel = i32::from_le_bytes(bytes[1..5].try_into().unwrap());
                let target = (at + 5).wrapping_add_signed(i64::from(rel));
                let mut image = 0;
                // SAFETY: look up registered unwind info of live thunk.
                let entry =
                    unsafe { RtlLookupFunctionEntry(target, &mut image, std::ptr::null_mut()) };
                assert!(!entry.is_null());
            }
        }

        // Verify 4-byte unprefixed register sites (`first + 64`, `first + 80`) are NEVER patched
        // and their trailing `0xC3` (`ret` at byte +4) remains 100% untouched!
        for (at, orig) in [
            (first + 64, [0x66u8, 0x0F, 0x79, 0xCA, 0xC3]),
            (first + 80, [0xF2u8, 0x0F, 0x79, 0xCA, 0xC3]),
        ] {
            let mut ctx = CONTEXT {
                Rip: at,
                ..Default::default()
            };
            // SAFETY: synthetic fault context on 4-byte fixture instruction.
            unsafe {
                ctx.Anonymous.FltSave.XmmRegisters[1].Low = 0x1234_5600_0000;
                ctx.Anonymous.FltSave.XmmRegisters[2].Low = 0x1808;
                ctx.Anonymous.FltSave.XmmRegisters[2].High = 0x1808;
                assert_eq!(super::super::emulate(&mut ctx), -1);
                assert_eq!(ctx.Rip, at + 4);
            }
            assert!(!super::resumes(at));
            // SAFETY: readable 5-byte slice (`4B insn + 1B ret`).
            let after = unsafe { std::slice::from_raw_parts(at as *const u8, 5) };
            assert_eq!(after, orig, "4-byte instruction or trailing ret modified!");
        }
    }

    /// What one `insertq` costs emulated (its `#UD` through a vectored
    /// handler into `console_insn::emulate`, as in the title) and as a call
    /// to its thunk, on this host. Only meaningful without SSE4a. Run with
    /// `cargo test -p vx-loader --release -- --ignored --nocapture insertq_cost`.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    #[ignore = "a measurement, not a check"]
    fn insertq_cost_emulated_and_as_a_thunk() {
        use std::time::Instant;
        use windows_sys::Win32::Foundation::EXCEPTION_ILLEGAL_INSTRUCTION;
        use windows_sys::Win32::System::Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
        };
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };
        unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
            // SAFETY: the system passes the exception being dispatched.
            unsafe {
                if (*(*info).ExceptionRecord).ExceptionCode != EXCEPTION_ILLEGAL_INSTRUCTION {
                    return 0;
                }
                super::super::emulate(&mut *(*info).ContextRecord)
            }
        }
        let sse4a = std::arch::x86_64::__cpuid(0x8000_0001).ecx & 1 << 6 != 0;
        if sse4a {
            eprintln!("insertq cost: this host has SSE4a, nothing faults");
            return;
        }
        // SAFETY: one RWX test page.
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        } as *mut u8;
        assert!(!page.is_null());
        let site: [u8; 7] = [0xF2, 0x0F, 0x78, 0xCA, 0x08, 0x18, 0xC3];
        let slot = layout(1, 2, 8, 0x18).expect("a thunk");
        // SAFETY: both fit the page: the site at 0, the thunk at 0x100.
        unsafe {
            std::ptr::copy_nonoverlapping(site.as_ptr(), page, site.len());
            std::ptr::copy_nonoverlapping(slot.bytes.as_ptr(), page.add(0x100), slot.bytes.len());
        }
        let run = |target: u64, n: u32| -> f64 {
            let start = Instant::now();
            for _ in 0..n {
                // SAFETY: each target is a callable leaf ending in `ret`; xmm1 and xmm2 are declared clobbered.
                unsafe {
                    std::arch::asm!("call {t}", t = in(reg) target, out("xmm1") _, out("xmm2") _);
                }
            }
            start.elapsed().as_secs_f64() * 1e9 / f64::from(n)
        };
        // SAFETY: first in the chain, removed below.
        let veh = unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
        assert!(!veh.is_null());
        let (emulated, thunk) = (page as u64, page as u64 + 0x100);
        run(emulated, 1_000);
        run(thunk, 100_000);
        for round in 1..=5 {
            let e = run(emulated, 20_000);
            let t = run(thunk, 2_000_000);
            eprintln!(
                "insertq cost round {round}: emulated {e:.0} ns, thunk {t:.2} ns, {:.0}x",
                e / t
            );
        }
        // SAFETY: the handler added above; the test page.
        unsafe {
            RemoveVectoredExceptionHandler(veh);
            VirtualFree(page as _, 0, MEM_RELEASE);
        }
    }
}
