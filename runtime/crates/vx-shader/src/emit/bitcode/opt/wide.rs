//! Next-gen memory coalescing, constant-buffer row fusion, view-shift bound
//! sharing, overlapping raw-lane forwarding, and short-window material SRV reuse.
//!
//! Ported from `skuza-oss/vodka` (`v0.7.3+`, GPL-3.0-or-later) and adapted for
//! VictoryX's 4-field `Op::Bin` IR and AMD uniform/non-uniform heap-index
//! separation (`heap_index_kinds`).

use std::collections::BTreeMap;

use super::super::{
    Attr, Bin, Const, FxHashMap, Inst, Module, Op, Term, V, for_each_operand,
};
use super::{Effect, abi_wide_loads, map_operands, nextgen_codegen, resolve};
use crate::emit::shader::CONSTANTS_REACH;

impl Module {
    /// Whether write `i` can modify what a buffer view reads.
    /// Texture/output stores, mesh emits, discards, and LDS `Op::Store` cannot
    /// change any global buffer SRV.
    fn may_change_buffers(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Store(..) => false,
            Op::Call(f, _) => {
                let name = self.funcs[*f as usize].name.as_str();
                let name = name.strip_prefix("dx.op.").unwrap_or(name);
                let name = name.split('.').next().unwrap_or(name);
                !matches!(
                    name,
                    "textureStore"
                        | "textureStoreSample"
                        | "storeOutput"
                        | "storeVertexOutput"
                        | "storePrimitiveOutput"
                        | "emitIndices"
                        | "setMeshOutputCounts"
                        | "discard"
                )
            }
            _ => true,
        }
    }

    /// Reassociates `other + (base | k)` / `other + (base + k)` into `(other + base) | k`
    /// when both `other` and `base` have zero low bits covering `k`, exposing shared
    /// aligned base addresses for wide raw-load coalescing.
    pub(super) fn reassociate_aligned_add_or(&mut self) -> bool {
        let mut any_changed = false;
        let num_blocks = self.blocks.len();
        for b in 0..num_blocks {
            if self.blocks[b].body.is_empty() {
                continue;
            }
            let old_body = std::mem::take(&mut self.blocks[b].body);
            let mut new_body = Vec::with_capacity(old_body.len());
            let mut existing_adds: FxHashMap<(V, V), V> = FxHashMap::default();
            for id in old_body {
                if let Op::Bin(Bin::Add, a, rhs, _) = self.insts[id as usize].op
                    && self.int_bits(self.insts[id as usize].ty) == Some(32)
                {
                    let mut matched = None;
                    for (other, cand) in [(a, rhs), (rhs, a)] {
                        if self.int_k(other).is_some() {
                            continue;
                        }
                        if let Some(&Op::Bin(Bin::Or | Bin::Add, x, y, _)) = self.op_of(cand) {
                            let inner = self
                                .int_k(y)
                                .filter(|&(w, k)| w == 32 && k != 0)
                                .map(|(_, k)| (x, y, k))
                                .or_else(|| {
                                    self.int_k(x)
                                        .filter(|&(w, k)| w == 32 && k != 0)
                                        .map(|(_, k)| (y, x, k))
                                });
                            if let Some((base, kv, k)) = inner
                                && self.int_k(base).is_none()
                            {
                                let m = u64::BITS - k.leading_zeros();
                                if m < 32
                                    && self.low_bits_zero(other, m, 6)
                                    && self.low_bits_zero(base, m, 6)
                                {
                                    matched = Some((other, base, kv));
                                    break;
                                }
                            }
                        }
                    }
                    if let Some((other, base, kv)) = matched {
                        let key = if other <= base {
                            (other, base)
                        } else {
                            (base, other)
                        };
                        let sum_v = if let Some(&existing) = existing_adds.get(&key) {
                            existing
                        } else {
                            let ty = self.insts[id as usize].ty;
                            let sum_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty,
                                op: Op::Bin(Bin::Add, key.0, key.1, 0),
                            });
                            new_body.push(sum_id);
                            let v = V::Inst(sum_id);
                            existing_adds.insert(key, v);
                            v
                        };
                        self.insts[id as usize].op = Op::Bin(Bin::Or, sum_v, kv, 0);
                        any_changed = true;
                        new_body.push(id);
                        continue;
                    }
                    let key = if a <= rhs { (a, rhs) } else { (rhs, a) };
                    existing_adds.entry(key).or_insert(V::Inst(id));
                }
                new_body.push(id);
            }
            self.blocks[b].body = new_body;
        }
        any_changed
    }

    /// Block-local deduplication of bindless heap handles/annotations and redundant
    /// integer clamps prior to wide raw-load coalescing, strictly preserving AMD's
    /// uniform vs non-uniform heap-index separation (`heap_index_kinds`).
    pub(super) fn local_heap_values(&mut self) {
        let mut index_kinds = self.heap_index_kinds();
        let kinds_apart = |kinds: &[u8], i: u32, cand: V| {
            let V::Inst(f) = cand else { return false };
            let (a, b) = (kinds[i as usize], kinds[f as usize]);
            a != 0 && b != 0 && a != b
        };
        let mut repl = vec![None; self.insts.len()];
        for block in &self.blocks {
            let mut seen: FxHashMap<(u32, Vec<V>), Vec<V>> = FxHashMap::default();
            for &id in &block.body {
                map_operands(&mut self.insts[id as usize].op, |v| resolve(&repl, v));
                let inst = &self.insts[id as usize];
                let Op::Call(f, args) = &inst.op else {
                    continue;
                };
                let name = self.funcs[*f as usize].name.as_str();
                if !matches!(
                    name,
                    "dx.op.createHandleFromHeap" | "dx.op.annotateHandle" | "dx.op.binary.i32"
                ) {
                    continue;
                }
                if let Some(sum) = self.nonwrapping_max_sum(&inst.op) {
                    if !kinds_apart(&index_kinds, id, sum) {
                        if let V::Inst(t) = sum {
                            index_kinds[t as usize] |= index_kinds[id as usize];
                        }
                        repl[id as usize] = Some(sum);
                    }
                } else if let Some((base, limit)) = self.umin_limit(&inst.op)
                    && self.unsigned_max(base, 32, 8) <= limit
                {
                    if !kinds_apart(&index_kinds, id, base) {
                        if let V::Inst(t) = base {
                            index_kinds[t as usize] |= index_kinds[id as usize];
                        }
                        repl[id as usize] = Some(base);
                    }
                } else {
                    let entry = seen.entry((*f, args.clone())).or_default();
                    if let Some(&first) = entry.iter().find(|&&v| !kinds_apart(&index_kinds, id, v))
                    {
                        if let V::Inst(t) = first {
                            index_kinds[t as usize] |= index_kinds[id as usize];
                        }
                        repl[id as usize] = Some(first);
                    } else {
                        entry.push(V::Inst(id));
                    }
                }
            }
        }
        if repl.iter().any(Option::is_some) {
            self.rewrite_values(&repl);
        }
    }

    fn is_tagged_heap_shift(&self, v: V) -> bool {
        let Some(&Op::Select(_, a, b)) = self.op_of(v) else {
            return false;
        };
        let check = |hi: V, lo: V| -> bool {
            self.low_bits_zero(hi, 4, 4) && self.unsigned_max(lo, 32, 8) <= CONSTANTS_REACH
        };
        check(a, b) || check(b, a)
    }

    fn split_wrapping_sum(&self, at: V, depth: u32, terms: &mut Vec<V>, offset: &mut u32) {
        if let Some((32, k)) = self.int_k(at) {
            *offset = offset.wrapping_add(k as u32);
            return;
        }
        if depth != 0 {
            match self.op_of(at) {
                Some(&Op::Bin(Bin::Add, a, b, _)) => {
                    self.split_wrapping_sum(a, depth - 1, terms, offset);
                    return self.split_wrapping_sum(b, depth - 1, terms, offset);
                }
                Some(&Op::Bin(Bin::Or, a, b, _)) => {
                    for (base, literal) in [(a, b), (b, a)] {
                        if let Some((32, k)) = self.int_k(literal)
                            && self.low_bits_zero(base, u64::BITS - k.leading_zeros(), 6)
                        {
                            *offset = offset.wrapping_add(k as u32);
                            return self.split_wrapping_sum(base, depth - 1, terms, offset);
                        }
                    }
                }
                _ => {}
            }
        }
        terms.push(at);
    }

    fn heap_address(&self, at: V) -> (Vec<V>, u32, bool, Option<V>, Option<u32>) {
        let clamp = self
            .op_of(at)
            .and_then(|op| self.umin_limit(op))
            .filter(|&(_, limit)| limit == 0x7fff_ffc0);
        let mut base = clamp.map_or(at, |(inner, _)| inner);
        let mut bias = None;
        let mut tagged_shift = false;
        if clamp.is_some()
            && let Some((x, y)) = self
                .op_of(base)
                .and_then(|op| self.binary_i32_operands(op, 39))
        {
            for (orig, sum) in [(x, y), (y, x)] {
                if let Some(&Op::Bin(Bin::Add, a, b, _)) = self.op_of(sum)
                    && (a == orig || b == orig)
                {
                    let shift = if a == orig { b } else { a };
                    if self.unsigned_max(shift, 32, 8) <= CONSTANTS_REACH {
                        bias = Some(shift);
                        base = orig;
                        break;
                    }
                    if nextgen_codegen() && self.is_tagged_heap_shift(shift) {
                        bias = Some(shift);
                        tagged_shift = true;
                        base = orig;
                        break;
                    }
                }
            }
        }
        let mut terms = Vec::new();
        let mut off = 0;
        self.split_wrapping_sum(base, 6, &mut terms, &mut off);
        let mut alignment = None;
        if !terms.is_empty() {
            let candidates: &[u32] = if tagged_shift { &[4] } else { &[4, 3] };
            alignment = candidates
                .iter()
                .copied()
                .find(|&bits| terms.iter().all(|&v| self.low_bits_zero(v, bits, 6)))
                .map(|bits| 1 << bits);
            if alignment.is_none() {
                if tagged_shift {
                    return (vec![at], 0, false, None, None);
                }
                terms.clear();
                off = 0;
                self.split_byte_address(base, 6, &mut terms, &mut off);
            }
        } else if tagged_shift {
            alignment = Some(16);
        }
        terms.sort_unstable();
        (terms, off, clamp.is_some(), bias, alignment)
    }

    fn raw_load_terms_offset(
        &self,
        v: V,
        allow_shifted: bool,
    ) -> Option<(Vec<V>, u32, bool, Option<V>, Option<u32>)> {
        if let Some(op) = self.op_of(v)
            && let Some((inner, 0x7fff_ffc0)) = self.umin_limit(op)
        {
            let mut base = inner;
            let mut shift_guard = None;
            if allow_shifted
                && let Some(inner_op) = self.op_of(inner)
                && let Some((x, y)) = self.binary_i32_operands(inner_op, 39)
            {
                for (orig, maybe_sum) in [(x, y), (y, x)] {
                    if let Some(&Op::Bin(Bin::Add, p, q, _)) = self.op_of(maybe_sum) {
                        let shift = if p == orig {
                            Some(q)
                        } else if q == orig {
                            Some(p)
                        } else {
                            None
                        };
                        if let Some(s) = shift
                            && self.unsigned_max(s, 32, 8) <= CONSTANTS_REACH
                        {
                            base = orig;
                            shift_guard = Some(s);
                            break;
                        }
                    }
                }
            }
            let mut terms = Vec::new();
            let mut offset = 0u32;
            self.split_byte_address(base, 6, &mut terms, &mut offset);
            let mut align_block = None;
            for t in &mut terms {
                if let Some(&Op::Bin(Bin::Add, p, q, _)) = self.op_of(*t) {
                    let pair = if let Some((32, k)) = self.int_k(q) {
                        Some((p, k as u32))
                    } else if let Some((32, k)) = self.int_k(p) {
                        Some((q, k as u32))
                    } else {
                        None
                    };
                    if let Some((root, k)) = pair
                        && k > 0
                        && k < 0x1000_0000
                        && k.is_multiple_of(4)
                    {
                        let a = if self.low_bits_zero(root, 4, 8) {
                            Some(16u32)
                        } else if self.low_bits_zero(root, 3, 8) {
                            Some(8u32)
                        } else {
                            None
                        };
                        if let Some(a) = a
                            && (offset == 0 || (k.is_multiple_of(a) && offset < a))
                            && let Some(new_off) = offset.checked_add(k)
                        {
                            *t = root;
                            offset = new_off;
                            align_block = Some(a);
                            break;
                        }
                    }
                }
            }
            terms.sort_unstable();
            return Some((terms, offset, true, shift_guard, align_block));
        }
        let mut terms = Vec::new();
        let mut offset = 0u32;
        self.split_byte_address(v, 6, &mut terms, &mut offset);
        if terms.len() == 1 && terms[0] == v && offset == 0 {
            return Some((terms, 0, false, None, None));
        }
        terms.sort_unstable();
        Some((terms, offset, false, None, None))
    }

    /// Merges contiguous non-overlapping raw-buffer SRV `rawBufferLoad` calls
    /// across a write-free memory region (up to 4 dwords, `mask = 1/3/7`) into a
    /// single wide vector load placed at the earliest load in the run.
    pub(super) fn coalesce_raw_loads(&mut self, aggressive_wide: bool) -> bool {
        let wide = abi_wide_loads();
        self.widen_regions(aggressive_wide, wide)
    }

    fn widen_regions(&mut self, aggressive_wide: bool, bindless: bool) -> bool {
        let wide = abi_wide_loads();
        let base_hole = if wide { 8 } else { 4 };
        let mut repl_extract: FxHashMap<(u32, u32), (V, u32)> = FxHashMap::default();
        let mut only_extract_uses = vec![true; self.insts.len()];
        for blk in &self.blocks {
            for &p in &blk.phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    if let V::Inst(id) = v {
                        only_extract_uses[id as usize] = false;
                    }
                });
            }
            for &id in &blk.body {
                if matches!(self.insts[id as usize].op, Op::Extract(V::Inst(_), 0..=3)) {
                    continue;
                }
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v {
                        only_extract_uses[src as usize] = false;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(id), _, _)) = blk.term {
                only_extract_uses[id as usize] = false;
            }
        }
        let effects = self.effects();
        let i32_ty = self.int(32);
        let mut def_block = vec![usize::MAX; self.insts.len()];
        let mut def_pos = vec![usize::MAX; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &p in &blk.phis {
                def_block[p as usize] = b;
            }
            for (pos, &id) in blk.body.iter().enumerate() {
                def_block[id as usize] = b;
                def_pos[id as usize] = pos;
            }
        }
        let is_before = |v: V, b: usize, pos: usize| -> bool {
            let V::Inst(id) = v else {
                return true;
            };
            (id as usize) < def_block.len()
                && (def_block[id as usize] != b || def_pos[id as usize] < pos)
        };

        #[derive(Clone)]
        struct Candidate {
            pos: usize,
            inst: u32,
            handle: V,
            terms: Vec<V>,
            clamped_2gb: bool,
            shift_guard: Option<V>,
            align_block: Option<u32>,
            off: u32,
            width: u32,
            addr: V,
        }

        let mut any_changed = false;
        let num_blocks = self.blocks.len();
        for b in 0..num_blocks {
            let body_len = self.blocks[b].body.len();
            let mut region_id = 0usize;
            let mut by_key: BTreeMap<
                (usize, V, Vec<V>, bool, Option<u32>, u32, Option<V>),
                Vec<Candidate>,
            > = BTreeMap::new();
            for pos in 0..body_len {
                let id = self.blocks[b].body[pos];
                if self.class(&effects, id) == Effect::Writes {
                    if !wide || self.may_change_buffers(id) {
                        region_id += 1;
                    }
                    continue;
                }
                let Some((f, args, source)) = self.raw_srv_load(id) else {
                    continue;
                };
                if !only_extract_uses[id as usize] {
                    continue;
                }
                let [_, handle, index, elem_off, mask_v, align_v] = args else {
                    continue;
                };
                if !matches!(
                    elem_off,
                    V::Const(c) if matches!(self.consts[*c as usize].1, Const::Undef)
                ) {
                    continue;
                }
                if self.int_k(*align_v) != Some((32, 4)) {
                    continue;
                }
                let Some((8, mask_bits)) = self.int_k(*mask_v) else {
                    continue;
                };
                let width = match mask_bits {
                    1 => 1,
                    3 => 2,
                    7 => 3,
                    _ => continue,
                };
                let heap = self.call_args(source, "dx.op.createHandleFromHeap").is_some();
                let address = if heap && bindless {
                    Some(self.heap_address(*index))
                } else {
                    self.raw_load_terms_offset(*index, true)
                };
                let Some((terms, off, clamped_2gb, shift_guard, align_block)) = address else {
                    continue;
                };
                if !terms.is_empty() && off >= 0x1000_0000 {
                    continue;
                }
                let mut group_terms = terms.clone();
                if let Some(shift) = shift_guard {
                    group_terms.push(shift);
                    group_terms.sort_unstable();
                }
                by_key
                    .entry((
                        region_id,
                        *handle,
                        group_terms,
                        clamped_2gb,
                        align_block,
                        f,
                        if heap { shift_guard } else { None },
                    ))
                    .or_default()
                    .push(Candidate {
                        pos,
                        inst: id,
                        handle: *handle,
                        terms,
                        clamped_2gb,
                        shift_guard,
                        align_block,
                        off,
                        width,
                        addr: *index,
                    });
            }
            if by_key.is_empty() {
                continue;
            }
            let mut removed = vec![false; body_len];
            let mut insertions: Vec<(usize, u32)> = Vec::new();
            for (_, mut cands) in by_key {
                if cands.len() < 2 {
                    continue;
                }
                cands.sort_by_key(|c| (c.off, c.pos));
                let mut used = vec![false; cands.len()];
                for i in 0..cands.len() {
                    if used[i] {
                        continue;
                    }
                    let run_start = cands[i].off;
                    let align_block = cands[i].align_block;
                    let tight = !aggressive_wide
                        && (cands[i].shift_guard.is_some() || align_block.is_some());
                    let hole = if tight { 0 } else { base_hole };
                    let max_span = if tight { 48 } else { usize::MAX };
                    let mut run_idx = vec![i];
                    let mut cur_end = run_start.saturating_add(4 * cands[i].width);
                    let mut run_min_pos = cands[i].pos;
                    let mut run_max_pos = cands[i].pos;
                    let mut j = i + 1;
                    while j < cands.len() && cur_end - run_start < 16 {
                        if used[j] {
                            j += 1;
                            continue;
                        }
                        if cands[j].off < cur_end {
                            j += 1;
                            continue;
                        }
                        if cands[j].off > cur_end.saturating_add(hole) {
                            break;
                        }
                        let new_min_pos = run_min_pos.min(cands[j].pos);
                        let new_max_pos = run_max_pos.max(cands[j].pos);
                        if let Some(new_end) = cands[j].off.checked_add(4 * cands[j].width)
                            && (cands[j].off - run_start).is_multiple_of(4)
                            && new_end - run_start <= 16
                            && new_max_pos - new_min_pos <= max_span
                            && align_block.is_none_or(|a| run_start / a == (new_end - 1) / a)
                        {
                            cur_end = new_end;
                            run_min_pos = new_min_pos;
                            run_max_pos = new_max_pos;
                            run_idx.push(j);
                        }
                        j += 1;
                    }
                    if run_idx.len() < 2 {
                        continue;
                    }
                    let total_dwords = (cur_end - run_start) / 4;
                    let run: Vec<Candidate> = run_idx.iter().map(|&idx| cands[idx].clone()).collect();
                    let first_pos = run_min_pos;
                    let min_cand = &run[0];
                    if align_block.is_some() && !is_before(min_cand.addr, b, first_pos) {
                        continue;
                    }
                    if !is_before(min_cand.handle, b, first_pos) {
                        continue;
                    }
                    if !min_cand
                        .terms
                        .iter()
                        .all(|&t| is_before(t, b, first_pos))
                    {
                        continue;
                    }
                    if let Some(shift) = min_cand.shift_guard
                        && !is_before(shift, b, first_pos)
                    {
                        continue;
                    }
                    let wide_mask = self.i8(((1u32 << total_dwords) - 1) as u8);
                    let wide_addr = if is_before(min_cand.addr, b, first_pos) {
                        min_cand.addr
                    } else if !min_cand.terms.is_empty()
                        || min_cand.shift_guard.is_some()
                        || min_cand.clamped_2gb
                    {
                        let mut acc = if !min_cand.terms.is_empty() {
                            let mut acc = min_cand.terms[0];
                            for &t in &min_cand.terms[1..] {
                                let add_id = self.insts.len() as u32;
                                self.insts.push(Inst {
                                    ty: i32_ty,
                                    op: Op::Bin(Bin::Add, acc, t, 0),
                                });
                                insertions.push((first_pos, add_id));
                                acc = V::Inst(add_id);
                            }
                            if min_cand.off != 0 {
                                let off_c = self.i32(min_cand.off);
                                let add_id = self.insts.len() as u32;
                                self.insts.push(Inst {
                                    ty: i32_ty,
                                    op: Op::Bin(Bin::Add, acc, off_c, 0),
                                });
                                insertions.push((first_pos, add_id));
                                acc = V::Inst(add_id);
                            }
                            acc
                        } else {
                            self.i32(min_cand.off)
                        };
                        if let Some(shift) = min_cand.shift_guard {
                            let biased_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i32_ty,
                                op: Op::Bin(Bin::Add, acc, shift, 0),
                            });
                            insertions.push((first_pos, biased_id));
                            let sig = self.func_ty(i32_ty, vec![i32_ty; 3]);
                            self.ptr(sig);
                            let V::Func(bin_f) = self.function(
                                "dx.op.binary.i32",
                                sig,
                                Some(Attr::ReadNone),
                                false,
                            ) else {
                                unreachable!()
                            };
                            let k39 = self.i32(39);
                            let umax_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i32_ty,
                                op: Op::Call(bin_f, vec![k39, acc, V::Inst(biased_id)]),
                            });
                            insertions.push((first_pos, umax_id));
                            acc = V::Inst(umax_id);
                        }
                        if min_cand.clamped_2gb {
                            let sig = self.func_ty(i32_ty, vec![i32_ty; 3]);
                            self.ptr(sig);
                            let V::Func(bin_f) = self.function(
                                "dx.op.binary.i32",
                                sig,
                                Some(Attr::ReadNone),
                                false,
                            ) else {
                                unreachable!()
                            };
                            let k40 = self.i32(40);
                            let k_limit = self.i32(0x7fff_ffc0);
                            let umin_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i32_ty,
                                op: Op::Call(bin_f, vec![k40, acc, k_limit]),
                            });
                            insertions.push((first_pos, umin_id));
                            acc = V::Inst(umin_id);
                        }
                        acc
                    } else {
                        continue;
                    };

                    if let Op::Call(_, ref mut args) = self.insts[min_cand.inst as usize].op {
                        args[2] = wide_addr;
                        args[4] = wide_mask;
                    }
                    if min_cand.pos != first_pos {
                        removed[min_cand.pos] = true;
                        insertions.push((first_pos, min_cand.inst));
                    }
                    let wide_v = V::Inst(min_cand.inst);
                    for c in &run {
                        let lane_base = (c.off - run_start) / 4;
                        if c.inst != min_cand.inst {
                            removed[c.pos] = true;
                        }
                        for k in 0..c.width {
                            let dst_lane = lane_base + k;
                            if !(c.inst == min_cand.inst && dst_lane == k) {
                                repl_extract.insert((c.inst, k), (wide_v, dst_lane));
                            }
                        }
                    }
                    for &idx in &run_idx {
                        used[idx] = true;
                    }
                    any_changed = true;
                }
            }
            if !removed.iter().any(|&r| r) && insertions.is_empty() {
                continue;
            }
            insertions.sort_by_key(|&(pos, _)| pos);
            let old_body = std::mem::take(&mut self.blocks[b].body);
            let mut new_body = Vec::with_capacity(old_body.len() + insertions.len());
            let mut ins_it = insertions.into_iter().peekable();
            for (pos, id) in old_body.into_iter().enumerate() {
                while let Some(&(ins_pos, ins_id)) = ins_it.peek()
                    && ins_pos == pos
                {
                    new_body.push(ins_id);
                    ins_it.next();
                }
                if !removed[pos] {
                    new_body.push(id);
                }
            }
            for (_, ins_id) in ins_it {
                new_body.push(ins_id);
            }
            self.blocks[b].body = new_body;
        }
        if !repl_extract.is_empty() {
            for inst in &mut self.insts {
                if let Op::Extract(V::Inst(src), k) = inst.op
                    && let Some(&(new_v, new_k)) = repl_extract.get(&(src, k))
                {
                    inst.op = Op::Extract(new_v, new_k);
                }
            }
        }
        any_changed
    }

    fn row_aligned_address(&self, at: V) -> Option<(Vec<V>, u32)> {
        let mut terms = Vec::new();
        let mut offset = 0u32;
        self.split_wrapping_sum(at, 6, &mut terms, &mut offset);
        if terms.is_empty() || !terms.iter().all(|&t| self.low_bits_zero(t, 4, 6)) {
            return None;
        }
        terms.sort_unstable();
        Some((terms, offset))
    }

    /// Deduplicates `dx.op.cbufferLoadLegacy.*` reads hitting the same 16-byte
    /// constant-buffer row at computed addresses (`(base + k) >> 4`) and folds
    /// constant lane-select expressions `((base + k) >> 2) & 3` / `ubfe(2, 2, base + k)`.
    pub(super) fn fuse_cbuffer_rows(&mut self, cross_block: bool) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let is_row_read: Vec<bool> = self
            .funcs
            .iter()
            .map(|f| f.name.starts_with("dx.op.cbufferLoadLegacy."))
            .collect();
        if !is_row_read.iter().any(|&r| r) {
            return false;
        }
        let tree = self.dominator_tree();
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut seen: FxHashMap<(u32, V, Vec<V>, u32), Vec<(u32, usize)>> = FxHashMap::default();
        let mut dwords: Vec<(u32, u32)> = Vec::new();
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                match &self.insts[i as usize].op {
                    Op::Call(f, args) if self.funcs[*f as usize].name == "dx.op.tertiary.i32" => {
                        if let &[opcode, width, by, at] = args.as_slice()
                            && self.int_k(opcode) == Some((32, 52))
                            && self.int_k(width) == Some((32, 2))
                            && self.int_k(by) == Some((32, 2))
                            && let Some((_, offset)) = self.row_aligned_address(at)
                        {
                            dwords.push((i, (offset >> 2) & 3));
                        }
                    }
                    Op::Call(f, args) if is_row_read[*f as usize] => {
                        let &[_, handle, row] = args.as_slice() else {
                            continue;
                        };
                        let at = match self.op_of(row) {
                            Some(&Op::Bin(Bin::LShr, at, by, _))
                                if self.int_k(by) == Some((32, 4)) =>
                            {
                                at
                            }
                            Some(Op::Call(g, a))
                                if self.funcs[*g as usize].name == "dx.op.tertiary.i32"
                                    && a.len() == 4
                                    && self.int_k(a[0]) == Some((32, 52))
                                    && self.int_k(a[1]) == Some((32, 28))
                                    && self.int_k(a[2]) == Some((32, 4)) =>
                            {
                                a[3]
                            }
                            _ => continue,
                        };
                        let Some((terms, offset)) = self.row_aligned_address(at) else {
                            continue;
                        };
                        let reads = seen.entry((*f, handle, terms, offset >> 4)).or_default();
                        let earlier = reads.iter().find(|&&(_, at)| {
                            at == b || (cross_block && Self::dominates(&tree.idom, at, b))
                        });
                        match earlier {
                            Some(&(first, _)) => repl[i as usize] = Some(V::Inst(first)),
                            None => reads.push((i, b)),
                        }
                    }
                    &Op::Bin(Bin::And, x, y, _) => {
                        let (shifted, mask) =
                            if self.int_k(y).is_some() { (x, y) } else { (y, x) };
                        if self.int_k(mask) != Some((32, 3)) {
                            continue;
                        }
                        let Some(&Op::Bin(Bin::LShr, at, by, _)) = self.op_of(shifted) else {
                            continue;
                        };
                        if self.int_k(by) != Some((32, 2)) {
                            continue;
                        }
                        if let Some((_, offset)) = self.row_aligned_address(at) {
                            dwords.push((i, (offset >> 2) & 3));
                        }
                    }
                    _ => {}
                }
            }
        }
        for (i, dword) in dwords {
            repl[i as usize] = Some(self.i32(dword));
        }
        if repl.iter().all(Option::is_none) {
            return false;
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&i| repl[i as usize].is_none());
        }
        self.rewrite_values(&repl);
        true
    }

    fn instruction_uses(&self) -> Vec<u32> {
        let mut uses = vec![0u32; self.insts.len()];
        for blk in &self.blocks {
            for &id in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v {
                        uses[u as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), _, _)) = blk.term {
                uses[c as usize] += 1;
            }
        }
        uses
    }

    /// Rewrites `min(max(off, off + shift), L)` into `min(off, L - shift) + shift`
    /// for `shift <= L <= 0x7fff_ffc0` so `L - shift` is shared across reads of the
    /// same shifted view while preserving overflow and 2GB-clamp semantics.
    pub(super) fn share_view_shift_bounds(&mut self) {
        let mut uses = None;
        for blk in &self.blocks {
            for &id in &blk.body {
                let op = &self.insts[id as usize].op;
                let Some((V::Inst(max), limit @ 0x7fff_ffc0)) = self.umin_limit(op) else {
                    continue;
                };
                let Some((a, b)) = self.binary_i32_operands(&self.insts[max as usize].op, 39)
                else {
                    continue;
                };
                for (sum, off) in [(a, b), (b, a)] {
                    let V::Inst(add) = sum else { continue };
                    let Op::Bin(Bin::Add, x, y, _) = self.insts[add as usize].op else {
                        continue;
                    };
                    let shift = if off == x {
                        y
                    } else if off == y {
                        x
                    } else {
                        continue;
                    };
                    if !matches!(shift, V::Inst(_)) || self.unsigned_max(shift, 32, 6) > limit {
                        continue;
                    }
                    let counts = uses.get_or_insert_with(|| self.instruction_uses());
                    if counts[add as usize] != 1 || counts[max as usize] != 1 {
                        continue;
                    }
                    let Op::Call(f, args) = &self.insts[id as usize].op else {
                        unreachable!()
                    };
                    let bound = if args[1] == V::Inst(max) {
                        args[2]
                    } else {
                        args[1]
                    };
                    let clamp = Op::Call(*f, vec![args[0], off, sum]);
                    self.insts[add as usize].op = Op::Bin(Bin::Sub, bound, shift, 0);
                    self.insts[max as usize].op = clamp;
                    self.insts[id as usize].op = Op::Bin(Bin::Add, V::Inst(max), shift, 0);
                    break;
                }
            }
        }
    }

    /// Reuses identical explicit-LOD material SRV reads (`textureLoad`, `sampleLevel`,
    /// `sampleCmpLevelZero`, `bufferLoad`) across a single-predecessor edge within a
    /// short 32-instruction window without intervening writes.
    pub(super) fn reuse_material_reads(&mut self) {
        if !self.funcs.iter().any(|f| {
            matches!(
                f.name.split('.').nth(2),
                Some("textureLoad" | "sampleLevel" | "sampleCmpLevelZero" | "bufferLoad")
            )
        }) {
            return;
        }
        let tree = self.dominator_tree();
        let effects = self.effects();
        let mut repl = vec![None; self.insts.len()];
        let mut seen = FxHashMap::default();
        let mut changed = false;
        for &b in &tree.order {
            let &[parent] = tree.preds[b].as_slice() else {
                continue;
            };
            if parent == b || tree.idom[b] != parent {
                continue;
            }
            seen.clear();
            for (dist, &id) in self.blocks[parent].body.iter().rev().take(32).enumerate() {
                if self.class(&effects, id) == Effect::Writes {
                    break;
                }
                if let Some((f, args)) = self.material_read(id) {
                    seen.entry((f, args.to_vec())).or_insert((id, dist));
                }
            }
            if seen.is_empty() {
                continue;
            }
            for (pos, &id) in self.blocks[b].body.iter().take(32).enumerate() {
                if self.class(&effects, id) == Effect::Writes {
                    break;
                }
                if let Some((f, args)) = self.material_read(id)
                    && let Some(&(first, dist)) = seen.get(&(f, args.to_vec()))
                    && dist + pos < 32
                {
                    repl[id as usize] = Some(V::Inst(first));
                    changed = true;
                }
            }
        }
        if changed {
            self.rewrite_values(&repl);
        }
    }

    /// Forwards overlapping scalar/short raw SRV reads out of an existing wider
    /// vector raw SRV load within a 48-instruction write-free window.
    pub(super) fn forward_raw_lanes(&mut self) -> bool {
        let effects = self.effects();
        let mut lanes = FxHashMap::default();
        let mut forward = FxHashMap::default();
        for block in &self.blocks {
            lanes.clear();
            for (pos, &id) in block.body.iter().enumerate() {
                if self.class(&effects, id) == Effect::Writes {
                    lanes.clear();
                    continue;
                }
                let Some((f, args, width)) = self.raw_read_args(V::Inst(id)) else {
                    continue;
                };
                if self.raw_srv_load(id).is_none() || self.int_k(args[5]) != Some((32, 4)) {
                    continue;
                }
                let mut terms = Vec::new();
                let mut start = 0;
                self.split_byte_address(args[2], 6, &mut terms, &mut start);
                if start & 3 != 0 {
                    continue;
                }
                terms.sort_unstable();
                for lane in 0..width {
                    let Some(byte) = start.checked_add(4 * lane) else {
                        break;
                    };
                    let key = (f, args[1], terms.clone(), byte);
                    if let Some(&(prior, component, at)) = lanes.get(&key)
                        && pos - at <= 48
                    {
                        forward.insert((id, lane), (prior, component));
                    } else if width > 1 {
                        lanes.insert(key, (id, lane, pos));
                    }
                }
            }
        }
        if forward.is_empty() {
            return false;
        }
        let mut changed = false;
        for block in &self.blocks {
            for &id in &block.body {
                if let Op::Extract(V::Inst(src), component) = &mut self.insts[id as usize].op
                    && let Some(&(from, lane)) = forward.get(&(*src, *component))
                {
                    *src = from;
                    *component = lane;
                    changed = true;
                }
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Op, Term, V};

    #[test]
    fn reassociate_aligned_add_or_exposes_shared_base_and_coalesces_raw_srv_loads() {
        let mut m = Module::default();
        let void = m.void();
        let sig = m.func_ty(void, vec![]);
        m.function("main", sig, None, true);
        let b = m.new_block();

        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let i8p = m.ptr(i8t);
        let handle_t = m.named_struct("dx.types.Handle", vec![i8p]);
        let res_bind_t = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let res_props_t = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let res_ret_t = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

        let tid_sig = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_sig);
        let tid_fn = m.function("dx.op.threadId.i32", tid_sig, Some(Attr::ReadNone), false);
        let op93 = m.i32(93);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k4 = m.i32(4);
        let x = m.call(b, tid_fn, vec![op93, k0]);
        let y = m.call(b, tid_fn, vec![op93, k1]);
        let base_a = m.bin(b, Bin::Shl, x, k4); // low 4 bits zero
        let base_b = m.bin(b, Bin::Shl, y, k4); // low 4 bits zero
        let off0 = m.bin(b, Bin::Add, base_a, base_b);
        let b_or_4 = m.bin(b, Bin::Or, base_b, k4);
        let off4 = m.bin(b, Bin::Add, base_a, b_or_4); // reassociates to (base_a + base_b) | 4

        let bind_sig = m.func_ty(handle_t, vec![i32t, res_bind_t, i32t, i1t]);
        m.ptr(bind_sig);
        let bind_fn = m.function(
            "dx.op.createHandleFromBinding",
            bind_sig,
            Some(Attr::ReadNone),
            false,
        );
        let ann_sig = m.func_ty(handle_t, vec![i32t, handle_t, res_props_t]);
        m.ptr(ann_sig);
        let ann_fn = m.function("dx.op.annotateHandle", ann_sig, Some(Attr::ReadNone), false);
        let raw_sig = m.func_ty(res_ret_t, vec![i32t, handle_t, i32t, i32t, i8t, i32t]);
        m.ptr(raw_sig);
        let raw_fn = m.function(
            "dx.op.rawBufferLoad.i32",
            raw_sig,
            Some(Attr::ReadOnly),
            false,
        );

        let k128 = m.i32(128);
        let k_space1 = m.i32(1);
        let k_srv = m.i8(0);
        let res_bind = m.aggregate(res_bind_t, &[k128, k128, k_space1, k_srv]);
        let op217 = m.i32(217);
        let op216 = m.i32(216);
        let op139 = m.i32(139);
        let no = m.bool(false);
        let h_raw = m.call(b, bind_fn, vec![op217, res_bind, k128, no]);
        let k11 = m.i32(11);
        let props = m.aggregate(res_props_t, &[k11, k0]);
        let h = m.call(b, ann_fn, vec![op216, h_raw, props]);

        let undef = m.undef(i32t);
        let mask1 = m.i8(1);
        let ld0 = m.call(b, raw_fn, vec![op139, h, off0, undef, mask1, k4]);
        let ld4 = m.call(b, raw_fn, vec![op139, h, off4, undef, mask1, k4]);
        let e0 = m.extract(b, ld0, 0);
        let e1 = m.extract(b, ld4, 0);
        let sum = m.bin(b, Bin::Add, e0, e1);

        let wsig = m.func_ty(void, vec![i32t]);
        m.ptr(wsig);
        let sink = m.function("dx.op.storeOutput.i32", wsig, Some(Attr::NoUnwind), false);
        m.call(b, sink, vec![sum]);
        m.terminate(b, Term::Ret);

        assert!(m.reassociate_aligned_add_or());
        assert!(m.coalesce_raw_loads(true));
        let loads: Vec<u32> = m.blocks[b]
            .body
            .iter()
            .copied()
            .filter(|&id| m.raw_srv_load(id).is_some())
            .collect();
        assert_eq!(loads.len(), 1, "two aligned raw loads merged into one wide load");
        let (_, args, _) = m.raw_srv_load(loads[0]).unwrap();
        assert_eq!(m.int_k(args[4]), Some((8, 3)), "wide mask = 0b11 (2 dwords)");
    }

    #[test]
    fn fuse_cbuffer_rows_deduplicates_same_16byte_row_and_folds_lane() {
        let mut m = Module::default();
        let void = m.void();
        let sig = m.func_ty(void, vec![]);
        m.function("main", sig, None, true);
        let b = m.new_block();

        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let i8p = m.ptr(i8t);
        let handle_t = m.named_struct("dx.types.Handle", vec![i8p]);
        let cb_ret_t = m.named_struct("dx.types.CBufRet.i32", vec![i32t, i32t, i32t, i32t]);
        let tid_sig = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_sig);
        let tid_fn = m.function("dx.op.threadId.i32", tid_sig, Some(Attr::ReadNone), false);
        let h_sig = m.func_ty(handle_t, vec![i32t, i32t, i1t, i1t]);
        m.ptr(h_sig);
        let h_fn = m.function("dx.op.createHandleFromHeap", h_sig, Some(Attr::ReadNone), false);
        let cb_sig = m.func_ty(cb_ret_t, vec![i32t, handle_t, i32t]);
        m.ptr(cb_sig);
        let cb_fn = m.function("dx.op.cbufferLoadLegacy.i32", cb_sig, Some(Attr::ReadOnly), false);

        let k0 = m.i32(0);
        let k2 = m.i32(2);
        let k3 = m.i32(3);
        let k4 = m.i32(4);
        let k8 = m.i32(8);
        let op93 = m.i32(93);
        let op59 = m.i32(59);
        let op218 = m.i32(218);
        let no = m.bool(false);
        let h = m.call(b, h_fn, vec![op218, k0, no, no]);
        let tid = m.call(b, tid_fn, vec![op93, k0]);
        let aligned = m.bin(b, Bin::Shl, tid, k4);
        let at8 = m.bin(b, Bin::Add, aligned, k8);
        let row0 = m.bin(b, Bin::LShr, aligned, k4);
        let row1 = m.bin(b, Bin::LShr, at8, k4);
        let cb0 = m.call(b, cb_fn, vec![op59, h, row0]);
        let cb1 = m.call(b, cb_fn, vec![op59, h, row1]);
        let e0 = m.extract(b, cb0, 0);
        let e2 = m.extract(b, cb1, 2);
        let lane_shift = m.bin(b, Bin::LShr, at8, k2);
        let lane = m.bin(b, Bin::And, lane_shift, k3);
        let sum = m.bin(b, Bin::Add, e0, e2);
        let out = m.bin(b, Bin::Add, sum, lane);

        let wsig = m.func_ty(void, vec![i32t]);
        m.ptr(wsig);
        let sink = m.function("dx.op.storeOutput.i32", wsig, Some(Attr::NoUnwind), false);
        m.call(b, sink, vec![out]);
        m.terminate(b, Term::Ret);

        assert!(m.fuse_cbuffer_rows(true));
        let cb_calls = m.blocks[b]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.cbufferLoadLegacy.i32"))
            .count();
        assert_eq!(cb_calls, 1, "two reads of the same 16-byte cbuffer row fuse into one");
        let V::Inst(out_id) = out else { unreachable!() };
        let Op::Bin(Bin::Add, _, lane_v, _) = m.insts[out_id as usize].op else {
            unreachable!()
        };
        assert_eq!(m.int_k(lane_v), Some((32, 2)), "((aligned + 8) >> 2) & 3 folded to 2");
    }
}

