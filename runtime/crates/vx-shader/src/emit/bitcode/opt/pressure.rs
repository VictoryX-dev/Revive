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

    /// Whether pixel register-pressure relief (`VICTORYX_GFX_REG_OPT`) applies.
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
    fn compute_liveness_info(
        &self,
        tree: &Tree,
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
            for _ in 0..16 {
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

    pub(super) fn peak_live_scalars(&self) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let tree = self.dominator_tree();
        self.compute_liveness_info(&tree).5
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
                    let peak = self.peak_live_scalars();
                    let inv = self.count_invariant_heap_handles();
                    if peak >= VERY_HIGH_PRESSURE_LIVE
                        || (peak >= HIGH_PRESSURE_LIVE && inv >= HIGH_PRESSURE_INV_HANDLES)
                    {
                        OptProfile::Balanced
                    } else if peak < LOW_PRESSURE_WIDE_MAX {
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
        let (_, _, _, _, _, initial_peak) = self.compute_liveness_info(&tree);
        if initial_peak < SINK_THRESHOLD {
            return;
        }
        let loop_depth = self.loop_depths(&tree);
        let effects = self.effects();

        // Phase 1: Cross-block zero-cost code sinking (up to 4 passes for chains).
        for _ in 0..4 {
            let (cross_idx, words, live_in, _, peak_in_blk, _) = self.compute_liveness_info(&tree);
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
                            && self.is_counted_scalar(u)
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
                    let max_new = if !self.is_counted_scalar(id) || into_deeper_loop {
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
            let (cross_idx, words, live_in, _, peak_in_blk, cur_peak) =
                self.compute_liveness_info(&tree);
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
                    if used_in_phi[id as usize] || !self.is_remat_cheap(&effects, id) {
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
                                && self.is_counted_scalar(op)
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
        let (cross_idx, words, _, live_out, _, _) = self.compute_liveness_info(&tree);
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
                        && self.is_counted_scalar(u)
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
                let max_killed = if self.is_counted_scalar(id) { 1 } else { 0 };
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

    /// Splits long-lived cheap integer lifetimes in high-pressure blocks and
    /// pulls pure SRV/texture loads earlier across ALU when register headroom allows.
    pub(super) fn relieve_pressure(&mut self, remat: bool, schedule: bool) {
        if self.blocks.is_empty() {
            return;
        }
        let tree = self.dominator_tree();
        let (_, _, _, _, peaks, _) = self.compute_liveness_info(&tree);
        for &b in &tree.order {
            if self.blocks[b].body.len() < 12 {
                continue;
            }
            if remat && peaks[b] >= 48 {
                self.split_integer_lifetime(b, 24);
            }
            if schedule && Self::schedule_room(peaks[b]) {
                self.schedule_read_window(b, 12);
            }
        }
    }

    fn split_integer_lifetime(&mut self, b: usize, min_gap: usize) {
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

    fn lane_local_use(&self, i: u32) -> bool {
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

    /// Sinks pixel `dx.op.loadInput.*` and their `Bitcast`/`ZExt` casts down to
    /// the LCA of their uses outside deeper loops to cut entry-block VGPR pressure.
    pub(super) fn sink_stage_inputs(&mut self) -> bool {
        if self.blocks.len() < 2 {
            return false;
        }
        let is_input: Vec<bool> = self
            .funcs
            .iter()
            .map(|f| f.name.starts_with("dx.op.loadInput."))
            .collect();
        if !is_input.iter().any(|&r| r) {
            return false;
        }
        let tree = self.dominator_tree();
        let loop_depth = self.loop_depths(&tree);
        let reached = |b: usize| b == 0 || tree.idom.get(b).is_some_and(|&d| d != usize::MAX);
        let mut changed = false;
        for round in 0..2 {
            let ni = self.insts.len();
            let input_call = |m: &Self, v: V| {
                matches!(m.op_of(v), Some(Op::Call(f, _)) if is_input[*f as usize])
            };
            let movable = |m: &Self, id: u32| match &m.insts[id as usize].op {
                Op::Call(f, _) => round == 1 && is_input[*f as usize],
                &Op::Cast(Cast::Bitcast | Cast::ZExt, src) => round == 0 && input_call(m, src),
                _ => false,
            };
            let mut lca = vec![usize::MAX; ni];
            let mut pinned = vec![false; ni];
            let add_use = |lca: &mut [usize], v: V, at: usize| {
                if let V::Inst(u) = v {
                    let cur = lca[u as usize];
                    lca[u as usize] = if cur == usize::MAX {
                        at
                    } else {
                        tree.common(cur, at)
                    };
                }
            };
            for &b in &tree.order {
                for &p in &self.blocks[b].phis {
                    if let Op::Phi(incoming) = &self.insts[p as usize].op {
                        for &(v, from) in incoming {
                            if reached(from) {
                                add_use(&mut lca, v, from);
                            } else if let V::Inst(u) = v {
                                pinned[u as usize] = true;
                            }
                        }
                    }
                }
                for &id in &self.blocks[b].body {
                    let local = self.lane_local_use(id);
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        add_use(&mut lca, v, b);
                        if !local
                            && let V::Inst(u) = v
                        {
                            pinned[u as usize] = true;
                        }
                    });
                }
                if let Some(Term::CondBr(v, _, _)) = self.blocks[b].term {
                    add_use(&mut lca, v, b);
                }
            }
            for (b, blk) in self.blocks.iter().enumerate() {
                if reached(b) {
                    continue;
                }
                for &id in blk.phis.iter().chain(&blk.body) {
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(u) = v {
                            pinned[u as usize] = true;
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(u), _, _)) = blk.term {
                    pinned[u as usize] = true;
                }
            }
            let mut moved = vec![false; ni];
            let mut prefix: Vec<Vec<u32>> = vec![Vec::new(); self.blocks.len()];
            for &b in &tree.order {
                for &id in &self.blocks[b].body {
                    if pinned[id as usize] || lca[id as usize] == usize::MAX || !movable(self, id) {
                        continue;
                    }
                    let mut dst = lca[id as usize];
                    while dst != b && loop_depth[dst] > loop_depth[b] {
                        dst = tree.idom[dst];
                    }
                    if dst == b || !Self::dominates(&tree.idom, b, dst) {
                        continue;
                    }
                    moved[id as usize] = true;
                    prefix[dst].push(id);
                    changed = true;
                }
            }
            if !changed {
                continue;
            }
            for &b in &tree.order {
                let mut body = std::mem::take(&mut prefix[b]);
                for id in self.blocks[b].body.drain(..) {
                    if !moved[id as usize] {
                        body.push(id);
                    }
                }
                self.blocks[b].body = body;
            }
        }
        changed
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
                if let Op::Call(f, args) = &self.insts[id as usize].op
                    && self.funcs[*f as usize].name.starts_with("dx.op.loadInput.")
                    && args.iter().all(|v| matches!(v, V::Const(_)))
                {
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
        for block in &mut self.blocks {
            let mut seen = FxHashMap::default();
            let mut pending = BTreeMap::new();
            let mut out = Vec::with_capacity(block.body.len());
            for id in std::mem::take(&mut block.body) {
                let op = &self.insts[id as usize].op;
                if let Op::Call(f, args) = op
                    && self.funcs[*f as usize].name.starts_with("dx.op.loadInput.")
                    && args.iter().all(|arg| matches!(arg, V::Const(_)))
                {
                    let first = *seen.entry((*f, args.clone())).or_insert(id);
                    if first != id {
                        repl[id as usize] = Some(V::Inst(first));
                    } else {
                        pending.insert(id, ());
                    }
                    continue;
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
            block.body = out;
        }
        self.rewrite_values(&repl);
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
}

#[cfg(test)]
mod pressure_more_tests {
    use super::super::super::{Attr, Bin, Cast, Module, Term, V, pred};
    use super::super::{ALL, NON_UNIFORM_INDEX};
    use super::{CseScope, DescMode, Key, LicmMode, OptConfig, SinkRematMode};
    use crate::emit::by_hash::OptProfile;

    fn id(v: V) -> u32 {
        match v {
            V::Inst(i) => i,
            other => panic!("not an instruction: {other:?}"),
        }
    }

    fn fid(v: V) -> u32 {
        match v {
            V::Func(i) => i,
            other => panic!("not a function: {other:?}"),
        }
    }

    #[test]
    fn opt_config_maps_every_profile_and_auto_picks_by_pressure() {
        let base = OptConfig {
            cse: CseScope::AllCrossBlock,
            dom_loads: true,
            licm: LicmMode::Full,
            descriptors: DescMode::Full,
            sink_remat: SinkRematMode::None,
            wide_shifted_loads: false,
        };
        let wide = OptConfig {
            wide_shifted_loads: true,
            ..base
        };
        let balanced = OptConfig {
            cse: CseScope::LocalPressureOps,
            dom_loads: false,
            licm: LicmMode::CappedHeader12,
            descriptors: DescMode::CappedLoop4_2,
            sink_remat: SinkRematMode::None,
            wide_shifted_loads: false,
        };
        let aggressive = OptConfig {
            cse: CseScope::AllBlockLocal,
            dom_loads: false,
            licm: LicmMode::None,
            descriptors: DescMode::None,
            sink_remat: SinkRematMode::None,
            wide_shifted_loads: false,
        };
        let no_fixed = OptConfig {
            cse: CseScope::NoFixedCrossBlock,
            dom_loads: false,
            licm: LicmMode::Full,
            descriptors: DescMode::None,
            sink_remat: SinkRematMode::None,
            wide_shifted_loads: false,
        };
        let no_hoist = OptConfig {
            licm: LicmMode::None,
            descriptors: DescMode::None,
            ..base
        };
        let remat = SinkRematMode::CrossBlockAndRemat;
        let sink = SinkRematMode::CrossBlockRematAndIntraBlock;

        let profiles = [
            (OptProfile::Auto, base),
            (OptProfile::Standard, base),
            (OptProfile::Balanced, balanced),
            (OptProfile::Aggressive, aggressive),
            (OptProfile::NoFixed, no_fixed),
            (OptProfile::NoHoist, no_hoist),
            (
                OptProfile::RematOnly,
                OptConfig {
                    sink_remat: remat,
                    ..base
                },
            ),
            (
                OptProfile::BalancedRemat,
                OptConfig {
                    sink_remat: remat,
                    ..balanced
                },
            ),
            (
                OptProfile::BalancedSinkRemat,
                OptConfig {
                    sink_remat: sink,
                    ..balanced
                },
            ),
            (
                OptProfile::AggressiveRemat,
                OptConfig {
                    sink_remat: remat,
                    ..aggressive
                },
            ),
            (
                OptProfile::AggressiveSinkRemat,
                OptConfig {
                    sink_remat: sink,
                    ..aggressive
                },
            ),
            (
                OptProfile::NoHoistRemat,
                OptConfig {
                    sink_remat: remat,
                    ..no_hoist
                },
            ),
            (
                OptProfile::NoFixedRemat,
                OptConfig {
                    sink_remat: remat,
                    ..no_fixed
                },
            ),
            (OptProfile::WideLoads, wide),
            (
                OptProfile::BalancedWide,
                OptConfig {
                    wide_shifted_loads: true,
                    ..balanced
                },
            ),
            (
                OptProfile::BalancedRematWide,
                OptConfig {
                    sink_remat: remat,
                    wide_shifted_loads: true,
                    ..balanced
                },
            ),
            (
                OptProfile::BalancedSinkRematWide,
                OptConfig {
                    sink_remat: sink,
                    wide_shifted_loads: true,
                    ..balanced
                },
            ),
            (
                OptProfile::NoHoistWide,
                OptConfig {
                    wide_shifted_loads: true,
                    ..no_hoist
                },
            ),
            (
                OptProfile::AggressiveSinkRematWide,
                OptConfig {
                    sink_remat: sink,
                    wide_shifted_loads: true,
                    ..aggressive
                },
            ),
            (
                OptProfile::LoopOnlyDesc,
                OptConfig {
                    descriptors: DescMode::LoopOnly,
                    ..base
                },
            ),
            (
                OptProfile::LoopOnlyDescWide,
                OptConfig {
                    descriptors: DescMode::LoopOnly,
                    wide_shifted_loads: true,
                    ..base
                },
            ),
        ];
        assert_eq!(profiles.len(), 21);

        let mut m = Module::default();
        m.set_pixel_stage();
        // No blocks yet: Auto cannot read a pressure, so it stays Standard.
        for &(profile, want) in &profiles {
            assert_eq!(m.opt_config_for(ALL, profile), want, "{profile:?}");
        }
        assert_eq!(m.opt_config_for(0, OptProfile::Auto), base);

        // One empty block: peak 0 is under LOW_PRESSURE_WIDE_MAX (56), so Auto is WideLoads when a
        // pressure pass runs, and Standard when the passes read no pressure at all.
        let b = m.new_block();
        m.terminate(b, Term::Ret);
        assert_eq!(m.opt_config_for(ALL, OptProfile::Auto), wide);
        assert_eq!(m.opt_config_for(super::super::DEAD, OptProfile::Auto), wide);
        assert_eq!(m.opt_config_for(0, OptProfile::Auto), base);
        // An explicit profile is never guessed from pressure.
        assert_eq!(m.opt_config_for(ALL, OptProfile::Standard), base);
        assert_eq!(m.opt_config_for(ALL, OptProfile::Balanced), balanced);
    }

    #[test]
    fn schedule_room_needs_five_free_registers_under_a_limit() {
        for peak in 0..=35 {
            assert!(Module::schedule_room(peak), "{peak}");
        }
        for peak in 36..=40 {
            assert!(!Module::schedule_room(peak), "{peak}");
        }
        for peak in 41..=43 {
            assert!(Module::schedule_room(peak), "{peak}");
        }
        for peak in 44..=48 {
            assert!(!Module::schedule_room(peak), "{peak}");
        }
        for peak in 49..=59 {
            assert!(Module::schedule_room(peak), "{peak}");
        }
        for peak in 60..=64 {
            assert!(!Module::schedule_room(peak), "{peak}");
        }
        for peak in 65..=75 {
            assert!(Module::schedule_room(peak), "{peak}");
        }
        for peak in 76..=200 {
            assert!(!Module::schedule_room(peak), "{peak}");
        }
        assert!(!Module::schedule_room(usize::MAX));
    }

    #[test]
    fn key_of_commutes_only_the_integer_forms() {
        let mut m = Module::default();
        let b = m.new_block();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let c1 = m.i32(1);
        let c2 = m.i32(2);
        let f1 = m.f32(0);
        let f2 = m.f32(0x3f80_0000);
        let key = |m: &Module, v: V| m.key_of(&m.insts[id(v) as usize]);

        let add = m.bin(b, Bin::Add, c1, c2);
        let add_swapped = m.bin(b, Bin::Add, c2, c1);
        let want = Key::Bin(Bin::Add as u8, 0, c1, c2);
        assert_eq!(key(&m, add), Some(want));
        assert_eq!(
            key(&m, add_swapped),
            Some(Key::Bin(Bin::Add as u8, 0, c1, c2))
        );
        assert_eq!(key(&m, add), key(&m, add_swapped));

        // Float arithmetic is not reordered by value number, nor is a non-commuting op.
        let fadd = m.bin(b, Bin::Add, f1, f2);
        let fadd_swapped = m.bin(b, Bin::Add, f2, f1);
        assert_ne!(key(&m, fadd), key(&m, fadd_swapped));
        let fadd_repeat = m.bin(b, Bin::Add, f1, f2);
        assert_eq!(key(&m, fadd), key(&m, fadd_repeat));
        let sub = m.bin(b, Bin::Sub, c1, c2);
        let sub_swapped = m.bin(b, Bin::Sub, c2, c1);
        assert_ne!(key(&m, sub), key(&m, sub_swapped));
        // The fast-math flags are part of the key.
        let fmf0 = m.bin_fmf(b, Bin::Add, c1, c2, 0);
        let fmf1 = m.bin_fmf(b, Bin::Add, c1, c2, 1);
        assert_ne!(key(&m, fmf0), key(&m, fmf1));
        assert_eq!(
            key(&m, sub),
            Some(Key::Bin(Bin::Sub as u8, 0, c1, c2)),
            "Sub is never canonicalised"
        );

        let tr = m.cast(b, Cast::Trunc, c1, i8t);
        assert_eq!(key(&m, tr), Some(Key::Cast(Cast::Trunc as u8, i8t, c1)));
        let cmp = m.cmp(b, pred::OEQ, c1, c2);
        assert_eq!(key(&m, cmp), Some(Key::Cmp(pred::OEQ, c1, c2)));
        let sel = m.select(b, cmp, add, sub);
        assert_eq!(key(&m, sel), Some(Key::Select(cmp, add, sub)));
        let phi = m.phi(b, i32t);
        assert_eq!(key(&m, phi), None);

        let sig = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(sig);
        let binary = m.function("dx.op.binary.i32", sig, Some(Attr::ReadNone), false);
        let sig4 = m.func_ty(i32t, vec![i32t, i32t, i32t, i32t]);
        m.ptr(sig4);
        let tertiary = m.function("dx.op.tertiary.i32", sig4, Some(Attr::ReadNone), false);

        let c37 = m.i32(37);
        let c38 = m.i32(38);
        let c41 = m.i32(41);
        let c48 = m.i32(48);
        let c47 = m.i32(47);
        let iv = m.call(b, binary, vec![c38, add, c1]); // value; call returning i32
        let bin1 = m.call(b, binary, vec![c38, iv, c1]);
        let bin1_swapped = m.call(b, binary, vec![c38, c1, iv]);
        assert_eq!(key(&m, bin1), key(&m, bin1_swapped));
        assert_eq!(
            key(&m, bin1),
            Some(Key::Call(fid(binary), vec![c38, c1, iv]))
        );
        let bin_37 = m.call(b, binary, vec![c37, iv, c1]);
        let bin_37_swapped = m.call(b, binary, vec![c37, c1, iv]);
        assert_eq!(key(&m, bin_37), key(&m, bin_37_swapped), "37..=40 commute");
        let bin_41 = m.call(b, binary, vec![c41, iv, c1]);
        let bin_41_swapped = m.call(b, binary, vec![c41, c1, iv]);
        assert_ne!(key(&m, bin_41), key(&m, bin_41_swapped));
        let ter_48 = m.call(b, tertiary, vec![c48, iv, c1, c2]);
        let ter_48_swapped = m.call(b, tertiary, vec![c48, c1, iv, c2]);
        assert_eq!(key(&m, ter_48), key(&m, ter_48_swapped));
        let ter_47 = m.call(b, tertiary, vec![c47, iv, c1, c2]);
        let ter_47_swapped = m.call(b, tertiary, vec![c47, c1, iv, c2]);
        assert_ne!(key(&m, ter_47), key(&m, ter_47_swapped));
        // Two arguments instead of three: the opcode does not make it commute.
        let short1 = m.call(b, binary, vec![c38, iv]);
        let short_swapped = m.call(b, binary, vec![c38, c1]);
        assert_ne!(
            key(&m, short1),
            key(&m, short_swapped),
            "two arguments never swap"
        );
    }
    #[test]
    fn sink_remat_classes_follow_the_op_and_the_constant_operands() {
        let mut m = Module::default();
        let b = m.new_block();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let i1t = m.int(1);
        let ft = m.float();
        let i32_sig = m.func_ty(i32t, vec![]);
        m.ptr(i32_sig);
        let plain = m.function("plain", i32_sig, None, false);
        let f_sig = m.func_ty(ft, vec![i32t]);
        m.ptr(f_sig);
        let load_in = m.function("dx.op.loadInput.f32", f_sig, Some(Attr::ReadNone), false);
        let unary_sig = m.func_ty(ft, vec![i32t, ft]);
        m.ptr(unary_sig);
        let unary = m.function("dx.op.unary.f32", unary_sig, Some(Attr::ReadNone), false);
        let binary_sig = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(binary_sig);
        let binary = m.function("dx.op.binary.i32", binary_sig, Some(Attr::ReadNone), false);
        let cbuf_sig = m.func_ty(ft, vec![i32t, i32t, i32t]);
        m.ptr(cbuf_sig);
        let cbuf = m.function(
            "dx.op.cbufferLoadLegacy.f32",
            cbuf_sig,
            Some(Attr::ReadOnly),
            false,
        );
        let sample_sig = m.func_ty(ft, vec![i32t]);
        m.ptr(sample_sig);
        let sample = m.function(
            "dx.op.sampleLevel.f32",
            sample_sig,
            Some(Attr::ReadOnly),
            false,
        );
        let ch_sig = m.func_ty(i32t, vec![]);
        m.ptr(ch_sig);
        let create_heap = m.function(
            "dx.op.createHandleFromHeap",
            ch_sig,
            Some(Attr::ReadNone),
            false,
        );

        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let c3 = m.i32(3);
        let c6 = m.i32(6);
        let c36 = m.i32(36);
        let c37 = m.i32(37);
        let c83 = m.i32(83);
        let fvar = m.call(b, load_in, vec![c0]);
        let fvar2 = m.call(b, load_in, vec![c1]);
        let iv = m.call(b, plain, vec![]);
        let iv2 = m.call(b, plain, vec![c0]);
        let effects = m.effects();

        let class = |m: &Module, v: V| {
            let i = id(v);
            (
                m.is_sinkable_pure(&effects, i),
                m.is_remat_zero_or_one_cycle(&effects, i),
                m.is_remat_cheap(&effects, i),
            )
        };

        // Plain int add: one constant operand remats at one cycle; two values only cheaply.
        let add_const = m.bin(b, Bin::Add, iv, c1);
        assert_eq!(class(&m, add_const), (true, true, true));
        let add_two = m.bin(b, Bin::Add, iv, iv2);
        assert_eq!(class(&m, add_two), (true, false, true));
        // Integer Mul is pure but neither one-cycle nor cheap in this policy.
        let mul_int = m.bin(b, Bin::Mul, iv, c1);
        assert_eq!(class(&m, mul_int), (true, false, false));
        // A 1-bit add is not count as an integer remat candidate (bits > 1 guard).
        let cmp = m.cmp(b, pred::OGT, iv, iv2);
        let add_i1 = m.bin(b, Bin::Add, cmp, cmp);
        assert_eq!(class(&m, add_i1), (true, false, false));
        // Float: `0 - x` remats at one cycle, `x - 0`, + and * only cheaply (when pure).
        let f0 = m.f32(0);
        let fsub0 = m.bin(b, Bin::Sub, f0, fvar);
        assert_eq!(class(&m, fsub0), (true, true, true));
        let fsub_x0 = m.bin(b, Bin::Sub, fvar, f0);
        assert_eq!(class(&m, fsub_x0), (true, false, true));
        let fadd = m.bin(b, Bin::Add, fvar, fvar2);
        assert_eq!(class(&m, fadd), (true, false, true));
        let fmul = m.bin(b, Bin::Mul, fvar, fvar2);
        assert_eq!(class(&m, fmul), (true, false, true));
        // Casts remat at one cycle unless they narrow to a 1-bit value.
        let tr8 = m.cast(b, Cast::Trunc, iv, i8t);
        assert_eq!(class(&m, tr8), (true, true, true));
        let tr1 = m.cast(b, Cast::Trunc, iv, i1t);
        assert_eq!(class(&m, tr1), (true, false, false));
        // Compare and select: pure; select is cheap on wider integers only.
        assert_eq!(class(&m, cmp), (true, false, false));
        let sel = m.select(b, cmp, iv, c1);
        assert_eq!(class(&m, sel), (true, false, true));
        let sel1 = m.select(b, cmp, cmp, cmp);
        assert_eq!(class(&m, sel1), (true, false, false));
        // Calls: loadInput and saturating unary (83..=86) are never sunk; other unary is pure.
        assert_eq!(class(&m, fvar), (false, false, false));
        let neg = m.call(b, unary, vec![c6, fvar]);
        assert_eq!(class(&m, neg), (true, false, false));
        let sat = m.call(b, unary, vec![c83, fvar]);
        assert_eq!(class(&m, sat), (false, false, false));
        let bid_with_const = m.call(b, binary, vec![c37, iv, c1]);
        assert_eq!(class(&m, bid_with_const), (true, true, true));
        let bid_no_const = m.call(b, binary, vec![c37, iv, iv2]);
        assert_eq!(class(&m, bid_no_const), (true, false, false));
        let bid_36 = m.call(b, binary, vec![c36, iv, c1]);
        assert_eq!(class(&m, bid_36), (true, false, false));
        let bid_two_args = m.call(b, binary, vec![c37, c1]);
        assert_eq!(class(&m, bid_two_args), (true, false, false));
        // Plain calls write; ReadOnly sampled reads are not pure; cbufferLoadLegacy is.
        assert_eq!(class(&m, iv), (false, false, false));
        let sampled = m.call(b, sample, vec![c0]);
        assert_eq!(class(&m, sampled), (false, false, false));
        let cb = m.call(b, cbuf, vec![c0, c0, c3]);
        assert_eq!(class(&m, cb), (true, false, false));
        // Phi classifies as Lanes, never pure.
        let phi = m.phi(b, i32t);
        assert_eq!(class(&m, phi), (false, false, false));

        // is_const_cbuf_load: legacy load whose third argument is an integer constant.
        assert!(m.is_const_cbuf_load(id(cb)));
        let cb_var = m.call(b, cbuf, vec![c0, c0, iv]);
        assert!(!m.is_const_cbuf_load(id(cb_var)));
        assert!(!m.is_const_cbuf_load(id(sampled)));
        assert!(!m.is_const_cbuf_load(id(add_const)));
        // is_pressure_local_op: const int binops, const cbuf loads, heap handles and annotations.
        assert!(m.is_pressure_local_op(id(add_const)));
        assert!(
            !m.is_pressure_local_op(id(mul_int)),
            "Mul is not a pressure-local op"
        );
        assert!(!m.is_pressure_local_op(id(add_two)));
        assert!(!m.is_pressure_local_op(id(cmp)));
        assert!(m.is_pressure_local_op(id(cb)));
        assert!(!m.is_pressure_local_op(id(cb_var)));
        let handle = m.call(b, create_heap, vec![]);
        assert!(m.is_pressure_local_op(id(handle)));
        let ann_sig = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(ann_sig);
        let annotate = m.function("dx.op.annotateHandle", ann_sig, Some(Attr::ReadNone), false);
        let ann_ok = m.call(b, annotate, vec![c0, handle]);
        assert!(m.is_pressure_local_op(id(ann_ok)));
        let ann_bad = m.call(b, annotate, vec![c0, iv]);
        assert!(!m.is_pressure_local_op(id(ann_bad)));
    }

    #[test]
    fn peak_live_and_liveness_bits_follow_cross_block_use() {
        assert_eq!(Module::default().peak_live_scalars(), 0);

        // One block: two independent sums feed a third; the join keeps both sums live at once.
        let mut one = Module::default();
        let b = one.new_block();
        let c1 = one.i32(1);
        let c2 = one.i32(2);
        let c3 = one.i32(3);
        let c4 = one.i32(4);
        let i32t = one.int(32);
        let sig = one.func_ty(i32t, vec![i32t]);
        one.ptr(sig);
        let plain = one.function("plain", sig, None, false);
        let x = one.bin(b, Bin::Add, c1, c2);
        let y = one.bin(b, Bin::Add, c3, c4);
        let s = one.bin(b, Bin::Add, x, y);
        one.call(b, plain, vec![s]);
        one.terminate(b, Term::Ret);
        assert_eq!(one.peak_live_scalars(), 2);

        // Diamond: `p` is defined in the entry and read on both arms; the branch cond is local.
        let mut m = Module::default();
        let entry = m.new_block();
        let t = m.new_block();
        let f = m.new_block();
        let sig = m.func_ty(i32t, vec![i32t]);
        m.ptr(sig);
        let plain = m.function("plain", sig, None, false);
        let c1 = m.i32(1);
        let p = m.bin(entry, Bin::Add, c1, c2);
        let cond = m.cmp(entry, pred::OEQ, p, c1);
        m.terminate(entry, Term::CondBr(cond, t, f));
        m.call(t, plain, vec![p]);
        m.terminate(t, Term::Ret);
        m.call(f, plain, vec![p]);
        m.terminate(f, Term::Ret);
        assert_eq!(m.peak_live_scalars(), 2);

        let tree = m.dominator_tree();
        let (cross_idx, words, live_in, live_out, peak_in_blk, peak) =
            m.compute_liveness_info(&tree);
        assert_eq!(peak, 2);
        assert_eq!(words, 1, "only p crosses blocks");
        assert_eq!(peak_in_blk, vec![2, 1, 1]);
        let pid = id(p) as usize;
        assert_ne!(cross_idx[pid], u32::MAX);
        let bit = 1u64 << (cross_idx[pid] & 63);
        assert_eq!(live_out[entry], bit, "p is live out of the entry");
        assert_eq!(
            live_in[entry] & bit,
            0,
            "p is defined in the entry, not live in"
        );
        assert_eq!(live_in[t], bit);
        assert_eq!(live_in[f], bit);
        assert_eq!(live_out[t], 0);
        assert_eq!(live_out[f], 0);
        // The entry's branch condition is local, so it has no cross-block index.
        assert_eq!(cross_idx[id(cond) as usize], u32::MAX);
    }

    #[test]
    fn descriptor_op_gates_arithmetic_shifts_and_casts() {
        let mut m = Module::default();
        let b = m.new_block();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let i64t = m.int(64);
        let sig = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(sig);
        let binary = m.function("dx.op.binary.i32", sig, Some(Attr::ReadNone), false);
        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let c31 = m.i32(31);
        let c32 = m.i32(32);
        let c37 = m.i32(37);

        let c41 = m.i32(41);
        let f0 = m.f32(0);
        let iv = m.bin(b, Bin::Sub, c1, c0);
        let helper = Some((false, None));
        let target = Some((true, None));

        let add = m.bin(b, Bin::Add, iv, c0);
        let sub = m.bin(b, Bin::Sub, iv, c0);
        let mul = m.bin(b, Bin::Mul, iv, c0);
        let and = m.bin(b, Bin::And, iv, c0);
        let or = m.bin(b, Bin::Or, iv, c0);
        let xor = m.bin(b, Bin::Xor, iv, c0);
        let fadd = m.bin(b, Bin::Add, f0, f0);
        let shl = m.bin(b, Bin::Shl, iv, c31);
        let lshr = m.bin(b, Bin::LShr, iv, c31);
        let ashr = m.bin(b, Bin::AShr, iv, c31);
        let shl_32 = m.bin(b, Bin::Shl, iv, c32);
        let shl_var = m.bin(b, Bin::Shl, iv, iv);
        let bitcast = m.cast(b, Cast::Bitcast, iv, i32t);
        let trunc = m.cast(b, Cast::Trunc, iv, i8t);
        let zext = m.cast(b, Cast::ZExt, iv, i64t);
        let sext = m.cast(b, Cast::SExt, iv, i64t);
        let fp2ui = m.cast(b, Cast::FpToUi, f0, i32t);
        let cmp = m.cmp(b, pred::OEQ, iv, c0);
        let sel = m.select(b, cmp, iv, c0);
        let bin_call = m.call(b, binary, vec![c37, iv, c0]);
        let bin_call_41 = m.call(b, binary, vec![c41, iv, c0]);

        let mut kinds = vec![0u8; m.insts.len()];
        for &i in &[
            add, sub, mul, and, or, xor, shl, lshr, ashr, bitcast, trunc, zext, sext, cmp, sel,
            bin_call,
        ] {
            assert_eq!(
                m.descriptor_op(id(i), &kinds),
                helper,
                "{:?}",
                m.insts[id(i) as usize].op
            );
        }
        assert_eq!(m.descriptor_op(id(fadd), &kinds), None);
        assert_eq!(
            m.descriptor_op(id(shl_32), &kinds),
            None,
            "a shift by the width is not a helper"
        );
        assert_eq!(
            m.descriptor_op(id(shl_var), &kinds),
            None,
            "a variable shift is not a helper"
        );
        assert_eq!(m.descriptor_op(id(fp2ui), &kinds), None);
        assert_eq!(
            m.descriptor_op(id(bin_call_41), &kinds),
            None,
            "only opcodes 37..=40 are helpers"
        );

        // The non-uniform index mark excludes the instruction from every unification/move.
        kinds[id(add) as usize] = NON_UNIFORM_INDEX;
        assert_eq!(m.descriptor_op(id(add), &kinds), None);
        // Other bits (the uniform mark) do not exclude it.
        kinds[id(add) as usize] = 1;
        assert_eq!(m.descriptor_op(id(add), &kinds), helper);
        // createHandleFromHeap with a uniform constant is a target, not a helper.
        let ch_sig = m.func_ty(i32t, vec![i32t, i32t, i32t, i32t]);
        m.ptr(ch_sig);
        let create_heap = m.function(
            "dx.op.createHandleFromHeap",
            ch_sig,
            Some(Attr::ReadNone),
            false,
        );
        let u0 = m.bool(false);
        let u1 = m.bool(true);
        let heap = m.call(b, create_heap, vec![c0, c0, c0, u0]);
        let heap_non_uniform = m.call(b, create_heap, vec![c0, c0, c0, u1]);
        kinds = vec![0u8; m.insts.len()];
        assert_eq!(m.descriptor_op(id(heap), &kinds), target);
        assert_eq!(m.descriptor_op(id(heap_non_uniform), &kinds), None);
    }
}
