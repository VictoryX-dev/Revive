//! `REVIVE_MESH_EXACT`: mesh programs tell the host their own vertex and
//! primitive counts instead of the declared maxima.
//!
//! Adapted from `iceboerg00/larp-amd` (GPL-3.0-or-later).
//!
//! The console program sends its counts from thread 0 in one allocation
//! request (`s_sendmsg` 9, `m0 = vertices | primitives << 12`), inside a
//! branch only thread 0 takes; DXIL wants one `setMeshOutputCounts` that
//! dominates every output write, with the same values in every thread. The
//! two count values are made in the block before that branch, which every
//! lane runs ([`plan`]): the call goes at that block's exit.
//!
//! Modes (unset, `1`, `on`: live exact counts by default; `0`, `off`: off):
//! - `verify`: keeps the maxima live while also lowering the exact form at
//!   translation time and verifying identical signatures/store counts and DXIL
//!   CFG dominance (`shape_mismatch` must be 0).
//! - `1` (default): live exact counts. A program without a plan keeps the
//!   declared maxima, counted by reason.
//!
//! Unset on an NVIDIA card, a program whose counts would need a broadcast
//! through the group's memory also keeps the maxima ([`broadcast_wanted`]).

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::container::SigElement;
use crate::gfx10::{Fields, Operand};
use crate::ir::{Exit, M0, Program, Reg, Value};

/// The mode of [`mesh_exact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeshExact {
    Off,
    Verify,
    Live,
}

impl MeshExact {
    /// The switch's value for this mode.
    pub fn name(self) -> &'static str {
        match self {
            MeshExact::Off => "0",
            MeshExact::Verify => "verify",
            MeshExact::Live => "1",
        }
    }
}

/// The mode of a switch value (`None`: unset -> ON by default); the second is
/// the value when it is none of the known ones (then off).
fn parse(v: Option<&str>) -> (MeshExact, Option<String>) {
    let Some(v) = v else {
        return (MeshExact::Live, None);
    };
    let v = v.trim().to_ascii_lowercase();
    match v.as_str() {
        "0" | "off" => (MeshExact::Off, None),
        "verify" => (MeshExact::Verify, None),
        "" | "1" | "on" => (MeshExact::Live, None),
        _ => (MeshExact::Off, Some(v)),
    }
}

/// The switch as set (ON by default unless `=0`/`=off`), and the value it was
/// set to when that is none of the known ones (then off).
pub fn mesh_exact_setting() -> (MeshExact, Option<&'static str>) {
    static SET: std::sync::OnceLock<(MeshExact, Option<&'static str>)> = std::sync::OnceLock::new();
    *SET.get_or_init(|| {
        let v = std::env::var_os("REVIVE_MESH_EXACT");
        let (mode, unknown) = parse(v.as_ref().map(|v| v.to_string_lossy()).as_deref());
        (mode, unknown.map(|u| &*Box::leak(u.into_boxed_str())))
    })
}

/// Whether a program whose counts are not provably the group's own may send lane 0's through
/// the group's memory (two LDS dwords and a group barrier before the count call). Not on an
/// NVIDIA card unless `REVIVE_MESH_EXACT` is set: an RTX 3080 Ti's driver removes the device
/// (`0x887A0006`) at such a program while the world loads. `verify`, which declares the maxima
/// and keeps only the barrier, hangs as well, and without the barrier nothing does.
pub(super) fn broadcast_wanted(nvidia: bool) -> bool {
    !nvidia
        || forced()
        || std::env::var_os("REVIVE_MESH_EXACT").is_some_and(|v| !v.to_string_lossy().trim().is_empty())
}

thread_local! {
    /// The mode a lowering on this thread runs in, over the switch ([`with_mode`]).
    static FORCE: Cell<Option<MeshExact>> = const { Cell::new(None) };
}

/// The mode translations run in: `REVIVE_MESH_EXACT` (part of the shader
/// cache's key, `crate::SWITCHES`), or the one [`with_mode`] sets.
pub fn mesh_exact() -> MeshExact {
    FORCE.get().unwrap_or_else(|| mesh_exact_setting().0)
}

/// Whether a lowering on this thread runs under [`with_mode`].
pub(super) fn forced() -> bool {
    FORCE.get().is_some()
}

/// Runs `f` with lowerings on this thread in mode `m` (verify's second,
/// exact lowering).
pub(super) fn with_mode<R>(m: MeshExact, f: impl FnOnce() -> R) -> R {
    crate::with_translation_setting(&FORCE, Some(m), f)
}

/// Where the counts are and where the call goes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Plan {
    /// IR block D: the request block's immediate dominator; the call goes at its exit.
    pub block: usize,
    pub vertices: Value,
    pub primitives: Value,
    /// Whether both `vertices` and `primitives` are provably threadgroup-uniform
    /// across all waves of a multi-wave threadgroup (independent of `tid`,
    /// wave-local `EXEC`/`VCC`/lane masks, LDS, and divergent control flow).
    /// When `false` and `threads > host_wave_size`, `mesh_counts_at` broadcasts
    /// thread 0's counts through 2 LDS dwords + group sync so `SetMeshOutputCounts`
    /// never diverges across waves (Microsoft `DirectX-Specs/d3d/MeshShader.md`).
    pub group_uniform: bool,
}

const SHAPE: &str = "m0 shape";

/// The count plan of mesh program `p` whose exports lie in `export_blocks`,
/// or why there is none.
pub(super) fn plan(p: &Program, export_blocks: &HashSet<usize>, alloc_req: u16) -> Result<Plan, &'static str> {
    let requests: Vec<(usize, usize)> = p
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(b, blk)| blk.insts.iter().enumerate().map(move |(i, inst)| (b, i, inst)))
        .filter(|(_, _, inst)| {
            inst.name() == "s_sendmsg" && matches!(inst.fields, Fields::Sopp { imm } if imm & 0xF == alloc_req)
        })
        .map(|(b, i, _)| (b, i))
        .collect();
    let &[(a, ri)] = &requests[..] else {
        return Err("requests");
    };
    let mut def: HashMap<Value, (usize, usize)> = HashMap::new();
    for (b, blk) in p.blocks.iter().enumerate() {
        for (i, inst) in blk.insts.iter().enumerate() {
            for &(_, w) in &inst.writes {
                def.insert(w, (b, i));
            }
        }
    }
    let inst_at = |(b, i): (usize, usize)| &p.blocks[b].insts[i];
    let scalar_src = |inst: &crate::ir::Inst, k: usize| -> Option<Value> {
        let Fields::Sop { src, .. } = &inst.fields else { return None };
        match src.get(k)? {
            &Operand::Scalar { code, dwords: 1 } => inst.read(Reg::S(code)),
            _ => None,
        }
    };
    // a value through its plain copies
    let moves = |mut v: Value| -> Value {
        for _ in 0..64 {
            match def.get(&v).map(|&s| inst_at(s)) {
                Some(inst) if inst.name() == "s_mov_b32" => match scalar_src(inst, 0) {
                    Some(w) => v = w,
                    None => break,
                },
                _ => break,
            }
        }
        v
    };
    let m0 = inst_at((a, ri)).read(Reg::S(M0)).ok_or(SHAPE)?;
    let or = def.get(&moves(m0)).map(|&s| inst_at(s)).ok_or(SHAPE)?;
    if or.name() != "s_or_b32" {
        return Err(SHAPE);
    }
    let sides = [scalar_src(or, 0).ok_or(SHAPE)?, scalar_src(or, 1).ok_or(SHAPE)?].map(moves);
    let shifted = |v: Value| -> Option<Value> {
        let inst = def.get(&v).map(|&s| inst_at(s))?;
        let Fields::Sop { src, .. } = &inst.fields else { return None };
        let by_12 = matches!(src.get(1), Some(Operand::Const(140)) | Some(Operand::Literal(12)));
        (inst.name() == "s_lshl_b32" && by_12)
            .then(|| scalar_src(inst, 0))
            .flatten()
            .map(moves)
    };
    let (vertices, primitives) = match (shifted(sides[0]), shifted(sides[1])) {
        (None, Some(pr)) => (sides[0], pr),
        (Some(pr), None) => (sides[1], pr),
        _ => return Err(SHAPE),
    };
    // V and P: made outside the request block (not by its instructions, not by its joins)
    let phis_a: HashSet<Value> = p.blocks[a].phis.iter().map(|phi| phi.value).collect();
    for v in [vertices, primitives] {
        if def.get(&v).is_some_and(|d| d.0 == a) || phis_a.contains(&v) {
            return Err(SHAPE);
        }
    }
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut index = vec![usize::MAX; p.blocks.len()];
    for (n, &b) in order.iter().enumerate() {
        index[b] = n;
    }
    let idom = crate::ir::idoms(&p.blocks, &order, &index);
    let d = idom[a];
    if d == usize::MAX || d == a {
        return Err("request in the entry");
    }
    // every block reached from the entry without passing D
    let without_d = reached(p, 0, d);
    if export_blocks.contains(&d) || export_blocks.iter().any(|&e| without_d[e]) {
        return Err("export not behind");
    }
    let ends = |b: usize| matches!(p.blocks[b].exit, Exit::End | Exit::Indirect);
    if d != 0 && (0..p.blocks.len()).any(|b| without_d[b] && ends(b)) {
        return Err("not every lane");
    }
    // D again from its own successors: a loop
    let mut again = vec![false; p.blocks.len()];
    let mut stack: Vec<usize> = p.blocks[d].exit.successors().to_vec();
    while let Some(b) = stack.pop() {
        if b == d {
            return Err("in a loop");
        }
        if !std::mem::replace(&mut again[b], true) {
            stack.extend(p.blocks[b].exit.successors());
        }
    }
    let group_uniform = counts_are_group_uniform(p, &def, &idom, vertices, primitives);
    Ok(Plan {
        block: d,
        vertices,
        primitives,
        group_uniform,
    })
}

/// Returns `true` iff both `vertices` and `primitives` are provably identical
/// across every thread/wave in the threadgroup (dependent only on group-uniform
/// entry inputs, constants, read-only loads with uniform addresses, uniform ALU,
/// uniform `EXEC`, and uniform branches between a `Phi`'s immediate dominator
/// and its predecessors).
fn counts_are_group_uniform(
    p: &Program,
    def: &HashMap<Value, (usize, usize)>,
    idom: &[usize],
    vertices: Value,
    primitives: Value,
) -> bool {
    let entry_reg: HashMap<Value, Reg> = p.inputs.iter().map(|&(r, v)| (v, r)).collect();
    let mut phi_of: HashMap<Value, (usize, usize)> = HashMap::new();
    for (b, blk) in p.blocks.iter().enumerate() {
        for (pi, phi) in blk.phis.iter().enumerate() {
            phi_of.insert(phi.value, (b, pi));
        }
    }
    let mut memo: HashMap<Value, bool> = HashMap::new();
    let mut active: HashSet<Value> = HashSet::new();
    let mut exec_memo: HashMap<Value, bool> = HashMap::new();
    let mut exec_active: HashSet<Value> = HashSet::new();
    let mut mask_memo: HashMap<Value, bool> = HashMap::new();
    let mut mask_active: HashSet<Value> = HashSet::new();

    fn is_exec_reg(r: Reg) -> bool {
        matches!(r, Reg::S(n) if n == crate::ir::EXEC || n == crate::ir::EXEC + 1)
    }

    fn is_uniform_op(name: &str) -> bool {
        matches!(
            name,
            "s_mov_b32"
                | "s_movk_i32"
                | "s_add_u32"
                | "s_add_i32"
                | "s_addk_i32"
                | "s_sub_u32"
                | "s_sub_i32"
                | "s_addc_u32"
                | "s_subb_u32"
                | "s_min_u32"
                | "s_min_i32"
                | "s_max_u32"
                | "s_max_i32"
                | "s_cselect_b32"
                | "s_and_b32"
                | "s_or_b32"
                | "s_xor_b32"
                | "s_andn2_b32"
                | "s_orn2_b32"
                | "s_nand_b32"
                | "s_nor_b32"
                | "s_xnor_b32"
                | "s_lshl_b32"
                | "s_lshr_b32"
                | "s_ashr_i32"
                | "s_lshl1_add_u32"
                | "s_lshl2_add_u32"
                | "s_lshl3_add_u32"
                | "s_lshl4_add_u32"
                | "s_bfe_u32"
                | "s_bfe_i32"
                | "s_bfm_b32"
                | "s_mul_i32"
                | "s_mulk_i32"
                | "s_mul_hi_u32"
                | "s_mul_hi_i32"
                | "s_not_b32"
                | "s_abs_i32"
                | "s_brev_b32"
                | "s_sext_i32_i8"
                | "s_sext_i32_i16"
                | "s_bcnt0_i32_b32"
                | "s_bcnt1_i32_b32"
                | "s_ff0_i32_b32"
                | "s_ff1_i32_b32"
                | "s_flbit_i32_b32"
                | "s_flbit_i32"
                | "s_bitcmp0_b32"
                | "s_bitcmp1_b32"
                | "s_bitcmp0_b64"
                | "s_bitcmp1_b64"
                | "s_mov_b64"
                | "s_and_b64"
                | "s_or_b64"
                | "s_xor_b64"
                | "s_not_b64"
                | "s_andn2_b64"
                | "s_orn2_b64"
                | "s_cselect_b64"
                | "s_lshl_b64"
                | "s_lshr_b64"
                | "s_ashr_i64"
                | "v_readfirstlane_b32"
                | "v_mov_b32"
                | "v_add_nc_u32"
                | "v_add3_u32"
                | "v_sub_nc_u32"
                | "v_subrev_nc_u32"
                | "v_and_b32"
                | "v_or_b32"
                | "v_xor_b32"
                | "v_lshlrev_b32"
                | "v_lshrrev_b32"
                | "v_ashrrev_i32"
                | "v_lshl_or_b32"
                | "v_lshl_add_u32"
                | "v_add_lshl_u32"
                | "v_and_or_b32"
                | "v_or3_b32"
                | "v_bfi_b32"
                | "v_bfe_u32"
                | "v_bfe_i32"
                | "v_mul_lo_u32"
                | "v_mul_hi_u32"
                | "v_mul_hi_i32"
                | "v_mul_u32_u24"
                | "v_mul_i32_i24"
                | "v_mad_u32_u24"
                | "v_mad_i32_i24"
                | "v_mad_u64_u32"
                | "v_mad_i64_i32"
                | "v_add_co_u32"
                | "v_add_co_ci_u32"
                | "v_sub_co_u32"
                | "v_subrev_co_u32"
                | "v_sub_co_ci_u32"
                | "v_subrev_co_ci_u32"
                | "v_not_b32"
                | "v_bcnt_u32_b32"
                | "v_ffbh_u32"
                | "v_ffbl_b32"
                | "v_lshlrev_b64"
                | "v_lshrrev_b64"
                | "v_ashrrev_i64"
                | "v_min_u32"
                | "v_max_u32"
                | "v_min_i32"
                | "v_max_i32"
                | "v_cndmask_b32"
                | "v_cvt_u32_f32"
                | "v_cvt_i32_f32"
                | "v_cvt_f32_u32"
                | "v_cvt_f32_i32"
                | "v_add_f32"
                | "v_sub_f32"
                | "v_subrev_f32"
                | "v_mul_f32"
                | "v_mul_legacy_f32"
                | "v_fma_f32"
                | "v_fmac_f32"
                | "v_mad_f32"
                | "v_min_f32"
                | "v_max_f32"
                | "v_med3_f32"
                | "v_floor_f32"
                | "v_ceil_f32"
                | "v_trunc_f32"
                | "v_rndne_f32"
                | "v_rcp_f32"
                | "v_rcp_iflag_f32"
        ) || name.starts_with("s_cmp_")
            || name.starts_with("s_cmpk_")
            || name.starts_with("s_load_dword")
            || name.starts_with("s_buffer_load_dword")
            || (name.starts_with("buffer_load_") && !name.contains("atomic"))
            || name.starts_with("tbuffer_load_")
    }

    struct Ctx<'a> {
        p: &'a Program,
        def: &'a HashMap<Value, (usize, usize)>,
        idom: &'a [usize],
        entry_reg: &'a HashMap<Value, Reg>,
        phi_of: &'a HashMap<Value, (usize, usize)>,
        memo: &'a mut HashMap<Value, bool>,
        active: &'a mut HashSet<Value>,
        exec_memo: &'a mut HashMap<Value, bool>,
        exec_active: &'a mut HashSet<Value>,
        mask_memo: &'a mut HashMap<Value, bool>,
        mask_active: &'a mut HashSet<Value>,
    }

    /// Returns `true` iff `v` is a group-uniform lane mask: either a group-uniform
    /// scalar value, or a `v_cmp_*` mask (and monotone AND/OR/MOV/uniform-Phi
    /// combinations thereof) whose active-lane bit is identical across every active
    /// lane in every wave of the threadgroup. Kept strictly separate from `val_uniform`
    /// so partial-wave `v_cmp_*` bitmasks cannot leak into integer ops like `s_bcnt1`.
    fn mask_uniform(ctx: &mut Ctx<'_>, v: Value) -> bool {
        if let Some(&cached) = ctx.mask_memo.get(&v) {
            return cached;
        }
        if !ctx.mask_active.insert(v) {
            return false;
        }
        let ok = if val_uniform(ctx, v) {
            true
        } else if let Some(&(b, i)) = ctx.def.get(&v) {
            let inst = &ctx.p.blocks[b].insts[i];
            let name = inst.name();
            if name.starts_with("v_cmp_") {
                let exec_reads: Vec<Value> = inst
                    .reads
                    .iter()
                    .filter(|&&(reg, _)| is_exec_reg(reg))
                    .map(|&(_, s)| s)
                    .collect();
                let exec_ok = !exec_reads.is_empty()
                    && exec_reads.into_iter().all(|ev| exec_uniform(ctx, ev));
                if !exec_ok {
                    false
                } else {
                    let op_regs = crate::ir::operand_reads(ctx.p, inst);
                    let srcs: Vec<Value> = inst
                        .reads
                        .iter()
                        .filter(|&&(reg, _)| op_regs.contains(&reg) && !is_exec_reg(reg))
                        .map(|&(_, s)| s)
                        .collect();
                    srcs.into_iter().all(|src| val_uniform(ctx, src))
                }
            } else if matches!(
                name,
                "s_mov_b64" | "s_mov_b32" | "s_and_b64" | "s_and_b32" | "s_or_b64" | "s_or_b32"
            ) {
                let op_regs = crate::ir::operand_reads(ctx.p, inst);
                let srcs: Vec<Value> = inst
                    .reads
                    .iter()
                    .filter(|&&(reg, _)| op_regs.contains(&reg) && !is_exec_reg(reg))
                    .map(|&(_, s)| s)
                    .collect();
                srcs.into_iter().all(|src| mask_uniform(ctx, src))
            } else {
                false
            }
        } else if let Some(&(b, pi)) = ctx.phi_of.get(&v) {
            let args = ctx.p.blocks[b].phis[pi].args.clone();
            let all_same = args.first().is_some_and(|first| args.iter().all(|a| a == first));
            (all_same || phi_cf_uniform(ctx, b)) && args.into_iter().all(|arg| mask_uniform(ctx, arg))
        } else {
            false
        };
        ctx.mask_active.remove(&v);
        ctx.mask_memo.insert(v, ok);
        ok
    }

    fn exec_all_active(ctx: &Ctx<'_>, v: Value, depth: u8) -> bool {
        if depth == 0 {
            return false;
        }
        if ctx.entry_reg.get(&v).is_some_and(|&r| is_exec_reg(r)) {
            return true;
        }
        let Some(&(b, i)) = ctx.def.get(&v) else {
            return false;
        };
        let inst = &ctx.p.blocks[b].insts[i];
        let written_reg = inst.writes.iter().find(|&&(_, w)| w == v).map(|&(r, _)| r);
        match inst.name() {
            "s_mov_b64" | "s_mov_b32" => {
                if let Fields::Sop { src, .. } = &inst.fields {
                    matches!(src.first(), Some(Operand::Const(193)) | Some(Operand::Literal(0xFFFF_FFFF)))
                } else {
                    false
                }
            }
            "s_and_saveexec_b64" | "s_and_saveexec_b32" if !written_reg.is_some_and(is_exec_reg) => {
                inst.reads
                    .iter()
                    .filter(|&&(reg, _)| is_exec_reg(reg))
                    .all(|&(_, src)| exec_all_active(ctx, src, depth - 1))
            }
            "s_or_b64" | "s_or_b32" => {
                let op_regs = crate::ir::operand_reads(ctx.p, inst);
                inst.reads
                    .iter()
                    .filter(|&&(reg, _)| op_regs.contains(&reg))
                    .any(|&(_, src)| exec_all_active(ctx, src, depth - 1))
            }
            _ => false,
        }
    }

    fn exec_uniform(ctx: &mut Ctx<'_>, v: Value) -> bool {
        if let Some(&cached) = ctx.exec_memo.get(&v) {
            return cached;
        }
        if !ctx.exec_active.insert(v) {
            return false;
        }
        let ok = if let Some(&(b, i)) = ctx.def.get(&v) {
            let inst = &ctx.p.blocks[b].insts[i];
            let name = inst.name();
            let written_reg = inst.writes.iter().find(|&&(_, w)| w == v).map(|&(r, _)| r);
            match name {
                "s_mov_b64" | "s_mov_b32" => {
                    let op_regs = crate::ir::operand_reads(ctx.p, inst);
                    let srcs: Vec<Value> = inst
                        .reads
                        .iter()
                        .filter(|&&(reg, _)| op_regs.contains(&reg))
                        .map(|&(_, s)| s)
                        .collect();
                    srcs.into_iter()
                        .all(|src| exec_uniform(ctx, src) || val_uniform(ctx, src))
                }
                "s_and_saveexec_b64" | "s_and_saveexec_b32" => {
                    let reads = inst.reads.clone();
                    reads.into_iter().all(|(reg, src)| {
                        if is_exec_reg(reg) {
                            exec_uniform(ctx, src)
                        } else if written_reg.is_some_and(is_exec_reg) {
                            mask_uniform(ctx, src)
                        } else {
                            true
                        }
                    })
                }
                "s_or_b64" | "s_or_b32" => {
                    // Restoring EXEC via `s_or exec, exec, s_saved`: if `s_saved` is provably
                    // all-active (entry EXEC / `-1`), `exec | all_active == all_active` is uniform;
                    // otherwise require every operand to be uniform.
                    let op_regs = crate::ir::operand_reads(ctx.p, inst);
                    let srcs: Vec<Value> = inst
                        .reads
                        .iter()
                        .filter(|&&(reg, _)| op_regs.contains(&reg))
                        .map(|&(_, s)| s)
                        .collect();
                    srcs.iter().any(|&s| exec_all_active(ctx, s, 8))
                        || srcs
                            .into_iter()
                            .all(|src| exec_uniform(ctx, src) || mask_uniform(ctx, src))
                }
                "s_and_b64" | "s_and_b32" | "s_andn2_b64" | "s_andn2_b32" => {
                    let op_regs = crate::ir::operand_reads(ctx.p, inst);
                    let reads: Vec<(Reg, Value)> = inst
                        .reads
                        .iter()
                        .copied()
                        .filter(|&(reg, _)| op_regs.contains(&reg))
                        .collect();
                    reads.into_iter().all(|(reg, src)| {
                        if is_exec_reg(reg) {
                            exec_uniform(ctx, src)
                        } else {
                            mask_uniform(ctx, src)
                        }
                    })
                }
                "s_xor_b64" | "s_xor_b32" => {
                    let op_regs = crate::ir::operand_reads(ctx.p, inst);
                    let reads: Vec<(Reg, Value)> = inst
                        .reads
                        .iter()
                        .copied()
                        .filter(|&(reg, _)| op_regs.contains(&reg))
                        .collect();
                    reads.into_iter().all(|(reg, src)| {
                        if is_exec_reg(reg) {
                            exec_uniform(ctx, src)
                        } else {
                            val_uniform(ctx, src)
                        }
                    })
                }
                _ if name.starts_with("v_cmpx_") => {
                    let op_regs = crate::ir::operand_reads(ctx.p, inst);
                    let reads = inst.reads.clone();
                    reads.into_iter().all(|(reg, src)| {
                        if is_exec_reg(reg) {
                            exec_uniform(ctx, src)
                        } else if op_regs.contains(&reg) {
                            val_uniform(ctx, src)
                        } else {
                            true
                        }
                    })
                }
                _ => false,
            }
        } else if let Some(&(b, pi)) = ctx.phi_of.get(&v) {
            let args = ctx.p.blocks[b].phis[pi].args.clone();
            let all_same = args.first().is_some_and(|first| args.iter().all(|a| a == first));
            (all_same || phi_cf_uniform(ctx, b)) && args.into_iter().all(|arg| exec_uniform(ctx, arg))
        } else {
            ctx.entry_reg.get(&v).is_some_and(|&r| is_exec_reg(r))
        };
        ctx.exec_active.remove(&v);
        ctx.exec_memo.insert(v, ok);
        ok
    }

    fn branch_is_uniform(ctx: &mut Ctx<'_>, b: usize) -> bool {
        match ctx.p.blocks[b].exit {
            Exit::Jump(_) | Exit::End => true,
            Exit::Indirect => false,
            Exit::Branch { .. } => {
                let Some(last) = ctx.p.blocks[b].insts.last() else {
                    return false;
                };
                match last.name() {
                    "s_cbranch_scc0" | "s_cbranch_scc1" => {
                        last.read(Reg::Scc).is_some_and(|scc| val_uniform(ctx, scc))
                    }
                    "s_cbranch_vccz" | "s_cbranch_vccnz" => {
                        let vcc_reads: Vec<Value> = last
                            .reads
                            .iter()
                            .filter(|&&(reg, _)| {
                                matches!(reg, Reg::S(n) if n == crate::ir::VCC || n == crate::ir::VCC + 1)
                            })
                            .map(|&(_, s)| s)
                            .collect();
                        !vcc_reads.is_empty() && vcc_reads.into_iter().all(|vv| mask_uniform(ctx, vv))
                    }
                    "s_cbranch_execz" | "s_cbranch_execnz" => {
                        let exec_reads: Vec<Value> = last
                            .reads
                            .iter()
                            .filter(|&&(reg, _)| is_exec_reg(reg))
                            .map(|&(_, s)| s)
                            .collect();
                        !exec_reads.is_empty() && exec_reads.into_iter().all(|ev| exec_uniform(ctx, ev))
                    }
                    _ => false,
                }
            }
        }
    }

    /// Checks that every branch between `idom(target)` and `target`'s predecessors
    /// (without escaping above `idom(target)`) is threadgroup-uniform, so all waves
    /// arrive at `target` along the same incoming CFG edge.
    fn phi_cf_uniform(ctx: &mut Ctx<'_>, target: usize) -> bool {
        let dom = ctx.idom[target];
        if dom == usize::MAX || dom == target {
            return false;
        }
        let mut seen = HashSet::new();
        let mut stack: Vec<usize> = ctx.p.blocks[target].preds.clone();
        while let Some(b) = stack.pop() {
            if !seen.insert(b) {
                continue;
            }
            if b == target || !branch_is_uniform(ctx, b) {
                return false;
            }
            if b != dom {
                if ctx.p.blocks[b].preds.is_empty() {
                    return false;
                }
                stack.extend_from_slice(&ctx.p.blocks[b].preds);
            }
        }
        true
    }

    fn val_uniform(ctx: &mut Ctx<'_>, v: Value) -> bool {
        if let Some(&cached) = ctx.memo.get(&v) {
            return cached;
        }
        if !ctx.active.insert(v) {
            return false;
        }
        let ok = if let Some(&(b, i)) = ctx.def.get(&v) {
            let inst = &ctx.p.blocks[b].insts[i];
            let name = inst.name();
            if !is_uniform_op(name) {
                false
            } else {
                // VGPR-writing instructions preserve inactive lanes under partial EXEC,
                // so their result VGPR is group-uniform only when EXEC is uniform here.
                // `v_readfirstlane_b32` writes an SGPR; if its input VGPR is already
                // provably uniform across all lanes, every lane holds the same value.
                let writes_vgpr = inst.writes.iter().any(|&(r, w)| w == v && matches!(r, Reg::V(_)));
                let exec_ok = if writes_vgpr {
                    let exec_reads: Vec<Value> = inst
                        .reads
                        .iter()
                        .filter(|&&(reg, _)| is_exec_reg(reg))
                        .map(|&(_, s)| s)
                        .collect();
                    exec_reads.into_iter().all(|ev| exec_uniform(ctx, ev))
                } else {
                    true
                };
                if !exec_ok {
                    false
                } else if name == "v_cndmask_b32" {
                    // `v_cndmask_b32` data operands (src[0..2]) must be value-uniform;
                    // its lane-mask operand (src[2], explicit VOP3 or implicit VOP2 VCC)
                    // may be a `mask_uniform` `v_cmp_*` mask.
                    let mut data_regs: Vec<Reg> = Vec::new();
                    let mut mask_regs: Vec<Reg> = Vec::new();
                    if let Fields::Valu(valu) = &inst.fields {
                        for op in valu.src.iter().take(2) {
                            match *op {
                                Operand::Scalar { code, dwords } => {
                                    for k in 0..dwords {
                                        data_regs.push(Reg::S(code + k));
                                    }
                                }
                                Operand::Vector { reg, dwords } => {
                                    for k in 0..dwords {
                                        data_regs.push(Reg::V(reg + k));
                                    }
                                }
                                _ => {}
                            }
                        }
                        if let Some(&Operand::Scalar { code, dwords }) = valu.src.get(2) {
                            for k in 0..dwords {
                                mask_regs.push(Reg::S(code + k));
                            }
                        }
                    }
                    let op_regs = crate::ir::operand_reads(ctx.p, inst);
                    let reads: Vec<(Reg, Value)> = inst
                        .reads
                        .iter()
                        .copied()
                        .filter(|&(reg, _)| op_regs.contains(&reg) && !is_exec_reg(reg))
                        .collect();
                    reads.into_iter().all(|(reg, src)| {
                        if mask_regs.contains(&reg) && !data_regs.contains(&reg) {
                            mask_uniform(ctx, src)
                        } else {
                            val_uniform(ctx, src)
                        }
                    })
                } else {
                    let op_regs = crate::ir::operand_reads(ctx.p, inst);
                    let srcs: Vec<Value> = inst
                        .reads
                        .iter()
                        .filter(|&&(reg, _)| op_regs.contains(&reg) && !is_exec_reg(reg))
                        .map(|&(_, s)| s)
                        .collect();
                    srcs.into_iter().all(|src| val_uniform(ctx, src))
                }
            }
        } else if let Some(&(b, pi)) = ctx.phi_of.get(&v) {
            let args = ctx.p.blocks[b].phis[pi].args.clone();
            let all_same = args.first().is_some_and(|first| args.iter().all(|a| a == first));
            (all_same || phi_cf_uniform(ctx, b)) && args.into_iter().all(|arg| val_uniform(ctx, arg))
        } else {
            // Entry inputs in mesh shaders (`io.rs`):
            // - `Reg::V(5)` is `Input::MeshGroup` (`GroupId.x * mesh_stride`): threadgroup-uniform.
            // - `Reg::S(3)` is `Input::MergedWaveInfo` (wave index in group): wave-local, NOT uniform.
            // - Other user/system SGPRs `s0..s105` (excluding `s3`) are threadgroup-uniform.
            // - All other VGPRs (e.g. `v0` thread id), `SCC`, `VCC`, `M0`, `EXEC` are NOT uniform.
            match ctx.entry_reg.get(&v) {
                Some(Reg::V(5)) => true,
                Some(Reg::S(n)) if *n < crate::ir::VCC && *n != 3 => true,
                _ => false,
            }
        };
        ctx.active.remove(&v);
        ctx.memo.insert(v, ok);
        ok
    }

    let mut ctx = Ctx {
        p,
        def,
        idom,
        entry_reg: &entry_reg,
        phi_of: &phi_of,
        memo: &mut memo,
        active: &mut active,
        exec_memo: &mut exec_memo,
        exec_active: &mut exec_active,
        mask_memo: &mut mask_memo,
        mask_active: &mut mask_active,
    };
    val_uniform(&mut ctx, vertices) && val_uniform(&mut ctx, primitives)
}

/// The blocks reached from `from` without entering `avoid` (`from` itself
/// counts unless it is `avoid`).
fn reached(p: &Program, from: usize, avoid: usize) -> Vec<bool> {
    let mut seen = vec![false; p.blocks.len()];
    if from == avoid {
        return seen;
    }
    let mut stack = vec![from];
    seen[from] = true;
    while let Some(b) = stack.pop() {
        for s in p.blocks[b].exit.successors() {
            if s != avoid && !seen[s] {
                seen[s] = true;
                stack.push(s);
            }
        }
    }
    seen
}

/// Whether host block `dom` dominates every block of `blocks` in the graph
/// `succ` from `entry`.
pub(super) fn dominates_all(succ: &[Vec<usize>], entry: usize, dom: usize, blocks: &[usize]) -> bool {
    if dom == entry {
        return true;
    }
    let mut seen = vec![false; succ.len()];
    let mut stack = vec![entry];
    seen[entry] = true;
    while let Some(b) = stack.pop() {
        for &s in &succ[b] {
            if s != dom && !seen[s] {
                seen[s] = true;
                stack.push(s);
            }
        }
    }
    blocks.iter().all(|&b| b == dom || !seen.get(b).copied().unwrap_or(false))
}

/// What verify compares between the live (maxima) lowering and the exact
/// one of a program: the outputs' signatures and declared maxima, the
/// count calls and output writes, the wave size; and, of the exact one,
/// whether its count call dominates every output write in the host's own
/// block graph.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Shape {
    pub count_calls: u32,
    pub vertex_stores: u32,
    pub primitive_stores: u32,
    pub index_writes: u32,
    pub outputs: Vec<SigElement>,
    pub prims: Vec<SigElement>,
    pub max: (u32, u32),
    pub wave: Option<u32>,
    /// Exact form: the call dominates every write (`true` for the maxima form, whose call is
    /// in the entry block).
    pub dominated: bool,
}

/// Mesh programs lowered, by class: `exact` or the reason the plan failed.
static CLASSES: Mutex<BTreeMap<&'static str, u64>> = Mutex::new(BTreeMap::new());
/// Verify: programs whose two forms were compared, and those that differed.
static SHAPES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
/// Verify: the first programs that differed (hashes), for the summary.
static MISMATCHED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Counts one lowered mesh program in `class`.
pub(super) fn tally(class: &'static str) {
    *CLASSES.lock().unwrap_or_else(|e| e.into_inner()).entry(class).or_insert(0) += 1;
}

/// Counts one comparison of verify's two forms.
pub(super) fn tally_shape(same: bool, hash: u64) {
    SHAPES[0].fetch_add(1, Relaxed);
    if !same {
        SHAPES[1].fetch_add(1, Relaxed);
        let mut m = MISMATCHED.lock().unwrap_or_else(|e| e.into_inner());
        if m.len() < 8 {
            m.push(hash);
        }
    }
}

/// The translation-time tally as one line (`None` with the switch off):
/// mesh programs lowered this run (a translation served from the shader
/// cache is not lowered and not counted) by class, and in verify the
/// comparisons of the two forms.
pub fn summary() -> Option<String> {
    let mode = mesh_exact_setting().0;
    if mode == MeshExact::Off {
        return None;
    }
    let classes = CLASSES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let total: u64 = classes.values().sum();
    let exact_direct = classes.get("exact").copied().unwrap_or(0);
    let exact_broadcast = classes.get("exact (broadcast)").copied().unwrap_or(0);
    let exact = exact_direct + exact_broadcast;
    let pct = if total == 0 {
        0.0
    } else {
        100.0 * exact as f64 / total as f64
    };
    let fallback: Vec<String> = classes
        .iter()
        .filter(|(k, _)| **k != "exact" && **k != "exact (broadcast)")
        .map(|(k, n)| format!("{k}={n}"))
        .collect();
    let mut line = format!(
        "mesh exact (REVIVE_MESH_EXACT={}): mesh programs lowered this run {total}: exact {exact} (direct {exact_direct}, broadcast {exact_broadcast}, {pct:.1} %), \
         fallback {} [{}]",
        mode.name(),
        total - exact,
        fallback.join(", ")
    );
    if mode == MeshExact::Verify {
        let mismatched = MISMATCHED.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let list: Vec<String> = mismatched.iter().map(|h| format!("{h:016x}")).collect();
        line.push_str(&format!(
            "; forms compared {}, shape_mismatch {} (must be 0){}",
            SHAPES[0].load(Relaxed),
            SHAPES[1].load(Relaxed),
            if list.is_empty() {
                String::new()
            } else {
                format!(" e.g. {}", list.join(" "))
            }
        ));
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::{MeshExact, dominates_all, parse};

    #[test]
    fn the_switch_parses_with_live_default() {
        assert_eq!(parse(None).0, MeshExact::Live);
        assert_eq!(parse(Some("0")).0, MeshExact::Off);
        assert_eq!(parse(Some("off")).0, MeshExact::Off);
        assert_eq!(parse(Some(" Verify ")).0, MeshExact::Verify);
        assert_eq!(parse(Some("1")).0, MeshExact::Live);
        let (mode, unknown) = parse(Some("yes"));
        assert_eq!(mode, MeshExact::Off);
        assert_eq!(unknown.as_deref(), Some("yes"));
    }

    #[test]
    fn dominates_all_detects_bypass_paths() {
        // 0 -> 1 -> 2 -> 3 (1 dominates 2 and 3)
        let linear = vec![vec![1], vec![2], vec![3], vec![]];
        assert!(dominates_all(&linear, 0, 1, &[2, 3]));
        assert!(!dominates_all(&linear, 0, 2, &[1, 3]));
        // 0 -> {1, 2} -> 3 (neither 1 nor 2 dominates 3)
        let diamond = vec![vec![1, 2], vec![3], vec![3], vec![]];
        assert!(dominates_all(&diamond, 0, 0, &[1, 2, 3]));
        assert!(!dominates_all(&diamond, 0, 1, &[3]));
    }

    #[test]
    fn group_uniform_distinguishes_uniform_mesh_group_from_wave_id_and_tid() {
        // Minimal GFX10 mesh shader skeleton: computes s10 (verts) and s11 (prims),
        // packs m0 = s10 | (s11 << 12), branches on scc to a sendmsg(9) block, then ends.
        const fn sop2(op: u32, sdst: u32, ssrc0: u32, ssrc1: u32) -> u32 {
            0x8000_0000 | (op << 23) | (sdst << 16) | (ssrc1 << 8) | ssrc0
        }
        const fn v_readfirstlane_b32(sdst: u32, vsrc: u32) -> u32 {
            0x7E00_0000 | (sdst << 17) | (0x002 << 9) | (256 + vsrc)
        }
        let build = |prologue: &[u32]| {
            let mut w = prologue.to_vec();
            // s12 = s11 << 12 (s_lshl_b32 = 0x1E; inline const 12 = 140)
            w.push(sop2(0x1E, 12, 11, 140));
            // m0 (124) = s10 | s12 (s_or_b32 = 0x10)
            w.push(sop2(0x10, 124, 10, 12));
            // s_cmp_eq_u32 (SOPC 0x06) s0, 0 -> s_cbranch_scc0 +1 -> s_sendmsg(9) -> s_endpgm
            w.push(0xBF00_0000 | (0x06 << 16) | (128 << 8));
            w.push(0xBF84_0001); // s_cbranch_scc0 +1 (skip sendmsg)
            w.push(0xBF90_0009); // s_sendmsg GS_ALLOC_REQ (9)
            w.push(0xBF81_0000); // s_endpgm
            let bytes: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
            let p = crate::ir::build(&bytes, true, 8).expect("ir::build");
            super::plan(&p, &std::collections::HashSet::new(), 9).expect("plan")
        };

        // 1. Uniform: s10 = s0 (user SGPR), s11 = v_readfirstlane_b32(v5 = MeshGroup)
        let uniform = build(&[
            0xBE80_0300 | (10 << 16),                   // s_mov_b32 s10, s0
            v_readfirstlane_b32(11, 5),                 // v_readfirstlane_b32 s11, v5
        ]);
        assert!(uniform.group_uniform, "s0 + v5 (MeshGroup) must be group-uniform");

        // 2. Wave-local: s10 = s3 (MergedWaveInfo), s11 = s1
        let wave_local = build(&[
            0xBE80_0300 | (10 << 16) | 3,               // s_mov_b32 s10, s3
            0xBE80_0300 | (11 << 16) | 1,               // s_mov_b32 s11, s1
        ]);
        assert!(!wave_local.group_uniform, "s3 (MergedWaveInfo) must NOT be group-uniform");

        // 3. Thread-local: s10 = v_readfirstlane_b32(v0 = tid), s11 = s1
        let tid_dep = build(&[
            v_readfirstlane_b32(10, 0),                 // v_readfirstlane_b32 s10, v0
            0xBE80_0300 | (11 << 16) | 1,               // s_mov_b32 s11, s1
        ]);
        assert!(!tid_dep.group_uniform, "v0 (tid) must NOT be group-uniform");

        // 4. Lane-mask bitcount leak: `v_cmp_eq_u32 vcc, v5, v5` -> `s_bcnt1_i32_b32 s10, vcc_lo`
        // differs across waves on partial multi-wave threadgroups (`threads % host_wave != 0`).
        // VOP3 v_cmp_eq_u32 = 0x0C2, sdst = 106 (vcc_lo), src0 = v5 (261), src1 = v5 (261);
        // SOP1 s_bcnt1_i32_b32 = 0x0F.
        let vcmp_bcnt = build(&[
            (0x35 << 26) | (0x0C2 << 16) | 106,           // v_cmp_eq_u32 vcc, v5, v5 (dw0)
            261 | (261 << 9),                             // (dw1)
            0xBE80_0000 | (10 << 16) | (0x0F << 8) | 106, // s_bcnt1_i32_b32 s10, vcc_lo
            0xBE80_0300 | (11 << 16) | 1,                 // s_mov_b32 s11, s1
        ]);
        assert!(
            !vcmp_bcnt.group_uniform,
            "v_cmp_* lane mask fed into s_bcnt1 must NOT be treated as group-uniform"
        );

        // 5. `v_cmp_*` under divergent EXEC (`v_cmpx_eq_u32 v0, 0` + `v_cmp_eq_u32 vcc, v5, v5`)
        // feeding `s_cbranch_vccnz` -> Phi must NOT be group-uniform.
        // VOP3 v_cmpx_eq_u32 = 0x0D2, sdst = 126 (exec_lo), src0 = v0 (256), src1 = 0 (128).
        let vcmp_div_exec = build(&[
            (0x35 << 26) | (0x0D2 << 16) | 126,         // v_cmpx_eq_u32 exec, v0, 0 (divergent!)
            256 | (128 << 9),
            (0x35 << 26) | (0x0C2 << 16) | 106,         // v_cmp_eq_u32 vcc, v5, v5 (under div EXEC!)
            261 | (261 << 9),
            0xBE80_0300 | (10 << 16) | 129,             // s_mov_b32 s10, 1
            0xBF87_0001,                                // s_cbranch_vccnz +1
            0xBE80_0300 | (10 << 16) | 130,             // s_mov_b32 s10, 2
            0xBE80_0300 | (11 << 16) | 1,               // s_mov_b32 s11, s1
        ]);
        assert!(
            !vcmp_div_exec.group_uniform,
            "v_cmp_* under divergent EXEC must NOT pass mask_uniform / s_cbranch_vccnz"
        );

        // 6. Legitimate lane-mask consumer: uniform `v_cmp_eq_u32 vcc, v5, s0` under entry EXEC
        // feeding `v_cndmask_b32` with uniform data operands -> `v_readfirstlane_b32` IS uniform.
        let vcmp_cndmask = build(&[
            (0x35 << 26) | (0x0C2 << 16) | 106,         // v_cmp_eq_u32 vcc, v5, s0
            261,                                        // src0 = v5 (261), src1 = s0 (0)
            0x7E00_0200 | (1 << 17) | 129,              // v_mov_b32 v1, 1
            (0x01 << 25) | (2 << 17) | (1 << 9) | 130,  // v_cndmask_b32 v2, 2, v1, vcc
            v_readfirstlane_b32(10, 2),                 // v_readfirstlane_b32 s10, v2
            0xBE80_0300 | (11 << 16) | 1,               // s_mov_b32 s11, s1
        ]);
        assert!(
            vcmp_cndmask.group_uniform,
            "uniform v_cmp_* feeding v_cndmask_b32 under entry EXEC must stay group-uniform"
        );

        // 7. Divergent EXEC Phi: s3-dependent branch sets `s_mov_b64 exec, 0` on one arm;
        // VGPR written after the join must NOT be treated as group-uniform.
        let exec_phi_div = build(&[
            0xBF00_0000 | (0x06 << 16) | (128 << 8) | 3, // s_cmp_eq_u32 s3, 0 (wave-local!)
            0xBF84_0001,                                 // s_cbranch_scc0 +1
            0xBE80_0400 | (126 << 16) | 128,             // s_mov_b64 exec, 0
            0x7E00_0200 | (2 << 17) | 129,               // v_mov_b32 v2, 1 (under divergent EXEC Phi!)
            v_readfirstlane_b32(10, 2),                  // v_readfirstlane_b32 s10, v2
            0xBE80_0300 | (11 << 16) | 1,                // s_mov_b32 s11, s1
        ]);
        assert!(
            !exec_phi_div.group_uniform,
            "divergent EXEC Phi across s3 branch must NOT pass exec_uniform"
        );
    }
}
