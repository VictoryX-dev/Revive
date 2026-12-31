//! Clean-up of a finished module before it is written: the lowering emits
//! one instruction after another as the console code names them, and
//! nothing stands between it and the driver's compiler. Every pass here is
//! exact: the module computes the same values and has the same effects for
//! every input.
//!
//! - [`DEAD`]: instructions without an effect whose result nothing reads
//!   are left out (the lowering computes every dword of every register a
//!   console instruction writes; a guarded write reads the register's old
//!   value whether anything reads the new one or not).
//! - [`FOLD`]: integer arithmetic on constants is done here, and identities
//!   (`x + 0`, `x & -1`, a select between a value and itself, a cast there
//!   and back, a join of one value) give their operand. Float arithmetic is
//!   left alone: `x + 0.0` and `x * 1.0` are not `x` for every `x`. An
//!   `i32` join that only carries float bits becomes an `f32` join
//!   ([`Module::retype_float_phis`]), without the bitcasts on its edges.
//! - [`REUSE`]: an instruction without an effect whose operands are those
//!   of an earlier one that every path to it has run gives that one's
//!   result (a descriptor handle made again in each block, an index clamped
//!   again, a register read as a float again).
//! - [`FACTS`]: in the blocks only one side of a branch leads to, the
//!   branch's condition is that side's constant, and so is what the
//!   condition was made of (both terms of an `and` that held, the opposite
//!   comparison). The lowering branches on a lane's condition and then
//!   guards each instruction behind the branch with the same condition.
//!   On AMD hosts, a test made again behind a join of "not found"
//!   constants ([`Module::thread`]) is that side's constant too.
//! - [`LOADS`]: within a block, a read of the same place as an earlier read
//!   gives that one's result while no store, atomic, barrier or other call
//!   with an effect stands between them (another thread's unsynchronised
//!   store may fall between any two reads or before both: the title's code
//!   cannot tell which).
//! - [`FIXED`]: a read of a buffer the program cannot change gives the
//!   result of the same read in a block above it (one every path to it has
//!   run), as a value without an effect does: in a program that stores to
//!   no buffer, every buffer read; in any program, the reads of the host's
//!   own tables (the lists of view slots, the views' shifts and strides).
//!   The handles and bounds made from a slot so read are then one value
//!   for [`REUSE`]. A read whose first place is inside a branch or a loop
//!   stays there. Not by the view's kind alone: a program can hold a
//!   writable view of memory its read-only views lie in (one of the whole
//!   graphics heap, where its constants are).
//! - [`JUMPS`]: a block with nothing in it but a jump is left out; the blocks
//!   that branch to it branch to where it jumps (compute programs only, unless
//!   [`JUMPS_ALL`]). Ported from `Edynu/larp-amd-rdna` (`dd7b2c7d`, `171fe5e0`).
//! - [`TAILS`]: a join inside a loop that a branch's region is entered by from
//!   the side (the console compiler's tail merging) is copied into each block
//!   that branches to it, so every path runs its own copy. Ported from
//!   `Edynu/larp-amd-rdna` (`8043e27b`, `8e709ff4`, `fe091163`, `ef5c6921`).
//! - `REVIVE_AMD_NESTS` (`opt/nests.rs`): wide side joins (`>= 16` incoming
//!   edges) in targeted compute programs (`CS_ScreenProbes_ActivateRays`,
//!   `0x39f0_e9ae_b156_a61c`) are structured into a nested `meet` chain on
//!   native Windows AMD so `amdxc64.dll` does not duplicate downstream code per
//!   incoming path. Ported from `Xiaohu` / **mandy**,
//!   GPL-3.0-or-later.
//! - [`LICM`]: invariant host-table, constant-buffer, handle, read-only buffer
//!   and integer address work inside a loop is moved to the loop's preheader
//!   ([`Module::hoist_loop_invariants`]). Its own bit, apart from [`FIXED`],
//!   so it can be measured alone: what it moves is live across the whole
//!   loop, and the driver's compiler often keeps uniform values in vector
//!   registers. `REVIVE_SHADER_OPT=767` is the default without it.
//! - `REVIVE_HOIST_BRANCH_READS` ([`Module::hoist_identical_branch_reads`]):
//!   identical explicit-LOD / buffer reads at the start of both arms of a
//!   divergent branch are hoisted above the branch so the wave issues one read
//!   instead of two serialised half-mask reads (`shadowdev002/EngineHook`,
//!   `improve/arms.rs`, GPL-3.0-or-later).
//! - `REVIVE_ONE_LANE_ATOMICS` ([`Module::untie_single_lane_atomics`]):
//!   combinable uniform-address UAV atomics inside single-lane wave blocks add
//!   `waveGetLaneIndex() - waveReadLaneFirst(waveGetLaneIndex())` (`== 0`) so
//!   `amdxc64.dll` does not wrap a single-lane atomic in a redundant wave-atomic
//!   gather loop (`shadowdev002/EngineHook`, `write/dxil/lower/one_lane.rs`,
//!   GPL-3.0-or-later).
//!
//! Which passes run is `emit::shader_opt()` (`REVIVE_SHADER_OPT`), part of
//! the translation and so of the shader cache's key.

use std::hash::{Hash, Hasher};

use super::{
    Attr, Bin, Cast, Const, Func, FxHashMap, FxHasher, Inst, MdDef, Module, Op, Term, Ty, TypeDef,
    V, for_each_operand, pred, successors,
};
use crate::emit::shader::{
    CONSTANTS_REACH, ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES,
};

mod amd_branches;
mod guarded;
pub use guarded::pixel_wave_skip_enabled;
mod input_sink;
mod lds_stage;
pub(crate) use lds_stage::{LdsFill, LdsStage, lds_hoist};
mod nests;
pub(crate) use nests::{ACTIVATE_RAYS, DEFAULT_NEST_WIDTH, amd_nests_enabled};
mod pressure;
mod ranges;
mod simplify;
mod wide;
use amd_branches::{AmdBranches, plain_branches_everywhere};
use pressure::{CseScope, DescMode, Key, LicmMode, OptConfig, SinkRematMode};

/// Dead-code elimination.
pub const DEAD: u32 = 1;
/// Constants folded, identities removed.
pub const FOLD: u32 = 2;
/// One instruction for one value.
pub const REUSE: u32 = 4;
/// What a branch taken says about its condition.
pub const FACTS: u32 = 8;
/// One read for one place within a block, while nothing is stored.
pub const LOADS: u32 = 16;
/// One read for one place of a buffer the program cannot change, over the
/// blocks above it.
pub const FIXED: u32 = 64;
/// Not a pass over the module: the lowering of a first-lane read in a
/// wave64 program run as two host waves skips the exchange that asks which
/// half has a lane where every lane is in EXEC (`lower.rs`,
/// `v_readfirstlane_b32`).
pub const FIRST: u32 = 32;
/// A block that only jumps on is left out ([`Module::forward`]), in compute
/// programs. On by default ([`ALL`]); `REVIVE_SHADER_OPT=1663` leaves it out
/// (`1151` leaves out both it and [`TAILS`]).
pub const JUMPS: u32 = 128;
/// Not a pass: run [`JUMPS`] in programs of every stage, not only compute.
pub const JUMPS_ALL: u32 = 256;
/// The asphalt road's material pixel program, by its own hash
/// ([`Module::road_normal_gradients`], VODKA #1566).
const ROAD_MATERIAL: u64 = 0xd4f7_cbbb_f181_e452;
/// A join entered from the side inside a loop is copied into each block that
/// branches to it ([`Module::tails`]), in programs of every stage, after
/// [`DEAD`] and [`JUMPS`]. On by default ([`ALL`]); `REVIVE_SHADER_OPT=1279`
/// leaves it out.
pub const TAILS: u32 = 512;
/// Loop-invariant work moved to the loop's preheader
/// ([`Module::hoist_loop_invariants`]), at most [`MAX_HOIST_PER_LOOP`] values a
/// loop. Before this bit it ran with [`FIXED`]. On by default ([`ALL`]);
/// `REVIVE_SHADER_OPT=767` (the default before this bit) leaves it out.
pub const LICM: u32 = 1024;
/// Selective fast-FP mode: emits LLVM `fast` (`0x1f`) on non-strict `f32`
/// `Add`/`Sub`/`Mul` and contracts single-use same-block non-strict
/// `fmul + fadd` into `dx.op.tertiary.f32(FMad)`. Enabled automatically on AMD
/// RDNA 4 (`host_amd_fast_fp()`), keeping `SV_Position`, `SV_Depth*`, clip/cull,
/// `rayQuery_TraceRayInline`, `isSpecialFloat`/`ord`/`uno`, `fdiv`, and
/// non-finite consumers strictly IEEE-exact (`VGLALALA/vodka-rdna` `c9d5ed1f`,
/// GPL-3.0-or-later).
pub const FAST_FP: u32 = 2048;
/// Recover structured fast-skip branches around expensive private lighting,
/// shadow, and material cones feeding `Select` ops ([`Module::guard_material_work`]).
pub const GUARDS: u32 = 4096;
/// Use the host's plain float multiply for `v_mul_legacy_f32` when operands
/// are finite and the program has no float class check. Stripped by default on
/// AMD hosts (`emit::amd_strict_fp()`) to prevent `0 * Inf -> NaN` shadow
/// artifacts (`VGLALALA/vodka-rdna` `72a4ee1e`, GPL-3.0-or-later).
pub const FAST_MUL_LEGACY: u32 = 8192;
/// The most values [`LICM`] moves out of one loop, over every round of
/// [`Module::optimise`] together.
const MAX_HOIST_PER_LOOP: usize = 96;
/// Capped [`LICM`] hoist budget for `Balanced*` per-shader profiles.
const BALANCED_HOIST_PER_LOOP: usize = 12;
/// The passes over the module.
pub const MODULE: u32 =
    DEAD | FOLD | REUSE | FACTS | LOADS | FIXED | JUMPS | JUMPS_ALL | TAILS | LICM | GUARDS;
/// The passes that run when `REVIVE_SHADER_OPT` names none (before host
/// `FAST_FP` resolution).
pub const ALL: u32 = MODULE | FIRST;
/// Every pass bit `REVIVE_SHADER_OPT` accepts.
pub const KNOWN: u32 = ALL | FAST_FP | FAST_MUL_LEGACY;

/// `REVIVE_EXACT_VIEW_ID` (default on; `0`, `off`, `false` turns it off):
/// computes exact input-to-output scalar dependency bitmatrices for VS and PS
/// and emits identical tables in `dx.viewIdState` and `PSV0`.
pub(crate) fn exact_view_id() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::emit::lower::env_switch_on("REVIVE_EXACT_VIEW_ID"))
}

/// `REVIVE_WAVE_UNIFORM_OPT` (default on; `0`, `off` or `false` turns it off):
/// loop-aware wave-uniformity analysis ([`Module::wave_uniformity`]) for
/// wave/lighting early-out gates.
pub(crate) fn wave_uniform_opt() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::emit::lower::env_switch_on("REVIVE_WAVE_UNIFORM_OPT"))
}

/// `REVIVE_ABI_WIDE_LOADS` (default on; `0`, `off` or `false` turns it off):
/// widens raw SRV loads across non-buffer writes (texture/output stores) and up
/// to 8-byte holes, fuses computed-offset 16-byte `cbufferLoadLegacy` rows,
/// deduplicates bindless heap handles, and forwards overlapping raw lanes.
pub(super) fn abi_wide_loads() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::emit::lower::env_switch_on("REVIVE_ABI_WIDE_LOADS"))
}

/// `REVIVE_NEXTGEN_CODEGEN` (default on; `0`, `off` or `false` turns it off):
/// aligned 16-byte tagged-heap raw load widening and exact algebraic/clamp/select
/// strength reductions.
pub(super) fn nextgen_codegen() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::emit::lower::env_switch_on("REVIVE_NEXTGEN_CODEGEN"))
}

/// `REVIVE_GFX_REG_OPT` (default on; `0`, `off` or `false` turns it off):
/// pixel shader register-pressure relief (excludes bound root handles from live
/// register counts, sinks stage inputs, delays single-use input casts, and
/// enables cross-block sinking + remat on high-pressure `Auto` pixel shaders).
pub(super) fn gfx_reg_opt() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::emit::lower::env_switch_on("REVIVE_GFX_REG_OPT"))
}

/// `REVIVE_MATERIAL_READS` (default on; `0`, `off` or `false` turns it off):
/// reuses identical explicit-LOD material SRV reads across single-predecessor
/// edges within a short write-free window.
pub(super) fn material_reads_opt() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::emit::lower::env_switch_on("REVIVE_MATERIAL_READS"))
}

/// `REVIVE_REMATERIALIZE` (default on; `0`, `off` or `false` turns it off):
/// splits long-lived cheap integer lifetimes in high-pressure blocks.
pub(super) fn rematerialize_opt() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::emit::lower::env_switch_on("REVIVE_REMATERIALIZE"))
}

/// `REVIVE_SCHED_LOADS` (default on; `0`, `off` or `false` turns it off):
/// pulls pure raw SRV and `textureLoad` reads earlier across ALU when register
/// headroom permits.
pub(super) fn sched_loads_opt() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::emit::lower::env_switch_on("REVIVE_SCHED_LOADS"))
}

/// What [`Module::wave_uniformity`] proved: the values that are one value
/// in every lane of a host wave that computes them together, and where
/// that still holds of the lanes that read them.
pub(super) struct WaveUniform {
    /// By instruction: one value in every lane that runs the instruction
    /// at the same time.
    pub(super) uni: Vec<bool>,
    /// By instruction: its block (`usize::MAX`: in none).
    pub(super) block_of: Vec<usize>,
    /// By block: the loops (indices of `apart`) it is in.
    pub(super) loops_of: Vec<Vec<u32>>,
    /// By loop: its blocks.
    pub(super) loops: Vec<Vec<bool>>,
    /// By loop: its lanes may go round it or leave it apart (a branch in
    /// it is on a condition the lanes do not share).
    pub(super) apart: Vec<bool>,
}

impl WaveUniform {
    /// Whether a value made in block `made` is, in block `read`, the value
    /// each lane there made at the same time: not when `made` is in a loop
    /// that `read` is outside of and that the lanes may go round apart.
    pub(super) fn together(&self, made: usize, read: usize) -> bool {
        made == read
            || made == usize::MAX
            || read == usize::MAX
            || !self.loops_of[made]
                .iter()
                .any(|&l| self.apart[l as usize] && !self.loops[l as usize][read])
    }

    /// Whether `v` is one value in every lane of a wave that reads it in
    /// block `read`.
    pub(super) fn at(&self, v: V, read: usize) -> bool {
        match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(i) => self.uni[i as usize] && self.together(self.block_of[i as usize], read),
        }
    }
}

/// [`Module::heap_index_kinds`]: the index of a heap handle that is not marked non-uniform.
pub(super) const UNIFORM_INDEX: u8 = 1;
/// [`Module::heap_index_kinds`]: the index of a heap handle marked non-uniform.
pub(super) const NON_UNIFORM_INDEX: u8 = 2;

/// What the instructions a module writes use, of the features a shader
/// declares by flag (the validator's "flags must match usage").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    /// A wave or quad operation.
    pub wave_ops: bool,
    /// A rasterizer ordered view.
    pub rovs: bool,
    /// A 64-bit integer, as a result or an operand.
    pub int64: bool,
    /// A native 16-bit value (`half` or `i16`), as a result or an operand.
    pub native_low_precision: bool,
    /// A typed load of several components from a UAV.
    pub typed_uav_loads: bool,
    /// A handle from the view heap.
    pub heap_views: bool,
    /// A handle from the sampler heap.
    pub heap_samplers: bool,
    /// A 64-bit atomic.
    pub atomic64: bool,
    /// A `dx.op.discard` call.
    pub discard: bool,
    /// A UAV store, atomic, or counter update.
    pub uav_writes: bool,
}

const EMPTY_SLOT: u32 = u32::MAX;

/// Result of looking up (and inserting on miss) an instruction in [`InstSet`].
#[derive(Debug)]
enum Lookup {
    /// Identical earlier instruction already present in the set.
    Hit(V),
    /// Newly inserted with this hash (pass `(hash, inst_idx)` to [`InstSet::remove`]).
    Inserted(u64),
    /// Instruction kind is not value-numbered (Phi, Store, AtomicRmw, CmpXchg).
    Unkeyable,
}

/// Open-addressed hash set of instruction indices (`u32`) keyed by structural
/// value-numbering equality over `insts` and `types`, with backward-shift
/// deletion (zero tombstones, zero `Key`/`Vec<V>` heap allocations).
#[derive(Default)]
struct InstSet {
    slots: Vec<(u64, u32)>,
    len: usize,
}

#[inline]
fn inst_key_hash(insts: &[Inst], types: &[TypeDef], i: u32) -> Option<u64> {
    let inst = &insts[i as usize];
    let mut h = FxHasher::default();
    match &inst.op {
        Op::Bin(op, a, b, fmf) => {
            // Integer sums, products and bit operations whichever way round;
            // float ones as written (which NaN an operation of two NaNs gives
            // is the hardware's choice by operand).
            let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                && matches!(types[inst.ty.0 as usize], TypeDef::Int(_));
            let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
            h.write_u64(0);
            h.write_u64(u64::from(*op as u8));
            h.write_u64(u64::from(*fmf));
            a.hash(&mut h);
            b.hash(&mut h);
        }
        Op::Cast(op, v) => {
            h.write_u64(1);
            h.write_u64(u64::from(*op as u8));
            h.write_u64(u64::from(inst.ty.0));
            v.hash(&mut h);
        }
        Op::Cmp(p, a, b) => {
            h.write_u64(2);
            h.write_u64(u64::from(*p));
            a.hash(&mut h);
            b.hash(&mut h);
        }
        Op::Select(c, t, f) => {
            h.write_u64(3);
            c.hash(&mut h);
            t.hash(&mut h);
            f.hash(&mut h);
        }
        Op::Extract(a, n) => {
            h.write_u64(4);
            a.hash(&mut h);
            h.write_u64(u64::from(*n));
        }
        Op::Call(f, args) => {
            h.write_u64(5);
            h.write_u64(u64::from(*f));
            h.write_u64(args.len() as u64);
            for a in args {
                a.hash(&mut h);
            }
        }
        Op::Gep(ty, p, idx) => {
            h.write_u64(6);
            h.write_u64(u64::from(ty.0));
            p.hash(&mut h);
            h.write_u64(idx.len() as u64);
            for x in idx {
                x.hash(&mut h);
            }
        }
        Op::Load(p) => {
            h.write_u64(7);
            p.hash(&mut h);
        }
        _ => return None,
    }
    Some(h.finish())
}

#[inline]
fn inst_key_eq(insts: &[Inst], types: &[TypeDef], a_idx: u32, b_idx: u32) -> bool {
    let ia = &insts[a_idx as usize];
    let ib = &insts[b_idx as usize];
    match (&ia.op, &ib.op) {
        (Op::Bin(op1, x1, y1, fmf1), Op::Bin(op2, x2, y2, fmf2)) => {
            if op1 != op2 || fmf1 != fmf2 {
                return false;
            }
            let c1 = matches!(op1, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                && matches!(types[ia.ty.0 as usize], TypeDef::Int(_));
            let c2 = matches!(op2, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                && matches!(types[ib.ty.0 as usize], TypeDef::Int(_));
            let (x1, y1) = if c1 && y1 < x1 { (*y1, *x1) } else { (*x1, *y1) };
            let (x2, y2) = if c2 && y2 < x2 { (*y2, *x2) } else { (*x2, *y2) };
            x1 == x2 && y1 == y2
        }
        (Op::Cast(op1, v1), Op::Cast(op2, v2)) => op1 == op2 && ia.ty == ib.ty && v1 == v2,
        (Op::Cmp(p1, x1, y1), Op::Cmp(p2, x2, y2)) => p1 == p2 && x1 == x2 && y1 == y2,
        (Op::Select(c1, t1, f1), Op::Select(c2, t2, f2)) => c1 == c2 && t1 == t2 && f1 == f2,
        (Op::Extract(x1, n1), Op::Extract(x2, n2)) => x1 == x2 && n1 == n2,
        (Op::Call(f1, args1), Op::Call(f2, args2)) => f1 == f2 && args1 == args2,
        (Op::Gep(ty1, p1, idx1), Op::Gep(ty2, p2, idx2)) => {
            ty1 == ty2 && p1 == p2 && idx1 == idx2
        }
        (Op::Load(p1), Op::Load(p2)) => p1 == p2,
        _ => false,
    }
}

impl InstSet {
    fn grow(&mut self) {
        let new_cap = (self.slots.len() * 2).max(16);
        let mask = new_cap - 1;
        let mut next = vec![(0u64, EMPTY_SLOT); new_cap];
        for &(h, cur) in &self.slots {
            if cur == EMPTY_SLOT {
                continue;
            }
            let mut idx = (h as usize) & mask;
            while next[idx].1 != EMPTY_SLOT {
                idx = (idx + 1) & mask;
            }
            next[idx] = (h, cur);
        }
        self.slots = next;
    }

    fn get_or_insert(&mut self, insts: &[Inst], types: &[TypeDef], i: u32) -> Lookup {
        let Some(hash) = inst_key_hash(insts, types, i) else {
            return Lookup::Unkeyable;
        };
        if !self.slots.is_empty() {
            let mask = self.slots.len() - 1;
            let mut idx = (hash as usize) & mask;
            loop {
                let (h, cur) = self.slots[idx];
                if cur == EMPTY_SLOT {
                    if (self.len + 1) * 10 < self.slots.len() * 7 {
                        self.slots[idx] = (hash, i);
                        self.len += 1;
                        return Lookup::Inserted(hash);
                    }
                    break;
                }
                if h == hash && inst_key_eq(insts, types, cur, i) {
                    return Lookup::Hit(V::Inst(cur));
                }
                idx = (idx + 1) & mask;
            }
        }
        self.grow();
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        while self.slots[idx].1 != EMPTY_SLOT {
            idx = (idx + 1) & mask;
        }
        self.slots[idx] = (hash, i);
        self.len += 1;
        Lookup::Inserted(hash)
    }

    fn remove(&mut self, hash: u64, i: u32) {
        if self.slots.is_empty() {
            return;
        }
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        loop {
            let cur = self.slots[idx].1;
            debug_assert_ne!(cur, EMPTY_SLOT, "InstSet::remove of absent entry");
            if cur == EMPTY_SLOT {
                return;
            }
            if cur == i {
                break;
            }
            idx = (idx + 1) & mask;
        }
        let mut hole = idx;
        let mut next = (hole + 1) & mask;
        loop {
            let (h, cur) = self.slots[next];
            if cur == EMPTY_SLOT {
                break;
            }
            let ideal = (h as usize) & mask;
            let dist_hole = hole.wrapping_sub(ideal) & mask;
            let dist_next = next.wrapping_sub(ideal) & mask;
            if dist_hole < dist_next {
                self.slots[hole] = (h, cur);
                hole = next;
            }
            next = (next + 1) & mask;
        }
        self.slots[hole] = (0, EMPTY_SLOT);
        self.len -= 1;
    }

    #[inline]
    fn clear(&mut self) {
        if self.len > 0 {
            self.slots.fill((0, EMPTY_SLOT));
            self.len = 0;
        }
    }
}

/// Precomputed per-function flags for [`Module::merge`]'s [`FIXED`] pass so
/// instruction loops compare integer IDs instead of matching `dx.op.` strings.
struct FixedFuncs {
    buf_load: Vec<bool>,
    annotate: Option<u32>,
    binding: Option<u32>,
}

/// Precomputed per-function category for [`Module::usage`].
#[derive(Clone, Copy)]
enum UsageCall {
    Other,
    Wave,
    Heap,
    Annotate,
    Discard,
    UavWrite,
    Atomic64,
    TypedLoad,
}

/// The blocks reached from the entry, each after the blocks that dominate
/// it, and each block's children in the dominator tree.
pub(super) struct Tree {
    pub(super) order: Vec<usize>,
    pub(super) number: Vec<usize>,
    pub(super) children: Vec<Vec<usize>>,
    pub(super) idom: Vec<usize>,
    pub(super) depth: Vec<usize>,
    /// Per block: the reached blocks that branch to it, once per edge.
    pub(super) preds: Vec<Vec<usize>>,
}

impl Tree {
    pub(super) fn common(&self, mut a: usize, mut b: usize) -> usize {
        while a != b {
            while self.number[a] > self.number[b] {
                a = self.idom[a];
            }
            while self.number[b] > self.number[a] {
                b = self.idom[b];
            }
        }
        a
    }

    /// The block dominating a natural loop from outside, for each member
    /// of that loop. If loops nest, use the outermost one.
    pub(super) fn loop_preheaders(&self) -> Vec<Option<usize>> {
        let mut headers = vec![None::<usize>; self.preds.len()];
        let mut seen = vec![usize::MAX; self.preds.len()];
        for &header in &self.order[1..] {
            let mut stack = Vec::new();
            for &tail in &self.preds[header] {
                if self.common(header, tail) == header {
                    stack.push(tail);
                }
            }
            if stack.is_empty() {
                continue;
            }
            stack.push(header);
            while let Some(b) = stack.pop() {
                if seen[b] == header {
                    continue;
                }
                seen[b] = header;
                if headers[b].is_none_or(|old| self.depth[header] < self.depth[old]) {
                    headers[b] = Some(header);
                }
                if b != header {
                    stack.extend(&self.preds[b]);
                }
            }
        }
        headers
            .into_iter()
            .map(|h| h.map(|h| self.idom[h]))
            .collect()
    }
}

pub(super) type FxHashSet<K> =
    std::collections::HashSet<K, std::hash::BuildHasherDefault<FxHasher>>;

/// Candidate `dx.op.rawBufferLoad.{i32,f32}` for same-block coalescing.
struct RawRead {
    inst: u32,
    func: u32,
    handle: V,
    align: V,
    terms: Vec<V>,
    offset: u32,
    width: u32,
}

/// The comparison that holds exactly when `p` does not (floats 0-15,
/// integers 32-41).
fn opposite(p: u8) -> u8 {
    match p {
        0..=15 => 15 - p,
        pred::EQ => pred::NE,
        pred::NE => pred::EQ,
        pred::IUGT => pred::IULE,
        pred::IULE => pred::IUGT,
        pred::IUGE => pred::IULT,
        pred::IULT => pred::IUGE,
        pred::SGT => pred::SLE,
        pred::SLE => pred::SGT,
        pred::SGE => pred::SLT,
        _ => pred::SGE,
    }
}

/// Float predicate `p` (0-15) with its operands swapped (`a p b` <=> `b swap(p) a`).
fn swap_fcmp(p: u8) -> u8 {
    (p & !6) | ((p & 2) << 1) | ((p & 4) >> 1)
}

/// What holds in the block being walked: values that are a known bit there
/// (direct-indexed by instruction ID: `0 = unknown, 1 = false, 2 = true`),
/// comparisons (by their operands) with a known outcome, and float values
/// proven never ordered-equal to `±0.0` along the dominating branch edge,
/// backed by flat undo stacks to avoid per-block heap allocations during the
/// dominator-tree walk.
struct Facts {
    bits: Vec<u8>,
    bits_undo: Vec<u32>,
    compares: FxHashMap<(u8, V, V), bool>,
    compares_undo: Vec<(u8, V, V)>,
    not_oeq_zero: Vec<bool>,
    not_oeq_zero_undo: Vec<u32>,
}

impl Facts {
    fn new(num_insts: usize) -> Self {
        Self {
            bits: vec![0; num_insts],
            bits_undo: Vec::new(),
            compares: FxHashMap::default(),
            compares_undo: Vec::new(),
            not_oeq_zero: vec![false; num_insts],
            not_oeq_zero_undo: Vec::new(),
        }
    }
}

fn mask(bits: u32) -> u64 {
    if bits >= 64 { !0 } else { (1 << bits) - 1 }
}

/// `x` of `bits` bits as a signed number.
fn signed(bits: u32, x: u64) -> i64 {
    if bits < 64 && x >> (bits - 1) & 1 != 0 {
        (x | !mask(bits)) as i64
    } else {
        x as i64
    }
}

/// Whether the float predicate `p` (0-15) holds between the f32s `x` and `y`, given as bits;
/// with `flush`, as a compare that reads denormals as zeros (of either sign: ±0 compare the
/// same) answers.
fn float_cmp_holds(p: u8, x: u32, y: u32, flush: bool) -> bool {
    let read = |b: u32| {
        let f = f32::from_bits(b);
        if flush && f.is_subnormal() { 0.0 } else { f }
    };
    let (x, y) = (read(x), read(y));
    // Bits 0-2 of a predicate: equal, greater, less; bit 3: or unordered.
    if x.is_nan() || y.is_nan() {
        p & 8 != 0
    } else {
        (p & 1 != 0 && x == y) || (p & 2 != 0 && x > y) || (p & 4 != 0 && x < y)
    }
}

/// Whether the f32 bits `b` are a signalling NaN (either sign, any payload): a host or driver
/// may quiet one written as a float constant, so the bits are kept as an integer bitcast.
fn is_snan_f32(b: u32) -> bool {
    b & 0x7fc0_0000 == 0x7f80_0000 && b & 0x003f_ffff != 0
}

/// Which zero tests a `legacy_mul` select needs ([`Module::legacy_mul_guard`]).
pub(super) enum LegacyGuard {
    /// Every test it has.
    Keep,
    /// None: the select is the product.
    Product,
    /// Only this one (a test of one factor).
    Only(V),
}

/// What `v` stands for after the replacements so far.
pub(super) fn resolve(repl: &[Option<V>], mut v: V) -> V {
    while let V::Inst(i) = v {
        match repl[i as usize] {
            Some(r) => v = r,
            None => break,
        }
    }
    v
}

/// Replaces every value `op` reads by `f` of it.
pub(super) fn map_operands(op: &mut Op, mut f: impl FnMut(V) -> V) {
    match op {
        Op::Bin(_, a, b, _) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            *a = f(*a);
            *b = f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => *v = f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            *a = f(*a);
            *b = f(*b);
            *c = f(*c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(|a| *a = f(*a)),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| x.0 = f(x.0)),
        Op::Gep(_, p, idx) => {
            *p = f(*p);
            idx.iter_mut().for_each(|i| *i = f(*i));
        }
    }
}

/// What a call does besides returning its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    /// Nothing, and the result depends on the arguments alone for the whole
    /// run of the shader (arithmetic, handles, inputs, constant buffers,
    /// resource sizes).
    Pure,
    /// Nothing, but the result depends on memory a store may change
    /// (buffer and texture reads).
    Reads,
    /// Nothing, but the result depends on which lanes run the instruction
    /// (wave and quad operations).
    Lanes,
    /// Stores, atomics, barriers, outputs, discards: always kept.
    Writes,
}

pub(super) fn effect(f: &Func) -> Effect {
    let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
    match f.attr {
        Some(Attr::ReadNone) => Effect::Pure,
        // A shader cannot write a constant buffer, resize a resource or
        // change its lane's number (ported from `larpcity/larp` #1635, GPL-3.0-or-later).
        Some(Attr::ReadOnly)
            if name.starts_with("cbufferLoadLegacy")
                || name.starts_with("getDimensions")
                || name == "waveGetLaneIndex" =>
        {
            Effect::Pure
        }
        Some(Attr::ReadOnly) if name.starts_with("wave") => Effect::Lanes,
        Some(Attr::ReadOnly) => Effect::Reads,
        // Declared with the attribute of calls that have effects, and have
        // none: they read the other lanes' values.
        _ if name.starts_with("wave") || name.starts_with("quad") => Effect::Lanes,
        _ => Effect::Writes,
    }
}

impl Module {
    /// Runs the clean-up passes named in `passes` ([`ALL`]: every one),
    /// applying any per-shader [`crate::emit::by_hash::OptProfile`] register-pressure tuning
    /// and program-scoped AMD branch workarounds ([`AmdBranches`]).
    pub(crate) fn optimise(&mut self, passes: u32) {
        let profile = crate::emit::by_hash::current_opt_profile();
        let branches = AmdBranches::for_shader(
            crate::emit::host_is_amd(),
            crate::emit::by_hash::current_hash(),
            plain_branches_everywhere(),
        );
        self.optimise_with_profile_and_branches(passes, profile, branches);
    }

    #[cfg(test)]
    fn optimise_with_branches(&mut self, passes: u32, branches: AmdBranches) {
        let profile = crate::emit::by_hash::current_opt_profile();
        self.optimise_with_profile_and_branches(passes, profile, branches);
    }

    pub(in crate::emit::bitcode::opt) fn optimise_with_profile_and_branches(
        &mut self,
        passes: u32,
        profile: crate::emit::by_hash::OptProfile,
        branches: AmdBranches,
    ) {
        let cfg = self.opt_config_for(passes, profile);
        self.preserve_vgpr_pressure |= cfg.licm == LicmMode::None;
        let max_hoist = match cfg.licm {
            LicmMode::Full => MAX_HOIST_PER_LOOP,
            LicmMode::CappedHeader12 => BALANCED_HOIST_PER_LOOP,
            LicmMode::None => 0,
        };
        let mut ped_search = branches == AmdBranches::Skinning && passes & FACTS != 0;
        if passes & (FOLD | REUSE | FACTS | LOADS | FIXED | LICM) != 0 {
            // How many values [`LICM`] has moved out of each loop (by its
            // header), over all rounds: the rounds keep the blocks' numbers
            // (only [`Self::tails`], after them, adds blocks).
            let mut hoisted: FxHashMap<usize, usize> = FxHashMap::default();
            // Values merged in one round can make two joins the same in
            // the next (a loop's registers that only go round), and a
            // branch that goes one way leaves blocks with one way in.
            for _ in 0..4 {
                // Expose constant EXEC tests to the same round of simplification.
                let mut changed = passes & FOLD != 0 && self.fold_uniform_wave_reads();
                changed |= self.merge(passes, cfg);
                if passes & LOADS != 0 && abi_wide_loads() {
                    changed |= self.fuse_cbuffer_rows(cfg.cse == CseScope::AllCrossBlock);
                }
                if ped_search && self.fold_ped_search() {
                    ped_search = false;
                    changed = true;
                } else if branches != AmdBranches::Skinning
                    && passes & FACTS != 0
                    && crate::emit::lower::repeated_tests_enabled()
                {
                    // AMD-only repeated-test fold (`REVIVE_REPEATED_TESTS`) for programs
                    // outside `AmdBranches::Skinning` (which uses the join-preserving fold).
                    changed |= self.thread();
                }
                if passes & FOLD != 0 {
                    changed |= self.simplify_select_trees();
                    changed |= self.narrow_guarded_selects();
                    changed |= self.retype_float_phis();
                    if self.prune() {
                        changed = true;
                        if passes & (DEAD | JUMPS) != 0 {
                            // Make eliminated waterfall edges visible to CSE and wide loads.
                            self.merge_linear_blocks();
                        }
                    }
                    if branches == AmdBranches::Plain {
                        changed |= self.branch_on_plain_conditions();
                    }
                }
                if passes & LOADS != 0 {
                    if simplify::hoist_branch_reads() && !self.blocks.is_empty() {
                        changed |= self.hoist_identical_branch_reads();
                    }
                    if cfg.wide_shifted_loads {
                        changed |= self.reassociate_aligned_add_or();
                    }
                    changed |= self.coalesce_raw_loads(cfg.wide_shifted_loads);
                }
                if passes & LICM != 0 && max_hoist > 0 {
                    changed |= self.hoist_loop_invariants(&mut hoisted, max_hoist);
                }
                if !changed {
                    break;
                }
            }
        }
        if passes & (FOLD | DEAD) == (FOLD | DEAD)
            && !self.blocks.is_empty()
            && !self.pixel_stage
            && simplify::exec_cleanup()
            && self.fold_exec_masks().any()
        {
            // (a vote answered by a constant leaves a branch on it)
            self.prune();
            self.merge_linear_blocks();
        }
        if passes & FOLD != 0 && !self.blocks.is_empty() && self.fuse_same_cond_diamonds() {
            self.merge_linear_blocks();
            self.merge(passes, cfg);
        }
        if passes & GUARDS != 0 && !self.blocks.is_empty() {
            if passes & DEAD != 0 {
                self.drop_dead();
            }
            let mut guards_changed = false;
            for _ in 0..3 {
                if !self.remove_guarded_selects() {
                    break;
                }
                guards_changed = true;
            }
            if guards_changed {
                self.merge(passes, cfg);
            }
        }
        if passes & FIXED != 0 && cfg.descriptors != DescMode::None && !self.blocks.is_empty() {
            self.place_descriptors(cfg.descriptors);
        }
        if passes & JUMPS != 0 {
            self.forward();
        }
        if passes & DEAD != 0 {
            self.drop_dead();
            if self.fast_fp && self.allow_fmad_contract && self.contract_non_strict_fmad() {
                self.drop_dead();
            }
        }
        if passes & FOLD != 0 {
            if nextgen_codegen() && self.simplify_nextgen_idioms() && passes & DEAD != 0 {
                self.drop_dead();
            }
            if self.fast_fp {
                let mut lmul_changed = false;
                for _ in 0..3 {
                    if !self.simplify_legacy_muls() {
                        break;
                    }
                    lmul_changed = true;
                    if passes & DEAD != 0 {
                        self.drop_dead();
                    }
                }
                if lmul_changed && passes & GUARDS != 0 && !self.blocks.is_empty() {
                    let mut extra_guards = false;
                    for _ in 0..2 {
                        if !self.remove_guarded_selects() {
                            break;
                        }
                        extra_guards = true;
                    }
                    if extra_guards {
                        self.simplify_select_trees();
                    }
                }
            }
            self.fold_scaled_integer_guards();
            if passes & (DEAD | JUMPS) != 0 {
                self.merge_linear_blocks();
            }
        }
        if passes & LOADS != 0 {
            // Here, after every pass that folds a guard and before the last merge of raw reads:
            // the reads it frees were merged by neither translation (`ranges.rs`).
            self.drop_proven_view_bounds();
            if abi_wide_loads() {
                self.local_heap_values();
            }
            if !self.blocks.is_empty() && simplify::hoist_branch_reads() {
                self.hoist_identical_branch_reads();
            }
            self.reassociate_aligned_add_or();
            self.coalesce_raw_loads(cfg.wide_shifted_loads);
            self.coalesce_raw_reads();
            if !self.blocks.is_empty() && material_reads_opt() {
                self.reuse_material_reads();
            }
        }
        if passes & FOLD != 0 && passes & (REUSE | FIXED) != 0 {
            self.share_view_shift_bounds();
            self.merge(passes & (REUSE | FIXED), cfg);
        }
        if passes & LOADS != 0 {
            if abi_wide_loads() && self.forward_raw_lanes() && passes & DEAD != 0 {
                self.drop_dead();
            }
            if passes & DEAD != 0 {
                self.drop_dead();
                self.narrow_raw_loads();
            }
        }
        if passes & FOLD != 0 {
            self.plain_branches_late(branches, plain_branches_everywhere());
        }
        if passes & DEAD != 0 {
            self.drop_dead();
            self.dedup_barriers();
            self.narrow_barrier_modes();
            if passes & (REUSE | JUMPS) != 0 && !self.blocks.is_empty() {
                if cfg.sink_remat != SinkRematMode::None {
                    self.sink_and_rematerialize(cfg.sink_remat);
                    self.drop_dead();
                }
                let (remat, schedule) = (rematerialize_opt(), sched_loads_opt());
                if remat || schedule {
                    self.relieve_pressure(remat, schedule);
                }
            }
            if passes & JUMPS != 0 {
                self.forward();
            }
        }
        if passes & FOLD != 0 && simplify::one_lane_atomics() && !self.blocks.is_empty() {
            self.untie_single_lane_atomics();
        }
        // Last: on the blocks as they are written (a join's size, which blocks are empty).
        if passes & TAILS != 0 {
            self.tails();
        }
        // After every pass that moves or merges a value, so that the gradients stay at
        // the join they are made in (VODKA #1566 road headlight speckles fix).
        if crate::emit::by_hash::current_hash() == ROAD_MATERIAL {
            self.road_normal_gradients();
        }
    }

    fn emit_dx_op(&mut self, block: usize, name: &str, attr: Attr, ret: Ty, code: u32, args: &[V]) -> V {
        let i32t = self.int(32);
        let mut params = vec![i32t];
        params.extend(args.iter().map(|&a| self.type_of(a)));
        let fty = self.func_ty(ret, params);
        self.ptr(fty);
        let f = self.function(&format!("dx.op.{name}"), fty, Some(attr), false);
        let mut call = vec![self.i32(code)];
        call.extend_from_slice(args);
        self.call(block, f, call)
    }

    /// The road material ([`ROAD_MATERIAL`]) reads the normals of its four
    /// layers each in a branch of its own, all at one of the same two
    /// parallax-corrected coordinate pairs. Neighbouring pixels can leave
    /// out different layers, so the implicit gradient of such a read can
    /// take a pixel that never made the coordinates: a steep normal on a
    /// single pixel, which flashes dark under headlights.
    ///
    /// The gradients of both pairs are made where the pairs join, above
    /// every branch, and each read takes those of the pair it selects. The
    /// reads stay in their branches: no more of them, the same views, and
    /// the same level clamp and sampler bias.
    ///
    /// Nothing changes unless all four reads have this shape. Adapted from
    /// @rison1337's VODKA #1566.
    fn road_normal_gradients(&mut self) -> bool {
        let Some(&sample) = self.func_ids.get("dx.op.sample.f32") else {
            return false;
        };
        let reached = self.reached();
        let blocks = || self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]);
        let mut joins: FxHashMap<V, usize> = FxHashMap::default();
        let mut channels: FxHashMap<u32, u32> = FxHashMap::default();
        for (block, b) in blocks() {
            joins.extend(b.phis.iter().map(|&id| (V::Inst(id), block)));
            for &id in &b.body {
                if let Op::Extract(V::Inst(read), channel) = self.insts[id as usize].op {
                    *channels.entry(read).or_default() |= 1 << channel;
                }
            }
        }

        // The normals are the only reads of two channels (dmask 3) at a
        // selected pair. Register and block numbers differ between hosts.
        let mut sites = Vec::new();
        for (block, b) in blocks() {
            for (at, &id) in b.body.iter().enumerate() {
                let Op::Call(f, args) = &self.insts[id as usize].op else {
                    continue;
                };
                if *f != sample || args.len() != 11 || channels.get(&id) != Some(&3) {
                    continue;
                }
                let (Some(&Op::Select(cond, u, s)), Some(&Op::Select(other, v, t))) =
                    (self.op_of(args[3]), self.op_of(args[4]))
                else {
                    continue;
                };
                let uv = [u, v, s, t];
                let Some(&join) = joins.get(&u) else {
                    continue;
                };
                if cond == other && uv.iter().all(|x| joins.get(x) == Some(&join)) {
                    sites.push((block, at, id, cond, join, uv));
                }
            }
        }
        let &[(.., join, uv), _, _, _] = sites.as_slice() else {
            return false;
        };
        let tree = self.dominator_tree();
        if !sites.iter().all(|&(block, .., j, pairs)| {
            j == join && pairs == uv && block != join && Self::dominates(&tree.idom, join, block)
        }) {
            return false;
        }

        // At the end of the join's body: below its phis, above its branch.
        let float = self.float();
        let gradients = [85, 86].map(|fine| {
            uv.map(|x| self.emit_dx_op(join, "unary.f32", Attr::ReadNone, float, fine, &[x]))
        });
        let undef = self.undef(float);
        // From the last read of a block to its first: `at` stays right.
        for &(block, at, id, cond, ..) in sites.iter().rev() {
            let rest = self.blocks[block].body.split_off(at);
            let axes = gradients.map(|[u, v, s, t]| {
                let x = self.select(block, cond, u, s);
                [x, self.select(block, cond, v, t), undef]
            });
            let Op::Call(_, args) = &self.insts[id as usize].op else {
                unreachable!()
            };
            // The same arguments, with the gradients before the level clamp.
            let mut args = args[1..].to_vec();
            args.splice(9..9, axes.into_iter().flatten());
            let ret = self.insts[id as usize].ty;
            let V::Inst(read) =
                self.emit_dx_op(block, "sampleGrad.f32", Attr::ReadOnly, ret, 63, &args)
            else {
                unreachable!()
            };
            // The read keeps its number: what extracts from it stands.
            self.blocks[block].body.pop();
            self.insts[id as usize].op = self.insts[read as usize].op.clone();
            self.blocks[block].body.extend(rest);
        }
        // The validator refuses a declaration nothing calls, should these
        // have been the program's only implicit reads.
        self.drop_unused_functions();
        true
    }

    /// Contracts single-use same-block non-strict `fmul + fadd` (and `fmul - k` /
    /// `a - k * y` with finite constant `k`) into `dx.op.tertiary.f32(FMad)`
    /// ONLY for instructions outside [`Module::strict_fp_insts`], preserving
    /// bit-exact `SV_Position`, `SV_Depth*`, clip/cull, ray-query, and
    /// special-float semantics (`VGLALALA/vodka-rdna` `c9d5ed1f`, GPL-3.0-or-later).
    fn contract_non_strict_fmad(&mut self) -> bool {
        let strict_fp = self.strict_fp_insts();
        let reached = self.reached();
        let mut uses = vec![0u32; self.insts.len()];
        let mut def_block = vec![usize::MAX; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &p in &blk.phis {
                def_block[p as usize] = b;
            }
            for &id in &blk.body {
                def_block[id as usize] = b;
            }
            for &id in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v {
                        uses[u as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = blk.term {
                uses[u as usize] += 1;
            }
        }
        let mut fmad_decl: Option<(u32, V)> = None;
        let mut contracted = false;
        let num_blocks = self.blocks.len();
        for b in 0..num_blocks {
            if !reached[b] {
                continue;
            }
            for pos in 0..self.blocks[b].body.len() {
                let i = self.blocks[b].body[pos];
                if strict_fp[i as usize]
                    || !matches!(self.types[self.insts[i as usize].ty.0 as usize], TypeDef::Float)
                {
                    continue;
                }
                let fmad_operands = match self.insts[i as usize].op {
                    Op::Bin(Bin::Add, a, b_op, _) => {
                        let single_mul = |v: V| -> Option<(V, V)> {
                            let V::Inst(mi) = v else { return None };
                            if uses[mi as usize] != 1
                                || def_block[mi as usize] != b
                                || strict_fp[mi as usize]
                            {
                                return None;
                            }
                            match self.insts[mi as usize].op {
                                Op::Bin(Bin::Mul, x, y, _) => Some((x, y)),
                                _ => None,
                            }
                        };
                        if let Some((x, y)) = single_mul(a) {
                            Some((x, y, b_op))
                        } else if let Some((x, y)) = single_mul(b_op) {
                            Some((x, y, a))
                        } else {
                            None
                        }
                    }
                    Op::Bin(Bin::Sub, a, b_op, _) if self.float_k(a) != Some(0.0) => {
                        let single_mul = |v: V| -> Option<(V, V)> {
                            let V::Inst(mi) = v else { return None };
                            if uses[mi as usize] != 1
                                || def_block[mi as usize] != b
                                || strict_fp[mi as usize]
                            {
                                return None;
                            }
                            match self.insts[mi as usize].op {
                                Op::Bin(Bin::Mul, x, y, _) => Some((x, y)),
                                _ => None,
                            }
                        };
                        if let Some((x, y)) = single_mul(a)
                            && let Some(kb) = self.float_k(b_op).filter(|v| v.is_finite())
                        {
                            Some((x, y, self.f32((-kb).to_bits())))
                        } else if let Some((x, y)) = single_mul(b_op) {
                            if let Some(kx) = self.float_k(x).filter(|v| v.is_finite()) {
                                Some((self.f32((-kx).to_bits()), y, a))
                            } else if let Some(ky) = self.float_k(y).filter(|v| v.is_finite()) {
                                Some((x, self.f32((-ky).to_bits()), a))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some((x, y, z)) = fmad_operands {
                    let (fmad_fn, k46) = *fmad_decl.get_or_insert_with(|| {
                        let f32t = self.float();
                        let i32t = self.int(32);
                        let sig = self.func_ty(f32t, vec![i32t, f32t, f32t, f32t]);
                        self.ptr(sig);
                        let V::Func(f) = self.function(
                            "dx.op.tertiary.f32",
                            sig,
                            Some(Attr::ReadNone),
                            false,
                        ) else {
                            unreachable!()
                        };
                        (f, self.i32(46))
                    });
                    self.insts[i as usize].op = Op::Call(fmad_fn, vec![k46, x, y, z]);
                    contracted = true;
                }
            }
        }
        contracted
    }

    /// [`JUMPS`]: a block with no joins and no instructions that only jumps
    /// on is left out. The blocks that branch to it branch to its target
    /// instead, and the target's joins take what they took from it from each
    /// of them. Ported from `Edynu/larp-amd-rdna` (`dd7b2c7d`).
    pub(super) fn forward(&mut self) -> bool {
        let n = self.blocks.len();
        let reached = self.reached();
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        for b in (0..n).filter(|&b| reached[b]) {
            for &s in successors(self.blocks[b].term).iter() {
                preds[s].push(b);
            }
        }
        let mut changed = false;
        for e in 1..n {
            let Some(Term::Br(t)) = self.blocks[e].term else {
                continue;
            };
            let empty = self.blocks[e].phis.is_empty() && self.blocks[e].body.is_empty();
            if !reached[e] || !empty || t == e || preds[e].is_empty() {
                continue;
            }
            let from = preds[e].clone();
            let twice = from.iter().enumerate().any(|(k, p)| from[..k].contains(p));
            if twice || from.iter().any(|p| preds[t].contains(p)) {
                continue;
            }
            for &p in &from {
                self.blocks[p].term = match self.blocks[p].term {
                    Some(Term::Br(_)) => Some(Term::Br(t)),
                    Some(Term::CondBr(c, a, b)) => Some(Term::CondBr(
                        c,
                        if a == e { t } else { a },
                        if b == e { t } else { b },
                    )),
                    other => other,
                };
            }
            for k in 0..self.blocks[t].phis.len() {
                let p = self.blocks[t].phis[k];
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op
                    && let Some(at) = incoming.iter().position(|&(_, b)| b == e)
                {
                    let (v, _) = incoming.remove(at);
                    incoming.extend(from.iter().map(|&q| (v, q)));
                }
            }
            preds[t].retain(|&q| q != e);
            preds[t].extend(&from);
            preds[e].clear();
            changed = true;
        }
        changed
    }

    /// Per function: what a call of it does.
    pub(super) fn effects(&self) -> Vec<Effect> {
        self.funcs.iter().map(effect).collect()
    }

    /// `REVIVE_EXEC_CLEANUP` once more after [`Self::guard_material_work`]: the wave
    /// skips it makes are nested guards whose votes their way in already answers, and no
    /// clean-up round runs after it. Compute stages only ([`Self::fold_exec_masks`]).
    pub(crate) fn exec_cleanup_after_guards(&mut self) {
        if self.pixel_stage || self.blocks.is_empty() || !simplify::exec_cleanup() {
            return;
        }
        if self.fold_exec_masks().any() {
            self.prune();
            self.merge_linear_blocks();
            self.drop_dead();
        }
    }

    /// What [`Self::fold_exec_masks`] would fold in this module as it stands, changing
    /// nothing (the translate tool's census, whatever `REVIVE_EXEC_CLEANUP` says).
    pub(crate) fn exec_fold_candidates(&self) -> simplify::ExecFolds {
        if self.pixel_stage {
            return simplify::ExecFolds::default();
        }
        self.exec_folds().0
    }

    /// Census: the `discard` calls outside block `b` (a pixel program's watchdog exit).
    pub(crate) fn discards_outside(&self, b: usize) -> usize {
        self.blocks
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != b)
            .flat_map(|(_, block)| &block.body)
            .filter(|&&id| self.call_args(V::Inst(id), "dx.op.discard").is_some())
            .count()
    }

    /// Census: the `waveReadLaneAt` calls whose lane is one of the reader's own quad: the
    /// quad's first lane, `waveGetLaneIndex() & m` with `m` one of `~3`, `60` or `28` (the
    /// quad within a wave of any width, of 64, of 32), alone or with a constant lane `k`
    /// below 4 added or or-ed in (the forms skuza-oss/vodka's `quad_lane_pattern` folds).
    pub(crate) fn quad_lane_reads(&self) -> usize {
        let k_of = |v: V| self.int_k(v).map(|(_, k)| k as u32);
        let quad_base = |v: V| {
            matches!(self.op_of(v), Some(&Op::Bin(Bin::And, x, m, _))
                if k_of(m).is_some_and(|m| m == !3u32 || m == 60 || m == 28)
                    && self.call_args(x, "dx.op.waveGetLaneIndex").is_some())
        };
        let in_quad = |lane: V| {
            quad_base(lane)
                || matches!(self.op_of(lane), Some(&Op::Bin(Bin::Or | Bin::Add, a, b, _))
                    if (quad_base(a) && k_of(b).is_some_and(|k| k < 4))
                        || (quad_base(b) && k_of(a).is_some_and(|k| k < 4)))
        };
        let mut n = 0;
        for block in &self.blocks {
            for &id in &block.body {
                let &Op::Call(f, ref args) = &self.insts[id as usize].op else {
                    continue;
                };
                if self.funcs[f as usize].name.starts_with("dx.op.waveReadLaneAt")
                    && args.get(2).is_some_and(|&lane| in_quad(lane))
                {
                    n += 1;
                }
            }
        }
        n
    }

    /// Tests: the reached calls of a `dx.op` whose opcode is in `ops`, each with whether it
    /// runs only behind the taken edge of a branch on `dx.op` `status_op`'s result `== k`:
    /// some block that dominates the call has that branch's block as its only way in, and
    /// is that branch's true side. (A call outside every such block could run where the
    /// test failed.)
    #[cfg(test)]
    pub(crate) fn calls_behind_test(&self, ops: &[u32], status_op: u32, k: u64) -> Vec<(u32, bool)> {
        let tree = self.dominator_tree();
        let opcode = |v: V| -> Option<u32> {
            let V::Inst(i) = v else { return None };
            let Op::Call(f, args) = &self.insts[i as usize].op else { return None };
            if !self.funcs[*f as usize].name.starts_with("dx.op.") {
                return None;
            }
            self.int_k(*args.first()?).map(|(_, op)| op as u32)
        };
        let is_test = |c: V| {
            let V::Inst(i) = c else { return false };
            let Op::Cmp(pred::EQ, a, b) = self.insts[i as usize].op else { return false };
            (opcode(a) == Some(status_op) && self.int_k(b).map(|x| x.1) == Some(k))
                || (opcode(b) == Some(status_op) && self.int_k(a).map(|x| x.1) == Some(k))
        };
        let behind = |mut b: usize| loop {
            if let [p] = tree.preds[b][..]
                && let Some(Term::CondBr(c, yes, no)) = self.blocks[p].term
                && yes == b
                && no != b
                && is_test(c)
            {
                return true;
            }
            if b == 0 {
                return false;
            }
            b = tree.idom[b];
        };
        let mut out = Vec::new();
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                if let Some(op) = opcode(V::Inst(i)).filter(|op| ops.contains(op)) {
                    out.push((op, behind(b)));
                }
            }
        }
        out
    }

    /// Tests: a phi's incoming (value, block) pairs; `None` for any other value.
    #[cfg(test)]
    pub(crate) fn phi_incoming(&self, v: V) -> Option<Vec<(V, usize)>> {
        let V::Inst(i) = v else { return None };
        let Op::Phi(incoming) = &self.insts[i as usize].op else { return None };
        Some(incoming.clone())
    }

    /// Tests: the opcode of a call to a `dx.op`; `None` for any other value.
    #[cfg(test)]
    pub(crate) fn dx_opcode(&self, v: V) -> Option<u32> {
        let V::Inst(i) = v else { return None };
        let Op::Call(f, args) = &self.insts[i as usize].op else { return None };
        if !self.funcs[*f as usize].name.starts_with("dx.op.") {
            return None;
        }
        self.int_k(*args.first()?).map(|(_, op)| op as u32)
    }

    /// The blocks reached from the entry.
    pub(super) fn reached(&self) -> Vec<bool> {
        let mut seen = vec![false; self.blocks.len()];
        if self.blocks.is_empty() {
            return seen;
        }
        let mut stack = vec![0usize];
        seen[0] = true;
        while let Some(b) = stack.pop() {
            for &s in successors(self.blocks[b].term).iter() {
                if !seen[s] {
                    seen[s] = true;
                    stack.push(s);
                }
            }
        }
        seen
    }

    pub(super) fn dominator_tree(&self) -> Tree {
        let n = self.blocks.len();
        let succs = |b: usize| successors(self.blocks[b].term);
        // Reverse postorder, as `write` lays the blocks out.
        let mut seen = vec![false; n];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let order = post;
        let mut number = vec![usize::MAX; n];
        for (k, &b) in order.iter().enumerate() {
            number[b] = k;
        }
        let mut preds = vec![Vec::new(); n];
        for &b in &order {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        // Immediate dominators (Cooper, Harvey and Kennedy's iteration).
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &order[1..] {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    if new == usize::MAX {
                        new = p;
                        continue;
                    }
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while number[x] > number[y] {
                            x = idom[x];
                        }
                        while number[y] > number[x] {
                            y = idom[y];
                        }
                    }
                    new = x;
                }
                if idom[b] != new {
                    idom[b] = new;
                    changed = true;
                }
            }
        }
        let mut children = vec![Vec::new(); n];
        let mut depth = vec![0usize; n];
        for &b in &order[1..] {
            children[idom[b]].push(b);
            depth[b] = depth[idom[b]] + 1;
        }
        Tree {
            order,
            number,
            children,
            idom,
            depth,
            preds,
        }
    }

    pub(super) fn dominates(idom: &[usize], a: usize, mut b: usize) -> bool {
        loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        }
    }

    /// Notes that `v` (an i1) is `holds` in the block being walked, and what
    /// follows from it for the values `v` was made of.
    fn learn(&self, v: V, holds: bool, facts: &mut Facts, depth: u32) {
        let V::Inst(i) = v else { return };
        if facts.bits[i as usize] != 0 {
            return;
        }
        facts.bits[i as usize] = if holds { 2 } else { 1 };
        facts.bits_undo.push(i);
        if depth == 0 {
            return;
        }
        match self.insts[i as usize].op {
            // Both terms of an `and` that holds hold; neither of an `or`
            // that does not.
            Op::Bin(Bin::And, a, b, 0) if holds => {
                self.learn(a, true, facts, depth - 1);
                self.learn(b, true, facts, depth - 1);
            }
            Op::Bin(Bin::Or, a, b, 0) if !holds => {
                self.learn(a, false, facts, depth - 1);
                self.learn(b, false, facts, depth - 1);
            }
            Op::Bin(Bin::Xor, a, b, 0) => {
                let (x, k) = match (self.int_k(a), self.int_k(b)) {
                    (None, Some((1, k))) => (a, k),
                    (Some((1, k)), None) => (b, k),
                    _ => return,
                };
                self.learn(x, holds != (k != 0), facts, depth - 1);
            }
            // The opposite comparison of the same operands, plus float non-zero
            // implications (e.g. `x > 0`, `x >= 1e-4`, `x < 0`, `!(x <= 0)`, `x != 0`).
            Op::Cmp(p, a, b) => {
                let key = (opposite(p), a, b);
                if let std::collections::hash_map::Entry::Vacant(e) = facts.compares.entry(key) {
                    e.insert(!holds);
                    facts.compares_undo.push(key);
                }
                if p <= pred::TRUE {
                    let ep = if holds { p } else { opposite(p) };
                    for (pred_dir, lhs, rhs) in [(ep, a, b), (swap_fcmp(ep), b, a)] {
                        if let Some(c) = self.float_k(rhs) {
                            let c_bits = c.to_bits();
                            // If `pred_dir(0.0, c)` is false under BOTH FTZ and keep-denorm,
                            // then `pred_dir(lhs, c) == true` implies `fcmp oeq lhs, ±0.0 == false`
                            // under both modes.
                            if !float_cmp_holds(pred_dir, 0, c_bits, false)
                                && !float_cmp_holds(pred_dir, 0, c_bits, true)
                            {
                                self.learn_not_oeq_zero(lhs, facts, 4);
                            }
                        } else {
                            let implies_nz = match pred_dir {
                                pred::OGT | pred::UGT => self
                                    .f32_lo(rhs, super::RANGE_DEPTH, &mut Vec::new())
                                    .is_some_and(|lo| lo >= 0.0),
                                pred::OGE | pred::UGE => self
                                    .f32_lo(rhs, super::RANGE_DEPTH, &mut Vec::new())
                                    .is_some_and(|lo| lo >= f64::from(f32::MIN_POSITIVE)),
                                pred::OLT | pred::ULT => self
                                    .f32_hi(rhs, super::RANGE_DEPTH, &mut Vec::new())
                                    .is_some_and(|hi| hi <= 0.0),
                                pred::OLE | pred::ULE => self
                                    .f32_hi(rhs, super::RANGE_DEPTH, &mut Vec::new())
                                    .is_some_and(|hi| hi <= -f64::from(f32::MIN_POSITIVE)),
                                pred::OEQ => self.is_never_oeq_zero_f32(rhs),
                                pred::UEQ => {
                                    self.is_provably_nonzero_finite_f32(rhs)
                                        || self
                                            .f32_lo(rhs, super::RANGE_DEPTH, &mut Vec::new())
                                            .is_some_and(|lo| lo >= f64::from(f32::MIN_POSITIVE))
                                        || self
                                            .f32_hi(rhs, super::RANGE_DEPTH, &mut Vec::new())
                                            .is_some_and(|hi| hi <= -f64::from(f32::MIN_POSITIVE))
                                }
                                _ => false,
                            };
                            if implies_nz {
                                self.learn_not_oeq_zero(lhs, facts, 4);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Records that `v` cannot satisfy `fcmp oeq v, ±0.0` in the current dominated region,
    /// propagating backwards through sign/bit-preserving wrappers (`bitcast`, `fabs`, `±0 - x`).
    fn learn_not_oeq_zero(&self, v: V, facts: &mut Facts, depth: u32) {
        let V::Inst(i) = v else { return };
        if facts.not_oeq_zero[i as usize] {
            return;
        }
        facts.not_oeq_zero[i as usize] = true;
        facts.not_oeq_zero_undo.push(i);
        if depth == 0 {
            return;
        }
        match self.insts[i as usize].op {
            Op::Cast(Cast::Bitcast, inner) => {
                if let Some(f) = self.float_source(inner) {
                    self.learn_not_oeq_zero(f, facts, depth - 1);
                }
            }
            Op::Bin(Bin::Sub, a, b, _) if self.float_k(a).is_some_and(|k| k == 0.0) => {
                self.learn_not_oeq_zero(b, facts, depth - 1);
            }
            Op::Call(..) => {
                if let Some(("dx.op.unary.f32", 6, &[x])) = self.dx_call(i) {
                    self.learn_not_oeq_zero(x, facts, depth - 1);
                }
            }
            _ => {}
        }
    }

    /// If `v` is an `fcmp oeq/une x, ±0.0` whose tested float `x` is proven never
    /// ordered-equal to zero in `facts`, returns `no` (`OEQ`) or `yes` (`UNE`).
    fn known_nz_cmp(&self, facts: &Facts, v: V, yes: V, no: V) -> V {
        let V::Inst(ci) = v else { return v };
        if let Op::Cmp(p @ (pred::OEQ | pred::UNE), a, b) = self.insts[ci as usize].op
            && let Some(V::Inst(zi)) = self.zero_tested(a, b)
            && facts.not_oeq_zero[zi as usize]
        {
            return if p == pred::OEQ { no } else { yes };
        }
        v
    }

    pub(super) fn int_bits(&self, ty: Ty) -> Option<u32> {
        match self.types[ty.0 as usize] {
            TypeDef::Int(bits) => Some(bits),
            _ => None,
        }
    }

    /// An integer constant's width and value (the bits of that width).
    pub(crate) fn int_k(&self, v: V) -> Option<(u32, u64)> {
        let V::Const(i) = v else { return None };
        let (ty, Const::Int(x)) = &self.consts[i as usize] else {
            return None;
        };
        let bits = self.int_bits(*ty)?;
        Some((bits, *x as u64 & mask(bits)))
    }

    #[cfg(test)]
    pub(crate) fn bin_const_count(&self, target: Bin, rhs: u64) -> usize {
        self.blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter(|&&i| {
                matches!(
                    self.insts[i as usize].op,
                    Op::Bin(op, _, k, _) if op == target && self.int_k(k).is_some_and(|(_, v)| v == rhs)
                )
            })
            .count()
    }

    /// Returns `(entry_lshr5_for_base, load_offsets)` for a hoisted entry-block
    /// `base_byte = (user_data >> 5) << 2` in the post-optimisation IR (`larpcity/larp` #2805).
    #[cfg(test)]
    pub(crate) fn entry_table_base_stats(
        &self,
        base_byte: V,
        table_handle: Option<V>,
    ) -> (usize, Vec<u32>) {
        let V::Inst(base_id) = base_byte else {
            return (0, Vec::new());
        };
        let entry = &self.blocks[0].body;
        let entry_lshr5 = if entry.contains(&base_id)
            && let Op::Bin(Bin::Shl, V::Inst(slot_id), k2, _) = self.insts[base_id as usize].op
            && self.int_k(k2).is_some_and(|(_, v)| v == 2)
            && entry.contains(&slot_id)
            && let Op::Bin(Bin::LShr, _, k5, _) = self.insts[slot_id as usize].op
            && self.int_k(k5).is_some_and(|(_, v)| v == 5)
        {
            1
        } else {
            0
        };
        let Some(handle) = table_handle else {
            return (entry_lshr5, Vec::new());
        };
        let mut offsets: Vec<u32> = self
            .blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter_map(|&i| {
                let Op::Call(f, args) = &self.insts[i as usize].op else {
                    return None;
                };
                if !self.funcs[*f as usize]
                    .name
                    .starts_with("dx.op.rawBufferLoad")
                    || args.get(1) != Some(&handle)
                {
                    return None;
                }
                let mut byte_arg = *args.get(2)?;
                if let V::Inst(clamp_id) = byte_arg
                    && let Op::Call(cf, cargs) = &self.insts[clamp_id as usize].op
                    && self.funcs[*cf as usize].name == "dx.op.binary.i32"
                    && cargs.len() == 3
                    && self.int_k(cargs[0]).is_some_and(|(_, op)| op == 40)
                    && self.int_k(cargs[2]).is_some_and(|(_, m)| m == 0x7fff_ffc0)
                {
                    byte_arg = cargs[1];
                }
                if byte_arg == base_byte {
                    return Some(0);
                }
                let V::Inst(add_id) = byte_arg else {
                    return None;
                };
                match self.insts[add_id as usize].op {
                    Op::Bin(Bin::Add, a, b, _) if a == base_byte => {
                        self.int_k(b).map(|(_, v)| v as u32)
                    }
                    Op::Bin(Bin::Add, a, b, _) if b == base_byte => {
                        self.int_k(a).map(|(_, v)| v as u32)
                    }
                    _ => None,
                }
            })
            .collect();
        offsets.sort_unstable();
        offsets.dedup();
        (entry_lshr5, offsets)
    }

    /// `x` where `v` is the first lane's read of `x` (`larpcity/larp` #1635, GPL-3.0-or-later).
    fn first_lane_of(&self, v: V) -> Option<V> {
        let V::Inst(i) = v else { return None };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        match &args[..] {
            &[op, x]
                if self.funcs[*f as usize]
                    .name
                    .starts_with("dx.op.waveReadLaneFirst.")
                    && self.int_k(op) == Some((32, 118)) =>
            {
                Some(x)
            }
            _ => None,
        }
    }

    /// Whether `v` is the estimate `uint(2^32 * (1 / float(d)))` that the title's integer
    /// divisions start from. Its factor is a little below 2^32 (`0x4F7FFFFE`) or 2^32 itself.
    fn divide_estimate(&self, mut v: V) -> bool {
        while let V::Inst(i) = v {
            match &self.insts[i as usize].op {
                Op::Cast(Cast::Bitcast | Cast::FpToUi, x) => v = *x,
                // the legacy multiply: 0 where a factor is 0
                Op::Select(_, zero, x) if self.float_k(*zero) == Some(0.0) => v = *x,
                Op::Bin(Bin::Mul, a, b, _) => {
                    return [*a, *b].into_iter().any(|k| {
                        self.float_k(k).is_some_and(|k| matches!(k.to_bits(), 0x4F7F_FFFE | 0x4F80_0000))
                    });
                }
                _ => return false,
            }
        }
        false
    }

    /// Whether `h` is a handle annotated as a raw buffer the program cannot
    /// write through it (kind 11, without the UAV bit).
    fn read_only_raw(&self, h: Option<V>) -> bool {
        let Some(V::Inst(h)) = h else { return false };
        let Op::Call(f, args) = &self.insts[h as usize].op else {
            return false;
        };
        let Some(&V::Const(props)) = args.get(2) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
            return false;
        };
        self.funcs[*f as usize].name == "dx.op.annotateHandle"
            && fields
                .first()
                .is_some_and(|&k| self.int_k(V::Const(k)) == Some((32, 11)))
    }

    /// Whether `h` is a read-only typed-buffer SRV handle (annotated kind 10 without
    /// the UAV bit `0x1000`, a bound SRV `ResBind` of class 0, or any non-UAV handle
    /// when the module performs no buffer stores or atomics).
    fn read_only_typed_buffer(&self, h: Option<V>, no_buffer_stores: bool) -> bool {
        let Some(h) = h else { return false };
        let V::Inst(hid) = h else {
            return no_buffer_stores;
        };
        let Op::Call(f, args) = &self.insts[hid as usize].op else {
            return no_buffer_stores;
        };
        match self.funcs[*f as usize].name.as_str() {
            "dx.op.annotateHandle" => {
                let Some(&V::Const(props)) = args.get(2) else {
                    return false;
                };
                let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
                    return false;
                };
                let Some((32, k)) = fields.first().and_then(|&c| self.int_k(V::Const(c))) else {
                    return false;
                };
                (k & 0x1000) == 0 && ((k & 0xff) == 10 || no_buffer_stores)
            }
            "dx.op.createHandleFromBinding" => {
                let Some(&V::Const(bind)) = args.get(1) else {
                    return no_buffer_stores;
                };
                let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
                    return no_buffer_stores;
                };
                fields
                    .get(3)
                    .and_then(|&c| self.int_k(V::Const(c)))
                    .is_some_and(|(_, cls)| cls == 0)
            }
            _ => no_buffer_stores,
        }
    }

    /// Whether `REVIVE_WAVE_UNIFORM_OPT` is on for this module, and whether
    /// its host is NVIDIA's.
    pub(super) fn wave_uniform_mode(&self) -> (bool, bool) {
        self.wave_uniform
            .unwrap_or_else(|| (wave_uniform_opt(), crate::emit::lower::host_nvidia()))
    }

    /// Loop-aware wave-uniformity analysis for [`Module::guard_material_work`].
    pub(super) fn wave_uniformity(&self) -> WaveUniform {
        let nb = self.blocks.len();
        if nb == 0 {
            return WaveUniform {
                uni: vec![false; self.insts.len()],
                block_of: vec![usize::MAX; self.insts.len()],
                loops_of: Vec::new(),
                loops: Vec::new(),
                apart: Vec::new(),
            };
        }
        let u = self.wave_uniform();
        let mut loops_of: Vec<Vec<u32>> = vec![Vec::new(); nb];
        for (l, inside) in u.loops.iter().enumerate() {
            for (b, &in_l) in inside.iter().enumerate() {
                if in_l {
                    loops_of[b].push(l as u32);
                }
            }
        }
        WaveUniform {
            uni: u.uni,
            block_of: u.block_of,
            loops_of,
            loops: u.loops,
            apart: u.parted,
        }
    }

    /// Exact SRV reads only. Explicit LOD/texel addressing does not depend
    /// on derivatives or wave membership.
    pub(super) fn material_read(&self, id: u32) -> Option<(u32, &[V])> {
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return None;
        };
        let op = self.funcs[*f as usize]
            .name
            .strip_prefix("dx.op.")?
            .split('.')
            .next()?;
        if !matches!(
            op,
            "textureLoad" | "sampleLevel" | "sampleCmpLevelZero" | "bufferLoad"
        ) {
            return None;
        }
        let [_, _, V::Const(props)] = self.call_args(*args.get(1)?, "dx.op.annotateHandle")? else {
            return None;
        };
        let Const::Aggregate(words) = &self.consts[*props as usize].1 else {
            return None;
        };
        // Exclude UAV/ROV/coherent properties, raw and structured buffers.
        matches!(self.int_k(V::Const(*words.first()?)), Some((32, 1..=7 | 9 | 10)))
            .then_some((*f, args))
    }

    /// Computes exact input-to-output scalar dependencies for VS/PS graphics
    /// stages (`REVIVE_EXACT_VIEW_ID`).
    pub(crate) fn view_id_deps(
        &self,
        inputs: &[crate::emit::container::SigElement],
        outputs: &[crate::emit::container::SigElement],
        ni: u32,
        no: u32,
    ) -> Option<Vec<u128>> {
        if !exact_view_id() || ni == 0 || no == 0 || ni > 128 || no > 128 || self.blocks.is_empty()
        {
            return None;
        }
        let nb = self.blocks.len();
        let reached = self.reached();
        let exit = nb;
        let words = (nb + 1).div_ceil(64);
        let bit_get = |bits: &[u64], idx: usize| (bits[idx / 64] >> (idx % 64)) & 1 != 0;
        let bit_set = |bits: &mut [u64], idx: usize| bits[idx / 64] |= 1u64 << (idx % 64);

        let mut rpreds: Vec<Vec<usize>> = vec![Vec::new(); nb + 1];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            let succs = successors(blk.term);
            if succs.is_empty() {
                rpreds[exit].push(b);
            } else {
                for &s in &*succs {
                    if s < nb && reached[s] {
                        rpreds[s].push(b);
                    }
                }
            }
        }
        let mut exit_reach = vec![false; nb + 1];
        let mut stack = vec![exit];
        exit_reach[exit] = true;
        while let Some(cur) = stack.pop() {
            for &p in &rpreds[cur] {
                if !exit_reach[p] {
                    exit_reach[p] = true;
                    stack.push(p);
                }
            }
        }

        let mut pdom = vec![vec![!0u64; words]; nb + 1];
        pdom[exit].fill(0);
        bit_set(&mut pdom[exit], exit);
        let mut tmp = vec![0u64; words];
        loop {
            let mut changed = false;
            for b in (0..nb).rev() {
                if !exit_reach[b] {
                    continue;
                }
                let succs = successors(self.blocks[b].term);
                let mut first = true;
                if succs.is_empty() {
                    tmp.copy_from_slice(&pdom[exit]);
                    first = false;
                } else {
                    for &s in &*succs {
                        if s < nb && exit_reach[s] {
                            if first {
                                tmp.copy_from_slice(&pdom[s]);
                                first = false;
                            } else {
                                for k in 0..words {
                                    tmp[k] &= pdom[s][k];
                                }
                            }
                        }
                    }
                }
                if first {
                    continue;
                }
                bit_set(&mut tmp, b);
                if tmp != pdom[b] {
                    pdom[b].copy_from_slice(&tmp);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let mut ctrl_targets: Vec<Vec<usize>> = vec![Vec::new(); nb];
        let mut visited = vec![false; nb];
        let mut q = Vec::new();
        for b in 0..nb {
            if !reached[b] {
                continue;
            }
            let Some(Term::CondBr(_, t, f)) = self.blocks[b].term else {
                continue;
            };
            if t == f {
                continue;
            }
            visited.fill(false);
            q.clear();
            for s in [t, f] {
                if s < nb
                    && reached[s]
                    && !visited[s]
                    && !(exit_reach[b] && s != b && bit_get(&pdom[b], s))
                {
                    visited[s] = true;
                    q.push(s);
                }
            }
            let mut head = 0;
            while head < q.len() {
                let x = q[head];
                head += 1;
                for &s in &*successors(self.blocks[x].term) {
                    if s < nb
                        && reached[s]
                        && !visited[s]
                        && !(exit_reach[b] && s != b && bit_get(&pdom[b], s))
                    {
                        visited[s] = true;
                        q.push(s);
                    }
                }
            }
            ctrl_targets[b].extend_from_slice(&q);
        }

        let all_in: u128 = if ni == 128 { u128::MAX } else { (1u128 << ni) - 1 };
        let elem_mask = |el: &crate::emit::container::SigElement, limit: u32| -> u128 {
            let Some(r) = el.row else { return 0 };
            let mut m = 0u128;
            for c in 0..u32::from(el.cols) {
                let idx = r * 4 + u32::from(el.col) + c;
                if idx < limit {
                    m |= 1u128 << idx;
                }
            }
            m
        };
        let input_bits = |sig_v: V, row_v: V, col_v: V| -> u128 {
            let Some(sig_id) = self.int_value(sig_v).and_then(|v| usize::try_from(v).ok()) else {
                return all_in;
            };
            let Some(el) = inputs.get(sig_id) else {
                return all_in;
            };
            let Some(base_row) = el.row else {
                return 0;
            };
            if let (Some(r), Some(c)) = (self.int_value(row_v), self.int_value(col_v))
                && let (Ok(r), Ok(c)) = (u32::try_from(r), u32::try_from(c))
            {
                let idx = (base_row + r) * 4 + u32::from(el.col) + c;
                if idx < ni {
                    return 1u128 << idx;
                }
            }
            elem_mask(el, ni)
        };

        #[derive(Clone, Copy)]
        enum DepCall {
            None,
            Input,
            Discard,
            CrossLane,
            StoreOutput,
        }
        let call_dep: Vec<DepCall> = self
            .funcs
            .iter()
            .map(|f| {
                let name = f.name.strip_prefix("dx.op.").unwrap_or(f.name.as_str());
                if name.starts_with("loadInput.")
                    || name.starts_with("attributeAtVertex.")
                    || name.starts_with("evalSnapped.")
                    || name.starts_with("evalSampleIndex.")
                    || name.starts_with("evalCentroid.")
                {
                    DepCall::Input
                } else if name == "discard" {
                    DepCall::Discard
                } else if name.starts_with("storeOutput.") {
                    DepCall::StoreOutput
                } else if name.starts_with("wave")
                    || name.starts_with("quad")
                    || name.starts_with("deriv")
                    || name.starts_with("sample.")
                    || name.starts_with("sampleBias.")
                    || name.starts_with("sampleCmp.")
                    || name == "calculateLOD"
                {
                    DepCall::CrossLane
                } else {
                    DepCall::None
                }
            })
            .collect();

        let mut inst_dep = vec![0u128; self.insts.len()];
        let mut block_ctrl = vec![0u128; nb];
        let mut mem_dep = 0u128;
        let mut global_dep = 0u128;

        loop {
            let mut changed = false;
            for b in 0..nb {
                if !reached[b] {
                    continue;
                }
                for &p in &self.blocks[b].phis {
                    let mut d = inst_dep[p as usize];
                    if let Op::Phi(arms) = &self.insts[p as usize].op {
                        for &(v, pred_b) in arms {
                            if let V::Inst(idx) = v {
                                d |= inst_dep[idx as usize];
                            }
                            if pred_b < nb {
                                d |= block_ctrl[pred_b];
                            }
                        }
                    }
                    if d != inst_dep[p as usize] {
                        inst_dep[p as usize] = d;
                        changed = true;
                    }
                }
                let ctrl = block_ctrl[b];
                for &i in &self.blocks[b].body {
                    let inst = &self.insts[i as usize];
                    let mut d = inst_dep[i as usize];
                    for_each_operand(&inst.op, |v| {
                        if let V::Inst(idx) = v {
                            d |= inst_dep[idx as usize];
                        }
                    });
                    match &inst.op {
                        Op::Store(..) => {
                            let next = mem_dep | d | ctrl;
                            if next != mem_dep {
                                mem_dep = next;
                                changed = true;
                            }
                        }
                        Op::Load(..) => {
                            d |= mem_dep;
                        }
                        Op::Call(f, args) => match call_dep[*f as usize] {
                            DepCall::Input => {
                                if args.len() >= 4 {
                                    d |= input_bits(args[1], args[2], args[3]);
                                } else {
                                    d |= all_in;
                                }
                            }
                            DepCall::Discard => {
                                let next = global_dep | d | ctrl;
                                if next != global_dep {
                                    global_dep = next;
                                    changed = true;
                                }
                            }
                            DepCall::CrossLane => {
                                d |= ctrl;
                            }
                            DepCall::None if self.is_derivative_call(*f, args) => {
                                d |= ctrl;
                            }
                            DepCall::StoreOutput | DepCall::None => {}
                        },
                        _ => {}
                    }
                    if d != inst_dep[i as usize] {
                        inst_dep[i as usize] = d;
                        changed = true;
                    }
                }
                if let Some(Term::CondBr(cond, _, _)) = self.blocks[b].term {
                    let mut cd = ctrl;
                    if let V::Inst(idx) = cond {
                        cd |= inst_dep[idx as usize];
                    }
                    if cd != 0 {
                        for &target in &ctrl_targets[b] {
                            let next = block_ctrl[target] | cd;
                            if next != block_ctrl[target] {
                                block_ctrl[target] = next;
                                changed = true;
                            }
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }

        let mut out_dep = vec![0u128; no as usize];
        for b in 0..nb {
            if !reached[b] {
                continue;
            }
            let base = block_ctrl[b] | global_dep;
            for &i in &self.blocks[b].body {
                let Op::Call(f, args) = &self.insts[i as usize].op else {
                    continue;
                };
                if !matches!(call_dep[*f as usize], DepCall::StoreOutput) || args.len() < 5 {
                    continue;
                }
                let mut d = base;
                for &v in &args[1..5] {
                    if let V::Inst(idx) = v {
                        d |= inst_dep[idx as usize];
                    }
                }
                let Some(sig_id) = self.int_value(args[1]).and_then(|v| usize::try_from(v).ok())
                else {
                    for slot in &mut out_dep {
                        *slot |= d;
                    }
                    continue;
                };
                let Some(el) = outputs.get(sig_id) else {
                    for slot in &mut out_dep {
                        *slot |= d;
                    }
                    continue;
                };
                let Some(base_row) = el.row else {
                    continue;
                };
                if let (Some(r), Some(c)) = (self.int_value(args[2]), self.int_value(args[3]))
                    && let (Ok(r), Ok(c)) = (u32::try_from(r), u32::try_from(c))
                {
                    let out_idx = (base_row + r) * 4 + u32::from(el.col) + c;
                    if (out_idx as usize) < out_dep.len() {
                        out_dep[out_idx as usize] |= d;
                    }
                } else {
                    let mask = elem_mask(el, no);
                    for (o, slot) in out_dep.iter_mut().enumerate() {
                        if (mask >> o) & 1 != 0 {
                            *slot |= d;
                        }
                    }
                }
            }
        }

        let mut in_to_out = vec![0u128; ni as usize];
        for (o, &in_mask) in out_dep.iter().enumerate() {
            let mut m = in_mask;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                if i < in_to_out.len() {
                    in_to_out[i] |= 1u128 << o;
                }
                m &= m - 1;
            }
        }
        Some(in_to_out)
    }

    /// [`FOLD`]: which values are one value in every lane of the host wave
    /// that has them (`larpcity/larp` #1635, GPL-3.0-or-later).
    fn wave_uniform(&self) -> Uniform<'_> {
        let n = self.blocks.len();
        let tree = self.dominator_tree();
        let no_buffer_stores = !self.stores_to_buffers(&tree.order);
        let mut block_of = vec![usize::MAX; self.insts.len()];
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                block_of[i as usize] = b;
            }
        }
        let uni = block_of.iter().map(|&b| b != usize::MAX).collect();
        let mut u = Uniform {
            m: self,
            no_buffer_stores,
            block_of,
            preds: tree.preds,
            idom: tree.idom,
            loops: Vec::new(),
            parted: Vec::new(),
            uni,
        };
        for &h in &tree.order {
            let latches: Vec<usize> = u.preds[h]
                .iter()
                .copied()
                .filter(|&p| u.dominates(h, p))
                .collect();
            if latches.is_empty() {
                continue;
            }
            let mut body = vec![false; n];
            body[h] = true;
            let mut stack = latches;
            while let Some(x) = stack.pop() {
                if !body[x] {
                    body[x] = true;
                    stack.extend(&u.preds[x]);
                }
            }
            u.loops.push(body);
        }
        u.parted = vec![false; u.loops.len()];
        loop {
            let mut changed = false;
            for i in 0..self.insts.len() {
                if u.uni[i] && !u.op(i as u32) {
                    u.uni[i] = false;
                    changed = true;
                }
            }
            for l in 0..u.loops.len() {
                if !u.parted[l] && (0..n).any(|x| u.loops[l][x] && u.lane_branch(x).is_some()) {
                    u.parted[l] = true;
                    changed = true;
                }
            }
            if !changed {
                return u;
            }
        }
    }

    /// [`FOLD`]: see [`Module::wave_uniform`]. Preserves `dx.op.getDimensions` heap handles
    /// and pinned AMD `heap_first_lane` wave reads (`Androtim/MiniXS` #660 RX 9000 guard).
    /// Heap creation carries the non-uniform bit. The annotation adds resource properties.
    fn fold_uniform_wave_reads(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        // Protect `createHandleFromHeap` handles feeding `dx.op.getDimensions`:
        // AMD's `amdxc64` crashes (null read at 0x8) if `getDimensions` shares a uniform
        // heap handle with buffer loads, so its non-uniform mark must never be stripped.
        // Walk live block instructions only: detached dead instructions are not
        // renumbered by `drop_unused_functions()` and may hold stale function indices.
        let mut size_handles = vec![false; self.insts.len()];
        for blk in &self.blocks {
            for &id in blk.phis.iter().chain(&blk.body) {
                if let Op::Call(f, args) = &self.insts[id as usize].op
                    && self.funcs[*f as usize].name.starts_with("dx.op.getDimensions")
                    && let Some(&V::Inst(h)) = args.get(1)
                {
                    let h = h as usize;
                    size_handles[h] = true;
                    if let Op::Call(af, aargs) = &self.insts[h].op
                        && self.funcs[*af as usize].name == "dx.op.annotateHandle"
                        && let Some(&V::Inst(raw)) = aargs.get(1)
                    {
                        size_handles[raw as usize] = true;
                    }
                }
            }
        }
        let (repl, heap) = {
            let u = self.wave_uniform();
            let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
            let mut heap = Vec::new();
            for (i, &b) in u.block_of.iter().enumerate() {
                let Op::Call(f, args) = &self.insts[i].op else {
                    continue;
                };
                if b == usize::MAX {
                    continue;
                }
                if !self.keep_first_lane
                    && let Some(x) = self.first_lane_of(V::Inst(i as u32))
                    && !self.pinned_wave_reads.contains(&(i as u32))
                    && u.is_u(x, b)
                    && !(self.keep_divide_estimates && self.divide_estimate(x))
                {
                    repl[i] = Some(x);
                } else if !self.keep_non_uniform
                    && self.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                    && !size_handles[i]
                    && let &[_, index, _, per_lane] = &args[..]
                    && self.int_k(per_lane) == Some((1, 1))
                    && u.is_u(index, b)
                {
                    heap.push(i);
                }
            }
            (repl, heap)
        };
        let no = self.bool(false);
        for &i in &heap {
            if let Op::Call(_, args) = &mut self.insts[i].op {
                args[3] = no;
            }
        }
        if repl.iter().all(Option::is_none) {
            return !heap.is_empty();
        }
        let (blocks, insts) = (&mut self.blocks, &mut self.insts);
        for blk in blocks.iter_mut() {
            blk.body.retain(|&i| repl[i as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        for blk in blocks.iter() {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// If `v` is `xor x, true` (boolean negation), returns `Some(x)`.
    pub(super) fn bool_not(&self, v: V) -> Option<V> {
        let V::Inst(xi) = v else { return None };
        let Op::Bin(Bin::Xor, x, y, _) = self.insts[xi as usize].op else {
            return None;
        };
        if self.int_k(y) == Some((1, 1)) {
            Some(x)
        } else if self.int_k(x) == Some((1, 1)) {
            Some(y)
        } else {
            None
        }
    }

    /// The constant `x` of the integer type `ty`, kept sign-extended as
    /// [`Module::i32`] and [`Module::bool`] keep theirs.
    fn k(&mut self, ty: Ty, bits: u32, x: u64) -> V {
        self.int_const(ty, signed(bits, x & mask(bits)))
    }

    /// The value `fcmp a, b` compares with ±0.0, where the other operand is that constant.
    pub(super) fn zero_tested(&self, a: V, b: V) -> Option<V> {
        if self.float_k(b).is_some_and(|k| k == 0.0) {
            Some(a)
        } else if self.float_k(a).is_some_and(|k| k == 0.0) {
            Some(b)
        } else {
            None
        }
    }

    /// Whether `fcmp oeq x, ±0.0` is provably `false` under both FTZ and keep-denorm:
    /// `x` is never `±0.0` and never `±denormal` (normals, `±Inf`, and `NaN` all satisfy
    /// `fcmp oeq x, ±0.0 == false` in every denormal mode).
    pub(super) fn is_never_oeq_zero_f32(&self, x: V) -> bool {
        self.is_never_oeq_zero_f32_rec(x, 4, &mut Vec::new())
    }

    fn is_never_oeq_zero_f32_rec(&self, x: V, depth: u32, visiting: &mut Vec<u32>) -> bool {
        if let Some(k) = self.float_k(x) {
            return k != 0.0 && !k.is_subnormal();
        }
        if self.is_provably_nonzero_finite_f32(x)
            || self.is_pos_normal_or_inf_or_nan_f32(x)
            || self
                .f32_lo(x, super::RANGE_DEPTH, &mut Vec::new())
                .is_some_and(|lo| lo >= f64::from(f32::MIN_POSITIVE))
            || self
                .f32_hi(x, super::RANGE_DEPTH, &mut Vec::new())
                .is_some_and(|hi| hi <= -f64::from(f32::MIN_POSITIVE))
        {
            return true;
        }
        let Some((xi, next)) = self.f32_inst(x, depth) else {
            return false;
        };
        match &self.insts[xi as usize].op {
            Op::Cast(Cast::Bitcast, inner) => {
                if let Some(f) = self.float_source(*inner) {
                    return self.is_never_oeq_zero_f32_rec(f, next, visiting);
                }
                if let Some(ks) = self.fact_choices(*inner) {
                    return ks.iter().all(|k| *k != 0.0 && !k.is_subnormal());
                }
                if let Some((phi_id, arms)) = self.fact_f32_arms(*inner, visiting) {
                    if let Some(pid) = phi_id {
                        visiting.push(pid);
                    }
                    let all = arms
                        .into_iter()
                        .all(|a| self.is_never_oeq_zero_f32_rec(a, next, visiting));
                    if phi_id.is_some() {
                        visiting.pop();
                    }
                    return all;
                }
                false
            }
            Op::Select(_, a, b) => {
                self.is_never_oeq_zero_f32_rec(*a, next, visiting)
                    && self.is_never_oeq_zero_f32_rec(*b, next, visiting)
            }
            Op::Phi(inc) => {
                if inc.is_empty() || visiting.contains(&xi) {
                    return false;
                }
                visiting.push(xi);
                let all = inc
                    .iter()
                    .all(|&(val, _)| self.is_never_oeq_zero_f32_rec(val, next, visiting));
                visiting.pop();
                all
            }
            Op::Bin(Bin::Sub, a, b, _) if self.float_k(*a).is_some_and(|k| k == 0.0) => {
                self.is_never_oeq_zero_f32_rec(*b, next, visiting)
            }
            Op::Bin(Bin::Mul, a, b, _) => {
                (self.float_k(*a).is_some_and(|k| k.abs() >= 1.0)
                    && self.is_never_oeq_zero_f32_rec(*b, next, visiting))
                    || (self.float_k(*b).is_some_and(|k| k.abs() >= 1.0)
                        && self.is_never_oeq_zero_f32_rec(*a, next, visiting))
            }
            Op::Bin(Bin::SDiv, num, y, _) => {
                let lo_num = if let Some(k) = self.float_k(*num) {
                    k.is_normal().then(|| f64::from(k.abs()))
                } else if let Some(lo) = self
                    .f32_lo(*num, super::RANGE_DEPTH, &mut Vec::new())
                    .filter(|&lo| lo >= f64::from(f32::MIN_POSITIVE))
                {
                    Some(lo)
                } else {
                    self.f32_hi(*num, super::RANGE_DEPTH, &mut Vec::new())
                        .filter(|&hi| hi <= -f64::from(f32::MIN_POSITIVE))
                        .map(|hi| -hi)
                };
                let Some(lo_num) = lo_num else {
                    return false;
                };
                if self.float_k(*y).is_some_and(f32::is_nan) {
                    return true;
                }
                let max_y = self
                    .float_k(*y)
                    .filter(|k| k.is_finite())
                    .map(|k| f64::from(k.abs()))
                    .or_else(|| self.f32_abs(*y, super::RANGE_DEPTH, &mut Vec::new()));
                max_y.is_some_and(|my| {
                    my <= super::DIV_MAX_DIVISOR
                        && (lo_num >= 1.0
                            || my == 0.0
                            || (lo_num / my) * super::ROUND_DOWN >= f64::from(f32::MIN_POSITIVE))
                })
            }
            Op::Call(..) => match self.dx_call(xi) {
                // `fabs(y)` and `sqrt(y)` preserve never-`oeq ±0.0`:
                // `sqrt(<0) = NaN`, `sqrt(+Inf) = +Inf`, `sqrt(>= MIN_POSITIVE) >= 2^-63`.
                Some(("dx.op.unary.f32", 6 | 24, &[y])) => {
                    self.is_never_oeq_zero_f32_rec(y, next, visiting)
                }
                // `rsqrt(y)` can yield `±0.0` only when `y == +Inf`.
                Some(("dx.op.unary.f32", 25, &[y])) => {
                    self.f32_hi(y, super::RANGE_DEPTH, &mut Vec::new())
                        .is_some()
                        || self
                            .float_k(y)
                            .is_some_and(|k| k.is_nan() || k < f32::INFINITY)
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// The zero tests `legacy_mul` (`emit::lower`) needs, for its `select(c, +0.0, x * y)`
    /// with `c` either `x == 0 || y == 0` or (one test folded away) a test of `x` or `y`.
    /// Below, `never_zero` is [`Module::is_never_oeq_zero_f32`] (never ±0 or a denormal;
    /// `±Inf` and `NaN` included) and `nonneg` is [`Module::is_provably_nonneg_f32`] with
    /// [`Module::is_provably_finite_f32`] (+0 or a finite positive normal). Each case is
    /// exact for every input whether the compare and the multiply flush denormals or not:
    ///
    /// - Identical factor `x == y`: `(±0)^2` and `(±denorm)^2` both round to exact `+0.0`
    ///   in every denormal mode, and everywhere else the legacy product is `x * x`.
    /// - A tested factor that is `never_zero`: its test is false, so a lone test leaves the
    ///   product (NaN and ±Inf included: they come from the same `fmul`), and in `a || b`
    ///   only the other test is left.
    /// - Both factors non-negative finite: a test is true only for +0 (no denormals, no -0),
    ///   and +0 × a finite non-negative is +0, the select's value; otherwise both are positive
    ///   normals and the select is the product.
    /// - One factor never `-0.0` or `±denormal` ([`Module::is_no_negzero_or_denorm_f32`],
    ///   e.g. `UiToFp`/`SiToFp` or an acyclic phi/select of them) and the other a finite
    ///   positive normal (`nonneg && nonzero_finite`): the latter never tests zero, and when
    ///   the former tests zero it is exact `+0.0`, whose product with a finite positive
    ///   normal is exact `+0.0`.
    ///
    /// Not taken (exact only under TEQUILA's `host_fast` setting): finite × finite
    /// (-1 × +0 is -0, `legacy_mul` gives +0); one normal factor dropping both tests (the
    /// other can be ±0 or ±Inf); a finite factor dropping its own test (+0 × negative).
    ///
    /// Ported from neon-agi/tequila `3b383a4`.
    pub(super) fn legacy_mul_guard(&self, c: V, x: V, y: V) -> LegacyGuard {
        let tested = |v: V| {
            let V::Inst(ci) = v else { return None };
            let Op::Cmp(pred::OEQ, p, q) = self.insts[ci as usize].op else {
                return None;
            };
            self.zero_tested(p, q)
        };
        let never_zero = |v: V| self.is_never_oeq_zero_f32(v);
        let nonneg = |v: V| self.is_provably_nonneg_f32(v) && self.is_provably_finite_f32(v);
        let pos_normal_finite =
            |v: V| self.is_provably_nonneg_f32(v) && self.is_provably_nonzero_finite_f32(v);
        let scaled_exact = (self.is_no_negzero_or_denorm_f32(x) && pos_normal_finite(y))
            || (self.is_no_negzero_or_denorm_f32(y) && pos_normal_finite(x));
        if let Some(z) = tested(c)
            && (z == x || z == y)
        {
            if x == y || never_zero(z) || (nonneg(x) && nonneg(y)) || scaled_exact {
                return LegacyGuard::Product;
            }
            return LegacyGuard::Keep;
        }
        if let V::Inst(oi) = c
            && let Op::Bin(Bin::Or, c1, c2, _) = self.insts[oi as usize].op
            && let (Some(z1), Some(z2)) = (tested(c1), tested(c2))
            && ((z1 == x && z2 == y) || (z1 == y && z2 == x))
        {
            if x == y || (nonneg(x) && nonneg(y)) || scaled_exact {
                return LegacyGuard::Product;
            }
            let (n1, n2) = (never_zero(z1), never_zero(z2));
            return if n1 && n2 {
                LegacyGuard::Product
            } else if n1 {
                LegacyGuard::Only(c2)
            } else if n2 {
                LegacyGuard::Only(c1)
            } else {
                LegacyGuard::Keep
            };
        }
        LegacyGuard::Keep
    }

    /// The value instruction `i` is known to have without it, if any: a
    /// constant or an earlier value. May instead give `i` simpler operands
    /// (`changed` says so).
    fn simplify(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        let ty = self.insts[i as usize].ty;
        match self.insts[i as usize].op {
            Op::Bin(op, a, b, _) => {
                // Floats: `x + 0.0`, `x * 1.0` and the like are not `x` for
                // every `x` (a negative zero, a signalling NaN).
                let bits = self.int_bits(ty)?;
                let (ka, kb) = (self.int_k(a).map(|k| k.1), self.int_k(b).map(|k| k.1));
                let all = mask(bits);
                if let (Some(x), Some(y)) = (ka, kb) {
                    // A shift by the width or more and a division by zero
                    // have no defined result: left as they are.
                    let amount = u32::try_from(y).ok().filter(|&y| y < bits);
                    let r = match op {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Sub => x.wrapping_sub(y),
                        Bin::Mul => x.wrapping_mul(y),
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        Bin::Shl => x << amount?,
                        Bin::LShr => x >> amount?,
                        Bin::AShr => (signed(bits, x) >> amount?) as u64,
                        Bin::UDiv if y != 0 => x / y,
                        Bin::URem if y != 0 => x % y,
                        _ => return None,
                    };
                    return Some(self.k(ty, bits, r));
                }
                let direct = match (op, ka, kb) {
                    (
                        Bin::Add | Bin::Sub | Bin::Or | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                        _,
                        Some(0),
                    ) => Some(a),
                    (Bin::Add | Bin::Or | Bin::Xor, Some(0), _) => Some(b),
                    (Bin::Mul | Bin::UDiv, _, Some(1)) => Some(a),
                    (Bin::Mul, Some(1), _) => Some(b),
                    (Bin::Mul | Bin::And, _, Some(0)) => Some(b),
                    (Bin::Mul | Bin::And, Some(0), _) => Some(a),
                    (Bin::And, _, Some(m)) if m == all => Some(a),
                    (Bin::And, Some(m), _) if m == all => Some(b),
                    (Bin::Or, _, Some(m)) if m == all => Some(b),
                    (Bin::Or, Some(m), _) if m == all => Some(a),
                    (Bin::And | Bin::Or, _, _) if a == b => Some(a),
                    (Bin::Sub | Bin::Xor, _, _) if a == b => Some(self.k(ty, bits, 0)),
                    _ => None,
                };
                if direct.is_some() {
                    return direct;
                }
                // After a waterfall matches all of EXEC, the remaining mask is
                // EXEC & ~EXEC. EXEC itself can still be a loop phi.
                if op == Bin::And {
                    let is_complement = |value, other| {
                        matches!(self.op_of(other), Some(&Op::Bin(Bin::Xor, x, y, _))
                            if (value == x && self.int_k(y) == Some((bits, all)))
                                || (value == y && self.int_k(x) == Some((bits, all))))
                    };
                    if is_complement(a, b) || is_complement(b, a) {
                        return Some(self.k(ty, bits, 0));
                    }
                }
                // Collapse nested constant additions and subtractions:
                // `(x + c1) + c2 -> x + (c1 + c2)` (and `Sub` equivalents).
                if matches!(op, Bin::Add | Bin::Sub)
                    && let Some((inner_v, c2, neg2)) = match (op, ka, kb) {
                        (Bin::Add, None, Some(c)) => Some((a, c, false)),
                        (Bin::Add, Some(c), None) => Some((b, c, false)),
                        (Bin::Sub, None, Some(c)) => Some((a, c, true)),
                        _ => None,
                    }
                    && let V::Inst(inner_id) = inner_v
                    && let Op::Bin(inner_op, x, y, 0) = self.insts[inner_id as usize].op
                    && matches!(inner_op, Bin::Add | Bin::Sub)
                {
                    let inner_const = match (inner_op, self.int_k(x), self.int_k(y)) {
                        (Bin::Add, None, Some((_, c1))) => Some((x, c1, false)),
                        (Bin::Add, Some((_, c1)), None) => Some((y, c1, false)),
                        (Bin::Sub, None, Some((_, c1))) => Some((x, c1, true)),
                        _ => None,
                    };
                    if let Some((base, c1, neg1)) = inner_const {
                        let s1 = if neg1 { 0u64.wrapping_sub(c1) } else { c1 };
                        let s2 = if neg2 { 0u64.wrapping_sub(c2) } else { c2 };
                        let sum = s1.wrapping_add(s2) & all;
                        if sum == 0 {
                            return Some(base);
                        }
                        let ck = self.k(ty, bits, sum);
                        self.insts[i as usize].op = Op::Bin(Bin::Add, base, ck, 0);
                        *changed = true;
                        return None;
                    }
                }
                // Collapse nested constant shifts of the same direction when the
                // combined shift stays strictly below the bit width:
                // `(x << s1) << s2 -> x << (s1 + s2)`, etc.
                if matches!(op, Bin::Shl | Bin::LShr | Bin::AShr)
                    && let Some(s2) = kb
                    && s2 < u64::from(bits)
                    && let V::Inst(inner_id) = a
                    && let Op::Bin(inner_op, base, y, 0) = self.insts[inner_id as usize].op
                    && inner_op == op
                    && let Some((_, s1)) = self.int_k(y)
                    && s1 < u64::from(bits)
                {
                    let total = s1 + s2;
                    if total < u64::from(bits) {
                        let ck = self.k(ty, bits, total);
                        self.insts[i as usize].op = Op::Bin(op, base, ck, 0);
                        *changed = true;
                        return None;
                    }
                }
                // `x & k == x` when every bit cleared by `k` within `x`'s possible range is
                // already provably zero (from shifts, masks, or alignment).
                if op == Bin::And
                    && let Some((x, k)) = match (ka, kb) {
                        (None, Some(k)) => Some((a, k)),
                        (Some(k), None) => Some((b, k)),
                        _ => None,
                    }
                {
                    let max = self.unsigned_max(x, bits, 6);
                    let possible = u64::MAX.checked_shr(max.leading_zeros()).unwrap_or(0);
                    let cleared = possible & !k;
                    let count = u64::BITS - cleared.leading_zeros();
                    if self.low_bits_zero(x, count, 4) {
                        return Some(x);
                    }
                }
                // Collapse nested constant bitmasks: `(x & m1) & m2 -> x & (m1 & m2)`
                // and redundant constant OR masks: `(x | m1) | m2 -> x | m1` when `(m1 | m2) == m1`.
                if matches!(op, Bin::And | Bin::Or)
                    && let Some((inner_v, m2)) = match (ka, kb) {
                        (None, Some(m)) => Some((a, m)),
                        (Some(m), None) => Some((b, m)),
                        _ => None,
                    }
                    && let V::Inst(inner_id) = inner_v
                    && let Op::Bin(inner_op, x, y, 0) = self.insts[inner_id as usize].op
                    && inner_op == op
                {
                    let inner_const = match (self.int_k(x), self.int_k(y)) {
                        (None, Some((_, m1))) => Some((x, m1)),
                        (Some((_, m1)), None) => Some((y, m1)),
                        _ => None,
                    };
                    if let Some((base, m1)) = inner_const {
                        if op == Bin::And {
                            let combined = m1 & m2;
                            if combined == 0 {
                                return Some(self.k(ty, bits, 0));
                            }
                            if combined == m1 {
                                return Some(inner_v);
                            }
                            let ck = self.k(ty, bits, combined);
                            self.insts[i as usize].op = Op::Bin(Bin::And, base, ck, 0);
                            *changed = true;
                        } else {
                            let combined = m1 | m2;
                            if combined == m1 {
                                return Some(inner_v);
                            }
                            if combined == all {
                                return Some(self.k(ty, bits, all));
                            }
                            let ck = self.k(ty, bits, combined);
                            self.insts[i as usize].op = Op::Bin(Bin::Or, base, ck, 0);
                            *changed = true;
                        }
                    }
                }
                // Extracting the upper half of a packed pair `lo | (hi << 16)` where `lo` fits
                // strictly in the lower `sh` bits gives `hi` directly when `hi` already fits in
                // `bits - sh` bits (ported from `larpcity/larp` #3656, GPL-3.0-or-later).
                if op == Bin::LShr
                    && let Some(sh) = kb
                    && sh > 0
                    && sh < u64::from(bits)
                {
                    let sh32 = sh as u32;
                    let fits_below = |v: V, width: u32| -> bool {
                        let limit = mask(width);
                        if let Some((_, k)) = self.int_k(v) {
                            return k <= limit;
                        }
                        let V::Inst(idx) = v else { return false };
                        match self.insts[idx as usize].op {
                            Op::Cast(Cast::ZExt, inner) => {
                                self.int_bits(self.type_of(inner)).is_some_and(|w| w <= width)
                            }
                            Op::Bin(Bin::And, lhs, rhs, _) => {
                                self.int_k(lhs).is_some_and(|(_, k)| k <= limit)
                                    || self.int_k(rhs).is_some_and(|(_, k)| k <= limit)
                            }
                            _ => false,
                        }
                    };
                    if let V::Inst(oi) = a
                        && let Op::Bin(Bin::Or, x, y, _) = self.insts[oi as usize].op
                    {
                        let check_pair = |lo: V, hi: V| -> Option<V> {
                            if !fits_below(lo, sh32) {
                                return None;
                            }
                            let V::Inst(si) = hi else { return None };
                            let Op::Bin(Bin::Shl, val, s, _) = self.insts[si as usize].op else {
                                return None;
                            };
                            (self.int_k(s).is_some_and(|(_, k)| k == sh)
                                && fits_below(val, bits - sh32))
                            .then_some(val)
                        };
                        if let Some(v) = check_pair(x, y).or_else(|| check_pair(y, x)) {
                            return Some(v);
                        }
                    }
                }
                None
            }
            Op::Cmp(p, a, b) if p <= pred::TRUE => {
                // Two float constants compare one way (`v_mul_legacy` asks
                // whether its constant factor is zero).
                if let (V::Const(x), V::Const(y)) = (a, b)
                    && let (Const::Float(x), Const::Float(y)) =
                        (&self.consts[x as usize].1, &self.consts[y as usize].1)
                {
                    // The module declares no f32 denormal mode, so the host may
                    // read a denormal as kept or as zero: folded only where both
                    // give one answer (`denormal == 0` does not).
                    let (x, y) = (*x, *y);
                    let holds = float_cmp_holds(p, x, y, false);
                    if holds != float_cmp_holds(p, x, y, true) {
                        return None;
                    }
                    return Some(self.bool(holds));
                }
                // `x == ±0` is false where `x` is never ±0 or a denormal (including
                // `Rsqrt(finite/NaN)` and `1.0 / y` for `|y| <= 2^126`): no denormal mode
                // makes such an `x` ordered-equal to zero. Ported from neon-agi/tequila
                // `3b383a4`.
                if p == pred::OEQ
                    && let Some(x) = self.zero_tested(a, b)
                    && self.is_never_oeq_zero_f32(x)
                {
                    return Some(self.bool(false));
                }
                None
            }
            Op::Cmp(p, a, b) => {
                if !(pred::EQ..=pred::SLE).contains(&p) {
                    return None;
                }
                let holds = |x: u64, y: u64, bits: u32| {
                    let (sx, sy) = (signed(bits, x), signed(bits, y));
                    match p {
                        pred::EQ => x == y,
                        pred::NE => x != y,
                        pred::IUGT => x > y,
                        pred::IUGE => x >= y,
                        pred::IULT => x < y,
                        pred::IULE => x <= y,
                        pred::SGT => sx > sy,
                        pred::SGE => sx >= sy,
                        pred::SLT => sx < sy,
                        _ => sx <= sy,
                    }
                };
                if let (Some((bits, x)), Some((_, y))) = (self.int_k(a), self.int_k(b)) {
                    return Some(self.bool(holds(x, y, bits)));
                }
                if a == b {
                    return Some(self.bool(holds(0, 0, 32)));
                }
                // A bit widened and tested again is the bit.
                if p == pred::NE
                    && self.int_k(b).is_some_and(|k| k.1 == 0)
                    && let V::Inst(z) = a
                    && let Op::Cast(Cast::ZExt, x) = self.insts[z as usize].op
                    && self.type_of(x) == ty
                {
                    return Some(x);
                }
                // Unsigned wrap check `(x + y) <u x` (or `<u y`) is always false when
                // `x + y` is provably unable to wrap (e.g. `Lower::shifted` on bounded offsets).
                if p == pred::IULT
                    && let Some(&Op::Bin(Bin::Add, x, y, 0)) = self.op_of(a)
                    && (b == x || b == y)
                    && let Some(bits) = self.int_bits(self.type_of(a))
                    && self.add_cannot_wrap(x, y, bits, 8)
                {
                    return Some(self.bool(false));
                }
                None
            }
            Op::Select(mut c, mut t, mut f) => {
                if let Some((_, c)) = self.int_k(c) {
                    return Some(if c != 0 { t } else { f });
                }
                let mut inner = false;
                // `select(c ^ true, t, f)` -> `select(c, f, t)`: eliminates boolean NOTs
                // on negated lane guards.
                if let V::Inst(cid) = c
                    && let Op::Bin(Bin::Xor, x, y, 0) = self.insts[cid as usize].op
                {
                    if self.int_k(y) == Some((1, 1)) {
                        c = x;
                        std::mem::swap(&mut t, &mut f);
                        inner = true;
                    } else if self.int_k(x) == Some((1, 1)) {
                        c = y;
                        std::mem::swap(&mut t, &mut f);
                        inner = true;
                    }
                }
                // Under the same condition an inner select is one of its
                // operands (two guarded writes of one register in a row).
                while let V::Inst(x) = t
                    && let Op::Select(c2, t2, _) = self.insts[x as usize].op
                    && c2 == c
                {
                    (t, inner) = (t2, true);
                }
                while let V::Inst(x) = f
                    && let Op::Select(c2, _, f2) = self.insts[x as usize].op
                    && c2 == c
                {
                    (f, inner) = (f2, true);
                }
                if t == f {
                    return Some(t);
                }
                if self.int_bits(ty) == Some(1)
                    && self.int_k(t).is_some_and(|k| k.1 == 1)
                    && self.int_k(f).is_some_and(|k| k.1 == 0)
                {
                    return Some(c);
                }
                // `legacy_mul`'s `select(c, +0.0, x * y)`, without the zero tests that cannot
                // change its value.
                if self.types[ty.0 as usize] == TypeDef::Float
                    && self.float_k(t).is_some_and(|k| k.to_bits() == 0)
                    && let V::Inst(m) = f
                    && self.insts[m as usize].ty == ty
                    && let Op::Bin(Bin::Mul, x, y, _) = self.insts[m as usize].op
                {
                    match self.legacy_mul_guard(c, x, y) {
                        LegacyGuard::Product => return Some(f),
                        LegacyGuard::Only(z) => (c, inner) = (z, true),
                        LegacyGuard::Keep => {}
                    }
                }
                if inner {
                    self.insts[i as usize].op = Op::Select(c, t, f);
                    *changed = true;
                }
                None
            }
            // A running non-pixel lane participates in these votes. Pixel helper
            // lanes can execute the surrounding code without participating.
            Op::Call(f, ref args)
                if !self.pixel_stage
                    && matches!(
                        self.funcs[f as usize].name.as_str(),
                        "dx.op.waveAnyTrue" | "dx.op.waveAllTrue"
                    ) =>
            {
                let &[op, value] = args.as_slice() else {
                    return None;
                };
                match (self.funcs[f as usize].name.as_str(), self.int_k(op)) {
                    ("dx.op.waveAnyTrue", Some((32, 113)))
                    | ("dx.op.waveAllTrue", Some((32, 114))) => {
                        self.int_k(value).filter(|&(bits, _)| bits == 1).map(|_| value)
                    }
                    _ => None,
                }
            }
            Op::Extract(ballot, 0..=3) if !self.pixel_stage => {
                let &[op, value] = self.call_args(ballot, "dx.op.waveActiveBallot")? else {
                    return None;
                };
                // A vote with no set bits is zero even for a partial wave.
                (self.int_k(op) == Some((32, 116)) && self.int_k(value) == Some((1, 0)))
                    .then(|| self.i32(0))
            }
            Op::Cast(op, x) => {
                let from = self.type_of(x);
                let through = match x {
                    V::Inst(y) => match self.insts[y as usize].op {
                        Op::Cast(op2, z) => Some((op2, z)),
                        _ => None,
                    },
                    _ => None,
                };
                match op {
                    Cast::Bitcast => {
                        if from == ty {
                            return Some(x);
                        }
                        // There and back: the bits are the same.
                        if let Some((Cast::Bitcast, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        let V::Const(c) = x else { return None };
                        let to_ty = &self.types[ty.0 as usize];
                        let to_float = matches!(to_ty, TypeDef::Float);
                        let to_half = matches!(to_ty, TypeDef::Half);
                        match self.consts[c as usize].1 {
                            Const::Int(bits) if to_float && self.int_bits(from) == Some(32) => {
                                let b32 = bits as u32;
                                if is_snan_f32(b32) {
                                    return None;
                                }
                                Some(self.f32(b32))
                            }
                            Const::Int(bits) if to_half && self.int_bits(from) == Some(16) => {
                                let b16 = bits as u16;
                                if (b16 & 0x7e00) == 0x7c00 && (b16 & 0x01ff) != 0 {
                                    return None;
                                }
                                Some(self.f16(b16))
                            }
                            Const::Float(bits) if self.int_bits(ty) == Some(32) => {
                                Some(self.int_const(ty, i64::from(bits as i32)))
                            }
                            Const::Half(bits) if self.int_bits(ty) == Some(16) => {
                                Some(self.int_const(ty, i64::from(bits as i16)))
                            }
                            _ => None,
                        }
                    }
                    Cast::ZExt | Cast::SExt | Cast::Trunc => {
                        let to = self.int_bits(ty)?;
                        if let Some((bits, k)) = self.int_k(x) {
                            let k = if op == Cast::SExt {
                                signed(bits, k) as u64
                            } else {
                                k
                            };
                            return Some(self.k(ty, to, k));
                        }
                        // Widened and narrowed again.
                        if op == Cast::Trunc
                            && let Some((Cast::ZExt | Cast::SExt, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        // Truncating a packed pair `lo | (hi << k)` (`k >= to`) or a value masked
                        // with all low `to` bits set preserves only `lo` (`larpcity/larp` #3656).
                        if op == Cast::Trunc
                            && let V::Inst(y) = x
                        {
                            let to_mask = mask(to);
                            let inner = match self.insts[y as usize].op {
                                Op::Bin(Bin::And, v, m, _)
                                    if self.int_k(m).is_some_and(|(_, k)| k & to_mask == to_mask) =>
                                {
                                    Some(v)
                                }
                                Op::Bin(Bin::And, m, v, _)
                                    if self.int_k(m).is_some_and(|(_, k)| k & to_mask == to_mask) =>
                                {
                                    Some(v)
                                }
                                Op::Bin(Bin::Or, a, b, _) => {
                                    let high_only = |v: V| -> bool {
                                        let V::Inst(si) = v else { return false };
                                        let Op::Bin(Bin::Shl, _, s, _) = self.insts[si as usize].op
                                        else {
                                            return false;
                                        };
                                        self.int_k(s).is_some_and(|(_, k)| k >= u64::from(to))
                                    };
                                    if high_only(b) {
                                        Some(a)
                                    } else if high_only(a) {
                                        Some(b)
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            };
                            if let Some(inner) = inner {
                                if let V::Inst(z) = inner
                                    && let Op::Cast(Cast::ZExt | Cast::SExt, src) =
                                        self.insts[z as usize].op
                                    && self.type_of(src) == ty
                                {
                                    return Some(src);
                                }
                                self.insts[i as usize].op = Op::Cast(Cast::Trunc, inner);
                                *changed = true;
                                return None;
                            }
                        }
                        None
                    }
                    _ => None,
                }
            }
            Op::Call(f, ref args)
                if args.len() == 2 && self.funcs[f as usize].name == "dx.op.unary.i32" =>
            {
                let (Some((_, 30)), Some((_, x))) = (self.int_k(args[0]), self.int_k(args[1]))
                else {
                    return None;
                };
                Some(self.i32((x as u32).reverse_bits()))
            }
            Op::Call(f, ref args)
                if args.len() == 2 && self.funcs[f as usize].name == "dx.op.unaryBits.i32" =>
            {
                let (Some((_, op)), Some((_, x))) = (self.int_k(args[0]), self.int_k(args[1]))
                else {
                    return None;
                };
                let x32 = x as u32;
                let r = match op {
                    31 => x32.count_ones(),
                    32 => {
                        if x32 == 0 {
                            u32::MAX
                        } else {
                            x32.trailing_zeros()
                        }
                    }
                    // DXIL `FirstbitHi` / `FirstbitSHi` return MSB-relative distance (`0` at
                    // bit 31 down to `31` at bit 0, `-1` when no target bit exists), matching
                    // GFX10 `s_flbit_i32_b32` / `v_ffbh_u32` and `s_flbit_i32` / `v_ffbh_i32`.
                    33 => {
                        if x32 == 0 {
                            u32::MAX
                        } else {
                            x32.leading_zeros()
                        }
                    }
                    34 => {
                        let u = if (x32 as i32) < 0 { !x32 } else { x32 };
                        if u == 0 {
                            u32::MAX
                        } else {
                            u.leading_zeros()
                        }
                    }
                    _ => return None,
                };
                Some(self.i32(r))
            }
            Op::Call(f, ref args)
                if args.len() == 4 && self.funcs[f as usize].name == "dx.op.tertiary.i32" =>
            {
                let Some((_, op)) = self.int_k(args[0]) else {
                    return None;
                };
                let (Some((_, a)), Some((_, b)), Some((_, c))) = (
                    self.int_k(args[1]),
                    self.int_k(args[2]),
                    self.int_k(args[3]),
                ) else {
                    return None;
                };
                let r = match op {
                    // IMad (48), UMad (49): `(a * b) + c` mod 2^32.
                    48 | 49 => (a as u32).wrapping_mul(b as u32).wrapping_add(c as u32),
                    // Ibfe (51): `(opcode, width, offset, src)`.
                    51 => {
                        let (w, o, val) = ((a as u32) & 31, (b as u32) & 31, c as u32);
                        if w == 0 {
                            0
                        } else if w + o < 32 {
                            (((val << (32 - w - o)) as i32) >> (32 - w)) as u32
                        } else {
                            ((val as i32) >> o) as u32
                        }
                    }
                    // Ubfe (52): `(opcode, width, offset, src)`.
                    52 => {
                        let (w, o, val) = ((a as u32) & 31, (b as u32) & 31, c as u32);
                        if w == 0 {
                            0
                        } else if w + o < 32 {
                            (val >> o) & ((1u32 << w) - 1)
                        } else {
                            val >> o
                        }
                    }
                    _ => return None,
                };
                Some(self.i32(r))
            }
            Op::Call(f, ref args)
                if args.len() == 5
                    && matches!(
                        self.funcs[f as usize].name.as_str(),
                        "dx.op.quaternary.i32" | "dx.op.tertiary.i32"
                    ) =>
            {
                // Bfi (53): `(opcode, width, offset, src, dst)`.
                if self.int_k(args[0]) != Some((32, 53)) {
                    return None;
                }
                let (Some((_, a)), Some((_, b)), Some((_, c)), Some((_, d))) = (
                    self.int_k(args[1]),
                    self.int_k(args[2]),
                    self.int_k(args[3]),
                    self.int_k(args[4]),
                ) else {
                    return None;
                };
                let (w, o, c32, d32) = ((a as u32) & 31, (b as u32) & 31, c as u32, d as u32);
                let bfi_mask = (((1u64 << w) - 1) << o) as u32;
                Some(self.i32(((c32 << o) & bfi_mask) | (d32 & !bfi_mask)))
            }
            Op::Call(f, ref args)
                if args.len() == 3 && self.funcs[f as usize].name == "dx.op.binary.i32" =>
            {
                let (opcode, a, b) = (args[0], args[1], args[2]);
                let Some((_, op)) = self.int_k(opcode) else {
                    return None;
                };
                if !matches!(op, 37..=40) {
                    return None;
                }
                if a == b {
                    return Some(a);
                }
                let (ka, kb) = (self.int_k(a).map(|k| k.1), self.int_k(b).map(|k| k.1));
                if let (Some(x), Some(y)) = (ka, kb) {
                    let r = match op {
                        37 => (x as i32).max(y as i32) as u32, // IMax
                        38 => (x as i32).min(y as i32) as u32, // IMin
                        39 => (x as u32).max(y as u32),        // UMax
                        _ => (x as u32).min(y as u32),         // UMin
                    };
                    return Some(self.i32(r));
                }
                match op {
                    40 => {
                        // UMin(x, k) identities, double-clamp collapse, and masked-range elision.
                        let (var, k) = match (ka, kb) {
                            (None, Some(k)) => (a, k as u32),
                            (Some(k), None) => (b, k as u32),
                            _ => return None,
                        };
                        if k == 0 {
                            return Some(self.i32(0));
                        }
                        if k == u32::MAX {
                            return Some(var);
                        }
                        if self.unsigned_max(var, 32, 6) <= u64::from(k) {
                            return Some(var);
                        }
                        if let V::Inst(vid) = var {
                            match &self.insts[vid as usize].op {
                                // `UMin(UMin(x, k1), k2)`: redundant when `k1 <= k2`, tighten to `k2` otherwise.
                                Op::Call(f2, args2)
                                    if *f2 == f
                                        && args2.len() == 3
                                        && self.int_k(args2[0]) == Some((32, 40)) =>
                                {
                                    let (a2, b2) = (args2[1], args2[2]);
                                    let inner = match (self.int_k(a2), self.int_k(b2)) {
                                        (None, Some((_, k1))) => Some((a2, k1 as u32)),
                                        (Some((_, k1)), None) => Some((b2, k1 as u32)),
                                        _ => None,
                                    };
                                    if let Some((base, k1)) = inner {
                                        if k1 <= k {
                                            return Some(var);
                                        }
                                        let kc = self.i32(k);
                                        self.insts[i as usize].op =
                                            Op::Call(f, vec![opcode, base, kc]);
                                        *changed = true;
                                    }
                                }
                                _ => {}
                            }
                        }
                        None
                    }
                    39 => {
                        // UMax(x + y, x) == x + y when `x + y` cannot wrap.
                        for (sum, term) in [(a, b), (b, a)] {
                            if let Some(&Op::Bin(Bin::Add, x, y, 0)) = self.op_of(sum)
                                && (term == x || term == y)
                                && self.add_cannot_wrap(x, y, 32, 8)
                            {
                                return Some(sum);
                            }
                        }
                        // UMax(x, k) identities.
                        match (ka, kb) {
                            (None, Some(0)) => Some(a),
                            (Some(0), None) => Some(b),
                            (None, Some(k)) if k as u32 == u32::MAX => Some(b),
                            (Some(k), None) if k as u32 == u32::MAX => Some(a),
                            _ => None,
                        }
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub(super) fn op_of(&self, v: V) -> Option<&Op> {
        let V::Inst(i) = v else { return None };
        Some(&self.insts[i as usize].op)
    }

    pub(super) fn call_args(&self, v: V, expected: &str) -> Option<&[V]> {
        let &Op::Call(f, ref args) = self.op_of(v)? else {
            return None;
        };
        (self.funcs[f as usize].name == expected).then_some(args.as_slice())
    }

    pub(super) fn undef_value(&self, v: V) -> bool {
        let V::Const(i) = v else { return false };
        matches!(self.consts[i as usize].1, Const::Undef)
    }

    pub(super) fn binary_i32_operands(&self, op: &Op, opcode: u64) -> Option<(V, V)> {
        let Op::Call(f, args) = op else { return None };
        let &[code, a, b] = args.as_slice() else {
            return None;
        };
        (self.int_k(code) == Some((32, opcode))
            && self.funcs[*f as usize].name == "dx.op.binary.i32")
            .then_some((a, b))
    }

    /// Returns the host-table SRV slot (`SLOT_TABLES`, `SLOT_SHIFTS`, `SLOT_STRIDES`)
    /// when `handle` is an annotated `createHandleFromBinding` of one of those tables.
    pub(super) fn host_table_slot(&self, handle: V) -> Option<u8> {
        let annotated = self.call_args(handle, "dx.op.annotateHandle")?;
        let made = self.call_args(*annotated.get(1)?, "dx.op.createHandleFromBinding")?;
        let V::Const(bind) = *made.get(1)? else {
            return None;
        };
        let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
            return None;
        };
        let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
            Const::Int(x) => Some(x as u64 & 0xffff_ffff),
            _ => None,
        };
        let slot = field(0)?;
        if field(2)? != u64::from(ROOT_CBV_SPACE) || field(3)? != 0 {
            return None;
        }
        [SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES]
            .into_iter()
            .find(|&s| u64::from(s) == slot)
    }

    /// Returns the host-table SRV slot if `v` is an enabled dword extracted from a
    /// `rawBufferLoad` on a host table (`SLOT_TABLES`, `SLOT_SHIFTS`, `SLOT_STRIDES`).
    fn host_table_dword(&self, mut v: V) -> Option<u8> {
        if let Some(&Op::Cast(Cast::Bitcast, bits)) = self.op_of(v) {
            v = bits;
        }
        let &Op::Extract(load, lane @ 0..=3) = self.op_of(v)? else {
            return None;
        };
        let &[_, handle, _, unused, mask, _] = self
            .call_args(load, "dx.op.rawBufferLoad.f32")
            .or_else(|| self.call_args(load, "dx.op.rawBufferLoad.i32"))?
        else {
            return None;
        };
        if !self.undef_value(unused) || self.int_k(mask)?.1 & (1 << lane) == 0 {
            return None;
        }
        self.host_table_slot(handle)
    }

    /// `lower::in_heap` multiplies a tagged table entry by 16 to use its low 28 bits
    /// as a byte offset inside the host heap view, capped at [`CONSTANTS_REACH`].
    fn is_heap_view_offset(&self, condition: V, offset: V) -> bool {
        let word = match self.op_of(condition) {
            Some(&Op::Cmp(pred::SLT, word, zero)) if self.int_k(zero) == Some((32, 0)) => word,
            Some(&Op::Cmp(pred::NE, tag, zero)) if self.int_k(zero) == Some((32, 0)) => {
                let Some(&Op::Bin(Bin::LShr, word, top, 0)) = self.op_of(tag) else {
                    return false;
                };
                if self.int_k(top) != Some((32, 31)) {
                    return false;
                }
                word
            }
            _ => return false,
        };
        let Some(&Op::Bin(Bin::Shl, entry, four, 0)) = self.op_of(offset) else {
            return false;
        };
        word == entry
            && self.int_k(four) == Some((32, 4))
            && self.host_table_dword(word) == Some(SLOT_TABLES)
    }

    /// Conservative unsigned upper bound for integer address expressions (`mask(bits)` if
    /// unknown). Adapted from Arkenoz / `skuza-oss/vodka` (GPL-3.0-or-later).
    pub(super) fn unsigned_max(&self, v: V, bits: u32, depth: u32) -> u64 {
        if let Some((_, k)) = self.int_k(v) {
            return k;
        }
        let full = mask(bits);
        let V::Inst(i) = v else { return full };
        if depth == 0 {
            return full;
        }
        if !self.exact_ranges_now() {
            return self.unsigned_max_of(v, i, bits, depth);
        }
        // Inside the exact range scope the bound is a pure function of `(v, bits, depth)` (the
        // module does not change there): remember it, so `or`/`xor` (bounded twice, smeared
        // and as a sum) and a phi whose induction bound fails (its entering values bounded
        // again) do not walk the same tree again at every level.
        let key = (v, bits, depth);
        if let Some(&max) = self.range_memo.borrow().get(&key) {
            return max;
        }
        let max = self.unsigned_max_of(v, i, bits, depth);
        self.range_memo.borrow_mut().insert(key, max);
        max
    }

    /// [`Self::unsigned_max`] of instruction `v` (`Inst(i)`), `depth` above 0.
    fn unsigned_max_of(&self, v: V, i: u32, bits: u32, depth: u32) -> u64 {
        let full = mask(bits);
        let bound = |x| self.unsigned_max(x, bits, depth - 1);
        let constant = |x| self.int_k(x).map(|(_, k)| k);
        let op = &self.insts[i as usize].op;
        match *op {
            Op::Bin(Bin::And, a, b, 0) => {
                let a = bound(a);
                if a == 0 { 0 } else { a.min(bound(b)) }
            }
            Op::Bin(Bin::Or | Bin::Xor, a, b, 0) => {
                let possible = |x| {
                    constant(x).unwrap_or_else(|| {
                        u64::MAX.checked_shr(bound(x).leading_zeros()).unwrap_or(0)
                    })
                };
                let smeared = {
                    let a = possible(a);
                    if a == full { full } else { a | possible(b) }
                };
                if self.exact_ranges_now() {
                    // Unsigned, `a | b = a + b - (a & b)` and `a ^ b <= a | b`: both at most
                    // `a + b` (`ranges.rs`).
                    smeared.min(bound(a).saturating_add(bound(b)).min(full))
                } else {
                    smeared
                }
            }
            Op::Bin(Bin::Add, a, b, 0) => bound(a).saturating_add(bound(b)).min(full),
            Op::Bin(Bin::Mul, a, b, 0) => bound(a).saturating_mul(bound(b)).min(full),
            Op::Bin(Bin::LShr | Bin::Shl, a, b, 0) => {
                let Some(n) = constant(b).filter(|&n| n < u64::from(bits)) else {
                    return full;
                };
                let max = bound(a);
                if matches!(op, Op::Bin(Bin::LShr, ..)) {
                    max >> n
                } else if max <= full >> n {
                    max << n
                } else {
                    full & (full << n)
                }
            }
            Op::Cast(Cast::ZExt, x) => {
                let Some(from) = self.int_bits(self.type_of(x)) else {
                    return full;
                };
                self.unsigned_max(x, from, depth - 1)
            }
            Op::Select(c, a, b) => {
                let a_max = if bits == 32 && self.is_heap_view_offset(c, a) {
                    CONSTANTS_REACH
                } else {
                    bound(a)
                };
                if a_max == full {
                    full
                } else {
                    a_max.max(bound(b))
                }
            }
            Op::Phi(ref incoming) if !incoming.is_empty() => {
                // First: the plain bound below of a counter is its own bound (one deeper) plus
                // one, which the counter's bound found there makes finite but too large.
                if self.exact_ranges_now()
                    && let Some(counted) = self.induction_bound(i, incoming, bits, depth)
                {
                    return counted;
                }
                let mut max = 0;
                for &(x, _) in incoming {
                    max = max.max(bound(x));
                    if max == full {
                        break;
                    }
                }
                max
            }
            Op::Extract(..) | Op::Cast(Cast::Bitcast, _)
                if self.int_bits(self.type_of(v)) == Some(32)
                    && self.host_table_dword(v) == Some(SLOT_SHIFTS) =>
            {
                // Raw view shifts are in {0, 4, 8, 12}; structure slots hold 0x80 (128).
                // Bounding at 128 is sound for every `SLOT_SHIFTS` entry.
                128
            }
            Op::Call(f, ref args) => {
                let name = self.funcs[f as usize].name.as_str();
                if self.exact_ranges_now()
                    && let Some(max) = self.call_range(name, args, bits, depth)
                {
                    return max.min(full);
                }
                if name == "dx.op.legacyF32ToF16"
                    && args.first().and_then(|&o| self.int_k(o)) == Some((32, 130))
                {
                    0xFFFF
                } else if name == "dx.op.tertiary.i32"
                    && args.len() == 4
                    && self.int_k(args[0]) == Some((32, 52))
                    && let Some((_, w)) = self.int_k(args[1])
                {
                    let w = (w as u32) & 31;
                    (1u64 << w) - 1
                } else if name == "dx.op.tertiary.i32"
                    && let &[opcode, a, b, c] = args.as_slice()
                    && self.int_k(opcode) == Some((32, 49))
                {
                    bound(a)
                        .saturating_mul(bound(b))
                        .saturating_add(bound(c))
                        .min(full)
                } else if let Some((a, b)) = self.binary_i32_operands(op, 40) {
                    bound(a).min(bound(b))
                } else if let Some((a, b)) = self.binary_i32_operands(op, 39) {
                    bound(a).max(bound(b))
                } else {
                    full
                }
            }
            _ => full,
        }
    }

    fn add_cannot_wrap(&self, a: V, b: V, bits: u32, depth: u32) -> bool {
        self.unsigned_max(a, bits, depth)
            .checked_add(self.unsigned_max(b, bits, depth))
            .is_some_and(|max| max <= mask(bits))
    }

    pub(super) fn low_bits_zero(&self, v: V, count: u32, depth: u32) -> bool {
        if count == 0 {
            return true;
        }
        if let Some((_, k)) = self.int_k(v) {
            return k.trailing_zeros() >= count;
        }
        if depth == 0 {
            return false;
        }
        let aligned = |x| self.low_bits_zero(x, count, depth - 1);
        match self.op_of(v) {
            Some(&Op::Bin(Bin::Shl, x, s, 0)) => self.int_k(s).is_some_and(|(bits, s)| {
                s < u64::from(bits)
                    && self.low_bits_zero(x, count.saturating_sub(s as u32), depth - 1)
            }),
            Some(&Op::Bin(Bin::Mul, a, b, 0)) => {
                if let Some((_, k)) = self.int_k(a) {
                    k == 0
                        || self.low_bits_zero(b, count.saturating_sub(k.trailing_zeros()), depth - 1)
                } else if let Some((_, k)) = self.int_k(b) {
                    k == 0
                        || self.low_bits_zero(a, count.saturating_sub(k.trailing_zeros()), depth - 1)
                } else {
                    aligned(a) || aligned(b)
                }
            }
            Some(&Op::Bin(Bin::Add | Bin::Sub | Bin::Or | Bin::Xor, a, b, 0))
            | Some(&Op::Select(_, a, b)) => aligned(a) && aligned(b),
            Some(&Op::Bin(Bin::And, a, b, 0)) => aligned(a) || aligned(b),
            Some(Op::Phi(incoming)) if !incoming.is_empty() => {
                incoming.iter().all(|&(inc, _)| {
                    if inc == v {
                        return true;
                    }
                    if let Some(&Op::Bin(Bin::Add | Bin::Sub | Bin::Or | Bin::Xor, a, b, 0)) =
                        self.op_of(inc)
                    {
                        if a == v && aligned(b) {
                            return true;
                        }
                        if b == v && aligned(a) {
                            return true;
                        }
                    }
                    aligned(inc)
                })
            }
            _ => false,
        }
    }

    /// Splits a 32-bit byte address `v` into `(base, const_offset)` where
    /// `v == base.wrapping_add(const_offset)` (or `base | const_offset` with
    /// disjoint low bits).
    fn aligned_const_offset(&self, v: V) -> Option<(V, u32)> {
        let &Op::Bin(op, a, b, 0) = self.op_of(v)? else {
            return None;
        };
        if !matches!(op, Bin::Add | Bin::Or) {
            return None;
        }
        let (base, k) = if let Some((32, k)) = self.int_k(b) {
            (a, k as u32)
        } else if let Some((32, k)) = self.int_k(a) {
            (b, k as u32)
        } else {
            return None;
        };
        if op == Bin::Or {
            let m = u32::BITS - k.leading_zeros();
            if m >= 32 || !self.low_bits_zero(base, m, 6) {
                return None;
            }
        }
        Some((base, k))
    }

    /// Returns `true` iff reading `n` consecutive dwords (`n` in `1..=4`) starting
    /// at 32-bit byte offset `chunk_addr` cannot wrap around 2^32 between lanes
    /// `0..n` (so a single `rawBufferLoad` with `mask = (1 << n) - 1` matches
    /// per-lane 32-bit wrapping scalar loads bit-for-bit).
    /// Adapted from Arkenoz #1088 via `skuza-oss/vodka` (GPL-3.0-or-later).
    pub(crate) fn raw_chunk_cannot_wrap(&self, chunk_addr: V, n: u32) -> bool {
        if n <= 1 {
            return true;
        }
        let span = 4 * (n - 1);
        if self.unsigned_max(chunk_addr, 32, 8) <= u64::from(u32::MAX - span) {
            return true;
        }
        let min_bits = if n <= 2 { 3 } else { 4 };
        if self.low_bits_zero(chunk_addr, min_bits, 8) {
            return true;
        }
        if let Some((base, off)) = self.aligned_const_offset(chunk_addr) {
            for bits in min_bits..=12 {
                let align = 1u32 << bits;
                if (off & (align - 1)) + 4 * n <= align && self.low_bits_zero(base, bits, 8) {
                    return true;
                }
            }
        }
        false
    }

    /// Conservative unsigned 32-bit upper bound for value `v` (`u32::MAX` if unknown).
    pub(super) fn max_u32(&self, v: V, depth: u8) -> u32 {
        self.unsigned_max(v, 32, u32::from(depth)).min(u64::from(u32::MAX)) as u32
    }

    pub(super) fn umin_limit(&self, op: &Op) -> Option<(V, u64)> {
        let (a, b) = self.binary_i32_operands(op, 40)?;
        self.int_k(b)
            .map(|(_, limit)| (a, limit))
            .or_else(|| self.int_k(a).map(|(_, limit)| (b, limit)))
    }

    pub(super) fn nonwrapping_max_sum(&self, op: &Op) -> Option<V> {
        let (a, b) = self.binary_i32_operands(op, 39)?;
        for (sum, term) in [(a, b), (b, a)] {
            if let Some(&Op::Bin(Bin::Add, x, y, 0)) = self.op_of(sum)
                && (term == x || term == y)
                && self.add_cannot_wrap(x, y, 32, 8)
            {
                return Some(sum);
            }
        }
        None
    }

    /// Split a 32-bit byte address into shared dynamic terms and a literal
    /// displacement. Only flattens an addition after proving it cannot wrap
    /// around 2^32, and an OR after proving its literal sets only bits that are
    /// zero in the base. Adapted from `skuza-oss/vodka` (`60e4ffd`, GPL-3.0-or-later).
    pub(super) fn split_byte_address(&self, at: V, depth: u32, terms: &mut Vec<V>, offset: &mut u32) {
        if let Some((32, k)) = self.int_k(at) {
            *offset = offset.wrapping_add(k as u32);
            return;
        }
        if depth != 0
            && let Some(op) = self.op_of(at)
        {
            let next = depth - 1;
            if let Some((x, limit)) = self.umin_limit(op)
                && self.unsigned_max(x, 32, 8) <= limit
            {
                return self.split_byte_address(x, next, terms, offset);
            }
            if let Some(sum) = self.nonwrapping_max_sum(op) {
                return self.split_byte_address(sum, next, terms, offset);
            }
            if let Op::Select(c, _, sum) = *op
                && let Some(&Op::Cmp(pred::IULT, checked_sum, base)) = self.op_of(c)
                && sum == checked_sum
                && let Some(&Op::Bin(Bin::Add, a, b, 0)) = self.op_of(sum)
                && (base == a || base == b)
                && self.add_cannot_wrap(a, b, 32, 8)
            {
                return self.split_byte_address(sum, next, terms, offset);
            }
            if let Op::Bin(Bin::Add, a, b, 0) = *op
                && self.add_cannot_wrap(a, b, 32, 8)
            {
                self.split_byte_address(a, next, terms, offset);
                return self.split_byte_address(b, next, terms, offset);
            }
            if let Op::Bin(Bin::Or, a, b, 0) = *op {
                for (base, literal) in [(a, b), (b, a)] {
                    if let Some((32, k)) = self.int_k(literal)
                        && k > 0
                        && self.low_bits_zero(base, u64::BITS - k.leading_zeros(), 6)
                    {
                        *offset = offset.wrapping_add(k as u32);
                        return self.split_byte_address(base, next, terms, offset);
                    }
                }
            }
        }
        terms.push(at);
    }

    pub(super) fn raw_read_args(&self, v: V) -> Option<(u32, &[V], u32)> {
        let Op::Call(f, args) = self.op_of(v)? else {
            return None;
        };
        if !matches!(
            self.funcs[*f as usize].name.as_str(),
            "dx.op.rawBufferLoad.i32" | "dx.op.rawBufferLoad.f32"
        ) {
            return None;
        }
        let [_, _, at, element, mask, align] = args[..] else {
            return None;
        };
        // Raw, byte-addressed loads only. Structured accesses have different
        // bounds, including the stride of the individual record.
        if !self.undef_value(element)
            || self.undef_value(at)
            || !self
                .int_k(align)
                .is_some_and(|(bits, k)| bits == 32 && k >= 4)
        {
            return None;
        }
        let width = match self.int_k(mask) {
            Some((8, 1)) => 1,
            Some((8, 3)) => 2,
            Some((8, 7)) => 3,
            Some((8, 15)) => 4,
            _ => return None,
        };
        Some((*f, args, width))
    }

    fn raw_read(&self, i: u32) -> Option<RawRead> {
        let (func, args, width) = self.raw_read_args(V::Inst(i))?;
        if width == 4 {
            return None;
        }
        let [_, handle, at, _, _, align] = args[..] else {
            unreachable!()
        };
        let mut terms = Vec::new();
        let mut offset = 0u32;
        // A 2 GiB bound is taken off only where the facts prove it idle, which merges reads
        // exactly: the exact range facts may help (`opt/ranges.rs`).
        self.with_exact_ranges(|| self.split_byte_address(at, 6, &mut terms, &mut offset));
        terms.sort_unstable();
        if terms.is_empty() && !offset.is_multiple_of(4) {
            return None;
        }
        Some(RawRead {
            inst: i,
            func,
            handle,
            align,
            terms,
            offset,
            width,
        })
    }

    /// Coalesce adjacent wrap-safe `dx.op.rawBufferLoad.{i32,f32}` calls within
    /// a block (while no write or barrier intervenes) into a single wide masked
    /// load (2..=4 dwords), keeping the original value extracts in place with
    /// updated lane numbers. Status (lane 4) or aggregate uses prevent merging.
    /// Adapted from `skuza-oss/vodka` (`60e4ffd`, GPL-3.0-or-later).
    fn coalesce_raw_reads(&mut self) {
        let effects = self.effects();
        let mut unmergeable = vec![false; self.insts.len()];
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                let op = &self.insts[i as usize].op;
                if let Op::Extract(v, lane @ 0..=3) = *op
                    && self
                        .raw_read_args(v)
                        .is_some_and(|(_, _, width)| lane < width)
                {
                    continue;
                }
                for_each_operand(op, |v| {
                    if let V::Inst(i) = v {
                        unmergeable[i as usize] = true;
                    }
                });
            }
        }
        let mut lanes = vec![None; self.insts.len()];
        let mut pending = Vec::<RawRead>::with_capacity(4);
        let mut width = 0u32;
        for b in 0..self.blocks.len() {
            for n in 0..self.blocks[b].body.len() {
                let i = self.blocks[b].body[n];
                if let Some(read) = self.raw_read(i) {
                    if pending.first().is_some_and(|first| {
                        first.func != read.func
                            || first.handle != read.handle
                            || first.align != read.align
                            || first.terms != read.terms
                            || first.offset.checked_add(4 * width) != Some(read.offset)
                            || read.width + width > 4
                    }) || unmergeable[i as usize]
                    {
                        self.widen_raw_reads(&mut pending, &mut lanes);
                        width = 0;
                    }
                    if !unmergeable[i as usize] {
                        width += read.width;
                        pending.push(read);
                        if width == 4 {
                            self.widen_raw_reads(&mut pending, &mut lanes);
                            width = 0;
                        }
                    }
                } else if self.class(&effects, i) == Effect::Writes {
                    // Even an SRV may alias a writable view. Stop at writes
                    // and barriers without needing an alias analysis.
                    self.widen_raw_reads(&mut pending, &mut lanes);
                    width = 0;
                }
            }
            self.widen_raw_reads(&mut pending, &mut lanes);
            width = 0;
        }
        if lanes.iter().all(Option::is_none) {
            return;
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&i| lanes[i as usize].is_none());
            for &i in &blk.body {
                if let Op::Extract(V::Inst(r), lane) = &mut self.insts[i as usize].op
                    && let Some((first, component)) = lanes[*r as usize]
                {
                    *r = first;
                    *lane += component;
                }
            }
        }
    }

    fn widen_raw_reads(&mut self, pending: &mut Vec<RawRead>, lanes: &mut [Option<(u32, u32)>]) {
        if let [first, later @ ..] = pending.as_slice()
            && !later.is_empty()
        {
            let mut width = first.width;
            for read in later {
                lanes[read.inst as usize] = Some((first.inst, width));
                width += read.width;
            }
            let mask = self.i8(((1u32 << width) - 1) as u8);
            let Op::Call(_, args) = &mut self.insts[first.inst as usize].op else {
                unreachable!()
            };
            args[4] = mask;
        }
        pending.clear();
    }

    /// Shrinks trailing unused lanes of `dx.op.rawBufferLoad.{i32,f32}` masks
    /// after DCE while keeping the starting byte offset and leading lanes intact
    /// (never advances the starting offset, avoiding RTX 50 Blackwell driver
    /// bugs on shifted single-lane loads). Adapted from `skuza-oss/vodka`
    /// (`60e4ffd`, GPL-3.0-or-later).
    /// Use the final width to name proven alignment after both coalescers have run.
    fn narrow_raw_loads(&mut self) {
        let reached = self.reached();
        // Bitmask of extracted lanes 0..=3; `0xFF` means a non-extract or status (lane 4) use.
        let mut used_lanes = vec![0u8; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &p in &blk.phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    if let V::Inst(src) = v {
                        used_lanes[src as usize] = 0xFF;
                    }
                });
            }
            for &id in &blk.body {
                if let Op::Extract(V::Inst(src), lane) = self.insts[id as usize].op {
                    if lane <= 3 {
                        if used_lanes[src as usize] != 0xFF {
                            used_lanes[src as usize] |= 1u8 << lane;
                        }
                    } else {
                        used_lanes[src as usize] = 0xFF;
                    }
                    continue;
                }
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v {
                        used_lanes[src as usize] = 0xFF;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(src), _, _)) = blk.term {
                used_lanes[src as usize] = 0xFF;
            }
        }
        for b in 0..self.blocks.len() {
            if !reached[b] {
                continue;
            }
            for pos in 0..self.blocks[b].body.len() {
                let id = self.blocks[b].body[pos];
                let lanes = used_lanes[id as usize];
                if lanes == 0 || lanes == 0xFF {
                    continue;
                }
                let Some((_, _, orig_w)) = self.raw_read_args(V::Inst(id)) else {
                    continue;
                };
                let width = orig_w.min(32 - u32::from(lanes).leading_zeros());
                let mask = (width < orig_w).then(|| self.i8(((1u32 << width) - 1) as u8));
                let align = self.wide_raw_alignment(id, width).map(|bytes| self.i32(bytes));
                if let Op::Call(_, args) = &mut self.insts[id as usize].op {
                    if let Some(mask) = mask {
                        args[4] = mask;
                    }
                    if let Some(align) = align {
                        args[5] = align;
                    }
                }
            }
        }
    }

    /// [`LICM`]: Budgeted Loop-Invariant Code Motion for descriptor-table loads
    /// (`t252`/`t253`/`t255`), resource handles, constant-buffer loads, read-only fixed
    /// buffer loads, and their invariant integer address/extract expressions.
    ///
    /// Hoists only into a natural loop's unique unconditional preheader (`Term::Br(head)`):
    /// - From blocks guaranteed to execute on entry into the loop: allows hoisting all
    ///   invariant fixed buffer reads (when `!stores_to_buffers`) as well as host tables,
    ///   handles, CBVs, and integer ops.
    /// - From blocks dominating all loop latches (unconditional per-iteration body of a
    ///   `while` loop): allows hoisting only guaranteed non-faulting ops (`t252`/`t253`/`t255`
    ///   host-table loads, `cbufferLoadLegacy`, handles, and pure integer/extract ops).
    ///
    /// Capped at [`MAX_HOIST_PER_LOOP`] per loop to avoid inflating live register pressure
    /// into VGPR/SGPR spills. `hoisted` holds what each loop (by header) has had moved out in
    /// earlier rounds, so the cap holds over every round of [`Self::optimise`], not each call.
    fn hoist_loop_invariants(
        &mut self,
        hoisted: &mut FxHashMap<usize, usize>,
        max_hoist: usize,
    ) -> bool {
        if self.blocks.len() < 2 {
            return false;
        }
        let tree = self.dominator_tree();
        let n = self.blocks.len();
        let dominates = |a: usize, mut b: usize| -> bool {
            if tree.idom[b] == usize::MAX {
                return false;
            }
            loop {
                if b == a {
                    return true;
                }
                let p = tree.idom[b];
                if p == b || p == usize::MAX {
                    return false;
                }
                b = p;
            }
        };

        let mut header_latches: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
        for &u in &tree.order {
            for &h in successors(self.blocks[u].term).iter() {
                if dominates(h, u) {
                    header_latches.entry(h).or_default().push(u);
                }
            }
        }
        if header_latches.is_empty() {
            return false;
        }

        let mut loops: Vec<(usize, usize, Vec<usize>, Vec<usize>, Vec<bool>)> = Vec::new();
        for (h, latches) in header_latches {
            let mut in_loop = vec![false; n];
            in_loop[h] = true;
            let mut stack = Vec::new();
            for &u in &latches {
                if !in_loop[u] {
                    in_loop[u] = true;
                    stack.push(u);
                }
            }
            while let Some(b) = stack.pop() {
                for &p in &tree.preds[b] {
                    if !in_loop[p] && tree.idom[p] != usize::MAX {
                        in_loop[p] = true;
                        stack.push(p);
                    }
                }
            }
            let mut pre = None;
            let mut single_pre = true;
            for &p in &tree.preds[h] {
                if in_loop[p] || tree.idom[p] == usize::MAX {
                    continue;
                }
                if pre.is_some() {
                    single_pre = false;
                    break;
                }
                pre = Some(p);
            }
            let Some(pre) = pre.filter(|&p| {
                single_pre && matches!(self.blocks[p].term, Some(Term::Br(t)) if t == h)
            }) else {
                continue;
            };
            let body_rpo: Vec<usize> = tree
                .order
                .iter()
                .copied()
                .filter(|&b| in_loop[b])
                .collect();
            loops.push((h, pre, latches, body_rpo, in_loop));
        }
        if loops.is_empty() {
            return false;
        }
        loops.sort_by_key(|l| l.3.len());

        let mut def_block = vec![usize::MAX; self.insts.len()];
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                def_block[i as usize] = b;
            }
        }

        let effects = self.effects();
        let every = !self.stores_to_buffers(&tree.order);
        let ff = self.fixed_funcs();
        let mut safe_pure_call = vec![false; self.funcs.len()];
        let mut heap_handle_call = vec![false; self.funcs.len()];
        for (idx, f) in self.funcs.iter().enumerate() {
            let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
            heap_handle_call[idx] = name == "createHandleFromHeap";
            safe_pure_call[idx] = effects[idx] == Effect::Pure
                && (name == "createHandleFromBinding"
                    || name == "annotateHandle"
                    || name.starts_with("cbufferLoadLegacy")
                    || name.starts_with("binary.i32")
                    || name.starts_with("unary.i32"));
        }

        let mut changed = false;

        for (h, pre, latches, body_rpo, in_loop) in loops {
            let mut hoisted_count = hoisted.get(&h).copied().unwrap_or(0);
            if hoisted_count >= MAX_HOIST_PER_LOOP {
                continue;
            }
            let mut guaranteed = vec![false; n];
            let mut cur = h;
            loop {
                guaranteed[cur] = true;
                match self.blocks[cur].term {
                    Some(Term::Br(next)) if in_loop[next] && !guaranteed[next] => cur = next,
                    _ => break,
                }
            }
            let mut dom_latches = vec![false; n];
            for &b in &body_rpo {
                if latches.iter().all(|&u| dominates(b, u)) {
                    dom_latches[b] = true;
                }
            }

            let mut loop_changed = true;
            while loop_changed && hoisted_count < max_hoist {
                loop_changed = false;
                for &b in &body_rpo {
                    if !guaranteed[b] && !dom_latches[b] {
                        continue;
                    }
                    let allow_any_fixed = guaranteed[b] && every;
                    let mut keep = Vec::with_capacity(self.blocks[b].body.len());
                    let body = std::mem::take(&mut self.blocks[b].body);
                    for i in body {
                        if hoisted_count >= max_hoist {
                            keep.push(i);
                            continue;
                        }
                        let hoistable = match &self.insts[i as usize].op {
                            Op::Bin(
                                Bin::Add
                                | Bin::Sub
                                | Bin::Mul
                                | Bin::And
                                | Bin::Or
                                | Bin::Xor
                                | Bin::Shl
                                | Bin::LShr
                                | Bin::AShr,
                                ..,
                            )
                            | Op::Cast(..)
                            | Op::Cmp(..)
                            | Op::Select(..)
                            | Op::Extract(..) => true,
                            Op::Call(f, args) => {
                                !self.is_derivative_call(*f, args)
                                    && (safe_pure_call[*f as usize]
                                        || heap_handle_call[*f as usize]
                                        || self.fixed_read(i, allow_any_fixed, &ff))
                            }
                            _ => false,
                        };
                        if !hoistable {
                            keep.push(i);
                            continue;
                        }
                        let mut invariant = true;
                        for_each_operand(&self.insts[i as usize].op, |v| {
                            if let V::Inst(op) = v {
                                let db = def_block[op as usize];
                                if db == usize::MAX || in_loop[db] {
                                    invariant = false;
                                }
                            }
                        });
                        if invariant {
                            self.blocks[pre].body.push(i);
                            def_block[i as usize] = pre;
                            hoisted_count += 1;
                            loop_changed = true;
                            changed = true;
                        } else {
                            keep.push(i);
                        }
                    }
                    self.blocks[b].body = keep;
                }
            }
            hoisted.insert(h, hoisted_count);
        }
        changed
    }

    /// What kind of instruction `i` is for merging.
    pub(super) fn class(&self, effects: &[Effect], i: u32) -> Effect {
        match &self.insts[i as usize].op {
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => Effect::Pure,
            Op::Load(p) => {
                // A constant table reads the same whatever is stored. (Not a thread's own
                // variable, `Module::private_global`: a load after its store reads what was
                // stored, not what an earlier load read.)
                let base = match *p {
                    V::Inst(g) => match &self.insts[g as usize].op {
                        Op::Gep(_, base, _) => *base,
                        _ => *p,
                    },
                    _ => *p,
                };
                match base {
                    V::Global(g) if self.globals[g as usize].init.is_some() && !self.globals[g as usize].mutable => {
                        Effect::Pure
                    }
                    _ => Effect::Reads,
                }
            }
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => Effect::Writes,
            Op::Phi(_) => Effect::Lanes,
            Op::Call(f, args) if self.is_derivative_call(*f, args) => Effect::Lanes,
            Op::Call(f, _) => effects[*f as usize],
        }
    }

    /// Whether `dx.op.unary.*` call `f` with `args` is a quad derivative opcode (`83..=86`:
    /// `DerivCoarseX`, `DerivCoarseY`, `DerivFineX`, `DerivFineY`).
    fn is_derivative_call(&self, f: u32, args: &[V]) -> bool {
        let name = self.funcs[f as usize].name.as_str();
        let short = name.strip_prefix("dx.op.").unwrap_or(name);
        short.starts_with("unary.")
            && args
                .first()
                .and_then(|&a| self.int_value(a))
                .is_some_and(|k| matches!(k, 83..=86))
    }

    /// Whether the program holds a store to a buffer or an atomic in any reached
    /// block (texture stores change no buffer, and dead blocks cannot store).
    fn stores_to_buffers(&self, order: &[usize]) -> bool {
        let is_store: Vec<bool> = self
            .funcs
            .iter()
            .map(|f| {
                let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
                name.starts_with("bufferStore")
                    || name.starts_with("rawBufferStore")
                    || name.starts_with("atomic")
            })
            .collect();
        if !is_store.iter().any(|&s| s) {
            return false;
        }
        order.iter().flat_map(|&b| &self.blocks[b].body).any(|&i| {
            matches!(self.insts[i as usize].op, Op::Call(f, _) if is_store[f as usize])
        })
    }

    fn fixed_funcs(&self) -> FixedFuncs {
        let mut buf_load = Vec::with_capacity(self.funcs.len());
        let mut annotate = None;
        let mut binding = None;
        for (idx, f) in self.funcs.iter().enumerate() {
            let name = f.name.as_str();
            let short = name.strip_prefix("dx.op.").unwrap_or(name);
            buf_load.push(short.starts_with("rawBufferLoad") || short.starts_with("bufferLoad"));
            if name == "dx.op.annotateHandle" {
                annotate = Some(idx as u32);
            } else if name == "dx.op.createHandleFromBinding" {
                binding = Some(idx as u32);
            }
        }
        FixedFuncs { buf_load, annotate, binding }
    }

    /// [`FIXED`]: whether `i` reads a buffer the program cannot change:
    /// any buffer read where the program stores to none (`every`), else a
    /// read of one of the host's own tables, which no view of the title's
    /// lies in.
    fn fixed_read(&self, i: u32, every: bool, ff: &FixedFuncs) -> bool {
        let call = |v: V, expected_fn: Option<u32>| -> Option<&[V]> {
            let target = expected_fn?;
            let V::Inst(a) = v else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            (*f == target).then_some(&args[..])
        };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        if !ff.buf_load[*f as usize] {
            return false;
        }
        if every {
            return true;
        }
        // The handle's binding: (first, last, space, class), class 0 an SRV.
        let binding = || -> Option<bool> {
            let annotated = call(*args.get(1)?, ff.annotate)?;
            let made = call(*annotated.get(1)?, ff.binding)?;
            let V::Const(bind) = *made.get(1)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
                return None;
            };
            let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
                Const::Int(x) => Some(x as u64 & 0xffff_ffff),
                _ => None,
            };
            let tables = [SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES].map(u64::from);
            Some(tables.contains(&field(0)?) && field(2)? == u64::from(ROOT_CBV_SPACE) && field(3)? == 0)
        };
        binding().unwrap_or(false)
    }

    /// Per instruction: how the handles `createHandleFromHeap` makes with it as their index
    /// take it, [`UNIFORM_INDEX`] and [`NON_UNIFORM_INDEX`] (0: none does).
    ///
    /// A buffer's size query gets a handle of its own with a non-uniform index (the lowering's
    /// `size_view_handle`: AMD's `amdxc64` crashes, null read at 0x8, when a `getDimensions`
    /// shares a uniform heap handle with the buffer's loads). Its index is computed apart from
    /// the loads' handle's, the same way: one value for both, after a merge of the two, crashes
    /// the same compiler again (22 compute programs of the title on an RX 9070 XT, 25.x
    /// drivers). [`Self::merge`] keeps two such indices apart.
    pub(super) fn heap_index_kinds(&self) -> Vec<u8> {
        let mut kinds = vec![0u8; self.insts.len()];
        for blk in &self.blocks {
            for &id in &blk.body {
                let Op::Call(f, args) = &self.insts[id as usize].op else {
                    continue;
                };
                if !self.funcs[*f as usize]
                    .name
                    .starts_with("dx.op.createHandleFromHeap")
                {
                    continue;
                }
                // (opcode, index, samplerHeap, nonUniformIndex)
                let (Some(&V::Inst(index)), Some(&flag)) = (args.get(1), args.get(3)) else {
                    continue;
                };
                kinds[index as usize] |= match self.int_k(flag) {
                    Some((_, 0)) => UNIFORM_INDEX,
                    _ => NON_UNIFORM_INDEX,
                };
            }
        }
        kinds
    }

    /// [`FOLD`], [`REUSE`], [`FACTS`], [`LOADS`] and [`FIXED`]: one walk over the
    /// dominator tree. Returns whether anything changed.
    fn merge(&mut self, passes: u32, cfg: OptConfig) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let mut index_kinds = self.heap_index_kinds();
        // Two values that index handles of different kinds stay two (see
        // `heap_index_kinds`); a merge makes the kept one index both kinds.
        let kinds_apart = |kinds: &[u8], i: u32, first: V| {
            let V::Inst(f) = first else { return false };
            let (a, b) = (kinds[i as usize], kinds[f as usize]);
            a != 0 && b != 0 && a != b
        };
        // A value kept apart from the first of its key (by kind, above) is the
        // first of its own kind for that key: later equal values of that kind
        // merge into it rather than each staying apart. One map for `known`
        // (undone as the walk leaves a block, like `known`), one for the
        // block's reads and one for its joins (both cleared with theirs).
        let mut alt_known: FxHashMap<(u32, u8), u32> = FxHashMap::default();
        let mut alt_known_undo: Vec<(u32, u8)> = Vec::new();
        let mut alt_local: FxHashMap<(u32, u8), u32> = FxHashMap::default();
        let mut alt_read: FxHashMap<(u32, u8), u32> = FxHashMap::default();
        let mut alt_joins: FxHashMap<(u32, u8), u32> = FxHashMap::default();
        let effects = self.effects();
        let tree = self.dominator_tree();
        let fixed = (passes & FIXED != 0)
            .then(|| (!self.stores_to_buffers(&tree.order), self.fixed_funcs()));
        let regions =
            (passes & LOADS != 0 && cfg.dom_loads).then(|| self.memory_regions(&tree, &effects));
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut changed = false;
        // Joins of one value: until none is left (one gone can leave
        // another with one value).
        if passes & FOLD != 0 {
            let mut again = true;
            while again {
                again = false;
                for &b in &tree.order {
                    for &p in &self.blocks[b].phis {
                        if repl[p as usize].is_some() {
                            continue;
                        }
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            continue;
                        };
                        let mut one = None;
                        let mut same = true;
                        for &(v, _) in incoming {
                            let v = resolve(&repl, v);
                            if v == V::Inst(p) {
                                continue;
                            }
                            match one {
                                None => one = Some(v),
                                Some(o) if o == v => {}
                                Some(_) => same = false,
                            }
                        }
                        if let (true, Some(v)) = (same, one)
                            && !kinds_apart(&index_kinds, p, v)
                        {
                            if let V::Inst(f) = v {
                                index_kinds[f as usize] |= index_kinds[p as usize];
                            }
                            repl[p as usize] = Some(v);
                            again = true;
                            changed = true;
                        }
                    }
                }
            }
        }
        // The values every path to the block being walked has computed
        // (those of the blocks above it in the tree, and its own so far).
        let mut known = InstSet::default();
        let mut known_undo: Vec<(u64, u32)> = Vec::new();
        let mut local_known = InstSet::default();
        let mut known_dom_loads: FxHashMap<Key, V> = FxHashMap::default();
        let mut dom_loads_undo: Vec<Key> = Vec::new();
        // The reads of the block being walked since its last store.
        let mut read = InstSet::default();
        let mut facts = Facts::new(self.insts.len());
        let mut joins: FxHashMap<Vec<(usize, V)>, V> = FxHashMap::default();
        let (yes, no) = (self.bool(true), self.bool(false));
        enum Step {
            Enter(usize),
            Leave(usize, usize, usize, usize, usize, usize),
        }
        let mut steps = vec![Step::Enter(0)];
        while let Some(step) = steps.pop() {
            let b = match step {
                Step::Enter(b) => b,
                Step::Leave(known_mark, dom_mark, bits_mark, cmp_mark, nz_mark, alt_mark) => {
                    for (hash, idx) in known_undo.drain(known_mark..) {
                        known.remove(hash, idx);
                    }
                    for key in dom_loads_undo.drain(dom_mark..) {
                        known_dom_loads.remove(&key);
                    }
                    for key in alt_known_undo.drain(alt_mark..) {
                        alt_known.remove(&key);
                    }
                    for idx in facts.bits_undo.drain(bits_mark..) {
                        facts.bits[idx as usize] = 0;
                    }
                    for k in facts.compares_undo.drain(cmp_mark..) {
                        facts.compares.remove(&k);
                    }
                    for idx in facts.not_oeq_zero_undo.drain(nz_mark..) {
                        facts.not_oeq_zero[idx as usize] = false;
                    }
                    continue;
                }
            };
            let known_mark = known_undo.len();
            let dom_mark = dom_loads_undo.len();
            let bits_mark = facts.bits_undo.len();
            let cmp_mark = facts.compares_undo.len();
            let nz_mark = facts.not_oeq_zero_undo.len();
            let alt_mark = alt_known_undo.len();
            // Reached from one block alone, by one side of its branch: the
            // condition is that side's, here and in every block below.
            if passes & FACTS != 0
                && let [p] = tree.preds[b][..]
                && let Some(Term::CondBr(c, t, f)) = self.blocks[p].term
                && t != f
            {
                self.learn(resolve(&repl, c), b == t, &mut facts, 8);
            }
            let has_bits = !facts.bits_undo.is_empty();
            let has_nz = !facts.not_oeq_zero_undo.is_empty();
            let known_bit = |facts_bits: &[u8], v: V| match v {
                V::Inst(idx) => match facts_bits[idx as usize] {
                    2 => yes,
                    1 => no,
                    _ => v,
                },
                _ => v,
            };
            let mut region = regions.as_ref().map_or(0, |r| r[b]);
            local_known.clear();
            alt_local.clear();
            read.clear();
            alt_read.clear();
            // Two joins of the same values from the same blocks are one.
            if passes & REUSE != 0 && self.blocks[b].phis.len() > 1 {
                joins.clear();
                alt_joins.clear();
                for &p in &self.blocks[b].phis {
                    if repl[p as usize].is_some() {
                        continue;
                    }
                    let ty = self.insts[p as usize].ty;
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        continue;
                    };
                    let mut key: Vec<(usize, V)> = Vec::with_capacity(incoming.len() + 1);
                    for &(v, from) in incoming {
                        key.push((from, resolve(&repl, v)));
                    }
                    key.sort_unstable();
                    // The type too: an undefined value of one type is not
                    // that of another.
                    key.push((ty.0 as usize, V::Global(u32::MAX)));
                    match joins.get(&key) {
                        Some(&first) if !kinds_apart(&index_kinds, p, first) => {
                            if let V::Inst(f) = first {
                                index_kinds[f as usize] |= index_kinds[p as usize];
                            }
                            repl[p as usize] = Some(first);
                            changed = true;
                        }
                        Some(&first) => {
                            // Apart by kind: the first of this kind, if any.
                            let V::Inst(f) = first else { unreachable!() };
                            let slot = (f, index_kinds[p as usize]);
                            match alt_joins.get(&slot) {
                                Some(&r) => {
                                    repl[p as usize] = Some(V::Inst(r));
                                    changed = true;
                                }
                                None => {
                                    alt_joins.insert(slot, p);
                                }
                            }
                        }
                        None => {
                            joins.insert(key, V::Inst(p));
                        }
                    }
                }
            }
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            for i in body {
                map_operands(&mut self.insts[i as usize].op, |v| {
                    let v = resolve(&repl, v);
                    if !has_bits {
                        return v;
                    }
                    let bit = known_bit(&facts.bits, v);
                    changed |= bit != v;
                    bit
                });
                if has_nz {
                    match &self.insts[i as usize].op {
                        &Op::Bin(op, a, b, f) => {
                            let na = self.known_nz_cmp(&facts, a, yes, no);
                            let nb = self.known_nz_cmp(&facts, b, yes, no);
                            if na != a || nb != b {
                                self.insts[i as usize].op = Op::Bin(op, na, nb, f);
                                changed = true;
                            }
                        }
                        &Op::Select(c, t, f) => {
                            let nc = self.known_nz_cmp(&facts, c, yes, no);
                            let nt = self.known_nz_cmp(&facts, t, yes, no);
                            let nf = self.known_nz_cmp(&facts, f, yes, no);
                            if nc != c || nt != t || nf != f {
                                self.insts[i as usize].op = Op::Select(nc, nt, nf);
                                changed = true;
                            }
                        }
                        &Op::Cast(op, x) => {
                            let nx = self.known_nz_cmp(&facts, x, yes, no);
                            if nx != x {
                                self.insts[i as usize].op = Op::Cast(op, nx);
                                changed = true;
                            }
                        }
                        &Op::Cmp(p @ (pred::OEQ | pred::UNE), x, y)
                            if self.zero_tested(x, y).is_some_and(|z| {
                                matches!(z, V::Inst(zi) if facts.not_oeq_zero[zi as usize])
                            }) =>
                        {
                            repl[i as usize] = Some(if p == pred::OEQ { no } else { yes });
                            changed = true;
                            continue;
                        }
                        _ => {}
                    }
                }
                if !facts.compares.is_empty()
                    && let Op::Cmp(p, x, y) = self.insts[i as usize].op
                    && let Some(&holds) = facts.compares.get(&(p, x, y))
                {
                    repl[i as usize] = Some(if holds { yes } else { no });
                    changed = true;
                    continue;
                }
                if passes & FOLD != 0
                    && let Some(v) = self.simplify(i, &mut changed)
                    && !kinds_apart(&index_kinds, i, v)
                {
                    if let V::Inst(f) = v {
                        index_kinds[f as usize] |= index_kinds[i as usize];
                    }
                    repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                let class = self.class(&effects, i);
                let unchanging = match class {
                    Effect::Pure => passes & REUSE != 0,
                    Effect::Reads => fixed
                        .as_ref()
                        .is_some_and(|(every, ff)| self.fixed_read(i, *every, ff)),
                    _ => false,
                };
                if unchanging {
                    let keep_local = match cfg.cse {
                        CseScope::AllCrossBlock => false,
                        CseScope::NoFixedCrossBlock => {
                            class == Effect::Reads || self.is_host_table_or_extract(i)
                        }
                        CseScope::LocalPressureOps => {
                            class == Effect::Reads || self.is_pressure_local_op(i)
                        }
                        CseScope::AllBlockLocal => true,
                    };
                    if keep_local {
                        if let Lookup::Hit(first) =
                            local_known.get_or_insert(&self.insts, &self.types, i)
                        {
                            if !kinds_apart(&index_kinds, i, first) {
                                if let V::Inst(f) = first {
                                    index_kinds[f as usize] |= index_kinds[i as usize];
                                }
                                repl[i as usize] = Some(first);
                                changed = true;
                                continue;
                            }
                            let V::Inst(f) = first else { unreachable!() };
                            let slot = (f, index_kinds[i as usize]);
                            if let Some(&r) = alt_local.get(&slot) {
                                repl[i as usize] = Some(V::Inst(r));
                                changed = true;
                                continue;
                            }
                            alt_local.insert(slot, i);
                        }
                    } else {
                        match known.get_or_insert(&self.insts, &self.types, i) {
                            Lookup::Hit(first) if !kinds_apart(&index_kinds, i, first) => {
                                if let V::Inst(f) = first {
                                    index_kinds[f as usize] |= index_kinds[i as usize];
                                }
                                repl[i as usize] = Some(first);
                                changed = true;
                                continue;
                            }
                            Lookup::Hit(first) => {
                                // Apart by kind: the first of this kind, if any.
                                let V::Inst(f) = first else { unreachable!() };
                                let slot = (f, index_kinds[i as usize]);
                                if let Some(&r) = alt_known.get(&slot) {
                                    repl[i as usize] = Some(V::Inst(r));
                                    changed = true;
                                    continue;
                                }
                                alt_known.insert(slot, i);
                                alt_known_undo.push(slot);
                            }
                            Lookup::Inserted(hash) => known_undo.push((hash, i)),
                            Lookup::Unkeyable => {}
                        }
                    }
                } else if regions.is_some()
                    && class == Effect::Reads
                    && let Some(key) = self.raw_srv_key(i, region)
                {
                    if let Some(&first) = known_dom_loads.get(&key) {
                        if !kinds_apart(&index_kinds, i, first) {
                            if let V::Inst(f) = first {
                                index_kinds[f as usize] |= index_kinds[i as usize];
                            }
                            repl[i as usize] = Some(first);
                            changed = true;
                            continue;
                        }
                    } else {
                        known_dom_loads.insert(key.clone(), V::Inst(i));
                        dom_loads_undo.push(key);
                    }
                }
                // Reads of memory, and wave operations (the same lanes run
                // the whole block): the block's own earlier one.
                if passes & LOADS != 0
                    && matches!(class, Effect::Reads | Effect::Lanes)
                    && let Lookup::Hit(first) = read.get_or_insert(&self.insts, &self.types, i)
                {
                    if !kinds_apart(&index_kinds, i, first) {
                        if let V::Inst(f) = first {
                            index_kinds[f as usize] |= index_kinds[i as usize];
                        }
                        repl[i as usize] = Some(first);
                        changed = true;
                        continue;
                    }
                    // Apart by kind: the first of this kind, if any.
                    let V::Inst(f) = first else { unreachable!() };
                    let slot = (f, index_kinds[i as usize]);
                    if let Some(&r) = alt_read.get(&slot) {
                        repl[i as usize] = Some(V::Inst(r));
                        changed = true;
                        continue;
                    }
                    alt_read.insert(slot, i);
                }
                if class == Effect::Writes {
                    region = self.blocks.len() + i as usize;
                    read.clear();
                    alt_read.clear();
                }
                kept.push(i);
            }
            self.blocks[b].body = kept;
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                let c = resolve(&repl, c);
                let c = if has_bits { known_bit(&facts.bits, c) } else { c };
                let c = if has_nz {
                    self.known_nz_cmp(&facts, c, yes, no)
                } else {
                    c
                };
                self.blocks[b].term = Some(Term::CondBr(c, t, f));
            }
            steps.push(Step::Leave(
                known_mark,
                dom_mark,
                bits_mark,
                cmp_mark,
                nz_mark,
                alt_mark,
            ));
            for &c in tree.children[b].iter().rev() {
                steps.push(Step::Enter(c));
            }
        }
        if !changed {
            return false;
        }
        self.rewrite_values(&repl);
        true
    }

    pub(super) fn rewrite_values(&mut self, repl: &[Option<V>]) {
        // Everything that read a replaced value reads its replacement
        // (joins read values from blocks walked after them).
        for blk in &mut self.blocks {
            blk.phis.retain(|&p| repl[p as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(repl, v));
            }
        }
    }

    /// [`FACTS`]: a test made again behind a join. The lowering joins a
    /// register's "not found" constant (`v_mov_b32 v, -1` ahead of a
    /// search the console code skips when a uniform test says so) with what
    /// the search found, asks whether the join is that constant, and the
    /// console code then makes the same test again on the "found" side
    /// (`dd24ff46af3ae6ee`: `count == 0` before each of two record searches).
    /// Every path to that second test has the first one's other outcome,
    /// but no branch dominates it, so [`FACTS`] cannot say so. AMD's D3D12
    /// compiler (RDNA 3 and 3.5) takes such a second branch the wrong way so
    /// the program stores nothing. Run on AMD hosts only: once the test is
    /// folded, [`REUSE`] may give code after a divergent loop a handle made
    /// in the loop's header, which WARP loses for lanes that left early.
    ///
    /// A block of joins and at most a compare of one of them with an integer
    /// constant, its branch's condition, is bypassed on each incoming edge
    /// whose joined constant decides the branch: that edge goes straight to
    /// the side taken. Only when it lets [`FACTS`] fold a repeated test.
    /// Returns whether any edge changed.
    /// Ported from MrEikka/jaxe (`735b23a2`, GPL-3.0-or-later).
    fn thread(&mut self) -> bool {
        if self.blocks.len() < 2 {
            return false;
        }
        let tree = self.dominator_tree();
        let mut number = vec![usize::MAX; self.blocks.len()];
        for (k, &b) in tree.order.iter().enumerate() {
            number[b] = k;
        }
        let dominates = |a: usize, mut x: usize| loop {
            if x == a {
                return true;
            }
            if x == 0 || number[x] == usize::MAX {
                return false;
            }
            x = tree.idom[x];
        };
        let terms: Vec<Option<Term>> = self.blocks.iter().map(|blk| blk.term).collect();
        let said = |x: usize, touched: &[bool]| {
            let mut held = Vec::new();
            let mut y = x;
            while number[y] != usize::MAX {
                if touched[y] {
                    return None;
                }
                if let [p] = tree.preds[y][..]
                    && let Some(Term::CondBr(c, t, f)) = terms[p]
                    && t != f
                {
                    if touched[p] {
                        return None;
                    }
                    held.push((c, y == t));
                }
                if y == 0 {
                    break;
                }
                y = tree.idom[y];
            }
            Some(held)
        };
        let mut branches: FxHashMap<V, Vec<usize>> = FxHashMap::default();
        let mut readers: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
        for &b in &tree.order {
            let blk = &self.blocks[b];
            for &i in &blk.phis {
                if let Op::Phi(incoming) = &self.insts[i as usize].op {
                    for &(v, from) in incoming {
                        if let V::Inst(x) = v {
                            readers.entry(x).or_default().push(from);
                        }
                    }
                }
            }
            for &i in &blk.body {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(x) = v {
                        readers.entry(x).or_default().push(b);
                    }
                });
            }
            if let Some(Term::CondBr(c, t, f)) = blk.term
                && t != f
            {
                branches.entry(c).or_default().push(b);
                if let V::Inst(x) = c {
                    readers.entry(x).or_default().push(b);
                }
            }
        }
        let mut touched = vec![false; self.blocks.len()];
        let mut changed = false;
        for &b in &tree.order {
            let Some(Term::CondBr(V::Inst(ci), t, f)) = self.blocks[b].term else {
                continue;
            };
            if t == f || t == b || f == b || touched[b] || touched[t] || touched[f] {
                continue;
            }
            let phis = &self.blocks[b].phis;
            let (join, cmp) = match (&self.blocks[b].body[..], &self.insts[ci as usize].op) {
                ([], _) if phis.contains(&ci) => (ci, None),
                ([only], &Op::Cmp(p, x, y))
                    if *only == ci && (pred::EQ..=pred::SLE).contains(&p) =>
                {
                    match (x, y) {
                        (V::Inst(j), k) if phis.contains(&j) && self.int_k(k).is_some() => {
                            (j, Some((p, k, false)))
                        }
                        (k, V::Inst(j)) if phis.contains(&j) && self.int_k(k).is_some() => {
                            (j, Some((p, k, true)))
                        }
                        _ => continue,
                    }
                }
                _ => continue,
            };
            let Op::Phi(incoming) = &self.insts[join as usize].op else {
                continue;
            };
            let mut moved: Vec<usize> = Vec::new();
            let mut sides = None;
            for &(v, from) in incoming {
                let Some((bits, x)) = self.int_k(v) else {
                    continue;
                };
                let holds = match cmp {
                    None => x != 0,
                    Some((p, k, swapped)) => {
                        let (_, y) = self.int_k(k).expect("a constant");
                        let (l, r) = if swapped { (y, x) } else { (x, y) };
                        let (sl, sr) = (signed(bits, l), signed(bits, r));
                        match p {
                            pred::EQ => l == r,
                            pred::NE => l != r,
                            pred::IUGT => l > r,
                            pred::IUGE => l >= r,
                            pred::IULT => l < r,
                            pred::IULE => l <= r,
                            pred::SGT => sl > sr,
                            pred::SGE => sl >= sr,
                            pred::SLT => sl < sr,
                            _ => sl <= sr,
                        }
                    }
                };
                let these = if holds { (t, f) } else { (f, t) };
                if from == b || touched[from] || *sides.get_or_insert(these) != these {
                    moved.clear();
                    break;
                }
                if !moved.contains(&from) {
                    moved.push(from);
                }
            }
            let Some((side, other)) = sides else { continue };
            let left: Vec<usize> = tree.preds[b]
                .iter()
                .copied()
                .filter(|p| !moved.contains(p))
                .collect();
            if moved.is_empty()
                || left.is_empty()
                || !self.blocks[side].phis.is_empty()
                || tree.preds[other][..] != [b]
            {
                continue;
            }
            let own = phis.iter().copied().chain(std::iter::once(ci));
            if !own.into_iter().all(|i| {
                readers
                    .get(&i)
                    .is_none_or(|rs| rs.iter().all(|&r| r == b || dominates(other, r)))
            }) {
                continue;
            }
            let mut above = left[0];
            for &p in &left[1..] {
                let (mut x, mut y) = (above, p);
                while x != y {
                    while number[x] > number[y] {
                        x = tree.idom[x];
                    }
                    while number[y] > number[x] {
                        y = tree.idom[y];
                    }
                }
                above = x;
            }
            let Some(moved_said) = moved
                .iter()
                .map(|&from| said(from, &touched))
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            let again = said(above, &touched).is_some_and(|held| {
                held.into_iter().any(|(c, holds)| {
                    moved_said.iter().all(|s| s.contains(&(c, !holds)))
                        && branches
                            .get(&c)
                            .is_some_and(|bs| bs.iter().any(|&x| dominates(other, x)))
                })
            });
            if !again {
                continue;
            }
            for &from in &moved {
                let to = |s: usize| if s == b { side } else { s };
                self.blocks[from].term = match self.blocks[from].term {
                    Some(Term::Br(s)) => Some(Term::Br(to(s))),
                    Some(Term::CondBr(_, s1, s2)) if to(s1) == to(s2) => Some(Term::Br(to(s1))),
                    Some(Term::CondBr(c, s1, s2)) => Some(Term::CondBr(c, to(s1), to(s2))),
                    term => term,
                };
                touched[from] = true;
            }
            for k in 0..self.blocks[b].phis.len() {
                let p = self.blocks[b].phis[k];
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    incoming.retain(|&(_, from)| !moved.contains(&from));
                }
            }
            touched[b] = true;
            touched[side] = true;
            touched[other] = true;
            changed = true;
        }
        changed
    }

    /// [`FOLD`]: a branch on a constant goes one way. The side not taken
    /// loses the branching block's values at its joins, and so do the joins
    /// of blocks that nothing reaches any more. Returns whether a branch
    /// changed.
    fn prune(&mut self) -> bool {
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else {
                continue;
            };
            // Both sides one block: two edges into it, left as they are.
            if t == f {
                continue;
            }
            let Some((_, k)) = self.int_k(c) else {
                continue;
            };
            let (taken, not) = if k != 0 { (t, f) } else { (f, t) };
            self.blocks[b].term = Some(Term::Br(taken));
            changed = true;
            for n in 0..self.blocks[not].phis.len() {
                let p = self.blocks[not].phis[n];
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    incoming.retain(|&(_, from)| from != b);
                }
            }
        }
        if !changed {
            return false;
        }
        let reached = self.reached();
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for (_, blk) in blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &p in &blk.phis {
                if let Op::Phi(incoming) = &mut insts[p as usize].op {
                    incoming.retain(|&(_, from)| reached[from]);
                }
            }
        }
        true
    }

    /// [`FOLD`]: an `i32` join that only carries float bits is an `f32` join. A join is
    /// retyped when everything it takes is `bitcast` of an `f32`, a constant other than a
    /// signalling NaN (the `f32` constant of the same bits), `undef`, or another such join,
    /// and everything that reads it is `bitcast` to `f32` or another such join; joins that
    /// read each other are retyped together or not at all, and only where one of them is
    /// read as a float. The bitcasts on the loop's edges go: every value is the same bits.
    /// Returns whether a join changed.
    ///
    /// Ported from neon-agi/tequila `3b383a4`.
    fn retype_float_phis(&mut self) -> bool {
        let Some(i32t) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Int(32))
            .map(|i| Ty(i as u32))
        else {
            return false;
        };
        let Some(f32t) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Float)
            .map(|i| Ty(i as u32))
        else {
            return false;
        };

        let n_insts = self.insts.len();
        let mut is_cand = vec![false; n_insts];
        let mut init_cands: Vec<u32> = Vec::new();
        for blk in &self.blocks {
            for &p in &blk.phis {
                if self.insts[p as usize].ty == i32t
                    && matches!(&self.insts[p as usize].op, Op::Phi(inc) if !inc.is_empty())
                {
                    is_cand[p as usize] = true;
                    init_cands.push(p);
                }
            }
        }
        if init_cands.is_empty() {
            return false;
        }

        // Who reads each candidate: instructions, and joins (with the joins' own inputs).
        let mut non_phi_users: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        let mut phi_consumers: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        let mut phi_inputs: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        for blk in &self.blocks {
            for &p in &blk.phis {
                if let Op::Phi(inc) = &self.insts[p as usize].op {
                    for &(v, _) in inc {
                        if let V::Inst(src) = v
                            && is_cand[src as usize]
                        {
                            phi_consumers.entry(src).or_default().push(p);
                            if is_cand[p as usize] {
                                phi_inputs.entry(p).or_default().push(src);
                            }
                        }
                    }
                }
            }
            for &id in &blk.body {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v
                        && is_cand[src as usize]
                    {
                        non_phi_users.entry(src).or_default().push(id);
                    }
                });
            }
        }

        let is_bitcast_f32_to_i32 = |m: &Self, v: V| -> Option<V> {
            let V::Inst(src) = v else { return None };
            match m.insts[src as usize].op {
                Op::Cast(Cast::Bitcast, f_val) if m.type_of(f_val) == f32t => Some(f_val),
                _ => None,
            }
        };
        let is_bitcast_i32_to_f32 = |m: &Self, uid: u32, pid: u32| -> bool {
            matches!(
                m.insts[uid as usize].op,
                Op::Cast(Cast::Bitcast, V::Inst(src)) if src == pid && m.insts[uid as usize].ty == f32t
            )
        };

        // Read by anything but a bitcast to `f32` (or a join): the bits are an integer.
        for &p in &init_cands {
            let ok = non_phi_users
                .get(&p)
                .is_none_or(|us| us.iter().all(|&u| is_bitcast_i32_to_f32(self, u, p)));
            if !ok {
                is_cand[p as usize] = false;
            }
        }

        // Down to the joins whose every input and every reading join is a candidate.
        let prune = |m: &Self, is_cand: &mut [bool]| {
            let mut work = std::collections::VecDeque::new();
            let mut in_q = vec![false; n_insts];
            for &p in &init_cands {
                if is_cand[p as usize] {
                    work.push_back(p);
                    in_q[p as usize] = true;
                }
            }
            while let Some(p) = work.pop_front() {
                in_q[p as usize] = false;
                if !is_cand[p as usize] {
                    continue;
                }
                let consumers_ok = phi_consumers
                    .get(&p)
                    .is_none_or(|qs| qs.iter().all(|&q| is_cand[q as usize]));
                let inputs_ok = consumers_ok
                    && match &m.insts[p as usize].op {
                        Op::Phi(inc) => inc.iter().all(|&(v, _)| match v {
                            V::Inst(src) => {
                                is_cand[src as usize] || is_bitcast_f32_to_i32(m, v).is_some()
                            }
                            // Not a signalling NaN: a host may quiet one written as a float.
                            V::Const(c) => match m.consts[c as usize].1 {
                                Const::Int(bits) => {
                                    let b32 = bits as u32;
                                    !((b32 & 0x7fc0_0000) == 0x7f80_0000
                                        && (b32 & 0x003f_ffff) != 0)
                                }
                                Const::Undef => true,
                                _ => false,
                            },
                            _ => false,
                        }),
                        _ => false,
                    };
                if !inputs_ok {
                    is_cand[p as usize] = false;
                    for &q in phi_consumers.get(&p).into_iter().flatten() {
                        if is_cand[q as usize] && !in_q[q as usize] {
                            in_q[q as usize] = true;
                            work.push_back(q);
                        }
                    }
                    for &src in phi_inputs.get(&p).into_iter().flatten() {
                        if is_cand[src as usize] && !in_q[src as usize] {
                            in_q[src as usize] = true;
                            work.push_back(src);
                        }
                    }
                }
            }
        };
        prune(self, &mut is_cand);

        // Only joins that lead to a float read: nothing to gain elsewhere.
        let mut reaches_bitcast = vec![false; n_insts];
        let mut rq = std::collections::VecDeque::new();
        for &p in &init_cands {
            if is_cand[p as usize] && !non_phi_users.get(&p).is_none_or(Vec::is_empty) {
                reaches_bitcast[p as usize] = true;
                rq.push_back(p);
            }
        }
        while let Some(q) = rq.pop_front() {
            for &src in phi_inputs.get(&q).into_iter().flatten() {
                if is_cand[src as usize] && !reaches_bitcast[src as usize] {
                    reaches_bitcast[src as usize] = true;
                    rq.push_back(src);
                }
            }
        }
        for &p in &init_cands {
            is_cand[p as usize] &= reaches_bitcast[p as usize];
        }
        prune(self, &mut is_cand);

        let mut cand_list: Vec<u32> = init_cands
            .iter()
            .copied()
            .filter(|&p| is_cand[p as usize])
            .collect();
        if cand_list.is_empty() {
            return false;
        }
        cand_list.sort_unstable();

        // Each bitcast of a retyped join to `f32` is the join.
        let mut repl: Vec<Option<V>> = vec![None; n_insts];
        for &p in &cand_list {
            if let Some(users) = non_phi_users.get(&p) {
                for &u in users {
                    repl[u as usize] = Some(V::Inst(p));
                }
            }
        }
        let mut new_phis: Vec<(u32, Vec<(V, usize)>)> = Vec::with_capacity(cand_list.len());
        for &p in &cand_list {
            let Op::Phi(inc) = self.insts[p as usize].op.clone() else {
                continue;
            };
            let mut next_inc = Vec::with_capacity(inc.len());
            for (v, pred_blk) in inc {
                let mapped = match v {
                    V::Inst(src) if is_cand[src as usize] => V::Inst(src),
                    V::Inst(src) => match self.insts[src as usize].op {
                        Op::Cast(Cast::Bitcast, f_val) => resolve(&repl, f_val),
                        _ => unreachable!("a retyped join takes a bitcast"),
                    },
                    V::Const(c) => match self.consts[c as usize].1 {
                        Const::Int(bits) => self.f32(bits as u32),
                        Const::Undef => self.undef(f32t),
                        _ => unreachable!("a retyped join takes an integer constant"),
                    },
                    _ => unreachable!("a retyped join takes an instruction or a constant"),
                };
                next_inc.push((mapped, pred_blk));
            }
            new_phis.push((p, next_inc));
        }
        for (p, next_inc) in new_phis {
            self.insts[p as usize].ty = f32t;
            self.insts[p as usize].op = Op::Phi(next_inc);
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&id| repl[id as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// Whether instruction `i` must stay whatever reads it.
    pub(super) fn has_effect(&self, effects: &[Effect], i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => effects[*f as usize] == Effect::Writes,
            _ => false,
        }
    }

    /// [`DEAD`]: keeps the instructions with an effect, the branch
    /// conditions, and what they read, transitively; the rest leave their
    /// blocks. Blocks no branch reaches are emptied (they are not written).
    fn drop_dead(&mut self) {
        let effects = self.effects();
        let reached = self.reached();
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                if self.has_effect(&effects, i) {
                    mark(&mut live, &mut work, V::Inst(i));
                }
            }
            if let Some(Term::CondBr(c, ..)) = blk.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        for (b, blk) in self.blocks.iter_mut().enumerate() {
            if reached[b] {
                blk.body.retain(|&i| live[i as usize]);
                blk.phis.retain(|&i| live[i as usize]);
            } else {
                blk.body.clear();
                blk.phis.clear();
            }
        }
        self.drop_unused_functions();
        self.drop_unused_tables();
    }

    /// See [`Usage`]: over the blocks reached from the entry.
    pub(crate) fn usage(&self) -> Usage {
        let mut u = Usage::default();
        let reached = self.reached();
        let wide = |ty: Ty| self.types[ty.0 as usize] == TypeDef::Int(64);
        let low16 = |ty: Ty| matches!(self.types[ty.0 as usize], TypeDef::Half | TypeDef::Int(16));
        let mut call_kind = Vec::with_capacity(self.funcs.len());
        let mut annotate_id = None;
        for (idx, f) in self.funcs.iter().enumerate() {
            let full = f.name.as_str();
            if full == "dx.op.annotateHandle" {
                annotate_id = Some(idx as u32);
            }
            let name = full.strip_prefix("dx.op.").unwrap_or(full);
            let kind = if name.starts_with("wave") || name.starts_with("quad") {
                UsageCall::Wave
            } else if name == "createHandleFromHeap" {
                UsageCall::Heap
            } else if name == "annotateHandle" {
                UsageCall::Annotate
            } else if name == "discard" {
                UsageCall::Discard
            } else if name.starts_with("atomic") && name.ends_with(".i64") {
                UsageCall::Atomic64
            } else if name.starts_with("rawBufferStore")
                || name.starts_with("bufferStore")
                || name.starts_with("textureStore")
                || name.starts_with("atomic")
                || name == "bufferUpdateCounter"
            {
                UsageCall::UavWrite
            } else if name.starts_with("textureLoad") || name.starts_with("bufferLoad") {
                UsageCall::TypedLoad
            } else {
                UsageCall::Other
            };
            call_kind.push(kind);
        }
        // The first field of a handle's annotation: its kind, with the UAV
        // bit; the second: the component type and count.
        let annotation = |h: V| -> Option<(i64, i64)> {
            let target = annotate_id?;
            let V::Inst(a) = h else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            if *f != target {
                return None;
            }
            let V::Const(props) = *args.get(2)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
                return None;
            };
            match (
                &self.consts[fields[0] as usize].1,
                &self.consts[fields[1] as usize].1,
            ) {
                (Const::Int(kind), Const::Int(components)) => Some((*kind, *components)),
                _ => None,
            }
        };
        for (_, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in blk.phis.iter().chain(&blk.body) {
                let inst = &self.insts[i as usize];
                u.int64 |= wide(inst.ty);
                u.native_low_precision |= low16(inst.ty);
                for_each_operand(&inst.op, |v| {
                    let vt = self.type_of(v);
                    u.int64 |= wide(vt);
                    u.native_low_precision |= low16(vt);
                });
                let Op::Call(f, args) = &inst.op else {
                    continue;
                };
                match call_kind[*f as usize] {
                    UsageCall::Wave => u.wave_ops = true,
                    UsageCall::Heap => match args.get(2).and_then(|&s| self.int_k(s)) {
                        Some((_, 0)) => u.heap_views = true,
                        _ => u.heap_samplers = true,
                    },
                    UsageCall::Annotate => {
                        u.rovs |= annotation(V::Inst(i))
                            .is_some_and(|(kind, _)| kind & 0x2000 != 0);
                    }
                    UsageCall::Atomic64 => {
                        u.atomic64 = true;
                        u.uav_writes = true;
                    }
                    UsageCall::Discard => u.discard = true,
                    UsageCall::UavWrite => u.uav_writes = true,
                    UsageCall::TypedLoad => {
                        u.typed_uav_loads |= args.get(1).and_then(|&h| annotation(h)).is_none_or(
                            |(kind, components)| kind & 0x1000 != 0 && components >> 8 & 0xff > 1,
                        );
                    }
                    UsageCall::Other => {}
                }
            }
        }
        u
    }

    /// A constant table no remaining load reads leaves the module (the
    /// validator refuses an internal declaration nothing uses). Shared
    /// memory stays declared whether it is read or not.
    fn drop_unused_tables(&mut self) {
        let mut used: Vec<bool> = self.globals.iter().map(|g| g.init.is_none()).collect();
        if used.iter().all(|&u| u) {
            return;
        }
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Global(g) = v {
                        used[g as usize] = true;
                    }
                });
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Global(g)) = md {
                used[*g as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.globals.retain(|_| {
            old += 1;
            used[old - 1]
        });
        let renumber = |v: V| match v {
            V::Global(g) if used.get(g as usize).copied().unwrap_or(false) => {
                V::Global(new[g as usize])
            }
            v => v,
        };
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut self.insts[i as usize].op, renumber);
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = renumber(*v);
            }
        }
    }

    /// Declarations no remaining call names leave the module (the validator
    /// refuses an external function nothing uses); the others keep their
    /// order, so `main` stays function 0.
    fn drop_unused_functions(&mut self) {
        let mut used: Vec<bool> = self.funcs.iter().map(|f| f.body).collect();
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                if let Op::Call(f, _) = self.insts[i as usize].op {
                    used[f as usize] = true;
                }
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                used[*f as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.funcs.retain(|_| {
            old += 1;
            used[old - 1]
        });
        self.func_ids = self
            .funcs
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i as u32))
            .collect();
        // Renumber only instructions still in blocks (detached dead instructions
        // are never read again and may hold stale function indices from earlier
        // `drop_unused_functions` passes).
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                if let Op::Call(f, _) = &mut self.insts[i as usize].op {
                    *f = new[*f as usize];
                }
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                *f = new[*f as usize];
            }
        }
    }
}

/// A join [`Module::tails`] may copy into its predecessors.
#[derive(Debug)]
struct Tail {
    block: usize,
    /// Its joins, instructions and branch.
    lines: usize,
    /// The blocks that branch to it, each once, in reverse postorder.
    preds: Vec<usize>,
    /// Whether a block below it reads one of its values.
    read_below: bool,
}

/// How much bigger [`Module::tails`] may make a program: an eighth of its
/// joins, instructions and branches.
const TAILS_GROWTH: usize = 8;

/// At most this many joins are copied in one program.
const TAILS_ROUNDS: usize = 1024;

/// Whether `k`, the opcode of a `dx.op` call, may not be copied apart (wave,
/// quad, derivatives, implicit-LOD samples, barriers, mesh output counts).
fn shared_opcode(k: i64) -> bool {
    matches!(
        k,
        60 | 61 | 64 | 80 | 81 | 83..=86 | 110..=123 | 165..=168 | 173..=175 | 222 | 244..=246 | 255
    )
}

impl Module {
    /// Whether instruction `i` must run once for the lanes of every path that
    /// reaches it.
    fn shared(&self, i: u32) -> bool {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        let func = &self.funcs[*f as usize];
        let Some(name) = func.name.strip_prefix("dx.op.") else {
            return true;
        };
        func.attr == Some(Attr::NoDuplicate)
            || ["wave", "quad", "deriv", "barrier", "calculateLOD"]
                .iter()
                .any(|p| name.starts_with(p))
            || args.first().and_then(|&a| self.int_value(a)).is_none_or(shared_opcode)
    }

    /// [`TAILS`]: copies side-entered join tails inside loops into each of
    /// their predecessors, smallest first, rolling back all copies if finishing
    /// would exceed the 1/8 growth budget ([`TAILS_GROWTH`]) or round cap
    /// ([`TAILS_ROUNDS`]). Exact: preserves loop structure, reducibility, and
    /// cross-lane semantics. Ported from `Edynu/larp-amd-rdna`
    /// (`8043e27b`, `8e709ff4`, `fe091163`, `ef5c6921`).
    pub(super) fn tails(&mut self) -> usize {
        let mut budget = None;
        let mut before: Option<(Vec<super::Inst>, Vec<super::Block>, usize)> = None;
        let mut copied = 0;
        loop {
            let (lines, candidates) = self.tail_candidates();
            if candidates.is_empty() {
                return copied;
            }
            let budget = *budget.get_or_insert(lines + lines / TAILS_GROWTH);
            let next = candidates
                .into_iter()
                .find(|c| lines + c.lines * (c.preds.len() - 1) <= budget)
                .filter(|_| copied < TAILS_ROUNDS);
            let Some(s) = next else {
                if let Some((insts, blocks, consts)) = before {
                    self.insts = insts;
                    self.blocks = blocks;
                    for c in self.consts.drain(consts..) {
                        self.const_ids.remove(&c);
                    }
                }
                return 0;
            };
            if before.is_none() {
                before = Some((self.insts.clone(), self.blocks.clone(), self.consts.len()));
            }
            self.copy_into_predecessors(&s);
            copied += 1;
        }
    }

    /// The program's size (joins, instructions and branches of the blocks
    /// reached), and the blocks [`Module::tails`] may copy, smallest first.
    fn tail_candidates(&self) -> (usize, Vec<Tail>) {
        const NONE: usize = usize::MAX;
        let n = self.blocks.len();
        if n == 0 {
            return (0, Vec::new());
        }
        let (rpo, preds, idom) = self.analyze();
        let succs = |b: usize| successors(self.blocks[b].term);
        let size = |b: usize| self.blocks[b].phis.len() + self.blocks[b].body.len() + 1;
        let lines = rpo.iter().map(|&b| size(b)).sum();
        let mut num = vec![NONE; n];
        for (k, &b) in rpo.iter().enumerate() {
            num[b] = k;
        }
        let mut kids = vec![Vec::new(); n];
        for &b in &rpo[1..] {
            kids[idom[b]].push(b);
        }
        let (mut enter, mut leave) = (vec![0usize; n], vec![0usize; n]);
        let mut clock = 1;
        let mut stack = vec![(0usize, 0usize)];
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            if let Some(&c) = kids[b].get(k) {
                top.1 += 1;
                enter[c] = clock;
                clock += 1;
                stack.push((c, 0));
            } else {
                leave[b] = clock;
                clock += 1;
                stack.pop();
            }
        }
        let dominates = |a: usize, b: usize| enter[a] <= enter[b] && leave[b] <= leave[a];
        let mut header = vec![false; n];
        let mut latch = vec![false; n];
        let mut latches = vec![Vec::new(); n];
        for &b in &rpo {
            for &s in succs(b).iter() {
                if dominates(s, b) {
                    header[s] = true;
                    latch[b] = true;
                    latches[s].push(b);
                } else if num[s] <= num[b] {
                    return (lines, Vec::new());
                }
            }
        }
        if !header.contains(&true) {
            return (lines, Vec::new());
        }
        let mut inner = vec![NONE; n];
        let mut outer = vec![NONE; n];
        let mut seen = vec![NONE; n];
        for &h in rpo.iter().filter(|&&h| header[h]) {
            outer[h] = inner[h];
            seen[h] = h;
            inner[h] = h;
            let mut stack = latches[h].clone();
            while let Some(x) = stack.pop() {
                if seen[x] != h {
                    seen[x] = h;
                    inner[x] = h;
                    stack.extend(&preds[x]);
                }
            }
        }
        let within = |x: usize, l: usize| {
            let mut c = inner[x];
            while c != NONE {
                if c == l {
                    return true;
                }
                c = outer[c];
            }
            false
        };
        // Immediate post-dominators from a synthetic exit node `n`.
        let exit = n;
        let ends: Vec<usize> = rpo.iter().copied().filter(|&b| succs(b).is_empty()).collect();
        let mut back = Vec::new();
        let mut reached = vec![false; n + 1];
        reached[exit] = true;
        let mut stack = vec![(exit, 0usize)];
        while let Some(top) = stack.last_mut() {
            let (x, k) = *top;
            top.1 += 1;
            let next = if x == exit { ends.get(k) } else { preds[x].get(k) };
            match next {
                Some(&p) if !reached[p] => {
                    reached[p] = true;
                    stack.push((p, 0));
                }
                Some(_) => {}
                None => {
                    back.push(x);
                    stack.pop();
                }
            }
        }
        back.reverse();
        let mut rnum = vec![NONE; n + 1];
        for (k, &x) in back.iter().enumerate() {
            rnum[x] = k;
        }
        let mut ipdom = vec![NONE; n + 1];
        ipdom[exit] = exit;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &back[1..] {
                let s = succs(b);
                let to_exit = [exit];
                let outs: &[usize] = if s.is_empty() { &to_exit } else { &s };
                let mut new = NONE;
                for &p in outs {
                    if ipdom[p] == NONE {
                        continue;
                    }
                    new = if new == NONE {
                        p
                    } else {
                        let (mut x, mut y) = (p, new);
                        while x != y {
                            while rnum[x] > rnum[y] {
                                x = ipdom[x];
                            }
                            while rnum[y] > rnum[x] {
                                y = ipdom[y];
                            }
                        }
                        x
                    };
                }
                if new != ipdom[b] {
                    ipdom[b] = new;
                    changed = true;
                }
            }
        }
        let folded_latch = |s: usize, e: usize| {
            let k = &self.blocks[e];
            latch[e] && k.phis.is_empty() && k.body.is_empty() && preds[e] == [s]
        };
        let placed = |s: usize| {
            let l = inner[s];
            s != 0
                && l != NONE
                && !header[s]
                && !latch[s]
                && succs(s).iter().all(|&t| within(t, l) && !folded_latch(s, t))
                && preds[s].iter().all(|&p| inner[p] == l)
        };
        let mut region = vec![NONE; n];
        let mut checked = vec![false; n];
        let mut found = Vec::new();
        let mut members = Vec::new();
        let mut stack = Vec::new();
        for &b in &rpo {
            let Some(Term::CondBr(_, t, f)) = self.blocks[b].term else {
                continue;
            };
            let pd = ipdom[b];
            if t == f || inner[b] == NONE || pd == NONE || pd == exit || inner[pd] != inner[b] {
                continue;
            }
            members.clear();
            stack.clear();
            stack.extend([t, f].into_iter().filter(|&s| !dominates(s, b)));
            while let Some(x) = stack.pop() {
                if x == pd || x == b || region[x] == b {
                    continue;
                }
                region[x] = b;
                members.push(x);
                stack.extend(succs(x).iter().copied().filter(|&s| !dominates(s, x)));
            }
            for &x in &members {
                if !checked[x] && preds[x].iter().any(|&p| p != b && region[p] != b) {
                    checked[x] = true;
                    if placed(x) {
                        found.push(x);
                    }
                }
            }
        }
        if found.is_empty() {
            return (lines, Vec::new());
        }
        let mut def = vec![NONE; self.insts.len()];
        for &b in &rpo {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                def[i as usize] = b;
            }
        }
        let defined = |v: V| match v {
            V::Inst(i) => Some(def[i as usize]).filter(|&d| d != NONE),
            _ => None,
        };
        let number = |v: V| self.joinable(self.type_of(v));
        let mut escapes = vec![false; n];
        let mut read_below = vec![false; n];
        for &u in &rpo {
            let blk = &self.blocks[u];
            for &p in &blk.phis {
                if let Op::Phi(incoming) = &self.insts[p as usize].op {
                    for &(v, from) in incoming {
                        if let Some(d) = defined(v)
                            && (from != d || d == u)
                        {
                            read_below[d] = true;
                            escapes[d] |= d == u || !number(v);
                        }
                    }
                }
            }
            for &i in &blk.body {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let Some(d) = defined(v)
                        && d != u
                    {
                        read_below[d] = true;
                        escapes[d] |= !number(v);
                    }
                });
            }
            if let Some(Term::CondBr(c, ..)) = blk.term
                && let Some(d) = defined(c)
                && d != u
            {
                read_below[d] = true;
                escapes[d] |= !number(c);
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, v) = md
                && let Some(d) = defined(*v)
            {
                escapes[d] = true;
            }
        }
        found.retain(|&s| {
            let blk = &self.blocks[s];
            !escapes[s]
                && blk.phis.iter().all(|&p| {
                    matches!(
                        &self.insts[p as usize].op,
                        Op::Phi(incoming) if preds[s].iter().all(|q| incoming.iter().any(|x| x.1 == *q))
                    )
                })
                && !blk.body.iter().any(|&i| self.shared(i))
        });
        let mut out: Vec<Tail> = found
            .into_iter()
            .map(|s| {
                let mut from = Vec::new();
                for &p in &preds[s] {
                    if !from.contains(&p) {
                        from.push(p);
                    }
                }
                Tail {
                    block: s,
                    lines: size(s),
                    preds: from,
                    read_below: read_below[s],
                }
            })
            .collect();
        out.sort_by_key(|c| (c.lines, num[c.block]));
        (lines, out)
    }

    /// Copies block `s.block` into each of its predecessors ([`Module::tails`]);
    /// the block is left empty and nothing reaches it.
    fn copy_into_predecessors(&mut self, s: &Tail) {
        let b = s.block;
        let phis = std::mem::take(&mut self.blocks[b].phis);
        let body = std::mem::take(&mut self.blocks[b].body);
        let term = self.blocks[b].term;
        let mut copies: Vec<(usize, FxHashMap<u32, V>)> = Vec::with_capacity(s.preds.len());
        for &q in &s.preds {
            let mut map: FxHashMap<u32, V> = FxHashMap::default();
            for &p in &phis {
                if let Op::Phi(incoming) = &self.insts[p as usize].op
                    && let Some(&(v, _)) = incoming.iter().find(|x| x.1 == q)
                {
                    map.insert(p, v);
                }
            }
            let target = match self.blocks[q].term {
                Some(Term::Br(t)) if t == b => q,
                Some(Term::CondBr(c, t, f)) => {
                    let nb = self.new_block();
                    let to = |x: usize| if x == b { nb } else { x };
                    self.blocks[q].term = Some(Term::CondBr(c, to(t), to(f)));
                    nb
                }
                _ => unreachable!("a predecessor that does not branch to its successor"),
            };
            let mapped = |map: &FxHashMap<u32, V>, v: V| match v {
                V::Inst(i) => map.get(&i).copied().unwrap_or(v),
                _ => v,
            };
            for &i in &body {
                let mut op = self.insts[i as usize].op.clone();
                map_operands(&mut op, |v| mapped(&map, v));
                let ty = self.insts[i as usize].ty;
                let new = self.insts.len() as u32;
                self.insts.push(super::Inst { ty, op });
                self.blocks[target].body.push(new);
                map.insert(i, V::Inst(new));
            }
            self.blocks[target].term = match term {
                Some(Term::CondBr(c, t, f)) => Some(Term::CondBr(mapped(&map, c), t, f)),
                other => other,
            };
            copies.push((target, map));
        }
        let mut targets: Vec<usize> = successors(term).to_vec();
        targets.dedup();
        for t in targets {
            for k in 0..self.blocks[t].phis.len() {
                let p = self.blocks[t].phis[k] as usize;
                let Op::Phi(incoming) = &self.insts[p].op else {
                    continue;
                };
                let mut joined = Vec::with_capacity(incoming.len() + copies.len());
                for &(v, from) in incoming {
                    if from != b {
                        joined.push((v, from));
                        continue;
                    }
                    for (target, map) in &copies {
                        let v = match v {
                            V::Inst(i) => map.get(&i).copied().unwrap_or(v),
                            _ => v,
                        };
                        joined.push((v, *target));
                    }
                }
                self.insts[p].op = Op::Phi(joined);
            }
        }
        if s.read_below {
            let olds: Vec<u32> = phis.iter().chain(&body).copied().collect();
            self.join_copies(&olds, &copies);
        }
    }

    /// Whether a join of values of type `ty` is valid DXIL: a number, not a
    /// handle, a structure, or a pointer.
    fn joinable(&self, ty: Ty) -> bool {
        matches!(self.types[ty.0 as usize], TypeDef::Int(_) | TypeDef::Float | TypeDef::Double)
    }

    /// Reconstructs SSA for values of a copied tail block read below it
    /// (Braun et al. style phi insertion + trivial phi elimination).
    fn join_copies(&mut self, olds: &[u32], copies: &[(usize, FxHashMap<u32, V>)]) {
        enum At {
            Join(u32, usize),
            Body(u32),
            Branch,
        }
        let index: FxHashMap<u32, usize> = olds.iter().enumerate().map(|(k, &i)| (i, k)).collect();
        let old = |v: V| match v {
            V::Inst(i) => index.get(&i).copied(),
            _ => None,
        };
        let (rpo, preds, _) = self.analyze();
        let mut reads: Vec<Vec<(usize, At)>> = (0..olds.len()).map(|_| Vec::new()).collect();
        for &u in &rpo {
            let blk = &self.blocks[u];
            for &p in &blk.phis {
                if let Op::Phi(incoming) = &self.insts[p as usize].op {
                    for (k, &(v, _)) in incoming.iter().enumerate() {
                        if let Some(o) = old(v) {
                            reads[o].push((u, At::Join(p, k)));
                        }
                    }
                }
            }
            for &i in &blk.body {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let Some(o) = old(v) {
                        reads[o].push((u, At::Body(i)));
                    }
                });
            }
            if let Some(Term::CondBr(c, ..)) = blk.term
                && let Some(o) = old(c)
            {
                reads[o].push((u, At::Branch));
            }
        }
        let copy_at: FxHashMap<usize, usize> = copies.iter().enumerate().map(|(k, c)| (c.0, k)).collect();
        let n = self.blocks.len();
        for (o, uses) in reads.into_iter().enumerate() {
            if uses.is_empty() {
                continue;
            }
            let v = olds[o];
            let ty = self.insts[v as usize].ty;
            let undef = self.undef(ty);
            let mut join: Vec<Option<u32>> = vec![None; n];
            let mut asked = vec![false; n];
            let mut work = Vec::new();
            for (u, at) in &uses {
                let from = match at {
                    At::Join(p, k) => match &self.insts[*p as usize].op {
                        Op::Phi(incoming) => incoming[*k].1,
                        _ => continue,
                    },
                    _ => {
                        work.push(*u);
                        continue;
                    }
                };
                if !copy_at.contains_key(&from) {
                    work.push(from);
                }
            }
            let mut joins = Vec::new();
            while let Some(x) = work.pop() {
                if std::mem::replace(&mut asked[x], true) {
                    continue;
                }
                let mut from = preds[x].clone();
                from.sort_unstable();
                from.dedup();
                if from.len() > 1 {
                    let V::Inst(j) = self.phi(x, ty) else { unreachable!() };
                    join[x] = Some(j);
                    joins.push(x);
                }
                work.extend(from.into_iter().filter(|p| !copy_at.contains_key(p)));
            }
            let copied = |k: usize| copies[k].1.get(&v).copied().unwrap_or(undef);
            let start = |mut x: usize| loop {
                if let Some(j) = join[x] {
                    return V::Inst(j);
                }
                let Some(&p) = preds[x].first() else { return undef };
                if let Some(&k) = copy_at.get(&p) {
                    return copied(k);
                }
                x = p;
            };
            let end = |p: usize| match copy_at.get(&p) {
                Some(&k) => copied(k),
                None => start(p),
            };
            for &x in &joins {
                let incoming = preds[x].iter().map(|&p| (end(p), p)).collect();
                self.insts[join[x].unwrap() as usize].op = Op::Phi(incoming);
            }
            let mut same: FxHashMap<u32, V> = FxHashMap::default();
            let through = |same: &FxHashMap<u32, V>, mut w: V| {
                while let V::Inst(i) = w
                    && let Some(&r) = same.get(&i)
                {
                    w = r;
                }
                w
            };
            let mut changed = true;
            while changed {
                changed = false;
                for &x in &joins {
                    let j = join[x].unwrap();
                    let Op::Phi(incoming) = &self.insts[j as usize].op else { continue };
                    if same.contains_key(&j) {
                        continue;
                    }
                    let (mut one, mut many) = (None, false);
                    for &(w, _) in incoming {
                        let w = through(&same, w);
                        if w == V::Inst(j) || one == Some(w) {
                            continue;
                        }
                        if one.is_some() {
                            many = true;
                            break;
                        }
                        one = Some(w);
                    }
                    if !many {
                        same.insert(j, one.unwrap_or(undef));
                        changed = true;
                    }
                }
            }
            for &x in &joins {
                let j = join[x].unwrap();
                if same.contains_key(&j) {
                    self.blocks[x].phis.retain(|&p| p != j);
                } else if let Op::Phi(incoming) = &mut self.insts[j as usize].op {
                    incoming.iter_mut().for_each(|e| e.0 = through(&same, e.0));
                }
            }
            for (u, at) in uses {
                match at {
                    At::Join(p, k) => {
                        let from = match &self.insts[p as usize].op {
                            Op::Phi(incoming) => incoming[k].1,
                            _ => continue,
                        };
                        let w = through(&same, end(from));
                        if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                            incoming[k].0 = w;
                        }
                    }
                    At::Body(i) => {
                        let w = through(&same, start(u));
                        map_operands(&mut self.insts[i as usize].op, |x| if x == V::Inst(v) { w } else { x });
                    }
                    At::Branch => {
                        if let Some(Term::CondBr(c, t, f)) = self.blocks[u].term
                            && c == V::Inst(v)
                        {
                            let w = through(&same, start(u));
                            self.blocks[u].term = Some(Term::CondBr(w, t, f));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod forward_tests {
    use super::*;

    fn module(n: usize) -> (Module, Vec<usize>) {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        let _ = m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let blocks = (0..n).map(|_| m.new_block()).collect();
        (m, blocks)
    }

    fn incoming(m: &Module, phi: V) -> Vec<(V, usize)> {
        let V::Inst(i) = phi else { panic!("not an instruction") };
        match &m.insts[i as usize].op {
            Op::Phi(inc) => inc.clone(),
            _ => panic!("not a phi"),
        }
    }

    #[test]
    fn an_empty_block_is_left_out_and_the_join_takes_its_value_from_its_predecessor() {
        let (mut m, b) = module(4);
        let (entry, a, e, t) = (b[0], b[1], b[2], b[3]);
        let i32t = m.int(32);
        let (zero, one, two) = (m.i32(0), m.i32(1), m.i32(2));
        let c = m.cmp(entry, pred::EQ, zero, one);
        m.terminate(entry, Term::CondBr(c, a, e));
        let x = m.bin(a, Bin::Add, one, two);
        m.terminate(a, Term::Br(t));
        m.terminate(e, Term::Br(t));
        let phi = m.phi(t, i32t);
        m.set_phi(phi, vec![(x, a), (two, e)]);
        m.terminate(t, Term::Ret);
        assert!(m.forward());
        assert!(matches!(m.term(entry), Some(Term::CondBr(_, x, y)) if x == a && y == t));
        assert_eq!(incoming(&m, phi), vec![(x, a), (two, entry)]);
        assert!(!m.reached()[e]);
    }

    #[test]
    fn an_empty_block_stays_where_its_predecessor_also_reaches_the_target_directly() {
        let (mut m, b) = module(3);
        let (entry, e, t) = (b[0], b[1], b[2]);
        let i32t = m.int(32);
        let (zero, one, two) = (m.i32(0), m.i32(1), m.i32(2));
        let c = m.cmp(entry, pred::EQ, zero, one);
        m.terminate(entry, Term::CondBr(c, t, e));
        m.terminate(e, Term::Br(t));
        let phi = m.phi(t, i32t);
        m.set_phi(phi, vec![(one, entry), (two, e)]);
        m.terminate(t, Term::Ret);
        assert!(!m.forward());
        assert!(matches!(m.term(entry), Some(Term::CondBr(_, x, y)) if x == t && y == e));
        assert_eq!(incoming(&m, phi), vec![(one, entry), (two, e)]);
    }

    #[test]
    fn a_chain_of_empty_blocks_is_left_out_whole() {
        let (mut m, b) = module(4);
        let (entry, e1, e2, t) = (b[0], b[1], b[2], b[3]);
        m.terminate(entry, Term::Br(e1));
        m.terminate(e1, Term::Br(e2));
        m.terminate(e2, Term::Br(t));
        m.terminate(t, Term::Ret);
        assert!(m.forward());
        assert!(matches!(m.term(entry), Some(Term::Br(x)) if x == t));
    }
}

#[cfg(test)]
mod tails_tests {
    use super::*;

    fn module(n: usize) -> (Module, Vec<usize>) {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        let _ = m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let blocks = (0..n).map(|_| m.new_block()).collect();
        (m, blocks)
    }

    fn check(m: &Module) {
        let (rpo, preds, idom) = m.analyze();
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        let mut num = vec![usize::MAX; m.blocks.len()];
        for (k, &b) in rpo.iter().enumerate() {
            num[b] = k;
        }
        let mut def = vec![usize::MAX; m.insts.len()];
        for &b in &rpo {
            for &i in m.blocks[b].phis.iter().chain(&m.blocks[b].body) {
                def[i as usize] = b;
            }
        }
        for &b in &rpo {
            for &s in successors(m.blocks[b].term).iter() {
                if num[s] <= num[b] {
                    assert!(dominates(s, b), "irreducible back edge {b} -> {s}");
                }
            }
            for &p in &m.blocks[b].phis {
                let Op::Phi(inc) = &m.insts[p as usize].op else { panic!("not a phi") };
                assert_eq!(inc.len(), preds[b].len(), "block {b} phi incoming mismatch");
                for &(v, from) in inc {
                    assert!(preds[b].contains(&from));
                    if let V::Inst(i) = v {
                        assert!(dominates(def[i as usize], from), "phi value {i} does not dominate {from}");
                    }
                }
            }
            for &i in &m.blocks[b].body {
                for_each_operand(&m.insts[i as usize].op, |v| {
                    if let V::Inst(d) = v {
                        assert!(dominates(def[d as usize], b), "value {d} does not dominate {b}");
                    }
                });
            }
        }
        assert!(!m.write().is_empty());
    }

    #[test]
    fn side_entered_tail_in_loop_is_copied_and_checked() {
        // entry -> h; h: c1 ? a : b; a -> s; b: c2 ? s : t; s -> t -> h / exit
        let (mut m, b) = module(8);
        let (entry, h, a, bb, s, t, latch, exit) = (b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]);
        let i32t = m.int(32);
        let (z, one, two, three) = (m.i32(0), m.i32(1), m.i32(2), m.i32(3));
        // Pad entry so 1/8 budget has plenty of room.
        let mut pad = one;
        for _ in 0..32 {
            pad = m.bin(entry, Bin::Add, pad, one);
        }
        m.terminate(entry, Term::Br(h));
        let iv = m.phi(h, i32t);
        let c1 = m.cmp(h, pred::EQ, iv, z);
        m.terminate(h, Term::CondBr(c1, a, bb));
        let va = m.bin(a, Bin::Add, iv, one);
        m.terminate(a, Term::Br(s));
        let c2 = m.cmp(bb, pred::EQ, iv, two);
        m.terminate(bb, Term::CondBr(c2, s, t));
        let ps = m.phi(s, i32t);
        m.set_phi(ps, vec![(va, a), (three, bb)]);
        let sv = m.bin(s, Bin::Add, ps, pad);
        m.terminate(s, Term::Br(t));
        let pt = m.phi(t, i32t);
        m.set_phi(pt, vec![(sv, s), (two, bb)]);
        let next = m.bin(t, Bin::Add, pt, one);
        let done = m.cmp(t, pred::EQ, next, three);
        m.terminate(t, Term::CondBr(done, exit, latch));
        m.terminate(latch, Term::Br(h));
        m.set_phi(iv, vec![(z, entry), (next, latch)]);
        m.terminate(exit, Term::Ret);

        assert!(m.tails() >= 1);
        assert!(!m.reached()[s]);
        check(&m);
    }

    #[test]
    fn side_entered_tail_outside_loop_stays() {
        let (mut m, b) = module(6);
        let (entry, a, bb, s, t, exit) = (b[0], b[1], b[2], b[3], b[4], b[5]);
        let i32t = m.int(32);
        let (z, one, two) = (m.i32(0), m.i32(1), m.i32(2));
        let c1 = m.cmp(entry, pred::EQ, z, one);
        m.terminate(entry, Term::CondBr(c1, a, bb));
        m.terminate(a, Term::Br(s));
        let c2 = m.cmp(bb, pred::EQ, z, two);
        m.terminate(bb, Term::CondBr(c2, s, t));
        let ps = m.phi(s, i32t);
        m.set_phi(ps, vec![(one, a), (two, bb)]);
        let _ = m.bin(s, Bin::Add, ps, one);
        m.terminate(s, Term::Br(t));
        m.terminate(t, Term::Br(exit));
        m.terminate(exit, Term::Ret);
        assert_eq!(m.tails(), 0);
        assert!(m.reached()[s]);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    enum RefKey {
        Bin(u8, u8, V, V),
        Cast(u8, Ty, V),
        Cmp(u8, V, V),
        Select(V, V, V),
        Extract(V, u32),
        Call(u32, Vec<V>),
        Gep(Ty, V, Vec<V>),
        Load(V),
    }

    fn ref_key(insts: &[Inst], types: &[TypeDef], i: u32) -> Option<RefKey> {
        let inst = &insts[i as usize];
        Some(match &inst.op {
            Op::Bin(op, a, b, fmf) => {
                let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && matches!(types[inst.ty.0 as usize], TypeDef::Int(_));
                let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
                RefKey::Bin(*op as u8, *fmf, a, b)
            }
            Op::Cast(op, v) => RefKey::Cast(*op as u8, inst.ty, *v),
            Op::Cmp(p, a, b) => RefKey::Cmp(*p, *a, *b),
            Op::Select(c, t, f) => RefKey::Select(*c, *t, *f),
            Op::Extract(a, n) => RefKey::Extract(*a, *n),
            Op::Call(f, args) => RefKey::Call(*f, args.clone()),
            Op::Gep(ty, p, idx) => RefKey::Gep(*ty, *p, idx.clone()),
            Op::Load(p) => RefKey::Load(*p),
            _ => return None,
        })
    }

    #[test]
    fn inst_set_backward_shift_matches_hashmap_across_stress_ops() {
        let types = vec![TypeDef::Int(32), TypeDef::Float, TypeDef::Int(1)];
        let (i32t, f32t, i1t) = (Ty(0), Ty(1), Ty(2));

        // Build a diverse pool of instructions covering all 8 keyable Op variants
        // (including commutative int vs non-commutative float Bin, duplicate Calls/Geps)
        // plus unkeyable Phi/Store.
        let mut insts = Vec::new();
        let vals = [V::Const(0), V::Const(1), V::Const(2), V::Const(3), V::Const(4), V::Const(5)];
        for round in 0..3 {
            for &a in &vals {
                for &b in &vals {
                    // Commutative int Add (reversed on round 1 -> must collide!)
                    let (x, y) = if round == 1 { (b, a) } else { (a, b) };
                    insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Add, x, y, 0) });
                    // Non-commutative float Add (reversed -> must NOT collide when a != b!)
                    insts.push(Inst { ty: f32t, op: Op::Bin(Bin::Add, x, y, 0) });
                    // Non-commutative int Sub
                    insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Sub, x, y, 0) });
                }
            }
            for k in 0..16u32 {
                insts.push(Inst { ty: f32t, op: Op::Cast(Cast::Bitcast, vals[(k % 6) as usize]) });
                insts.push(Inst { ty: i1t, op: Op::Cmp(pred::EQ, vals[(k % 6) as usize], vals[((k + 1) % 6) as usize]) });
                insts.push(Inst { ty: i32t, op: Op::Select(vals[0], vals[(k % 6) as usize], vals[((k + 2) % 6) as usize]) });
                insts.push(Inst { ty: i32t, op: Op::Extract(vals[(k % 6) as usize], k % 4) });
                insts.push(Inst { ty: i32t, op: Op::Call(k % 3, vec![vals[0], vals[(k % 6) as usize], vals[((k + 3) % 6) as usize]]) });
                insts.push(Inst { ty: i32t, op: Op::Gep(i32t, V::Global(0), vec![vals[0], vals[(k % 6) as usize]]) });
                insts.push(Inst { ty: i32t, op: Op::Load(vals[(k % 6) as usize]) });
            }
            insts.push(Inst { ty: i32t, op: Op::Phi(vec![(vals[0], 0)]) });
            insts.push(Inst { ty: i32t, op: Op::Store(vals[0], vals[1]) });
        }

        let mut set = InstSet::default();
        let mut ref_map: HashMap<RefKey, V> = HashMap::new();
        let mut active: Vec<(u64, u32, RefKey)> = Vec::new();
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for step in 0..2_000 {
            let action = next() % 10;
            if action == 0 && !active.is_empty() && step % 37 == 0 {
                set.clear();
                ref_map.clear();
                active.clear();
                assert_eq!(set.len, 0);
            } else if action < 4 && !active.is_empty() {
                // Remove from arbitrary position to exercise backward-shift across wrap boundaries.
                let pos = (next() as usize) % active.len();
                let (hash, idx, key) = active.swap_remove(pos);
                set.remove(hash, idx);
                let removed = ref_map.remove(&key);
                assert_eq!(removed, Some(V::Inst(idx)));
                assert_eq!(set.len, ref_map.len());
            } else {
                let idx = (next() as usize % insts.len()) as u32;
                let rk = ref_key(&insts, &types, idx);
                match (set.get_or_insert(&insts, &types, idx), rk) {
                    (Lookup::Unkeyable, None) => {}
                    (Lookup::Hit(got), Some(key)) => {
                        assert_eq!(ref_map.get(&key).copied(), Some(got));
                    }
                    (Lookup::Inserted(hash), Some(key)) => {
                        assert!(ref_map.insert(key.clone(), V::Inst(idx)).is_none());
                        active.push((hash, idx, key));
                    }
                    other => panic!("InstSet/HashMap divergence at step {step}: {other:?}"),
                }
                assert_eq!(set.len, ref_map.len());
            }
        }
        // Drain everything in reverse (LIFO dominator-tree pattern).
        while let Some((hash, idx, key)) = active.pop() {
            set.remove(hash, idx);
            assert_eq!(ref_map.remove(&key), Some(V::Inst(idx)));
        }
        assert_eq!(set.len, 0);
        assert!(ref_map.is_empty());
    }

    fn build_random_module(seed: u64) -> Module {
        let mut rng = seed ^ 0x517c_c1b7_2722_0a95;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut m = Module::default();
        let void = m.void();
        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let f32t = m.float();
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let ptr_i8 = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
        let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let _main = m.function("main", main_ty, None, true);

        let f_bind_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
        m.ptr(f_bind_ty);
        let f_bind = m.function("dx.op.createHandleFromBinding", f_bind_ty, Some(Attr::ReadNone), false);

        let f_ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        m.ptr(f_ann_ty);
        let f_ann = m.function("dx.op.annotateHandle", f_ann_ty, Some(Attr::ReadNone), false);

        let f_load_ty = m.func_ty(res_ret, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
        m.ptr(f_load_ty);
        let f_load = m.function("dx.op.rawBufferLoad.i32", f_load_ty, Some(Attr::ReadOnly), false);

        let f_store_ty = m.func_ty(void, vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
        m.ptr(f_store_ty);
        let f_store = m.function("dx.op.rawBufferStore.i32", f_store_ty, Some(Attr::NoUnwind), false);

        let f_bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(f_bin_ty);
        let f_bin = m.function("dx.op.binary.i32", f_bin_ty, Some(Attr::ReadNone), false);

        let f_wave_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(f_wave_ty);
        let f_wave = m.function("dx.op.waveReadLaneFirst.i32", f_wave_ty, Some(Attr::ReadOnly), false);

        // Unused function + unused constant table to exercise DEAD cleanup.
        let f_dead_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(f_dead_ty);
        let _f_dead = m.function("dx.op.unusedHelper", f_dead_ty, Some(Attr::ReadNone), false);
        let arr_ty = m.array(4, i32t);
        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let c2 = m.i32(2);
        let c3 = m.i32(3);
        let tbl_init = m.aggregate(arr_ty, &[c0, c1, c2, c3]);
        let live_tbl = m.constant_global("live_tbl", tbl_init);
        let _dead_tbl = m.constant_global("dead_tbl", tbl_init);
        let lds = m.global("lds", arr_ty, 3);

        let b_entry = m.new_block();
        let b_then = m.new_block();
        let b_else = m.new_block();
        let b_join = m.new_block();
        let b_loop = m.new_block();
        let b_exit = m.new_block();

        let slot = m.i32(u32::from(SLOT_TABLES));
        let space = m.i32(ROOT_CBV_SPACE);
        let srv_cls = m.i8(0);
        let uav_cls = m.i8(1);
        let bind_srv = m.aggregate(bind_ty, &[slot, slot, space, srv_cls]);
        let bind_uav = m.aggregate(bind_ty, &[c1, c1, space, uav_cls]);
        let c11 = m.i32(11);
        let c16 = m.i32(16);
        let op_bind = m.i32(217);
        let op_ann = m.i32(216);
        let op_load = m.i32(139);
        let op_store = m.i32(140);
        let op_bin = m.i32(40);
        let op_wave = m.i32(118);
        let b_false = m.bool(false);
        let props = m.aggregate(props_ty, &[c11, c0]);
        let h_raw = m.call(b_entry, f_bind, vec![op_bind, bind_srv, slot, b_false]);
        let h_srv = m.call(b_entry, f_ann, vec![op_ann, h_raw, props]);
        let h_uav_raw = m.call(b_entry, f_bind, vec![op_bind, bind_uav, c1, b_false]);
        let h_uav = m.call(b_entry, f_ann, vec![op_ann, h_uav_raw, props]);

        let undef = m.undef(i32t);
        let mask15 = m.i8(15);
        let four = m.i32(4);
        let mut pool: Vec<V> = vec![c0, c1, c2, c3];

        // Entry: fixed loads, ALU, branch facts (And / Cmp).
        for k in 0..8 {
            let off = m.i32(((next() % 4) as u32) * 4);
            let r = m.call(b_entry, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
            let v = m.extract(b_entry, r, (k % 4) as u32);
            pool.push(v);
        }
        let cmp_a = m.cmp(b_entry, pred::IULT, pool[4], pool[5]);
        let cmp_b = m.cmp(b_entry, pred::NE, pool[6], c0);
        let cond = m.bin(b_entry, Bin::And, cmp_a, cmp_b);
        m.terminate(b_entry, Term::CondBr(cond, b_then, b_else));

        // Both branches emit redundant ALU, opposite compares, selects, casts, GEPs, loads, waves.
        let mut branch_out = [c0; 2];
        for (bi, &blk) in [b_then, b_else].iter().enumerate() {
            let mut local = pool.clone();
            for _ in 0..24 {
                let a = local[next() as usize % local.len()];
                let b = local[next() as usize % local.len()];
                let v = match next() % 8 {
                    0 => m.bin(blk, Bin::Add, a, b),
                    1 => m.bin(blk, Bin::Xor, a, b),
                    2 => m.bin(blk, Bin::And, a, b),
                    3 => {
                        let f = m.cast(blk, Cast::Bitcast, a, f32t);
                        m.cast(blk, Cast::Bitcast, f, i32t)
                    }
                    4 => {
                        let c = m.cmp(blk, pred::IUGE, pool[4], pool[5]);
                        m.select(blk, c, a, b)
                    }
                    5 => {
                        let off = m.i32(((next() % 4) as u32) * 4);
                        let r = m.call(blk, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
                        m.extract(blk, r, 0)
                    }
                    6 => m.call(blk, f_bin, vec![op_bin, a, b]),
                    _ => {
                        let p = m.element(blk, live_tbl, c1);
                        m.load(blk, p)
                    }
                };
                local.push(v);
            }
            let last_v = *local.last().unwrap();
            let w1 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let w2 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let sum = m.bin(blk, Bin::Add, w1, w2);
            if bi == 0 && seed.is_multiple_of(2) {
                let p = m.element(blk, lds, c0);
                m.store(blk, p, sum);
            }
            branch_out[bi] = sum;
            m.terminate(blk, Term::Br(b_join));
        }

        // Duplicate phis in join block -> REUSE deduplicates them.
        let p1 = m.phi(b_join, i32t);
        let p2 = m.phi(b_join, i32t);
        m.set_phi(p1, vec![(branch_out[0], b_then), (branch_out[1], b_else)]);
        m.set_phi(p2, vec![(branch_out[1], b_else), (branch_out[0], b_then)]);
        let joined = m.bin(b_join, Bin::Add, p1, p2);
        // Constant branch on some seeds to exercise prune().
        if seed.is_multiple_of(3) {
            let always = m.bool(true);
            m.terminate(b_join, Term::CondBr(always, b_loop, b_exit));
        } else {
            m.terminate(b_join, Term::Br(b_loop));
        }

        // Loop with induction phi + invariant table read.
        let l_phi = m.phi(b_loop, i32t);
        let inv_r = m.call(b_loop, f_load, vec![op_load, h_srv, c0, undef, mask15, four]);
        let inv_v = m.extract(b_loop, inv_r, 0);
        let l_next = m.bin(b_loop, Bin::Add, l_phi, inv_v);
        let l_cmp = m.cmp(b_loop, pred::IULT, l_next, c16);
        m.set_phi(l_phi, vec![(joined, b_join), (l_next, b_loop)]);
        m.terminate(b_loop, Term::CondBr(l_cmp, b_loop, b_exit));

        let exit_phi = m.phi(b_exit, i32t);
        if seed.is_multiple_of(3) {
            m.set_phi(exit_phi, vec![(joined, b_join), (l_next, b_loop)]);
        } else {
            m.set_phi(exit_phi, vec![(l_next, b_loop)]);
        }
        m.call(
            b_exit,
            f_store,
            vec![op_store, h_uav, c0, undef, exit_phi, exit_phi, exit_phi, exit_phi, mask15, four],
        );
        m.terminate(b_exit, Term::Ret);
        m
    }

    #[test]
    fn optimise_usage_and_write_are_deterministic_across_random_modules() {
        for seed in 0..50u64 {
            let mut m1 = build_random_module(seed);
            let mut m2 = build_random_module(seed);
            m1.optimise(ALL);
            m2.optimise(ALL);
            assert_eq!(m1.usage(), m2.usage());
            m1.single_latches(true);
            m2.single_latches(true);
            let b1 = m1.write();
            let b2 = m2.write();
            assert_eq!(b1, b2, "non-deterministic output on seed {seed}");
            assert!(b1.starts_with(b"BC\xC0\xDE"));
            // Unused helper function & unused constant table must be dropped.
            assert!(!m1.funcs.iter().any(|f| f.name == "dx.op.unusedHelper"));
            assert!(!m1.globals.iter().any(|g| g.name == "dead_tbl"));
        }
    }

    #[test]
    #[ignore = "release microbenchmark"]
    fn benchmark_bitcode_opt_and_write() {
        use std::hint::black_box;
        use std::time::Instant;

        // 1) Print combined digest of 50 seeded modules (for cross-branch bit-exact checks).
        let mut digest = blake3::Hasher::new();
        for seed in 0..50u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let u = m.usage();
            m.single_latches(true);
            let bytes = m.write();
            digest.update(&[
                u8::from(u.wave_ops),
                u8::from(u.int64),
                u8::from(u.typed_uav_loads),
                u8::from(u.heap_views),
                u8::from(u.heap_samplers),
                u8::from(u.atomic64),
            ]);
            digest.update(&(bytes.len() as u64).to_le_bytes());
            digest.update(&bytes);
        }
        println!("50-module blake3={}", digest.finalize().to_hex());

        // 2) Benchmark building + optimising + writing 2,000 complex modules.
        let t0 = Instant::now();
        let mut total_bytes = 0usize;
        for seed in 0..2_000u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let _ = black_box(m.usage());
            m.single_latches(true);
            total_bytes += black_box(m.write()).len();
        }
        let elapsed_mod = t0.elapsed();

        // 3) Benchmark large single-shader lowering + opt + write (200 shaders × 400 loop steps).
        let mut big_digest = blake3::Hasher::new();
        let t1 = Instant::now();
        let mut big_bytes = 0usize;
        for k in 0..200u32 {
            let mut s = crate::emit::shader::Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let h_srv = s.root_srv_handle(0);
            let h_uav = s.root_uav_handle(1);
            let undef = s.m.undef(s.t.i32);
            let mask = s.m.i8(15);
            let four = s.m.i32(4);
            let mut acc = s.m.i32(k);
            for step in 0..400u32 {
                let off = s.m.i32((step % 32) * 4);
                let r = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret, 139, &[h_srv, off, undef, mask, four]);
                let v0 = s.m.extract(b, r, 0);
                let v1 = s.m.extract(b, r, 1);
                let m0 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
                let m1 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
                let sum = s.m.bin(b, Bin::Add, m0, m1);
                acc = s.m.bin(b, Bin::Xor, acc, sum);
            }
            let out_off = s.m.i32(0);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[h_uav, out_off, undef, acc, acc, acc, acc, mask, four]);
            s.m.terminate(b, Term::Ret);
            let dxil = black_box(s.finish());
            if k < 4 {
                big_digest.update(&dxil);
            }
            big_bytes += dxil.len();
        }
        let elapsed_big = t1.elapsed();
        println!("large-shader blake3={}", big_digest.finalize().to_hex());

        println!(
            "2000 complex modules (build+opt+usage+write): {:.2}ms ({total_bytes} bytes)",
            elapsed_mod.as_secs_f64() * 1e3
        );
        println!(
            "200 large shaders (Shader::op+opt+write+md5): {:.2}ms ({big_bytes} bytes)",
            elapsed_big.as_secs_f64() * 1e3
        );
    }

    /// Two equal indices, one for a handle marked non-uniform and one for a handle that is
    /// not (when `second_non_uniform` is false): the index arguments of the two handles after
    /// [`REUSE`].
    fn handle_indices(second_non_uniform: bool) -> (V, V) {
        let mut m = Module::default();
        let (i32t, void) = (m.int(32), m.void());
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadIdInGroup.i32", tid_ty, Some(Attr::ReadNone), false);
        let bool_t = m.int(1);
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, bool_t, bool_t]);
        m.ptr(heap_ty);
        let heap = m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![i32t, i32t, i32t]);
        m.ptr(sink_ty);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);
        let b = m.new_block();
        let (k95, k0, k1, k218) = (m.i32(95), m.i32(0), m.i32(1), m.i32(218));
        let (no, yes) = (m.bool(false), m.bool(true));
        let lane = m.call(b, tid, vec![k95, k0]);
        let a = m.bin(b, Bin::Add, lane, k1);
        let first = m.call(b, heap, vec![k218, a, no, yes]);
        let again = m.bin(b, Bin::Add, lane, k1);
        let flag = m.bool(second_non_uniform);
        let second = m.call(b, heap, vec![k218, again, no, flag]);
        m.call(b, sink, vec![k0, first, second]);
        m.terminate(b, Term::Ret);
        m.optimise(REUSE);
        let index = |m: &Module, h: V| {
            let V::Inst(i) = h else { panic!() };
            let Op::Call(_, args) = &m.insts[i as usize].op else { panic!() };
            args[1]
        };
        (index(&m, first), index(&m, second))
    }

    /// The index of each of three heap handles made from one value computed three times, the
    /// handles' non-uniform marks `flags`, after [`REUSE`].
    fn three_handle_indices(flags: [bool; 3]) -> [V; 3] {
        let mut m = Module::default();
        let (i32t, void) = (m.int(32), m.void());
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadIdInGroup.i32", tid_ty, Some(Attr::ReadNone), false);
        let bool_t = m.int(1);
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, bool_t, bool_t]);
        m.ptr(heap_ty);
        let heap = m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![i32t, i32t, i32t, i32t]);
        m.ptr(sink_ty);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);
        let b = m.new_block();
        let (k95, k0, k1, k218) = (m.i32(95), m.i32(0), m.i32(1), m.i32(218));
        let no = m.bool(false);
        let lane = m.call(b, tid, vec![k95, k0]);
        let mut handles = Vec::new();
        for flag in flags {
            let index = m.bin(b, Bin::Add, lane, k1);
            let flag = m.bool(flag);
            handles.push(m.call(b, heap, vec![k218, index, no, flag]));
        }
        m.call(b, sink, vec![k0, handles[0], handles[1], handles[2]]);
        m.terminate(b, Term::Ret);
        m.optimise(REUSE);
        let index = |m: &Module, h: V| {
            let V::Inst(i) = h else { panic!() };
            let Op::Call(_, args) = &m.insts[i as usize].op else { panic!() };
            args[1]
        };
        [index(&m, handles[0]), index(&m, handles[1]), index(&m, handles[2])]
    }

    #[test]
    fn indices_of_one_kind_still_merge_after_one_of_the_other_kind() {
        // Uniform, then two non-uniform: the two non-uniform indices are one value, apart from
        // the uniform one (not one value each).
        let [u, n1, n2] = three_handle_indices([false, true, true]);
        assert_ne!(u, n1);
        assert_eq!(n1, n2);
        // The other way round.
        let [n, u1, u2] = three_handle_indices([true, false, false]);
        assert_ne!(n, u1);
        assert_eq!(u1, u2);
        // All of one kind: one value.
        let [a, b, c] = three_handle_indices([true, true, true]);
        assert!(a == b && b == c);
    }

    #[test]
    fn the_index_of_a_non_uniform_heap_handle_is_kept_apart_from_an_equal_uniform_one() {
        // A size query's handle and the loads' handle of one buffer (amdxc64 crash).
        let (a, b) = handle_indices(false);
        assert_ne!(a, b);
        // Of one kind: merged as before.
        let (a, b) = handle_indices(true);
        assert_eq!(a, b);
    }

    #[test]
    fn simplify_folds_bitmasks_negated_select_and_binary_i32() {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(bin_ty);
        let bin_i32 = m.function("dx.op.binary.i32", bin_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![i32t, i32t, i32t, i32t, i32t]);
        m.ptr(sink_ty);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);

        let b = m.new_block();
        let (k93, k0, k1, k40) = (m.i32(93), m.i32(0), m.i32(1), m.i32(40));
        let x = m.call(b, tid, vec![k93, k0]);

        // 1. Nested bitmask: `(x & 0xFF) & 0x1F` -> `x & 0x1F`, then `UMin(x & 0x1F, 100)` -> `x & 0x1F`.
        let m1 = m.i32(0xFF);
        let m2 = m.i32(0x1F);
        let k100 = m.i32(100);
        let t1 = m.bin(b, Bin::And, x, m1);
        let t2 = m.bin(b, Bin::And, t1, m2);
        let clamped_mask = m.call(b, bin_i32, vec![k40, t2, k100]);

        // 2. Double clamp: `UMin(UMin(x, 50), 200)` -> `UMin(x, 50)`, and `UMin(UMin(x, 200), 50)` -> `UMin(x, 50)`.
        let k50 = m.i32(50);
        let k200 = m.i32(200);
        let c_hi = m.call(b, bin_i32, vec![k40, x, k200]);
        let c_tight = m.call(b, bin_i32, vec![k40, c_hi, k50]);

        // 3. Constant `UMin(12, 7)` -> `7`.
        let k12 = m.i32(12);
        let k7 = m.i32(7);
        let c_const = m.call(b, bin_i32, vec![k40, k12, k7]);

        // 4. Negated select: `select((x == 0) ^ true, k1, k0)` -> `select(x == 0, k0, k1)` (no xor).
        let eq0 = m.cmp(b, pred::EQ, x, k0);
        let yes = m.bool(true);
        let neq0 = m.bin(b, Bin::Xor, eq0, yes);
        let sel = m.select(b, neq0, k1, k0);

        m.call(b, sink, vec![k0, clamped_mask, c_tight, c_const, sel]);
        m.terminate(b, Term::Ret);
        m.optimise(DEAD | FOLD | REUSE);

        let body = &m.blocks[b].body;
        // Only one `And` (with 0x1F), zero `Xor`s, and only one `binary.i32` (`UMin(x, 50)`).
        let ands = body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Bin(Bin::And, ..)))
            .count();
        let xors = body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Bin(Bin::Xor, ..)))
            .count();
        let umins = body
            .iter()
            .filter(|&&i| {
                matches!(m.insts[i as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.binary.i32")
            })
            .count();
        assert_eq!(ands, 1, "expected nested And collapsed to 1");
        assert_eq!(xors, 0, "expected select(xor(c, true), t, f) to eliminate xor");
        assert_eq!(umins, 1, "expected masked UMin + const UMin + double UMin collapsed to 1");
        let sink_inst = *body.last().unwrap();
        let Op::Call(_, args) = &m.insts[sink_inst as usize].op else {
            panic!()
        };
        assert_eq!(m.int_value(args[3]), Some(7));
    }

    #[test]
    fn wave_read_lane_first_stays_local_to_its_block() {
        // Windows AMD pixel shaders (`d36148c34da53e8c`, `35dff73759428365`) rely on
        // `waveReadLaneFirst` staying inside the block where `createHandleFromHeap` runs;
        // intra-block `LOADS` CSE may deduplicate it, but cross-block GVN must not hoist it.
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let i1t = m.int(1);
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let ptr_i8 = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
        let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let f_bind_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
        m.ptr(f_bind_ty);
        let f_bind = m.function("dx.op.createHandleFromBinding", f_bind_ty, Some(Attr::ReadNone), false);
        let f_ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        m.ptr(f_ann_ty);
        let f_ann = m.function("dx.op.annotateHandle", f_ann_ty, Some(Attr::ReadNone), false);
        let f_load_ty = m.func_ty(res_ret, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
        m.ptr(f_load_ty);
        let f_load = m.function("dx.op.rawBufferLoad.i32", f_load_ty, Some(Attr::ReadOnly), false);
        let f_tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(f_tid_ty);
        let f_tid = m.function("dx.op.threadId.i32", f_tid_ty, Some(Attr::ReadNone), false);
        let f_wave_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(f_wave_ty);
        let f_wave = m.function("dx.op.waveReadLaneFirst.i32", f_wave_ty, Some(Attr::NoUnwind), false);
        let f_sink_ty = m.func_ty(void, vec![i32t, i32t, i32t]);
        m.ptr(f_sink_ty);
        let f_sink = m.function("dx.op.sink", f_sink_ty, Some(Attr::NoUnwind), false);

        let b0 = m.new_block();
        let b1 = m.new_block();
        let b2 = m.new_block();
        let slot = m.i32(u32::from(SLOT_TABLES));
        let space = m.i32(ROOT_CBV_SPACE);
        let srv_cls = m.i8(0);
        let bind_srv = m.aggregate(bind_ty, &[slot, slot, space, srv_cls]);
        let (c0, c4, c11, op_bind, op_ann, op_load, op_tid, op_wave) = (
            m.i32(0),
            m.i32(4),
            m.i32(11),
            m.i32(217),
            m.i32(216),
            m.i32(139),
            m.i32(93),
            m.i32(118),
        );
        let props = m.aggregate(props_ty, &[c11, c0]);
        let b_false = m.bool(false);
        let undef = m.undef(i32t);
        let mask1 = m.i8(1);

        let h0 = m.call(b0, f_bind, vec![op_bind, bind_srv, slot, b_false]);
        let h = m.call(b0, f_ann, vec![op_ann, h0, props]);
        let r0 = m.call(b0, f_load, vec![op_load, h, c0, undef, mask1, c4]);
        let uniform_slot = m.extract(b0, r0, 0);
        let lane = m.call(b0, f_tid, vec![op_tid, c0]);
        let wu0 = m.call(b0, f_wave, vec![op_wave, uniform_slot]);
        let cond = m.cmp(b0, pred::NE, lane, c0);
        m.terminate(b0, Term::CondBr(cond, b1, b2));

        // Dominated block repeats `waveReadLaneFirst` twice: intra-block dedup collapses
        // the pair to 1, while keeping it separate from `b0`.
        let r1 = m.call(b1, f_load, vec![op_load, h, c0, undef, mask1, c4]);
        let uniform_slot_1 = m.extract(b1, r1, 0);
        let wu1 = m.call(b1, f_wave, vec![op_wave, uniform_slot_1]);
        let wu2 = m.call(b1, f_wave, vec![op_wave, uniform_slot_1]);
        // Simulate AMD `heap_first_lane` (`shader::heap_handle_with_first_lane`), which
        // pins its `waveReadLaneFirst` so uniform-read folding leaves it in place.
        for v in [wu0, wu1, wu2] {
            if let V::Inst(id) = v {
                m.pinned_wave_reads.insert(id);
            }
        }
        let sum = m.bin(b1, Bin::Add, wu0, wu1);
        m.call(b1, f_sink, vec![c0, sum, wu2]);
        m.terminate(b1, Term::Br(b2));
        m.terminate(b2, Term::Ret);

        m.optimise(ALL);

        let wave_calls_in = |blk: usize| -> usize {
            m.blocks[blk]
                .body
                .iter()
                .filter(|&&i| {
                    matches!(m.insts[i as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.waveReadLaneFirst.i32")
                })
                .count()
        };
        assert_eq!(wave_calls_in(b0), 1);
        assert_eq!(wave_calls_in(b1), 1);
    }

    #[test]
    fn simplify_preserves_separation_of_uniform_and_non_uniform_heap_indices() {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let i1t = m.int(1);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(bin_ty);
        let bin_i32 = m.function("dx.op.binary.i32", bin_ty, Some(Attr::ReadNone), false);
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
        m.ptr(heap_ty);
        let heap = m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![i32t, i32t, i32t]);
        m.ptr(sink_ty);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);

        let b = m.new_block();
        let (k93, k0, k40, k218, mask, limit) =
            (m.i32(93), m.i32(0), m.i32(40), m.i32(218), m.i32(0xFF), m.i32(1_000_000));
        let (no, yes) = (m.bool(false), m.bool(true));
        let x = m.call(b, tid, vec![k93, k0]);
        let masked = m.bin(b, Bin::And, x, mask);
        // Both `UMin(x & 0xFF, 1_000_000)` simplify to `masked`, but one feeds a uniform
        // heap handle and the other a non-uniform heap handle: they must stay distinct.
        let idx_u = m.call(b, bin_i32, vec![k40, masked, limit]);
        let idx_nu = m.call(b, bin_i32, vec![k40, masked, limit]);
        let h_u = m.call(b, heap, vec![k218, idx_u, no, no]);
        let h_nu = m.call(b, heap, vec![k218, idx_nu, no, yes]);
        m.call(b, sink, vec![k0, h_u, h_nu]);
        m.terminate(b, Term::Ret);

        m.optimise(ALL);

        let index_of = |h: V| {
            let V::Inst(i) = h else { panic!() };
            let Op::Call(_, args) = &m.insts[i as usize].op else { panic!() };
            args[1]
        };
        assert_ne!(
            index_of(h_u),
            index_of(h_nu),
            "simplify() must not merge uniform and non-uniform heap handle indices"
        );
    }

    #[test]
    fn max_u32_elides_redundant_shift_and_clamp_umin() {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(bin_ty);
        let bin_i32 = m.function("dx.op.binary.i32", bin_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(sink_ty);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);

        let b = m.new_block();
        let (k93, k0, k40, k5, k2) = (m.i32(93), m.i32(0), m.i32(40), m.i32(5), m.i32(2));
        let limit = m.i32(0x7FFF_FFC0);
        let max_slot = m.i32(2_097_151);
        let x = m.call(b, tid, vec![k93, k0]);
        // `(x >> 5) << 2` has max 0x1FFF_FFFC <= 0x7FFF_FFC0 -> outer UMin must vanish.
        let shr = m.bin(b, Bin::LShr, x, k5);
        let off1 = m.bin(b, Bin::Shl, shr, k2);
        let cl1 = m.call(b, bin_i32, vec![k40, off1, limit]);
        // `UMin(x, 2_097_151) << 2` has max 0x007F_FFFC <= 0x7FFF_FFC0 -> outer UMin must vanish.
        let slot = m.call(b, bin_i32, vec![k40, x, max_slot]);
        let off2 = m.bin(b, Bin::Shl, slot, k2);
        let cl2 = m.call(b, bin_i32, vec![k40, off2, limit]);
        m.call(b, sink, vec![cl1, cl2]);
        m.terminate(b, Term::Ret);

        m.optimise(ALL);

        // Only the inner `UMin(x, 2_097_151)` should remain; both `0x7FFF_FFC0` clamps are gone.
        let umin_count = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| {
                matches!(m.insts[i as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.binary.i32")
            })
            .count();
        assert_eq!(umin_count, 1, "both 0x7FFF_FFC0 clamps should be elided by max_u32");
    }

    #[test]
    fn licm_hoists_invariant_ops_out_of_natural_loop() {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![i32t]);
        m.ptr(sink_ty);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);

        let pre = m.new_block();
        let head = m.new_block();
        let exit = m.new_block();

        let (k93, k0, k1, k7, k16) = (m.i32(93), m.i32(0), m.i32(1), m.i32(7), m.i32(16));
        let x = m.call(pre, tid, vec![k93, k0]);
        m.terminate(pre, Term::Br(head));

        let iv = m.phi(head, i32t);
        let acc = m.phi(head, i32t);
        // Loop-invariant computation inside loop header: `(x << 1) ^ 7`.
        let inv1 = m.bin(head, Bin::Shl, x, k1);
        let inv2 = m.bin(head, Bin::Xor, inv1, k7);
        let next_acc = m.bin(head, Bin::Add, acc, inv2);
        let next_iv = m.bin(head, Bin::Add, iv, k1);
        let cont = m.cmp(head, pred::IULT, next_iv, k16);
        m.set_phi(iv, vec![(k0, pre), (next_iv, head)]);
        m.set_phi(acc, vec![(k0, pre), (next_acc, head)]);
        m.terminate(head, Term::CondBr(cont, head, exit));

        m.call(exit, sink, vec![next_acc]);
        m.terminate(exit, Term::Ret);

        m.optimise(ALL);

        let V::Inst(inv1_id) = inv1 else { panic!() };
        let V::Inst(inv2_id) = inv2 else { panic!() };
        assert!(m.blocks[pre].body.contains(&inv1_id), "inv1 should be hoisted to preheader");
        assert!(m.blocks[pre].body.contains(&inv2_id), "inv2 should be hoisted to preheader");
        assert!(!m.blocks[head].body.contains(&inv1_id));
        assert!(!m.blocks[head].body.contains(&inv2_id));
    }

    /// A loop `pre -> head (self-loop) -> exit` whose header computes `n` invariant
    /// values `x + k` (`x` made in `pre`), all summed into a value the exit uses.
    /// Returns the module, `pre`, `head`, and the invariant instructions.
    fn loop_with_invariants(n: u32) -> (Module, usize, usize, Vec<u32>) {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![i32t]);
        m.ptr(sink_ty);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);

        let pre = m.new_block();
        let head = m.new_block();
        let exit = m.new_block();
        let (k93, k0, k1, k16) = (m.i32(93), m.i32(0), m.i32(1), m.i32(16));
        let x = m.call(pre, tid, vec![k93, k0]);
        m.terminate(pre, Term::Br(head));

        let iv = m.phi(head, i32t);
        let acc = m.phi(head, i32t);
        let mut invariants = Vec::new();
        let mut sum = acc;
        for k in 0..n {
            let kk = m.i32(1000 + k);
            let inv = m.bin(head, Bin::Add, x, kk);
            let V::Inst(id) = inv else { panic!() };
            invariants.push(id);
            sum = m.bin(head, Bin::Add, sum, inv);
        }
        let next_iv = m.bin(head, Bin::Add, iv, k1);
        let cont = m.cmp(head, pred::IULT, next_iv, k16);
        m.set_phi(iv, vec![(k0, pre), (next_iv, head)]);
        m.set_phi(acc, vec![(k0, pre), (sum, head)]);
        m.terminate(head, Term::CondBr(cont, head, exit));
        m.call(exit, sink, vec![sum]);
        m.terminate(exit, Term::Ret);
        (m, pre, head, invariants)
    }

    /// [`LICM`] is its own bit: without it nothing leaves the loop, even with
    /// [`FIXED`]; with it alone (no [`FIXED`]) the invariants do.
    #[test]
    fn licm_runs_on_its_own_bit() {
        let (mut m, pre, head, inv) = loop_with_invariants(2);
        m.optimise(ALL & !LICM);
        assert!(inv.iter().all(|i| m.blocks[head].body.contains(i)), "moved without LICM");
        assert!(inv.iter().all(|i| !m.blocks[pre].body.contains(i)));

        let (mut m, pre, _, inv) = loop_with_invariants(2);
        m.optimise(LICM);
        assert!(inv.iter().all(|i| m.blocks[pre].body.contains(i)), "LICM alone moved nothing");
        assert_eq!(
            ALL & !(LICM | GUARDS | JUMPS_ALL),
            767,
            "the default without LICM, GUARDS, and JUMPS_ALL is the legacy default before their bits"
        );
        assert_eq!(ALL & !LICM, 767 | GUARDS | JUMPS_ALL);
    }

    /// [`MAX_HOIST_PER_LOOP`] holds over calls that share the count (the rounds of
    /// [`Module::optimise`]), not per call: a second call with the same count moves
    /// nothing more, a call with a fresh count moves the rest.
    #[test]
    fn licm_cap_holds_over_rounds() {
        let n = MAX_HOIST_PER_LOOP as u32 + 10;
        let (mut m, pre, head, inv) = loop_with_invariants(n);
        let moved = |m: &Module| inv.iter().filter(|i| m.blocks[pre].body.contains(i)).count();

        let mut hoisted = FxHashMap::default();
        assert!(m.hoist_loop_invariants(&mut hoisted, MAX_HOIST_PER_LOOP));
        assert_eq!(moved(&m), MAX_HOIST_PER_LOOP);
        assert_eq!(hoisted.get(&head), Some(&MAX_HOIST_PER_LOOP));

        assert!(
            !m.hoist_loop_invariants(&mut hoisted, MAX_HOIST_PER_LOOP),
            "the next round moved more"
        );
        assert_eq!(moved(&m), MAX_HOIST_PER_LOOP);

        assert!(m.hoist_loop_invariants(&mut FxHashMap::default(), MAX_HOIST_PER_LOOP));
        assert_eq!(moved(&m), n as usize);
    }

    /// [`LICM`] and [`REUSE`] read a thread's own variable (`Module::private_global`) as
    /// memory, not as a constant table: the load in a loop that stores to it stays in the loop.
    #[test]
    fn licm_keeps_a_threads_own_variable_in_its_loop() {
        let mut m = Module::default();
        let (i32t, void) = (m.int(32), m.void());
        let wty = m.func_ty(void, vec![i32t, i32t]);
        let writes = m.function("dx.op.bufferStore.i32", wty, Some(Attr::NoUnwind), false);
        let (entry, h, x) = (m.new_block(), m.new_block(), m.new_block());
        let (k0, k1, k8) = (m.i32(0), m.i32(1), m.i32(8));
        let own = m.private_global("own", k0);
        m.terminate(entry, Term::Br(h));
        let now = m.load(h, own);
        let next = m.bin(h, Bin::Add, now, k1);
        m.store(h, own, next);
        let more = m.cmp(h, pred::IULT, next, k8);
        m.terminate(h, Term::CondBr(more, h, x));
        m.call(x, writes, vec![next, k1]);
        m.terminate(x, Term::Ret);

        m.optimise(LICM | REUSE);
        let in_loop = |b: usize, want: fn(&Op) -> bool| {
            m.blocks[b].body.iter().filter(|&&id| want(&m.insts[id as usize].op)).count()
        };
        assert_eq!(
            in_loop(h, |op| matches!(op, Op::Load(_))),
            1,
            "the loop reads the variable on every pass"
        );
        assert_eq!(
            in_loop(h, |op| matches!(op, Op::Store(V::Global(_), _))),
            1,
            "the loop writes the variable on every pass"
        );
        m.write();
    }
}

#[cfg(test)]
mod thread_tests {
    use super::*;
    use crate::emit::bitcode::{Attr, Bin, Term, pred};

    /// The shape of `dd24ff46af3ae6ee`'s two record searches, cut down: `count == 0` skips
    /// the first search with "not found" (-1), the join of that with what it found is asked
    /// whether it is -1, and the "found" side tests `count == 0` again (or, without
    /// `second_on_same_test`, another value). Returns the module and the blocks (skip, body,
    /// work, exit).
    fn searches(second_on_same_test: bool) -> (Module, [usize; 4]) {
        let mut m = Module::default();
        let i32t = m.int(32);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let tid_fn = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let [entry, skip, search, join, body, skip2, work, exit] = [(); 8].map(|_| m.new_block());
        let (op_tid, zero, one, seven, none) =
            (m.i32(93), m.i32(0), m.i32(1), m.i32(7), m.i32(u32::MAX));
        let count = m.call(entry, tid_fn, vec![op_tid, zero]);
        let empty = m.cmp(entry, pred::EQ, count, zero);
        m.terminate(entry, Term::CondBr(empty, skip, search));
        m.terminate(skip, Term::Br(join));
        let found = m.bin(search, Bin::Add, count, one);
        m.terminate(search, Term::Br(join));
        let record = m.phi(join, i32t);
        m.set_phi(record, vec![(none, skip), (found, search)]);
        let some = m.cmp(join, pred::NE, none, record);
        m.terminate(join, Term::CondBr(some, body, exit));
        let again = if second_on_same_test {
            empty
        } else {
            m.cmp(body, pred::EQ, count, seven)
        };
        m.bin(body, Bin::Add, record, one);
        m.terminate(body, Term::CondBr(again, skip2, work));
        m.terminate(skip2, Term::Br(exit));
        m.terminate(work, Term::Br(exit));
        m.terminate(exit, Term::Ret);
        (m, [skip, body, work, exit])
    }

    /// `searches(second_on_same_test)` optimised as on an AMD host or another.
    fn optimised(second_on_same_test: bool, amd: bool) -> (Module, [usize; 4]) {
        let (mut m, blocks) = searches(second_on_same_test);
        crate::emit::lower::TEST_HOST_AMD.set(Some(amd));
        m.optimise(FOLD | FACTS);
        crate::emit::lower::TEST_HOST_AMD.set(None);
        (m, blocks)
    }

    #[test]
    fn a_test_made_again_behind_a_not_found_join_is_folded_on_amd() {
        let (m, [skip, body, work, exit]) = optimised(true, true);
        assert!(
            matches!(m.blocks[skip].term, Some(Term::Br(to)) if to == exit),
            "the skip goes straight out"
        );
        assert!(
            matches!(m.blocks[body].term, Some(Term::Br(to)) if to == work),
            "the second test is the first one's other outcome: {:?}",
            m.blocks[body].term
        );
    }

    #[test]
    fn other_hosts_keep_the_test_made_again() {
        let (m, [_, body, ..]) = optimised(true, false);
        assert!(matches!(m.blocks[body].term, Some(Term::CondBr(..))));
    }

    #[test]
    fn a_not_found_join_without_a_test_made_again_is_left_alone() {
        let (m, [skip, body, ..]) = optimised(false, true);
        let (unchanged, _) = searches(false);
        assert!(matches!(
            (m.blocks[skip].term, unchanged.blocks[skip].term),
            (Some(Term::Br(a)), Some(Term::Br(b))) if a == b
        ));
        assert!(matches!(m.blocks[body].term, Some(Term::CondBr(..))));
    }
}

/// [`FOLD`]: which values are one value in every lane of the host wave that
/// has them, where a wave operation reads them (`larpcity/larp` #1635, GPL-3.0-or-later).
struct Uniform<'a> {
    m: &'a Module,
    no_buffer_stores: bool,
    block_of: Vec<usize>,
    preds: Vec<Vec<usize>>,
    idom: Vec<usize>,
    loops: Vec<Vec<bool>>,
    parted: Vec<bool>,
    uni: Vec<bool>,
}

impl Uniform<'_> {
    fn dominates(&self, a: usize, mut b: usize) -> bool {
        loop {
            if a == b {
                return true;
            }
            if b == 0 || self.idom[b] == usize::MAX {
                return false;
            }
            b = self.idom[b];
        }
    }

    fn is_u(&self, v: V, at: usize) -> bool {
        let V::Inst(i) = v else { return true };
        let b = self.block_of[i as usize];
        self.uni[i as usize]
            && !(self.loops.iter().zip(&self.parted)).any(|(l, &p)| p && l[b] && !l[at])
    }

    fn lane_branch(&self, x: usize) -> Option<(usize, usize)> {
        match self.m.blocks[x].term {
            Some(Term::CondBr(c, t, f)) if t != f && !self.is_u(c, x) => Some((t, f)),
            _ => None,
        }
    }

    fn op(&self, i: u32) -> bool {
        let at = self.block_of[i as usize];
        let u = |v: V| self.is_u(v, at);
        match &self.m.insts[i as usize].op {
            Op::Bin(_, a, b, _) | Op::Cmp(_, a, b) => u(*a) && u(*b),
            Op::Cast(_, v) | Op::Extract(v, _) => u(*v),
            Op::Select(c, t, f) => {
                u(*t)
                    && u(*f)
                    && (u(*c)
                        || self.m.first_lane_of(*t) == Some(*f)
                        || self.m.first_lane_of(*f) == Some(*t))
            }
            Op::Phi(incoming) => self.join(at, incoming),
            Op::Call(f, args) => {
                let name = self.m.funcs[*f as usize].name.as_str();
                let name = name.strip_prefix("dx.op.").unwrap_or(name);
                let arg = |n: usize| args.get(n).is_some_and(|&a| u(a));
                if [
                    "groupId.",
                    "waveReadLaneFirst.",
                    "waveActiveAllEqual.",
                    "waveActiveOp.",
                    "waveActiveBit.",
                ]
                .iter()
                .any(|p| name.starts_with(p))
                    || matches!(name, "waveAnyTrue" | "waveAllTrue" | "waveActiveBallot")
                {
                    true
                } else if name == "createHandleFromBinding" {
                    arg(1) && arg(2)
                } else if name.starts_with("cbufferLoadLegacy.") {
                    arg(1) && arg(2)
                } else if name == "createHandleFromHeap" || name == "annotateHandle" {
                    arg(1)
                } else if name.starts_with("waveReadLaneAt.") {
                    arg(2)
                } else if name.starts_with("rawBufferLoad.") {
                    self.m.read_only_raw(args.get(1).copied()) && arg(1) && arg(2)
                } else if name.starts_with("bufferLoad.") {
                    self.m
                        .read_only_typed_buffer(args.get(1).copied(), self.no_buffer_stores)
                        && arg(1)
                        && arg(2)
                } else if [
                    "unary.",
                    "unaryBits.",
                    "binary.",
                    "tertiary.",
                    "quaternary.",
                    "isSpecialFloat.",
                    "dot",
                ]
                .iter()
                .any(|p| name.starts_with(p))
                {
                    !self.m.is_derivative_call(*f, args) && args.iter().all(|&a| u(a))
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn join(&self, b: usize, incoming: &[(V, usize)]) -> bool {
        if b == 0
            || !incoming
                .iter()
                .all(|&(v, p)| self.idom[p] != usize::MAX && self.is_u(v, p))
        {
            return false;
        }
        let n = self.m.blocks.len();
        let mut seen = vec![false; n];
        let mut leaves = vec![false; n];
        let mut region = Vec::new();
        for &(_, pred) in incoming {
            let stop = if self.dominates(b, pred) {
                b
            } else {
                self.idom[b]
            };
            for &x in &region {
                seen[x] = false;
                leaves[x] = false;
            }
            region.clear();
            region.push(pred);
            seen[pred] = true;
            let mut stack = vec![pred];
            while let Some(x) = stack.pop() {
                if x == stop {
                    continue;
                }
                if x == 0 {
                    return false;
                }
                for &p in &self.preds[x] {
                    if !seen[p] {
                        seen[p] = true;
                        region.push(p);
                        stack.push(p);
                    }
                }
            }
            let mut more = true;
            while more {
                more = false;
                for &x in &region {
                    if x == pred || x == stop || leaves[x] {
                        continue;
                    }
                    let out = successors(self.m.blocks[x].term).iter().any(|&s| {
                        !seen[s]
                            || (stop == b && s == stop)
                            || (s != pred && s != stop && leaves[s])
                    });
                    if out {
                        leaves[x] = true;
                        more = true;
                    }
                }
            }
            for &x in &region {
                let Some((t, f)) = self.lane_branch(x) else {
                    continue;
                };
                if x == pred
                    || x == stop
                    || !seen[t]
                    || !seen[f]
                    || (stop == b && (t == stop || f == stop))
                    || leaves[t]
                    || leaves[f]
                {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod wave_and_f16_tests {
    use super::*;

    struct Kit {
        m: Module,
        b: usize,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit { m, b }
    }

    impl Kit {
        fn op(&mut self, b: usize, name: &str, attr: Attr, ret: Ty, code: u32, args: &[V]) -> V {
            let i32t = self.m.int(32);
            let mut params = vec![i32t];
            params.extend(args.iter().map(|&a| self.m.type_of(a)));
            let fty = self.m.func_ty(ret, params);
            self.m.ptr(fty);
            let f = self
                .m
                .function(&format!("dx.op.{name}"), fty, Some(attr), false);
            let mut call = vec![self.m.i32(code)];
            call.extend_from_slice(args);
            self.m.call(b, f, call)
        }

        fn i32_op(&mut self, b: usize, name: &str, attr: Attr, code: u32, args: &[V]) -> V {
            let i32t = self.m.int(32);
            self.op(b, name, attr, i32t, code, args)
        }

        fn first(&mut self, b: usize, x: V) -> V {
            self.i32_op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, 118, &[x])
        }

        fn thread(&mut self, b: usize) -> V {
            let z = self.m.i32(0);
            self.i32_op(b, "threadId.i32", Attr::ReadNone, 93, &[z])
        }

        fn group(&mut self, b: usize) -> V {
            let z = self.m.i32(0);
            self.i32_op(b, "groupId.i32", Attr::ReadNone, 94, &[z])
        }

        fn store(&mut self, b: usize, v: V) {
            let z = self.m.i32(0);
            let void = self.m.void();
            self.op(b, "bufferStore.i32", Attr::NoUnwind, void, 69, &[z, v]);
        }

        fn raw(&mut self, b: usize, index: V, per_lane: bool, kind: u32) -> V {
            let i32t = self.m.int(32);
            let handle = self.m.named_struct("dx.types.Handle", vec![i32t]);
            let props_ty = self
                .m
                .named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let (no, nu) = (self.m.bool(false), self.m.bool(per_lane));
            let h = self.op(
                b,
                "createHandleFromHeap",
                Attr::ReadNone,
                handle,
                218,
                &[index, no, nu],
            );
            let p = [self.m.i32(kind), self.m.i32(0)];
            let props = self.m.aggregate(props_ty, &p);
            self.op(
                b,
                "annotateHandle",
                Attr::ReadNone,
                handle,
                216,
                &[h, props],
            )
        }

        fn load(&mut self, b: usize, h: V, at: V) -> V {
            let i32t = self.m.int(32);
            let ret = self.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
            let undef = self.m.undef(i32t);
            let (mask, align) = (self.m.i8(1), self.m.i32(4));
            let r = self.op(
                b,
                "rawBufferLoad.i32",
                Attr::ReadOnly,
                ret,
                139,
                &[h, at, undef, mask, align],
            );
            self.m.extract(b, r, 0)
        }
    }

    fn calls(m: &Module, name: &str) -> usize {
        let reached = m.reached();
        (m.blocks.iter().enumerate())
            .filter(|(b, _)| reached[*b])
            .flat_map(|(_, blk)| &blk.body)
            .filter(|&&i| {
                matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name.starts_with(name))
            })
            .count()
    }

    fn read_of(m: &Module, b: usize, v: V) -> bool {
        m.blocks[b]
            .body
            .iter()
            .any(|&i| m.first_lane_of(V::Inst(i)) == Some(v))
    }

    fn per_lane(m: &Module, b: usize) -> Vec<bool> {
        (m.blocks[b].body.iter())
            .filter_map(|&i| match &m.insts[i as usize].op {
                Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.createHandleFromHeap" => {
                    Some(m.int_k(args[3]) == Some((1, 1)))
                }
                _ => None,
            })
            .collect()
    }

    fn waterfall(pixel: bool, per_lane_key: bool, votes: bool) -> (Kit, V) {
        let mut k = kit();
        if pixel {
            k.m.set_pixel_stage();
        }
        let entry = k.b;
        let head = k.m.new_block();
        let body = k.m.new_block();
        let latch = k.m.new_block();
        let exit = k.m.new_block();
        let i1t = k.m.int(1);
        let i32t = k.m.int(32);
        let one = k.m.i32(1);
        let tid = k.thread(entry);
        let gid = k.group(entry);
        let table = k.raw(entry, one, false, 11);
        let offset = if per_lane_key { tid } else { gid };
        let key = k.load(entry, table, offset);
        let initially_active = k.m.cmp(entry, pred::NE, tid, one);
        k.m.terminate(entry, Term::Br(head));

        let remaining = k.m.phi(head, i1t);
        let first = k.first(head, key);
        let first = if pixel {
            let helper = k.op(head, "isHelperLane.i1", Attr::ReadOnly, i1t, 221, &[]);
            k.m.select(head, helper, key, first)
        } else {
            first
        };
        let equal = k.m.cmp(head, pred::EQ, key, first);
        let matched = k.m.bin(head, Bin::And, remaining, equal);
        k.m.terminate(head, Term::Br(body));

        let resource = k.raw(body, key, true, 11);
        let value = k.load(body, resource, one);
        let value = if pixel {
            let f32t = k.m.float();
            let x = k.m.cast(body, Cast::Bitcast, value, f32t);
            let d = k.op(body, "derivCoarseX.f32", Attr::ReadOnly, f32t, 83, &[x]);
            k.m.cast(body, Cast::Bitcast, d, i32t)
        } else {
            value
        };
        k.store(body, value);
        k.m.terminate(body, Term::Br(latch));

        let yes = k.m.bool(true);
        let missed = k.m.bin(latch, Bin::Xor, matched, yes);
        let next = k.m.bin(latch, Bin::And, remaining, missed);
        k.m.set_phi(remaining, vec![(initially_active, entry), (next, latch)]);
        let again = if votes {
            let any = k.op(latch, "waveAnyTrue", Attr::NoUnwind, i1t, 113, &[next]);
            let done = k.m.bin(latch, Bin::Xor, next, yes);
            let all = k.op(latch, "waveAllTrue", Attr::NoUnwind, i1t, 114, &[done]);
            let not_all = k.m.bin(latch, Bin::Xor, all, yes);
            let four = k.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
            let ballot = k.op(latch, "waveActiveBallot", Attr::NoUnwind, four, 116, &[next]);
            let lo = k.m.extract(latch, ballot, 0);
            let zero = k.m.i32(0);
            let nonempty = k.m.cmp(latch, pred::NE, lo, zero);
            let vote = k.m.bin(latch, Bin::Or, any, not_all);
            k.m.bin(latch, Bin::Or, vote, nonempty)
        } else {
            next
        };
        k.m.terminate(latch, Term::CondBr(again, head, exit));
        k.m.terminate(exit, Term::Ret);
        (k, resource)
    }

    #[test]
    fn uniform_waterfall_folds_the_exec_phi_backedge_and_heap_flag() {
        for (pixel, votes) in [(false, true), (true, false)] {
            let (mut k, _) = waterfall(pixel, false, votes);
            k.m.optimise(FOLD | DEAD | JUMPS);
            assert_eq!(k.m.reached().into_iter().filter(|&b| b).count(), 1);
            assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
            assert_eq!(per_lane(&k.m, k.b), [false, false]);
            assert_eq!(calls(&k.m, "dx.op.bufferStore"), 1);
            assert_eq!(calls(&k.m, "dx.op.wave"), 0);
            assert_eq!(calls(&k.m, "dx.op.derivCoarseX"), usize::from(pixel));
            k.m.write();
        }
    }

    #[test]
    fn waterfall_keeps_varying_keys_and_pixel_helper_votes() {
        for (pixel, per_lane_key, votes) in
            [(false, true, true), (true, true, false), (true, false, true)]
        {
            let (mut k, resource) = waterfall(pixel, per_lane_key, votes);
            k.m.optimise(FOLD | DEAD | JUMPS);
            assert!(!k.m.wave_uniform().loops.is_empty());
            let args = k.m.call_args(resource, "dx.op.annotateHandle").unwrap();
            let heap = k.m.call_args(args[1], "dx.op.createHandleFromHeap").unwrap();
            assert_eq!(k.m.int_k(heap[3]), Some((1, u64::from(per_lane_key))));
            assert_eq!(
                calls(&k.m, "dx.op.waveReadLaneFirst"),
                usize::from(per_lane_key)
            );
            assert_eq!(calls(&k.m, "dx.op.waveAnyTrue"), usize::from(votes));
            assert_eq!(calls(&k.m, "dx.op.derivCoarseX"), usize::from(pixel));
            k.m.write();
        }
    }

    #[test]
    fn first_lane_reads_of_one_value_fold() {
        let mut k = kit();
        let b = k.b;
        let (tid, gid) = (k.thread(b), k.group(b));
        let one = k.m.i32(1);
        let g1 = k.m.bin(b, Bin::Add, gid, one);
        let h = k.raw(b, one, false, 11);
        let at = k.m.bin(b, Bin::Shl, g1, one);
        let ro = k.load(b, h, at);
        let w = k.raw(b, one, false, 11 | 0x1000);
        let rw = k.load(b, w, at);
        let per = k.load(b, h, tid);
        for v in [g1, ro, rw, tid, per] {
            let r = k.first(b, v);
            k.store(b, r);
        }
        k.m.terminate(b, Term::Ret);
        k.m.optimise(ALL);
        assert_eq!(calls(&k.m, "dx.op.waveReadLaneFirst"), 3);
        assert!(!read_of(&k.m, b, g1) && !read_of(&k.m, b, ro));
        assert!(read_of(&k.m, b, rw) && read_of(&k.m, b, tid) && read_of(&k.m, b, per));
        k.m.write();
    }

    #[test]
    fn read_only_typed_buffer_loads_are_wave_uniform_and_constant_dxil_intrinsics_fold() {
        let mut k = kit();
        let b = k.b;
        let (tid, gid) = (k.thread(b), k.group(b));
        let i32t = k.m.int(32);
        let ret = k.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
        let undef = k.m.undef(i32t);
        let one = k.m.i32(1);

        // Typed buffer SRV (`kind = 10`, no `0x1000` UAV bit) vs UAV (`10 | 0x1000`).
        let h_srv = k.raw(b, one, false, 10);
        let h_uav = k.raw(b, one, false, 10 | 0x1000);
        let srv_res = k.op(b, "bufferLoad.i32", Attr::ReadOnly, ret, 68, &[h_srv, gid, undef]);
        let srv_val = k.m.extract(b, srv_res, 0);
        let uav_res = k.op(b, "bufferLoad.i32", Attr::ReadOnly, ret, 68, &[h_uav, gid, undef]);
        let uav_val = k.m.extract(b, uav_res, 0);
        let lane_res = k.op(b, "bufferLoad.i32", Attr::ReadOnly, ret, 68, &[h_srv, tid, undef]);
        let lane_val = k.m.extract(b, lane_res, 0);
        for v in [srv_val, uav_val, lane_val] {
            let r = k.first(b, v);
            k.store(b, r);
        }

        // Constant DXIL bit/mad/bfe/bfi intrinsics.
        let c_bfrev = {
            let x = k.m.i32(0x8000_0005);
            k.i32_op(b, "unary.i32", Attr::ReadNone, 30, &[x])
        };
        let c_cnt = {
            let x = k.m.i32(0xF00D_0003);
            k.i32_op(b, "unaryBits.i32", Attr::ReadNone, 31, &[x])
        };
        let c_flo0 = {
            let x = k.m.i32(0);
            k.i32_op(b, "unaryBits.i32", Attr::ReadNone, 32, &[x])
        };
        let c_flo = {
            let x = k.m.i32(0x0010_0080);
            k.i32_op(b, "unaryBits.i32", Attr::ReadNone, 32, &[x])
        };
        let c_fhi0 = {
            let x = k.m.i32(0);
            k.i32_op(b, "unaryBits.i32", Attr::ReadNone, 33, &[x])
        };
        let c_fhi_msb = {
            let x = k.m.i32(0x8000_0000);
            k.i32_op(b, "unaryBits.i32", Attr::ReadNone, 33, &[x])
        };
        let c_fhi_lsb = {
            let x = k.m.i32(1);
            k.i32_op(b, "unaryBits.i32", Attr::ReadNone, 33, &[x])
        };
        let c_fshi_neg1 = {
            let x = k.m.i32(u32::MAX);
            k.i32_op(b, "unaryBits.i32", Attr::ReadNone, 34, &[x])
        };
        let c_fshi_neg2 = {
            let x = k.m.i32((-2i32) as u32);
            k.i32_op(b, "unaryBits.i32", Attr::ReadNone, 34, &[x])
        };
        let c_fshi_pos = {
            let x = k.m.i32(0x0040_0000);
            k.i32_op(b, "unaryBits.i32", Attr::ReadNone, 34, &[x])
        };
        let c_imad = {
            let (a, bb, cc) = (k.m.i32((-3i32) as u32), k.m.i32(7), k.m.i32(100));
            k.i32_op(b, "tertiary.i32", Attr::ReadNone, 48, &[a, bb, cc])
        };
        let c_umad = {
            let (a, bb, cc) = (k.m.i32(9), k.m.i32(11), k.m.i32(5));
            k.i32_op(b, "tertiary.i32", Attr::ReadNone, 49, &[a, bb, cc])
        };
        let c_ibfe = {
            // Bits [12:8] of `0x8142_F304`: `(0xF304 >> 8) & 0x1F = 0x13` (bit 4 set -> signed -13).
            let (w, o, val) = (k.m.i32(5), k.m.i32(8), k.m.i32(0x8142_F304));
            k.i32_op(b, "tertiary.i32", Attr::ReadNone, 51, &[w, o, val])
        };
        let c_ubfe = {
            let (w, o, val) = (k.m.i32(5), k.m.i32(8), k.m.i32(0x8142_F304));
            k.i32_op(b, "tertiary.i32", Attr::ReadNone, 52, &[w, o, val])
        };
        let c_bfi = {
            let (w, o, src, dst) = (k.m.i32(8), k.m.i32(4), k.m.i32(0xAB), k.m.i32(0x1234_500F));
            k.i32_op(b, "quaternary.i32", Attr::ReadNone, 53, &[w, o, src, dst])
        };
        let outs = [
            (c_bfrev, 0xA000_0001u32),
            (c_cnt, 9),
            (c_flo0, u32::MAX),
            (c_flo, 7),
            (c_fhi0, u32::MAX),
            (c_fhi_msb, 0),
            (c_fhi_lsb, 31),
            (c_fshi_neg1, u32::MAX),
            (c_fshi_neg2, 31),
            (c_fshi_pos, 9),
            (c_imad, 79),
            (c_umad, 104),
            (c_ibfe, (-13i32) as u32),
            (c_ubfe, 19),
            (c_bfi, 0x1234_5ABF),
        ];
        for &(v, _) in &outs {
            k.store(b, v);
        }
        k.m.terminate(b, Term::Ret);
        k.m.optimise(ALL);

        assert_eq!(
            calls(&k.m, "dx.op.waveReadLaneFirst"),
            2,
            "uniform SRV bufferLoad folds waveReadLaneFirst; UAV and per-lane loads keep theirs"
        );
        assert!(!read_of(&k.m, b, srv_val));
        assert!(read_of(&k.m, b, uav_val) && read_of(&k.m, b, lane_val));
        assert_eq!(calls(&k.m, "dx.op.unary.i32"), 0);
        assert_eq!(calls(&k.m, "dx.op.unaryBits.i32"), 0);
        assert_eq!(calls(&k.m, "dx.op.tertiary.i32"), 0);
        assert_eq!(calls(&k.m, "dx.op.quaternary.i32"), 0);

        // Check folded constant values stored by the trailing 15 bufferStore calls.
        let stored_consts: Vec<u32> = k.m.blocks[b]
            .body
            .iter()
            .filter_map(|&id| match &k.m.insts[id as usize].op {
                Op::Call(f, args) if k.m.funcs[*f as usize].name == "dx.op.bufferStore.i32" => {
                    k.m.int_k(args[2]).map(|(_, v)| v as u32)
                }
                _ => None,
            })
            .collect();
        let expected: Vec<u32> = outs.iter().map(|&(_, e)| e).collect();
        assert_eq!(stored_consts, expected);
    }

    /// The bounced light fix keeps the first-lane read of an integer division's estimate, through
    /// the legacy multiply's zero test too, and of nothing else; without it all of them fold.
    #[test]
    fn the_bounced_light_fix_keeps_only_the_first_lane_reads_of_division_estimates() {
        let reads = |keep: bool| {
            let mut k = kit();
            let b = k.b;
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let d = k.group(b);
            let df = k.m.cast(b, Cast::UiToFp, d, f32t);
            let one = k.m.f32(1.0f32.to_bits());
            let zero = k.m.f32(0);
            let rcp = k.m.bin(b, Bin::SDiv, one, df);
            for (factor, legacy) in [(0x4F7F_FFFE, false), (0x4F80_0000, false), (0x4F7F_FFFE, true), (0x4480_0000, false)] {
                let factor = k.m.f32(factor);
                let mut x = k.m.bin(b, Bin::Mul, rcp, factor);
                if legacy {
                    let is_zero = k.m.cmp(b, pred::OEQ, rcp, zero);
                    x = k.m.select(b, is_zero, zero, x);
                }
                let e = k.m.cast(b, Cast::FpToUi, x, i32t);
                let e = k.first(b, e);
                k.store(b, e);
            }
            let plain = k.first(b, d);
            k.store(b, plain);
            k.m.terminate(b, Term::Ret);
            k.m.keep_divide_estimates = keep;
            k.m.optimise(FOLD);
            calls(&k.m, "dx.op.waveReadLaneFirst")
        };
        assert_eq!(reads(false), 0);
        assert_eq!(reads(true), 3, "the three estimates, not the other multiply or the plain value");
    }

    #[test]
    fn fold_uniform_wave_reads_preserves_get_dimensions_and_pinned_amd_ops() {
        let mut k = kit();
        let entry = k.b;
        let idx = k.group(entry);
        let free_wave = k.first(entry, idx);
        let pinned_wave = k.first(entry, idx);
        if let V::Inst(id) = pinned_wave {
            k.m.pinned_wave_reads.insert(id);
        }
        k.store(entry, free_wave);
        k.store(entry, pinned_wave);

        let h_plain = k.raw(entry, idx, true, 11);
        let h_dim = k.raw(entry, idx, true, 11);
        let i32t = k.m.int(32);
        let dim_ret = k.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
        let mip0 = k.m.i32(0);
        let dims = k.op(entry, "getDimensions", Attr::ReadOnly, dim_ret, 72, &[h_dim, mip0]);
        let w = k.m.extract(entry, dims, 0);
        k.store(entry, w);
        let u1 = k.load(entry, h_plain, mip0);
        k.store(entry, u1);
        k.m.terminate(entry, Term::Ret);

        k.m.optimise(FOLD);
        assert_eq!(
            calls(&k.m, "dx.op.waveReadLaneFirst"),
            1,
            "only pinned waveReadLaneFirst stays"
        );
        assert_eq!(
            per_lane(&k.m, entry),
            vec![false, true],
            "plain handle folds to uniform; getDimensions handle stays non-uniform"
        );
    }

    #[test]
    fn the_lane_number_is_one_value_for_the_whole_run() {
        let mut k = kit();
        let entry = k.b;
        let next = k.m.new_block();
        let a = k.i32_op(entry, "waveGetLaneIndex", Attr::ReadOnly, 111, &[]);
        k.store(entry, a);
        k.m.terminate(entry, Term::Br(next));
        let b = k.i32_op(next, "waveGetLaneIndex", Attr::ReadOnly, 111, &[]);
        k.store(next, b);
        let _unread = k.i32_op(next, "waveGetLaneIndex", Attr::ReadOnly, 111, &[]);
        k.m.terminate(next, Term::Ret);
        k.m.optimise(ALL);
        assert_eq!(calls(&k.m, "dx.op.waveGetLaneIndex"), 1);
    }

    #[test]
    fn native_f16_pack_unpack_and_usage() {
        let mut m = Module::default();
        let i8t = m.int(8);
        let i16t = m.int(16);
        let i32t = m.int(32);
        let f16t = m.half();
        let void = m.void();
        let ptr_i8 = m.ptr(i8t);
        let h_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
        let r_ty = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let _main = m.function("main", main_ty, None, true);
        let f_load_ty = m.func_ty(r_ty, vec![i32t, h_ty, i32t, i32t, i8t, i32t]);
        m.ptr(f_load_ty);
        let f_load = m.function("dx.op.rawBufferLoad.i32", f_load_ty, Some(Attr::ReadOnly), false);
        let f_store_ty = m.func_ty(void, vec![i32t, h_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
        m.ptr(f_store_ty);
        let f_store = m.function("dx.op.rawBufferStore.i32", f_store_ty, Some(Attr::NoUnwind), false);
        let b = m.new_block();
        let undef_h = m.undef(h_ty);
        let undef32 = m.undef(i32t);
        let c0 = m.i32(0);
        let c16 = m.i32(16);
        let mask15 = m.i8(15);
        let four = m.i32(4);
        let op_load = m.i32(139);
        let op_store = m.i32(140);
        let h_one = m.f16(0x3C00);
        let h_two = m.f16(0x4000);
        let k_i16 = m.int_const(i16t, 0x3C00);
        let loaded = m.call(b, f_load, vec![op_load, undef_h, c0, undef32, mask15, four]);
        let raw0 = m.extract(b, loaded, 0);
        let raw1 = m.extract(b, loaded, 1);

        let lo16 = m.cast(b, Cast::Trunc, raw0, i16t);
        let hi16 = m.cast(b, Cast::Trunc, raw1, i16t);
        let lo_h = m.cast(b, Cast::Bitcast, lo16, f16t);
        let hi_h = m.cast(b, Cast::Bitcast, hi16, f16t);
        let lo_h_add = m.bin(b, Bin::Add, lo_h, h_one);
        let hi_h_add = m.bin(b, Bin::Add, hi_h, h_two);
        let lo_bits = m.cast(b, Cast::Bitcast, lo_h_add, i16t);
        let hi_bits = m.cast(b, Cast::Bitcast, hi_h_add, i16t);
        let lo_z = m.cast(b, Cast::ZExt, lo_bits, i32t);
        let hi_z = m.cast(b, Cast::ZExt, hi_bits, i32t);
        let hi_sh = m.bin(b, Bin::Shl, hi_z, c16);
        let packed = m.bin(b, Bin::Or, lo_z, hi_sh);

        let unpacked_lo = m.cast(b, Cast::Trunc, packed, i16t);
        let unpacked_hi_32 = m.bin(b, Bin::LShr, packed, c16);
        let unpacked_hi = m.cast(b, Cast::Trunc, unpacked_hi_32, i16t);

        let out_lo = m.cast(b, Cast::ZExt, unpacked_lo, i32t);
        let out_hi = m.cast(b, Cast::ZExt, unpacked_hi, i32t);
        let k_half = m.cast(b, Cast::Bitcast, k_i16, f16t);
        let k_back = m.cast(b, Cast::Bitcast, k_half, i16t);
        let k_out = m.cast(b, Cast::ZExt, k_back, i32t);
        m.call(
            b,
            f_store,
            vec![op_store, undef_h, c0, undef32, out_lo, out_hi, k_out, c0, mask15, four],
        );
        m.terminate(b, Term::Ret);

        m.optimise(ALL);
        let u = m.usage();
        assert!(u.native_low_precision);

        let ops: Vec<&Op> = m.blocks[b].body.iter().map(|&idx| &m.insts[idx as usize].op).collect();
        assert!(
            !ops.iter().any(|op| matches!(op, Op::Bin(Bin::Shl | Bin::Or | Bin::LShr, _, _, _))),
            "pack/unpack not eliminated: {ops:?}"
        );
        let store_args = ops
            .iter()
            .find_map(|op| match op {
                Op::Call(f, args) if f_store == V::Func(*f) => Some(args),
                _ => None,
            })
            .expect("store present");
        assert_eq!(m.int_k(store_args[6]), Some((32, 0x3C00)));
    }

    /// AMD host guards (`iceboerg00/larp-amd` `9fc9808c`): `keep_first_lane`
    /// keeps uniform `waveReadLaneFirst` calls and `keep_non_uniform` keeps the
    /// non-uniform flag on `createHandleFromHeap`.
    #[test]
    fn amd_keep_first_lane_and_non_uniform_guards_preserve_driver_workarounds() {
        let mut m = Module::default();
        m.set_keep_first_lane(true);
        m.set_keep_non_uniform(true);
        let void = m.void();
        let i1t = m.int(1);
        let i8t = m.int(8);
        let i8p = m.ptr(i8t);
        let i32t = m.int(32);
        let h_ty = m.named_struct("dx.types.Handle", vec![i8p]);
        let fty = m.func_ty(void, vec![]);
        m.ptr(fty);
        let _main = m.function("main", fty, None, true);
        let f_gid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(f_gid_ty);
        let f_gid = m.function("dx.op.groupId.i32", f_gid_ty, Some(Attr::ReadNone), false);
        let f_wave_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(f_wave_ty);
        let f_wave = m.function("dx.op.waveReadLaneFirst.i32", f_wave_ty, Some(Attr::NoUnwind), false);
        let f_heap_ty = m.func_ty(h_ty, vec![i32t, i32t, i1t, i1t]);
        m.ptr(f_heap_ty);
        let f_heap = m.function("dx.op.createHandleFromHeap", f_heap_ty, Some(Attr::ReadNone), false);
        let f_use_ty = m.func_ty(void, vec![h_ty]);
        m.ptr(f_use_ty);
        let f_use = m.function("test.use", f_use_ty, Some(Attr::NoUnwind), false);

        let b = m.new_block();
        let c0 = m.i32(0);
        let op_gid = m.i32(94);
        let op_wave = m.i32(118);
        let op_heap = m.i32(218);
        let b_false = m.bool(false);
        let b_true = m.bool(true);
        let gid = m.call(b, f_gid, vec![op_gid, c0]);
        let rd = m.call(b, f_wave, vec![op_wave, gid]);
        let h = m.call(b, f_heap, vec![op_heap, rd, b_false, b_true]);
        m.call(b, f_use, vec![h]);
        m.terminate(b, Term::Ret);

        m.optimise(ALL);
        assert!(
            m.blocks[b].body.iter().any(|&id| {
                matches!(&m.insts[id as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.waveReadLaneFirst.i32")
            }),
            "keep_first_lane must preserve uniform waveReadLaneFirst"
        );
        let heap_nu = m.blocks[b].body.iter().find_map(|&id| match &m.insts[id as usize].op {
            Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.createHandleFromHeap" => m.int_k(args[3]),
            _ => None,
        });
        assert_eq!(heap_nu, Some((1, 1)), "keep_non_uniform must preserve non_uniform=true");
    }

    /// `branch_on_plain_conditions` (`iceboerg00/larp-amd` `amd-4.7`): flips
    /// `br (xor c, true), t, f` to `br c, f, t` and eliminates the dead `xor`.
    #[test]
    fn branch_on_plain_conditions_flips_negated_branch() {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let fty = m.func_ty(void, vec![]);
        m.ptr(fty);
        let _main = m.function("main", fty, None, true);
        let f_in_ty = m.func_ty(i32t, vec![]);
        m.ptr(f_in_ty);
        let f_in = m.function("test.in", f_in_ty, Some(Attr::NoUnwind), false);
        let f_side_ty = m.func_ty(void, vec![i32t]);
        m.ptr(f_side_ty);
        let f_side = m.function("test.side", f_side_ty, Some(Attr::NoUnwind), false);

        let entry = m.new_block();
        let bt = m.new_block();
        let bf = m.new_block();
        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let c2 = m.i32(2);
        let v = m.call(entry, f_in, vec![]);
        let cond = m.cmp(entry, pred::NE, v, c0);
        let b_true = m.bool(true);
        let neg = m.bin(entry, Bin::Xor, cond, b_true);
        m.terminate(entry, Term::CondBr(neg, bt, bf));
        m.call(bt, f_side, vec![c1]);
        m.terminate(bt, Term::Ret);
        m.call(bf, f_side, vec![c2]);
        m.terminate(bf, Term::Ret);

        m.optimise_with_branches(ALL, AmdBranches::Plain);
        assert!(
            matches!(m.blocks[entry].term, Some(Term::CondBr(c, t, f)) if c == cond && t == bf && f == bt),
            "expected flipped CondBr(cond, bf, bt), got {:?}",
            m.blocks[entry].term
        );
        assert!(
            !m.blocks[entry]
                .body
                .iter()
                .any(|&id| matches!(m.insts[id as usize].op, Op::Bin(Bin::Xor, _, _, _))),
            "dead negation xor should be dropped"
        );
    }
}

#[cfg(test)]
mod finite_tests {
    //! The f32 value-range analyses and the bit-exact `legacy_mul` / `fcmp oeq x, 0`
    //! folds they allow. Ported from neon-agi/tequila `3b383a4`, keeping only the
    //! cases whose fold is exact for every input.
    use super::*;

    struct F {
        m: Module,
        b: usize,
        f32t: Ty,
        i32t: Ty,
        unknowns: u32,
    }

    fn fkit() -> F {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let (f32t, i32t) = (m.float(), m.int(32));
        F {
            m,
            b,
            f32t,
            i32t,
            unknowns: 0,
        }
    }

    impl F {
        fn op(&mut self, b: usize, name: &str, attr: Attr, ret: Ty, code: u32, args: &[V]) -> V {
            let mut params = vec![self.i32t];
            params.extend(args.iter().map(|&a| self.m.type_of(a)));
            let fty = self.m.func_ty(ret, params);
            self.m.ptr(fty);
            let f = self
                .m
                .function(&format!("dx.op.{name}"), fty, Some(attr), false);
            let mut call = vec![self.m.i32(code)];
            call.extend_from_slice(args);
            self.m.call(b, f, call)
        }

        /// An `i32` the analyses know nothing about (a thread or group id).
        fn unk_i32(&mut self) -> V {
            let n = self.unknowns;
            self.unknowns += 1;
            let comp = self.m.i32(n % 3);
            let (name, code) = if n < 3 {
                ("threadId.i32", 93)
            } else {
                ("groupId.i32", 94)
            };
            let (b, i32t) = (self.b, self.i32t);
            self.op(b, name, Attr::ReadNone, i32t, code, &[comp])
        }

        /// An `f32` the analyses know nothing about: any bits (NaN, ±Inf, ±0, denormals).
        fn unk_f32(&mut self) -> V {
            let x = self.unk_i32();
            self.m.cast(self.b, Cast::Bitcast, x, self.f32t)
        }

        fn k(&mut self, x: f32) -> V {
            self.m.f32(x.to_bits())
        }

        fn unary(&mut self, code: u32, x: V) -> V {
            let (b, f32t) = (self.b, self.f32t);
            self.op(b, "unary.f32", Attr::ReadNone, f32t, code, &[x])
        }

        fn binary(&mut self, code: u32, x: V, y: V) -> V {
            let (b, f32t) = (self.b, self.f32t);
            self.op(b, "binary.f32", Attr::ReadNone, f32t, code, &[x, y])
        }

        /// `min(max(x, lo), hi)`.
        fn clamp(&mut self, x: V, lo: f32, hi: f32) -> V {
            let (lo, hi) = (self.k(lo), self.k(hi));
            let l = self.binary(35, x, lo);
            self.binary(36, l, hi)
        }

        /// Lane `lane` of a `sampleCmpLevelZero`, whose lanes the analyses do not trust.
        fn sample_cmp(&mut self, lane: u32) -> V {
            let (f32t, i32t) = (self.f32t, self.i32t);
            let ret = self
                .m
                .named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
            let x = self.unk_f32();
            let b = self.b;
            let r = self.op(b, "sampleCmpLevelZero.f32", Attr::ReadOnly, ret, 65, &[x]);
            self.m.extract(b, r, lane)
        }

        /// The lowering's `legacy_mul` (`emit::lower`): `0 × anything = +0`.
        fn legacy_mul_in(&mut self, b: usize, x: V, y: V) -> V {
            let m = self.m.bin(b, Bin::Mul, x, y);
            let zero = self.k(0.0);
            let xz = self.m.cmp(b, pred::OEQ, x, zero);
            let yz = self.m.cmp(b, pred::OEQ, y, zero);
            let z = self.m.bin(b, Bin::Or, xz, yz);
            self.m.select(b, z, zero, m)
        }

        fn legacy_mul(&mut self, x: V, y: V) -> V {
            self.legacy_mul_in(self.b, x, y)
        }

        fn keep_in(&mut self, b: usize, v: V) {
            let v = if self.m.type_of(v) == self.f32t {
                self.m.cast(b, Cast::Bitcast, v, self.i32t)
            } else if self.m.type_of(v) != self.i32t {
                self.m.cast(b, Cast::ZExt, v, self.i32t)
            } else {
                v
            };
            let z = self.m.i32(0);
            let void = self.m.void();
            self.op(b, "bufferStore.i32", Attr::NoUnwind, void, 69, &[z, v]);
        }

        fn keep(&mut self, v: V) {
            self.keep_in(self.b, v);
        }

        /// Ends the entry block, optimises, and checks the module still writes.
        fn finish(&mut self) {
            self.m.terminate(self.b, Term::Ret);
            self.m.optimise(ALL);
            self.m.write();
        }

        /// How many `legacy_mul` selects (float, true value +0.0), `fcmp oeq`s and float
        /// multiplies block `b` has.
        fn shape(&self, b: usize) -> (usize, usize, usize) {
            let (mut sel, mut oeq, mut mul) = (0, 0, 0);
            for &i in &self.m.blocks[b].body {
                let inst = &self.m.insts[i as usize];
                let float = self.m.types[inst.ty.0 as usize] == TypeDef::Float;
                match inst.op {
                    Op::Select(_, t, _)
                        if float && self.m.float_k(t).is_some_and(|k| k.to_bits() == 0) =>
                    {
                        sel += 1
                    }
                    Op::Cmp(pred::OEQ, ..) => oeq += 1,
                    Op::Bin(Bin::Mul, ..) if float => mul += 1,
                    _ => {}
                }
            }
            (sel, oeq, mul)
        }

        /// The operand `fcmp oeq x, 0.0` in block `b` tests, if there is exactly one.
        fn tested(&self, b: usize) -> Option<V> {
            let mut it =
                self.m.blocks[b]
                    .body
                    .iter()
                    .filter_map(|&i| match self.m.insts[i as usize].op {
                        Op::Cmp(pred::OEQ, x, _) => Some(x),
                        _ => None,
                    });
            let x = it.next()?;
            it.next().is_none().then_some(x)
        }
    }

    #[test]
    fn finite_analyses_bound_values() {
        let mut k = fkit();
        let (b, f32t) = (k.b, k.f32t);
        let (f0, fm0, f1, f1_5, fn2) = (k.k(0.0), k.k(-0.0), k.k(1.0), k.k(1.5), k.k(-2.0));
        let f_sub = k.m.f32(1); // the least denormal
        let (f_huge, feps, f10) = (k.k(1.0e20), k.k(1e-6), k.k(10.0));
        let (f_inf, f_nan) = (k.k(f32::INFINITY), k.k(f32::NAN));
        let f_unk = k.unk_f32();
        let x = k.unk_i32();
        let y = k.unk_i32();
        let zero_i = k.m.i32(0);
        let cond = k.m.cmp(b, pred::NE, x, zero_i);

        // Non-zero, normal and finite.
        let nz_sel_ok = k.m.select(b, cond, f1_5, fn2);
        let nz_sel_bad = k.m.select(b, cond, f1_5, f0);
        let nz_neg = k.m.bin(b, Bin::Sub, f0, f1_5);
        let nz_fabs = k.unary(6, fn2);
        let nz_fabs_zero = k.unary(6, f0);
        assert!(k.m.is_provably_nonzero_finite_f32(f1_5));
        assert!(!k.m.is_provably_nonzero_finite_f32(f0));
        assert!(
            !k.m.is_provably_nonzero_finite_f32(f_sub),
            "a denormal flushes to zero"
        );
        assert!(!k.m.is_provably_nonzero_finite_f32(f_inf));
        assert!(!k.m.is_provably_nonzero_finite_f32(f_nan));
        assert!(k.m.is_provably_nonzero_finite_f32(nz_sel_ok));
        assert!(!k.m.is_provably_nonzero_finite_f32(nz_sel_bad));
        assert!(k.m.is_provably_nonzero_finite_f32(nz_neg));
        assert!(k.m.is_provably_nonzero_finite_f32(nz_fabs));
        assert!(!k.m.is_provably_nonzero_finite_f32(nz_fabs_zero));

        // Finite.
        let f_ui = k.m.cast(b, Cast::UiToFp, x, f32t);
        let f_si = k.m.cast(b, Cast::SiToFp, x, f32t);
        let f_sat = k.unary(7, f_unk);
        let f_sin_ok = k.unary(13, f_sat);
        let f_sin_bad = k.unary(13, f_unk);
        let f_add = k.m.bin(b, Bin::Add, f_sat, f1_5);
        let f_mul_ok = k.m.bin(b, Bin::Mul, f_sat, fn2);
        let f_mul_ovf = k.m.bin(b, Bin::Mul, f_huge, f_huge);
        let f_mad_ok = k.op(
            b,
            "tertiary.f32",
            Attr::ReadNone,
            f32t,
            46,
            &[f_sat, fn2, f1_5],
        );
        let f_clamp = k.clamp(f_unk, 0.0, 1.0);
        let f_clamp_pos = k.clamp(f_unk, 1e-6, 1.0);
        let f_fmax_eps = k.binary(35, f_unk, feps);
        let f_fmax_zero = k.binary(35, f_unk, f0);
        let f_rsqrt_ok = k.unary(25, f_fmax_eps);
        let f_rsqrt_bad = k.unary(25, f_fmax_zero);
        let f_div_ok = k.m.bin(b, Bin::SDiv, f_sat, f_clamp_pos);
        let f_div_unbounded = k.m.bin(b, Bin::SDiv, f_sat, f_fmax_eps);
        let f_sqrt_ok = k.unary(24, f_clamp_pos);
        let f_sqrt_bad = k.unary(24, f_unk);
        let f_fmin10 = k.binary(36, f_unk, f10);
        let f_exp_ok = k.unary(21, f_fmin10);
        let f_exp_bad = k.unary(21, f_unk);
        let f_log_ok = k.unary(23, f_clamp_pos);
        let f_dot3 = k.op(
            b,
            "dot3.f32",
            Attr::ReadNone,
            f32t,
            55,
            &[f_sat, f_sat, f_sat, f1, f1, f1],
        );
        let f_scmp = k.sample_cmp(1);
        let k255 = k.m.i32(255);
        let u8_v = k.m.bin(b, Bin::And, x, k255);
        let f_ui_tight = k.m.cast(b, Cast::UiToFp, u8_v, f32t);
        let f_one_plus_sat = k.m.bin(b, Bin::Add, f1, f_sat);

        // An acyclic diamond phi and a loop phi.
        let (b_l, b_r, b_j, b_loop) = (
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
        );
        k.m.terminate(b, Term::CondBr(cond, b_l, b_r));
        k.m.terminate(b_l, Term::Br(b_j));
        k.m.terminate(b_r, Term::Br(b_j));
        let phi_acyc = k.m.phi(b_j, f32t);
        k.m.set_phi(phi_acyc, vec![(f_sat, b_l), (f1_5, b_r)]);
        k.m.terminate(b_j, Term::Br(b_loop));
        let phi_cyc = k.m.phi(b_loop, f32t);
        let cyc_next = k.m.bin(b_loop, Bin::Add, phi_cyc, f1);
        k.m.set_phi(phi_cyc, vec![(f0, b_j), (cyc_next, b_loop)]);
        k.m.terminate(b_loop, Term::Ret);

        let fin = |k: &F, v: V| k.m.is_provably_finite_f32(v);
        assert!(fin(&k, f_ui) && fin(&k, f_si));
        assert!(fin(&k, f_sat));
        assert!(fin(&k, f_sin_ok));
        assert!(!fin(&k, f_sin_bad));
        assert!(fin(&k, f_add));
        assert!(fin(&k, f_mul_ok));
        assert!(!fin(&k, f_mul_ovf), "1e20 * 1e20 exceeds the finite bound");
        assert!(fin(&k, f_mad_ok));
        assert!(fin(&k, f_clamp));
        assert!(
            fin(&k, phi_acyc),
            "an acyclic phi of finite values is finite"
        );
        assert!(!fin(&k, phi_cyc), "a loop phi is not trusted");
        assert!(fin(&k, f_rsqrt_ok));
        assert!(!fin(&k, f_rsqrt_bad), "rsqrt(+0) is +Inf");
        assert!(fin(&k, f_div_ok));
        assert!(
            !fin(&k, f_div_unbounded),
            "D3D bounds a division's error only for divisors up to 2^126"
        );
        assert!(fin(&k, f_sqrt_ok));
        assert!(!fin(&k, f_sqrt_bad));
        assert!(fin(&k, f_exp_ok));
        assert!(!fin(&k, f_exp_bad));
        assert!(fin(&k, f_log_ok));
        assert!(fin(&k, f_dot3));
        assert!(!fin(&k, f_scmp), "sampleCmp's lanes are not trusted");
        assert!(!fin(&k, f_inf) && !fin(&k, f_nan) && !fin(&k, f_unk));
        assert_eq!(k.m.max_abs_f32(f_ui_tight), Some(255.0));
        assert_eq!(k.m.max_abs_f32(f_sat), Some(1.0));
        assert_eq!(k.m.max_abs_f32(f_unk), None);
        // The bound as an `f32` is rounded up but never past `f32::MAX` (never +Inf).
        let f_max = k.k(f32::MAX);
        let f_round_max = k.unary(26, f_max);
        assert!(fin(&k, f_round_max));
        assert_eq!(k.m.max_abs_f32(f_round_max), Some(f32::MAX));
        use crate::emit::bitcode::f32_bound;
        assert_eq!(f32_bound(1e39), f32::MAX);
        assert_eq!(f32_bound(f64::from(f32::MAX) * (1.0 + 1e-9)), f32::MAX);
        assert_eq!(f32_bound(255.0), 255.0);
        assert_eq!(f32_bound(0.1), 0.1f32, "0.1f32 is just above 0.1");
        assert_eq!(
            f32_bound(1.0 + 1e-12),
            1.0f32.next_up(),
            "rounded up, not to nearest"
        );
        assert!(k.m.is_provably_nonzero_finite_f32(f_clamp_pos));
        assert!(k.m.is_provably_nonzero_finite_f32(f_one_plus_sat));
        assert!(
            !k.m.is_provably_nonzero_finite_f32(f_fmax_eps),
            "an unbounded fmax(x, eps) can be +Inf"
        );

        // Non-negative (never -0, NaN or a denormal).
        let f_fabs_unk = k.unary(6, f_unk);
        let nn = |k: &F, v: V| k.m.is_provably_nonneg_f32(v);
        assert!(nn(&k, f_ui) && nn(&k, f_ui_tight) && nn(&k, f0) && nn(&k, f1_5));
        assert!(nn(&k, nz_fabs));
        assert!(!nn(&k, fm0), "-0 has the sign bit");
        assert!(!nn(&k, fn2) && !nn(&k, f_si) && !nn(&k, f_nan));
        assert!(
            !nn(&k, f_sub),
            "a denormal is +0 to one instruction and not to another"
        );
        assert!(!nn(&k, f_fabs_unk), "fabs of any bits can be a denormal");
        assert!(!nn(&k, f_sat), "saturate(-0) may be -0");

        let _ = y;
    }

    /// A lower bound in the denormal range is not one where denormals flush: `fmax(x, d)` with
    /// `d` a denormal is +0 for a negative `x`, and stays +0 scaled.
    #[test]
    fn finite_lower_bounds_ignore_denormals() {
        let mut k = fkit();
        let x = k.unk_f32();
        let c = k.clamp(x, f32::from_bits(0x0000_1000), 1.0);
        let big = k.k(1e20);
        let scaled = k.m.bin(k.b, Bin::Mul, c, big);
        assert!(k.m.is_provably_finite_f32(scaled));
        assert!(!k.m.is_provably_nonzero_finite_f32(scaled));
        let zero = k.k(0.0);
        let t = k.m.cmp(k.b, pred::OEQ, scaled, zero);
        k.keep(t);
        k.finish();
        assert_eq!(
            k.shape(k.b).1,
            1,
            "fcmp oeq on a value that can flush to zero stays"
        );
    }

    #[test]
    fn finite_fcmp_oeq_zero_folds_for_nonzero_normal_values() {
        let mut k = fkit();
        let x = k.unk_f32();
        let c = k.clamp(x, 1e-6, 1.0);
        let zero = k.k(0.0);
        let mzero = k.k(-0.0);
        let t1 = k.m.cmp(k.b, pred::OEQ, c, zero);
        let t2 = k.m.cmp(k.b, pred::OEQ, mzero, c);
        k.keep(t1);
        k.keep(t2);
        k.finish();
        assert_eq!(k.shape(k.b).1, 0, "clamp(x, 1e-6, 1) is never ±0");
    }

    #[test]
    fn rsqrt_of_finite_or_nan_and_bounded_rcp_never_oeq_zero() {
        // Every finite/NaN input to Rsqrt (`0.0`, `-0.0`, `-1.0`, `NaN`, `f32::MAX`,
        // and dynamic finite `UiToFp`) yields `±Inf`, `NaN`, or `>= 5.42e-20`, so
        // `fcmp oeq(Rsqrt(y), ±0.0)` folds to `false`.
        let mut k = fkit();
        let zero = k.k(0.0);
        let mzero = k.k(-0.0);
        let neg1 = k.k(-1.0);
        let nan = k.k(f32::NAN);
        let fmax = k.k(f32::MAX);
        let dyn_int = k.unk_i32();
        let dyn_fin = k.m.cast(k.b, Cast::UiToFp, dyn_int, k.f32t);
        for y in [zero, mzero, neg1, nan, fmax, dyn_fin] {
            let rsq = k.unary(25, y);
            let t1 = k.m.cmp(k.b, pred::OEQ, rsq, zero);
            let t2 = k.m.cmp(k.b, pred::OEQ, mzero, rsq);
            k.keep(t1);
            k.keep(t2);
        }
        // Bounded Rcp (`1.0 / y` with `|y| <= 2^126`) also folds `fcmp oeq` to `false`.
        let one = k.k(1.0);
        let max_div = k.k(super::super::DIV_MAX_DIVISOR as f32);
        for y in [zero, mzero, neg1, nan, max_div, dyn_fin] {
            let rcp = k.m.bin(k.b, Bin::SDiv, one, y);
            let t = k.m.cmp(k.b, pred::OEQ, rcp, zero);
            k.keep(t);
        }
        k.finish();
        assert_eq!(
            k.shape(k.b).1,
            0,
            "all Rsqrt(finite/NaN) and bounded Rcp fcmp oeq 0.0 folded to false"
        );

        // Negative cases: `Rsqrt(+Inf) == +0.0`, `Rsqrt(unk)` may be `+0.0`,
        // and `1.0 / f32::MAX` (`> 2^126`) or `1.0 / unk` may flush to `+0.0` — NONE may fold!
        let mut k = fkit();
        let zero = k.k(0.0);
        let one = k.k(1.0);
        let pinf = k.k(f32::INFINITY);
        let fmax = k.k(f32::MAX);
        let unk = k.unk_f32();
        let rsq_inf = k.unary(25, pinf);
        let rsq_unk = k.unary(25, unk);
        let rcp_huge = k.m.bin(k.b, Bin::SDiv, one, fmax);
        let rcp_unk = k.m.bin(k.b, Bin::SDiv, one, unk);
        for v in [rsq_inf, rsq_unk, rcp_huge, rcp_unk] {
            let t = k.m.cmp(k.b, pred::OEQ, v, zero);
            k.keep(t);
        }
        k.finish();
        assert_eq!(
            k.shape(k.b).1,
            4,
            "Rsqrt(+Inf/unk) and Rcp(>2^126/unk) must keep fcmp oeq"
        );
    }

    #[test]
    fn finite_fcmp_oeq_zero_stays_for_untrusted_values() {
        // `1 + sampleCmp`: sampleCmp's lanes are not trusted to lie in [0, 1].
        let mut k = fkit();
        let s = k.sample_cmp(1);
        let one = k.k(1.0);
        let v = k.m.bin(k.b, Bin::Add, one, s);
        let zero = k.k(0.0);
        let t = k.m.cmp(k.b, pred::OEQ, v, zero);
        k.keep(t);
        k.finish();
        assert_eq!(k.shape(k.b).1, 1);

        // A loop phi that halves toward zero.
        let mut k = fkit();
        let entry = k.b;
        let (lp, exit) = (k.m.new_block(), k.m.new_block());
        k.m.terminate(entry, Term::Br(lp));
        let f32t = k.f32t;
        let phi = k.m.phi(lp, f32t);
        let half = k.k(0.5);
        let next = k.m.bin(lp, Bin::Mul, phi, half);
        let one = k.k(1.0);
        k.m.set_phi(phi, vec![(one, entry), (next, lp)]);
        let tiny = k.k(1e-3);
        let more = k.m.cmp(lp, pred::OGT, next, tiny);
        k.m.terminate(lp, Term::CondBr(more, lp, exit));
        let zero = k.k(0.0);
        let t = k.m.cmp(exit, pred::OEQ, phi, zero);
        k.keep_in(exit, t);
        k.m.terminate(exit, Term::Ret);
        k.m.optimise(ALL);
        k.m.write();
        assert_eq!(k.shape(exit).1, 1, "a loop phi is not trusted");
    }

    #[test]
    fn finite_legacy_mul_folds_exact_cases() {
        // Half form (one factor's test folded away): `select(z == 0, +0, z * y)` with `z`
        // never ±0 or a denormal is the product.
        let mut k = fkit();
        let x = k.unk_f32();
        let y = k.unk_f32();
        let nz = k.clamp(x, 1e-6, 1.0);
        let m = k.m.bin(k.b, Bin::Mul, nz, y);
        let zero = k.k(0.0);
        let z = k.m.cmp(k.b, pred::OEQ, nz, zero);
        let r = k.m.select(k.b, z, zero, m);
        k.keep(r);
        k.finish();
        assert_eq!(k.shape(k.b), (0, 0, 1), "half form, non-zero factor");

        // Full form, both factors never ±0 or denormal.
        let mut k = fkit();
        let (x, y) = (k.unk_f32(), k.unk_f32());
        let a = k.clamp(x, 1e-6, 1.0);
        let pos = k.clamp(y, 0.5, 4.0);
        let zero = k.k(0.0);
        let bb = k.m.bin(k.b, Bin::Sub, zero, pos);
        let r = k.legacy_mul(a, bb);
        k.keep(r);
        k.finish();
        assert_eq!(k.shape(k.b), (0, 0, 1), "full form, both non-zero");

        // Full form, one factor non-zero: only the other's test is left.
        let mut k = fkit();
        let (x, y) = (k.unk_f32(), k.unk_f32());
        let a = k.clamp(x, 1e-6, 1.0);
        let r = k.legacy_mul(a, y);
        k.keep(r);
        k.finish();
        assert_eq!(k.shape(k.b), (1, 1, 1), "full form, one non-zero factor");
        assert_eq!(k.tested(k.b), Some(y));

        // NaN times a non-zero factor: neither is == 0, so the product (NaN) either way.
        let mut k = fkit();
        let x = k.unk_f32();
        let a = k.clamp(x, 1e-6, 1.0);
        let nan = k.k(f32::NAN);
        let r = k.legacy_mul(nan, a);
        k.keep(r);
        k.finish();
        assert_eq!(k.shape(k.b), (0, 0, 1), "NaN × non-zero");

        // Both finite and non-negative (never -0 or a denormal): a zero factor gives +0 × y = +0.
        let mut k = fkit();
        let (x, y) = (k.unk_i32(), k.unk_i32());
        let mask = k.m.i32(255);
        let xm = k.m.bin(k.b, Bin::And, x, mask);
        let a = k.m.cast(k.b, Cast::UiToFp, xm, k.f32t);
        let bb = k.m.cast(k.b, Cast::UiToFp, y, k.f32t);
        let r = k.legacy_mul(a, bb);
        k.keep(r);
        k.finish();
        assert_eq!(k.shape(k.b), (0, 0, 1), "non-negative finite factors");
    }

    /// `bitcast(select(c, i32 K1, i32 K2))` with `c` unknown: the float a console program's
    /// choice of two literals (`s_cselect_b32`, `v_cndmask_b32`) becomes.
    fn literal_choice(k: &mut F, x: u32, y: u32) -> V {
        let u = k.unk_i32();
        let zero = k.m.i32(0);
        let c = k.m.cmp(k.b, pred::EQ, u, zero);
        let (kx, ky) = (k.m.i32(x), k.m.i32(y));
        let s = k.m.select(k.b, c, kx, ky);
        k.m.cast(k.b, Cast::Bitcast, s, k.f32t)
    }

    /// With `exact_facts` the f32 facts see each constant of a choice of `i32` literals, by
    /// the rule for a lone constant; without it, nothing (as before). Negative cases: a
    /// choice with a zero, a denormal, a NaN, -0 or an infinity among its constants, or a
    /// value that is not a constant.
    #[test]
    fn facts_see_each_constant_of_a_choice_of_literals_with_exact_facts() {
        let b = |x: f32| x.to_bits();
        for on in [false, true] {
            let mut k = fkit();
            k.m.set_exact_facts(on);
            let unit = literal_choice(&mut k, b(1.0), b(0.0));
            let signs = literal_choice(&mut k, b(-1.0), b(1.0));
            let halves = literal_choice(&mut k, b(0.5), b(2.0));
            let with_denormal = literal_choice(&mut k, b(1.0), 1);
            let with_nan = literal_choice(&mut k, b(1.0), 0x7FC0_0000);
            let with_minus_zero = literal_choice(&mut k, 0x8000_0000, b(1.0));
            let with_inf = literal_choice(&mut k, b(1.0), b(f32::INFINITY));
            let u = k.unk_i32();
            let zero = k.m.i32(0);
            let c = k.m.cmp(k.b, pred::EQ, u, zero);
            let one = k.m.i32(b(1.0));
            let s = k.m.select(k.b, c, one, u);
            let with_unknown = k.m.cast(k.b, Cast::Bitcast, s, k.f32t);

            let m = &k.m;
            assert_eq!(m.is_provably_nonneg_f32(unit), on, "{{1, 0}} non-negative");
            assert_eq!(m.is_provably_finite_f32(unit), on, "{{1, 0}} finite");
            assert_eq!(m.max_abs_f32(unit), on.then_some(1.0), "{{1, 0}} at most 1");
            assert!(!m.is_provably_nonzero_finite_f32(unit), "{{1, 0}} has a zero");

            assert_eq!(m.is_provably_nonzero_finite_f32(signs), on, "{{-1, 1}} never ±0");
            assert!(!m.is_provably_nonneg_f32(signs), "{{-1, 1}} has a negative");
            assert_eq!(m.max_abs_f32(signs), on.then_some(1.0));

            assert_eq!(m.is_provably_nonzero_finite_f32(halves), on);
            assert_eq!(m.is_provably_nonneg_f32(halves), on);
            assert_eq!(m.max_abs_f32(halves), on.then_some(2.0));

            assert!(!m.is_provably_nonzero_finite_f32(with_denormal), "a denormal can flush");
            assert!(!m.is_provably_nonneg_f32(with_denormal), "a denormal can flush");
            assert_eq!(m.is_provably_finite_f32(with_denormal), on, "a denormal is finite");

            assert!(!m.is_provably_finite_f32(with_nan) && !m.is_provably_nonneg_f32(with_nan));
            assert!(!m.is_provably_nonzero_finite_f32(with_nan));

            assert!(!m.is_provably_nonneg_f32(with_minus_zero), "-0 has the sign bit");
            assert!(!m.is_provably_nonzero_finite_f32(with_minus_zero));
            assert_eq!(m.is_provably_finite_f32(with_minus_zero), on);

            assert!(!m.is_provably_finite_f32(with_inf) && !m.is_provably_nonzero_finite_f32(with_inf));
            assert_eq!(m.is_provably_nonneg_f32(with_inf), on, "+Inf is non-negative, as alone");

            assert!(!m.is_provably_finite_f32(with_unknown));
            assert!(!m.is_provably_nonneg_f32(with_unknown));
            assert!(!m.is_provably_nonzero_finite_f32(with_unknown));
        }
    }

    /// A phi of `i32` literals (a loop's constant start, two paths' constants): each constant,
    /// with `exact_facts`; a phi with `undef`, or of more than `MAX_K_CHOICES`, is unknown.
    #[test]
    fn facts_see_each_constant_of_a_phi_of_literals_with_exact_facts() {
        for on in [false, true] {
            let mut k = fkit();
            k.m.set_exact_facts(on);
            let entry = k.b;
            let (l, r, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
            let u = k.unk_i32();
            let zero = k.m.i32(0);
            let c = k.m.cmp(entry, pred::EQ, u, zero);
            k.m.terminate(entry, Term::CondBr(c, l, r));
            k.m.terminate(l, Term::Br(join));
            k.m.terminate(r, Term::Br(join));
            let i32t = k.i32t;
            let phi_of = |k: &mut F, xs: &[u32]| {
                let p = k.m.phi(join, i32t);
                let inc = xs.iter().enumerate().map(|(n, &x)| (k.m.i32(x), if n % 2 == 0 { l } else { r })).collect();
                k.m.set_phi(p, inc);
                k.m.cast(join, Cast::Bitcast, p, k.f32t)
            };
            let two = phi_of(&mut k, &[2.0f32.to_bits(), 0.25f32.to_bits()]);
            let many = phi_of(&mut k, &[2.0f32.to_bits(); 9]);
            let p = k.m.phi(join, i32t);
            let one = k.m.i32(1.0f32.to_bits());
            let undef = k.m.undef(i32t);
            k.m.set_phi(p, vec![(one, l), (undef, r)]);
            let with_undef = k.m.cast(join, Cast::Bitcast, p, k.f32t);

            let m = &k.m;
            assert_eq!(m.is_provably_nonzero_finite_f32(two), on);
            assert_eq!(m.is_provably_nonneg_f32(two), on);
            assert_eq!(m.max_abs_f32(two), on.then_some(2.0));
            assert!(!m.is_provably_finite_f32(many), "more than MAX_K_CHOICES");
            assert!(!m.is_provably_finite_f32(with_undef), "undef is any bits");
            assert!(!m.is_provably_nonneg_f32(with_undef));
        }
    }

    /// What the facts are for: `legacy_mul`'s zero tests of a factor that is a choice of
    /// literals fold as they do for a lone literal, with `exact_facts` only. `{0.5, 2}` is
    /// never ±0 (its test goes); `{1, 0}` times a non-negative finite value can drop both.
    #[test]
    fn legacy_mul_guards_of_a_choice_of_literals_fold_with_exact_facts() {
        for on in [false, true] {
            let mut k = fkit();
            k.m.set_exact_facts(on);
            let halves = literal_choice(&mut k, 0.5f32.to_bits(), 2.0f32.to_bits());
            let y = k.unk_f32();
            let r = k.legacy_mul(halves, y);
            k.keep(r);
            k.finish();
            let want = if on { (1, 1, 1) } else { (1, 2, 1) };
            assert_eq!(k.shape(k.b), want, "{{0.5, 2}} × y, exact_facts {on}");
            if on {
                assert_eq!(k.tested(k.b), Some(y), "only y's test is left");
            }

            let mut k = fkit();
            k.m.set_exact_facts(on);
            let unit = literal_choice(&mut k, 1.0f32.to_bits(), 0);
            let x = k.unk_i32();
            let mask = k.m.i32(255);
            let xm = k.m.bin(k.b, Bin::And, x, mask);
            let a = k.m.cast(k.b, Cast::UiToFp, xm, k.f32t);
            let r = k.legacy_mul(unit, a);
            k.keep(r);
            k.finish();
            let want = if on { (0, 0, 1) } else { (1, 2, 1) };
            assert_eq!(k.shape(k.b), want, "{{1, 0}} × uitofp, exact_facts {on}");
        }
    }

    #[test]
    fn finite_legacy_mul_keeps_guard_when_not_exact() {
        let cases: [(&str, fn(&mut F) -> (V, V)); 6] = [
            // ±0 × negative: legacy +0, product -0 (the sign of zero).
            ("+0 x negative", |k| {
                let (x, y) = (k.unk_i32(), k.unk_i32());
                let a = k.m.cast(k.b, Cast::UiToFp, x, k.f32t);
                let b = k.m.cast(k.b, Cast::SiToFp, y, k.f32t);
                (a, b)
            }),
            // Finite but possibly ±0 and negative, both sides.
            ("finite x finite", |k| {
                let (x, y) = (k.unk_f32(), k.unk_f32());
                (k.clamp(x, -1.0, 1.0), k.clamp(y, -1.0, 1.0))
            }),
            // fabs of any bits: +Inf, NaN or a denormal.
            ("fabs x unsigned", |k| {
                let (x, y) = (k.unk_f32(), k.unk_i32());
                let a = k.unary(6, x);
                let b = k.m.cast(k.b, Cast::UiToFp, y, k.f32t);
                (a, b)
            }),
            // +Inf × a factor that can be +0: legacy +0, product NaN.
            ("inf x unsigned", |k| {
                let y = k.unk_i32();
                let b = k.m.cast(k.b, Cast::UiToFp, y, k.f32t);
                (k.k(f32::INFINITY), b)
            }),
            // sampleCmp's lanes are not trusted to lie in [0, 1].
            ("1 + sampleCmp", |k| {
                let s = k.sample_cmp(2);
                let one = k.k(1.0);
                let a = k.m.bin(k.b, Bin::Add, one, s);
                let y = k.unk_f32();
                (a, y)
            }),
            // A factor that can be a denormal: zero to a flushing compare, not to a multiply
            // that keeps it. Not a bare denormal constant: the constant-compare fold in
            // `simplify` (`fcmp` of two float constants) folds `denormal == 0` to false
            // with a compare that keeps denormals, which is not exact where the compare
            // flushes. That fold predates this one and is left to its own change.
            ("denormal x unsigned", |k| {
                let (x, y) = (k.unk_i32(), k.unk_i32());
                let zero = k.m.i32(0);
                let pick = k.m.cmp(k.b, pred::NE, x, zero);
                let (d, one) = (k.m.f32(0x0000_0010), k.k(1.0));
                let a = k.m.select(k.b, pick, d, one);
                let b = k.m.cast(k.b, Cast::UiToFp, y, k.f32t);
                (a, b)
            }),
        ];
        for (name, make) in cases {
            let mut k = fkit();
            let (a, b) = make(&mut k);
            let r = k.legacy_mul(a, b);
            k.keep(r);
            k.finish();
            let (sel, oeq, mul) = k.shape(k.b);
            assert_eq!((sel, mul), (1, 1), "{name}: the guard must stay");
            // A constant factor's test is folded by the constant-compare fold (here only
            // +Inf, which no denormal mode makes zero); every other test must stay.
            let consts = [a, b].iter().filter(|v| matches!(v, V::Const(_))).count();
            assert!(
                [a, b]
                    .iter()
                    .all(|&v| k.m.float_k(v).is_none_or(|c| !c.is_subnormal())),
                "{name}: a denormal constant would lean on the constant-compare fold"
            );
            assert_eq!(oeq, 2 - consts, "{name}: both tests must stay");
        }
    }

    /// The scalar meaning of the folds, checked over special values in every denormal mode:
    /// a compare and a multiply each flushing denormals or not (DXIL's default `fp32` mode
    /// lets the implementation choose).
    #[test]
    fn finite_folds_are_bit_exact_over_special_values() {
        #[derive(Clone, Copy, Debug)]
        struct Mode {
            cmp_ftz: bool,
            mul_ftz: bool,
        }
        fn flush(x: f32) -> f32 {
            if x.is_subnormal() {
                0.0f32.copysign(x)
            } else {
                x
            }
        }
        fn is_zero(m: Mode, x: f32) -> bool {
            (if m.cmp_ftz { flush(x) } else { x }) == 0.0
        }
        fn fmul(m: Mode, a: f32, b: f32) -> f32 {
            if m.mul_ftz {
                flush(flush(a) * flush(b))
            } else {
                a * b
            }
        }
        /// `select(a == 0 || b == 0, +0, a * b)`, as the lowering emits it.
        fn legacy(m: Mode, a: f32, b: f32) -> f32 {
            if is_zero(m, a) || is_zero(m, b) {
                0.0
            } else {
                fmul(m, a, b)
            }
        }
        /// `select(z == 0, +0, a * b)`.
        fn half(m: Mode, z: f32, a: f32, b: f32) -> f32 {
            if is_zero(m, z) { 0.0 } else { fmul(m, a, b) }
        }
        let same = |x: f32, y: f32| x.to_bits() == y.to_bits();

        let values: Vec<f32> = [
            0x0000_0000u32,
            0x8000_0000, // ±0
            0x0000_0001,
            0x8000_0001,
            0x007f_ffff,
            0x807f_ffff, // ±denormals
            0x0080_0000,
            0x8080_0000, // ±least normal
            0x3f80_0000,
            0xbf80_0000,
            0x3fc0_0000,
            0xc000_0000, // ±1, 1.5, -2
            0x358637bd,
            0x437f_0000,
            0x60ad_78ec,
            0xe0ad_78ec, // 1e-6, 255, ±1e20
            0x7f7f_ffff,
            0xff7f_ffff, // ±max
            0x7f80_0000,
            0xff80_0000, // ±Inf
            0x7fc0_0000,
            0x7fc0_1234,
            0xffc0_0001,
            0x7f80_0001, // NaNs
        ]
        .iter()
        .map(|&b| f32::from_bits(b))
        .collect();
        let modes = [(false, false), (true, true), (true, false), (false, true)]
            .map(|(cmp_ftz, mul_ftz)| Mode { cmp_ftz, mul_ftz });

        // What the analyses claim of a constant is what the scalar rules below assume.
        let mut m = Module::default();
        let nzf = |x: f32| x.is_normal();
        let nonneg = |x: f32| !x.is_nan() && x.is_sign_positive() && !x.is_subnormal();
        for &x in &values {
            let v = m.f32(x.to_bits());
            assert_eq!(m.is_provably_nonzero_finite_f32(v), nzf(x), "{x:e}");
            assert_eq!(m.is_provably_finite_f32(v), x.is_finite(), "{x:e}");
            assert_eq!(m.is_provably_nonneg_f32(v), nonneg(x), "{x:e}");
        }
        let nnf = |x: f32| nonneg(x) && x.is_finite();

        let (mut checked, mut sign_of_zero, mut host_fast, mut loose_nonneg) =
            (0, false, false, false);
        for &mode in &modes {
            for &a in &values {
                // `fcmp oeq a, 0` is false.
                if nzf(a) {
                    assert!(!is_zero(mode, a), "{mode:?} {a:e}");
                }
                for &b in &values {
                    let (l, p) = (legacy(mode, a, b), fmul(mode, a, b));
                    // Both never ±0 or denormal, or both finite and non-negative: the product.
                    if (nzf(a) && nzf(b)) || (nnf(a) && nnf(b)) {
                        assert!(same(l, p), "{mode:?} {a:e} × {b:e}: {l:e} vs {p:e}");
                        assert!(same(half(mode, a, a, b), p), "{mode:?} half {a:e} × {b:e}");
                        checked += 1;
                    }
                    // `a` never ±0 or denormal: only `b`'s test is needed.
                    if nzf(a) {
                        assert!(same(l, half(mode, b, a, b)), "{mode:?} {a:e} × {b:e}");
                        assert!(same(half(mode, a, a, b), p), "{mode:?} half {a:e} × {b:e}");
                        checked += 1;
                    }
                    // Not folded: the counter-examples exist.
                    if !same(l, p) {
                        sign_of_zero |=
                            a == 0.0 && a.is_sign_positive() && b < 0.0 && !mode.cmp_ftz;
                        host_fast |= a.is_finite() && b.is_finite();
                        let loose = |x: f32| !x.is_nan() && x.is_sign_positive() && x.is_finite();
                        loose_nonneg |= loose(a) && loose(b);
                    }
                }
            }
        }
        assert!(checked > 100);
        assert!(sign_of_zero, "+0 × negative is -0, legacy_mul gives +0");
        assert!(host_fast, "finite × finite is not exact");
        assert!(
            loose_nonneg,
            "a denormal factor is not exact when only the compare flushes"
        );
    }

    #[test]
    fn interblock_branch_dominance_eliminates_legacy_mul_guards() {
        // Dominating `x > 0.0` (and `y >= 1e-4`) eliminates `x == 0.0` and `y == 0.0`
        // inside the taken branch (including hoisted `fcmp oeq`s defined before the branch).
        let mut k = fkit();
        let entry = k.b;
        let then_b = k.m.new_block();
        let else_b = k.m.new_block();
        let (x, y) = (k.unk_f32(), k.unk_f32());
        let (zero, eps) = (k.k(0.0), k.k(1e-4));
        let x_gt0 = k.m.cmp(entry, pred::OGT, x, zero);
        let y_ge_eps = k.m.cmp(entry, pred::OGE, y, eps);
        let both = k.m.bin(entry, Bin::And, x_gt0, y_ge_eps);
        // Hoist `x == 0.0` above the branch to verify cross-block operand folding.
        let x_eq0_hoisted = k.m.cmp(entry, pred::OEQ, x, zero);
        k.m.terminate(entry, Term::CondBr(both, then_b, else_b));

        let m_in_then = k.m.bin(then_b, Bin::Mul, x, y);
        let y_eq0 = k.m.cmp(then_b, pred::OEQ, y, zero);
        let z_or = k.m.bin(then_b, Bin::Or, x_eq0_hoisted, y_eq0);
        let sel = k.m.select(then_b, z_or, zero, m_in_then);
        k.keep_in(then_b, sel);
        k.m.terminate(then_b, Term::Ret);
        k.m.terminate(else_b, Term::Ret);

        k.m.optimise(ALL);
        k.m.write();
        assert_eq!(
            k.shape(then_b),
            (0, 0, 1),
            "branch `x > 0 && y >= 1e-4` drops both guards in taken block"
        );

        // Negative case: `x >= +denorm` does NOT imply `x != 0` under FTZ (`0.0 >= flush(denorm)`).
        let mut k = fkit();
        let entry = k.b;
        let then_b = k.m.new_block();
        let else_b = k.m.new_block();
        let (x, y) = (k.unk_f32(), k.unk_f32());
        let denorm = k.m.f32(0x0000_0010);
        let cond = k.m.cmp(entry, pred::OGE, x, denorm);
        k.m.terminate(entry, Term::CondBr(cond, then_b, else_b));
        let r = k.legacy_mul_in(then_b, x, y);
        k.keep_in(then_b, r);
        k.m.terminate(then_b, Term::Ret);
        k.m.terminate(else_b, Term::Ret);

        k.m.optimise(ALL);
        k.m.write();
        assert_eq!(
            k.shape(then_b),
            (1, 2, 1),
            "`x >= +denorm` must keep both zero guards (denorm flushes to 0 under FTZ)"
        );
    }

    #[test]
    fn never_oeq_zero_fmax_fadd_fmad_exp_sqrt_phi_fold_guards() {
        let mut k = fkit();
        let (b, f32t) = (k.b, k.f32t);
        let (u, v, w) = (k.unk_f32(), k.unk_f32(), k.unk_f32());
        let eps = k.k(1e-5);
        let fmax_eps = k.binary(35, u, eps); // [1e-5, +Inf]
        let fabs_u = k.unary(6, u);
        let fadd_fabs = k.m.bin(b, Bin::Add, fabs_u, eps); // [1e-5, +Inf] U {NaN}
        let fmad_sq = k.op(b, "tertiary.f32", Attr::ReadNone, f32t, 46, &[u, u, eps]);
        let sat_v = k.unary(7, v);
        let neg_half = k.k(-0.5);
        let one = k.k(1.0);
        let lerp_pos = k.op(
            b,
            "tertiary.f32",
            Attr::ReadNone,
            f32t,
            46,
            &[neg_half, sat_v, one],
        ); // [0.5, 1.0]
        let neg125 = k.k(-125.0);
        let exp_arg = k.binary(35, u, neg125); // [-125, +Inf]
        let exp_ok = k.unary(21, exp_arg);
        let sqrt_ok = k.unary(24, fadd_fabs);

        for a in [fmax_eps, fadd_fabs, fmad_sq, lerp_pos, exp_ok, sqrt_ok] {
            let r = k.legacy_mul(a, w);
            k.keep(r);
        }
        // Both factors never-zero: entire select vanishes!
        let r_both = k.legacy_mul(fmax_eps, fmad_sq);
        k.keep(r_both);
        // Same SSA factor `w * w` (e.g. after CSE): entire select vanishes!
        let r_sq = k.legacy_mul(w, w);
        k.keep(r_sq);
        k.finish();

        // 6 single-guard selects (only `w == 0`, CSE-deduplicated to 1 `fcmp`), 2 fully-folded multiplies (8 total muls).
        assert_eq!(k.shape(b), (6, 1, 8));

        // Negative cases: `exp(fmax(u, -126.0))` can dip into subnormal with 3-ULP hardware slack,
        // and `saturate(u) * saturate(v)` must keep both guards (`-0.0` / denormal FTZ mismatch).
        let mut k = fkit();
        let (u, v) = (k.unk_f32(), k.unk_f32());
        let neg126 = k.k(-126.0);
        let exp_arg_bad = k.binary(35, u, neg126);
        let exp_bad = k.unary(21, exp_arg_bad);
        let r1 = k.legacy_mul(exp_bad, v);
        k.keep(r1);
        let sat_u = k.unary(7, u);
        let sat_v = k.unary(7, v);
        let r2 = k.legacy_mul(sat_u, sat_v);
        k.keep(r2);
        k.finish();
        assert_eq!(
            k.shape(k.b),
            (2, 4, 2),
            "exp(>= -126) and saturate * saturate must keep all zero guards"
        );
    }

    #[test]
    fn acyclic_phi_propagates_never_oeq_zero_and_nonneg_while_cycle_stays_guarded() {
        let mut k = fkit();
        let entry = k.b;
        let (l, r, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        let cond_i = k.unk_i32();
        let z_i = k.m.i32(0);
        let cond = k.m.cmp(entry, pred::NE, cond_i, z_i);
        let (u, v) = (k.unk_f32(), k.unk_f32());
        let eps = k.k(1e-4);
        let fmax_u = k.binary(35, u, eps);
        let neg2 = k.k(-2.0);
        k.m.terminate(entry, Term::CondBr(cond, l, r));
        k.m.terminate(l, Term::Br(join));
        k.m.terminate(r, Term::Br(join));

        // Acyclic phi of opposite-sign / unbounded-positive never-zero arms:
        // arm L is `fmax(u, 1e-4)` (`[1e-4, +Inf]`), arm R is `-2.0`.
        let phi_nz = k.m.phi(join, k.f32t);
        k.m.set_phi(phi_nz, vec![(fmax_u, l), (neg2, r)]);
        let prod = k.legacy_mul_in(join, phi_nz, v);
        k.keep_in(join, prod);
        k.m.terminate(join, Term::Ret);
        k.m.optimise(ALL);
        k.m.write();
        assert_eq!(k.shape(join), (1, 1, 1), "phi of never-zero arms drops its guard");
        assert_eq!(k.tested(join), Some(v));
    }
}

#[cfg(test)]
mod retype_tests {
    //! [`Module::retype_float_phis`]. The first seven are ported from neon-agi/tequila
    //! `3b383a4`; the rest check the joins that must be left alone and the bits of a
    //! retyped constant.
    use super::*;

    struct Kit {
        m: Module,
        b: usize,
        reads: V,
        writes: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit {
            m,
            b,
            reads,
            writes,
        }
    }

    fn k_mask(m: &mut Module) -> V {
        m.i8(1)
    }

    fn incoming(m: &Module, phi: V) -> Vec<(V, usize)> {
        let V::Inst(id) = phi else { unreachable!() };
        let Op::Phi(inc) = &m.insts[id as usize].op else {
            panic!("not a phi")
        };
        inc.clone()
    }

    /// Every join's incoming values have the join's type.
    fn joins_typed(m: &Module) {
        for blk in &m.blocks {
            for &p in &blk.phis {
                let ty = m.insts[p as usize].ty;
                for (v, _) in incoming(m, V::Inst(p)) {
                    assert_eq!(m.type_of(v), ty, "phi {p} incoming {v:?}");
                }
            }
        }
    }

    #[test]
    fn retype_float_phis_eliminates_loop_bitcasts_preserves_bits_and_validates() {
        // 1. Unit IR: i32 PHI carrying Bitcast(f32 -> i32), -0.0, denormal, and qNaN retypes to f32.
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, k_nzero, k_denorm, k_nan) = (
            k.m.i32(0),
            k.m.i32(1),
            k.m.i32(0x8000_0000),
            k.m.i32(0x0000_0001),
            k.m.i32(0x7fc0_0001),
        );
        let init_bits = k.m.call(k.b, k.reads, vec![k0, k0]);
        let pick_nan = k.m.cmp(k.b, pred::EQ, init_bits, k0);
        let pick_denorm = k.m.cmp(k.b, pred::EQ, init_bits, k1);
        let br_nan = k.m.new_block();
        let br_other = k.m.new_block();
        let br_denorm = k.m.new_block();
        let br_nzero = k.m.new_block();
        let head = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(pick_nan, br_nan, br_other));
        k.m.terminate(br_other, Term::CondBr(pick_denorm, br_denorm, br_nzero));
        k.m.terminate(br_nan, Term::Br(head));
        k.m.terminate(br_denorm, Term::Br(head));
        k.m.terminate(br_nzero, Term::Br(head));

        let idx = k.m.phi(head, i32t);
        let f_phi = k.m.phi(head, i32t);
        let f_val = k.m.cast(head, Cast::Bitcast, f_phi, f32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let f_next = k.m.bin(head, Bin::Add, f_val, one_f);
        let f_next_i = k.m.cast(head, Cast::Bitcast, f_next, i32t);
        let next_idx = k.m.bin(head, Bin::Add, idx, k1);
        let more = k.m.cmp(head, pred::IULT, next_idx, k1);
        k.m.terminate(head, Term::CondBr(more, head, exit));
        k.m.set_phi(
            idx,
            vec![
                (k0, br_nan),
                (k0, br_denorm),
                (k0, br_nzero),
                (next_idx, head),
            ],
        );
        k.m.set_phi(
            f_phi,
            vec![
                (k_nan, br_nan),
                (k_denorm, br_denorm),
                (k_nzero, br_nzero),
                (f_next_i, head),
            ],
        );

        let f_exit = k.m.cast(exit, Cast::Bitcast, f_phi, f32t);
        let f_exit_scaled = k.m.bin(exit, Bin::Add, f_exit, one_f);
        let f_exit_int = k.m.cast(exit, Cast::FpToSi, f_exit_scaled, i32t);
        let out_mix = k.m.bin(exit, Bin::Add, f_exit_int, idx);
        k.m.call(exit, k.writes, vec![k0, out_mix]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(FOLD | DEAD);
        let V::Inst(idx_id) = idx else { unreachable!() };
        let V::Inst(f_phi_id) = f_phi else {
            unreachable!()
        };
        assert_eq!(
            k.m.insts[idx_id as usize].ty, i32t,
            "integer induction phi stays i32"
        );
        assert_eq!(
            k.m.insts[f_phi_id as usize].ty, f32t,
            "float loop phi must retype to f32"
        );
        let inc = incoming(&k.m, f_phi);
        let has_bits = |bits: u32| {
            inc.iter().any(|&(v, _)| match v {
                V::Const(c) => matches!(k.m.consts[c as usize].1, Const::Float(b) if b == bits),
                _ => false,
            })
        };
        assert!(
            has_bits(0x7fc0_0001),
            "qNaN payload bit pattern must be preserved"
        );
        assert!(
            has_bits(0x0000_0001),
            "denormal bit pattern must be preserved"
        );
        assert!(has_bits(0x8000_0000), "-0.0 bit pattern must be preserved");
        assert!(
            inc.iter().any(|&(v, _)| v == f_next),
            "backedge must take f_next directly"
        );
        joins_typed(&k.m);

        // 2. Real Shader container validated by dxil.dll.
        let mut s = crate::emit::shader::Shader::new(false);
        s.threads = Some([1, 1, 1]);
        s.user_data = 1;
        let ud = s.user_data_handle();
        let (e, si32, sf32) = (s.entry, s.t.i32, s.t.f32);
        let cbuf_ret = s.m.named_struct("dx.types.CBufRet.f32", vec![sf32; 4]);
        let (sk0, sk1, sk4) = (s.m.i32(0), s.m.i32(1), s.m.i32(4));
        let seed_cb = s.op(
            e,
            "cbufferLoadLegacy.f32",
            Attr::ReadOnly,
            cbuf_ret,
            59,
            &[ud, sk0],
        );
        let seed_f = s.m.extract(e, seed_cb, 0);
        let seed_f_i = s.m.cast(e, Cast::Bitcast, seed_f, si32);
        let head_b = s.m.new_block();
        let exit_b = s.m.new_block();
        s.m.terminate(e, Term::Br(head_b));
        let i_phi = s.m.phi(head_b, si32);
        let acc_i_phi = s.m.phi(head_b, si32);
        let acc_f = s.m.cast(head_b, Cast::Bitcast, acc_i_phi, sf32);
        let half_f = s.m.f32(0.5f32.to_bits());
        let acc_next_f = s.m.bin(head_b, Bin::Add, acc_f, half_f);
        let acc_next_i = s.m.cast(head_b, Cast::Bitcast, acc_next_f, si32);
        let i_next = s.m.bin(head_b, Bin::Add, i_phi, sk1);
        let cont = s.m.cmp(head_b, pred::IULT, i_next, sk4);
        s.m.terminate(head_b, Term::CondBr(cont, head_b, exit_b));
        s.m.set_phi(i_phi, vec![(sk0, e), (i_next, head_b)]);
        s.m.set_phi(acc_i_phi, vec![(seed_f_i, e), (acc_next_i, head_b)]);
        let final_f = s.m.cast(exit_b, Cast::Bitcast, acc_i_phi, sf32);
        let uav = s.heap_handle(exit_b, sk0, false, false, (11 | 0x1000, 0));
        let undef_f = s.m.undef(sf32);
        let undef = s.m.undef(si32);
        let mask1 = k_mask(&mut s.m);
        s.op(
            exit_b,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[
                uav, sk0, undef, final_f, undef_f, undef_f, undef_f, mask1, sk4,
            ],
        );
        s.m.terminate(exit_b, Term::Ret);

        let V::Inst(acc_phi_id) = acc_i_phi else {
            unreachable!()
        };
        s.m.optimise(ALL);
        assert_eq!(s.m.insts[acc_phi_id as usize].ty, sf32);
        let mut dxil = s.finish();
        if let Ok(mut v) = crate::emit::validator::Validator::load(
            crate::emit::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut dxil).expect("DXIL validation failed");
        }
    }

    #[test]
    fn retype_float_phis_rejects_signaling_nan_bits() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, k_snan, k_inf) = (
            k.m.i32(0),
            k.m.i32(1),
            k.m.i32(0x7f80_0001),
            k.m.i32(0x7f80_0000),
        );
        let sel_in = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::EQ, sel_in, k0);
        let (br_a, br_b, head, exit) = (
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
        );
        k.m.terminate(k.b, Term::CondBr(cond, br_a, br_b));
        k.m.terminate(br_a, Term::Br(head));
        k.m.terminate(br_b, Term::Br(head));

        let idx = k.m.phi(head, i32t);
        let snan_phi = k.m.phi(head, i32t);
        let inf_phi = k.m.phi(head, i32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let snan_f = k.m.cast(head, Cast::Bitcast, snan_phi, f32t);
        let snan_next = k.m.bin(head, Bin::Add, snan_f, one_f);
        let snan_next_i = k.m.cast(head, Cast::Bitcast, snan_next, i32t);
        let inf_f = k.m.cast(head, Cast::Bitcast, inf_phi, f32t);
        let inf_next = k.m.bin(head, Bin::Add, inf_f, one_f);
        let inf_next_i = k.m.cast(head, Cast::Bitcast, inf_next, i32t);
        let next_idx = k.m.bin(head, Bin::Add, idx, k1);
        let more = k.m.cmp(head, pred::IULT, next_idx, k1);
        k.m.terminate(head, Term::CondBr(more, head, exit));
        k.m.set_phi(idx, vec![(k0, br_a), (k0, br_b), (next_idx, head)]);
        k.m.set_phi(
            snan_phi,
            vec![(k_snan, br_a), (k_inf, br_b), (snan_next_i, head)],
        );
        k.m.set_phi(
            inf_phi,
            vec![(k_inf, br_a), (k_inf, br_b), (inf_next_i, head)],
        );

        let snan_out = k.m.cast(exit, Cast::Bitcast, snan_phi, f32t);
        let inf_out = k.m.cast(exit, Cast::Bitcast, inf_phi, f32t);
        let sum_f = k.m.bin(exit, Bin::Add, snan_out, inf_out);
        let sum_i = k.m.cast(exit, Cast::FpToUi, sum_f, i32t);
        k.m.call(exit, k.writes, vec![k0, sum_i]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(FOLD | DEAD);
        let V::Inst(snan_id) = snan_phi else {
            unreachable!()
        };
        let V::Inst(inf_id) = inf_phi else {
            unreachable!()
        };
        assert_eq!(
            k.m.insts[snan_id as usize].ty, i32t,
            "sNaN incoming phi must remain i32"
        );
        assert_eq!(
            k.m.insts[inf_id as usize].ty, f32t,
            "Inf incoming phi may retype to f32"
        );
        joins_typed(&k.m);
        k.m.write();
    }

    #[test]
    fn retype_float_phis_prunes_candidates_feeding_unretyped_cyclic_i32_phi() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let init_bits = k.m.call(k.b, k.reads, vec![k0, k0]);
        let init_f = k.m.cast(k.b, Cast::Bitcast, init_bits, f32t);
        let init_i = k.m.cast(k.b, Cast::Bitcast, init_f, i32t);

        let loop1 = k.m.new_block();
        let loop2 = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::Br(loop1));

        let idx = k.m.phi(loop1, i32t);
        let p = k.m.phi(loop1, i32t);
        let s = k.m.phi(loop1, i32t);
        let p_f = k.m.cast(loop1, Cast::Bitcast, p, f32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let p_next_f = k.m.bin(loop1, Bin::Add, p_f, one_f);
        let p_next_i = k.m.cast(loop1, Cast::Bitcast, p_next_f, i32t);
        let next_idx = k.m.bin(loop1, Bin::Add, idx, k1);
        let more1 = k.m.cmp(loop1, pred::IULT, next_idx, k1);
        k.m.terminate(loop1, Term::CondBr(more1, loop1, loop2));
        k.m.set_phi(idx, vec![(k0, k.b), (next_idx, loop1)]);
        k.m.set_phi(p, vec![(init_i, k.b), (p_next_i, loop1)]);
        k.m.set_phi(s, vec![(init_i, k.b), (p, loop1)]);

        // Cyclic `i32` consumer PHI `q` never reaches a bitcast user, so it stays `i32`.
        // `p` feeds `q`, and `s` consumes `p`; both must be pruned so no dangling `f32`
        // edge enters `q` and no unresolved `s` input remains.
        let q = k.m.phi(loop2, i32t);
        let more2 = k.m.cmp(loop2, pred::IULT, init_bits, k1);
        k.m.set_phi(q, vec![(p, loop1), (q, loop2)]);
        k.m.terminate(loop2, Term::CondBr(more2, loop2, exit));

        let p_out = k.m.cast(exit, Cast::Bitcast, p, f32t);
        let s_out = k.m.cast(exit, Cast::Bitcast, s, f32t);
        let sum_f = k.m.bin(exit, Bin::Add, p_out, s_out);
        let sum_i = k.m.cast(exit, Cast::FpToSi, sum_f, i32t);
        k.m.call(exit, k.writes, vec![k0, sum_i]);
        k.m.terminate(exit, Term::Ret);

        assert!(!k.m.retype_float_phis());
        for phi_v in [p, s, q] {
            let V::Inst(id) = phi_v else { unreachable!() };
            assert_eq!(k.m.insts[id as usize].ty, i32t, "PHI {id} must stay i32");
        }
        joins_typed(&k.m);
        k.m.write();
    }

    #[test]
    fn retype_float_phis_rejects_negative_and_max_payload_snan() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, one_f) = (k.m.i32(0), k.m.i32(1), k.m.f32(1.0f32.to_bits()));
        let (k_nsnan, k_msnan, k_qnan, k_ninf, k_ndenorm) = (
            k.m.i32(0xff80_0001),
            k.m.i32(0x7fbf_ffff),
            k.m.i32(0xffc0_0001),
            k.m.i32(0xff80_0000),
            k.m.i32(0x8000_0001),
        );
        let sel = k.m.call(k.b, k.reads, vec![k0, k0]);
        let c1 = k.m.cmp(k.b, pred::EQ, sel, k0);
        let b1 = k.m.new_block();
        let b2 = k.m.new_block();
        let head = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(c1, b1, b2));
        k.m.terminate(b1, Term::Br(head));
        k.m.terminate(b2, Term::Br(head));

        let idx = k.m.phi(head, i32t);
        let next_idx = k.m.bin(head, Bin::Add, idx, k1);
        let more = k.m.cmp(head, pred::IULT, next_idx, k1);
        k.m.set_phi(idx, vec![(k0, b1), (k0, b2), (next_idx, head)]);

        let make_loop_phi = |m: &mut Module, init_a: V, init_b: V| {
            let p = m.phi(head, i32t);
            let pf = m.cast(head, Cast::Bitcast, p, f32t);
            let next_f = m.bin(head, Bin::Add, pf, one_f);
            let next_i = m.cast(head, Cast::Bitcast, next_f, i32t);
            m.set_phi(p, vec![(init_a, b1), (init_b, b2), (next_i, head)]);
            (p, m.cast(exit, Cast::Bitcast, p, f32t))
        };

        let (p_nsnan, u_nsnan) = make_loop_phi(&mut k.m, k_nsnan, k_ninf);
        let (p_msnan, u_msnan) = make_loop_phi(&mut k.m, k_msnan, k_ninf);
        let (p_ok, u_ok) = make_loop_phi(&mut k.m, k_qnan, k_ninf);
        let (p_nd, u_nd) = make_loop_phi(&mut k.m, k_ndenorm, k_qnan);
        k.m.terminate(head, Term::CondBr(more, head, exit));

        let s1 = k.m.bin(exit, Bin::Add, u_nsnan, u_msnan);
        let s2 = k.m.bin(exit, Bin::Add, u_ok, u_nd);
        let sum = k.m.bin(exit, Bin::Add, s1, s2);
        let out_i = k.m.cast(exit, Cast::Bitcast, sum, i32t);
        k.m.call(exit, k.writes, vec![k0, out_i]);
        k.m.terminate(exit, Term::Ret);

        assert!(k.m.retype_float_phis());
        let ty_of = |v: V| -> Ty { k.m.type_of(v) };
        assert_eq!(
            ty_of(p_nsnan),
            i32t,
            "negative sNaN 0xff80_0001 must stay i32"
        );
        assert_eq!(
            ty_of(p_msnan),
            i32t,
            "max-payload sNaN 0x7fbf_ffff must stay i32"
        );
        assert_eq!(
            ty_of(p_ok),
            f32t,
            "0xffc0_0001 / 0xff80_0000 must retype to f32"
        );
        assert_eq!(
            ty_of(p_nd),
            f32t,
            "0x8000_0001 / 0xffc0_0001 must retype to f32"
        );

        let float_bits_in_phi = |phi: V| -> Vec<u32> {
            incoming(&k.m, phi)
                .iter()
                .filter_map(|&(v, _)| match v {
                    V::Const(c) => match k.m.consts[c as usize].1 {
                        Const::Float(b) => Some(b),
                        _ => None,
                    },
                    _ => None,
                })
                .collect()
        };
        assert_eq!(float_bits_in_phi(p_ok), vec![0xffc0_0001, 0xff80_0000]);
        assert_eq!(float_bits_in_phi(p_nd), vec![0x8000_0001, 0xffc0_0001]);
        joins_typed(&k.m);
        k.m.write();
    }

    #[test]
    fn retype_float_phis_swapped_header_phis() {
        let mut results: Vec<[bool; 2]> = Vec::new();
        for p_first in [true, false] {
            let mut k = kit();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let (k0, k1) = (k.m.i32(0), k.m.i32(1));
            let ra = k.m.call(k.b, k.reads, vec![k0, k0]);
            let rb = k.m.call(k.b, k.reads, vec![k0, k1]);
            let fa = k.m.cast(k.b, Cast::SiToFp, ra, f32t);
            let fb = k.m.cast(k.b, Cast::SiToFp, rb, f32t);
            let ba = k.m.cast(k.b, Cast::Bitcast, fa, i32t);
            let bb = k.m.cast(k.b, Cast::Bitcast, fb, i32t);
            let l = k.m.new_block();
            let exit = k.m.new_block();
            k.m.terminate(k.b, Term::Br(l));

            let (p, q) = if p_first {
                (k.m.phi(l, i32t), k.m.phi(l, i32t))
            } else {
                let q = k.m.phi(l, i32t);
                let p = k.m.phi(l, i32t);
                (p, q)
            };
            k.m.set_phi(p, vec![(ba, k.b), (q, l)]);
            k.m.set_phi(q, vec![(bb, k.b), (p, l)]);
            let pf = k.m.cast(l, Cast::Bitcast, p, f32t);
            let qf = k.m.cast(l, Cast::Bitcast, q, f32t);
            let cnt = k.m.call(l, k.reads, vec![k1, k0]);
            let cont = k.m.cmp(l, pred::NE, cnt, k0);
            k.m.terminate(l, Term::CondBr(cont, l, exit));
            let sum = k.m.bin(exit, Bin::Add, pf, qf);
            let sum_i = k.m.cast(exit, Cast::Bitcast, sum, i32t);
            k.m.call(exit, k.writes, vec![k0, sum_i]);
            k.m.terminate(exit, Term::Ret);

            assert!(k.m.retype_float_phis());
            for phi in [p, q] {
                assert_eq!(k.m.type_of(phi), f32t);
            }
            joins_typed(&k.m);
            k.m.write();
            results.push([k.m.type_of(p) == f32t, k.m.type_of(q) == f32t]);
        }
        assert_eq!(results[0], [true, true]);
        assert_eq!(results[0], results[1]);
    }

    #[test]
    fn retype_float_phis_duplicate_pred_entries_stay_identical() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k_const, k_undef) = (k.m.i32(0), k.m.i32(0x3f80_0000), k.m.undef(i32t));
        let r = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::NE, r, k0);
        let h = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, h, h));

        let p_const = k.m.phi(h, i32t);
        let p_undef = k.m.phi(h, i32t);
        k.m.set_phi(p_const, vec![(k_const, k.b), (k_const, k.b)]);
        k.m.set_phi(p_undef, vec![(k_undef, k.b), (k_undef, k.b)]);
        let f1 = k.m.cast(h, Cast::Bitcast, p_const, f32t);
        let f2 = k.m.cast(h, Cast::Bitcast, p_undef, f32t);
        let sum = k.m.bin(h, Bin::Add, f1, f2);
        let sum_i = k.m.cast(h, Cast::Bitcast, sum, i32t);
        k.m.call(h, k.writes, vec![k0, sum_i]);
        k.m.terminate(h, Term::Ret);

        assert!(k.m.retype_float_phis());
        for phi in [p_const, p_undef] {
            assert_eq!(k.m.type_of(phi), f32t);
            let inc = incoming(&k.m, phi);
            assert_eq!(inc.len(), 2);
            assert_eq!(
                inc[0], inc[1],
                "duplicate pred entries must stay identical V"
            );
        }
        joins_typed(&k.m);
        k.m.write();
    }

    #[test]
    fn retype_float_phis_idempotent_and_no_f32_type() {
        // 1. i32-only module (no float type registered) returns false cleanly.
        let mut k = kit();
        let i32t = k.m.int(32);
        let k0 = k.m.i32(0);
        let r = k.m.call(k.b, k.reads, vec![k0, k0]);
        let h = k.m.new_block();
        k.m.terminate(k.b, Term::Br(h));
        let p = k.m.phi(h, i32t);
        k.m.set_phi(p, vec![(r, k.b)]);
        k.m.call(h, k.writes, vec![k0, p]);
        k.m.terminate(h, Term::Ret);
        assert!(!k.m.retype_float_phis());
        k.m.write();

        // 2. Second call after retype returns false.
        let mut k2 = kit();
        let (i32t, f32t) = (k2.m.int(32), k2.m.float());
        let (k0, kf) = (k2.m.i32(0), k2.m.f32(1.0f32.to_bits()));
        let r = k2.m.call(k2.b, k2.reads, vec![k0, k0]);
        let rf = k2.m.cast(k2.b, Cast::SiToFp, r, f32t);
        let rbi = k2.m.cast(k2.b, Cast::Bitcast, rf, i32t);
        let br_f = k2.m.cmp(k2.b, pred::NE, r, k0);
        let (b1, b2, j) = (k2.m.new_block(), k2.m.new_block(), k2.m.new_block());
        k2.m.terminate(k2.b, Term::CondBr(br_f, b1, b2));
        k2.m.terminate(b1, Term::Br(j));
        k2.m.terminate(b2, Term::Br(j));
        let phi = k2.m.phi(j, i32t);
        let one_bits = k2.m.i32(0x3f80_0000);
        k2.m.set_phi(phi, vec![(rbi, b1), (one_bits, b2)]);
        let used = k2.m.cast(j, Cast::Bitcast, phi, f32t);
        let sum = k2.m.bin(j, Bin::Add, used, kf);
        let sum_i = k2.m.cast(j, Cast::Bitcast, sum, i32t);
        k2.m.call(j, k2.writes, vec![k0, sum_i]);
        k2.m.terminate(j, Term::Ret);
        assert!(k2.m.retype_float_phis());
        assert!(
            !k2.m.retype_float_phis(),
            "second retype call must return false"
        );
        joins_typed(&k2.m);
        k2.m.write();
    }

    /// A join in block `j` of the float bits of a read (from `b1`) and of `second(b2)` (from
    /// `b2`), and the join read as a float in `j`: `(join, float read, j)`.
    fn diamond(k: &mut Kit, second: impl FnOnce(&mut Kit, usize) -> V) -> (V, V, usize) {
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let k0 = k.m.i32(0);
        let r = k.m.call(k.b, k.reads, vec![k0, k0]);
        let fa = k.m.cast(k.b, Cast::SiToFp, r, f32t);
        let ba = k.m.cast(k.b, Cast::Bitcast, fa, i32t);
        let c = k.m.cmp(k.b, pred::NE, r, k0);
        let (b1, b2, j) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(c, b1, b2));
        k.m.terminate(b1, Term::Br(j));
        let other = second(k, b2);
        k.m.terminate(b2, Term::Br(j));
        let p = k.m.phi(j, i32t);
        k.m.set_phi(p, vec![(ba, b1), (other, b2)]);
        let pf = k.m.cast(j, Cast::Bitcast, p, f32t);
        (p, pf, j)
    }

    /// The float bits of an `i32` read in block `b`.
    fn float_bits_of_read(k: &mut Kit, b: usize) -> V {
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let k1 = k.m.i32(1);
        let r = k.m.call(b, k.reads, vec![k1, k1]);
        let f = k.m.cast(b, Cast::UiToFp, r, f32t);
        k.m.cast(b, Cast::Bitcast, f, i32t)
    }

    /// The bitcasts in the module's blocks.
    fn bitcasts(m: &Module) -> usize {
        m.blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Cast(Cast::Bitcast, _)))
            .count()
    }

    #[test]
    fn retype_float_phis_leaves_a_phi_with_an_integer_use() {
        // An `and`, a shift, an integer compare and a call argument each read the bits as an
        // integer: the join stays `i32` with its incoming values and bitcasts.
        for use_kind in 0..4 {
            let mut k = kit();
            let i32t = k.m.int(32);
            let (p, pf, j) = diamond(&mut k, float_bits_of_read);
            let (k0, k_abs) = (k.m.i32(0), k.m.i32(0x7fff_ffff));
            let int_read = match use_kind {
                0 => k.m.bin(j, Bin::And, p, k_abs),
                1 => k.m.bin(j, Bin::Shl, p, k0),
                2 => {
                    let c = k.m.cmp(j, pred::EQ, p, k0);
                    k.m.select(j, c, k0, k_abs)
                }
                _ => p,
            };
            let fi = k.m.cast(j, Cast::FpToSi, pf, i32t);
            k.m.call(j, k.writes, vec![int_read, fi]);
            k.m.terminate(j, Term::Ret);
            let before = bitcasts(&k.m);
            let inc_before = incoming(&k.m, p);

            assert!(!k.m.retype_float_phis(), "use {use_kind}");
            assert_eq!(k.m.type_of(p), i32t, "use {use_kind}");
            assert_eq!(incoming(&k.m, p), inc_before, "use {use_kind}");
            assert_eq!(bitcasts(&k.m), before, "use {use_kind}");
            joins_typed(&k.m);
            k.m.write();
        }
    }

    #[test]
    fn retype_float_phis_leaves_a_phi_with_a_non_bitcast_integer_incoming() {
        // An integer read, and a float converted to an integer (its value, not its bits).
        for kind in 0..2 {
            let mut k = kit();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let (p, pf, j) = diamond(&mut k, |k, b2| {
                let k1 = k.m.i32(1);
                let r = k.m.call(b2, k.reads, vec![k1, k1]);
                if kind == 0 {
                    r
                } else {
                    let f = k.m.cast(b2, Cast::UiToFp, r, f32t);
                    k.m.cast(b2, Cast::FpToSi, f, i32t)
                }
            });
            let k0 = k.m.i32(0);
            let fi = k.m.cast(j, Cast::FpToSi, pf, i32t);
            k.m.call(j, k.writes, vec![k0, fi]);
            k.m.terminate(j, Term::Ret);
            let inc_before = incoming(&k.m, p);

            assert!(!k.m.retype_float_phis(), "kind {kind}");
            assert_eq!(k.m.type_of(p), i32t, "kind {kind}");
            assert_eq!(incoming(&k.m, p), inc_before, "kind {kind}");
            joins_typed(&k.m);
            k.m.write();
        }
    }

    #[test]
    fn retype_float_phis_treats_a_cycle_of_joins_as_one() {
        // Two loop joins feeding each other are retyped both or neither: neither when one of
        // them has an integer use (case 1) or takes an integer that is not float bits on
        // entry (case 2), both otherwise (case 0).
        for case in 0..3 {
            let mut k = kit();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let (k0, k1) = (k.m.i32(0), k.m.i32(1));
            let ra = k.m.call(k.b, k.reads, vec![k0, k0]);
            let rb = k.m.call(k.b, k.reads, vec![k0, k1]);
            let fa = k.m.cast(k.b, Cast::SiToFp, ra, f32t);
            let ba = k.m.cast(k.b, Cast::Bitcast, fa, i32t);
            let q_entry = if case == 2 {
                rb
            } else {
                let fb = k.m.cast(k.b, Cast::SiToFp, rb, f32t);
                k.m.cast(k.b, Cast::Bitcast, fb, i32t)
            };
            let l = k.m.new_block();
            let exit = k.m.new_block();
            k.m.terminate(k.b, Term::Br(l));
            let p = k.m.phi(l, i32t);
            let q = k.m.phi(l, i32t);
            k.m.set_phi(p, vec![(ba, k.b), (q, l)]);
            k.m.set_phi(q, vec![(q_entry, k.b), (p, l)]);
            let pf = k.m.cast(l, Cast::Bitcast, p, f32t);
            let cnt = k.m.call(l, k.reads, vec![k1, k0]);
            let cont = k.m.cmp(l, pred::NE, cnt, k0);
            k.m.terminate(l, Term::CondBr(cont, l, exit));
            let q_read = if case == 1 {
                k.m.bin(exit, Bin::LShr, q, k1)
            } else {
                let qf = k.m.cast(exit, Cast::Bitcast, q, f32t);
                k.m.cast(exit, Cast::FpToSi, qf, i32t)
            };
            let pi = k.m.cast(exit, Cast::FpToSi, pf, i32t);
            k.m.call(exit, k.writes, vec![pi, q_read]);
            k.m.terminate(exit, Term::Ret);

            let changed = k.m.retype_float_phis();
            let want = if case == 0 { f32t } else { i32t };
            assert_eq!(changed, case == 0, "case {case}");
            assert_eq!(k.m.type_of(p), want, "case {case}");
            assert_eq!(k.m.type_of(q), want, "case {case}");
            joins_typed(&k.m);
            k.m.write();
        }
    }

    #[test]
    fn retype_float_phis_leaves_a_join_feeding_a_join_with_an_integer_use() {
        // `p` (float bits only) feeds `q` further down, which is read as an integer: `p`
        // stays `i32`, so `q` takes an `i32`.
        let mut k = kit();
        let i32t = k.m.int(32);
        let (p, pf, j) = diamond(&mut k, float_bits_of_read);
        let k0 = k.m.i32(0);
        let r = k.m.call(j, k.reads, vec![k0, k0]);
        let c = k.m.cmp(j, pred::NE, r, k0);
        let (j2, j3) = (k.m.new_block(), k.m.new_block());
        k.m.terminate(j, Term::CondBr(c, j2, j3));
        k.m.terminate(j2, Term::Br(j3));
        let q = k.m.phi(j3, i32t);
        let kq = k.m.i32(0x3f80_0000);
        k.m.set_phi(q, vec![(p, j), (kq, j2)]);
        let fi = k.m.cast(j3, Cast::FpToSi, pf, i32t);
        let qx = k.m.bin(j3, Bin::Xor, q, r);
        k.m.call(j3, k.writes, vec![qx, fi]);
        k.m.terminate(j3, Term::Ret);

        assert!(!k.m.retype_float_phis());
        assert_eq!(k.m.type_of(p), i32t);
        assert_eq!(k.m.type_of(q), i32t);
        joins_typed(&k.m);
        k.m.write();
    }

    #[test]
    fn retype_float_phis_keeps_the_bits_of_every_constant() {
        // A constant other than a signalling NaN becomes the `f32` constant of the same bits;
        // a signalling NaN (either sign, least and greatest payload) leaves the join `i32`.
        let kept = [
            0x0000_0000u32,
            0x8000_0000, // ±0
            0x0000_0001,
            0x8000_0001,
            0x007f_ffff,
            0x807f_ffff, // ±denormals
            0x0080_0000,
            0x8080_0000, // ±least normal
            0x3f80_0000,
            0xbf80_0000,
            0x7f7f_ffff,
            0xff7f_ffff, // ±1, ±max
            0x7f80_0000,
            0xff80_0000, // ±Inf
            0x7fc0_0000,
            0x7fc0_0001,
            0x7fc0_1234,
            0x7fff_ffff,
            0xffc0_0000,
            0xffc0_0001,
            0xffff_ffff, // quiet NaNs with payloads
        ];
        let signalling = [0x7f80_0001u32, 0x7fbf_ffff, 0xff80_0001, 0xffbf_ffff];
        for bits in kept.into_iter().chain(signalling) {
            let mut k = kit();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let kc = k.m.i32(bits);
            let (p, pf, j) = diamond(&mut k, |_, _| kc);
            let k0 = k.m.i32(0);
            let back = k.m.cast(j, Cast::Bitcast, pf, i32t);
            k.m.call(j, k.writes, vec![k0, back]);
            k.m.terminate(j, Term::Ret);

            let quiet = kept.contains(&bits);
            assert_eq!(k.m.retype_float_phis(), quiet, "{bits:#010x}");
            joins_typed(&k.m);
            let consts: Vec<(Ty, Const)> = incoming(&k.m, p)
                .iter()
                .filter_map(|&(v, _)| match v {
                    V::Const(c) => Some(k.m.consts[c as usize].clone()),
                    _ => None,
                })
                .collect();
            if quiet {
                assert_eq!(k.m.type_of(p), f32t, "{bits:#010x}");
                assert_eq!(consts, vec![(f32t, Const::Float(bits))], "{bits:#010x}");
            } else {
                assert_eq!(k.m.type_of(p), i32t, "{bits:#010x}");
                assert_eq!(
                    consts,
                    vec![(i32t, Const::Int(i64::from(bits as i32)))],
                    "{bits:#010x}"
                );
            }
            k.m.write();
        }
    }
}

#[cfg(test)]
mod exact_const_fold_tests {
    use super::*;

    const POS_ZERO: u32 = 0x0000_0000;
    const NEG_ZERO: u32 = 0x8000_0000;
    const MIN_DENORM: u32 = 0x0000_0001;
    const NEG_MIN_DENORM: u32 = 0x8000_0001;
    const MAX_DENORM: u32 = 0x007f_ffff;
    const ONE: u32 = 0x3f80_0000;
    const TWO: u32 = 0x4000_0000;
    const INF: u32 = 0x7f80_0000;
    const QNAN: u32 = 0x7fc0_0000;

    fn kit() -> (Module, usize) {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        (m, b)
    }

    /// What the constant compare `p x, y` simplifies to: `Some(answer)` when folded.
    fn fold_cmp(p: u8, x: u32, y: u32) -> Option<bool> {
        let (mut m, b) = kit();
        let (x, y) = (m.f32(x), m.f32(y));
        let V::Inst(i) = m.cmp(b, p, x, y) else {
            unreachable!()
        };
        let mut changed = false;
        let v = m.simplify(i, &mut changed)?;
        Some(m.int_k(v).expect("a constant").1 != 0)
    }

    #[test]
    fn a_denormal_against_zero_answers_differently_under_flush() {
        for (x, z) in [
            (MIN_DENORM, POS_ZERO),
            (MIN_DENORM, NEG_ZERO),
            (NEG_MIN_DENORM, POS_ZERO),
            (MAX_DENORM, NEG_ZERO),
        ] {
            assert!(
                !float_cmp_holds(pred::OEQ, x, z, false),
                "{x:#x} == {z:#x} kept"
            );
            assert!(
                float_cmp_holds(pred::OEQ, x, z, true),
                "{x:#x} == {z:#x} flushed"
            );
            assert!(float_cmp_holds(pred::UNE, x, z, false));
            assert!(!float_cmp_holds(pred::UNE, x, z, true));
            assert!(float_cmp_holds(pred::OEQ, z, z, false));
        }
        assert!(float_cmp_holds(pred::OGT, MIN_DENORM, POS_ZERO, false));
        assert!(!float_cmp_holds(pred::OGT, MIN_DENORM, POS_ZERO, true));
        assert!(float_cmp_holds(pred::OLT, NEG_MIN_DENORM, NEG_ZERO, false));
        assert!(!float_cmp_holds(pred::OLT, NEG_MIN_DENORM, NEG_ZERO, true));
    }

    #[test]
    fn a_compare_whose_answer_depends_on_the_denormal_mode_is_not_folded() {
        for (x, z) in [
            (MIN_DENORM, POS_ZERO),
            (MIN_DENORM, NEG_ZERO),
            (NEG_MIN_DENORM, POS_ZERO),
            (MAX_DENORM, NEG_ZERO),
        ] {
            for p in [
                pred::OEQ,
                pred::UEQ,
                pred::UNE,
                pred::OGT,
                pred::OGE,
                pred::OLE,
                pred::OLT,
                pred::UGT,
                pred::ULT,
            ] {
                for (a, b) in [(x, z), (z, x)] {
                    let (kept, flushed) = (
                        float_cmp_holds(p, a, b, false),
                        float_cmp_holds(p, a, b, true),
                    );
                    let want = (kept == flushed).then_some(kept);
                    assert_eq!(fold_cmp(p, a, b), want, "pred {p}: {a:#x} vs {b:#x}");
                }
            }
        }
        // Two denormals that order apart but flush to the same zero.
        assert_eq!(fold_cmp(pred::OGT, MAX_DENORM, MIN_DENORM), None);
        assert_eq!(fold_cmp(pred::OEQ, MAX_DENORM, MIN_DENORM), None);
    }

    #[test]
    fn a_compare_with_the_same_answer_either_way_still_folds() {
        // Denormals against numbers outside their range, NaNs, and themselves.
        assert_eq!(fold_cmp(pred::OLT, MIN_DENORM, ONE), Some(true));
        assert_eq!(fold_cmp(pred::OEQ, MIN_DENORM, ONE), Some(false));
        assert_eq!(fold_cmp(pred::OGT, NEG_MIN_DENORM, INF), Some(false));
        assert_eq!(fold_cmp(pred::UNO, MIN_DENORM, QNAN), Some(true));
        assert_eq!(fold_cmp(pred::OEQ, MIN_DENORM, QNAN), Some(false));
        assert_eq!(fold_cmp(pred::OEQ, MIN_DENORM, MIN_DENORM), Some(true));
        // Normals, zeros, infinities and NaNs as before.
        assert_eq!(fold_cmp(pred::OEQ, POS_ZERO, NEG_ZERO), Some(true));
        assert_eq!(fold_cmp(pred::OLT, NEG_ZERO, POS_ZERO), Some(false));
        assert_eq!(fold_cmp(pred::OLT, ONE, TWO), Some(true));
        assert_eq!(fold_cmp(pred::UGE, ONE, TWO), Some(false));
        assert_eq!(fold_cmp(pred::OGT, INF, TWO), Some(true));
        assert_eq!(fold_cmp(pred::UNE, QNAN, QNAN), Some(true));
        assert_eq!(fold_cmp(pred::ORD, QNAN, ONE), Some(false));
        assert_eq!(fold_cmp(pred::FALSE, ONE, ONE), Some(false));
        assert_eq!(fold_cmp(pred::TRUE, ONE, TWO), Some(true));
    }

    /// What `bitcast i32 bits to float` simplifies to: `Some(float bits)` when folded.
    fn fold_bitcast(bits: u32) -> Option<u32> {
        let (mut m, b) = kit();
        let f32t = m.float();
        let k = m.i32(bits);
        let V::Inst(i) = m.cast(b, Cast::Bitcast, k, f32t) else {
            unreachable!()
        };
        let mut changed = false;
        let V::Const(c) = m.simplify(i, &mut changed)? else {
            panic!("folded to a non-constant")
        };
        match m.consts[c as usize].1 {
            Const::Float(f) => Some(f),
            ref other => panic!("folded to {other:?}"),
        }
    }

    #[test]
    fn a_signalling_nan_pattern_stays_a_bitcast() {
        for bits in [
            0x7f80_0001, // least payload
            0x7fbf_ffff, // largest payload
            0x7fa0_0000,
            0xff80_0001, // negative
            0xffbf_ffff,
        ] {
            assert_eq!(fold_bitcast(bits), None, "{bits:#010x}");
        }
    }

    #[test]
    fn quiet_nans_infinities_and_numbers_still_fold() {
        for bits in [
            0x7fc0_0000, // quiet NaN
            0x7fff_ffff, // quiet NaN, largest payload
            0xffc0_0001, // negative quiet NaN
            0x7f80_0000, // +inf
            0xff80_0000, // -inf
            0x3f80_0000, // 1.0
            0x8000_0000, // -0
            0x0000_0001, // least denormal
        ] {
            assert_eq!(fold_bitcast(bits), Some(bits), "{bits:#010x}");
        }
    }

    #[test]
    fn raw_chunk_cannot_wrap_proves_aligned_and_bounded_chunks() {
        let (mut m, b) = kit();
        let i32t = m.int(32);
        let tid_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(tid_ty);
        let tid_fn = m.function("dx.op.flattenedThreadIdInGroup.i32", tid_ty, Some(Attr::ReadNone), false);
        let k96 = m.i32(96);
        let x = m.call(b, tid_fn, vec![k96]);

        // Unbounded arbitrary address can wrap for n > 1.
        assert!(m.raw_chunk_cannot_wrap(x, 1));
        assert!(!m.raw_chunk_cannot_wrap(x, 2));
        assert!(!m.raw_chunk_cannot_wrap(x, 4));

        // 16-byte aligned base: (x << 4) + 0 cannot wrap for n = 4.
        let k4 = m.i32(4);
        let aligned16 = m.bin(b, Bin::Shl, x, k4);
        assert!(m.raw_chunk_cannot_wrap(aligned16, 4));
        assert!(m.raw_chunk_cannot_wrap(aligned16, 2));

        // 16-byte aligned base + 8: fits 2 dwords inside the 16-byte block, not 4.
        let k8 = m.i32(8);
        let aligned16_plus8 = m.bin(b, Bin::Add, aligned16, k8);
        assert!(m.raw_chunk_cannot_wrap(aligned16_plus8, 2));
        assert!(!m.raw_chunk_cannot_wrap(aligned16_plus8, 4));

        // 32-byte aligned base + 16: fits 4 dwords inside the 32-byte block.
        let k5 = m.i32(5);
        let aligned32 = m.bin(b, Bin::Shl, x, k5);
        let k16 = m.i32(16);
        let aligned32_plus16 = m.bin(b, Bin::Add, aligned32, k16);
        assert!(m.raw_chunk_cannot_wrap(aligned32_plus16, 4));

        // Bounded index (x & 0xFFFF) * 4 cannot wrap for n = 4.
        let k_mask = m.i32(0xFFFF);
        let masked = m.bin(b, Bin::And, x, k_mask);
        let k2 = m.i32(2);
        let bounded = m.bin(b, Bin::Shl, masked, k2);
        assert!(m.raw_chunk_cannot_wrap(bounded, 4));

        // Constant near u32::MAX wraps at n = 4.
        let near_max = m.i32(u32::MAX - 8);
        assert!(!m.raw_chunk_cannot_wrap(near_max, 4));
        assert!(m.raw_chunk_cannot_wrap(near_max, 2));
    }

    #[test]
    fn nonwrapping_add_cmp_and_scaled_int_guard_fold_cleanly() {
        let (mut m, b) = kit();
        let i32t = m.int(32);
        let f32t = m.float();
        let tid_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(tid_ty);
        let tid_fn = m.function("dx.op.flattenedThreadIdInGroup.i32", tid_ty, Some(Attr::ReadNone), false);
        let k96 = m.i32(96);
        let x = m.call(b, tid_fn, vec![k96]);

        // Bounded offset + small shift: wrap check `(off + shift) <u shift` folds to false.
        let k_mask = m.i32(0x000F_FFFF);
        let off = m.bin(b, Bin::And, x, k_mask);
        let shift = m.i32(12);
        let sum = m.bin(b, Bin::Add, off, shift);
        let V::Inst(wrap_cmp) = m.cmp(b, pred::IULT, sum, shift) else {
            unreachable!()
        };
        let mut changed = false;
        assert_eq!(m.simplify(wrap_cmp, &mut changed), Some(m.bool(false)));

        // Arkenoz #1065: `select(SiToFp(x) == 0.0, 0.0, SiToFp(x) * 0.003921569)` -> product.
        let xf = m.cast(b, Cast::SiToFp, x, f32t);
        let zero = m.f32(0);
        let scale = m.f32((1.0f32 / 255.0f32).to_bits());
        let prod = m.bin(b, Bin::Mul, xf, scale);
        let is_zero = m.cmp(b, pred::OEQ, xf, zero);
        let V::Inst(sel) = m.select(b, is_zero, zero, prod) else {
            unreachable!()
        };
        assert_eq!(m.simplify(sel, &mut changed), Some(prod));
    }

    /// Selective RDNA 4 fast-FP (`FAST_FP`):
    /// - Keeps `SV_Position` (`strict_outputs`), `dx.op.rayQuery_TraceRayInline`,
    ///   `dx.op.isSpecialFloat.*`, `fcmp ord/uno`, `fsub -0.0, x` (fneg), and
    ///   consumers of `fdiv`/`log2`/`rsqrt`/`exp2` strictly IEEE-exact (no FMad
    ///   contraction and marked strict in `strict_fp_insts`).
    /// - Contracts non-strict shading `fmul + fadd` and `fmul - k` into
    ///   `dx.op.tertiary.f32(46)` (`FMad`) and writes valid DXIL bitcode.
    #[test]
    fn selective_fast_fp_preserves_strict_cones_and_contracts_shading() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let f32t = s.t.f32;
        let i32t = s.t.i32;
        let i8t = s.m.int(8);
        let i1t = s.t.i1;
        let voidt = s.t.void;
        let g = s.m.global("in_vals", f32t, 3);
        let [a, x, y, z, r_a, r_b, r_c, sf_a, sf_b, sf_c] =
            std::array::from_fn(|_| s.m.load(b, g));

        // 1. Strict cone: SV_Position (output sig id 0) -> MUST NOT contract.
        let pos_mul = s.m.bin(b, Bin::Mul, a, x);
        let pos_sum = s.m.bin(b, Bin::Add, pos_mul, y);
        let sig0 = s.m.i32(0);
        let row0 = s.m.i32(0);
        let col0 = s.m.i8(0);
        s.op(b, "storeOutput.f32", Attr::NoUnwind, voidt, 5, &[sig0, row0, col0, pos_sum]);

        // 2. Strict cone: rayQuery_TraceRayInline -> MUST NOT contract.
        let ray_mul = s.m.bin(b, Bin::Mul, r_a, r_b);
        let ray_org = s.m.bin(b, Bin::Add, ray_mul, r_c);
        let flags0 = s.m.i32(0);
        let rq = s.op(b, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[flags0]);
        let rtas = s.rtas_handle(250);
        let k1 = s.m.f32(1.0f32.to_bits());
        let k0 = s.m.f32(0.0f32.to_bits());
        s.op(
            b,
            "rayQuery_TraceRayInline",
            Attr::NoUnwind,
            voidt,
            179,
            &[rq, rtas, flags0, flags0, ray_org, k0, k0, k0, k1, k0, k0, k1],
        );

        // 3. Strict cone: isSpecialFloat -> MUST NOT contract.
        let sf_mul = s.m.bin(b, Bin::Mul, sf_a, sf_b);
        let sf_sum = s.m.bin(b, Bin::Add, sf_mul, sf_c);
        let is_nan = s.op(b, "isSpecialFloat.f32", Attr::ReadNone, i1t, 8, &[sf_sum]);
        let is_nan_i = s.m.cast(b, Cast::ZExt, is_nan, i32t);
        let sig2 = s.m.i32(2);
        s.op(b, "storeOutput.i32", Attr::NoUnwind, voidt, 5, &[sig2, row0, col0, is_nan_i]);

        // 4. Strict non-finite consumer: log2(x) * y + z -> MUST NOT contract.
        let log_x = s.op(b, "unary.f32", Attr::ReadNone, f32t, 23, &[x]);
        let nf_mul = s.m.bin(b, Bin::Mul, log_x, y);
        let nf_sum = s.m.bin(b, Bin::Add, nf_mul, z);
        let sig3 = s.m.i32(3);
        s.op(b, "storeOutput.f32", Attr::NoUnwind, voidt, 5, &[sig3, row0, col0, nf_sum]);

        // 5. Non-strict shading output (sig id 1) -> MUST contract to FMad!
        let shade_mul = s.m.bin(b, Bin::Mul, x, y);
        let shade_sum = s.m.bin(b, Bin::Add, shade_mul, z);
        let k_half = s.m.f32(0.5f32.to_bits());
        let shade_sub_mul = s.m.bin(b, Bin::Mul, shade_sum, a);
        let shade_sub = s.m.bin(b, Bin::Sub, shade_sub_mul, k_half);
        let sig1 = s.m.i32(1);
        let col1 = s.m.i8(1);
        let _ = i8t;
        s.op(b, "storeOutput.f32", Attr::NoUnwind, voidt, 5, &[sig1, row0, col1, shade_sub]);

        s.m.terminate(b, Term::Ret);

        s.m.set_fast_fp(true);
        s.m.set_strict_outputs(vec![0]);
        s.m.set_allow_fmad_contract(true);
        s.m.optimise(FOLD | DEAD);

        let strict = s.m.strict_fp_insts();
        // Verify strict instructions stayed Bin::Add (not FMad) and are marked strict.
        for v in [pos_sum, ray_org, sf_sum, nf_mul] {
            let V::Inst(id) = v else { unreachable!() };
            assert!(strict[id as usize], "expected {v:?} to be strict");
        }
        for v in [pos_sum, ray_org, sf_sum] {
            let V::Inst(id) = v else { unreachable!() };
            assert!(
                matches!(s.m.insts[id as usize].op, Op::Bin(Bin::Add, ..)),
                "strict instruction {v:?} must not contract to FMad"
            );
        }
        // Verify shading instructions contracted to dx.op.tertiary.f32(46) and are NOT strict.
        for v in [shade_sum, shade_sub] {
            let V::Inst(id) = v else { unreachable!() };
            assert!(!strict[id as usize], "expected shading {v:?} to be non-strict");
            let Op::Call(f, ref args) = s.m.insts[id as usize].op else {
                panic!("expected shading {v:?} to contract to FMad call");
            };
            assert_eq!(s.m.funcs[f as usize].name, "dx.op.tertiary.f32");
            assert_eq!(s.m.int_value(args[0]), Some(46));
        }

        // Verify bitcode serializes cleanly (pointer type for dx.op.tertiary.f32 present).
        let bc = s.m.write();
        assert!(!bc.is_empty());
    }

    fn raw_test_load(s: &mut crate::emit::shader::Shader, b: usize, h: V, at: V, float: bool) -> V {
        let undef = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let four = s.m.i32(4);
        if float {
            s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, at, undef, mask, four])
        } else {
            let res_ret_i = s.m.named_struct("dx.types.ResRet.i32", vec![s.t.i32, s.t.i32, s.t.i32, s.t.i32, s.t.i32]);
            s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, res_ret_i, 139, &[h, at, undef, mask, four])
        }
    }

    fn calls_in(m: &Module, b: usize, name: &str) -> Vec<V> {
        m.blocks[b]
            .body
            .iter()
            .copied()
            .filter(|&id| matches!(m.insts[id as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == name))
            .map(V::Inst)
            .collect()
    }

    #[test]
    fn coalesces_two_three_and_four_raw_dwords_with_original_extracts() {
        for float in [false, true] {
            for width in 2..=4u32 {
                let mut s = crate::emit::shader::Shader::new(false);
                let b = s.entry;
                let handle = s.root_srv_handle(3);
                let ptr = s.m.global("offset", s.t.i32, 3);
                let at = s.m.load(b, ptr);
                let bound = s.m.i32(0xfffc);
                let base = s.m.bin(b, Bin::And, at, bound);
                let mut reads = Vec::new();
                let mut extracts = Vec::new();
                for n in 0..width {
                    let delta = s.m.i32(4 * n);
                    let at = if n == 0 {
                        base
                    } else {
                        s.m.bin(b, Bin::Add, base, delta)
                    };
                    let read = raw_test_load(&mut s, b, handle, at, float);
                    reads.push(read);
                    extracts.push(s.m.extract(b, read, 0));
                }
                s.m.terminate(b, Term::Ret);

                s.m.optimise(LOADS);

                let name = if float {
                    "dx.op.rawBufferLoad.f32"
                } else {
                    "dx.op.rawBufferLoad.i32"
                };
                assert_eq!(calls_in(&s.m, b, name), [reads[0]]);
                let mask = s.m.call_args(reads[0], name).unwrap()[4];
                assert_eq!(s.m.int_k(mask), Some((8, (1 << width) - 1)));
                for (n, v) in extracts.into_iter().enumerate() {
                    assert!(matches!(
                        s.m.op_of(v),
                        Some(Op::Extract(r, lane)) if *r == reads[0] && *lane == n as u32
                    ));
                }
            }
        }
    }

    #[test]
    fn raw_widening_accepts_or_offsets_only_when_they_cannot_overlap() {
        for aligned in [false, true] {
            let mut s = crate::emit::shader::Shader::new(false);
            let b = s.entry;
            let handle = s.root_srv_handle(3);
            let ptr = s.m.global("offset", s.t.i32, 3);
            let at = s.m.load(b, ptr);
            let bound = s.m.i32(if aligned { 0xfff0 } else { 0xfff8 });
            let base = s.m.bin(b, Bin::And, at, bound);
            let four = s.m.i32(4);
            let eight = s.m.i32(8);
            let twelve = s.m.i32(12);
            let b4 = s.m.bin(b, Bin::Add, base, four);
            let b8 = s.m.bin(b, Bin::Or, eight, base);
            let b12 = s.m.bin(b, Bin::Or, base, twelve);
            let first = raw_test_load(&mut s, b, handle, base, false);
            let second = raw_test_load(&mut s, b, handle, b4, false);
            let third = raw_test_load(&mut s, b, handle, b8, false);
            let fourth = raw_test_load(&mut s, b, handle, b12, false);
            let value = s.m.extract(b, fourth, 0);
            s.m.terminate(b, Term::Ret);

            s.m.optimise(LOADS);

            let name = "dx.op.rawBufferLoad.i32";
            let (remaining, mask, read, lane) = if aligned {
                (vec![first], 15, first, 3)
            } else {
                (vec![first, third, fourth], 3, fourth, 0)
            };
            assert!(!remaining.contains(&second));
            assert_eq!(calls_in(&s.m, b, name), remaining);
            assert_eq!(s.m.int_k(s.m.call_args(first, name).unwrap()[4]), Some((8, mask)));
            assert!(matches!(s.m.op_of(value), Some(Op::Extract(r, n)) if (*r, *n) == (read, lane)));
        }
    }

    #[test]
    fn raw_widening_refuses_potentially_wrapping_addresses_and_stops_at_writes() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let h = s.root_srv_handle(3);
        let ptr = s.m.global("unbounded", s.t.i32, 3);
        let base = s.m.load(b, ptr);
        let four = s.m.i32(4);
        let base4 = s.m.bin(b, Bin::Add, base, four);
        let a = raw_test_load(&mut s, b, h, base, true);
        let b_load = raw_test_load(&mut s, b, h, base4, true);
        // Constant wraparound at u32::MAX - 3 -> 0 must also refuse coalescing.
        let near_max = s.m.i32(u32::MAX - 3);
        let zero = s.m.i32(0);
        let w0 = raw_test_load(&mut s, b, h, near_max, true);
        let w1 = raw_test_load(&mut s, b, h, zero, true);
        // Safe constant pair split by a UAV store must not merge across the store.
        let k16 = s.m.i32(16);
        let k20 = s.m.i32(20);
        let s0 = raw_test_load(&mut s, b, h, k16, true);
        let uav = s.root_uav_handle(4);
        let undef = s.m.undef(s.t.i32);
        let m1 = s.m.i8(1);
        let voidt = s.t.void;
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, zero, undef, zero, zero, zero, zero, m1, four]);
        let s1 = raw_test_load(&mut s, b, h, k20, true);
        s.m.terminate(b, Term::Ret);

        s.m.optimise(LOADS);

        assert_eq!(calls_in(&s.m, b, "dx.op.rawBufferLoad.f32"), vec![a, b_load, w0, w1, s0, s1]);
    }

    #[test]
    fn wide_alignment_requires_both_a_complete_view_and_an_aligned_final_read() {
        use crate::emit::shader::{SLOT_DIRECT_BASE, SLOT_MEMORY, SLOT_TABLES, Shader};
        for (slot, offset, width, expected) in [
            (SLOT_DIRECT_BASE, 16, 4, 16),
            (SLOT_DIRECT_BASE, 8, 2, 8),
            (SLOT_DIRECT_BASE, 4, 2, 4),
            (SLOT_DIRECT_BASE, 65536, 4, 4),
            (SLOT_MEMORY, 8, 2, 8),
            (SLOT_TABLES, 32, 4, 16),
            (SLOT_TABLES, 32, 3, 4),
            (SLOT_TABLES, 8, 4, 4),
            (3, 16, 4, 4), // title view, even at a row boundary
        ] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(slot);
            let ptr = s.m.global("out", s.t.f32, 3);
            let mut values = Vec::new();
            for lane in 0..width {
                let at = s.m.i32(offset + lane * 4);
                let read = raw_test_load(&mut s, b, h, at, true);
                values.push(s.m.extract(b, read, 0));
            }
            for value in values {
                s.m.store(b, ptr, value);
            }
            s.m.terminate(b, Term::Ret);
            s.m.optimise(DEAD | FOLD | LOADS);
            let name = "dx.op.rawBufferLoad.f32";
            let calls = calls_in(&s.m, b, name);
            assert_eq!(calls.len(), 1);
            let args = s.m.call_args(calls[0], name).unwrap();
            assert_eq!(s.m.int_k(args[4]), Some((8, (1 << width) - 1)));
            assert_eq!(s.m.int_k(args[5]), Some((32, expected)), "t{slot} at {offset}, width {width}");
        }
    }

    #[test]
    fn wide_alignment_rejects_bounded_views_and_dword_shifts() {
        use crate::emit::shader::{SLOT_TABLES, Shader};
        let mut s = Shader::new(false);
        let b = s.entry;
        let index = s.m.i32(3);
        let heap = s.heap_handle(b, index, false, false, (11, 0));
        let table = s.table_srv_handle(0, (11, 0));
        let lists = s.root_srv_handle(SLOT_TABLES);
        let ptr = s.m.global("offset", s.t.i32, 3);
        let value = s.m.load(b, ptr);
        let four = s.m.i32(4);
        let row = s.m.bin(b, Bin::Shl, value, four);
        let shifted = s.m.bin(b, Bin::Add, row, four);
        for (h, at, expected) in [(heap, row, 4), (table, row, 4), (lists, shifted, 4), (lists, row, 16)] {
            let undef = s.m.undef(s.t.i32);
            let mask = s.m.i8(15);
            let read = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, at, undef, mask, four]);
            let V::Inst(id) = read else { unreachable!() };
            assert_eq!(s.m.wide_raw_alignment(id, 4).unwrap_or(4), expected);
        }
    }

    #[test]
    fn raw_load_mask_narrows_trailing_lanes_and_keeps_leading_ones() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let h = s.root_srv_handle(3);
        let undef = s.m.undef(s.t.i32);
        let k4 = s.m.i32(4);
        let k32 = s.m.i32(32);
        let k64 = s.m.i32(64);
        let m15 = s.m.i8(15);

        // Load 1: mask=15 at 32, only lane 0 extracted -> narrows to mask=1 at 32.
        let l0 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, k32, undef, m15, k4]);
        let e0 = s.m.extract(b, l0, 0);

        // Load 2: mask=15 at 64, only lane 2 extracted -> mask=7, still at 64 and still lane 2.
        let l1 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, k64, undef, m15, k4]);
        let e1 = s.m.extract(b, l1, 2);

        let ptr = s.m.global("out", s.t.f32, 3);
        s.m.store(b, ptr, e0);
        s.m.store(b, ptr, e1);
        s.m.terminate(b, Term::Ret);

        s.m.optimise(DEAD | FOLD | LOADS);

        let args0 = s.m.call_args(l0, "dx.op.rawBufferLoad.f32").unwrap();
        assert_eq!(s.m.int_k(args0[4]), Some((8, 1)));
        let args1 = s.m.call_args(l1, "dx.op.rawBufferLoad.f32").unwrap();
        assert_eq!(s.m.int_k(args1[2]), Some((32, 64)));
        assert_eq!(s.m.int_k(args1[4]), Some((8, 7)));
        assert!(matches!(s.m.op_of(e1), Some(Op::Extract(src, 2)) if *src == l1));
    }

    #[test]
    fn simplify_folds_nested_add_sub_shifts_and_self_zero() {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![i32t, i32t, i32t, i32t, i32t]);
        m.ptr(sink_ty);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);

        let b = m.new_block();
        let (k93, k0, k2, k3, k4, k12) = (
            m.i32(93),
            m.i32(0),
            m.i32(2),
            m.i32(3),
            m.i32(4),
            m.i32(12),
        );
        let x = m.call(b, tid, vec![k93, k0]);

        // `(x + 4) + 12` -> `x + 16`
        let a1 = m.bin(b, Bin::Add, x, k4);
        let a2 = m.bin(b, Bin::Add, a1, k12);
        // `(x + 4) - 4` -> `x`
        let c1 = m.bin(b, Bin::Add, x, k4);
        let c2 = m.bin(b, Bin::Sub, c1, k4);
        // `(x << 2) << 3` -> `x << 5`
        let s1 = m.bin(b, Bin::Shl, x, k2);
        let s2 = m.bin(b, Bin::Shl, s1, k3);
        // `x - x` -> `0`, `x ^ x` -> `0`
        let z1 = m.bin(b, Bin::Sub, x, x);
        let z2 = m.bin(b, Bin::Xor, x, x);

        m.call(b, sink, vec![a2, c2, s2, z1, z2]);
        m.terminate(b, Term::Ret);

        m.optimise(DEAD | FOLD);

        let sink_args = m.blocks[b]
            .body
            .iter()
            .find_map(|&id| m.call_args(V::Inst(id), "dx.op.sink"))
            .expect("sink call")
            .to_vec();
        // `a2` became `x + 16`
        let V::Inst(a2_id) = sink_args[0] else { panic!("expected add inst") };
        assert!(matches!(m.insts[a2_id as usize].op, Op::Bin(Bin::Add, lhs, rhs, 0) if lhs == x && m.int_k(rhs) == Some((32, 16))));
        // `c2` folded directly back to `x`
        assert_eq!(sink_args[1], x);
        // `s2` became `x << 5`
        let V::Inst(s2_id) = sink_args[2] else { panic!("expected shl inst") };
        assert!(matches!(m.insts[s2_id as usize].op, Op::Bin(Bin::Shl, lhs, rhs, 0) if lhs == x && m.int_k(rhs) == Some((32, 5))));
        // `z1` and `z2` folded directly to constant `0`
        assert_eq!(m.int_k(sink_args[3]), Some((32, 0)));
        assert_eq!(m.int_k(sink_args[4]), Some((32, 0)));
    }

    #[test]
    fn dxil_derivative_unary_opcodes_classify_as_lanes() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(false);
        let b = s.entry;
        let f32t = s.t.f32;
        let x = s.m.f32(1.0f32.to_bits());
        let mut calls = Vec::new();
        for opcode in 83..=86u32 {
            let call = s.op(b, "unary.f32", Attr::ReadNone, f32t, opcode, &[x]);
            let V::Inst(id) = call else { panic!("expected call inst") };
            calls.push(id);
        }
        let non_deriv = s.op(b, "unary.f32", Attr::ReadNone, f32t, 23, &[x]);
        let V::Inst(non_deriv_id) = non_deriv else { panic!("expected call inst") };
        s.m.terminate(b, Term::Ret);
        let effects = s.m.effects();
        let u = s.m.wave_uniform();
        for id in calls {
            assert_eq!(s.m.class(&effects, id), Effect::Lanes);
            assert!(!u.uni[id as usize], "derivative opcode must never be marked wave-uniform");
        }
        assert_eq!(s.m.class(&effects, non_deriv_id), Effect::Pure);
        assert!(u.uni[non_deriv_id as usize]);
    }
}

#[cfg(test)]
mod road_tests {
    use super::*;
    use crate::emit::{by_hash, container::SigElement, shader::Shader, validator::Validator};

    const SAMPLE: &str = "dx.op.sample.f32";
    const GRAD: &str = "dx.op.sampleGrad.f32";

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Shape {
        Road,
        ThreeChannels,
        MixedSelect,
        SwappedPair,
        OtherJoin,
        InJoin,
        Layers(usize),
    }

    struct Road {
        s: Shader,
        join: usize,
        uv: [V; 4],
        sites: Vec<(usize, V, V)>,
    }

    fn element(name: &str, kind: u8, interp: u8) -> SigElement {
        SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp: 9,
            interp,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        }
    }

    fn road(shape: Shape) -> Road {
        let mut s = Shader::new(true);
        let f32t = s.t.f32;
        s.inputs.push(element("TEXCOORD", 0, 2));
        s.outputs.push(element("SV_Target", 16, 0));
        s.samplers = 1;
        let entry = s.entry;
        let (zero, undef_i, undef) = (s.m.i32(0), s.m.undef(s.t.i32), s.m.undef(f32t));
        let input = [0, 1, 2, 3].map(|c| {
            let col = s.m.i8(c);
            let id = s.m.i32(0);
            s.op(entry, "loadInput.f32", Attr::ReadNone, f32t, 4, &[id, zero, col, undef_i])
        });
        let image = s.table_srv_handle(0, (2, 0x409));
        let sampler = s.sampler_handle(entry, 0);
        let level = s.m.f32(0);
        let k = |s: &mut Shader, x: f32| s.m.f32(x.to_bits());

        let (left, right, join) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
        let half = k(&mut s, 0.5);
        let steep = s.m.cmp(entry, pred::OGT, input[2], half);
        s.m.terminate(entry, Term::CondBr(steep, left, right));
        let arms = [left, right].map(|b| {
            let r = s.op(
                b,
                "sampleLevel.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                62,
                &[image, sampler, input[0], input[1], undef, undef, zero, zero, undef_i, level],
            );
            let height = s.m.extract(b, r, u32::from(b == right));
            let uv = [0, 1, 2, 3].map(|n| {
                let by = k(&mut s, 0.25 * (n + 1) as f32);
                let by = s.m.bin(b, Bin::Mul, height, by);
                s.m.bin(b, Bin::Add, input[n % 2], by)
            });
            s.m.terminate(b, Term::Br(join));
            uv
        });
        let uv = [0, 1, 2, 3].map(|n| {
            let phi = s.m.phi(join, f32t);
            s.m.set_phi(phi, vec![(arms[0][n], left), (arms[1][n], right)]);
            phi
        });
        let mut sum = [s.m.bin(join, Bin::Mul, uv[0], uv[3]); 2];

        let layers = if let Shape::Layers(n) = shape { n } else { 4 };
        let (mut at, mut pair, mut sites) = (join, uv, Vec::new());
        for n in 0..layers {
            let odd = n + 1 == layers;
            if odd && shape == Shape::OtherJoin {
                let (arm, next) = (s.m.new_block(), s.m.new_block());
                let one = k(&mut s, 0.125);
                let c = s.m.cmp(at, pred::OGT, sum[0], one);
                s.m.terminate(at, Term::CondBr(c, arm, next));
                let r = s.op(
                    arm,
                    "sampleLevel.f32",
                    Attr::ReadOnly,
                    s.t.res_ret,
                    62,
                    &[image, sampler, uv[0], uv[1], undef, undef, zero, zero, undef_i, level],
                );
                let moved = s.m.extract(arm, r, 2);
                s.m.terminate(arm, Term::Br(next));
                pair = uv.map(|x| {
                    let phi = s.m.phi(next, f32t);
                    s.m.set_phi(phi, vec![(x, at), (moved, arm)]);
                    phi
                });
                at = next;
            }
            let in_join = n == 0 && shape == Shape::InJoin;
            let (layer, next) = if in_join { (at, at) } else { (s.m.new_block(), s.m.new_block()) };
            let edge = k(&mut s, 0.1 * (n + 1) as f32);
            if !in_join {
                let weight = s.m.cmp(at, pred::OGT, input[3], edge);
                s.m.terminate(at, Term::CondBr(weight, layer, next));
            }
            let cond = s.m.cmp(layer, pred::OLT, input[2], edge);
            let other = if odd && shape == Shape::MixedSelect {
                s.m.cmp(layer, pred::OLT, input[3], edge)
            } else {
                cond
            };
            let [u, v, s1, t] = pair;
            let mut xy = [s.m.select(layer, cond, u, s1), s.m.select(layer, other, v, t)];
            if odd && shape == Shape::SwappedPair {
                xy.swap(0, 1);
            }
            let clamp = k(&mut s, n as f32);
            let shift = s.m.i32(n as u32);
            let read = s.op(
                layer,
                "sample.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                60,
                &[image, sampler, xy[0], xy[1], undef, undef, shift, zero, undef_i, clamp],
            );
            let mut xy = [0, 1].map(|c| s.m.extract(layer, read, c));
            if odd && shape == Shape::ThreeChannels {
                let z = s.m.extract(layer, read, 2);
                xy[1] = s.m.bin(layer, Bin::Mul, xy[1], z);
            }
            sites.push((layer, read, cond));
            let added = [0, 1].map(|c| s.m.bin(layer, Bin::Add, sum[c], xy[c]));
            if in_join {
                sum = added;
                continue;
            }
            s.m.terminate(layer, Term::Br(next));
            sum = [0, 1].map(|c| {
                let phi = s.m.phi(next, f32t);
                s.m.set_phi(phi, vec![(sum[c], at), (added[c], layer)]);
                phi
            });
            at = next;
        }
        for c in 0..4u8 {
            let (id, col) = (s.m.i32(0), s.m.i8(c));
            let x = sum[usize::from(c % 2)];
            s.op(at, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &[id, zero, col, x]);
        }
        s.m.terminate(at, Term::Ret);
        Road { s, join, uv, sites }
    }

    fn count(m: &Module, name: &str) -> usize {
        let calls = |b: &super::super::Block| {
            b.body
                .iter()
                .filter(|&&i| m.call_args(V::Inst(i), name).is_some())
                .count()
        };
        m.blocks.iter().map(calls).sum()
    }

    fn validate(mut dxil: Vec<u8>, what: &str) {
        if let Some(path) = Validator::default_path() {
            let mut v = Validator::load(Some(&path)).unwrap();
            v.validate(&mut dxil).unwrap_or_else(|e| panic!("{what}: {e}"));
        }
    }

    fn gradients_of(m: &Module, join: usize, x: V) -> [V; 2] {
        [85, 86].map(|fine| {
            let of_x = |&v: &V| {
                m.call_args(v, "dx.op.unary.f32")
                    .is_some_and(|a| a.len() == 2 && m.int_value(a[0]) == Some(fine) && a[1] == x)
            };
            let made: Vec<V> = m.blocks[join]
                .body
                .iter()
                .map(|&i| V::Inst(i))
                .filter(of_x)
                .collect();
            assert_eq!(made.len(), 1, "opcode {fine}");
            made[0]
        })
    }

    #[test]
    fn road_normal_gradients_hoists_derivatives_to_join() {
        let Road { mut s, join, uv, sites } = road(Shape::Road);
        let before: Vec<Vec<V>> = sites
            .iter()
            .map(|&(_, read, _)| s.m.call_args(read, SAMPLE).unwrap().to_vec())
            .collect();
        let phis = s.m.blocks[join].phis.clone();
        let body = s.m.blocks[join].body.clone();
        let reads_below = count(&s.m, "dx.op.sampleLevel.f32");
        assert!(s.m.road_normal_gradients());

        let m = &s.m;
        assert_eq!(m.blocks[join].phis, phis);
        assert_eq!(m.blocks[join].body[..body.len()], body);
        assert_eq!(m.blocks[join].body.len(), body.len() + 8);
        assert!(matches!(m.term(join), Some(Term::CondBr(..))));
        assert_eq!(count(m, "dx.op.unary.f32"), 8);
        let [du, dv, ds, dt] = uv.map(|x| gradients_of(m, join, x));

        assert_eq!((count(m, SAMPLE), count(m, GRAD)), (0, 4));
        assert_eq!(count(m, "dx.op.sampleLevel.f32"), reads_below);
        for (&(block, read, cond), old) in sites.iter().zip(&before) {
            let V::Inst(id) = read else { unreachable!() };
            let at = m.blocks[block]
                .body
                .iter()
                .position(|&i| i == id)
                .expect("read in its branch");
            let args = m.call_args(read, GRAD).unwrap();
            assert_eq!((old.len(), args.len()), (11, 17));
            assert_eq!(m.int_value(args[0]), Some(63));
            assert_eq!(args[1..10], old[1..10]);
            assert_eq!(args[16], old[10]);
            for axis in 0..2 {
                let g = &args[10 + 3 * axis..13 + 3 * axis];
                for (x, yes, no) in [(g[0], du, ds), (g[1], dv, dt)] {
                    let V::Inst(i) = x else { panic!("a select") };
                    assert!(m.blocks[block].body[..at].contains(&i));
                    let Op::Select(c, a, b) = m.insts[i as usize].op else { panic!("a select") };
                    assert_eq!((c, a, b), (cond, yes[axis], no[axis]));
                }
                assert!(m.undef_value(g[2]));
            }
        }
        assert!(!m.func_ids.contains_key(SAMPLE));
        assert!(!s.m.road_normal_gradients());
        validate(s.finish(), "rewritten");
    }

    #[test]
    fn road_normal_gradients_rejects_other_shapes() {
        for shape in [
            Shape::ThreeChannels,
            Shape::MixedSelect,
            Shape::SwappedPair,
            Shape::OtherJoin,
            Shape::InJoin,
            Shape::Layers(3),
            Shape::Layers(5),
        ] {
            let Road { mut s, sites, .. } = road(shape);
            let before = s.m.write();
            assert!(!s.m.road_normal_gradients(), "{shape:?}");
            assert_eq!(s.m.write(), before, "{shape:?}");
            assert_eq!((count(&s.m, SAMPLE), count(&s.m, GRAD)), (sites.len(), 0));
            validate(s.finish(), &format!("{shape:?}"));
        }
    }

    #[test]
    fn road_normal_gradients_only_rewrites_road_hash() {
        let finish = |hash| {
            let _hash = by_hash::enter_hash(hash);
            road(Shape::Road).s.finish()
        };
        let plain = finish(0);
        validate(plain.clone(), "plain");
        let rewritten = finish(ROAD_MATERIAL);
        assert_ne!(rewritten, plain);
        assert_eq!(rewritten, finish(ROAD_MATERIAL));
        validate(rewritten, "road");
        for hash in [ROAD_MATERIAL ^ 1, ROAD_MATERIAL.swap_bytes(), u64::MAX] {
            assert_eq!(finish(hash), plain, "{hash:016x}");
        }
        for passes in [DEAD, DEAD | FOLD | REUSE] {
            for (hash, reads) in [(ROAD_MATERIAL, (0, 4)), (ROAD_MATERIAL ^ 1, (4, 0))] {
                let _hash = by_hash::enter_hash(hash);
                let mut s = road(Shape::Road).s;
                s.m.optimise(passes);
                assert_eq!((count(&s.m, SAMPLE), count(&s.m, GRAD)), reads, "{passes} {hash:016x}");
            }
        }
    }
}
