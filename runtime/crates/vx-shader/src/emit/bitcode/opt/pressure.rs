//! Register-pressure control, CFG liveness analysis, draw-invariant descriptor
//! placement, value sinking/rematerialization, and pixel interpolator relief.
//!
//! Ported from `skuza-oss/vodka` (`v0.7.3+`, GPL-3.0-or-later) and adapted for
//! VictoryX's 4-field `Op::Bin` IR and AMD uniform/non-uniform heap-index
//! safety invariants (`heap_index_kinds`).

use std::collections::{BTreeMap, HashMap, HashSet};

use super::super::{Bin, Cast, Const, FxHashMap, Inst, Module, Op, Term, Ty, TypeDef, V, for_each_operand};
use super::{
    Effect, NON_UNIFORM_INDEX, Tree, gfx_reg_opt, map_operands, resolve,
};
use crate::emit::shader::{
    PROMOTED_SRV_BASE, ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_STRIDES_COUNT, SLOT_TABLES,
    USER_DATA_SPACE,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CseScope {
    AllCrossBlock,
    NoFixedCrossBlock,
    LocalPressureOps,
    AllBlockLocal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LicmMode {
    Full,
    CappedHeader12,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DescMode {
    Full,
    LoopOnly,
    CappedLoop4_2,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SinkRematMode {
    None,
    CrossBlockAndRemat,
    CrossBlockRematAndIntraBlock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OptConfig {
    pub(super) cse: CseScope,
    pub(super) dom_loads: bool,
    pub(super) licm: LicmMode,
    pub(super) descriptors: DescMode,
    pub(super) sink_remat: SinkRematMode,
    pub(super) wide_shifted_loads: bool,
}

/// Structural value-numbering key used by draw-invariant descriptor placement
/// and cross-block raw-SRV load deduplication.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Key {
    BufferRead(usize, u32, Vec<V>),
    Bin(u8, u8, V, V),
    Cast(u8, Ty, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Extract(V, u32),
    Call(u32, Vec<V>),
    Gep(Ty, V, Vec<V>),
    Load(V),
}

/// Ranges into the shared lists of cross-block values in [`Module::compute_liveness_info`].
struct BlockFacts {
    /// The block's phi definitions occupy the prefix ending at `joins_end`.
    writes: std::ops::Range<usize>,
    joins_end: usize,
    /// Values read before their first definition in this block.
    reads: std::ops::Range<usize>,
}

struct DescriptorValue {
    inst: u32,
    common: usize,
    move_to: Option<usize>,
    across_blocks: bool,
}

impl Module {
    /// Computes natural loop depth for every block in `self.blocks`.
    pub(super) fn loop_depths(&self, tree: &Tree) -> Vec<u32> {
        let nb = self.blocks.len();
        let mut depth = vec![0u32; nb];
        let mut headers: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
        for &h in &tree.order {
            for &p in &tree.preds[h] {
                if Self::dominates(&tree.idom, h, p) {
                    headers.entry(h).or_default().push(p);
                }
            }
        }
        let mut in_loop = vec![false; nb];
        let mut work = Vec::new();
        for (h, tails) in headers {
            in_loop.fill(false);
            in_loop[h] = true;
            work.clear();
            for t in tails {
                if !in_loop[t] {
                    in_loop[t] = true;
                    work.push(t);
                }
            }
            while let Some(b) = work.pop() {
                for &p in &tree.preds[b] {
                    if p < nb && !in_loop[p] {
                        in_loop[p] = true;
                        work.push(p);
                    }
                }
            }
            for b in 0..nb {
                if in_loop[b] {
                    depth[b] += 1;
                }
            }
        }
        depth
    }

    /// Whether pixel register-pressure relief (`REVIVE_GFX_REG_OPT`) applies.
    pub(super) fn gfx_reg(&self) -> bool {
        self.pixel_stage && gfx_reg_opt()
    }

    /// A handle of a bound resource (`createHandleFromBinding` or its annotation).
    /// Names a root-signature register and occupies no thread VGPR.
    fn is_bound_handle(&self, id: u32) -> bool {
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return false;
        };
        match self.funcs[*f as usize].name.as_str() {
            "dx.op.createHandleFromBinding" => true,
            "dx.op.annotateHandle" => args
                .get(1)
                .is_some_and(|&h| self.call_args(h, "dx.op.createHandleFromBinding").is_some()),
            _ => false,
        }
    }

    /// First register, space, and resource class of an annotated bound singleton
    /// handle (`lower == upper == index`, `nonuniform == false`).
    pub(super) fn singleton_binding(&self, handle: V) -> Option<(u64, u64, u64)> {
        let [_, bound, _] = self.call_args(handle, "dx.op.annotateHandle")? else {
            return None;
        };
        let [_, V::Const(bind), index, nonuniform] =
            self.call_args(*bound, "dx.op.createHandleFromBinding")?
        else {
            return None;
        };
        let Const::Aggregate(fields) = &self.consts[*bind as usize].1 else {
            return None;
        };
        let reg = |i: usize| self.int_k(V::Const(*fields.get(i)?)).map(|(_, k)| k);
        if fields.len() != 4
            || self.int_k(*nonuniform) != Some((1, 0))
            || reg(0)? != reg(1)?
            || self.int_k(*index)?.1 != reg(0)?
        {
            return None;
        }
        Some((reg(0)?, reg(2)?, reg(3)?))
    }

    /// For a raw-buffer SRV `dx.op.rawBufferLoad.*` (`ResourceProperties` kind 11,
    /// no UAV/coherent/ROV flags), returns `(func, args, source_handle)`.
    pub(super) fn raw_srv_load(&self, i: u32) -> Option<(u32, &[V], V)> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        if !self.funcs[*f as usize]
            .name
            .starts_with("dx.op.rawBufferLoad.")
        {
            return None;
        }
        let V::Inst(handle) = *args.get(1)? else {
            return None;
        };
        let Op::Call(annotate, a) = &self.insts[handle as usize].op else {
            return None;
        };
        if self.funcs[*annotate as usize].name != "dx.op.annotateHandle" {
            return None;
        }
        let V::Const(props) = *a.get(2)? else {
            return None;
        };
        let Const::Aggregate(words) = &self.consts[props as usize].1 else {
            return None;
        };
        let src = *a.get(1)?;
        (self.int_k(V::Const(*words.first()?)) == Some((32, 11)))
            .then_some((*f, args.as_slice(), src))
    }

    /// Host-populated read-only root SRV tables (`SLOT_TABLES`, `SLOT_SHIFTS`,
    /// `SLOT_STRIDES`) in `ROOT_CBV_SPACE` are never written or aliased by shaders.
    pub(super) fn is_host_table_read(&self, i: u32) -> bool {
        let Some((_, _, V::Inst(create))) = self.raw_srv_load(i) else {
            return false;
        };
        let Op::Call(f, args) = &self.insts[create as usize].op else {
            return false;
        };
        if self.funcs[*f as usize].name != "dx.op.createHandleFromBinding" {
            return false;
        }
        let Some(V::Const(bind)) = args.get(1) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[*bind as usize].1 else {
            return false;
        };
        let [lower, upper, space, kind] = fields.as_slice() else {
            return false;
        };
        let Some((32, slot)) = self.int_k(V::Const(*lower)) else {
            return false;
        };
        let Ok(slot_u8) = u8::try_from(slot) else {
            return false;
        };
        self.int_k(V::Const(*upper)) == Some((32, slot))
            && self.int_k(V::Const(*space)) == Some((32, u64::from(ROOT_CBV_SPACE)))
            && self.int_k(V::Const(*kind)) == Some((8, 0))
            && matches!(slot_u8, SLOT_TABLES | SLOT_SHIFTS | SLOT_STRIDES)
    }

    pub(super) fn is_promoted_root_srv_load(&self, i: u32) -> bool {
        let Some((_, _, V::Inst(create))) = self.raw_srv_load(i) else {
            return false;
        };
        let Op::Call(f, args) = &self.insts[create as usize].op else {
            return false;
        };
        if self.funcs[*f as usize].name != "dx.op.createHandleFromBinding" {
            return false;
        }
        let Some(V::Const(bind)) = args.get(1) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[*bind as usize].1 else {
            return false;
        };
        let [lower, upper, space, kind] = fields.as_slice() else {
            return false;
        };
        let Some((32, slot)) = self.int_k(V::Const(*lower)) else {
            return false;
        };
        let Ok(slot_u8) = u8::try_from(slot) else {
            return false;
        };
        self.int_k(V::Const(*upper)) == Some((32, slot))
            && self.int_k(V::Const(*space)) == Some((32, u64::from(ROOT_CBV_SPACE)))
            && self.int_k(V::Const(*kind)) == Some((8, 0))
            && (PROMOTED_SRV_BASE..crate::emit::sites::SLOT_RTAS).contains(&slot_u8)
    }

    /// Block-level memory regions for cross-block raw SRV reuse: a block inherits
    /// its predecessors' exit region only when every predecessor agrees, and any
    /// `Effect::Writes` instruction starts a fresh region.
    pub(super) fn memory_regions(&self, tree: &Tree, effects: &[Effect]) -> Vec<usize> {
        let n = self.blocks.len();
        let mut entry: Vec<_> = (0..n).collect();
        let mut exit = vec![None; n];
        for &b in &tree.order {
            if let Some((&p, rest)) = tree.preds[b].split_first()
                && let Some(region) = exit[p]
                && rest.iter().all(|&p| exit[p] == Some(region))
            {
                entry[b] = region;
            }
            exit[b] = Some(
                self.blocks[b]
                    .body
                    .iter()
                    .rev()
                    .find(|&&i| self.class(effects, i) == Effect::Writes)
                    .map_or(entry[b], |&i| n + i as usize),
            );
        }
        entry
    }

    pub(super) fn raw_srv_key(&self, i: u32, region: usize) -> Option<Key> {
        let (f, args, _) = self.raw_srv_load(i)?;
        Some(Key::BufferRead(region, f, args.to_vec()))
    }

    fn userdata_row(&self, v: V) -> bool {
        matches!(self.call_args(v, "dx.op.cbufferLoadLegacy.i32"), Some([_, h, row])
            if self.singleton_binding(*h) == Some((0, u64::from(USER_DATA_SPACE), 2))
                && self.int_k(*row).is_some())
    }

    /// A literal slot of a table whose start the host supplied in `b0`.
    fn fixed_table_offset(&self, mut at: V) -> bool {
        if let Some((input, limit)) = self.op_of(at).and_then(|op| self.umin_limit(op))
            && self.unsigned_max(input, 32, 6) <= limit
        {
            at = input;
        }
        if let Some(&Op::Bin(Bin::Add, a, b, _)) = self.op_of(at) {
            at = if let Some((32, k)) = self.int_k(a)
                && k % 4 == 0
                && k < 0x10_0000
            {
                b
            } else if let Some((32, k)) = self.int_k(b)
                && k % 4 == 0
                && k < 0x10_0000
            {
                a
            } else {
                return false;
            };
        }
        let Some(&Op::Bin(Bin::Shl, index, two, _)) = self.op_of(at) else {
            return false;
        };
        let Some(&Op::Bin(Bin::LShr, mut byte, five, _)) = self.op_of(index) else {
            return false;
        };
        if self.int_k(two) != Some((32, 2)) || self.int_k(five) != Some((32, 5)) {
            return false;
        }
        if let Some(&Op::Bin(Bin::Add, a, b, _)) = self.op_of(byte) {
            byte = if self.int_k(a).is_some() {
                b
            } else if self.int_k(b).is_some() {
                a
            } else {
                return false;
            };
        }
        matches!(self.op_of(byte), Some(&Op::Extract(row, _)) if self.userdata_row(row))
    }

    pub(super) fn key_of(&self, inst: &Inst) -> Option<Key> {
        Some(match &inst.op {
            Op::Bin(op, a, b, fmf) => {
                let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && self.int_bits(inst.ty).is_some();
                let (a, b) = if commutes && b < a {
                    (*b, *a)
                } else {
                    (*a, *b)
                };
                Key::Bin(*op as u8, *fmf, a, b)
            }
            Op::Cast(op, v) => Key::Cast(*op as u8, inst.ty, *v),
            Op::Cmp(p, a, b) => Key::Cmp(*p, *a, *b),
            Op::Select(c, t, f) => Key::Select(*c, *t, *f),
            Op::Extract(a, n) => Key::Extract(*a, *n),
            Op::Call(f, args) => {
                let mut key_args = args.clone();
                let name = self.funcs[*f as usize].name.as_str();
                let opcode = key_args.first().and_then(|&v| self.int_value(v));
                let commutes = matches!(
                    (name, key_args.len(), opcode),
                    ("dx.op.binary.i32", 3, Some(37..=40))
                        | ("dx.op.tertiary.i32", 4, Some(48 | 49))
                );
                if commutes && key_args[2] < key_args[1] {
                    key_args.swap(1, 2);
                }
                Key::Call(*f, key_args)
            }
            Op::Gep(ty, p, idx) => Key::Gep(*ty, *p, idx.clone()),
            Op::Load(p) => Key::Load(*p),
            _ => return None,
        })
    }

    fn is_counted_scalar(&self, id: u32) -> bool {
        let ty = self.insts[id as usize].ty;
        match &self.types[ty.0 as usize] {
            TypeDef::Void => false,
            TypeDef::Struct(Some(name), _) if name == "dx.types.Handle" => {
                !(gfx_reg_opt() && self.is_bound_handle(id))
            }
            TypeDef::Struct(..) => false,
            _ => true,
        }
    }

    fn is_counted_scalar_with(&self, id: u32, discount_uniform: Option<&[bool]>) -> bool {
        if discount_uniform.is_some_and(|u| u.get(id as usize).copied().unwrap_or(false)) {
            return false;
        }
        self.is_counted_scalar(id)
    }

    /// Wave-uniform integer scalars that reside in SGPRs on AMD (or in low-VGPR
    /// console programs with `native_vgprs < 64`), never occupying thread VGPRs.
    fn wave_uniform_int_scalars(&self) -> Option<Vec<bool>> {
        if self.blocks.is_empty()
            || !(crate::emit::host_is_amd() || self.native_vgprs.is_some_and(|v| v < 64))
        {
            return None;
        }
        let u = self.wave_uniformity();
        let flags: Vec<bool> = (0..self.insts.len())
            .map(|id| {
                let b = u.block_of[id];
                b != usize::MAX
                    && u.uni[id]
                    && self.int_bits(self.insts[id].ty).is_some()
                    && !u.loops_of[b].iter().any(|&l| u.apart[l as usize])
            })
            .collect();
        Some(flags)
    }

    fn is_sinkable_pure(&self, effects: &[Effect], id: u32) -> bool {
        if self.class(effects, id) != Effect::Pure {
            return false;
        }
        match &self.insts[id as usize].op {
            Op::Phi(..) | Op::Load(..) | Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => {
                false
            }
            Op::Extract(V::Inst(src), _) => {
                self.is_host_table_read(*src)
                    || matches!(
                        &self.insts[*src as usize].op,
                        Op::Call(f, _) if self.funcs[*f as usize].name.starts_with("dx.op.cbufferLoadLegacy.")
                    )
            }
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                if name.starts_with("dx.op.loadInput.") {
                    return false;
                }
                if name.starts_with("dx.op.unary.")
                    && args
                        .first()
                        .and_then(|&v| self.int_value(v))
                        .is_some_and(|code| matches!(code, 83..=86))
                {
                    return false;
                }
                true
            }
            _ => true,
        }
    }

    fn is_remat_zero_or_one_cycle(&self, effects: &[Effect], id: u32) -> bool {
        if !self.is_sinkable_pure(effects, id) {
            return false;
        }
        let inst = &self.insts[id as usize];
        match &inst.op {
            Op::Gep(..) => true,
            Op::Cast(
                Cast::Bitcast
                | Cast::Trunc
                | Cast::ZExt
                | Cast::SExt
                | Cast::FpToUi
                | Cast::FpToSi
                | Cast::UiToFp
                | Cast::SiToFp,
                _,
            ) => self.int_bits(inst.ty) != Some(1),
            Op::Bin(Bin::Sub, a, _, _)
                if matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                    && self.float_k(*a) == Some(0.0) =>
            {
                true
            }
            Op::Bin(
                Bin::Add | Bin::Sub | Bin::Or | Bin::And | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                a,
                b,
                _,
            ) if self.int_bits(inst.ty).is_some_and(|bits| bits > 1) => {
                self.int_k(*a).is_some() || self.int_k(*b).is_some()
            }
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                name == "dx.op.binary.i32"
                    && args.len() == 3
                    && args
                        .first()
                        .and_then(|&v| self.int_value(v))
                        .is_some_and(|op| matches!(op, 37..=40))
                    && (self.int_k(args[1]).is_some() || self.int_k(args[2]).is_some())
            }
            _ => false,
        }
    }

    fn is_remat_cheap(&self, effects: &[Effect], id: u32) -> bool {
        if self.is_remat_zero_or_one_cycle(effects, id) {
            return true;
        }
        if !self.is_sinkable_pure(effects, id) {
            return false;
        }
        let inst = &self.insts[id as usize];
        match &inst.op {
            Op::Bin(Bin::Add | Bin::Sub | Bin::Mul, ..)
                if matches!(self.types[inst.ty.0 as usize], TypeDef::Float) =>
            {
                true
            }
            Op::Bin(
                Bin::Add | Bin::Sub | Bin::Or | Bin::And | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                ..,
            ) if self.int_bits(inst.ty).is_some_and(|bits| bits > 1) => true,
            Op::Select(..) if self.int_bits(inst.ty) != Some(1) => true,
            _ => false,
        }
    }

    pub(super) fn is_host_table_or_extract(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Call(..) => self.is_host_table_read(i),
            Op::Extract(V::Inst(src), _) => self.is_host_table_read(*src),
            _ => false,
        }
    }

    fn is_const_cbuf_load(&self, i: u32) -> bool {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        self.funcs[*f as usize]
            .name
            .starts_with("dx.op.cbufferLoadLegacy.")
            && args.get(2).is_some_and(|&idx| self.int_k(idx).is_some())
    }

    pub(super) fn is_pressure_local_op(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                if name == "dx.op.createHandleFromHeap" {
                    return true;
                }
                if name == "dx.op.annotateHandle" {
                    return args
                        .get(1)
                        .is_some_and(|&h| self.call_args(h, "dx.op.createHandleFromHeap").is_some());
                }
                self.is_host_table_read(i)
                    || self.is_const_cbuf_load(i)
                    || self.is_promoted_root_srv_load(i)
            }
            Op::Extract(V::Inst(src), _) => {
                self.is_host_table_read(*src)
                    || self.is_const_cbuf_load(*src)
                    || self.is_promoted_root_srv_load(*src)
            }
            Op::Bin(
                Bin::Add | Bin::Sub | Bin::Or | Bin::And | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                a,
                b,
                _,
            ) => self.int_k(*a).is_some() || self.int_k(*b).is_some(),
            _ => false,
        }
    }

    /// Computes exact cross-block `live_in`, `live_out`, per-block `peak_in_blk`,
    /// and overall peak live scalar/handle count.
    #[cfg(test)]
    fn compute_liveness_info(
        &self,
        tree: &Tree,
    ) -> (Vec<u32>, usize, Vec<u64>, Vec<u64>, Vec<usize>, usize) {
        self.compute_liveness_info_for(tree, None)
    }

    fn compute_liveness_info_for(
        &self,
        tree: &Tree,
        discount_uniform: Option<&[bool]>,
    ) -> (Vec<u32>, usize, Vec<u64>, Vec<u64>, Vec<usize>, usize) {
        let nb = self.blocks.len();
        let ni = self.insts.len();
        let mut def_blk = vec![usize::MAX; ni];
        for &b in &tree.order {
            for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                if self.is_counted_scalar_with(id, discount_uniform) {
                    def_blk[id as usize] = b;
                }
            }
        }
        let mut cross_idx = vec![u32::MAX; ni];
        let mut n_cross = 0u32;
        let mut mark_cross = |id: u32| {
            if def_blk[id as usize] != usize::MAX && cross_idx[id as usize] == u32::MAX {
                cross_idx[id as usize] = n_cross;
                n_cross += 1;
            }
        };
        for &b in &tree.order {
            for &p in &self.blocks[b].phis {
                mark_cross(p);
                if let Op::Phi(incoming) = &self.insts[p as usize].op {
                    for &(v, _) in incoming {
                        if let V::Inst(u) = v {
                            mark_cross(u);
                        }
                    }
                }
            }
            for &id in &self.blocks[b].body {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v
                        && def_blk[u as usize] != b
                    {
                        mark_cross(u);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = self.blocks[b].term
                && def_blk[u as usize] != b
            {
                mark_cross(u);
            }
        }

        // What each block (by place in `tree.order`) does with the cross-block values: the
        // joins it starts with, what it reads before writing it, and what it writes. Kept as
        // lists: as bit sets like the live ones they are nearly all zero, and in a program of
        // 10,000 blocks and 50,000 such values each set is 60 MB to fill and walk.
        let words = (n_cross as usize).div_ceil(64);
        let mut live_in = vec![0u64; nb * words];
        let mut live_out = vec![0u64; nb * words];
        if words > 0 {
            let mut facts = Vec::with_capacity(tree.order.len());
            let mut writes = Vec::with_capacity(n_cross as usize);
            let mut reads = Vec::new();
            // Only the first encounter in a block can add a read to its use set.
            let mut seen = vec![0u32; n_cross as usize];
            for (at, &b) in tree.order.iter().enumerate() {
                let stamp = at as u32 + 1;
                let write_start = writes.len();
                for &p in &self.blocks[b].phis {
                    let ci = cross_idx[p as usize];
                    if ci != u32::MAX {
                        seen[ci as usize] = stamp;
                        writes.push(ci);
                    }
                    if let Op::Phi(incoming) = &self.insts[p as usize].op {
                        for &(v, from) in incoming {
                            if let V::Inst(u) = v {
                                let uci = cross_idx[u as usize];
                                // Seed the fixed edge uses once, only for edges visited
                                // by the backward sweeps. A phi can name a dead predecessor.
                                if uci != u32::MAX
                                    && from < nb
                                    && tree.number[from] != usize::MAX
                                    && self.successors(from).contains(&b)
                                {
                                    live_out[from * words + uci as usize / 64] |= 1 << (uci & 63);
                                }
                            }
                        }
                    }
                }
                let joins_end = writes.len();
                let read_start = reads.len();
                let mut read = |v: V, seen: &mut [u32]| {
                    if let V::Inst(u) = v {
                        let uci = cross_idx[u as usize];
                        if uci != u32::MAX && seen[uci as usize] != stamp {
                            seen[uci as usize] = stamp;
                            reads.push(uci);
                        }
                    }
                };
                for &id in &self.blocks[b].body {
                    for_each_operand(&self.insts[id as usize].op, |v| read(v, &mut seen));
                    let ci = cross_idx[id as usize];
                    if ci != u32::MAX {
                        seen[ci as usize] = stamp;
                        writes.push(ci);
                    }
                }
                if let Some(Term::CondBr(c, _, _)) = self.blocks[b].term {
                    read(c, &mut seen);
                }
                facts.push(BlockFacts {
                    writes: write_start..writes.len(),
                    joins_end,
                    reads: read_start..reads.len(),
                });
            }

            // Visit in the original reverse order for up to 16 sweeps. Skipping a block
            // whose successors haven't changed preserves even a truncated last sweep.
            // Keep each block's own joins out of live_in until propagation finishes.
            let mut entering = vec![0u64; words];
            let mut clock = 0u32;
            let mut visited = vec![0u32; nb];
            let mut grown = vec![0u32; nb];
            for _ in 0..16 {
                let before = clock;
                for (&b, fact) in tree.order.iter().zip(&facts).rev() {
                    let succs = super::successors(self.blocks[b].term);
                    if visited[b] != 0 && succs.iter().all(|&s| grown[s] < visited[b]) {
                        continue;
                    }
                    clock += 1;
                    visited[b] = clock;
                    let row = b * words..(b + 1) * words;
                    let out = &mut live_out[row.clone()];
                    // Successor inputs only grow from zero under fixed kills and uses.
                    // Retain the phi seeds and previous unions, including on self-edges.
                    for &s in succs.iter() {
                        for (o, &i) in out.iter_mut().zip(&live_in[s * words..(s + 1) * words]) {
                            *o |= i;
                        }
                    }
                    entering.copy_from_slice(out);
                    for &ci in &writes[fact.writes.clone()] {
                        entering[ci as usize / 64] &= !(1 << (ci & 63));
                    }
                    for &ci in &reads[fact.reads.clone()] {
                        entering[ci as usize / 64] |= 1 << (ci & 63);
                    }
                    let known = &mut live_in[row];
                    if *known != *entering {
                        known.copy_from_slice(&entering);
                        clock += 1;
                        grown[b] = clock;
                    }
                }
                if clock == before {
                    break;
                }
            }
            for (&b, fact) in tree.order.iter().zip(&facts) {
                for &ci in &writes[fact.writes.start..fact.joins_end] {
                    live_in[b * words + ci as usize / 64] |= 1 << (ci & 63);
                }
            }
        }

        let effects = self.effects();
        let mut peak = 0usize;
        let mut peak_in_blk = vec![0usize; nb];
        let mut live_cross = vec![0u64; words];
        // The values of one block alone that are live: those stamped with its place + 1.
        let mut live_local = vec![0u32; ni];
        for (at, &b) in tree.order.iter().enumerate() {
            let stamp = at as u32 + 1;
            let mut local_cnt = 0usize;
            let mut cross_cnt = 0usize;
            if words > 0 {
                let bb = b * words;
                for w in 0..words {
                    live_cross[w] = live_out[bb + w];
                    cross_cnt += live_cross[w].count_ones() as usize;
                }
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = self.blocks[b].term
                && def_blk[u as usize] != usize::MAX
            {
                let ci = cross_idx[u as usize];
                if ci != u32::MAX {
                    let w = (ci as usize) / 64;
                    let bit = 1u64 << (ci & 63);
                    if live_cross[w] & bit == 0 {
                        live_cross[w] |= bit;
                        cross_cnt += 1;
                    }
                } else {
                    live_local[u as usize] = stamp;
                    local_cnt += 1;
                }
            }
            let mut b_peak = cross_cnt + local_cnt;
            for &id in self.blocks[b].body.iter().rev() {
                let mut was_live = false;
                if def_blk[id as usize] != usize::MAX {
                    let ci = cross_idx[id as usize];
                    if ci != u32::MAX {
                        let w = (ci as usize) / 64;
                        let bit = 1u64 << (ci & 63);
                        if live_cross[w] & bit != 0 {
                            live_cross[w] &= !bit;
                            cross_cnt -= 1;
                            was_live = true;
                        }
                    } else if live_local[id as usize] == stamp {
                        live_local[id as usize] = 0;
                        local_cnt -= 1;
                        was_live = true;
                    }
                }
                if !was_live && !self.has_effect(&effects, id) {
                    continue;
                }
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v
                        && def_blk[u as usize] != usize::MAX
                    {
                        let ci = cross_idx[u as usize];
                        if ci != u32::MAX {
                            let w = (ci as usize) / 64;
                            let bit = 1u64 << (ci & 63);
                            if live_cross[w] & bit == 0 {
                                live_cross[w] |= bit;
                                cross_cnt += 1;
                            }
                        } else if live_local[u as usize] != stamp {
                            live_local[u as usize] = stamp;
                            local_cnt += 1;
                        }
                    }
                });
                b_peak = b_peak.max(cross_cnt + local_cnt);
            }
            peak_in_blk[b] = b_peak;
            peak = peak.max(b_peak);
        }
        (cross_idx, words, live_in, live_out, peak_in_blk, peak)
    }

    pub(super) fn peak_live_scalars(&self) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let tree = self.dominator_tree();
        let uniform_ints = self.wave_uniform_int_scalars();
        self.compute_liveness_info_for(&tree, uniform_ints.as_deref()).5
    }

    fn descriptor_op(&self, i: u32, index_kinds: &[u8]) -> Option<(bool, Option<V>)> {
        // Never unify or move a heap-index expression that feeds a non-uniform
        // handle (AMD `getDimensions` separation invariant).
        if index_kinds[i as usize] & NON_UNIFORM_INDEX != 0 {
            return None;
        }
        let inst = &self.insts[i as usize];
        let helper = Some((false, None));
        let target = Some((true, None));
        match &inst.op {
            Op::Bin(Bin::Add | Bin::Sub | Bin::Mul | Bin::And | Bin::Or | Bin::Xor, ..)
                if self.int_bits(inst.ty).is_some() =>
            {
                helper
            }
            Op::Bin(Bin::Shl | Bin::LShr | Bin::AShr, _, amount, _)
                if self
                    .int_k(*amount)
                    .is_some_and(|(bits, k)| k < u64::from(bits)) =>
            {
                helper
            }
            Op::Cast(Cast::Bitcast | Cast::Trunc | Cast::ZExt | Cast::SExt, _)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..) => helper,
            Op::Call(f, args) => match (self.funcs[*f as usize].name.as_str(), &args[..]) {
                (
                    "dx.op.rawBufferLoad.f32" | "dx.op.rawBufferLoad.i32",
                    [_, h, at, unused, load_mask, _],
                ) if self.undef_value(*unused) && at != unused => {
                    let slot = self.host_table_slot(*h)?;
                    let safe = if slot == SLOT_TABLES {
                        matches!(self.int_k(*load_mask), Some((8, 1 | 3 | 7 | 15)))
                            && self.fixed_table_offset(*at)
                    } else {
                        let lanes = self.int_k(*load_mask)?.1.count_ones();
                        lanes > 0
                            && self.unsigned_max(*at, 32, 8)
                                <= 4 * u64::from(SLOT_STRIDES_COUNT - lanes)
                    };
                    safe.then_some((true, Some(*unused)))
                }
                ("dx.op.cbufferLoadLegacy.i32", _) if self.userdata_row(V::Inst(i)) => helper,
                ("dx.op.createHandleFromBinding", [_, _, index, uniform])
                    if self.int_k(*index).is_some() && self.int_k(*uniform) == Some((1, 0)) =>
                {
                    helper
                }
                ("dx.op.binary.i32", [opcode, _, _])
                    if matches!(self.int_k(*opcode), Some((32, 37..=40))) =>
                {
                    helper
                }
                ("dx.op.createHandleFromHeap", [_, _, _, uniform])
                    if self.int_k(*uniform) == Some((1, 0)) =>
                {
                    target
                }
                ("dx.op.annotateHandle", [_, handle, _]) => Some((
                    self.call_args(*handle, "dx.op.createHandleFromHeap")
                        .is_some(),
                    None,
                )),
                _ => None,
            },
            _ => None,
        }
    }

    fn count_invariant_heap_handles(&self) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let index_kinds = self.heap_index_kinds();
        let tree = self.dominator_tree();
        let mut keys: HashMap<Key, usize> = HashMap::new();
        let mut values: Vec<u32> = Vec::new();
        let mut numbers = vec![None::<usize>; self.insts.len()];
        let mut heap_handles = 0usize;
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                let Some((_, unused)) = self.descriptor_op(i, &index_kinds) else {
                    continue;
                };
                let mut canonical = self.insts[i as usize].clone();
                let mut invariant = true;
                map_operands(&mut canonical.op, |v| match v {
                    V::Const(_) if !self.undef_value(v) || Some(v) == unused => v,
                    V::Inst(j) if numbers[j as usize].is_some() => {
                        V::Inst(values[numbers[j as usize].unwrap()])
                    }
                    _ => {
                        invariant = false;
                        v
                    }
                });
                if !invariant {
                    continue;
                }
                let Some(key) = self.key_of(&canonical) else {
                    continue;
                };
                let n = *keys.entry(key).or_insert_with(|| {
                    let n = values.len();
                    values.push(i);
                    if let Op::Call(f, _) = self.insts[i as usize].op
                        && self.funcs[f as usize].name == "dx.op.createHandleFromHeap"
                    {
                        heap_handles += 1;
                    }
                    n
                });
                numbers[i as usize] = Some(n);
            }
        }
        heap_handles
    }

    /// Resolves `OptProfile` (including `Auto` pressure classification) into
    /// concrete per-pass register-pressure policy.
    pub(super) fn opt_config_for(
        &self,
        passes: u32,
        profile: crate::emit::by_hash::OptProfile,
    ) -> OptConfig {
        use crate::emit::by_hash::OptProfile;
        let resolved = match profile {
            OptProfile::Auto => {
                const HIGH_PRESSURE_LIVE: usize = 64;
                const HIGH_PRESSURE_INV_HANDLES: usize = 10;
                const VERY_HIGH_PRESSURE_LIVE: usize = 84;
                const LOW_PRESSURE_WIDE_MAX: usize = 56;
                if passes & (super::DEAD | super::REUSE | super::LICM | super::FIXED) != 0
                    && !self.blocks.is_empty()
                {
                    let low_native_vgprs = self.native_vgprs.is_some_and(|v| v < 64);
                    let peak = self.peak_live_scalars();
                    let effective_peak = match self.native_vgprs {
                        Some(v) if v < 64 => peak.min(v as usize),
                        _ => peak,
                    };
                    let inv = self.count_invariant_heap_handles();
                    if !low_native_vgprs
                        && (effective_peak >= VERY_HIGH_PRESSURE_LIVE
                            || (effective_peak >= HIGH_PRESSURE_LIVE
                                && inv >= HIGH_PRESSURE_INV_HANDLES))
                    {
                        OptProfile::Balanced
                    } else if effective_peak < LOW_PRESSURE_WIDE_MAX {
                        OptProfile::WideLoads
                    } else {
                        OptProfile::Standard
                    }
                } else {
                    OptProfile::Standard
                }
            }
            other => other,
        };
        if profile == OptProfile::Auto && resolved == OptProfile::Balanced && self.gfx_reg() {
            return OptConfig {
                sink_remat: SinkRematMode::CrossBlockAndRemat,
                ..self.opt_config_of(resolved)
            };
        }
        self.opt_config_of(resolved)
    }

    fn opt_config_of(&self, resolved: crate::emit::by_hash::OptProfile) -> OptConfig {
        use crate::emit::by_hash::OptProfile;
        match resolved {
            OptProfile::Auto | OptProfile::Standard => OptConfig {
                cse: CseScope::AllCrossBlock,
                dom_loads: true,
                licm: LicmMode::Full,
                descriptors: DescMode::Full,
                sink_remat: SinkRematMode::None,
                wide_shifted_loads: false,
            },
            OptProfile::WideLoads => OptConfig {
                cse: CseScope::AllCrossBlock,
                dom_loads: true,
                licm: LicmMode::Full,
                descriptors: DescMode::Full,
                sink_remat: SinkRematMode::None,
                wide_shifted_loads: true,
            },
            OptProfile::Balanced => OptConfig {
                cse: CseScope::LocalPressureOps,
                dom_loads: false,
                licm: LicmMode::CappedHeader12,
                descriptors: DescMode::CappedLoop4_2,
                sink_remat: SinkRematMode::None,
                wide_shifted_loads: false,
            },
            OptProfile::Aggressive => OptConfig {
                cse: CseScope::AllBlockLocal,
                dom_loads: false,
                licm: LicmMode::None,
                descriptors: DescMode::None,
                sink_remat: SinkRematMode::None,
                wide_shifted_loads: false,
            },
            OptProfile::NoFixed => OptConfig {
                cse: CseScope::NoFixedCrossBlock,
                dom_loads: false,
                licm: LicmMode::Full,
                descriptors: DescMode::None,
                sink_remat: SinkRematMode::None,
                wide_shifted_loads: false,
            },
            OptProfile::NoHoist => OptConfig {
                cse: CseScope::AllCrossBlock,
                dom_loads: true,
                licm: LicmMode::None,
                descriptors: DescMode::None,
                sink_remat: SinkRematMode::None,
                wide_shifted_loads: false,
            },
            OptProfile::RematOnly => OptConfig {
                cse: CseScope::AllCrossBlock,
                dom_loads: true,
                licm: LicmMode::Full,
                descriptors: DescMode::Full,
                sink_remat: SinkRematMode::CrossBlockAndRemat,
                wide_shifted_loads: false,
            },
            OptProfile::BalancedRemat => OptConfig {
                cse: CseScope::LocalPressureOps,
                dom_loads: false,
                licm: LicmMode::CappedHeader12,
                descriptors: DescMode::CappedLoop4_2,
                sink_remat: SinkRematMode::CrossBlockAndRemat,
                wide_shifted_loads: false,
            },
            OptProfile::BalancedSinkRemat => OptConfig {
                cse: CseScope::LocalPressureOps,
                dom_loads: false,
                licm: LicmMode::CappedHeader12,
                descriptors: DescMode::CappedLoop4_2,
                sink_remat: SinkRematMode::CrossBlockRematAndIntraBlock,
                wide_shifted_loads: false,
            },
            OptProfile::AggressiveRemat => OptConfig {
                cse: CseScope::AllBlockLocal,
                dom_loads: false,
                licm: LicmMode::None,
                descriptors: DescMode::None,
                sink_remat: SinkRematMode::CrossBlockAndRemat,
                wide_shifted_loads: false,
            },
            OptProfile::AggressiveSinkRemat => OptConfig {
                cse: CseScope::AllBlockLocal,
                dom_loads: false,
                licm: LicmMode::None,
                descriptors: DescMode::None,
                sink_remat: SinkRematMode::CrossBlockRematAndIntraBlock,
                wide_shifted_loads: false,
            },
            OptProfile::NoHoistRemat => OptConfig {
                cse: CseScope::AllCrossBlock,
                dom_loads: true,
                licm: LicmMode::None,
                descriptors: DescMode::None,
                sink_remat: SinkRematMode::CrossBlockAndRemat,
                wide_shifted_loads: false,
            },
            OptProfile::NoFixedRemat => OptConfig {
                cse: CseScope::NoFixedCrossBlock,
                dom_loads: false,
                licm: LicmMode::Full,
                descriptors: DescMode::None,
                sink_remat: SinkRematMode::CrossBlockAndRemat,
                wide_shifted_loads: false,
            },
            OptProfile::BalancedWide => OptConfig {
                cse: CseScope::LocalPressureOps,
                dom_loads: false,
                licm: LicmMode::CappedHeader12,
                descriptors: DescMode::CappedLoop4_2,
                sink_remat: SinkRematMode::None,
                wide_shifted_loads: true,
            },
            OptProfile::BalancedRematWide => OptConfig {
                cse: CseScope::LocalPressureOps,
                dom_loads: false,
                licm: LicmMode::CappedHeader12,
                descriptors: DescMode::CappedLoop4_2,
                sink_remat: SinkRematMode::CrossBlockAndRemat,
                wide_shifted_loads: true,
            },
            OptProfile::BalancedSinkRematWide => OptConfig {
                cse: CseScope::LocalPressureOps,
                dom_loads: false,
                licm: LicmMode::CappedHeader12,
                descriptors: DescMode::CappedLoop4_2,
                sink_remat: SinkRematMode::CrossBlockRematAndIntraBlock,
                wide_shifted_loads: true,
            },
            OptProfile::NoHoistWide => OptConfig {
                cse: CseScope::AllCrossBlock,
                dom_loads: true,
                licm: LicmMode::None,
                descriptors: DescMode::None,
                sink_remat: SinkRematMode::None,
                wide_shifted_loads: true,
            },
            OptProfile::AggressiveSinkRematWide => OptConfig {
                cse: CseScope::AllBlockLocal,
                dom_loads: false,
                licm: LicmMode::None,
                descriptors: DescMode::None,
                sink_remat: SinkRematMode::CrossBlockRematAndIntraBlock,
                wide_shifted_loads: true,
            },
            OptProfile::LoopOnlyDesc => OptConfig {
                cse: CseScope::AllCrossBlock,
                dom_loads: true,
                licm: LicmMode::Full,
                descriptors: DescMode::LoopOnly,
                sink_remat: SinkRematMode::None,
                wide_shifted_loads: false,
            },
            OptProfile::LoopOnlyDescWide => OptConfig {
                cse: CseScope::AllCrossBlock,
                dom_loads: true,
                licm: LicmMode::Full,
                descriptors: DescMode::LoopOnly,
                sink_remat: SinkRematMode::None,
                wide_shifted_loads: true,
            },
        }
    }

    /// Value-numbers draw-invariant host-table and uniform heap-handle expressions
    /// across the function and places them in the common dominator outside loops.
    pub(super) fn place_descriptors(&mut self, mode: DescMode) {
        if mode == DescMode::None || self.blocks.is_empty() {
            return;
        }
        let loop_only = mode != DescMode::Full;
        let high_pressure = mode == DescMode::CappedLoop4_2;
        let index_kinds = self.heap_index_kinds();
        let tree = self.dominator_tree();
        let preheader = tree.loop_preheaders();
        let outside_loops = |mut b: usize| {
            while let Some(p) = preheader[b] {
                b = p;
            }
            b
        };
        let mut keys = HashMap::new();
        let mut values = Vec::<DescriptorValue>::new();
        let mut in_loop_uses = Vec::<u32>::new();
        let mut numbers = vec![None::<usize>; self.insts.len()];
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                let Some((target, unused)) = self.descriptor_op(i, &index_kinds) else {
                    continue;
                };
                let mut canonical = self.insts[i as usize].clone();
                let mut invariant = true;
                map_operands(&mut canonical.op, |v| match v {
                    V::Const(_) if !self.undef_value(v) || Some(v) == unused => v,
                    V::Inst(j) if numbers[j as usize].is_some() => {
                        V::Inst(values[numbers[j as usize].unwrap()].inst)
                    }
                    _ => {
                        invariant = false;
                        v
                    }
                });
                if !invariant {
                    continue;
                }
                let Some(key) = self.key_of(&canonical) else {
                    continue;
                };
                let n = *keys.entry(key).or_insert_with(|| {
                    let n = values.len();
                    values.push(DescriptorValue {
                        inst: i,
                        common: b,
                        move_to: None,
                        across_blocks: false,
                    });
                    in_loop_uses.push(0);
                    n
                });
                numbers[i as usize] = Some(n);
                let value = &mut values[n];
                value.across_blocks |= b != value.common;
                value.common = tree.common(b, value.common);
                if preheader[b].is_some() {
                    in_loop_uses[n] += 1;
                }
                if target && ((!loop_only && value.across_blocks) || preheader[b].is_some()) {
                    value.move_to = Some(value.common);
                }
            }
        }

        if high_pressure {
            const MAX_TOTAL_LOOP_HANDLES: usize = 4;
            const MAX_TOTAL_LOOP_SHIFTS: usize = 2;
            let mut heap_all: Vec<(u32, usize)> = Vec::new();
            let mut shift_all: Vec<(u32, usize)> = Vec::new();
            for (n, value) in values.iter_mut().enumerate() {
                if value.move_to.is_none() {
                    continue;
                }
                if let Op::Call(f, ref args) = self.insts[value.inst as usize].op {
                    let name = self.funcs[f as usize].name.as_str();
                    if name == "dx.op.createHandleFromHeap" {
                        heap_all.push((in_loop_uses[n], n));
                    } else if matches!(name, "dx.op.rawBufferLoad.i32" | "dx.op.rawBufferLoad.f32")
                        && let Some(slot) = args.get(1).and_then(|&h| self.host_table_slot(h))
                    {
                        if slot == SLOT_TABLES {
                            value.move_to = None;
                        } else {
                            shift_all.push((in_loop_uses[n], n));
                        }
                    }
                }
            }
            heap_all.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            for &(_, n) in heap_all.iter().skip(MAX_TOTAL_LOOP_HANDLES) {
                values[n].move_to = None;
            }
            shift_all.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            for &(_, n) in shift_all.iter().skip(MAX_TOTAL_LOOP_SHIFTS) {
                values[n].move_to = None;
            }
            for n in 0..values.len() {
                if values[n].move_to.is_none() {
                    continue;
                }
                if let Op::Call(f, ref args) = self.insts[values[n].inst as usize].op
                    && self.funcs[f as usize].name == "dx.op.annotateHandle"
                    && let Some(&V::Inst(h)) = args.get(1)
                    && let Some(hn) = numbers[h as usize]
                    && values[hn].move_to.is_none()
                {
                    values[n].move_to = None;
                }
            }
        }

        for n in (0..values.len()).rev() {
            let value = &values[n];
            if value.move_to.is_none() {
                continue;
            }
            let i = value.inst;
            let at = outside_loops(value.common);
            values[n].move_to = Some(at);
            for_each_operand(&self.insts[i as usize].op, |v| {
                if let V::Inst(op_id) = v {
                    let operand = &mut values[numbers[op_id as usize].expect("invariant operand")];
                    operand.common = tree.common(operand.common, at);
                    operand.move_to = Some(operand.common);
                }
            });
        }
        if values.iter().all(|v| v.move_to.is_none()) {
            return;
        }

        let mut prefix = vec![Vec::new(); self.blocks.len()];
        let mut repl = vec![None; self.insts.len()];
        for value in &values {
            if let Some(b) = value.move_to {
                prefix[b].push(value.inst);
            }
        }
        for &b in &tree.order {
            let mut body = std::mem::take(&mut prefix[b]);
            for i in self.blocks[b].body.drain(..) {
                if let Some(n) = numbers[i as usize]
                    && values[n].move_to.is_some()
                {
                    if values[n].inst != i {
                        repl[i as usize] = Some(V::Inst(values[n].inst));
                    }
                } else {
                    body.push(i);
                }
            }
            self.blocks[b].body = body;
        }
        self.rewrite_values(&repl);
    }

    /// Register-lifetime compression:
    /// 1. Cross-block zero-cost sinking of pure ops to the LCA of their uses.
    /// 2. Selective rematerialization of cheap ops across high-pressure blocks.
    /// 3. Intra-block sink-to-first-use across large blocks.
    pub(super) fn sink_and_rematerialize(&mut self, mode: SinkRematMode) {
        if mode == SinkRematMode::None || self.blocks.is_empty() {
            return;
        }
        const SINK_THRESHOLD: usize = 48;
        const REMAT_THRESHOLD: usize = 64;
        let tree = self.dominator_tree();
        let uniform_ints = self.wave_uniform_int_scalars();
        let first = self.compute_liveness_info_for(&tree, uniform_ints.as_deref());
        if first.5 < SINK_THRESHOLD {
            return;
        }
        // (the first pass below starts from the same program)
        let mut first = Some(first);
        let loop_depth = self.loop_depths(&tree);
        let effects = self.effects();

        // Phase 1: Cross-block zero-cost code sinking (up to 4 passes for chains).
        for _ in 0..4 {
            let (cross_idx, words, live_in, _, peak_in_blk, _) = first
                .take()
                .unwrap_or_else(|| self.compute_liveness_info_for(&tree, uniform_ints.as_deref()));
            let nb = self.blocks.len();
            let ni = self.insts.len();
            let mut lca = vec![usize::MAX; ni];
            let mut add_use = |v: V, ub: usize| {
                if let V::Inst(u) = v {
                    let cur = lca[u as usize];
                    lca[u as usize] = if cur == usize::MAX {
                        ub
                    } else {
                        tree.common(cur, ub)
                    };
                }
            };
            for &b in &tree.order {
                for &p in &self.blocks[b].phis {
                    if let Op::Phi(incoming) = &self.insts[p as usize].op {
                        for &(v, from) in incoming {
                            add_use(v, from);
                        }
                    }
                }
                for &id in &self.blocks[b].body {
                    for_each_operand(&self.insts[id as usize].op, |v| add_use(v, b));
                }
                if let Some(Term::CondBr(v, _, _)) = self.blocks[b].term {
                    add_use(v, b);
                }
            }

            let mut sunk_to = vec![usize::MAX; ni];
            let mut prefix: Vec<Vec<u32>> = vec![Vec::new(); nb];
            let mut any_sunk = false;
            for &b in &tree.order {
                for &id in &self.blocks[b].body {
                    let dst = lca[id as usize];
                    if dst == usize::MAX
                        || dst == b
                        || !Self::dominates(&tree.idom, b, dst)
                        || !self.is_sinkable_pure(&effects, id)
                    {
                        continue;
                    }
                    let into_deeper_loop = loop_depth[dst] > loop_depth[b];
                    if into_deeper_loop
                        && !(peak_in_blk[dst] >= REMAT_THRESHOLD
                            && self.is_remat_zero_or_one_cycle(&effects, id))
                    {
                        continue;
                    }
                    let mut new_live = 0usize;
                    let mut seen = [u32::MAX; 4];
                    let mut n_seen = 0usize;
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(u) = v
                            && self.is_counted_scalar_with(u, uniform_ints.as_deref())
                            && !seen[..n_seen].contains(&u)
                        {
                            if n_seen < seen.len() {
                                seen[n_seen] = u;
                                n_seen += 1;
                            }
                            let already_live = if words > 0 {
                                let uci = cross_idx[u as usize];
                                uci != u32::MAX
                                    && (live_in[dst * words + (uci as usize) / 64]
                                        & (1u64 << (uci & 63)))
                                        != 0
                            } else {
                                false
                            };
                            if !already_live {
                                new_live += 1;
                            }
                        }
                    });
                    let max_new = if !self.is_counted_scalar_with(id, uniform_ints.as_deref())
                        || into_deeper_loop
                    {
                        0
                    } else {
                        1
                    };
                    if new_live <= max_new {
                        sunk_to[id as usize] = dst;
                        prefix[dst].push(id);
                        any_sunk = true;
                    }
                }
            }
            if !any_sunk {
                break;
            }
            for &b in &tree.order {
                let mut new_body = std::mem::take(&mut prefix[b]);
                for id in self.blocks[b].body.drain(..) {
                    if sunk_to[id as usize] == usize::MAX {
                        new_body.push(id);
                    }
                }
                self.blocks[b].body = new_body;
            }
        }

        // Phase 2: Selective rematerialization of cheap ops across high-pressure blocks.
        for _ in 0..2 {
            let uniform_ints = self.wave_uniform_int_scalars();
            let (cross_idx, words, live_in, _, peak_in_blk, cur_peak) =
                self.compute_liveness_info_for(&tree, uniform_ints.as_deref());
            if cur_peak < REMAT_THRESHOLD || words == 0 {
                break;
            }
            let ni = self.insts.len();
            let nb = self.blocks.len();
            let mut used_in_phi = vec![false; ni];
            let mut use_blocks: Vec<Vec<usize>> = vec![Vec::new(); ni];
            for &b in &tree.order {
                for &p in &self.blocks[b].phis {
                    if let Op::Phi(incoming) = &self.insts[p as usize].op {
                        for &(v, _) in incoming {
                            if let V::Inst(u) = v {
                                used_in_phi[u as usize] = true;
                            }
                        }
                    }
                }
                for &id in &self.blocks[b].body {
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(u) = v {
                            let blks = &mut use_blocks[u as usize];
                            if blks.last() != Some(&b) {
                                blks.push(b);
                            }
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(u), _, _)) = self.blocks[b].term {
                    let blks = &mut use_blocks[u as usize];
                    if blks.last() != Some(&b) {
                        blks.push(b);
                    }
                }
            }

            let mut remat_prefix: Vec<Vec<u32>> = vec![Vec::new(); nb];
            let mut per_blk_repl: FxHashMap<(usize, u32), V> = FxHashMap::default();
            for &b in &tree.order {
                for &id in &self.blocks[b].body {
                    if used_in_phi[id as usize]
                        || uniform_ints
                            .as_deref()
                            .is_some_and(|u| u.get(id as usize).copied().unwrap_or(false))
                        || !self.is_remat_cheap(&effects, id)
                    {
                        continue;
                    }
                    let uci = cross_idx[id as usize];
                    if uci == u32::MAX {
                        continue;
                    }
                    let is_tiny = self.is_remat_zero_or_one_cycle(&effects, id);
                    let max_clones = if is_tiny { 48 } else { 12 };
                    let ubs = &use_blocks[id as usize];
                    let other_ubs: Vec<usize> = ubs.iter().copied().filter(|&ub| ub != b).collect();
                    if other_ubs.is_empty() || other_ubs.len() > max_clones {
                        continue;
                    }
                    let uw = (uci as usize) / 64;
                    let ubit = 1u64 << (uci & 63);
                    let hits_high = tree.order.iter().any(|&x| {
                        peak_in_blk[x] >= REMAT_THRESHOLD && (live_in[x * words + uw] & ubit) != 0
                    });
                    if !hits_high {
                        continue;
                    }
                    let ok = other_ubs.iter().all(|&ub| {
                        if loop_depth[ub] > loop_depth[b]
                            && !(is_tiny && peak_in_blk[ub] >= REMAT_THRESHOLD)
                        {
                            return false;
                        }
                        let mut ops_live = true;
                        for_each_operand(&self.insts[id as usize].op, |v| {
                            if let V::Inst(op) = v
                                && self.is_counted_scalar_with(op, uniform_ints.as_deref())
                            {
                                let oci = cross_idx[op as usize];
                                if oci == u32::MAX
                                    || (live_in[ub * words + (oci as usize) / 64]
                                        & (1u64 << (oci & 63)))
                                        == 0
                                {
                                    ops_live = false;
                                }
                            }
                        });
                        ops_live
                    });
                    if !ok {
                        continue;
                    }
                    let template = self.insts[id as usize].clone();
                    for ub in other_ubs {
                        let clone_id = self.insts.len() as u32;
                        self.insts.push(template.clone());
                        remat_prefix[ub].push(clone_id);
                        per_blk_repl.insert((ub, id), V::Inst(clone_id));
                    }
                }
            }
            if per_blk_repl.is_empty() {
                break;
            }
            for &b in &tree.order {
                let mut pref = std::mem::take(&mut remat_prefix[b]);
                if !pref.is_empty() {
                    for &cid in &pref {
                        map_operands(&mut self.insts[cid as usize].op, |v| {
                            if let V::Inst(u) = v
                                && let Some(&r) = per_blk_repl.get(&(b, u))
                            {
                                r
                            } else {
                                v
                            }
                        });
                    }
                    for &id in &self.blocks[b].body {
                        map_operands(&mut self.insts[id as usize].op, |v| {
                            if let V::Inst(u) = v
                                && let Some(&r) = per_blk_repl.get(&(b, u))
                            {
                                r
                            } else {
                                v
                            }
                        });
                    }
                    if let Some(Term::CondBr(V::Inst(u), t, f)) = self.blocks[b].term
                        && let Some(&r) = per_blk_repl.get(&(b, u))
                    {
                        self.blocks[b].term = Some(Term::CondBr(r, t, f));
                    }
                    pref.append(&mut self.blocks[b].body);
                    self.blocks[b].body = pref;
                }
            }
        }

        // Phase 3: Zero-cost intra-block sink-to-first-use across large blocks.
        if mode != SinkRematMode::CrossBlockRematAndIntraBlock {
            return;
        }
        let uniform_ints = self.wave_uniform_int_scalars();
        let (cross_idx, words, _, live_out, _, _) =
            self.compute_liveness_info_for(&tree, uniform_ints.as_deref());
        let effects = self.effects();
        for &b in &tree.order {
            if self.blocks[b].body.len() < 12 {
                continue;
            }
            let mut body = std::mem::take(&mut self.blocks[b].body);
            let term_use = match self.blocks[b].term {
                Some(Term::CondBr(V::Inst(u), _, _)) => Some(u),
                _ => None,
            };
            let mut idx = body.len();
            while idx > 0 {
                idx -= 1;
                let id = body[idx];
                if !self.is_sinkable_pure(&effects, id) {
                    continue;
                }
                let mut first_use = None;
                for (pos, &other) in body.iter().enumerate().skip(idx + 1) {
                    let mut uses_id = false;
                    for_each_operand(&self.insts[other as usize].op, |v| {
                        if v == V::Inst(id) {
                            uses_id = true;
                        }
                    });
                    if uses_id {
                        first_use = Some(pos);
                        break;
                    }
                }
                let target = match first_use {
                    Some(pos) => pos,
                    None => {
                        let used_after = term_use == Some(id)
                            || (words > 0
                                && cross_idx[id as usize] != u32::MAX
                                && (live_out[b * words + (cross_idx[id as usize] as usize) / 64]
                                    & (1u64 << (cross_idx[id as usize] & 63)))
                                    != 0);
                        if used_after {
                            body.len()
                        } else {
                            continue;
                        }
                    }
                };
                if target <= idx + 1 {
                    continue;
                }
                let mut killed = 0usize;
                let mut seen = [u32::MAX; 4];
                let mut n_seen = 0usize;
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v
                        && self.is_counted_scalar_with(u, uniform_ints.as_deref())
                        && !seen[..n_seen].contains(&u)
                    {
                        if n_seen < seen.len() {
                            seen[n_seen] = u;
                            n_seen += 1;
                        }
                        let live_later = term_use == Some(u)
                            || (words > 0
                                && (u as usize) < cross_idx.len()
                                && cross_idx[u as usize] != u32::MAX
                                && (live_out[b * words + (cross_idx[u as usize] as usize) / 64]
                                    & (1u64 << (cross_idx[u as usize] & 63)))
                                    != 0)
                            || body[idx + 1..].iter().any(|&other| {
                                let mut found = false;
                                for_each_operand(&self.insts[other as usize].op, |ov| {
                                    if ov == V::Inst(u) {
                                        found = true;
                                    }
                                });
                                found
                            });
                        if !live_later {
                            killed += 1;
                        }
                    }
                });
                let max_killed =
                    if self.is_counted_scalar_with(id, uniform_ints.as_deref()) { 1 } else { 0 };
                if killed <= max_killed {
                    let moved = body.remove(idx);
                    body.insert(target - 1, moved);
                }
            }
            self.blocks[b].body = body;
        }
    }

    fn schedule_room(peak: usize) -> bool {
        [40, 48, 64, 80]
            .into_iter()
            .find(|&limit| limit >= peak)
            .is_some_and(|limit| peak + 5 <= limit)
    }

    fn cheap_integer(&self, id: u32) -> bool {
        let inst = &self.insts[id as usize];
        match inst.op {
            Op::Bin(
                Bin::Add | Bin::Sub | Bin::Or | Bin::And | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                ..,
            ) => self.int_bits(inst.ty) == Some(32),
            Op::Cmp(_, a, _) => self.int_bits(self.type_of(a)) == Some(32),
            _ => false,
        }
    }

    /// Moves values that wait over slow reads down past them in heavy pixel programs
    /// ([`Self::sink_past_reads`]), splits long-lived cheap integer lifetimes in
    /// high-pressure blocks and pulls pure SRV/texture loads earlier across ALU when
    /// register headroom allows.
    pub(super) fn relieve_pressure(&mut self, remat: bool, schedule: bool) {
        if self.blocks.is_empty() {
            return;
        }
        let tree = self.dominator_tree();
        let mut uniform_ints = self.wave_uniform_int_scalars();
        let mut live = self.compute_liveness_info_for(&tree, uniform_ints.as_deref());
        // First, on the blocks as they are: what follows only reorders inside a block.
        if remat && cross_block_remat_opt() {
            self.remat_across_bottlenecks(&tree, &mut uniform_ints, &mut live);
        }
        let (cross_idx, words, _, live_out, mut peaks, peak) = live;
        if remat && self.splits_at_reads(peak) {
            let effects = self.effects();
            let index_kinds = self.heap_index_kinds();
            let mut changed = false;
            for &b in &tree.order {
                if self.blocks[b].body.len() < 12 {
                    continue;
                }
                // (a reorder inside a block changes nothing of what leaves it)
                changed |=
                    self.sink_past_reads(b, &effects, &index_kinds, uniform_ints.as_deref(), |u| {
                        let ci = cross_idx[u as usize];
                        ci != u32::MAX
                            && live_out[b * words + ci as usize / 64] & (1 << (ci & 63)) != 0
                    });
            }
            if changed {
                peaks = self.compute_liveness_info_for(&tree, uniform_ints.as_deref()).4;
            }
        }
        for &b in &tree.order {
            if self.blocks[b].body.len() < 12 {
                continue;
            }
            if remat && peaks[b] >= 48 {
                self.split_integer_lifetime(b, 24, uniform_ints.as_deref());
            }
            if schedule && Self::schedule_room(peaks[b]) {
                self.schedule_read_window(b, 12);
            }
        }
    }

    fn split_integer_lifetime(&mut self, b: usize, min_gap: usize, uniform_ints: Option<&[bool]>) {
        let body = std::mem::take(&mut self.blocks[b].body);
        let mut last = FxHashMap::default();
        let mut pinned = HashSet::new();
        let mut out = Vec::with_capacity(body.len());
        for (pos, &id) in body.iter().enumerate() {
            for_each_operand(&self.insts[id as usize].op, |v| {
                last.insert(v, pos);
            });
        }
        let mut previous = FxHashMap::default();
        for (pos, id) in body.into_iter().enumerate() {
            let mut operands = Vec::new();
            for_each_operand(&self.insts[id as usize].op, |v| {
                if let V::Inst(_) = v {
                    operands.push(v);
                }
            });
            for v in operands {
                let V::Inst(src) = v else { continue };
                let Some(prev) = previous.insert(v, pos) else {
                    continue;
                };
                if pos - prev < min_gap
                    || last[&v] != pos
                    || pinned.contains(&v)
                    || uniform_ints.is_some_and(|u| u.get(src as usize).copied().unwrap_or(false))
                    || !self.cheap_integer(src)
                {
                    continue;
                }
                let mut live = true;
                for_each_operand(&self.insts[src as usize].op, |input| {
                    if matches!(input, V::Inst(_)) {
                        live &= last.get(&input).is_some_and(|&end| end > pos);
                        pinned.insert(input);
                    }
                });
                if !live {
                    continue;
                }
                let copy = self.insts.len() as u32;
                self.insts.push(self.insts[src as usize].clone());
                out.push(copy);
                map_operands(&mut self.insts[id as usize].op, |x| {
                    if x == v { V::Inst(copy) } else { x }
                });
            }
            out.push(id);
        }
        self.blocks[b].body = out;
    }

    fn schedule_read_window(&mut self, b: usize, window: usize) {
        let mut body = std::mem::take(&mut self.blocks[b].body);
        let mut floor = 0;
        for end in 1..body.len() {
            let id = body[end];
            let Op::Call(f, args) = &self.insts[id as usize].op else {
                continue;
            };
            let name = &self.funcs[*f as usize].name;
            if self.raw_srv_load(id).is_none() && !name.starts_with("dx.op.textureLoad.") {
                continue;
            }
            let mut begin = end;
            while begin > floor.max(end.saturating_sub(window)) {
                let prior = body[begin - 1];
                if args.contains(&V::Inst(prior))
                    || !matches!(
                        self.insts[prior as usize].op,
                        Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..)
                    )
                {
                    break;
                }
                begin -= 1;
            }
            body[begin..=end].rotate_right(1);
            floor = end + 1;
        }
        self.blocks[b].body = body;
    }

    pub(super) fn lane_local_use(&self, i: u32) -> bool {
        let op = &self.insts[i as usize].op;
        match op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
            Op::Call(f, _) => {
                self.propagates_demand(op)
                    || self.funcs[*f as usize]
                        .name
                        .starts_with("dx.op.storeOutput.")
            }
            _ => false,
        }
    }

    fn delay_input_casts(&mut self) {
        let effects = self.effects();
        for b in 0..self.blocks.len() {
            let body = &self.blocks[b].body;
            if body.len() < 12 {
                continue;
            }
            let mut reads = FxHashMap::default();
            for &id in body {
                if self.constant_input(id) {
                    reads.insert(id, 0usize);
                }
            }
            if reads.is_empty() {
                continue;
            }
            let mut casts: FxHashMap<u32, (u32, usize, usize)> = FxHashMap::default();
            let mut pending = FxHashMap::default();
            let mut epoch = 0usize;
            for (at, &id) in body.iter().enumerate() {
                let op = &self.insts[id as usize].op;
                for_each_operand(op, |v| {
                    let V::Inst(src) = v else { return };
                    if let Some(count) = reads.get_mut(&src) {
                        *count += 1;
                    }
                    if let Some((input, start, segment)) = casts.remove(&src)
                        && epoch == segment
                        && at >= start + 8
                        && self.lane_local_use(id)
                    {
                        pending.insert(src, (input, id));
                    }
                });
                if let Op::Cast(Cast::Bitcast | Cast::ZExt, V::Inst(input)) = *op
                    && reads.contains_key(&input)
                {
                    casts.insert(id, (input, at, epoch));
                }
                if matches!(self.class(&effects, id), Effect::Writes | Effect::Lanes) {
                    epoch += 1;
                }
            }
            pending.retain(|_, (input, _)| reads[&*input] == 1);
            if pending.is_empty() {
                continue;
            }
            let mut before: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
            let mut out = Vec::with_capacity(body.len());
            for &id in body {
                if let Some((_, first)) = pending.get(&id) {
                    before.entry(*first).or_default().push(id);
                } else {
                    if let Some(ids) = before.remove(&id) {
                        out.extend(ids);
                    }
                    out.push(id);
                }
            }
            self.blocks[b].body = out;
        }
    }

    /// Delays single-use input casts and pulls constant-indexed `dx.op.loadInput.*`
    /// reads down to their first in-block consumer to shorten interpolator live ranges.
    pub(super) fn local_inputs(&mut self) {
        if !self.funcs.iter().any(|f| f.name.starts_with("dx.op.loadInput.")) {
            return;
        }
        self.delay_input_casts();
        let mut repl = vec![None; self.insts.len()];
        for b in 0..self.blocks.len() {
            let mut seen = FxHashMap::default();
            let mut pending = BTreeMap::new();
            let mut out = Vec::with_capacity(self.blocks[b].body.len());
            for id in std::mem::take(&mut self.blocks[b].body) {
                let op = &self.insts[id as usize].op;
                if let Op::Call(f, args) = op && self.constant_input(id) {
                    let first = *seen.entry((*f, args.clone())).or_insert(id);
                    if first != id {
                        repl[id as usize] = Some(V::Inst(first));
                    } else {
                        pending.insert(id, ());
                    }
                    continue;
                }
                // Keep pending reads on the same side of a helper-lane demotion.
                if matches!(op, Op::Call(f, _) if self.funcs[*f as usize].name == "dx.op.discard") {
                    out.extend(std::mem::take(&mut pending).into_keys());
                    seen.clear();
                }
                for_each_operand(op, |arg| {
                    if let V::Inst(src) = resolve(&repl, arg)
                        && pending.remove(&src).is_some()
                    {
                        out.push(src);
                    }
                });
                out.push(id);
            }
            out.extend(pending.into_keys());
            self.blocks[b].body = out;
        }
        self.rewrite_values(&repl);
    }
}

/// Fewest console VGPRs of a pixel program [`Module::sink_past_reads`] reorders whatever its
/// own count of live values is.
const SPLIT_NATIVE_VGPRS: u32 = 88;
/// The live values that make it reorder a pixel program of fewer (never below 64: those keep
/// their integers in SGPRs), or of an unknown number.
const SPLIT_LIVE: usize = 84;

/// Values held across the slow reads of one block ([`Module::held_across_reads`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Held {
    /// The most held across any one read.
    peak: usize,
    /// The sum over the reads.
    total: usize,
}

/// Splitting live ranges at the slow reads (samples, texture and buffer loads) of a block.
impl Module {
    /// Whether this is a pixel program whose register count is worth a reorder.
    fn splits_at_reads(&self, peak: usize) -> bool {
        self.gfx_reg()
            && match self.native_vgprs {
                Some(v) => v >= SPLIT_NATIVE_VGPRS || (v >= 64 && peak >= SPLIT_LIVE),
                None => peak >= SPLIT_LIVE,
            }
    }

    /// A read of memory a thread waits for: values live over it keep their registers for all
    /// of the wait.
    pub(super) fn is_slow_read(&self, effects: &[Effect], id: u32) -> bool {
        let Op::Call(f, _) = &self.insts[id as usize].op else {
            return false;
        };
        effects[*f as usize] == Effect::Reads
            && self.funcs[*f as usize]
                .name
                .strip_prefix("dx.op.")
                .is_some_and(|name| {
                    [
                        "sample",
                        "textureLoad",
                        "textureGather",
                        "rawBufferLoad",
                        "bufferLoad",
                    ]
                    .iter()
                    .any(|kind| name.starts_with(kind))
                })
    }

    fn is_cbuffer_load(&self, id: u32) -> bool {
        matches!(&self.insts[id as usize].op, Op::Call(f, _)
            if self.funcs[*f as usize].name.starts_with("dx.op.cbufferLoadLegacy."))
    }

    /// Whether `id` occupies a register of each thread: conditions live in lane masks.
    fn holds_register(&self, id: u32, uniform_ints: Option<&[bool]>) -> bool {
        self.is_counted_scalar_with(id, uniform_ints)
            && self.int_bits(self.insts[id as usize].ty) != Some(1)
    }

    /// Whether `id` may be computed later in its own block: plain arithmetic, constant buffer
    /// reads and uniform heap handles. Never derivatives, inputs, wave or quad operations,
    /// memory reads, integer divisions, nor the index of a non-uniform handle
    /// ([`Self::heap_index_kinds`]).
    fn sinks_past_reads(&self, effects: &[Effect], index_kinds: &[u8], id: u32) -> bool {
        if index_kinds[id as usize] & NON_UNIFORM_INDEX != 0 || !self.is_sinkable_pure(effects, id)
        {
            return false;
        }
        let inst = &self.insts[id as usize];
        let uniform_heap_handle = |v: V| {
            self.call_args(v, "dx.op.createHandleFromHeap")
                .and_then(|args| self.int_k(*args.get(3)?))
                == Some((1, 0))
        };
        match &inst.op {
            Op::Bin(Bin::UDiv | Bin::SDiv | Bin::URem, ..) => self.int_bits(inst.ty).is_none(),
            Op::Bin(..) | Op::Cast(..) | Op::Select(..) => true,
            Op::Extract(V::Inst(src), _) => self.is_cbuffer_load(*src),
            Op::Call(f, args) => match self.funcs[*f as usize].name.as_str() {
                "dx.op.createHandleFromHeap" => uniform_heap_handle(V::Inst(id)),
                "dx.op.annotateHandle" => args.get(1).is_some_and(|&h| uniform_heap_handle(h)),
                name => [
                    "dx.op.cbufferLoadLegacy.",
                    "dx.op.unary.",
                    "dx.op.unaryBits.",
                    "dx.op.binary.",
                    "dx.op.tertiary.",
                    "dx.op.legacyF16ToF32",
                ]
                .iter()
                .any(|kind| name.starts_with(kind)),
            },
            _ => false,
        }
    }

    /// The registers held across each slow read of block `b`. A lane of a loaded struct counts
    /// from the load, wherever its `extractvalue` stands. Values that pass through the block
    /// unread are left out: no order of the block changes them.
    fn held_across_reads(
        &self,
        b: usize,
        effects: &[Effect],
        uniform_ints: Option<&[bool]>,
        leaves: impl Fn(u32) -> bool,
    ) -> Held {
        // Per value: how many reads stand before it is made, and before its last use.
        let mut span: FxHashMap<u32, (usize, usize)> = FxHashMap::default();
        let mut reads = 0;
        for &id in &self.blocks[b].body {
            let op = &self.insts[id as usize].op;
            for_each_operand(op, |v| {
                if let V::Inst(u) = v {
                    span.entry(u).or_insert((0, 0)).1 = reads;
                }
            });
            let from = match op {
                Op::Extract(V::Inst(src), _) => span[src].0,
                _ => reads + usize::from(self.is_slow_read(effects, id)),
            };
            span.insert(id, (from, from));
            reads += usize::from(self.is_slow_read(effects, id));
        }
        let mut change = vec![0isize; reads + 1];
        for (&id, &(from, to)) in &span {
            let to = if leaves(id) { reads } else { to };
            if from < to && self.holds_register(id, uniform_ints) {
                change[from] += 1;
                change[to] -= 1;
            }
        }
        let mut held = Held { peak: 0, total: 0 };
        let mut now = 0isize;
        for step in &change[..reads] {
            now += step;
            held.peak = held.peak.max(now as usize);
            held.total += now as usize;
        }
        held
    }

    /// Moves the cheap values of block `b` that wait over slow reads down past them:
    /// arithmetic to its first use, constant buffer reads and heap handles to just after the
    /// last read before theirs (they are fetched themselves, and keep the time until then).
    /// Nothing is copied and nothing leaves the block, so every lane, helper lanes too, runs
    /// what it ran before.
    ///
    /// A value moves only if it frees at least as many registers as the operands it then keeps
    /// alive longer take (a condition kept for a `select` counts as one: it takes a lane mask or
    /// one of few predicates), and at equality only if those operands can follow it. The block
    /// keeps its old order unless the new one holds fewer values across its reads.
    fn sink_past_reads(
        &mut self,
        b: usize,
        effects: &[Effect],
        index_kinds: &[u8],
        uniform_ints: Option<&[bool]>,
        live_out: impl Fn(u32) -> bool,
    ) -> bool {
        let body = &self.blocks[b].body;
        let n = body.len();
        let condition = match self.blocks[b].term {
            Some(Term::CondBr(V::Inst(u), _, _)) => Some(u),
            _ => None,
        };
        let leaves = |u: u32| condition == Some(u) || live_out(u);

        // For each place: the place just after the last slow read above it (0: none).
        let mut after_read = Vec::with_capacity(n + 1);
        after_read.push(0);
        for (at, &id) in body.iter().enumerate() {
            let last = after_read[at];
            after_read.push(if self.is_slow_read(effects, id) {
                at + 1
            } else {
                last
            });
        }
        if after_read[n] == 0 {
            return false;
        }
        let here: HashSet<u32> = body.iter().copied().collect();

        // From the end up, so that a value's uses have their places before it gets its own.
        // Per value: the places of its first and last use below.
        let mut uses: FxHashMap<u32, (usize, usize)> = FxHashMap::default();
        // Per struct a constant buffer load returns: the lanes of it that take a register.
        let mut lanes: FxHashMap<u32, usize> = FxHashMap::default();
        let mut moved: Vec<(usize, u32)> = Vec::new();
        for (at, &id) in body.iter().enumerate().rev() {
            let op = &self.insts[id as usize].op;
            let first = match uses.get(&id) {
                Some(&(first, _)) => Some(first),
                None => leaves(id).then_some(n),
            };
            let frees = match op {
                Op::Call(..) if self.is_cbuffer_load(id) => lanes.get(&id).copied().unwrap_or(0),
                _ => usize::from(self.holds_register(id, uniform_ints)),
            };
            let mut place = at;
            if let Some(first) = first
                && frees > 0
                && after_read[first] > at + 1
                && self.sinks_past_reads(effects, index_kinds, id)
            {
                let target = match op {
                    Op::Call(f, _)
                        if [
                            "dx.op.cbufferLoadLegacy.",
                            "dx.op.createHandle",
                            "dx.op.annotateHandle",
                        ]
                        .iter()
                        .any(|kind| self.funcs[*f as usize].name.starts_with(kind)) =>
                    {
                        after_read[first]
                    }
                    _ => first,
                };
                let fits = if let Op::Extract(V::Inst(src), _) = op {
                    // (a lane is in its register from the load on: it only makes way for it)
                    here.contains(src)
                } else {
                    let mut kept = Vec::new();
                    for_each_operand(op, |v| {
                        if let V::Inst(u) = v
                            && self.is_counted_scalar_with(u, uniform_ints)
                            && !leaves(u)
                            && uses.get(&u).is_none_or(|&(_, last)| last < target)
                            && !kept.contains(&u)
                        {
                            kept.push(u);
                        }
                    });
                    kept.len() < frees
                        || (kept.len() == frees
                            && kept.iter().all(|&u| {
                                here.contains(&u) && self.sinks_past_reads(effects, index_kinds, u)
                            }))
                };
                if fits {
                    place = target;
                    moved.push((target, id));
                }
            }
            if let Op::Extract(V::Inst(src), _) = op
                && frees > 0
                && first.is_some()
            {
                *lanes.entry(*src).or_insert(0) += 1;
            }
            for_each_operand(op, |v| {
                if let V::Inst(u) = v {
                    let (first, last) = uses.entry(u).or_insert((place, place));
                    *first = place.min(*first);
                    *last = place.max(*last);
                }
            });
        }
        if moved.is_empty() {
            return false;
        }

        // Values of one place in the order they had: each still follows what it reads.
        moved.reverse();
        moved.sort_by_key(|&(place, _)| place);
        let gone: HashSet<u32> = moved.iter().map(|&(_, id)| id).collect();
        let mut out = Vec::with_capacity(n);
        let mut next = moved.iter().peekable();
        for (at, &id) in body.iter().enumerate() {
            while let Some(&(_, id)) = next.next_if(|&&(place, _)| place == at) {
                out.push(id);
            }
            if !gone.contains(&id) {
                out.push(id);
            }
        }
        out.extend(next.map(|&(_, id)| id));

        let before = self.held_across_reads(b, effects, uniform_ints, leaves);
        let old = std::mem::replace(&mut self.blocks[b].body, out);
        let after = self.held_across_reads(b, effects, uniform_ints, leaves);
        let better = after.total < before.total && after.peak <= before.peak;
        if !better {
            self.blocks[b].body = old;
        }
        better
    }
}

/// Fewest live values of the whole program that make
/// [`Module::remat_across_bottlenecks`] run: programs below it are left exactly as they
/// are, with not one instruction more.
const REMAT_PEAK: usize = 92;
/// The same for a program the console compiled to [`REMAT_NATIVE_VGPRS`] registers or
/// more.
const REMAT_PEAK_NATIVE: usize = 84;
const REMAT_NATIVE_VGPRS: u32 = 80;
/// A further round is not worth its instructions once the program holds fewer.
const REMAT_ENOUGH: usize = 64;
/// A block is a bottleneck when it holds at most this many values fewer than the
/// fullest block of the program.
const REMAT_HOT_MARGIN: usize = 16;
/// The most bottlenecks one round looks at, fullest first.
const REMAT_HOT_BLOCKS: usize = 32;
/// The most instructions computed again for one value at one place.
const REMAT_TREE_OPS: usize = 4;
/// The most places one value is computed again at.
const REMAT_MAX_SITES: usize = 3;
const REMAT_ROUNDS: usize = 3;
/// The most reachability sets one round builds (one per bottleneck and defining block).
const REMAT_REACH_SETS: usize = 512;

/// The `dx.op` families that read their operands of the lane they run in alone (the
/// `unary` ones too, but for the derivatives).
const OWN_LANE_OPS: &[&str] = &[
    "unaryBits",
    "binary",
    "tertiary",
    "legacyF16ToF32",
    "legacyF32ToF16",
    "makeDouble",
    "splitDouble",
    "createHandleFromBinding",
    "createHandleFromHeap",
    "annotateHandle",
    "cbufferLoadLegacy",
    "rawBufferLoad",
    "rawBufferStore",
    "bufferLoad",
    "bufferStore",
    "textureLoad",
    "textureStore",
    "textureGather",
    "sampleLevel",
    "sampleGrad",
    "sampleCmpLevelZero",
    "getDimensions",
    "storeOutput",
    "storeVertexOutput",
    "storePrimitiveOutput",
    "setMeshOutputCounts",
    "emitIndices",
    "discard",
    "atomicBinOp",
    "atomicCompareExchange",
];

/// What [`Module::compute_liveness_info_for`] returns: each cross-block value's bit,
/// the words of a block's bit set, the sets live into and out of each block, each
/// block's fullest point and the fullest of the program.
type Liveness = (Vec<u32>, usize, Vec<u64>, Vec<u64>, Vec<usize>, usize);

/// `REVIVE_CROSS_BLOCK_REMAT` (on unless set to `0`, `off`, `false` or `no`):
/// [`Module::remat_across_bottlenecks`].
fn cross_block_remat_opt() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_CROSS_BLOCK_REMAT.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| vx_core::switch::on_unless_off("REVIVE_CROSS_BLOCK_REMAT"))
}

#[cfg(test)]
thread_local! {
    /// The switch as the tests of this thread take it (`None`: as the process says).
    pub(crate) static TEST_CROSS_BLOCK_REMAT: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// What the pass did on this thread since the last reset.
    pub(crate) static REMAT_STATS: std::cell::Cell<RematStats> =
        const { std::cell::Cell::new(RematStats::ZERO) };
    /// Makes every round fail its measurement, to test that it is undone.
    pub(crate) static TEST_REMAT_UNDO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// The copies of the rounds kept on this thread: original, copy and the copy's block.
    pub(crate) static REMAT_COPIES: std::cell::RefCell<Vec<(u32, u32, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Counters of [`Module::remat_across_bottlenecks`] for the tests.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RematStats {
    /// Programs over the threshold.
    pub(crate) programs: usize,
    /// The fullest block of the last such program before and after.
    pub(crate) peak_before: usize,
    pub(crate) peak_after: usize,
    /// Values no longer held across a bottleneck, instructions added for them and
    /// instructions removed.
    pub(crate) moved: usize,
    pub(crate) added: usize,
    pub(crate) removed: usize,
    /// Rounds kept and rounds undone.
    pub(crate) kept: usize,
    pub(crate) undone: usize,
}

#[cfg(test)]
impl RematStats {
    pub(crate) const ZERO: Self = Self {
        programs: 0,
        peak_before: 0,
        peak_after: 0,
        moved: 0,
        added: 0,
        removed: 0,
        kept: 0,
        undone: 0,
    };
}

#[cfg(test)]
fn remat_note(f: impl FnOnce(&mut RematStats)) {
    REMAT_STATS.with(|s| {
        let mut now = s.get();
        f(&mut now);
        s.set(now);
    });
}

/// The counters and the number of copies noted, as they stand.
#[cfg(test)]
fn remat_mark() -> (RematStats, usize) {
    (REMAT_STATS.get(), REMAT_COPIES.with(|c| c.borrow().len()))
}

/// Takes the counters back to `mark` for `rounds` rounds that stood and were undone.
#[cfg(test)]
fn remat_rewind((stats, copies): (RematStats, usize), rounds: usize) {
    let undone = REMAT_STATS.get().undone + rounds;
    REMAT_STATS.set(RematStats { undone, ..stats });
    REMAT_COPIES.with(|c| c.borrow_mut().truncate(copies));
}

/// Dominance in constant time: each block's span in a walk of the dominator tree.
struct DomSpans {
    enter: Vec<u32>,
    last: Vec<u32>,
}

impl DomSpans {
    fn of(tree: &Tree) -> Self {
        let n = tree.number.len();
        let (mut enter, mut last) = (vec![u32::MAX; n], vec![u32::MAX; n]);
        if n == 0 {
            return Self { enter, last };
        }
        let mut clock = 0u32;
        let mut stack = vec![(0usize, 0usize)];
        enter[0] = 0;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match tree.children[b].get(k) {
                Some(&c) => {
                    clock += 1;
                    enter[c] = clock;
                    stack.push((c, 0));
                }
                None => {
                    last[b] = clock;
                    stack.pop();
                }
            }
        }
        Self { enter, last }
    }

    /// Whether `a` dominates `b` (never, of a block the entry does not reach).
    fn dominates(&self, a: usize, b: usize) -> bool {
        self.enter[a] <= self.enter[b] && self.enter[b] <= self.last[a]
    }
}

/// The natural loops of a reducible flow graph.
struct LoopNest {
    /// Per block: the innermost loop it is in (`u32::MAX`: none).
    innermost: Vec<u32>,
    /// Per loop: the loop around it (`u32::MAX`: none).
    parent: Vec<u32>,
}

impl LoopNest {
    /// `None` for a flow graph with a retreating edge that is no back edge: its cycles
    /// are no natural loops, and nothing here says how often a block of one runs.
    fn of(tree: &Tree, spans: &DomSpans) -> Option<Self> {
        let n = tree.number.len();
        let mut innermost = vec![u32::MAX; n];
        let mut parent = Vec::new();
        let mut mark = vec![u32::MAX; n];
        let mut work = Vec::new();
        // Headers in reverse postorder: a loop comes after every loop around it.
        for &h in &tree.order {
            work.clear();
            for &p in &tree.preds[h] {
                if tree.number[p] < tree.number[h] {
                    continue;
                }
                if !spans.dominates(h, p) {
                    return None;
                }
                work.push(p);
            }
            if work.is_empty() {
                continue;
            }
            let id = parent.len() as u32;
            parent.push(innermost[h]);
            mark[h] = id;
            innermost[h] = id;
            let mut at = 0;
            while at < work.len() {
                let b = work[at];
                at += 1;
                if mark[b] == id {
                    continue;
                }
                mark[b] = id;
                innermost[b] = id;
                work.extend(tree.preds[b].iter().copied().filter(|&p| mark[p] != id));
            }
        }
        Some(Self { innermost, parent })
    }

    /// Whether every loop around `at` is around `def` too. With `def` dominating `at`,
    /// `at` then runs at most once each time `def` does.
    fn no_deeper(&self, at: usize, def: usize) -> bool {
        let want = self.innermost[at];
        if want == u32::MAX {
            return true;
        }
        let mut l = self.innermost[def];
        while l != u32::MAX {
            if l == want {
                return true;
            }
            l = self.parent[l as usize];
        }
        false
    }
}

/// Where one read of a value stands in its block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ReadAt {
    /// In this instruction of the block's body.
    Inst(u32),
    /// In this phi of a successor, on the edge from the block.
    Join(u32),
}

/// One place a value is computed again at, and the reads that take it from there.
struct RematSite {
    /// The dominator of the reads right below the dominators of the bottleneck: the
    /// place stays in this block's part of the dominator tree.
    top: usize,
    at: usize,
    reads: Vec<(usize, ReadAt)>,
    /// The instructions computed again there, each after the ones it reads.
    order: Vec<u32>,
}

impl RematSite {
    /// Adds a read in block `u`, below `top`, to the place of `top` in `found`, or to a
    /// new one. `false` when that is one place too many.
    fn take(found: &mut Vec<Self>, tree: &Tree, top: usize, u: usize, at: ReadAt) -> bool {
        if let Some(site) = found.iter_mut().find(|site| site.top == top) {
            site.at = tree.common(site.at, u);
            site.reads.push((u, at));
        } else if found.len() < REMAT_MAX_SITES {
            found.push(Self {
                top,
                at: u,
                reads: vec![(u, at)],
                order: Vec::new(),
            });
        } else {
            return false;
        }
        true
    }
}

/// What takes one round of [`Module::remat_across_bottlenecks`] back.
struct RematUndo {
    /// The blocks as they were.
    blocks: Vec<super::super::Block>,
    /// The instructions whose reads the round changed, each as it was.
    ops: Vec<(u32, Op)>,
    /// How many instructions there were.
    insts: usize,
}

/// What one round of [`Module::remat_across_bottlenecks`] knows of the program.
struct RematScope<'a> {
    effects: &'a [Effect],
    kinds: &'a [u8],
    nest: &'a LoopNest,
    /// Per instruction: its block.
    home: &'a [usize],
    live: &'a Liveness,
    uniform: Option<&'a [bool]>,
}

/// Cross-block rematerialization below register bottlenecks
/// (`REVIVE_CROSS_BLOCK_REMAT`).
impl Module {
    /// Whether the program holds enough values at once for
    /// [`Self::remat_across_bottlenecks`]. Never a program the console ran in fewer
    /// than 64 registers ([`Self::wave_uniform_int_scalars`]).
    fn bottlenecked(&self, peak: usize) -> bool {
        match self.native_vgprs {
            Some(v) if v < 64 => false,
            Some(v) if v >= REMAT_NATIVE_VGPRS => peak >= REMAT_PEAK_NATIVE,
            _ => peak >= REMAT_PEAK,
        }
    }

    fn is_handle(&self, id: u32) -> bool {
        matches!(&self.types[self.insts[id as usize].ty.0 as usize],
            TypeDef::Struct(Some(name), _) if name == "dx.types.Handle")
    }

    /// Whether `id` may be computed again in a block its own dominates: its result is
    /// the same bits there, for every lane, whatever ran in between. Integer arithmetic
    /// that cannot trap, casts of integers and of bits (to a float too: one rounding,
    /// of the operand alone), constant buffer reads (a shader writes none) and the
    /// handles of uniform descriptors. Never float arithmetic (a driver may fuse or
    /// round it by what stands next to it), a cast of a float's value, a shift by a
    /// value, a division, a read of memory a shader writes, a wave, quad or derivative
    /// operation, a stage input ([`Self::place_stage_inputs`] owns those), anything
    /// with an undefined operand, nor the index of a non-uniform handle
    /// ([`Self::heap_index_kinds`]).
    fn remat_node(&self, effects: &[Effect], kinds: &[u8], id: u32) -> bool {
        if kinds[id as usize] & NON_UNIFORM_INDEX != 0 {
            return false;
        }
        let inst = &self.insts[id as usize];
        let mut defined = true;
        for_each_operand(&inst.op, |v| defined &= !self.undef_value(v));
        if !defined {
            return false;
        }
        let uniform_handle = |v: V| {
            [
                "dx.op.createHandleFromHeap",
                "dx.op.createHandleFromBinding",
            ]
            .iter()
            .filter_map(|name| self.call_args(v, name))
            .any(|args| matches!(args.get(3).and_then(|&f| self.int_k(f)), Some((_, 0))))
        };
        match &inst.op {
            Op::Cast(
                Cast::Bitcast | Cast::Trunc | Cast::ZExt | Cast::SExt | Cast::UiToFp | Cast::SiToFp,
                _,
            ) => true,
            Op::Bin(Bin::Add | Bin::Sub | Bin::Mul | Bin::And | Bin::Or | Bin::Xor, ..) => {
                self.int_bits(inst.ty).is_some_and(|bits| bits > 1)
            }
            Op::Bin(Bin::Shl | Bin::LShr | Bin::AShr, _, by, _) => {
                self.int_bits(inst.ty).is_some_and(|bits| {
                    bits > 1 && self.int_k(*by).is_some_and(|(_, k)| k < u64::from(bits))
                })
            }
            Op::Extract(V::Inst(src), _) => {
                self.is_cbuffer_load(*src) && self.class(effects, *src) == Effect::Pure
            }
            Op::Call(f, args) => {
                effects[*f as usize] == Effect::Pure
                    && match self.funcs[*f as usize].name.as_str() {
                        "dx.op.createHandleFromHeap" | "dx.op.createHandleFromBinding" => {
                            uniform_handle(V::Inst(id))
                        }
                        "dx.op.annotateHandle" => args.get(1).is_some_and(|&h| uniform_handle(h)),
                        "dx.op.binary.i32" => {
                            args.len() == 3
                                && args
                                    .first()
                                    .and_then(|&v| self.int_value(v))
                                    .is_some_and(|code| matches!(code, 37..=40))
                        }
                        name => name.starts_with("dx.op.cbufferLoadLegacy."),
                    }
            }
            _ => false,
        }
    }

    /// Whether `user` reads its operands of other lanes than its own, or is not known
    /// to read its own alone: the screen-space derivatives, the samples that take
    /// them, and the wave and quad operations. A value they read must be made
    /// wherever all the lanes they read from run.
    fn reads_other_lanes(&self, effects: &[Effect], user: u32) -> bool {
        let Op::Call(f, args) = &self.insts[user as usize].op else {
            return false;
        };
        if effects[*f as usize] == Effect::Lanes {
            return true;
        }
        let Some(name) = self.funcs[*f as usize].name.strip_prefix("dx.op.") else {
            return true;
        };
        match name.split('.').next().unwrap_or(name) {
            "unary" => args
                .first()
                .and_then(|&v| self.int_value(v))
                .is_none_or(|code| matches!(code, 83..=86)),
            family => !OWN_LANE_OPS.contains(&family),
        }
    }

    /// Whether a copy of an instruction placed at the top of block `at` may read `u`
    /// for nothing: `u` holds no register of a thread, or one it holds there anyway.
    /// Never a value this round moves, nor a loaded struct (its lanes count from the
    /// load, [`Self::held_across_reads`]).
    fn remat_leaf(&self, scope: &RematScope, moving: &[bool], u: u32, at: usize) -> bool {
        let i = u as usize;
        if moving[i] {
            return false;
        }
        match &self.types[self.insts[i].ty.0 as usize] {
            TypeDef::Struct(..) if !self.is_handle(u) => return false,
            TypeDef::Void | TypeDef::Array(..) | TypeDef::Vector(..) => return false,
            _ => {}
        }
        if !self.is_counted_scalar_with(u, scope.uniform) {
            return true;
        }
        let (cross_idx, words, live_in, ..) = scope.live;
        let ci = cross_idx[i];
        ci != u32::MAX && live_in[at * words + ci as usize / 64] & (1 << (ci & 63)) != 0
    }

    /// Lists in `order` what computing `id` again at the top of block `at` takes,
    /// operands first, and in `leaves` what those copies read as it stands. `false`
    /// when that is more than [`REMAT_TREE_OPS`] instructions, or one of them may not
    /// be computed again there.
    #[allow(clippy::too_many_arguments)]
    fn grow_remat(
        &self,
        scope: &RematScope,
        moving: &[bool],
        planned: &rustc_hash::FxHashSet<(usize, u32)>,
        id: u32,
        at: usize,
        depth: usize,
        order: &mut Vec<u32>,
        leaves: &mut Vec<u32>,
    ) -> bool {
        // (a copy of an earlier value of this round at the same place serves this one too)
        if planned.contains(&(at, id)) || order.contains(&id) {
            return true;
        }
        let i = id as usize;
        if depth >= REMAT_TREE_OPS
            || order.len() >= REMAT_TREE_OPS
            || scope.home[i] == usize::MAX
            || !self.remat_node(scope.effects, scope.kinds, id)
            // No more often than where it is computed now.
            || !scope.nest.no_deeper(at, scope.home[i])
        {
            return false;
        }
        // An annotation goes with the handle it annotates.
        let whole = self
            .call_args(V::Inst(id), "dx.op.annotateHandle")
            .is_some();
        let mut reads = Vec::new();
        for_each_operand(&self.insts[i].op, |v| {
            if let V::Inst(u) = v
                && !reads.contains(&u)
            {
                reads.push(u);
            }
        });
        for u in reads {
            if !whole && self.remat_leaf(scope, moving, u, at) {
                if !leaves.contains(&u) {
                    leaves.push(u);
                }
            } else if !self.grow_remat(scope, moving, planned, u, at, depth + 1, order, leaves) {
                return false;
            }
        }
        order.push(id);
        order.len() <= REMAT_TREE_OPS
    }

    /// The blocks control reaches from the end of `from` without entering `wall`.
    fn reach_avoiding(&self, from: usize, wall: usize) -> Vec<u64> {
        let mut seen = vec![0u64; self.blocks.len().div_ceil(64)];
        let mut work = vec![from];
        while let Some(b) = work.pop() {
            for &s in super::successors(self.blocks[b].term).iter() {
                if s != wall && seen[s / 64] & (1 << (s % 64)) == 0 {
                    seen[s / 64] |= 1 << (s % 64);
                    work.push(s);
                }
            }
        }
        seen
    }

    /// Shortens the lives of cheap pure values that are held across the fullest blocks
    /// of a program without being read there: each is computed again below the
    /// bottleneck, at the nearest common dominator of the reads behind it, and those
    /// reads take the copy. A value with no read left is removed where it was made.
    ///
    /// Only what [`Self::remat_node`] allows is computed again, in a block its
    /// defining block dominates (the copy runs only where the original had run, on the
    /// same lanes or fewer) and that no loop is around unless it is around the
    /// defining block too. A scalar read by something that reads other lanes
    /// ([`Self::reads_other_lanes`]) stays where it is, and so does everything in a
    /// flow graph with a cycle that is no natural loop. A copy is placed only where it
    /// reads values held there anyway, and only in a block that has instructions
    /// already: an empty block stays empty for [`Self::forward`] and the writer's
    /// latches.
    ///
    /// Each round is measured. It stands only if the bottlenecks hold fewer values
    /// after it, the fullest block is no fuller and no other block is raised to within
    /// [`REMAT_HOT_MARGIN`] of the old peak; otherwise it is undone, to the
    /// instruction. And the rounds that stand are kept only up to the last one that
    /// brought the fullest block of the program down (a round may only make room for
    /// the next): a program is given more instructions for a lower peak, or none.
    ///
    /// `uniform` and `live` are the program's as it stands, and are again on return.
    pub(super) fn remat_across_bottlenecks(
        &mut self,
        tree: &Tree,
        uniform: &mut Option<Vec<bool>>,
        live: &mut Liveness,
    ) -> bool {
        if tree.order.len() < 3 || !self.bottlenecked(live.5) {
            return false;
        }
        let spans = DomSpans::of(tree);
        let Some(nest) = LoopNest::of(tree, &spans) else {
            return false;
        };
        #[cfg(test)]
        remat_note(|s| {
            s.programs += 1;
            s.peak_before = live.5;
        });
        #[cfg(test)]
        let mut mark = remat_mark();
        let mut changed = false;
        // The rounds since the fullest block last came down, each with its way back.
        let mut trial: Vec<RematUndo> = Vec::new();
        for _ in 0..REMAT_ROUNDS {
            if live.5 < REMAT_ENOUGH {
                break;
            }
            let Some((facts, now, undo)) =
                self.remat_round(tree, &spans, &nest, live, uniform.as_deref())
            else {
                break;
            };
            let lower = now.5 < live.5;
            (*uniform, *live) = (facts, now);
            if lower {
                trial.clear();
                changed = true;
                #[cfg(test)]
                {
                    mark = remat_mark();
                }
            } else {
                trial.push(undo);
            }
        }
        if !trial.is_empty() {
            #[cfg(test)]
            remat_rewind(mark, trial.len());
            for undo in trial.into_iter().rev() {
                self.remat_undo(undo);
            }
            *uniform = self.wave_uniform_int_scalars();
            *live = self.compute_liveness_info_for(tree, uniform.as_deref());
        }
        #[cfg(test)]
        remat_note(|s| s.peak_after = live.5);
        changed
    }

    /// One round of [`Self::remat_across_bottlenecks`]: the program's new facts and what
    /// takes the round back if it stands, `None` if nothing was found or it was undone.
    fn remat_round(
        &mut self,
        tree: &Tree,
        spans: &DomSpans,
        nest: &LoopNest,
        live: &Liveness,
        uniform: Option<&[bool]>,
    ) -> Option<(Option<Vec<bool>>, Liveness, RematUndo)> {
        let (cross_idx, words, live_in, live_out, peaks, peak) = live;
        let (words, peak) = (*words, *peak);
        let (nb, ni) = (self.blocks.len(), self.insts.len());
        if words == 0 {
            return None;
        }
        let floor = peak.saturating_sub(REMAT_HOT_MARGIN);
        let mut hot: Vec<usize> = tree
            .order
            .iter()
            .copied()
            .filter(|&b| peaks[b] >= floor)
            .collect();
        hot.sort_by_key(|&b| (std::cmp::Reverse(peaks[b]), tree.number[b]));
        hot.truncate(REMAT_HOT_BLOCKS);

        let mut home = vec![usize::MAX; ni];
        let mut place = vec![0u32; ni];
        let mut next = 0u32;
        for &b in &tree.order {
            for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                home[id as usize] = b;
                place[id as usize] = next;
                next += 1;
            }
        }
        let mut crossing = vec![u32::MAX; words * 64];
        for (id, &ci) in cross_idx.iter().enumerate() {
            if ci != u32::MAX {
                crossing[ci as usize] = id as u32;
            }
        }
        let effects = self.effects();
        let kinds = self.heap_index_kinds();

        // The values a bottleneck holds from its first instruction to its last and
        // reads nowhere, each with the fullest block that holds it so.
        let mut over = vec![usize::MAX; ni];
        let mut roots = Vec::new();
        let mut read_here = rustc_hash::FxHashSet::default();
        for &b in &hot {
            read_here.clear();
            {
                let mut note = |v: V| {
                    if let V::Inst(u) = v {
                        read_here.insert(u);
                    }
                };
                for &id in &self.blocks[b].body {
                    for_each_operand(&self.insts[id as usize].op, &mut note);
                }
                if let Some(Term::CondBr(c, _, _)) = self.blocks[b].term {
                    note(c);
                }
                for &s in super::successors(self.blocks[b].term).iter() {
                    for &p in &self.blocks[s].phis {
                        if let Op::Phi(incoming) = &self.insts[p as usize].op {
                            for &(v, from) in incoming {
                                if from == b {
                                    note(v);
                                }
                            }
                        }
                    }
                }
            }
            for w in 0..words {
                let mut bits = live_in[b * words + w] & live_out[b * words + w];
                while bits != 0 {
                    let id = crossing[w * 64 + bits.trailing_zeros() as usize];
                    bits &= bits - 1;
                    let i = id as usize;
                    if over[i] == usize::MAX
                        && home[i] != b
                        && home[i] != usize::MAX
                        && !read_here.contains(&id)
                        && !matches!(self.insts[i].op, Op::Phi(_))
                        && self.int_bits(self.insts[i].ty) != Some(1)
                        && self.remat_node(&effects, &kinds, id)
                    {
                        over[i] = b;
                        roots.push(id);
                    }
                }
            }
        }
        if roots.is_empty() {
            return None;
        }
        // In the order they are made: a value before the ones computed from it.
        roots.sort_unstable_by_key(|&v| place[v as usize]);
        let mut slot = vec![u32::MAX; ni];
        for (k, &v) in roots.iter().enumerate() {
            slot[v as usize] = k as u32;
        }

        // Every read of them, and how often each instruction is read at all.
        let mut sites: Vec<Vec<(usize, ReadAt)>> = vec![Vec::new(); roots.len()];
        let mut uses = vec![0u32; ni];
        for &b in &tree.order {
            let mut read = |v: V, from: usize, at: ReadAt| {
                if let V::Inst(u) = v {
                    uses[u as usize] += 1;
                    if slot[u as usize] != u32::MAX {
                        sites[slot[u as usize] as usize].push((from, at));
                    }
                }
            };
            for &p in &self.blocks[b].phis {
                if let Op::Phi(incoming) = &self.insts[p as usize].op {
                    for &(v, from) in incoming {
                        read(v, from, ReadAt::Join(p));
                    }
                }
            }
            for &id in &self.blocks[b].body {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    read(v, b, ReadAt::Inst(id))
                });
            }
            // (a condition is counted as read, and is none of them: they are no `i1`)
            if let Some(Term::CondBr(V::Inst(c), _, _)) = self.blocks[b].term {
                uses[c as usize] += 1;
            }
        }

        let scope = RematScope {
            effects: &effects,
            kinds: &kinds,
            nest,
            home: &home,
            live,
            uniform,
        };
        // Values this round moves, values its copies read as they stand (those stay),
        // and what is computed again where.
        let mut moving = vec![false; ni];
        let mut pinned = vec![false; ni];
        let mut planned = rustc_hash::FxHashSet::default();
        let mut reach: FxHashMap<(usize, usize), Vec<u64>> = FxHashMap::default();
        let mut plans: Vec<(u32, Vec<RematSite>)> = Vec::new();
        for (k, &v) in roots.iter().enumerate() {
            let i = v as usize;
            if pinned[i] {
                continue;
            }
            let (b, d) = (over[i], home[i]);
            if !reach.contains_key(&(b, d)) {
                if reach.len() == REMAT_REACH_SETS {
                    continue;
                }
                reach.insert((b, d), self.reach_avoiding(b, d));
            }
            let behind = &reach[&(b, d)];
            let scalar = !self.is_handle(v);
            let mut list = std::mem::take(&mut sites[k]);
            list.sort_unstable();
            list.dedup();
            let mut found: Vec<RematSite> = Vec::new();
            let mut ok = true;
            for &(u, at) in &list {
                // A read control cannot reach from the bottleneck with this value still
                // the one made last keeps the original.
                if tree.number[u] == usize::MAX || behind[u / 64] & (1 << (u % 64)) == 0 {
                    continue;
                }
                // (a scalar read across lanes must stay where all of them made it)
                let crosses = scalar
                    && matches!(at, ReadAt::Inst(user) if self.reads_other_lanes(&effects, user));
                if spans.dominates(u, b) || crosses {
                    ok = false;
                    break;
                }
                // Every way from the bottleneck to this read enters `top`, and so
                // every block between `top` and the read in the dominator tree.
                let mut top = u;
                while !spans.dominates(tree.idom[top], b) {
                    top = tree.idom[top];
                }
                if !RematSite::take(&mut found, tree, top, u, at) {
                    ok = false;
                    break;
                }
            }
            if !ok || found.is_empty() {
                continue;
            }
            let mut leaves = Vec::new();
            let mut n = 0;
            while ok && n < found.len() {
                // Up to a block that has instructions and no loop the value's own block
                // is outside of.
                let site = &mut found[n];
                while site.at != site.top
                    && (self.blocks[site.at].body.is_empty() || !nest.no_deeper(site.at, d))
                {
                    site.at = tree.idom[site.at];
                }
                if !nest.no_deeper(site.at, d) {
                    ok = false;
                } else if self.blocks[site.at].body.is_empty() {
                    // An empty block stays empty: a place in each part of the dominator
                    // tree below it instead.
                    let whole = found.swap_remove(n);
                    for (u, at) in whole.reads {
                        let mut top = u;
                        while top != whole.at && tree.idom[top] != whole.at {
                            top = tree.idom[top];
                        }
                        // (a join reads it on the edge from the empty block itself)
                        if top == whole.at || !RematSite::take(&mut found, tree, top, u, at) {
                            ok = false;
                            break;
                        }
                    }
                } else {
                    let at = site.at;
                    ok = self.grow_remat(
                        &scope,
                        &moving,
                        &planned,
                        v,
                        at,
                        0,
                        &mut site.order,
                        &mut leaves,
                    );
                    n += 1;
                }
            }
            if !ok {
                continue;
            }
            moving[i] = true;
            for &l in &leaves {
                pinned[l as usize] = true;
            }
            for site in &found {
                planned.extend(site.order.iter().map(|&n| (site.at, n)));
            }
            plans.push((v, found));
        }
        if plans.is_empty() {
            return None;
        }

        // Every copy first, from the instructions as they stand; then the reads.
        let old_blocks = self.blocks.clone();
        let mut undo: Vec<(u32, Op)> = Vec::new();
        let mut made: FxHashMap<(usize, u32), u32> = FxHashMap::default();
        let mut prefix: Vec<Vec<u32>> = vec![Vec::new(); nb];
        let mut in_tree = vec![false; ni];
        for (_, found) in &plans {
            for site in found {
                for &n in &site.order {
                    in_tree[n as usize] = true;
                    if made.contains_key(&(site.at, n)) {
                        continue;
                    }
                    let mut copy = self.insts[n as usize].clone();
                    map_operands(&mut copy.op, |v| match v {
                        V::Inst(u) => made.get(&(site.at, u)).map_or(v, |&c| V::Inst(c)),
                        _ => v,
                    });
                    let c = self.insts.len() as u32;
                    self.insts.push(copy);
                    made.insert((site.at, n), c);
                    prefix[site.at].push(c);
                }
            }
        }
        uses.resize(self.insts.len(), 0);
        in_tree.resize(self.insts.len(), true);
        for c in ni..self.insts.len() {
            for_each_operand(&self.insts[c].op, |v| {
                if let V::Inst(u) = v {
                    uses[u as usize] += 1;
                }
            });
        }
        for (v, found) in &plans {
            let old = V::Inst(*v);
            for site in found {
                let new = V::Inst(made[&(site.at, *v)]);
                let mut taken = 0u32;
                for &(u, at) in &site.reads {
                    match at {
                        ReadAt::Inst(user) => {
                            undo.push((user, self.insts[user as usize].op.clone()));
                            map_operands(&mut self.insts[user as usize].op, |x| {
                                if x == old {
                                    taken += 1;
                                    new
                                } else {
                                    x
                                }
                            });
                        }
                        ReadAt::Join(p) => {
                            undo.push((p, self.insts[p as usize].op.clone()));
                            if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                                for entry in incoming.iter_mut().filter(|e| **e == (old, u)) {
                                    entry.0 = new;
                                    taken += 1;
                                }
                            }
                        }
                    }
                }
                uses[*v as usize] -= taken;
                if let V::Inst(c) = new {
                    uses[c as usize] += taken;
                }
            }
        }

        // What nothing reads any more goes: the originals, what only they read, and a
        // copy made for a read that went with another original.
        let mut dead = vec![false; self.insts.len()];
        let mut work: Vec<u32> = (0..self.insts.len() as u32)
            .filter(|&id| in_tree[id as usize] && uses[id as usize] == 0)
            .collect();
        while let Some(id) = work.pop() {
            if std::mem::replace(&mut dead[id as usize], true) {
                continue;
            }
            for_each_operand(&self.insts[id as usize].op, |v| {
                if let V::Inst(u) = v {
                    uses[u as usize] -= 1;
                    if uses[u as usize] == 0 && in_tree[u as usize] {
                        work.push(u);
                    }
                }
            });
        }
        for &b in &tree.order {
            let mut body = std::mem::take(&mut prefix[b]);
            body.append(&mut self.blocks[b].body);
            body.retain(|&id| !dead[id as usize]);
            self.blocks[b].body = body;
        }

        // It stands only if the bottlenecks hold less and nothing else holds too much
        // (a bottleneck is over `floor`, so none of them holds more than it did).
        let undo = RematUndo {
            blocks: old_blocks,
            ops: undo,
            insts: ni,
        };
        let uniform_now = self.wave_uniform_int_scalars();
        let now = self.compute_liveness_info_for(tree, uniform_now.as_deref());
        let held = |peaks: &[usize]| hot.iter().map(|&b| peaks[b]).sum::<usize>();
        let better = now.5 <= peak
            && held(&now.4) < held(peaks)
            && tree.order.iter().all(|&b| now.4[b] <= peaks[b].max(floor));
        #[cfg(test)]
        let better = better && !TEST_REMAT_UNDO.get();
        if !better {
            self.remat_undo(undo);
            #[cfg(test)]
            remat_note(|s| s.undone += 1);
            return None;
        }
        #[cfg(test)]
        remat_note(|s| {
            s.kept += 1;
            s.moved += plans.len();
            s.added += (ni..dead.len()).filter(|&c| !dead[c]).count();
            s.removed += dead[..ni].iter().filter(|&&d| d).count();
        });
        #[cfg(test)]
        REMAT_COPIES.with(|c| {
            let kept = made.iter().filter(|&(_, &c)| !dead[c as usize]);
            c.borrow_mut().extend(kept.map(|(&(at, n), &c)| (n, c, at)));
        });
        Some((uniform_now, now, undo))
    }

    /// Takes the last round back: the blocks, the reads and the instructions it made.
    fn remat_undo(&mut self, undo: RematUndo) {
        self.blocks = undo.blocks;
        for (id, op) in undo.ops.into_iter().rev() {
            self.insts[id as usize].op = op;
        }
        self.insts.truncate(undo.insts);
    }
}
#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Module, Op, Term, pred};
    use super::super::ALL;
    use super::{CseScope, DescMode, LicmMode, SinkRematMode};
    use crate::emit::by_hash::OptProfile;

    #[test]
    fn opt_config_maps_profiles_and_sink_stage_inputs_moves_pixel_input() {
        let mut m = Module::default();
        m.set_pixel_stage();
        let void = m.void();
        let sig = m.func_ty(void, vec![]);
        m.function("main", sig, None, true);

        let bal = m.opt_config_for(ALL, OptProfile::BalancedSinkRematWide);
        assert_eq!(bal.cse, CseScope::LocalPressureOps);
        assert!(!bal.dom_loads);
        assert_eq!(bal.licm, LicmMode::CappedHeader12);
        assert_eq!(bal.descriptors, DescMode::CappedLoop4_2);
        assert_eq!(bal.sink_remat, SinkRematMode::CrossBlockRematAndIntraBlock);
        assert!(bal.wide_shifted_loads);

        let agg = m.opt_config_for(ALL, OptProfile::Aggressive);
        assert_eq!(agg.cse, CseScope::AllBlockLocal);
        assert_eq!(agg.licm, LicmMode::None);
        assert_eq!(agg.descriptors, DescMode::None);

        let entry = m.new_block();
        let then_b = m.new_block();
        let exit = m.new_block();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let in_sig = m.func_ty(f32t, vec![i32t, i32t, i32t, i8t, i32t]);
        m.ptr(in_sig);
        let load_in = m.function("dx.op.loadInput.f32", in_sig, Some(Attr::ReadNone), false);
        let op4 = m.i32(4);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let col0 = m.i8(0);
        let undef = m.undef(i32t);
        let cond_in = m.call(entry, load_in, vec![op4, k0, k0, col0, undef]);
        let late_in = m.call(entry, load_in, vec![op4, k1, k0, col0, undef]);
        let f0 = m.f32(0);
        let cond = m.cmp(entry, pred::OGT, cond_in, f0);
        m.terminate(entry, Term::CondBr(cond, then_b, exit));

        let out_sig = m.func_ty(void, vec![f32t]);
        m.ptr(out_sig);
        let store_out = m.function("dx.op.storeOutput.f32", out_sig, Some(Attr::NoUnwind), false);
        m.call(then_b, store_out, vec![late_in]);
        m.terminate(then_b, Term::Br(exit));
        m.terminate(exit, Term::Ret);

        assert!(m.sink_stage_inputs());
        let entry_loads = m.blocks[entry]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.loadInput.f32"))
            .count();
        let then_loads = m.blocks[then_b]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.loadInput.f32"))
            .count();
        assert_eq!(entry_loads, 1, "only cond_in stays in entry");
        assert_eq!(then_loads, 1, "late_in sunk into then_b");
    }

    #[test]
    fn low_vgpr_sgpr_heavy_shader_keeps_cross_block_cse_and_avoids_uniform_remat() {
        use super::super::super::Bin;

        let mut m = Module::default();
        m.set_native_vgprs(49);
        let void = m.void();
        let i32t = m.int(32);
        let sig = m.func_ty(void, vec![]);
        m.function("main", sig, None, true);

        let entry = m.new_block();
        let b_mid = m.new_block();
        let exit = m.new_block();

        let gid_sig = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(gid_sig);
        let gid_fn = m.function("dx.op.groupId.i32", gid_sig, Some(Attr::ReadNone), false);
        let tid_fn = m.function("dx.op.threadId.i32", gid_sig, Some(Attr::ReadNone), false);
        let wsig = m.func_ty(void, vec![i32t]);
        m.ptr(wsig);
        let sink = m.function("dx.op.storeOutput.i32", wsig, Some(Attr::NoUnwind), false);

        let (op94, op93, k0, k1, k2) = (m.i32(94), m.i32(93), m.i32(0), m.i32(1), m.i32(2));
        let gx = m.call(entry, gid_fn, vec![op94, k0]);
        let gy = m.call(entry, gid_fn, vec![op94, k1]);
        let tid = m.call(entry, tid_fn, vec![op93, k0]);

        // 96 live wave-uniform SGPR scalars across entry -> b_mid -> exit (far above 84).
        let mut sgprs = Vec::with_capacity(96);
        for i in 0..96u32 {
            let ki = m.i32(i + 3);
            let s = m.bin(entry, Bin::Xor, gx, ki);
            sgprs.push(s);
        }
        // A shared wave-uniform `mul i32` and `add i32` evaluated in entry and again in b_mid/exit.
        let mul_entry = m.bin(entry, Bin::Mul, gx, gy);
        let add_entry = m.bin(entry, Bin::Add, gx, gy);
        let c = m.cmp(entry, pred::NE, tid, k0);
        m.terminate(entry, Term::CondBr(c, b_mid, exit));

        // Duplicate `mul i32` in dominated block b_mid + 65 per-lane VGPR values in b_mid
        // to ensure cross-block rematerialization still skips wave-uniform `add_entry`.
        let mul_dup = m.bin(b_mid, Bin::Mul, gx, gy);
        let mut vgprs = Vec::with_capacity(66);
        for i in 0..66u32 {
            let ki = m.i32(i + 100);
            vgprs.push(m.bin(b_mid, Bin::Add, tid, ki));
        }
        let mut mid_acc = m.bin(b_mid, Bin::Add, mul_dup, add_entry);
        for v in vgprs {
            mid_acc = m.bin(b_mid, Bin::Add, mid_acc, v);
        }
        m.call(b_mid, sink, vec![mid_acc]);
        m.terminate(b_mid, Term::Br(exit));

        let mut acc = m.bin(exit, Bin::Add, mul_entry, add_entry);
        acc = m.bin(exit, Bin::Add, acc, k2);
        for s in sgprs {
            acc = m.bin(exit, Bin::Add, acc, s);
        }
        m.call(exit, sink, vec![acc]);
        m.terminate(exit, Term::Ret);

        let cfg = m.opt_config_for(ALL, OptProfile::Auto);
        assert_eq!(
            cfg.cse,
            CseScope::AllCrossBlock,
            "49 native VGPRs with 96 live uniform SGPRs must NOT downgrade to Balanced"
        );
        assert!(cfg.wide_shifted_loads, "49 < 56 resolves to WideLoads");

        // Full optimise(ALL) deduplicates `mul_dup` with `mul_entry` via cross-block CSE
        // before any sinking, and never rematerializes `add_entry`.
        m.optimise(ALL);
        let muls: usize = m
            .blocks
            .iter()
            .flat_map(|blk| &blk.body)
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Bin(Bin::Mul, ..)))
            .count();
        assert_eq!(muls, 1, "cross-block CSE deduplicates uniform mul i32");

        // Verify cross-block rematerialization also does not duplicate `add_entry` into `b_mid` or `exit`.
        m.sink_and_rematerialize(SinkRematMode::CrossBlockAndRemat);
        let gx_gy_adds: usize = m
            .blocks
            .iter()
            .flat_map(|blk| &blk.body)
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Bin(Bin::Add, a, b, _) if (a == gx && b == gy) || (a == gy && b == gx)))
            .count();
        assert_eq!(
            gx_gy_adds, 1,
            "wave-uniform scalar add must not be rematerialized across blocks"
        );
    }

    #[test]
    fn no_hoist_profile_latches_preserve_vgpr_pressure_across_two_phase_optimise() {
        use super::super::super::Bin;
        use super::super::{AmdBranches, DEAD, JUMPS, TAILS};

        let mut m = Module::default();
        let void = m.void();
        let sig = m.func_ty(void, vec![]);
        m.function("main", sig, None, true);
        let b0 = m.new_block();
        let z = m.i32(0);
        let _ = m.bin(b0, Bin::Add, z, z);
        m.terminate(b0, Term::Ret);

        m.optimise_with_profile_and_branches(
            ALL & !(DEAD | TAILS),
            OptProfile::NoHoistWide,
            AmdBranches::Off,
        );
        assert!(m.preserve_vgpr_pressure);
        // Second phase (e.g. post-`limit_exits`) with `Auto` must not clear `preserve_vgpr_pressure`.
        m.optimise_with_profile_and_branches(
            DEAD | JUMPS | TAILS,
            OptProfile::Auto,
            AmdBranches::Off,
        );
        assert!(
            m.preserve_vgpr_pressure,
            "two-phase optimise must keep preserve_vgpr_pressure latched"
        );
    }
}

/// [`Module::sink_past_reads`].
#[cfg(test)]
mod split_tests {
    use super::super::super::{
        Attr, Bin, Module, Op, Term, Ty, TypeDef, V, for_each_operand, pred,
    };
    use super::Held;

    /// One block of a pixel program under construction.
    struct Pixel {
        m: Module,
        b: usize,
        i32t: Ty,
        f32t: Ty,
        handle: Ty,
    }

    impl Pixel {
        fn new(native_vgprs: u32) -> Self {
            let mut m = Module::default();
            m.set_pixel_stage();
            m.set_native_vgprs(native_vgprs);
            let void = m.void();
            let main = m.func_ty(void, vec![]);
            m.function("main", main, None, true);
            let (i32t, f32t, i8t) = (m.int(32), m.float(), m.int(8));
            let p = m.ptr(i8t);
            let handle = m.named_struct("dx.types.Handle", vec![p]);
            let b = m.new_block();
            Self {
                m,
                b,
                i32t,
                f32t,
                handle,
            }
        }

        fn op(&mut self, name: &str, ret: Ty, attr: Attr, code: u32, args: &[V]) -> V {
            let mut all = vec![self.m.i32(code)];
            all.extend(args);
            let tys = all.iter().map(|&v| self.m.type_of(v)).collect();
            let sig = self.m.func_ty(ret, tys);
            self.m.ptr(sig);
            let f = self.m.function(name, sig, Some(attr), false);
            self.m.call(self.b, f, all)
        }

        /// A handle of the view heap, by a number of its own.
        fn view(&mut self, index: V, non_uniform: bool) -> V {
            let (no, flag) = (self.m.bool(false), self.m.bool(non_uniform));
            let h = self.handle;
            self.op(
                "dx.op.createHandleFromHeap",
                h,
                Attr::ReadNone,
                218,
                &[index, no, flag],
            )
        }

        fn row(&mut self, bound: V, row: u32) -> V {
            let ret = self
                .m
                .named_struct("dx.types.CBufRet.i32", vec![self.i32t; 4]);
            let row = self.m.i32(row);
            self.op(
                "dx.op.cbufferLoadLegacy.i32",
                ret,
                Attr::ReadOnly,
                59,
                &[bound, row],
            )
        }

        fn sample(&mut self, view: V, x: V) -> V {
            let ret = self
                .m
                .named_struct("dx.types.ResRet.f32", vec![self.f32t; 4]);
            let r = self.op("dx.op.sample.f32", ret, Attr::ReadOnly, 60, &[view, x]);
            self.m.extract(self.b, r, 0)
        }

        fn input(&mut self, id: u32) -> V {
            let (id, f) = (self.m.i32(id), self.f32t);
            self.op("dx.op.loadInput.f32", f, Attr::ReadNone, 4, &[id])
        }

        fn output(&mut self, v: V) {
            let void = self.m.void();
            let name = match self.m.types[self.m.type_of(v).0 as usize] {
                TypeDef::Float => "dx.op.storeOutput.f32",
                _ => "dx.op.storeOutput.i32",
            };
            self.op(name, void, Attr::NoUnwind, 5, &[v]);
        }

        fn end(&mut self) {
            self.m.terminate(self.b, Term::Ret);
        }

        fn at(&self, v: V) -> usize {
            let V::Inst(id) = v else {
                panic!("not an instruction")
            };
            self.m.blocks[self.b]
                .body
                .iter()
                .position(|&i| i == id)
                .expect("in the block")
        }

        fn held(&self) -> Held {
            self.m
                .held_across_reads(self.b, &self.m.effects(), None, |_| false)
        }

        /// Reorders, and checks what holds of every reorder: the same instructions, each after
        /// what it reads, and all that is not plain arithmetic in the order it had.
        fn relieve(&mut self) {
            let fixed = |p: &Self| -> Vec<u32> {
                let (effects, kinds) = (p.m.effects(), p.m.heap_index_kinds());
                let body = p.m.blocks[p.b].body.iter().copied();
                body.filter(|&i| !p.m.sinks_past_reads(&effects, &kinds, i))
                    .collect()
            };
            let live = |p: &Self| p.m.compute_liveness_info(&p.m.dominator_tree()).5;
            let (mut old, order) = (self.m.blocks[self.b].body.clone(), fixed(self));
            let (held, peak) = (self.held(), live(self));
            self.m.relieve_pressure(true, false);
            let body = &self.m.blocks[self.b].body;
            for (at, &id) in body.iter().enumerate() {
                for_each_operand(&self.m.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v {
                        assert!(body[..at].contains(&u), "%{u} is read before it is made");
                    }
                });
            }
            assert_eq!(fixed(self), order);
            let mut new = body.clone();
            old.sort_unstable();
            new.sort_unstable();
            assert_eq!(new, old);
            let now = self.held();
            assert!(now.peak <= held.peak && now.total <= held.total);
            assert!(live(self) <= peak);
        }
    }

    /// 24 textures: every constant, handle index and handle made at the top, as the merging of
    /// equal values leaves them, then the samples, one after the other.
    fn long_block(native_vgprs: u32) -> (Pixel, Vec<V>, Vec<V>, Vec<V>) {
        let mut p = Pixel::new(native_vgprs);
        let zero = p.m.i32(0);
        let h = p.handle;
        let bound = p.op(
            "dx.op.createHandleFromBinding",
            h,
            Attr::ReadNone,
            217,
            &[zero],
        );
        let x = p.input(0);
        let (mut rows, mut views, mut scales) = (vec![], vec![], vec![]);
        for i in 0..24 {
            let row = p.row(bound, i);
            let index = p.m.extract(p.b, row, 0);
            let scale = p.m.extract(p.b, row, 1);
            let two = p.m.i32(2);
            let index = p.m.bin(p.b, Bin::Add, index, two);
            rows.push(row);
            views.push(p.view(index, false));
            scales.push(p.m.cast(p.b, super::Cast::Bitcast, scale, p.f32t));
        }
        let mut sum = x;
        for i in 0..24 {
            let texel = p.sample(views[i], x);
            let scaled = p.m.bin(p.b, Bin::Mul, texel, scales[i]);
            sum = p.m.bin(p.b, Bin::Add, sum, scaled);
        }
        p.output(sum);
        p.end();
        (p, rows, views, scales)
    }

    #[test]
    fn values_of_one_block_sink_past_the_samples_before_their_first_use() {
        let (mut p, rows, views, scales) = long_block(128);
        let before = p.held();
        // At the first sample: its scale, 23 handles and scales, x and the sum (x still).
        assert_eq!(before.peak, 24 + 23 + 1);
        p.relieve();
        // What a sample needs is made after the one before it: its own scale and handle lane
        // are all that is held, with x, the sum.
        let after = p.held();
        assert!(after.peak <= 4, "{before:?} -> {after:?}");
        for i in 1..24 {
            let (row, view, scale) = (p.at(rows[i]), p.at(views[i]), p.at(scales[i]));
            let texel = p.m.blocks[p.b].body[..row]
                .iter()
                .filter(|&&id| p.m.is_slow_read(&p.m.effects(), id))
                .count();
            assert_eq!(
                texel, i,
                "row {i} is read between its sample and the one before"
            );
            assert!(row < view && row < scale);
        }
        // A second run has nothing left to move.
        let body = p.m.blocks[p.b].body.clone();
        p.relieve();
        assert_eq!(p.m.blocks[p.b].body, body);
    }

    #[test]
    fn low_vgpr_programs_and_other_stages_keep_their_order() {
        let (mut p, ..) = long_block(49);
        let body = p.m.blocks[p.b].body.clone();
        p.relieve();
        assert_eq!(p.m.blocks[p.b].body, body);

        let (mut p, ..) = long_block(128);
        p.m.pixel_stage = false;
        p.relieve();
        assert_eq!(p.m.blocks[p.b].body, body);
    }

    #[test]
    fn a_value_stays_where_its_operands_would_wait_instead() {
        let mut p = Pixel::new(128);
        let zero = p.m.i32(0);
        let view = p.view(zero, false);
        let (x, y, z) = (p.input(0), p.input(1), p.input(2));
        // Two inputs that end here: one register for the sum, two if it moved.
        let sum = p.m.bin(p.b, Bin::Add, x, y);
        // One that ends here and cannot follow: nothing gained.
        let two = p.m.f32(2f32.to_bits());
        let twice = p.m.bin(p.b, Bin::Mul, z, two);
        // An input read again at the end: free to move.
        let w = p.input(3);
        let late = p.m.bin(p.b, Bin::Mul, w, two);
        // So is a choice, but for its condition, which ends here.
        let test = p.m.cmp(p.b, pred::OGT, w, two);
        let choice = p.m.select(p.b, test, w, two);
        let mut texels = vec![];
        for _ in 0..6 {
            texels.push(p.sample(view, w));
        }
        for v in texels
            .clone()
            .into_iter()
            .chain([late, sum, twice, choice, w])
        {
            p.output(v);
        }
        p.end();
        p.relieve();
        assert!(p.at(sum) < p.at(texels[0]));
        assert!(p.at(twice) < p.at(texels[0]));
        assert!(p.at(choice) < p.at(texels[0]));
        assert!(p.at(late) > p.at(texels[5]));
    }

    #[test]
    fn derivatives_quad_reads_and_non_uniform_indices_never_move() {
        let mut p = Pixel::new(128);
        let zero = p.m.i32(0);
        let f = p.f32t;
        let view = p.view(zero, false);
        let h = p.handle;
        let bound = p.op(
            "dx.op.createHandleFromBinding",
            h,
            Attr::ReadNone,
            217,
            &[zero],
        );
        let x = p.input(0);
        let ddx = p.op("dx.op.unary.f32", f, Attr::ReadNone, 83, &[x]);
        let root = p.op("dx.op.unary.f32", f, Attr::ReadNone, 24, &[x]);
        let quad = p.op(
            "dx.op.quadReadLaneAt.f32",
            f,
            Attr::NoUnwind,
            122,
            &[x, zero],
        );
        let row = p.row(bound, 1);
        let base = p.m.extract(p.b, row, 0);
        let (three, five) = (p.m.i32(3), p.m.i32(5));
        let index = p.m.bin(p.b, Bin::Add, base, three);
        let quotient = p.m.bin(p.b, Bin::UDiv, base, five);
        let scattered = p.view(index, true);
        let texels: Vec<V> = (0..6).map(|_| p.sample(view, x)).collect();
        let late = p.sample(scattered, x);
        for v in [ddx, root, quad, late, x].into_iter().chain(texels.clone()) {
            p.output(v);
        }
        p.output(quotient);
        p.output(base);
        p.end();
        p.relieve();
        for v in [ddx, quad, index, quotient, scattered] {
            assert!(p.at(v) < p.at(texels[0]));
        }
        assert!(
            p.at(root) > p.at(late),
            "the square root of the same input may"
        );
    }

    #[test]
    fn a_value_read_in_the_next_block_sinks_to_the_end_of_its_own() {
        let mut p = Pixel::new(128);
        let zero = p.m.i32(0);
        let view = p.view(zero, false);
        let x = p.input(0);
        let two = p.m.f32(2f32.to_bits());
        let far = p.m.bin(p.b, Bin::Mul, x, two);
        let texels: Vec<V> = (0..10).map(|_| p.sample(view, x)).collect();
        let next = p.m.new_block();
        p.m.terminate(p.b, Term::Br(next));
        let entry = std::mem::replace(&mut p.b, next);
        for v in texels.into_iter().chain([far, x]) {
            p.output(v);
        }
        p.end();
        p.b = entry;
        p.m.relieve_pressure(true, false);
        let V::Inst(far) = far else { panic!() };
        assert_eq!(p.m.blocks[entry].body.last(), Some(&far));
        assert!(matches!(p.m.insts[far as usize].op, Op::Bin(Bin::Mul, ..)));
    }

    #[test]
    fn no_block_ends_up_holding_more() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: usize| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        let mut improved = 0;
        for _ in 0..300 {
            let mut p = Pixel::new(96);
            let zero = p.m.i32(0);
            let h = p.handle;
            let bound = p.op(
                "dx.op.createHandleFromBinding",
                h,
                Attr::ReadNone,
                217,
                &[zero],
            );
            let mut views = vec![p.view(zero, false)];
            let (mut ints, mut floats) = (vec![p.m.i32(7)], vec![p.input(0), p.input(1)]);
            for n in 0..80 {
                let (a, b) = (floats[next(floats.len())], floats[next(floats.len())]);
                let (i, j) = (ints[next(ints.len())], ints[next(ints.len())]);
                match next(9) {
                    0 => {
                        let row = p.row(bound, n);
                        ints.extend((0..=next(3) as u32).map(|lane| p.m.extract(p.b, row, lane)));
                    }
                    1 => ints.push(p.m.bin(p.b, Bin::Add, i, j)),
                    2 => ints.push(p.m.bin(p.b, Bin::UDiv, i, j)),
                    3 => views.push(p.view(i, next(4) == 0)),
                    4 => floats.push(p.m.bin(p.b, Bin::Mul, a, b)),
                    5 => {
                        let test = p.m.cmp(p.b, pred::OGT, a, b);
                        floats.push(p.m.select(p.b, test, b, a));
                    }
                    6 => {
                        let f = p.f32t;
                        floats.push(p.m.cast(p.b, super::Cast::Bitcast, i, f));
                    }
                    _ => {
                        let view = views[next(views.len())];
                        floats.push(p.sample(view, a));
                    }
                }
            }
            for _ in 0..12 {
                let v = if next(3) == 0 {
                    ints[next(ints.len())]
                } else {
                    floats[next(floats.len())]
                };
                p.output(v);
            }
            p.end();
            p.m.drop_dead();
            let before = p.held().total;
            p.relieve();
            improved += usize::from(p.held().total < before);
        }
        assert!(improved > 100, "{improved} of 300 blocks");
    }
}

/// [`Module::compute_liveness_info`] against the plain solver it replaced.
#[cfg(test)]
mod liveness_tests {
    use std::collections::HashSet;

    use super::super::super::{Bin, FxHashMap, Module, Op, Term, V, for_each_operand, pred};
    use super::Tree;

    impl Module {
        /// [`Self::compute_liveness_info`] as it was first written: every block worked out again
        /// in every sweep, over bit sets of all it does. The passes read the result, so the
        /// shaders written depend on it bit for bit.
        fn liveness_by_full_sweeps(
            &self,
            tree: &Tree,
            sweeps: usize,
        ) -> (Vec<u32>, usize, Vec<u64>, Vec<u64>, Vec<usize>, usize) {
            let nb = self.blocks.len();
            let ni = self.insts.len();
            let mut def_blk = vec![usize::MAX; ni];
            for &b in &tree.order {
                for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    if self.is_counted_scalar(id) {
                        def_blk[id as usize] = b;
                    }
                }
            }
            let mut cross_idx = vec![u32::MAX; ni];
            let mut n_cross = 0u32;
            let mut mark_cross = |id: u32| {
                if def_blk[id as usize] != usize::MAX && cross_idx[id as usize] == u32::MAX {
                    cross_idx[id as usize] = n_cross;
                    n_cross += 1;
                }
            };
            for &b in &tree.order {
                for &p in &self.blocks[b].phis {
                    mark_cross(p);
                    if let Op::Phi(incoming) = &self.insts[p as usize].op {
                        for &(v, _) in incoming {
                            if let V::Inst(u) = v {
                                mark_cross(u);
                            }
                        }
                    }
                }
                for &id in &self.blocks[b].body {
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(u) = v
                            && def_blk[u as usize] != b
                        {
                            mark_cross(u);
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(u), _, _)) = self.blocks[b].term
                    && def_blk[u as usize] != b
                {
                    mark_cross(u);
                }
            }

            let words = (n_cross as usize).div_ceil(64);
            let mut blk_use = vec![0u64; nb * words];
            let mut blk_def = vec![0u64; nb * words];
            let mut blk_phi_def = vec![0u64; nb * words];
            let mut phi_edges: FxHashMap<(usize, usize), Vec<u32>> = FxHashMap::default();
            if words > 0 {
                for &b in &tree.order {
                    let base = b * words;
                    for &p in &self.blocks[b].phis {
                        let ci = cross_idx[p as usize];
                        if ci != u32::MAX {
                            blk_phi_def[base + (ci as usize) / 64] |= 1u64 << (ci & 63);
                        }
                        if let Op::Phi(incoming) = &self.insts[p as usize].op {
                            for &(v, from) in incoming {
                                if let V::Inst(u) = v {
                                    let uci = cross_idx[u as usize];
                                    if uci != u32::MAX {
                                        phi_edges.entry((from, b)).or_default().push(uci);
                                    }
                                }
                            }
                        }
                    }
                    for &id in &self.blocks[b].body {
                        for_each_operand(&self.insts[id as usize].op, |v| {
                            if let V::Inst(u) = v {
                                let uci = cross_idx[u as usize];
                                if uci != u32::MAX {
                                    let w = (uci as usize) / 64;
                                    let bit = 1u64 << (uci & 63);
                                    if (blk_def[base + w] | blk_phi_def[base + w]) & bit == 0 {
                                        blk_use[base + w] |= bit;
                                    }
                                }
                            }
                        });
                        let ci = cross_idx[id as usize];
                        if ci != u32::MAX {
                            blk_def[base + (ci as usize) / 64] |= 1u64 << (ci & 63);
                        }
                    }
                    if let Some(Term::CondBr(V::Inst(u), _, _)) = self.blocks[b].term {
                        let uci = cross_idx[u as usize];
                        if uci != u32::MAX {
                            let w = (uci as usize) / 64;
                            let bit = 1u64 << (uci & 63);
                            if (blk_def[base + w] | blk_phi_def[base + w]) & bit == 0 {
                                blk_use[base + w] |= bit;
                            }
                        }
                    }
                }
            }

            let mut live_in = vec![0u64; nb * words];
            let mut live_out = vec![0u64; nb * words];
            if words > 0 {
                let mut new_out = vec![0u64; words];
                for _ in 0..sweeps {
                    let mut changed = false;
                    for &b in tree.order.iter().rev() {
                        new_out.fill(0);
                        let mut succ_buf = [0usize; 2];
                        let n_succ = match self.blocks[b].term {
                            Some(Term::Br(t)) => {
                                succ_buf[0] = t;
                                1
                            }
                            Some(Term::CondBr(_, t, f)) => {
                                succ_buf[0] = t;
                                succ_buf[1] = f;
                                if t == f { 1 } else { 2 }
                            }
                            _ => 0,
                        };
                        for &s in &succ_buf[..n_succ] {
                            let sb = s * words;
                            for w in 0..words {
                                new_out[w] |= live_in[sb + w] & !blk_phi_def[sb + w];
                            }
                            if let Some(edge_vals) = phi_edges.get(&(b, s)) {
                                for &uci in edge_vals {
                                    new_out[(uci as usize) / 64] |= 1u64 << (uci & 63);
                                }
                            }
                        }
                        let bb = b * words;
                        for w in 0..words {
                            let o = new_out[w];
                            let i_val = blk_use[bb + w] | (o & !blk_def[bb + w]) | blk_phi_def[bb + w];
                            if o != live_out[bb + w] || i_val != live_in[bb + w] {
                                live_out[bb + w] = o;
                                live_in[bb + w] = i_val;
                                changed = true;
                            }
                        }
                    }
                    if !changed {
                        break;
                    }
                }
            }

            let effects = self.effects();
            let mut peak = 0usize;
            let mut peak_in_blk = vec![0usize; nb];
            let mut live_cross = vec![0u64; words];
            let mut live_local: HashSet<u32> = HashSet::new();
            for &b in &tree.order {
                let mut cross_cnt = 0usize;
                if words > 0 {
                    let bb = b * words;
                    for w in 0..words {
                        live_cross[w] = live_out[bb + w];
                        cross_cnt += live_cross[w].count_ones() as usize;
                    }
                }
                live_local.clear();
                if let Some(Term::CondBr(V::Inst(u), _, _)) = self.blocks[b].term
                    && def_blk[u as usize] != usize::MAX
                {
                    let ci = cross_idx[u as usize];
                    if ci != u32::MAX {
                        let w = (ci as usize) / 64;
                        let bit = 1u64 << (ci & 63);
                        if live_cross[w] & bit == 0 {
                            live_cross[w] |= bit;
                            cross_cnt += 1;
                        }
                    } else {
                        live_local.insert(u);
                    }
                }
                let mut b_peak = cross_cnt + live_local.len();
                for &id in self.blocks[b].body.iter().rev() {
                    let mut was_live = false;
                    if def_blk[id as usize] != usize::MAX {
                        let ci = cross_idx[id as usize];
                        if ci != u32::MAX {
                            let w = (ci as usize) / 64;
                            let bit = 1u64 << (ci & 63);
                            if live_cross[w] & bit != 0 {
                                live_cross[w] &= !bit;
                                cross_cnt -= 1;
                                was_live = true;
                            }
                        } else if live_local.remove(&id) {
                            was_live = true;
                        }
                    }
                    if !was_live && !self.has_effect(&effects, id) {
                        continue;
                    }
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(u) = v
                            && def_blk[u as usize] != usize::MAX
                        {
                            let ci = cross_idx[u as usize];
                            if ci != u32::MAX {
                                let w = (ci as usize) / 64;
                                let bit = 1u64 << (ci & 63);
                                if live_cross[w] & bit == 0 {
                                    live_cross[w] |= bit;
                                    cross_cnt += 1;
                                }
                            } else {
                                live_local.insert(u);
                            }
                        }
                    });
                    b_peak = b_peak.max(cross_cnt + live_local.len());
                }
                peak_in_blk[b] = b_peak;
                peak = peak.max(b_peak);
            }
            (cross_idx, words, live_in, live_out, peak_in_blk, peak)
        }
    }

    fn next(seed: &mut u64, n: usize) -> usize {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed >> 20) as usize % n
    }

    /// A module of `n` blocks that branch anywhere but to the entry (loops, side entries,
    /// blocks nothing reaches) and read any value from anywhere: liveness asks for no more.
    fn any_module(seed: &mut u64, n: usize) -> Module {
        let mut m = Module::default();
        let i32t = m.int(32);
        let blocks: Vec<usize> = (0..n).map(|_| m.new_block()).collect();
        let mut vals = vec![m.i32(0), m.i32(7)];
        let mut phis = Vec::new();
        for &b in &blocks {
            for _ in 0..if b == 0 { 0 } else { next(seed, 3) } {
                let p = m.phi(b, i32t);
                phis.push((b, p));
                vals.push(p);
            }
            for _ in 0..next(seed, 6) {
                let (x, y) = (vals[next(seed, vals.len())], vals[next(seed, vals.len())]);
                vals.push(m.bin(b, Bin::Add, x, y));
            }
        }
        for &b in &blocks {
            let mut to = || 1 + next(seed, n - 1);
            let (t, f) = (to(), to());
            let term = match next(seed, 8) {
                0 => Term::Ret,
                1..=3 => Term::Br(t),
                _ => {
                    let (x, y) = (vals[next(seed, vals.len())], vals[next(seed, vals.len())]);
                    Term::CondBr(m.cmp(b, pred::EQ, x, y), t, f)
                }
            };
            m.terminate(b, term);
        }
        // reads of values made further on, too
        for id in 0..m.insts.len() {
            if next(seed, 4) == 0
                && let Op::Bin(_, x, _, _) = &mut m.insts[id].op
            {
                *x = vals[next(seed, vals.len())];
            }
        }
        for (b, p) in phis {
            let from: Vec<usize> = (0..n)
                .filter(|&q| m.successors(q).contains(&b))
                .collect();
            let incoming = from.iter().map(|&q| (vals[next(seed, vals.len())], q)).collect();
            m.set_phi(p, incoming);
        }
        m
    }

    #[test]
    fn liveness_is_the_plain_solvers_on_any_control_flow() {
        let mut seed = 0x9E37_79B9_7F4A_7C15;
        let mut crossing = 0;
        for round in 0..600 {
            let m = any_module(&mut seed, 2 + round % 60);
            let tree = m.dominator_tree();
            let got = m.compute_liveness_info(&tree);
            assert_eq!(got, m.liveness_by_full_sweeps(&tree, 16), "module {round}");
            crossing += usize::from(got.1 > 1);
        }
        assert!(crossing > 100, "too few modules with more than 64 values across blocks");
    }

    #[test]
    fn liveness_keeps_self_edge_phi_uses_and_skips_dead_predecessors() {
        let mut m = Module::default();
        let ty = m.int(32);
        let one = m.i32(1);
        let entry = m.new_block();
        let dead = m.new_block();
        let header = m.new_block();
        let exit = m.new_block();
        let step = m.bin(entry, Bin::Add, one, one);
        // Span multiple words, with repeated reads of step and distinct backedge uses.
        for _ in 0..65 {
            let init = m.bin(entry, Bin::Add, step, one);
            let phi = m.phi(header, ty);
            let next = m.bin(header, Bin::Add, phi, step);
            m.set_phi(phi, vec![(init, entry), (next, header), (init, dead)]);
        }
        let cond = m.cmp(header, pred::EQ, step, one);
        m.terminate(entry, Term::Br(header));
        m.terminate(dead, Term::Br(header));
        m.terminate(header, Term::CondBr(cond, header, exit));
        m.terminate(exit, Term::Ret);

        let tree = m.dominator_tree();
        let got = m.compute_liveness_info(&tree);
        assert_eq!(got, m.liveness_by_full_sweeps(&tree, 16));
        let (_, words, _, out, _, _) = got;
        let live_count = |b: usize| {
            out[b * words..(b + 1) * words]
                .iter()
                .map(|w| w.count_ones())
                .sum::<u32>()
        };
        assert_eq!(live_count(dead), 0);
        assert_eq!(live_count(header), 66); // The 65 backedge values and step.
    }

    /// A value read only behind the innermost way out of a nest deeper than the sweeps go:
    /// the limit cuts its lifetime short, and must cut it at the same block.
    #[test]
    fn liveness_stops_at_the_same_sweep_in_a_deep_loop_nest() {
        const DEPTH: usize = 40;
        let mut m = Module::default();
        let (one, two) = (m.i32(1), m.i32(2));
        let entry = m.new_block();
        // heads[k] leads on to the head inside it, or to the latch of the loop inside it
        let heads: Vec<usize> = (0..DEPTH).map(|_| m.new_block()).collect();
        let latches: Vec<usize> = (0..=DEPTH).map(|_| m.new_block()).collect();
        let last = m.new_block();
        let v = m.bin(entry, Bin::Add, one, two);
        let c = m.cmp(entry, pred::EQ, one, two);
        m.terminate(entry, Term::Br(heads[0]));
        for k in 0..DEPTH {
            let inner = if k + 1 < DEPTH { heads[k + 1] } else { latches[DEPTH] };
            let out = if k == 0 { last } else { latches[k] };
            m.terminate(heads[k], Term::CondBr(c, inner, out));
        }
        for k in 1..=DEPTH {
            m.terminate(latches[k], Term::Br(heads[k - 1]));
        }
        m.terminate(latches[0], Term::Ret);
        let _ = m.bin(last, Bin::Add, v, one);
        m.terminate(last, Term::Ret);

        let tree = m.dominator_tree();
        let got = m.compute_liveness_info(&tree);
        assert_eq!(got, m.liveness_by_full_sweeps(&tree, 16));
        assert_ne!(got, m.liveness_by_full_sweeps(&tree, 1000), "the limit is not reached");
    }
}

/// [`Module::remat_across_bottlenecks`].
#[cfg(test)]
mod remat_tests {
    use super::super::super::{
        Attr, Bin, Cast, Const, Module, Op, Term, Ty, TypeDef, V, for_each_operand, pred,
    };
    use super::{REMAT_COPIES, REMAT_STATS, RematStats, TEST_CROSS_BLOCK_REMAT, TEST_REMAT_UNDO};

    /// A program under construction that reads a bound constant buffer. Block 0 is its entry.
    struct Prog {
        m: Module,
        i32t: Ty,
        f32t: Ty,
        handle: Ty,
        /// The buffer's annotated handle, made in the entry.
        cb: V,
    }

    impl Prog {
        fn new(native_vgprs: Option<u32>) -> Self {
            let mut m = Module::default();
            if let Some(v) = native_vgprs {
                m.set_native_vgprs(v);
            }
            let void = m.void();
            let main = m.func_ty(void, vec![]);
            m.function("main", main, None, true);
            let (i32t, f32t, i8t) = (m.int(32), m.float(), m.int(8));
            let p = m.ptr(i8t);
            let handle = m.named_struct("dx.types.Handle", vec![p]);
            let entry = m.new_block();
            let mut prog = Self {
                m,
                i32t,
                f32t,
                handle,
                cb: V::Const(0),
            };
            let bind = prog
                .m
                .named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
            let (zero, class, no) = (prog.m.i32(0), prog.m.i8(2), prog.m.bool(false));
            let bind = prog.m.aggregate(bind, &[zero, zero, zero, class]);
            let bound = prog.op(
                entry,
                "dx.op.createHandleFromBinding",
                handle,
                Attr::ReadNone,
                217,
                &[bind, zero, no],
            );
            prog.cb = prog.annotate(entry, bound, 13);
            prog
        }

        fn op(&mut self, b: usize, name: &str, ret: Ty, attr: Attr, code: u32, args: &[V]) -> V {
            let mut all = vec![self.m.i32(code)];
            all.extend(args);
            let tys = all.iter().map(|&v| self.m.type_of(v)).collect();
            let sig = self.m.func_ty(ret, tys);
            self.m.ptr(sig);
            let f = self.m.function(name, sig, Some(attr), false);
            self.m.call(b, f, all)
        }

        fn annotate(&mut self, b: usize, h: V, kind: u32) -> V {
            let i32t = self.i32t;
            let props = self
                .m
                .named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let (kind, zero) = (self.m.i32(kind), self.m.i32(0));
            let props = self.m.aggregate(props, &[kind, zero]);
            let handle = self.handle;
            self.op(
                b,
                "dx.op.annotateHandle",
                handle,
                Attr::ReadNone,
                216,
                &[h, props],
            )
        }

        /// A row of the constant buffer.
        fn row(&mut self, b: usize, row: u32) -> V {
            let ret = self
                .m
                .named_struct("dx.types.CBufRet.i32", vec![self.i32t; 4]);
            let (cb, row) = (self.cb, self.m.i32(row));
            self.op(
                b,
                "dx.op.cbufferLoadLegacy.i32",
                ret,
                Attr::ReadOnly,
                59,
                &[cb, row],
            )
        }

        /// One word of the constant buffer, by a read of its own.
        fn word(&mut self, b: usize, row: u32, lane: u32) -> V {
            let row = self.row(b, row);
            self.m.extract(b, row, lane)
        }

        /// A value of the thread's own.
        fn lane(&mut self, b: usize, n: u32) -> V {
            let (n, i32t) = (self.m.i32(n), self.i32t);
            self.op(
                b,
                "dx.op.threadIdInGroup.i32",
                i32t,
                Attr::ReadNone,
                95,
                &[n],
            )
        }

        /// An annotated handle of the view heap.
        fn view(&mut self, b: usize, index: V, non_uniform: bool) -> V {
            let (no, flag, handle) = (self.m.bool(false), self.m.bool(non_uniform), self.handle);
            let made = self.op(
                b,
                "dx.op.createHandleFromHeap",
                handle,
                Attr::ReadNone,
                218,
                &[index, no, flag],
            );
            self.annotate(b, made, 2)
        }

        fn texel(&mut self, b: usize, view: V, x: V) -> V {
            let ret = self
                .m
                .named_struct("dx.types.ResRet.f32", vec![self.f32t; 4]);
            let r = self.op(
                b,
                "dx.op.textureLoad.f32",
                ret,
                Attr::ReadOnly,
                66,
                &[view, x],
            );
            self.m.extract(b, r, 0)
        }

        /// A screen-space derivative of `v`.
        fn ddx(&mut self, b: usize, v: V) -> V {
            let f32t = self.f32t;
            self.op(b, "dx.op.unary.f32", f32t, Attr::ReadNone, 83, &[v])
        }

        fn out(&mut self, b: usize, v: V) {
            let void = self.m.void();
            let name = match self.m.types[self.m.type_of(v).0 as usize] {
                TypeDef::Float => "dx.op.storeOutput.f32",
                _ => "dx.op.storeOutput.i32",
            };
            self.op(b, name, void, Attr::NoUnwind, 5, &[v]);
        }

        /// `n` values of block `b` alive at once: a bottleneck.
        fn crowd(&mut self, b: usize, n: u32, from: V) {
            let made: Vec<V> = (0..n)
                .map(|k| {
                    let k = self.m.i32(0x9e37 + k * 7);
                    self.m.bin(b, Bin::Xor, from, k)
                })
                .collect();
            let mut sum = made[0];
            for &v in &made[1..] {
                sum = self.m.bin(b, Bin::Add, sum, v);
            }
            self.out(b, sum);
        }

        fn block(&mut self) -> usize {
            self.m.new_block()
        }

        fn peaks(&self) -> (Vec<usize>, usize) {
            let live = self.m.compute_liveness_info(&self.m.dominator_tree());
            (live.4, live.5)
        }

        fn holds(&self, b: usize, v: V) -> bool {
            matches!(v, V::Inst(id) if self.m.blocks[b].body.contains(&id))
        }

        /// The instructions of block `b` that call `name`.
        fn calls(&self, b: usize, name: &str) -> usize {
            let body = self.m.blocks[b].body.iter();
            body.filter(|&&id| {
                matches!(&self.m.insts[id as usize].op,
                    Op::Call(f, _) if self.m.funcs[*f as usize].name == name)
            })
            .count()
        }

        /// The pass alone, on the program as it stands; checks what holds of every run of it.
        fn remat(&mut self) -> RematStats {
            REMAT_STATS.set(RematStats::ZERO);
            REMAT_COPIES.with(|c| c.borrow_mut().clear());
            let m = &mut self.m;
            let empty: Vec<bool> = m.blocks.iter().map(|b| b.body.is_empty()).collect();
            let tree = m.dominator_tree();
            let mut uniform = m.wave_uniform_int_scalars();
            let mut live = m.compute_liveness_info_for(&tree, uniform.as_deref());
            let before = live.clone();
            let changed = m.remat_across_bottlenecks(&tree, &mut uniform, &mut live);
            let stats = REMAT_STATS.get();
            assert_eq!(changed, stats.kept > 0);
            // The facts handed back are the program's own.
            let fresh = m.wave_uniform_int_scalars();
            assert_eq!(uniform, fresh);
            assert_eq!(live, m.compute_liveness_info_for(&tree, fresh.as_deref()));
            // No block is fuller than the fullest was, and none that was empty has a body.
            assert!(live.5 <= before.5);
            assert!(live.4.iter().all(|&p| p <= before.5));
            for (b, &was) in empty.iter().enumerate() {
                assert!(!was || m.blocks[b].body.is_empty(), "block {b} was empty");
            }
            well_formed(m);
            stats
        }
    }

    /// Every instruction stands once, after what it reads.
    fn well_formed(m: &Module) {
        let tree = m.dominator_tree();
        let mut home = vec![usize::MAX; m.insts.len()];
        let mut at = vec![0usize; m.insts.len()];
        for &b in &tree.order {
            let blk = &m.blocks[b];
            for (k, &id) in blk.phis.iter().chain(&blk.body).enumerate() {
                assert_eq!(home[id as usize], usize::MAX, "%{id} stands twice");
                home[id as usize] = b;
                at[id as usize] = (k + 1).saturating_sub(blk.phis.len());
            }
        }
        let made = |u: u32, b: usize, before: usize| {
            let h = home[u as usize];
            assert_ne!(h, usize::MAX, "%{u} is read and made nowhere");
            let first = if h == b {
                at[u as usize] < before
            } else {
                Module::dominates(&tree.idom, h, b)
            };
            assert!(first, "%{u} is read in block {b} before it is made");
        };
        for &b in &tree.order {
            let blk = &m.blocks[b];
            for &p in &blk.phis {
                let Op::Phi(incoming) = &m.insts[p as usize].op else {
                    panic!("a join that is none")
                };
                for &(v, from) in incoming {
                    if let V::Inst(u) = v
                        && tree.number[from] != usize::MAX
                    {
                        made(u, from, usize::MAX);
                    }
                }
            }
            for (k, &id) in blk.body.iter().enumerate() {
                for_each_operand(&m.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v {
                        made(u, b, k + 1);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = blk.term {
                made(c, b, usize::MAX);
            }
        }
    }

    /// Entry, a bottleneck of `crowd` values and an exit: `(program, bottleneck, exit)`.
    /// The entry holds one value of the thread's own, the crowd's seed.
    fn three_blocks(native_vgprs: Option<u32>, crowd: u32) -> (Prog, usize, usize, V) {
        let mut p = Prog::new(native_vgprs);
        let (hot, exit) = (p.block(), p.block());
        let seed = p.lane(0, 0);
        p.m.terminate(0, Term::Br(hot));
        p.crowd(hot, crowd, seed);
        p.m.terminate(hot, Term::Br(exit));
        p.m.terminate(exit, Term::Ret);
        (p, hot, exit, seed)
    }

    #[test]
    fn a_constant_buffer_word_held_across_a_bottleneck_is_read_again_below_it() {
        let (mut p, hot, exit, _) = three_blocks(None, 100);
        // Eight words of four rows, made in the entry and read in the exit alone.
        let words: Vec<V> = (0..8).map(|k| p.word(0, k / 2, k % 4)).collect();
        for &w in &words {
            p.out(exit, w);
        }
        let (peaks, peak) = p.peaks();
        assert_eq!((peaks[hot], peak), (100 + 8, 100 + 8));
        let entry = p.m.blocks[0].body.len();
        let stats = p.remat();
        assert_eq!(
            (stats.programs, stats.kept, stats.undone, stats.moved),
            (1, 1, 0, 8)
        );
        // Each word's read and lane are made again (the bound handle is read as it is)...
        assert_eq!((stats.added, stats.removed), (16, 16));
        assert_eq!(p.calls(exit, "dx.op.cbufferLoadLegacy.i32"), 8);
        // ...and nothing of them is left in the entry, nor anything new in the bottleneck.
        assert_eq!(p.m.blocks[0].body.len(), entry - 16);
        assert!(words.iter().all(|&w| !p.holds(0, w)));
        let (peaks, peak) = p.peaks();
        assert_eq!((peaks[hot], peak), (100, 100));
        assert_eq!((stats.peak_before, stats.peak_after), (108, 100));
        // The copies stand at the top of the exit, each read before its lane.
        let top = &p.m.blocks[exit].body[..16];
        for pair in top.chunks(2) {
            assert!(matches!(p.m.insts[pair[0] as usize].op, Op::Call(..)));
            assert!(
                matches!(p.m.insts[pair[1] as usize].op, Op::Extract(V::Inst(r), _) if r == pair[0])
            );
        }
    }

    #[test]
    fn lanes_of_one_row_share_the_read_made_again() {
        let (mut p, _, exit, _) = three_blocks(None, 100);
        let row = p.row(0, 3);
        let lanes: Vec<V> = (0..4).map(|k| p.m.extract(0, row, k)).collect();
        for &l in &lanes {
            p.out(exit, l);
        }
        let stats = p.remat();
        assert_eq!((stats.moved, stats.added, stats.removed), (4, 5, 5));
        assert_eq!(p.calls(exit, "dx.op.cbufferLoadLegacy.i32"), 1);
        assert_eq!(p.calls(0, "dx.op.cbufferLoadLegacy.i32"), 0);
    }

    #[test]
    fn offsets_of_one_base_leave_the_base_alone_across_the_bottleneck() {
        let (mut p, hot, exit, _) = three_blocks(None, 100);
        // A per-thread base no pass may compute again, and six constant offsets of it.
        let base = p.lane(0, 1);
        let offsets: Vec<V> = (1..=6)
            .map(|k| {
                let k = p.m.i32(k * 16);
                p.m.bin(0, Bin::Add, base, k)
            })
            .collect();
        p.out(exit, base);
        for &o in &offsets {
            p.out(exit, o);
        }
        let before = p.peaks().0[hot];
        let stats = p.remat();
        assert_eq!((stats.moved, stats.added, stats.removed), (6, 6, 6));
        assert_eq!(p.peaks().0[hot], before - 6);
        assert!(p.holds(0, base) && offsets.iter().all(|&o| !p.holds(0, o)));
    }

    #[test]
    fn a_value_read_in_two_branches_is_made_once_above_both() {
        let mut p = Prog::new(None);
        let [hot, fork, left, right, join] = [(); 5].map(|()| p.block());
        let seed = p.lane(0, 0);
        let shift = p.m.i32(3);
        let word = p.word(0, 0, 0);
        let scaled = p.m.bin(0, Bin::Shl, word, shift);
        p.m.terminate(0, Term::Br(hot));
        p.crowd(hot, 100, seed);
        p.m.terminate(hot, Term::Br(fork));
        let zero = p.m.i32(0);
        let c = p.m.cmp(fork, pred::NE, seed, zero);
        p.m.terminate(fork, Term::CondBr(c, left, right));
        for b in [left, right] {
            p.out(b, scaled);
            p.m.terminate(b, Term::Br(join));
        }
        p.m.terminate(join, Term::Ret);
        let stats = p.remat();
        // The word, its read and the shift, once, in the block above both reads.
        assert_eq!((stats.moved, stats.added, stats.removed), (1, 3, 3));
        let top = &p.m.blocks[fork].body[..3];
        assert!(matches!(
            p.m.insts[top[2] as usize].op,
            Op::Bin(Bin::Shl, ..)
        ));
        assert_eq!(p.calls(fork, "dx.op.cbufferLoadLegacy.i32"), 1);
        assert_eq!(p.calls(left, "dx.op.cbufferLoadLegacy.i32"), 0);
        assert_eq!(p.calls(right, "dx.op.cbufferLoadLegacy.i32"), 0);
    }

    #[test]
    fn an_empty_block_above_two_branches_stays_empty() {
        let mut p = Prog::new(None);
        let [hot, fork, left, right, join] = [(); 5].map(|()| p.block());
        let seed = p.lane(0, 0);
        let word = p.word(0, 0, 0);
        let zero = p.m.i32(0);
        let c = p.m.cmp(0, pred::NE, seed, zero);
        p.m.terminate(0, Term::Br(hot));
        p.crowd(hot, 100, seed);
        p.m.terminate(hot, Term::Br(fork));
        // The fork holds nothing but its branch: a copy goes to each side instead.
        p.m.terminate(fork, Term::CondBr(c, left, right));
        for b in [left, right] {
            p.out(b, word);
            p.m.terminate(b, Term::Br(join));
        }
        p.m.terminate(join, Term::Ret);
        let stats = p.remat();
        assert_eq!((stats.moved, stats.added, stats.removed), (1, 4, 2));
        assert!(p.m.blocks[fork].body.is_empty());
        assert_eq!(p.calls(left, "dx.op.cbufferLoadLegacy.i32"), 1);
        assert_eq!(p.calls(right, "dx.op.cbufferLoadLegacy.i32"), 1);
    }

    #[test]
    fn a_read_ahead_of_the_bottleneck_keeps_the_original() {
        let mut p = Prog::new(None);
        let [early, hot, exit] = [(); 3].map(|()| p.block());
        let seed = p.lane(0, 0);
        let word = p.word(0, 2, 1);
        p.m.terminate(0, Term::Br(early));
        p.out(early, word);
        p.m.terminate(early, Term::Br(hot));
        p.crowd(hot, 100, seed);
        p.m.terminate(hot, Term::Br(exit));
        p.out(exit, word);
        p.m.terminate(exit, Term::Ret);
        let before = p.peaks().0[hot];
        let stats = p.remat();
        assert_eq!((stats.moved, stats.added, stats.removed), (1, 2, 0));
        assert!(
            p.holds(0, word),
            "the read ahead of the bottleneck takes the original"
        );
        assert_eq!(p.peaks().0[hot], before - 1);
        let last = *p.m.blocks[early].body.last().unwrap();
        assert!(matches!(&p.m.insts[last as usize].op, Op::Call(_, a) if a[1] == word));
    }

    #[test]
    fn nothing_is_made_again_inside_a_loop_its_value_is_made_outside_of() {
        // entry -> hot -> loop (reads the word each time round) -> exit
        let mut p = Prog::new(None);
        let [hot, body, exit] = [(); 3].map(|()| p.block());
        let seed = p.lane(0, 0);
        let word = p.word(0, 0, 0);
        p.m.terminate(0, Term::Br(hot));
        p.crowd(hot, 100, seed);
        p.m.terminate(hot, Term::Br(body));
        let i = p.m.phi(body, p.i32t);
        let (zero, one, four) = (p.m.i32(0), p.m.i32(1), p.m.i32(4));
        p.out(body, word);
        let next = p.m.bin(body, Bin::Add, i, one);
        p.m.set_phi(i, vec![(zero, hot), (next, body)]);
        let c = p.m.cmp(body, pred::IULT, next, four);
        p.m.terminate(body, Term::CondBr(c, body, exit));
        p.m.terminate(exit, Term::Ret);
        let size = p.m.insts.len();
        let stats = p.remat();
        assert_eq!((stats.programs, stats.kept, stats.moved), (1, 0, 0));
        assert_eq!(p.m.insts.len(), size);
        assert!(p.holds(0, word));
    }

    #[test]
    fn a_value_held_over_a_loop_is_made_again_behind_it() {
        // entry -> loop (the bottleneck, each time round) -> exit (reads the word)
        let mut p = Prog::new(None);
        let [body, exit] = [(); 2].map(|()| p.block());
        let seed = p.lane(0, 0);
        let word = p.word(0, 0, 0);
        p.m.terminate(0, Term::Br(body));
        let i = p.m.phi(body, p.i32t);
        let (zero, one, four) = (p.m.i32(0), p.m.i32(1), p.m.i32(4));
        p.crowd(body, 100, seed);
        let next = p.m.bin(body, Bin::Add, i, one);
        p.m.set_phi(i, vec![(zero, 0), (next, body)]);
        let c = p.m.cmp(body, pred::IULT, next, four);
        p.m.terminate(body, Term::CondBr(c, body, exit));
        p.out(exit, word);
        p.m.terminate(exit, Term::Ret);
        let before = p.peaks().0[body];
        let stats = p.remat();
        assert_eq!((stats.moved, stats.added, stats.removed), (1, 2, 2));
        assert_eq!(p.peaks().0[body], before - 1);
        assert_eq!(p.calls(exit, "dx.op.cbufferLoadLegacy.i32"), 1);
        assert_eq!(p.calls(body, "dx.op.cbufferLoadLegacy.i32"), 0);
    }

    #[test]
    fn a_uniform_view_is_opened_again_with_its_annotation_and_index() {
        let (mut p, hot, exit, seed) = three_blocks(None, 100);
        let (index, two) = (p.word(0, 1, 0), p.m.i32(2));
        let index = p.m.bin(0, Bin::Add, index, two);
        let view = p.view(0, index, false);
        let texel = p.texel(exit, view, seed);
        p.out(exit, texel);
        let before = p.peaks().0[hot];
        let stats = p.remat();
        // create + annotate, and what the index takes: the read, its lane and the add would
        // be five instructions for one value, more than one place may take.
        assert_eq!(stats.moved, 0);
        // With the index held anyway, the handle alone is opened again.
        let (mut p, hot2, exit, seed) = three_blocks(None, 100);
        let (index, two) = (p.word(0, 1, 0), p.m.i32(2));
        let index = p.m.bin(0, Bin::Add, index, two);
        let view = p.view(0, index, false);
        let texel = p.texel(exit, view, seed);
        p.out(exit, texel);
        p.out(exit, index);
        let stats = p.remat();
        assert_eq!((hot, before), (hot2, p.peaks().0[hot2] + 1));
        assert!(stats.moved >= 1 && !p.holds(0, view));
        assert_eq!(p.calls(0, "dx.op.createHandleFromHeap"), 0);
        assert_eq!(p.calls(exit, "dx.op.createHandleFromHeap"), 1);
        // (one annotation for the constant buffer's handle stays in the entry)
        assert_eq!(p.calls(0, "dx.op.annotateHandle"), 1);
        assert_eq!(p.calls(exit, "dx.op.annotateHandle"), 1);
    }

    #[test]
    fn floats_derivative_operands_non_uniform_views_and_undefined_values_stay() {
        let (mut p, _, exit, seed) = three_blocks(None, 100);
        let f32t = p.f32t;
        let word = |p: &mut Prog, k: u32| p.word(0, 4 + k, 0);
        // A float product of two values that are held to the exit anyway (made again it
        // would cost one instruction and free one register): a driver may fuse it with
        // what stands next to it.
        let w = word(&mut p, 0);
        let x = p.m.cast(0, Cast::Bitcast, w, f32t);
        let a = p.ddx(0, x);
        let b = p.ddx(0, a);
        let product = p.m.bin(0, Bin::Mul, a, b);
        for v in [product, a, b] {
            p.out(exit, v);
        }
        // A value a derivative reads: the lanes beside this one must have made it too.
        let w = word(&mut p, 2);
        let coarse = p.m.cast(0, Cast::Bitcast, w, f32t);
        let slope = p.ddx(exit, coarse);
        p.out(exit, slope);
        // The index of a non-uniform view, and the view.
        let (w, one) = (word(&mut p, 3), p.m.i32(1));
        let index = p.m.bin(0, Bin::Add, w, one);
        let view = p.view(0, index, true);
        let texel = p.texel(exit, view, seed);
        p.out(exit, texel);
        let late = p.view(exit, index, true);
        let texel = p.texel(exit, late, seed);
        p.out(exit, texel);
        // An undefined operand, a shift by a value, a division and a wave's own value.
        let (w, undef) = (word(&mut p, 4), p.m.undef(p.i32t));
        let loose = p.m.bin(0, Bin::Add, w, undef);
        let w = word(&mut p, 5);
        let shifted = p.m.bin(0, Bin::Shl, w, seed);
        let w = word(&mut p, 6);
        let divided = p.m.bin(0, Bin::UDiv, w, seed);
        for v in [loose, shifted, divided, seed] {
            p.out(exit, v);
        }
        let (entry, size) = (p.m.blocks[0].body.clone(), p.m.insts.len());
        let stats = p.remat();
        assert_eq!(
            (stats.programs, stats.kept, stats.undone, stats.moved),
            (1, 0, 0, 0)
        );
        assert_eq!((&p.m.blocks[0].body, p.m.insts.len()), (&entry, size));
    }

    #[test]
    fn programs_under_the_threshold_keep_every_instruction() {
        // 92 live values run it whatever the console's count, 84 with 80 registers there,
        // nothing with fewer than 64.
        for (native, crowd, runs) in [
            (None, 83, false),
            (None, 84, true),
            (Some(79), 83, false),
            (Some(80), 75, false),
            (Some(80), 76, true),
            (Some(63), 200, false),
        ] {
            let (mut p, _, exit, _) = three_blocks(native, crowd);
            let words: Vec<V> = (0..8).map(|k| p.word(0, k, 0)).collect();
            for &w in &words {
                p.out(exit, w);
            }
            let bodies: Vec<Vec<u32>> = p.m.blocks.iter().map(|b| b.body.clone()).collect();
            let size = p.m.insts.len();
            let stats = p.remat();
            assert_eq!(stats.programs == 1, runs, "{native:?} {crowd}");
            if !runs {
                assert_eq!(stats, RematStats::ZERO);
                assert_eq!(p.m.insts.len(), size);
                assert!(
                    p.m.blocks
                        .iter()
                        .zip(&bodies)
                        .all(|(b, was)| b.body == *was)
                );
            } else {
                assert_eq!(stats.moved, 8);
            }
        }
    }

    #[test]
    fn a_round_that_fails_its_measurement_is_undone_to_the_instruction() {
        let (mut p, _, exit, _) = three_blocks(None, 100);
        let (w, three) = (p.word(0, 0, 0), p.m.i32(3));
        let scaled = p.m.bin(0, Bin::Mul, w, three);
        p.out(exit, scaled);
        let dump = |m: &Module| {
            let blocks: Vec<_> = m
                .blocks
                .iter()
                .map(|b| (b.phis.clone(), b.body.clone()))
                .collect();
            let insts: Vec<String> = m.insts.iter().map(|i| format!("{:?}", i.op)).collect();
            (blocks, insts)
        };
        let was = dump(&p.m);
        TEST_REMAT_UNDO.set(true);
        let stats = p.remat();
        TEST_REMAT_UNDO.set(false);
        assert_eq!((stats.kept, stats.undone, stats.moved), (0, 1, 0));
        assert_eq!(dump(&p.m), was);
        // The same round, measured as it is, is kept.
        assert_eq!(p.remat().moved, 1);
    }

    #[test]
    fn a_round_that_leaves_the_fullest_block_as_full_costs_no_instruction() {
        // Two bottlenecks in a row. The first reads the word itself, so only the second
        // holds it without a read of it.
        let build = |first: u32, second: u32| {
            let mut p = Prog::new(None);
            let [a, b, exit] = [(); 3].map(|()| p.block());
            let seed = p.lane(0, 0);
            let word = p.word(0, 0, 0);
            p.m.terminate(0, Term::Br(a));
            p.crowd(a, first, seed);
            p.out(a, word);
            p.m.terminate(a, Term::Br(b));
            p.crowd(b, second, seed);
            p.m.terminate(b, Term::Br(exit));
            p.out(exit, word);
            p.m.terminate(exit, Term::Ret);
            (p, a, b)
        };
        // The fuller one reads it: the other would hold one value fewer, the program
        // would not, and so nothing is made again.
        let (mut p, a, b) = build(104, 100);
        let bodies: Vec<Vec<u32>> = p.m.blocks.iter().map(|b| b.body.clone()).collect();
        let size = p.m.insts.len();
        let (peaks, peak) = p.peaks();
        assert!(peaks[a] == peak && peaks[b] < peak && peaks[b] + 16 >= peak);
        let stats = p.remat();
        assert_eq!(
            (stats.programs, stats.kept, stats.undone),
            (1, 0, 1),
            "{stats:?}"
        );
        assert_eq!((stats.moved, stats.added, stats.removed), (0, 0, 0));
        assert_eq!(p.m.insts.len(), size);
        assert!(
            p.m.blocks
                .iter()
                .zip(&bodies)
                .all(|(b, was)| b.body == *was)
        );
        assert_eq!(p.peaks(), (peaks, peak));
        // The other way around the fullest block is the one relieved: the read behind
        // it takes a copy, the read ahead of it the word as it was made.
        let (mut p, a, b) = build(100, 104);
        let (peaks, peak) = p.peaks();
        assert!(peaks[b] == peak && peaks[a] < peak);
        let stats = p.remat();
        assert_eq!(
            (stats.kept, stats.undone, stats.moved),
            (1, 0, 1),
            "{stats:?}"
        );
        assert_eq!((stats.added, stats.removed), (2, 0));
        assert_eq!(p.peaks().1, peak - 1);
    }

    #[test]
    fn a_round_that_only_makes_room_is_kept_once_the_next_lowers_the_peak() {
        // Two bottlenecks as full as each other. `masked` takes four instructions to
        // make again; it is held across both, and read between them and at the end.
        // `sum` is made of it between them and held across the second.
        let mut p = Prog::new(None);
        let [first, between, second, exit] = [(); 4].map(|()| p.block());
        let seed = p.lane(0, 0);
        let (three, mask, one) = (p.m.i32(3), p.m.i32(0xff), p.m.i32(1));
        let word = p.word(0, 0, 0);
        let shifted = p.m.bin(0, Bin::Shl, word, three);
        let masked = p.m.bin(0, Bin::And, shifted, mask);
        p.m.terminate(0, Term::Br(first));
        p.crowd(first, 100, seed);
        p.m.terminate(first, Term::Br(between));
        let sum = p.m.bin(between, Bin::Add, masked, one);
        p.m.terminate(between, Term::Br(second));
        p.crowd(second, 100, seed);
        p.m.terminate(second, Term::Br(exit));
        for v in [masked, sum] {
            p.out(exit, v);
        }
        p.m.terminate(exit, Term::Ret);
        let (peaks, peak) = p.peaks();
        assert_eq!((peaks[first], peaks[second]), (peak, peak));
        // The first round moves `masked` below the first bottleneck alone: with it,
        // `sum` is an instruction too many to make again at the end. The second
        // bottleneck is as full as it was, and so is the program. The next round finds
        // the copy at the end as well, and `sum` beside it: now the program holds less,
        // and both rounds are kept.
        let stats = p.remat();
        assert_eq!(
            (stats.kept, stats.undone, stats.moved),
            (2, 0, 3),
            "{stats:?}"
        );
        assert_eq!((stats.added, stats.removed), (9, 9));
        assert_eq!((stats.peak_before, stats.peak_after), (peak, peak - 1));
        let (peaks, now) = p.peaks();
        assert_eq!((now, peaks[second]), (peak - 1, peak - 2));
        assert_eq!(p.calls(0, "dx.op.cbufferLoadLegacy.i32"), 0);
        assert_eq!(p.calls(between, "dx.op.cbufferLoadLegacy.i32"), 0);
        assert_eq!(p.calls(exit, "dx.op.cbufferLoadLegacy.i32"), 1);
    }

    #[test]
    fn the_switch_and_the_rematerialization_switch_both_turn_it_off() {
        let program = || {
            let (mut p, _, exit, _) = three_blocks(None, 100);
            let w = p.word(0, 0, 0);
            p.out(exit, w);
            p
        };
        let run = |on: bool, remat: bool| {
            let mut p = program();
            REMAT_STATS.set(RematStats::ZERO);
            TEST_CROSS_BLOCK_REMAT.set(Some(on));
            p.m.relieve_pressure(remat, true);
            TEST_CROSS_BLOCK_REMAT.set(None);
            well_formed(&p.m);
            REMAT_STATS.get()
        };
        assert_eq!(run(false, true), RematStats::ZERO);
        assert_eq!(run(true, false), RematStats::ZERO);
        assert_eq!(run(true, true).moved, 1);
    }

    fn mix(x: u64) -> u64 {
        let mut z = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn pick(seed: &mut u64, n: usize) -> usize {
        *seed = mix(*seed);
        (*seed >> 11) as usize % n
    }

    /// A value of one thread: a scalar's bits, or the lanes of a struct.
    #[derive(Debug, Clone, PartialEq)]
    enum Val {
        One(u64),
        Many(Vec<u64>),
    }

    /// What one thread of the program wrote, and how often it ran each block.
    #[derive(Debug, PartialEq)]
    struct Ran {
        out: Vec<u64>,
        blocks: Vec<usize>,
    }

    /// Runs one thread of `m` in a world (the constant buffer's words, the textures'
    /// texels and the thread's place) that `world` numbers.
    fn run(m: &Module, world: u64) -> Ran {
        fn value(m: &Module, vals: &[Option<Val>], v: V) -> Val {
            match v {
                V::Inst(i) => vals[i as usize].clone().expect("made before it is read"),
                V::Const(c) => match &m.consts[c as usize] {
                    (ty, Const::Int(x)) => {
                        let bits = m.int_bits(*ty).expect("an integer");
                        Val::One(*x as u64 & (!0 >> (64 - bits)))
                    }
                    (_, Const::Float(bits)) => Val::One(u64::from(*bits)),
                    (_, Const::Half(bits)) => Val::One(u64::from(*bits)),
                    (_, Const::Undef) => Val::One(0x0bad_5eed),
                    // (a binding or the properties of a resource: by its name)
                    (_, Const::Aggregate(_)) => Val::One(mix(u64::from(c) ^ 0xa66)),
                },
                V::Global(g) | V::Func(g) => Val::One(u64::from(g)),
            }
        }
        let mut vals: Vec<Option<Val>> = vec![None; m.insts.len()];
        let mut ran = Ran {
            out: Vec::new(),
            blocks: vec![0; m.blocks.len()],
        };
        let (mut b, mut from) = (0, usize::MAX);
        for _ in 0..10_000 {
            ran.blocks[b] += 1;
            let blk = &m.blocks[b];
            // (the joins of a block read all at once)
            let joined: Vec<Val> = blk
                .phis
                .iter()
                .map(|&p| {
                    let Op::Phi(incoming) = &m.insts[p as usize].op else {
                        panic!("a join that is none")
                    };
                    let entry = incoming.iter().find(|e| e.1 == from).expect("an edge");
                    value(m, &vals, entry.0)
                })
                .collect();
            for (&p, v) in blk.phis.iter().zip(joined) {
                vals[p as usize] = Some(v);
            }
            for &id in &blk.body {
                let inst = &m.insts[id as usize];
                let one = |v: V| match value(m, &vals, v) {
                    Val::One(x) => x,
                    Val::Many(_) => panic!("a struct read as a scalar"),
                };
                let bits = m.int_bits(inst.ty);
                let narrow = |x: u64| x & (!0 >> (64 - bits.expect("an integer")));
                let wide = |x: u64, bits: u32| ((x << (64 - bits)) as i64) >> (64 - bits);
                let float = |x: u64| f32::from_bits(x as u32);
                let made = match &inst.op {
                    Op::Bin(op, a, b, _) => {
                        let (x, y) = (one(*a), one(*b));
                        Val::One(match bits {
                            Some(n) => narrow(match op {
                                Bin::Add => x.wrapping_add(y),
                                Bin::Sub => x.wrapping_sub(y),
                                Bin::Mul => x.wrapping_mul(y),
                                Bin::And => x & y,
                                Bin::Or => x | y,
                                Bin::Xor => x ^ y,
                                Bin::Shl => x << (y % u64::from(n)),
                                Bin::LShr => x >> (y % u64::from(n)),
                                Bin::AShr => (wide(x, n) >> (y % u64::from(n))) as u64,
                                Bin::UDiv => x.checked_div(y).unwrap_or(!0),
                                _ => panic!("not interpreted: {op:?}"),
                            }),
                            None => u64::from(
                                match op {
                                    Bin::Add => float(x) + float(y),
                                    Bin::Sub => float(x) - float(y),
                                    Bin::Mul => float(x) * float(y),
                                    _ => panic!("not interpreted: {op:?}"),
                                }
                                .to_bits(),
                            ),
                        })
                    }
                    Op::Cast(cast, v) => {
                        let x = one(*v);
                        let from = m.int_bits(m.type_of(*v));
                        Val::One(match cast {
                            Cast::Bitcast | Cast::ZExt => x,
                            Cast::Trunc => narrow(x),
                            Cast::SExt => narrow(wide(x, from.expect("an integer")) as u64),
                            Cast::UiToFp => u64::from((x as f32).to_bits()),
                            Cast::SiToFp => {
                                u64::from((wide(x, from.expect("an integer")) as f32).to_bits())
                            }
                            _ => panic!("not interpreted: {cast:?}"),
                        })
                    }
                    Op::Cmp(p, a, b) => {
                        let (x, y) = (one(*a), one(*b));
                        Val::One(u64::from(match *p {
                            pred::EQ => x == y,
                            pred::NE => x != y,
                            pred::IULT => x < y,
                            pred::IUGT => x > y,
                            _ => panic!("not interpreted: predicate {p}"),
                        }))
                    }
                    Op::Select(c, t, f) => value(m, &vals, if one(*c) & 1 != 0 { *t } else { *f }),
                    Op::Extract(v, lane) => match value(m, &vals, *v) {
                        Val::Many(lanes) => Val::One(lanes[*lane as usize]),
                        Val::One(_) => panic!("a lane of a scalar"),
                    },
                    Op::Call(f, args) => {
                        let name = m.funcs[*f as usize]
                            .name
                            .strip_prefix("dx.op.")
                            .expect("an op");
                        let a: Vec<u64> = args.iter().map(|&v| one(v)).collect();
                        let hash = |tag: u64| a.iter().fold(mix(tag), |h, &x| mix(h ^ x));
                        let read = |tag: u64| {
                            let lanes = (0..4).map(|k| mix(hash(tag) ^ world ^ k) & 0xffff_ffff);
                            Val::Many(lanes.collect())
                        };
                        match name.split('.').next().expect("a name") {
                            "createHandleFromBinding" => Val::One(hash(1)),
                            "createHandleFromHeap" => Val::One(hash(2)),
                            "annotateHandle" => Val::One(hash(3)),
                            "cbufferLoadLegacy" => read(4),
                            "textureLoad" => read(5),
                            "threadIdInGroup" => Val::One(mix(hash(6) ^ world) & 0xffff_ffff),
                            // (of this thread alone here: no pass may move what it reads)
                            "unary" => Val::One(mix(hash(7)) & 0xffff_ffff),
                            "binary" => Val::One(match a[0] {
                                39 => a[1].max(a[2]),
                                40 => a[1].min(a[2]),
                                code => panic!("not interpreted: binary {code}"),
                            }),
                            "storeOutput" => {
                                ran.out.push(a[1]);
                                Val::One(0)
                            }
                            other => panic!("not interpreted: {other}"),
                        }
                    }
                    op => panic!("not interpreted: {op:?}"),
                };
                vals[id as usize] = Some(made);
            }
            from = b;
            b = match blk.term.expect("a block that ends") {
                Term::Ret => return ran,
                Term::Br(t) => t,
                Term::CondBr(c, t, f) => match value(m, &vals, c) {
                    Val::One(x) if x & 1 != 0 => t,
                    _ => f,
                },
            };
        }
        panic!("the program does not end")
    }

    /// What a block of a random program may read: integers, and views opened above it.
    #[derive(Clone)]
    struct Scope {
        ints: Vec<V>,
        views: Vec<V>,
    }

    /// A random program of branches, joins, loops and bottlenecks.
    struct Random {
        p: Prog,
        seed: u64,
        crowds: usize,
    }

    impl Random {
        fn int(&mut self, scope: &Scope) -> V {
            scope.ints[pick(&mut self.seed, scope.ints.len())]
        }

        /// One more value in block `b`, cheap or not.
        fn define(&mut self, b: usize, scope: &mut Scope) {
            let (a, c) = (self.int(scope), self.int(scope));
            let k = 1 + pick(&mut self.seed, 7) as u32;
            let (k, i32t, f32t) = (self.p.m.i32(k), self.p.i32t, self.p.f32t);
            let m = &mut self.p.m;
            let made = match pick(&mut self.seed, 16) {
                0..=2 => {
                    let (row, lane) = (pick(&mut self.seed, 6), pick(&mut self.seed, 4));
                    self.p.word(b, row as u32, lane as u32)
                }
                3 => m.bin(b, Bin::Add, a, k),
                4 => m.bin(b, Bin::Shl, a, k),
                5 => m.bin(b, Bin::LShr, a, k),
                6 => m.bin(b, Bin::And, a, c),
                7 => m.bin(b, Bin::Mul, a, k),
                8 => m.bin(b, Bin::Xor, a, c),
                9 => {
                    let i16t = m.int(16);
                    let low = m.cast(b, Cast::Trunc, a, i16t);
                    m.cast(b, Cast::SExt, low, i32t)
                }
                10 => {
                    let wider = self
                        .p
                        .op(b, "dx.op.binary.i32", i32t, Attr::ReadNone, 39, &[a, c]);
                    self.p.m.bin(b, Bin::Sub, wider, k)
                }
                11 => {
                    // Float arithmetic between two casts: stays where it is.
                    let (x, y) = (
                        m.cast(b, Cast::Bitcast, a, f32t),
                        m.cast(b, Cast::UiToFp, c, f32t),
                    );
                    let product = m.bin(b, Bin::Mul, x, y);
                    m.cast(b, Cast::Bitcast, product, i32t)
                }
                12 => {
                    let x = m.cast(b, Cast::Bitcast, a, f32t);
                    let slope = self.p.ddx(b, x);
                    self.p.m.cast(b, Cast::Bitcast, slope, i32t)
                }
                13 => {
                    let index = m.bin(b, Bin::Add, a, k);
                    let view = self.p.view(b, index, pick(&mut self.seed, 4) == 0);
                    scope.views.push(view);
                    index
                }
                14 if !scope.views.is_empty() => {
                    let view = scope.views[pick(&mut self.seed, scope.views.len())];
                    let texel = self.p.texel(b, view, a);
                    self.p.m.cast(b, Cast::Bitcast, texel, i32t)
                }
                _ => m.bin(b, Bin::Or, a, c),
            };
            scope.ints.push(made);
        }

        /// Fills block `b` and what follows it, `depth` branches or loops down; returns
        /// the block control leaves by, not yet ended.
        fn fill(&mut self, mut b: usize, scope: &mut Scope, depth: usize) -> usize {
            let steps = if depth == 0 { 6 } else { 2 } + pick(&mut self.seed, 4);
            for _ in 0..steps {
                let i32t = self.p.i32t;
                let (zero, one) = (self.p.m.i32(0), self.p.m.i32(1));
                match pick(&mut self.seed, 12) {
                    0..=4 => {
                        for _ in 0..1 + pick(&mut self.seed, 4) {
                            self.define(b, scope);
                        }
                    }
                    5 => {
                        let v = self.int(scope);
                        self.p.out(b, v);
                    }
                    6 | 7 if self.crowds < 4 => {
                        self.crowds += 1;
                        let (n, from) = (90 + pick(&mut self.seed, 24) as u32, self.int(scope));
                        self.p.crowd(b, n, from);
                    }
                    8 | 9 if depth < 3 => {
                        // Two ways (one of them may be an empty block) and a join.
                        let bit = self.int(scope);
                        let bit = self.p.m.bin(b, Bin::And, bit, one);
                        let c = self.p.m.cmp(b, pred::NE, bit, zero);
                        let [left, right, join] = [(); 3].map(|()| self.p.block());
                        self.p.m.terminate(b, Term::CondBr(c, left, right));
                        let (mut l, mut r) = (scope.clone(), scope.clone());
                        let left = self.fill(left, &mut l, depth + 1);
                        let right = match pick(&mut self.seed, 3) {
                            0 => right,
                            _ => self.fill(right, &mut r, depth + 1),
                        };
                        let joined = self.p.m.phi(join, i32t);
                        let (x, y) = (self.int(&l), self.int(&r));
                        self.p.m.set_phi(joined, vec![(x, left), (y, right)]);
                        self.p.m.terminate(left, Term::Br(join));
                        self.p.m.terminate(right, Term::Br(join));
                        scope.ints.push(joined);
                        b = join;
                    }
                    10 if depth < 2 => {
                        // A loop that goes round two to four times, with a sum of its own.
                        let [head, exit] = [(); 2].map(|()| self.p.block());
                        self.p.m.terminate(b, Term::Br(head));
                        let (i, sum) = (self.p.m.phi(head, i32t), self.p.m.phi(head, i32t));
                        let mut inner = scope.clone();
                        inner.ints.extend([i, sum]);
                        let first = self.int(scope);
                        let last = self.fill(head, &mut inner, depth + 1);
                        let term = self.int(&inner);
                        let next = self.p.m.bin(last, Bin::Add, i, one);
                        let total = self.p.m.bin(last, Bin::Xor, sum, term);
                        let rounds = self.p.m.i32(2 + pick(&mut self.seed, 3) as u32);
                        let c = self.p.m.cmp(last, pred::IULT, next, rounds);
                        self.p.m.terminate(last, Term::CondBr(c, head, exit));
                        self.p.m.set_phi(i, vec![(zero, b), (next, last)]);
                        self.p.m.set_phi(sum, vec![(first, b), (total, last)]);
                        scope.ints.push(total);
                        b = exit;
                    }
                    _ => self.define(b, scope),
                }
            }
            b
        }

        fn program(seed: u64) -> Prog {
            let mut r = Self {
                p: Prog::new(None),
                seed: mix(seed),
                crowds: 0,
            };
            let mut scope = Scope {
                ints: vec![r.p.lane(0, 0), r.p.lane(0, 1)],
                views: Vec::new(),
            };
            for _ in 0..6 {
                r.define(0, &mut scope);
            }
            let last = r.fill(0, &mut scope, 0);
            if r.crowds == 0 {
                let from = r.int(&scope);
                r.p.crowd(last, 100, from);
            }
            // Everything still in reach is read at the end, so that much is held to it.
            let end = r.p.block();
            r.p.m.terminate(last, Term::Br(end));
            let x = scope.ints[0];
            for view in scope.views.clone() {
                let texel = r.p.texel(end, view, x);
                r.p.out(end, texel);
            }
            for v in scope.ints.clone() {
                r.p.out(end, v);
            }
            r.p.m.terminate(end, Term::Ret);
            r.p
        }
    }

    /// The differential test: a thread of any program writes the same values in the same
    /// order with the pass as without, in any world, and no copy runs more often than
    /// the instruction it is a copy of did.
    #[test]
    fn a_thread_of_any_program_writes_what_it_wrote_before() {
        let (mut programs, mut moved, mut removed, mut in_loops, mut partial) = (0, 0, 0, 0, 0);
        let mut undone = 0;
        for seed in 0..600u64 {
            let plain = Random::program(seed);
            let mut p = Random::program(seed);
            well_formed(&plain.m);
            let size = plain.m.insts.len();
            let stats = p.remat();
            let copies = REMAT_COPIES.with(|c| c.borrow().clone());
            undone += stats.undone;
            programs += stats.programs;
            moved += stats.moved;
            removed += stats.removed;
            partial += usize::from(stats.added > 0 && stats.removed == 0);
            // Where each original stood: in the program as it was, or (a copy of an
            // earlier round) where that round put it.
            let mut home = vec![usize::MAX; p.m.insts.len()];
            for (b, blk) in plain.m.blocks.iter().enumerate() {
                for &id in blk.phis.iter().chain(&blk.body) {
                    home[id as usize] = b;
                }
            }
            for &(original, copy, at) in &copies {
                assert!(original < copy && copy as usize >= size);
                home[copy as usize] = at;
            }
            // The whole of `relieve_pressure` with it, too.
            let mut whole = Random::program(seed);
            TEST_CROSS_BLOCK_REMAT.set(Some(true));
            whole.m.relieve_pressure(true, true);
            TEST_CROSS_BLOCK_REMAT.set(None);
            well_formed(&whole.m);
            for world in 0..5 {
                let world = mix(seed << 8 | world);
                let (was, now) = (run(&plain.m, world), run(&p.m, world));
                assert_eq!(was, now, "seed {seed} in world {world:#x}");
                assert_eq!(
                    was.out,
                    run(&whole.m, world).out,
                    "seed {seed} in world {world:#x}"
                );
                for &(original, _, at) in &copies {
                    let before = was.blocks[home[original as usize]];
                    assert!(
                        now.blocks[at] <= before,
                        "seed {seed}: a copy in block {at}"
                    );
                    in_loops += usize::from(before > 1);
                }
            }
        }
        // The programs are worth the test: most are over the threshold, and values move
        // in them by the thousand, some inside loops, some with reads on both sides; and
        // rounds that lowered no peak were undone, with the same written all the same.
        assert!(programs >= 500, "{programs} programs over the threshold");
        assert!(
            moved >= 2000 && removed >= 800,
            "{moved} moved, {removed} removed"
        );
        assert!(
            in_loops >= 50 && partial >= 20,
            "{in_loops} in loops, {partial} partial"
        );
        assert!(undone >= 50, "{undone} rounds undone");
    }
}
