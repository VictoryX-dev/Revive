//! Barrier deduplication & fence narrowing, select-tree factoring, demand-driven
//! guarded-select elimination, same-condition diamond fusion, linear block
//! merging, next-gen algebraic idioms, and exact legacy-multiply simplifications.
//!
//! Ported from `skuza-oss/vodka` (`v0.7.3+`, GPL-3.0-or-later) and adapted for
//! VictoryX's 4-field `Op::Bin` IR and AMD strict-FP (`amd_strict_fp`) safety
//! invariants.

use std::collections::{HashMap, HashSet};

use super::super::{
    Attr, Bin, Block, Cast, Func, FxHashMap, Inst, Module, Op, Term, TypeDef, V, for_each_operand,
    pred, successors,
};
use super::{Effect, FxHashSet, Tree, effect, map_operands, nextgen_codegen};

#[derive(Clone, Copy, PartialEq, Eq)]
struct GuardSet {
    entries: [(V, bool); 4],
    len: u8,
}

impl GuardSet {
    const DUMMY: (V, bool) = (V::Inst(0), false);

    fn empty() -> Self {
        Self {
            entries: [Self::DUMMY; 4],
            len: 0,
        }
    }

    fn single(v: V, holds: bool) -> Self {
        Self {
            entries: [(v, holds), Self::DUMMY, Self::DUMMY, Self::DUMMY],
            len: 1,
        }
    }

    fn slice(&self) -> &[(V, bool)] {
        &self.entries[..self.len as usize]
    }

    fn push(&mut self, v: V, holds: bool) {
        if self.slice().contains(&(v, holds)) {
            return;
        }
        if (self.len as usize) < self.entries.len() {
            self.entries[self.len as usize] = (v, holds);
            self.len += 1;
        } else {
            self.entries[3] = (v, holds);
        }
    }

    fn with(mut self, v: V, holds: bool) -> Self {
        self.push(v, holds);
        self
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Demand {
    #[default]
    Unused,
    When(GuardSet),
    Always,
}

impl Demand {
    fn record(self, demands: &mut [Self], operand: V) {
        if let V::Inst(i) = operand {
            let previous = &mut demands[i as usize];
            if *previous == Self::Unused {
                *previous = self;
            } else if *previous != self && self != Self::Unused {
                *previous = Self::Always;
            }
        }
    }
}

impl Module {
    fn barrier_mode(&self, inst_idx: u32) -> Option<u32> {
        let Op::Call(f, args) = &self.insts[inst_idx as usize].op else {
            return None;
        };
        if self.funcs[*f as usize].name == "dx.op.barrier"
            && let Some(&mode) = args.get(1)
            && let Some((_, bits)) = self.int_k(mode)
        {
            return Some(bits as u32);
        }
        None
    }

    /// Drops redundant back-to-back `dx.op.barrier` calls within a block when no
    /// memory read or write stands between them and one barrier's fence flags cover the other.
    pub(super) fn dedup_barriers(&mut self) {
        let effects = self.effects();
        for b in 0..self.blocks.len() {
            if self.blocks[b].body.len() < 2 {
                continue;
            }
            let mut body = std::mem::take(&mut self.blocks[b].body);
            let mut keep = vec![true; body.len()];
            let mut last: Option<(usize, u32)> = None;
            let mut changed = false;
            for (pos, &inst_idx) in body.iter().enumerate() {
                if let Some(mode) = self.barrier_mode(inst_idx) {
                    if let Some((prev_pos, prev_mode)) = last {
                        if (prev_mode & mode) == mode {
                            keep[pos] = false;
                            changed = true;
                        } else if (prev_mode & mode) == prev_mode {
                            keep[prev_pos] = false;
                            last = Some((pos, mode));
                            changed = true;
                        } else {
                            last = Some((pos, mode));
                        }
                    } else {
                        last = Some((pos, mode));
                    }
                } else {
                    let sync_break = match &self.insts[inst_idx as usize].op {
                        Op::Load(..) | Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                        Op::Call(f, _) => {
                            self.funcs[*f as usize].name == "dx.op.barrier"
                                || matches!(
                                    self.class(&effects, inst_idx),
                                    Effect::Reads | Effect::Writes
                                )
                        }
                        _ => false,
                    };
                    if sync_break {
                        last = None;
                    }
                }
            }
            if changed {
                let mut k = 0;
                body.retain(|_| {
                    let r = keep[k];
                    k += 1;
                    r
                });
            }
            self.blocks[b].body = body;
        }
    }

    /// Strips `UAVFenceGlobal` (`2`) / `UAVFenceThreadGroup` (`4`) from `dx.op.barrier`
    /// calls that no global UAV write/atomic can reach along any CFG path.
    pub(super) fn narrow_barrier_modes(&mut self) {
        let nb = self.blocks.len();
        if nb == 0 {
            return;
        }
        let effects = self.effects();
        let is_uav_write = |inst_idx: u32| -> bool {
            let Op::Call(f, _) = self.insts[inst_idx as usize].op else {
                return false;
            };
            effects[f as usize] == Effect::Writes && self.funcs[f as usize].name != "dx.op.barrier"
        };

        let mut has_any_uav_barrier = false;
        let mut block_writes = vec![false; nb];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &inst_idx in &blk.body {
                if let Some(mode) = self.barrier_mode(inst_idx) {
                    if mode & 6 != 0 {
                        has_any_uav_barrier = true;
                    }
                } else if is_uav_write(inst_idx) {
                    block_writes[b] = true;
                }
            }
        }
        if !has_any_uav_barrier {
            return;
        }

        let mut in_dirty = vec![false; nb];
        let mut out_dirty = block_writes;
        let mut queue: Vec<usize> = (0..nb).filter(|&b| out_dirty[b]).collect();
        while let Some(b) = queue.pop() {
            for &s in &*successors(self.blocks[b].term) {
                if s < nb && !in_dirty[s] {
                    in_dirty[s] = true;
                    if !out_dirty[s] {
                        out_dirty[s] = true;
                        queue.push(s);
                    }
                }
            }
        }

        let mut to_narrow: Vec<(u32, u32)> = Vec::new();
        for (b, blk) in self.blocks.iter().enumerate() {
            let mut dirty = in_dirty[b];
            for &inst_idx in &blk.body {
                if let Some(mode) = self.barrier_mode(inst_idx) {
                    if !dirty && (mode & 6) != 0 {
                        let narrowed = mode & !6;
                        if narrowed != 0 {
                            to_narrow.push((inst_idx, narrowed));
                        }
                    }
                } else if is_uav_write(inst_idx) {
                    dirty = true;
                }
            }
        }
        for (inst_idx, narrowed) in to_narrow {
            let mode_v = self.i32(narrowed);
            if let Op::Call(_, ref mut args) = self.insts[inst_idx as usize].op
                && args.len() > 1
            {
                args[1] = mode_v;
            }
        }
    }

    fn guard_implies(&self, guard: V, holds: bool, target: V, depth: u32) -> Option<bool> {
        if guard == target {
            return Some(holds);
        }
        if depth == 0 {
            return None;
        }
        if let Some(op) = self.op_of(guard) {
            match *op {
                Op::Bin(Bin::And, a, b, _) if holds => {
                    if let Some(r) = self.guard_implies(a, true, target, depth - 1) {
                        return Some(r);
                    }
                    if let Some(r) = self.guard_implies(b, true, target, depth - 1) {
                        return Some(r);
                    }
                }
                Op::Bin(Bin::Or, a, b, _) if !holds => {
                    if let Some(r) = self.guard_implies(a, false, target, depth - 1) {
                        return Some(r);
                    }
                    if let Some(r) = self.guard_implies(b, false, target, depth - 1) {
                        return Some(r);
                    }
                }
                Op::Bin(Bin::Xor, a, b, _) => {
                    let inner = match (self.int_k(a), self.int_k(b)) {
                        (None, Some((1, 1))) => Some(a),
                        (Some((1, 1)), None) => Some(b),
                        _ => None,
                    };
                    if let Some(x) = inner
                        && let Some(r) = self.guard_implies(x, !holds, target, depth - 1)
                    {
                        return Some(r);
                    }
                }
                Op::Select(c, t, f) if self.int_bits(self.type_of(guard)) == Some(1) => {
                    let kt = self.int_k(t).map(|k| k.1);
                    let kf = self.int_k(f).map(|k| k.1);
                    if holds {
                        if kt == Some(0) {
                            if let Some(r) = self.guard_implies(c, false, target, depth - 1) {
                                return Some(r);
                            }
                            if let Some(r) = self.guard_implies(f, true, target, depth - 1) {
                                return Some(r);
                            }
                        } else if kf == Some(0) {
                            if let Some(r) = self.guard_implies(c, true, target, depth - 1) {
                                return Some(r);
                            }
                            if let Some(r) = self.guard_implies(t, true, target, depth - 1) {
                                return Some(r);
                            }
                        }
                    } else if kt == Some(1) {
                        if let Some(r) = self.guard_implies(c, false, target, depth - 1) {
                            return Some(r);
                        }
                        if let Some(r) = self.guard_implies(f, false, target, depth - 1) {
                            return Some(r);
                        }
                    } else if kf == Some(1) {
                        if let Some(r) = self.guard_implies(c, true, target, depth - 1) {
                            return Some(r);
                        }
                        if let Some(r) = self.guard_implies(t, false, target, depth - 1) {
                            return Some(r);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(nt) = self.bool_not(target) {
            return self.guard_implies(guard, holds, nt, depth - 1).map(|v| !v);
        }
        None
    }

    pub(super) fn propagates_demand(&self, op: &Op) -> bool {
        match op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) => true,
            Op::Call(f, args) => {
                let Some(name) = self.funcs[*f as usize].name.strip_prefix("dx.op.") else {
                    return false;
                };
                match name.split('.').next().unwrap() {
                    "unary" => args
                        .first()
                        .and_then(|&v| self.int_value(v))
                        .is_some_and(|code| matches!(code, 6..=29)),
                    "binary"
                    | "tertiary"
                    | "unaryBits"
                    | "dot2"
                    | "dot3"
                    | "dot4"
                    | "isSpecialFloat"
                    | "legacyF16ToF32"
                    | "legacyF32ToF16" => true,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn guards_imply(&self, gs: &GuardSet, target: V, depth: u32) -> Option<bool> {
        for &(g, h) in gs.slice() {
            if let Some(r) = self.guard_implies(g, h, target, depth) {
                return Some(r);
            }
        }
        if depth > 0
            && let Some(op) = self.op_of(target)
        {
            match *op {
                Op::Bin(Bin::And, a, b, _) => {
                    let ra = self.guards_imply(gs, a, depth - 1);
                    if ra == Some(false) {
                        return Some(false);
                    }
                    let rb = self.guards_imply(gs, b, depth - 1);
                    if rb == Some(false) {
                        return Some(false);
                    }
                    if ra == Some(true) && rb == Some(true) {
                        return Some(true);
                    }
                }
                Op::Bin(Bin::Or, a, b, _) => {
                    let ra = self.guards_imply(gs, a, depth - 1);
                    if ra == Some(true) {
                        return Some(true);
                    }
                    let rb = self.guards_imply(gs, b, depth - 1);
                    if rb == Some(true) {
                        return Some(true);
                    }
                    if ra == Some(false) && rb == Some(false) {
                        return Some(false);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn collect_conjuncts(
        &self,
        g: V,
        h: bool,
        out: &mut [(V, bool); 16],
        len: &mut usize,
        depth: u32,
    ) {
        if *len >= out.len() {
            return;
        }
        if !out[..*len].contains(&(g, h)) {
            out[*len] = (g, h);
            *len += 1;
        }
        if depth == 0 || *len >= out.len() {
            return;
        }
        let Some(op) = self.op_of(g) else { return };
        match *op {
            Op::Bin(Bin::And, a, b, _) if h => {
                self.collect_conjuncts(a, true, out, len, depth - 1);
                self.collect_conjuncts(b, true, out, len, depth - 1);
            }
            Op::Bin(Bin::Or, a, b, _) if !h => {
                self.collect_conjuncts(a, false, out, len, depth - 1);
                self.collect_conjuncts(b, false, out, len, depth - 1);
            }
            Op::Bin(Bin::Xor, a, b, _) => match (self.int_k(a), self.int_k(b)) {
                (None, Some((1, 1))) => self.collect_conjuncts(a, !h, out, len, depth - 1),
                (Some((1, 1)), None) => self.collect_conjuncts(b, !h, out, len, depth - 1),
                _ => {}
            },
            Op::Select(c, t, f) if self.int_bits(self.type_of(g)) == Some(1) => {
                let kt = self.int_k(t).map(|k| k.1);
                let kf = self.int_k(f).map(|k| k.1);
                if h {
                    if kt == Some(0) {
                        self.collect_conjuncts(c, false, out, len, depth - 1);
                        self.collect_conjuncts(f, true, out, len, depth - 1);
                    } else if kf == Some(0) {
                        self.collect_conjuncts(c, true, out, len, depth - 1);
                        self.collect_conjuncts(t, true, out, len, depth - 1);
                    }
                } else if kt == Some(1) {
                    self.collect_conjuncts(c, false, out, len, depth - 1);
                    self.collect_conjuncts(f, false, out, len, depth - 1);
                } else if kf == Some(1) {
                    self.collect_conjuncts(c, true, out, len, depth - 1);
                    self.collect_conjuncts(t, false, out, len, depth - 1);
                }
            }
            _ => {}
        }
    }

    fn record_demand(&self, demands: &mut [Demand], demand: Demand, operand: V) {
        let V::Inst(i) = operand else { return };
        let previous = &mut demands[i as usize];
        if *previous == Demand::Unused {
            *previous = demand;
        } else if *previous != demand && demand != Demand::Unused {
            match (*previous, demand) {
                (Demand::When(g1), Demand::When(g2)) => {
                    let mut merged = GuardSet::empty();
                    for &(a, ha) in g1.slice() {
                        if self.guards_imply(&g2, a, 4) == Some(ha) {
                            merged.push(a, ha);
                        }
                    }
                    for &(b, hb) in g2.slice() {
                        if self.guards_imply(&g1, b, 4) == Some(hb) {
                            merged.push(b, hb);
                        }
                    }
                    if merged.len == 0 {
                        let mut c1 = [GuardSet::DUMMY; 16];
                        let mut n1 = 0usize;
                        for &(a, ha) in g1.slice() {
                            self.collect_conjuncts(a, ha, &mut c1, &mut n1, 5);
                        }
                        for &(a, ha) in &c1[..n1] {
                            if self.guards_imply(&g2, a, 5) == Some(ha) {
                                merged.push(a, ha);
                            }
                        }
                    }
                    *previous = if merged.len > 0 {
                        Demand::When(merged)
                    } else {
                        Demand::Always
                    };
                }
                _ => *previous = Demand::Always,
            }
        }
    }

    /// Traces use conditions backward from register selects (including through
    /// shared lane-local ALU expressions and acyclic phis) to eliminate inner
    /// selects/and/or whose predicate is implied by every consumer.
    pub(super) fn remove_guarded_selects(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let effects = self.effects();
        let k_false = self.bool(false);
        let k_true = self.bool(true);
        let nb = self.blocks.len();
        let mut rpo_pos = vec![usize::MAX; nb];
        for (pos, &b) in tree.order.iter().enumerate() {
            rpo_pos[b] = pos;
        }
        let mut def_block = vec![usize::MAX; self.insts.len()];
        let mut phi_always = vec![false; nb];
        for &b in &tree.order {
            for &p in &self.blocks[b].phis {
                def_block[p as usize] = b;
            }
            for &id in &self.blocks[b].body {
                def_block[id as usize] = b;
            }
            if tree.preds[b]
                .iter()
                .any(|&pred| rpo_pos[pred] == usize::MAX || rpo_pos[pred] >= rpo_pos[b])
            {
                phi_always[b] = true;
            }
        }
        let mut demands = vec![Demand::Unused; self.insts.len()];
        let mut repl = vec![None; self.insts.len()];
        for &b in &tree.order {
            if let Some(Term::CondBr(c, ..)) = self.blocks[b].term {
                Demand::Always.record(&mut demands, c);
            }
            if phi_always[b] {
                for &p in &self.blocks[b].phis {
                    for_each_operand(&self.insts[p as usize].op, |v| {
                        Demand::Always.record(&mut demands, v);
                    });
                }
            }
        }
        let mut changed = false;
        for &b in tree.order.iter().rev() {
            for &i in self.blocks[b].body.iter().rev() {
                let op = &self.insts[i as usize].op;
                let demand = demands[i as usize];
                if demand == Demand::Unused && !self.has_effect(&effects, i) {
                    continue;
                }
                match *op {
                    Op::Select(c, t, f) => {
                        if let Demand::When(gs) = demand
                            && let Some(c_val) = self.guards_imply(&gs, c, 5)
                        {
                            let chosen = if c_val { t } else { f };
                            self.record_demand(&mut demands, demand, chosen);
                            repl[i as usize] = Some(chosen);
                            changed = true;
                        } else {
                            self.record_demand(&mut demands, demand, c);
                            let dt = match demand {
                                Demand::When(gs) => Demand::When(gs.with(c, true)),
                                _ => Demand::When(GuardSet::single(c, true)),
                            };
                            let df = match demand {
                                Demand::When(gs) => Demand::When(gs.with(c, false)),
                                _ => Demand::When(GuardSet::single(c, false)),
                            };
                            self.record_demand(&mut demands, dt, t);
                            self.record_demand(&mut demands, df, f);
                        }
                    }
                    Op::Bin(Bin::And, a, b_op, _)
                        if self.int_bits(self.insts[i as usize].ty) == Some(1) =>
                    {
                        if let Demand::When(gs) = demand {
                            if let Some(av) = self.guards_imply(&gs, a, 4) {
                                let chosen = if av { b_op } else { k_false };
                                self.record_demand(&mut demands, demand, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                            if let Some(bv) = self.guards_imply(&gs, b_op, 4) {
                                let chosen = if bv { a } else { k_false };
                                self.record_demand(&mut demands, demand, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                        }
                        self.record_demand(&mut demands, demand, a);
                        self.record_demand(&mut demands, demand, b_op);
                    }
                    Op::Bin(Bin::Or, a, b_op, _)
                        if self.int_bits(self.insts[i as usize].ty) == Some(1) =>
                    {
                        if let Demand::When(gs) = demand {
                            if let Some(av) = self.guards_imply(&gs, a, 4) {
                                let chosen = if av { k_true } else { b_op };
                                self.record_demand(&mut demands, demand, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                            if let Some(bv) = self.guards_imply(&gs, b_op, 4) {
                                let chosen = if bv { k_true } else { a };
                                self.record_demand(&mut demands, demand, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                        }
                        self.record_demand(&mut demands, demand, a);
                        self.record_demand(&mut demands, demand, b_op);
                    }
                    _ => {
                        let operands = if self.propagates_demand(op) {
                            demand
                        } else {
                            Demand::Always
                        };
                        for_each_operand(op, |v| self.record_demand(&mut demands, operands, v));
                    }
                }
            }
            if !phi_always[b] {
                for &p in &self.blocks[b].phis {
                    let d = demands[p as usize];
                    if d == Demand::Unused {
                        continue;
                    }
                    let phi_d = match d {
                        Demand::When(gs) => {
                            let mut kept = GuardSet::empty();
                            for &(g, h) in gs.slice() {
                                let dom_ok = match g {
                                    V::Inst(gi) => {
                                        let gb = def_block[gi as usize];
                                        gb != usize::MAX
                                            && gb != b
                                            && Self::dominates(&tree.idom, gb, b)
                                    }
                                    _ => true,
                                };
                                if dom_ok {
                                    kept.push(g, h);
                                }
                            }
                            if kept.len > 0 {
                                Demand::When(kept)
                            } else {
                                Demand::Always
                            }
                        }
                        other => other,
                    };
                    for_each_operand(&self.insts[p as usize].op, |v| {
                        self.record_demand(&mut demands, phi_d, v);
                    });
                }
            }
        }
        if changed {
            for blk in &mut self.blocks {
                blk.body.retain(|&i| repl[i as usize].is_none());
            }
            self.rewrite_values(&repl);
        }
        changed
    }

    fn is_hoistable_pure(&self, effects: &[Effect], idx: u32, in_header: bool) -> bool {
        if self.class(effects, idx) != Effect::Pure {
            return false;
        }
        match &self.insts[idx as usize].op {
            Op::Bin(op, ..) => in_header || !matches!(op, Bin::SDiv | Bin::UDiv | Bin::URem),
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                if short.starts_with("deriv") {
                    return false;
                }
                if name == "dx.op.createHandleFromHeap" {
                    let non_uniform = args
                        .get(3)
                        .is_some_and(|&v| self.int_k(v) == Some((1, 1)));
                    if non_uniform {
                        return false;
                    }
                    return in_header || args.get(1).is_some_and(|&v| self.int_k(v).is_some());
                }
                if self.is_host_table_read(idx) {
                    return in_header;
                }
                // Only bound singleton CBVs may move past a branch; heap CBVs may be
                // guarded by `VIEW_CONSTANT` / stride checks.
                if short.starts_with("cbufferLoadLegacy") {
                    return in_header
                        || args
                            .get(1)
                            .is_some_and(|&h| self.singleton_binding(h).is_some());
                }
                true
            }
            _ => true,
        }
    }

    /// Fuses two consecutive single-entry/single-exit diamonds branching on the
    /// same (or negated) condition into a single diamond, eliminating redundant
    /// branches and intermediate joins.
    pub(super) fn fuse_same_cond_diamonds(&mut self) -> bool {
        let mut any_changed = false;
        for _round in 0..32 {
            if self.blocks.len() < 4 {
                break;
            }
            let tree = self.dominator_tree();
            let effects = self.effects();
            let nb = self.blocks.len();
            let mut use_sites: Vec<Vec<(usize, Option<u32>)>> = vec![Vec::new(); self.insts.len()];
            for &b in &tree.order {
                for &p in &self.blocks[b].phis {
                    for_each_operand(&self.insts[p as usize].op, |v| {
                        if let V::Inst(u) = v {
                            use_sites[u as usize].push((b, Some(p)));
                        }
                    });
                }
                for &id in &self.blocks[b].body {
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(u) = v {
                            use_sites[u as usize].push((b, Some(id)));
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(u), _, _)) = self.blocks[b].term {
                    use_sites[u as usize].push((b, None));
                }
            }

            let collect_region = |start: usize,
                                  entry: usize,
                                  join: usize,
                                  blocks: &[Block],
                                  tree: &Tree|
             -> Option<(Vec<usize>, usize)> {
                if start == join {
                    return Some((Vec::new(), entry));
                }
                if start == 0
                    || start == entry
                    || tree.preds[start].len() != 1
                    || tree.preds[start][0] != entry
                    || tree.idom[start] != entry
                {
                    return None;
                }
                let mut reg = Vec::new();
                let mut seen = FxHashSet::default();
                let mut stack = vec![start];
                seen.insert(start);
                let mut exit: Option<usize> = None;
                while let Some(b) = stack.pop() {
                    if !Self::dominates(&tree.idom, start, b) {
                        return None;
                    }
                    reg.push(b);
                    let term = blocks[b].term?;
                    for &s in successors(Some(term)).iter() {
                        if s == join {
                            if !matches!(term, Term::Br(x) if x == join) {
                                return None;
                            }
                            if let Some(prev) = exit
                                && prev != b
                            {
                                return None;
                            }
                            exit = Some(b);
                        } else if seen.insert(s) {
                            stack.push(s);
                        }
                    }
                }
                let exit = exit?;
                Some((reg, exit))
            };

            let mut touched = vec![false; nb];
            let mut round_changed = false;

            for &entry in &tree.order {
                if touched[entry] {
                    continue;
                }
                let Some(Term::CondBr(c1, t1, f1)) = self.blocks[entry].term else {
                    continue;
                };
                if t1 == f1 {
                    continue;
                }
                let join1_cand = if tree.preds[t1].len() == 2 && tree.preds[t1].contains(&entry) {
                    Some(t1)
                } else if tree.preds[f1].len() == 2 && tree.preds[f1].contains(&entry) {
                    Some(f1)
                } else {
                    let mut cur = t1;
                    let mut steps = 0;
                    let mut found = None;
                    while steps < 16 {
                        steps += 1;
                        match self.blocks[cur].term {
                            Some(Term::Br(next)) => {
                                if tree.preds[next].len() == 2
                                    && Self::dominates(&tree.idom, entry, next)
                                {
                                    found = Some(next);
                                    break;
                                }
                                cur = next;
                            }
                            _ => break,
                        }
                    }
                    found
                };
                let Some(join1) = join1_cand else {
                    continue;
                };
                if join1 == 0
                    || join1 == entry
                    || touched[join1]
                    || tree.preds[join1].len() != 2
                    || !Self::dominates(&tree.idom, entry, join1)
                {
                    continue;
                }
                let Some((reg_t1, pred_t1)) = collect_region(t1, entry, join1, &self.blocks, &tree)
                else {
                    continue;
                };
                let Some((reg_f1, pred_f1)) = collect_region(f1, entry, join1, &self.blocks, &tree)
                else {
                    continue;
                };
                if pred_t1 == pred_f1
                    || !tree.preds[join1].contains(&pred_t1)
                    || !tree.preds[join1].contains(&pred_f1)
                {
                    continue;
                }
                if reg_t1.iter().chain(&reg_f1).any(|&b| touched[b]) {
                    continue;
                }

                let Some(Term::CondBr(c2, raw_t2, raw_f2)) = self.blocks[join1].term else {
                    continue;
                };
                if raw_t2 == raw_f2 {
                    continue;
                }
                let (t2, f2) = if c2 == c1 {
                    (raw_t2, raw_f2)
                } else if self.bool_not(c2) == Some(c1) || self.bool_not(c1) == Some(c2) {
                    (raw_f2, raw_t2)
                } else {
                    continue;
                };

                let join2_cand = if tree.preds[t2].len() == 2 && tree.preds[t2].contains(&join1) {
                    Some(t2)
                } else if tree.preds[f2].len() == 2 && tree.preds[f2].contains(&join1) {
                    Some(f2)
                } else {
                    let mut cur = t2;
                    let mut steps = 0;
                    let mut found = None;
                    while steps < 16 {
                        steps += 1;
                        match self.blocks[cur].term {
                            Some(Term::Br(next)) => {
                                if tree.preds[next].len() == 2
                                    && Self::dominates(&tree.idom, join1, next)
                                {
                                    found = Some(next);
                                    break;
                                }
                                cur = next;
                            }
                            _ => break,
                        }
                    }
                    found
                };
                let Some(join2) = join2_cand else {
                    continue;
                };
                if join2 == 0
                    || join2 == entry
                    || join2 == join1
                    || touched[join2]
                    || tree.preds[join2].len() != 2
                    || !Self::dominates(&tree.idom, join1, join2)
                {
                    continue;
                }
                let Some((reg_t2, pred_t2)) = collect_region(t2, join1, join2, &self.blocks, &tree)
                else {
                    continue;
                };
                let Some((reg_f2, pred_f2)) = collect_region(f2, join1, join2, &self.blocks, &tree)
                else {
                    continue;
                };
                if pred_t2 == pred_f2
                    || !tree.preds[join2].contains(&pred_t2)
                    || !tree.preds[join2].contains(&pred_f2)
                {
                    continue;
                }
                if reg_t2.iter().chain(&reg_f2).any(|&b| {
                    touched[b]
                        || b == entry
                        || b == join1
                        || b == join2
                        || reg_t1.contains(&b)
                        || reg_f1.contains(&b)
                }) {
                    continue;
                }
                if reg_t1.contains(&join2) || reg_f1.contains(&join2) {
                    continue;
                }

                let join1_body_set: FxHashSet<u32> =
                    self.blocks[join1].body.iter().copied().collect();
                let reg_t2_set: FxHashSet<usize> = reg_t2.iter().copied().collect();
                let reg_f2_set: FxHashSet<usize> = reg_f2.iter().copied().collect();
                let join2_phis_set: FxHashSet<u32> =
                    self.blocks[join2].phis.iter().copied().collect();

                let mut placement: FxHashMap<u32, u8> = FxHashMap::default();
                let mut sink_t2: Vec<u32> = Vec::new();
                let mut sink_f2: Vec<u32> = Vec::new();
                let mut sink_j2: Vec<u32> = Vec::new();
                let mut hoist_e: Vec<u32> = Vec::new();
                let mut ok = true;

                for &m in self.blocks[join1].body.iter().rev() {
                    if !self.is_hoistable_pure(&effects, m, false) {
                        ok = false;
                        break;
                    }
                    let mut in_t2 = false;
                    let mut in_f2 = false;
                    let mut in_j2 = false;
                    let mut in_entry = false;
                    let mut bad_use = false;
                    for &(ub, uinst) in &use_sites[m as usize] {
                        if ub == join1 {
                            if let Some(ui) = uinst {
                                if let Some(&pl) = placement.get(&ui) {
                                    match pl {
                                        0 => in_t2 = true,
                                        1 => in_f2 = true,
                                        2 => in_j2 = true,
                                        3 => in_entry = true,
                                        _ => bad_use = true,
                                    }
                                } else {
                                    bad_use = true;
                                }
                            } else {
                                in_entry = true;
                            }
                        } else if reg_t2_set.contains(&ub) {
                            in_t2 = true;
                        } else if reg_f2_set.contains(&ub) {
                            in_f2 = true;
                        } else if ub == join2 && uinst.is_some_and(|ui| join2_phis_set.contains(&ui))
                        {
                            let ui = uinst.unwrap();
                            if let Op::Phi(inc) = &self.insts[ui as usize].op {
                                for &(val, from) in inc {
                                    if val == V::Inst(m) {
                                        if from == pred_t2 {
                                            in_t2 = true;
                                        } else if from == pred_f2 {
                                            in_f2 = true;
                                        } else {
                                            bad_use = true;
                                        }
                                    }
                                }
                            } else {
                                bad_use = true;
                            }
                        } else if Self::dominates(&tree.idom, join2, ub) {
                            in_j2 = true;
                        } else {
                            bad_use = true;
                        }
                    }
                    if bad_use {
                        ok = false;
                        break;
                    }
                    let pl = if !in_entry && in_t2 && !in_f2 && !in_j2 && t2 != join2 {
                        0u8
                    } else if !in_entry && in_f2 && !in_t2 && !in_j2 && f2 != join2 {
                        1u8
                    } else if !in_entry && !in_t2 && !in_f2 {
                        2u8
                    } else if in_entry
                        && !in_t2
                        && !in_f2
                        && !in_j2
                        && matches!(self.insts[m as usize].op, Op::Bin(Bin::Xor, _, _, _))
                    {
                        3u8
                    } else {
                        ok = false;
                        break;
                    };
                    placement.insert(m, pl);
                    match pl {
                        0 => sink_t2.push(m),
                        1 => sink_f2.push(m),
                        2 => sink_j2.push(m),
                        3 => hoist_e.push(m),
                        _ => unreachable!(),
                    }
                }
                if !ok {
                    continue;
                }
                for &m in &self.blocks[join1].body {
                    let pl_m = placement[&m];
                    for_each_operand(&self.insts[m as usize].op, |v| {
                        if let V::Inst(u) = v
                            && join1_body_set.contains(&u)
                        {
                            let pl_u = placement[&u];
                            let legal = pl_u == 3 || pl_u == pl_m;
                            if !legal {
                                ok = false;
                            }
                        }
                    });
                }
                if !ok {
                    continue;
                }

                let mut j1_phi_map: FxHashMap<u32, (V, V)> = FxHashMap::default();
                for &p in &self.blocks[join1].phis {
                    let Op::Phi(inc) = &self.insts[p as usize].op else {
                        ok = false;
                        break;
                    };
                    let vt = inc
                        .iter()
                        .rfind(|&&(_, from)| from == pred_t1)
                        .map(|&(v, _)| v);
                    let vf = inc
                        .iter()
                        .rfind(|&&(_, from)| from == pred_f1)
                        .map(|&(v, _)| v);
                    let (Some(vt), Some(vf)) = (vt, vf) else {
                        ok = false;
                        break;
                    };
                    j1_phi_map.insert(p, (vt, vf));
                }
                if !ok {
                    continue;
                }

                hoist_e.reverse();
                sink_t2.reverse();
                sink_f2.reverse();
                sink_j2.reverse();

                self.blocks[entry].body.extend(hoist_e);
                if !sink_t2.is_empty() {
                    let old = std::mem::take(&mut self.blocks[t2].body);
                    sink_t2.extend(old);
                    self.blocks[t2].body = sink_t2;
                }
                if !sink_f2.is_empty() {
                    let old = std::mem::take(&mut self.blocks[f2].body);
                    sink_f2.extend(old);
                    self.blocks[f2].body = sink_f2;
                }
                if !sink_j2.is_empty() {
                    let old = std::mem::take(&mut self.blocks[join2].body);
                    sink_j2.extend(old);
                    self.blocks[join2].body = sink_j2;
                }

                if !j1_phi_map.is_empty() {
                    for &b in &reg_t2 {
                        for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                            map_operands(&mut self.insts[id as usize].op, |v| {
                                if let V::Inst(u) = v
                                    && let Some(&(vt, _)) = j1_phi_map.get(&u)
                                {
                                    vt
                                } else {
                                    v
                                }
                            });
                        }
                        if let Some(Term::CondBr(V::Inst(u), bt, bf)) = self.blocks[b].term
                            && let Some(&(vt, _)) = j1_phi_map.get(&u)
                        {
                            self.blocks[b].term = Some(Term::CondBr(vt, bt, bf));
                        }
                    }
                    for &b in &reg_f2 {
                        for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                            map_operands(&mut self.insts[id as usize].op, |v| {
                                if let V::Inst(u) = v
                                    && let Some(&(_, vf)) = j1_phi_map.get(&u)
                                {
                                    vf
                                } else {
                                    v
                                }
                            });
                        }
                        if let Some(Term::CondBr(V::Inst(u), bt, bf)) = self.blocks[b].term
                            && let Some(&(_, vf)) = j1_phi_map.get(&u)
                        {
                            self.blocks[b].term = Some(Term::CondBr(vf, bt, bf));
                        }
                    }
                }

                let new_true_entry_target = if t1 != join1 {
                    t1
                } else if t2 != join2 {
                    t2
                } else {
                    join2
                };
                let new_false_entry_target = if f1 != join1 {
                    f1
                } else if f2 != join2 {
                    f2
                } else {
                    join2
                };
                self.blocks[entry].term = Some(Term::CondBr(
                    c1,
                    new_true_entry_target,
                    new_false_entry_target,
                ));

                if t1 != join1 {
                    self.blocks[pred_t1].term =
                        Some(Term::Br(if t2 != join2 { t2 } else { join2 }));
                }
                if f1 != join1 {
                    self.blocks[pred_f1].term =
                        Some(Term::Br(if f2 != join2 { f2 } else { join2 }));
                }
                if t2 != join2 {
                    let new_t2_pred = pred_t1;
                    for &p in &self.blocks[t2].phis {
                        if let Op::Phi(inc) = &mut self.insts[p as usize].op {
                            for entry_inc in inc.iter_mut() {
                                if entry_inc.1 == join1 {
                                    entry_inc.1 = new_t2_pred;
                                }
                            }
                        }
                    }
                }
                if f2 != join2 {
                    let new_f2_pred = pred_f1;
                    for &p in &self.blocks[f2].phis {
                        if let Op::Phi(inc) = &mut self.insts[p as usize].op {
                            for entry_inc in inc.iter_mut() {
                                if entry_inc.1 == join1 {
                                    entry_inc.1 = new_f2_pred;
                                }
                            }
                        }
                    }
                }

                let new_pred_t = if t2 != join2 { pred_t2 } else { pred_t1 };
                let new_pred_f = if f2 != join2 { pred_f2 } else { pred_f1 };
                for &q in &self.blocks[join2].phis {
                    if let Op::Phi(inc) = &mut self.insts[q as usize].op {
                        for (val, from) in inc.iter_mut() {
                            if *from == pred_t2 {
                                if let V::Inst(u) = *val
                                    && let Some(&(vt, _)) = j1_phi_map.get(&u)
                                {
                                    *val = vt;
                                }
                                *from = new_pred_t;
                            } else if *from == pred_f2 {
                                if let V::Inst(u) = *val
                                    && let Some(&(_, vf)) = j1_phi_map.get(&u)
                                {
                                    *val = vf;
                                }
                                *from = new_pred_f;
                            }
                        }
                    }
                }
                let old_j1_phis = std::mem::take(&mut self.blocks[join1].phis);
                for p in old_j1_phis {
                    let (vt, vf) = j1_phi_map[&p];
                    self.insts[p as usize].op = Op::Phi(vec![(vt, new_pred_t), (vf, new_pred_f)]);
                    self.blocks[join2].phis.push(p);
                }

                self.blocks[join1].body.clear();
                self.blocks[join1].term = None;
                touched[entry] = true;
                touched[join1] = true;
                touched[join2] = true;
                for &b in reg_t1
                    .iter()
                    .chain(&reg_f1)
                    .chain(&reg_t2)
                    .chain(&reg_f2)
                {
                    touched[b] = true;
                }
                round_changed = true;
                any_changed = true;
            }
            if !round_changed {
                break;
            }
        }
        any_changed
    }

    /// Merges single-predecessor unconditional-branch chains (`a: Br(b)` into `a`).
    pub(super) fn merge_linear_blocks(&mut self) {
        if self.blocks.len() < 2 {
            return;
        }
        let reached = self.reached();
        let mut incoming_edges = vec![0usize; self.blocks.len()];
        for (b, block) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &to in successors(block.term).iter() {
                incoming_edges[to] += 1;
            }
        }
        let mut repl = vec![None; self.insts.len()];
        for b in (0..self.blocks.len()).filter(|&b| reached[b]) {
            while let Some(Term::Br(to)) = self.blocks[b].term {
                if to == 0 || to == b || incoming_edges[to] != 1 {
                    break;
                }
                let next = std::mem::take(&mut self.blocks[to]);
                for i in next.phis {
                    let Op::Phi(incoming) = &self.insts[i as usize].op else {
                        unreachable!()
                    };
                    if let &[(value, from)] = incoming.as_slice() {
                        debug_assert_eq!(from, b);
                        repl[i as usize] = Some(value);
                    }
                }
                self.blocks[b].body.extend(next.body);
                self.blocks[b].term = next.term;
                for &succ in successors(next.term).iter() {
                    for &i in &self.blocks[succ].phis {
                        let Op::Phi(incoming) = &mut self.insts[i as usize].op else {
                            unreachable!()
                        };
                        for (_, from) in incoming {
                            if *from == to {
                                *from = b;
                            }
                        }
                    }
                }
            }
        }
        if repl.iter().any(Option::is_some) {
            self.rewrite_values(&repl);
        }
    }

    /// Collapses nested `select` chains and factors shared outer `select`/`and`/`or`
    /// operations out of `select` arms.
    pub(super) fn simplify_select_trees(&mut self) -> bool {
        let mut any_changed = false;
        let i1_ty = self.int(1);
        for _ in 0..4 {
            let reached = self.reached();
            let mut uses = vec![0u32; self.insts.len()];
            for (b, blk) in self.blocks.iter().enumerate() {
                if !reached[b] {
                    continue;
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
            let mut round_changed = false;
            let num_blocks = self.blocks.len();
            for b in 0..num_blocks {
                if !reached[b] || self.blocks[b].body.is_empty() {
                    continue;
                }
                let old_body = std::mem::take(&mut self.blocks[b].body);
                let mut new_body = Vec::with_capacity(old_body.len());
                for i in old_body {
                    let ty = self.insts[i as usize].ty;
                    if let Op::Select(c, t, f) = self.insts[i as usize].op {
                        if self.int_bits(ty) == Some(1) && self.int_bits(self.type_of(c)) == Some(1)
                        {
                            if self.int_k(f) == Some((1, 1))
                                && let Some(a) = self.bool_not(t)
                            {
                                let k_true = self.bool(true);
                                let m_id = self.insts.len() as u32;
                                self.insts.push(Inst {
                                    ty: i1_ty,
                                    op: Op::Bin(Bin::And, c, a, 0),
                                });
                                uses.push(1);
                                self.insts[i as usize].op =
                                    Op::Bin(Bin::Xor, V::Inst(m_id), k_true, 0);
                                new_body.push(m_id);
                                new_body.push(i);
                                round_changed = true;
                                continue;
                            }
                            if self.int_k(t) == Some((1, 0))
                                && let Some(a) = self.bool_not(f)
                            {
                                let k_true = self.bool(true);
                                let m_id = self.insts.len() as u32;
                                self.insts.push(Inst {
                                    ty: i1_ty,
                                    op: Op::Bin(Bin::Or, c, a, 0),
                                });
                                uses.push(1);
                                self.insts[i as usize].op =
                                    Op::Bin(Bin::Xor, V::Inst(m_id), k_true, 0);
                                new_body.push(m_id);
                                new_body.push(i);
                                round_changed = true;
                                continue;
                            }
                        }
                        // 1. `select(c1, select(c2, a, b), b)` -> `select(c1 & c2, a, b)`
                        if let V::Inst(ti) = t
                            && uses[ti as usize] == 1
                            && let Op::Select(c2, a, b_arm) = self.insts[ti as usize].op
                            && b_arm == f
                        {
                            let m_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i1_ty,
                                op: Op::Bin(Bin::And, c, c2, 0),
                            });
                            uses.push(1);
                            uses[ti as usize] = 0;
                            self.insts[i as usize].op = Op::Select(V::Inst(m_id), a, f);
                            new_body.push(m_id);
                            new_body.push(i);
                            round_changed = true;
                            continue;
                        }
                        // 2. `select(c1, a, select(c2, a, b))` -> `select(c1 | c2, a, b)`
                        if let V::Inst(fi) = f
                            && uses[fi as usize] == 1
                            && let Op::Select(c2, a, b_arm) = self.insts[fi as usize].op
                            && a == t
                        {
                            let m_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i1_ty,
                                op: Op::Bin(Bin::Or, c, c2, 0),
                            });
                            uses.push(1);
                            uses[fi as usize] = 0;
                            self.insts[i as usize].op = Op::Select(V::Inst(m_id), t, b_arm);
                            new_body.push(m_id);
                            new_body.push(i);
                            round_changed = true;
                            continue;
                        }
                        // 3. `select(c1, or(c2, x), x)` (i1) -> `or(c1 & c2, x)`
                        if ty == i1_ty
                            && let V::Inst(ti) = t
                            && uses[ti as usize] == 1
                            && let Op::Bin(Bin::Or, oa, ob, _) = self.insts[ti as usize].op
                            && (oa == f || ob == f)
                        {
                            let c2 = if oa == f { ob } else { oa };
                            let m_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i1_ty,
                                op: Op::Bin(Bin::And, c, c2, 0),
                            });
                            uses.push(1);
                            uses[ti as usize] = 0;
                            self.insts[i as usize].op = Op::Bin(Bin::Or, V::Inst(m_id), f, 0);
                            new_body.push(m_id);
                            new_body.push(i);
                            round_changed = true;
                            continue;
                        }
                        // 4. Factor identical outer select/and/or out of both arms.
                        if let (V::Inst(ti), V::Inst(fi)) = (t, f)
                            && ti != fi
                            && (uses[ti as usize] == 1 || uses[fi as usize] == 1)
                        {
                            let factored = match (
                                self.insts[ti as usize].op.clone(),
                                self.insts[fi as usize].op.clone(),
                            ) {
                                (Op::Select(d1, a1, b1), Op::Select(d2, a2, b2)) if d1 == d2 => {
                                    if a1 == a2 {
                                        Some((Op::Select(c, b1, b2), true, d1, a1))
                                    } else if b1 == b2 {
                                        Some((Op::Select(c, a1, a2), false, d1, b1))
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            };
                            if let Some((inner_op, shared_true, d1, k)) = factored {
                                let s_id = self.insts.len() as u32;
                                self.insts.push(Inst { ty, op: inner_op });
                                uses.push(1);
                                uses[ti as usize] = uses[ti as usize].saturating_sub(1);
                                uses[fi as usize] = uses[fi as usize].saturating_sub(1);
                                self.insts[i as usize].op = if shared_true {
                                    Op::Select(d1, k, V::Inst(s_id))
                                } else {
                                    Op::Select(d1, V::Inst(s_id), k)
                                };
                                new_body.push(s_id);
                                new_body.push(i);
                                round_changed = true;
                                continue;
                            }
                            if self.int_bits(ty).is_some()
                                && let (Op::Bin(bop1, a1, b1, _), Op::Bin(bop2, a2, b2, _)) = (
                                    self.insts[ti as usize].op.clone(),
                                    self.insts[fi as usize].op.clone(),
                                )
                                && bop1 == bop2
                                && matches!(bop1, Bin::And | Bin::Or)
                            {
                                let shared = if a1 == a2 {
                                    Some((a1, b1, b2))
                                } else if a1 == b2 {
                                    Some((a1, b1, a2))
                                } else if b1 == a2 {
                                    Some((b1, a1, b2))
                                } else if b1 == b2 {
                                    Some((b1, a1, a2))
                                } else {
                                    None
                                };
                                if let Some((k, o1, o2)) = shared {
                                    let s_id = self.insts.len() as u32;
                                    self.insts.push(Inst {
                                        ty,
                                        op: Op::Select(c, o1, o2),
                                    });
                                    uses.push(1);
                                    uses[ti as usize] = uses[ti as usize].saturating_sub(1);
                                    uses[fi as usize] = uses[fi as usize].saturating_sub(1);
                                    self.insts[i as usize].op =
                                        Op::Bin(bop1, k, V::Inst(s_id), 0);
                                    new_body.push(s_id);
                                    new_body.push(i);
                                    round_changed = true;
                                    continue;
                                }
                            }
                        }
                    }
                    new_body.push(i);
                }
                self.blocks[b].body = new_body;
            }
            if !round_changed {
                break;
            }
            any_changed = true;
        }
        any_changed
    }

    /// Propagates outer `Select(cond, t, f)` outcomes through single-use pure
    /// chains feeding `t`/`f` to collapse inner `Select(cond, ..)` nodes.
    pub(super) fn narrow_guarded_selects(&mut self) -> bool {
        let reached = self.reached();
        let mut uses = vec![0u32; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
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
        let is_safe_passthrough = |id: u32, insts: &[Inst], funcs: &[Func]| -> bool {
            let eff = match &insts[id as usize].op {
                Op::Call(f, _) => effect(&funcs[*f as usize]),
                _ => Effect::Pure,
            };
            if eff != Effect::Pure {
                return false;
            }
            matches!(
                insts[id as usize].op,
                Op::Bin(b, ..) if !matches!(b, Bin::SDiv | Bin::UDiv | Bin::URem)
            ) || matches!(
                insts[id as usize].op,
                Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) | Op::Select(..)
            )
        };
        let mut dead_q = Vec::new();
        let drop_dead_uses =
            |dead_q: &mut Vec<u32>, uses: &mut [u32], insts: &[Inst], funcs: &[Func]| {
                while let Some(d) = dead_q.pop() {
                    let is_pure = match &insts[d as usize].op {
                        Op::Call(f, _) => effect(&funcs[*f as usize]) == Effect::Pure,
                        Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => false,
                        _ => true,
                    };
                    if !is_pure {
                        continue;
                    }
                    for_each_operand(&insts[d as usize].op, |v| {
                        if let V::Inst(op) = v
                            && uses[op as usize] > 0
                        {
                            uses[op as usize] -= 1;
                            if uses[op as usize] == 0 {
                                dead_q.push(op);
                            }
                        }
                    });
                }
            };
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &id in blk.phis.iter().chain(&blk.body) {
                if uses[id as usize] == 0 {
                    dead_q.push(id);
                }
            }
        }
        drop_dead_uses(&mut dead_q, &mut uses, &self.insts, &self.funcs);

        let mut changed = false;
        let block_count = self.blocks.len();
        for b in (0..block_count).rev() {
            if !reached[b] {
                continue;
            }
            for idx in (0..self.blocks[b].body.len()).rev() {
                let s_id = self.blocks[b].body[idx];
                if uses[s_id as usize] == 0 {
                    continue;
                }
                let Op::Select(cond, t, f) = self.insts[s_id as usize].op else {
                    continue;
                };
                let mut stack = vec![(t, true), (f, false)];
                let mut seen = HashSet::new();
                while let Some((val, want)) = stack.pop() {
                    let V::Inst(u) = val else {
                        continue;
                    };
                    if uses[u as usize] != 1
                        || !seen.insert(u)
                        || !is_safe_passthrough(u, &self.insts, &self.funcs)
                    {
                        continue;
                    }
                    let mut op = self.insts[u as usize].op.clone();
                    let mut local_changed = false;
                    let mut next = Vec::new();
                    map_operands(&mut op, |v| {
                        if let V::Inst(s2) = v
                            && let Op::Select(c2, t2, f2) = self.insts[s2 as usize].op
                            && c2 == cond
                        {
                            let chosen = if want { t2 } else { f2 };
                            if chosen != v {
                                if uses[s2 as usize] > 0 {
                                    uses[s2 as usize] -= 1;
                                    if uses[s2 as usize] == 0 {
                                        dead_q.push(s2);
                                    }
                                }
                                if let V::Inst(cn) = chosen {
                                    uses[cn as usize] += 1;
                                }
                                drop_dead_uses(&mut dead_q, &mut uses, &self.insts, &self.funcs);
                                local_changed = true;
                                next.push(chosen);
                                return chosen;
                            }
                        }
                        next.push(v);
                        v
                    });
                    if local_changed {
                        self.insts[u as usize].op = op;
                        changed = true;
                    }
                    for nv in next {
                        stack.push((nv, want));
                    }
                }
            }
        }
        changed
    }

    fn unary_arg(&self, v: V, name: &str, opcode: i64) -> Option<V> {
        let args = self.call_args(v, name)?;
        let &[op, x] = args else {
            return None;
        };
        (self.int_value(op) == Some(opcode)).then_some(x)
    }

    fn collect_finite_square_terms(&self, v: V, terms: &mut Vec<V>, depth: u32) -> bool {
        if depth == 0 {
            return false;
        }
        if let Some(k) = self.float_k(v) {
            return k == 0.0;
        }
        let V::Inst(idx) = v else { return false };
        match &self.insts[idx as usize].op {
            Op::Bin(Bin::Mul, a, b, _)
                if *a == *b
                    && matches!(
                        self.types[self.insts[idx as usize].ty.0 as usize],
                        TypeDef::Float
                    )
                    && !self.may_be_non_finite(*a, 4) =>
            {
                if !terms.contains(a) {
                    terms.push(*a);
                }
                true
            }
            Op::Bin(Bin::Add, a, b, _)
                if matches!(
                    self.types[self.insts[idx as usize].ty.0 as usize],
                    TypeDef::Float
                ) =>
            {
                self.collect_finite_square_terms(*a, terms, depth - 1)
                    && self.collect_finite_square_terms(*b, terms, depth - 1)
            }
            Op::Call(f, args)
                if self.funcs[*f as usize].name == "dx.op.tertiary.f32"
                    && args.first().and_then(|&op| self.int_value(op)) == Some(46) =>
            {
                let [_, a, b, c] = args.as_slice() else {
                    return false;
                };
                if a == b && !self.may_be_non_finite(*a, 4) {
                    if !terms.contains(a) {
                        terms.push(*a);
                    }
                    self.collect_finite_square_terms(*c, terms, depth - 1)
                } else {
                    false
                }
            }
            Op::Call(f, args)
                if matches!(
                    self.funcs[*f as usize].name.as_str(),
                    "dx.op.dot2.f32" | "dx.op.dot3.f32" | "dx.op.dot4.f32"
                ) =>
            {
                let n = (args.len().saturating_sub(1)) / 2;
                if n >= 2 && args.len() == 1 + 2 * n {
                    let mut ok = true;
                    for k in 0..n {
                        let a = args[1 + k];
                        let b = args[1 + n + k];
                        if a != b || self.may_be_non_finite(a, 4) {
                            ok = false;
                            break;
                        }
                        if !terms.contains(&a) {
                            terms.push(a);
                        }
                    }
                    ok
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn zero_when_terms_zero(&self, v: V, dot: V, terms: &[V], depth: u32) -> bool {
        if v == dot || terms.contains(&v) {
            return true;
        }
        if depth == 0 {
            return false;
        }
        let V::Inst(idx) = v else { return false };
        match &self.insts[idx as usize].op {
            Op::Bin(Bin::Sub, a, b, _)
                if matches!(
                    self.types[self.insts[idx as usize].ty.0 as usize],
                    TypeDef::Float
                ) && self.float_k(*a) == Some(0.0) =>
            {
                self.zero_when_terms_zero(*b, dot, terms, depth - 1)
            }
            Op::Bin(Bin::Mul, a, b, _)
                if matches!(
                    self.types[self.insts[idx as usize].ty.0 as usize],
                    TypeDef::Float
                ) =>
            {
                (self.float_k(*a).is_some_and(f32::is_finite)
                    && self.zero_when_terms_zero(*b, dot, terms, depth - 1))
                    || (self.float_k(*b).is_some_and(f32::is_finite)
                        && self.zero_when_terms_zero(*a, dot, terms, depth - 1))
            }
            Op::Call(f, args)
                if self.funcs[*f as usize].name == "dx.op.unary.f32"
                    && args.first().and_then(|&op| self.int_value(op)) == Some(6) =>
            {
                args.get(1)
                    .is_some_and(|&x| self.zero_when_terms_zero(x, dot, terms, depth - 1))
            }
            _ => false,
        }
    }

    /// Simplifies guarded legacy multiplies when `FAST_MUL_LEGACY` is active AND
    /// AMD strict-FP (`amd_strict_fp()`) is off (strictly skipped on AMD default
    /// `0x19` mode so `0 * Inf -> NaN` can never leak into lighting/shadows).
    pub(super) fn simplify_legacy_muls(&mut self) -> bool {
        if crate::emit::shader_opt() & crate::emit::FAST_MUL_LEGACY == 0
            || crate::emit::amd_strict_fp()
        {
            return false;
        }
        let reached = self.reached();
        let mut protected = self.strict_fp_insts();

        let mut rsqrt_changed = false;
        let mut users_of: Vec<Vec<u32>> = vec![Vec::new(); self.insts.len()];
        let mut cond_used: Vec<bool> = vec![false; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &id in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v {
                        users_of[u as usize].push(id);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = blk.term {
                cond_used[u as usize] = true;
            }
        }
        let mut clamp_sites: Vec<(usize, u32, V)> = Vec::new();
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &r_id in &blk.body {
                if protected[r_id as usize] || cond_used[r_id as usize] {
                    continue;
                }
                let Some(dot) = self.unary_arg(V::Inst(r_id), "dx.op.unary.f32", 25) else {
                    continue;
                };
                if self.f32_lo(dot, 4, &mut Vec::new()).is_some_and(|lo| lo > 0.0) {
                    continue;
                }
                let mut terms: Vec<V> = Vec::new();
                if !self.collect_finite_square_terms(dot, &mut terms, 6) || terms.is_empty() {
                    continue;
                }
                let r_users = &users_of[r_id as usize];
                if r_users.is_empty() {
                    continue;
                }
                let mut has_mul = false;
                let all_safe = r_users.iter().all(|&uid| {
                    if protected[uid as usize] {
                        return false;
                    }
                    match self.insts[uid as usize].op {
                        Op::Bin(Bin::Mul, ma, mb, _) => {
                            let other = if ma == V::Inst(r_id) {
                                mb
                            } else if mb == V::Inst(r_id) {
                                ma
                            } else {
                                return false;
                            };
                            has_mul = true;
                            self.zero_when_terms_zero(other, dot, &terms, 3)
                        }
                        Op::Cmp(pred::OEQ, ca, cb) => {
                            (ca == V::Inst(r_id) && self.float_k(cb) == Some(0.0))
                                || (cb == V::Inst(r_id) && self.float_k(ca) == Some(0.0))
                        }
                        _ => false,
                    }
                });
                if has_mul && all_safe {
                    clamp_sites.push((b, r_id, dot));
                }
            }
        }
        if !clamp_sites.is_empty() {
            let f32t = self.float();
            let i32t = self.int(32);
            let sig = self.func_ty(f32t, vec![i32t, f32t, f32t]);
            self.ptr(sig);
            let V::Func(f_bin) =
                self.function("dx.op.binary.f32", sig, Some(Attr::ReadNone), false)
            else {
                unreachable!()
            };
            let op_fmax = self.i32(35);
            let flt_min = self.f32(f32::MIN_POSITIVE.to_bits());
            let mut by_block: HashMap<usize, Vec<(u32, u32)>> = HashMap::new();
            for (b, r_id, dot) in clamp_sites {
                let clamp_id = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: f32t,
                    op: Op::Call(f_bin, vec![op_fmax, dot, flt_min]),
                });
                protected.push(false);
                if let Op::Call(_, ref mut args) = self.insts[r_id as usize].op {
                    args[1] = V::Inst(clamp_id);
                }
                by_block.entry(b).or_default().push((r_id, clamp_id));
                rsqrt_changed = true;
            }
            for (b, pairs) in by_block {
                let mut new_body = Vec::with_capacity(self.blocks[b].body.len() + pairs.len());
                for &id in &self.blocks[b].body {
                    for &(r_id, clamp_id) in &pairs {
                        if r_id == id {
                            new_body.push(clamp_id);
                        }
                    }
                    new_body.push(id);
                }
                self.blocks[b].body = new_body;
            }
        }

        let match_oeq_zero = |m: &Module, v: V| -> Option<V> {
            let &Op::Cmp(pred::OEQ, x, y) = m.op_of(v)? else {
                return None;
            };
            if m.float_k(y).map(f32::to_bits) == Some(0) {
                Some(x)
            } else if m.float_k(x).map(f32::to_bits) == Some(0) {
                Some(y)
            } else {
                None
            }
        };

        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut changed = false;
        let mut any_repl = false;
        for b in 0..self.blocks.len() {
            if !reached[b] {
                continue;
            }
            for pos in 0..self.blocks[b].body.len() {
                let i = self.blocks[b].body[pos];
                if protected[i as usize] {
                    continue;
                }
                let Op::Select(cond, zero, prod) = self.insts[i as usize].op else {
                    continue;
                };
                if self.float_k(zero).map(f32::to_bits) != Some(0) {
                    continue;
                }
                let Some(&Op::Bin(Bin::Mul, a, b_op, _)) = self.op_of(prod) else {
                    continue;
                };
                let bdepth = if nextgen_codegen() { 8 } else { 6 };
                let a_fin = self.f32_abs(a, bdepth, &mut Vec::new()).is_some()
                    || !self.may_be_non_finite(a, 4);
                let b_fin = self.f32_abs(b_op, bdepth, &mut Vec::new()).is_some()
                    || !self.may_be_non_finite(b_op, 4);

                if let Some(&Op::Bin(Bin::Or, c1, c2, _)) = self.op_of(cond)
                    && let (Some(x1), Some(x2)) =
                        (match_oeq_zero(self, c1), match_oeq_zero(self, c2))
                    && ((x1 == a && x2 == b_op) || (x1 == b_op && x2 == a))
                {
                    let (c_a, c_b) = if x1 == a { (c1, c2) } else { (c2, c1) };
                    if a == b_op || (a_fin && b_fin) {
                        repl[i as usize] = Some(prod);
                        any_repl = true;
                        changed = true;
                    } else if a_fin {
                        if self.is_provably_nonzero_finite_f32(a) {
                            repl[i as usize] = Some(prod);
                            any_repl = true;
                        } else {
                            self.insts[i as usize].op = Op::Select(c_a, zero, prod);
                        }
                        changed = true;
                    } else if b_fin {
                        if self.is_provably_nonzero_finite_f32(b_op) {
                            repl[i as usize] = Some(prod);
                            any_repl = true;
                        } else {
                            self.insts[i as usize].op = Op::Select(c_b, zero, prod);
                        }
                        changed = true;
                    }
                    continue;
                }

                if let Some(x) = match_oeq_zero(self, cond)
                    && (x == a || x == b_op)
                {
                    let other_fin = if x == a { b_fin } else { a_fin };
                    if a == b_op || other_fin || self.is_provably_nonzero_finite_f32(x) {
                        repl[i as usize] = Some(prod);
                        any_repl = true;
                        changed = true;
                    }
                }
            }
        }
        if any_repl {
            for blk in &mut self.blocks {
                blk.body.retain(|&i| repl[i as usize].is_none());
            }
            self.rewrite_values(&repl);
        }
        changed || rsqrt_changed
    }

    /// Exact algebraic/clamp/select strength reductions (`VICTORYX_NEXTGEN_CODEGEN`):
    /// redundant `saturate`/`abs`/`fmin`/`fmax`, nested `umin`/`umax` constant
    /// merging, `cmp ne/eq (select c, nz, 0), 0 -> c`, and non-strict `FMad(0, b, c) -> c`
    /// (guarded against `amd_strict_fp()` so AMD keeps IEEE NaN/Inf safety).
    pub(super) fn simplify_nextgen_idioms(&mut self) -> bool {
        let reached = self.reached();
        let allow_fast_fmad_zero = self.fast_fp && !crate::emit::amd_strict_fp();
        let protected = if allow_fast_fmad_zero {
            self.strict_fp_insts()
        } else {
            vec![true; self.insts.len()]
        };

        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut any = false;
        let mut mutated = false;
        for b in 0..self.blocks.len() {
            if !reached[b] {
                continue;
            }
            for pos in 0..self.blocks[b].body.len() {
                let id = self.blocks[b].body[pos];
                let op = self.insts[id as usize].op.clone();
                match op {
                    Op::Select(_, a, b) if a == b => {
                        repl[id as usize] = Some(a);
                        any = true;
                    }
                    Op::Cmp(pred::NE, x, y) => {
                        let sel = if self.int_k(y).is_some_and(|(_, k)| k == 0) {
                            Some(x)
                        } else if self.int_k(x).is_some_and(|(_, k)| k == 0) {
                            Some(y)
                        } else {
                            None
                        };
                        if let Some(s) = sel
                            && let Some(&Op::Select(c, t, f)) = self.op_of(s)
                            && self.int_k(t).is_some_and(|(_, k)| k != 0)
                            && self.int_k(f).is_some_and(|(_, k)| k == 0)
                        {
                            repl[id as usize] = Some(c);
                            any = true;
                        }
                    }
                    Op::Cmp(pred::EQ, x, y) => {
                        let sel = if self.int_k(y).is_some_and(|(_, k)| k == 0) {
                            Some(x)
                        } else if self.int_k(x).is_some_and(|(_, k)| k == 0) {
                            Some(y)
                        } else {
                            None
                        };
                        if let Some(s) = sel
                            && let Some(&Op::Select(c, t, f)) = self.op_of(s)
                            && self.int_k(t).is_some_and(|(_, k)| k == 0)
                            && self.int_k(f).is_some_and(|(_, k)| k != 0)
                        {
                            repl[id as usize] = Some(c);
                            any = true;
                        }
                    }
                    Op::Call(f, args) => {
                        let name = self.funcs[f as usize].name.as_str();
                        let code = args.first().and_then(|&v| self.int_k(v)).map(|(_, k)| k);
                        match (name, code, args.as_slice()) {
                            ("dx.op.unary.f32", Some(7), [_, inner]) => {
                                if self.unary_arg(*inner, "dx.op.unary.f32", 7).is_some() {
                                    repl[id as usize] = Some(*inner);
                                    any = true;
                                }
                            }
                            ("dx.op.unary.f32", Some(6), [_, inner]) => {
                                if self.unary_arg(*inner, "dx.op.unary.f32", 6).is_some()
                                    || self.unary_arg(*inner, "dx.op.unary.f32", 7).is_some()
                                {
                                    repl[id as usize] = Some(*inner);
                                    any = true;
                                }
                            }
                            ("dx.op.binary.f32", Some(35 | 36), [_, a, b]) if a == b => {
                                repl[id as usize] = Some(*a);
                                any = true;
                            }
                            ("dx.op.binary.i32", Some(op_k @ (39 | 40)), [_, a, b]) => {
                                let pair = if let Some((32, c2)) = self.int_k(*b) {
                                    Some((*a, c2 as u32))
                                } else if let Some((32, c2)) = self.int_k(*a) {
                                    Some((*b, c2 as u32))
                                } else {
                                    None
                                };
                                if let Some((inner, c2)) = pair
                                    && let Some((ia, ib)) = self
                                        .op_of(inner)
                                        .and_then(|o| self.binary_i32_operands(o, op_k))
                                {
                                    let inner_pair = if let Some((32, c1)) = self.int_k(ib) {
                                        Some((ia, c1 as u32))
                                    } else if let Some((32, c1)) = self.int_k(ia) {
                                        Some((ib, c1 as u32))
                                    } else {
                                        None
                                    };
                                    if let Some((x, c1)) = inner_pair {
                                        let combined = if op_k == 40 {
                                            c1.min(c2)
                                        } else {
                                            c1.max(c2)
                                        };
                                        if combined == c1 {
                                            repl[id as usize] = Some(inner);
                                            any = true;
                                        } else {
                                            let c_val = self.i32(combined);
                                            if let Op::Call(_, ref mut cargs) =
                                                self.insts[id as usize].op
                                            {
                                                cargs[1] = x;
                                                cargs[2] = c_val;
                                                mutated = true;
                                            }
                                        }
                                    }
                                }
                            }
                            ("dx.op.tertiary.f32", Some(46), [_, a, b, c])
                                if allow_fast_fmad_zero && !protected[id as usize] =>
                            {
                                let a_zero = self.float_k(*a).map(f32::to_bits) == Some(0);
                                let b_zero = self.float_k(*b).map(f32::to_bits) == Some(0);
                                if (a_zero && self.f32_abs(*b, 6, &mut Vec::new()).is_some())
                                    || (b_zero && self.f32_abs(*a, 6, &mut Vec::new()).is_some())
                                {
                                    repl[id as usize] = Some(*c);
                                    any = true;
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
        if any {
            for blk in &mut self.blocks {
                blk.body.retain(|&i| repl[i as usize].is_none());
            }
            self.rewrite_values(&repl);
        }
        any || mutated
    }

    /// Exact local proof for legacy zero-guards on unpacked integer channels:
    /// `(UiToFp|SiToFp)(n)` can only yield `+0.0` or a normal float, and scaling
    /// `+0.0` by a positive normal constant already produces exact `+0.0`.
    pub(super) fn fold_scaled_integer_guards(&mut self) {
        let mut replacements = None;
        for block in &self.blocks {
            for &id in &block.body {
                let Op::Select(V::Inst(test), zero, V::Inst(product)) = self.insts[id as usize].op
                else {
                    continue;
                };
                if self.float_k(zero).map(f32::to_bits) != Some(0) {
                    continue;
                }
                let Op::Cmp(pred::OEQ, lhs, rhs) = self.insts[test as usize].op else {
                    continue;
                };
                let x = if rhs == zero {
                    lhs
                } else if lhs == zero {
                    rhs
                } else {
                    continue;
                };
                let V::Inst(convert) = x else { continue };
                if !matches!(
                    self.insts[convert as usize].op,
                    Op::Cast(Cast::UiToFp | Cast::SiToFp, _)
                ) {
                    continue;
                }
                let Op::Bin(Bin::Mul, a, b, _) = self.insts[product as usize].op else {
                    continue;
                };
                let scale = if a == x {
                    b
                } else if b == x {
                    a
                } else {
                    continue;
                };
                if self
                    .float_k(scale)
                    .is_some_and(|k| k > 0.0 && k.is_normal())
                {
                    let repl = replacements.get_or_insert_with(|| vec![None; self.insts.len()]);
                    repl[id as usize] = Some(V::Inst(product));
                }
            }
        }
        if let Some(repl) = replacements {
            self.rewrite_values(&repl);
        }
    }

    /// Wave votes whose answer the way into their block already fixes, and selects
    /// nested on their own condition (`VICTORYX_EXEC_CLEANUP`, compute stages only):
    /// gives what it changed ([`ExecFolds`]).
    ///
    /// Why it holds: every lane running a block reached by one edge took that edge, so
    /// a branch `CondBr(c, yes, no)` with `yes != no` fixes `c` to true in `yes` (false
    /// in `no`) for each running lane, and `waveAnyTrue(c)` there has that answer. A
    /// branch on `waveAnyTrue(p)` itself (our wave skips, `guarded.rs`) is the same for
    /// the whole wave, so where the vote is made in the branching block its taken side
    /// runs with the lanes that voted and `waveAnyTrue(p)` repeats its answer (a vote
    /// made in an earlier block may have counted lanes that left before the branch).
    /// Within one block a second vote on the same predicate gives the first one's answer
    /// (the same lanes run all of a block). A join is reached by more than one edge and
    /// learns nothing. Pixel programs are left out: helper lanes take branches but not
    /// votes.
    ///
    /// `select(c, select(c, a, b), x)` is `select(c, a, x)` (and the mirror image), done
    /// only where the inner select is made earlier in the same block and has no other use,
    /// so no select is left behind and no value lives past its block.
    ///
    /// Ported from skuza-oss/vodka 60e4ffd (`fold_exec_masks`, GPL-3.0-or-later), written
    /// for our optimiser, without its implication walk (`LARP_EXEC_EDGES`).
    pub(super) fn fold_exec_masks(&mut self) -> ExecFolds {
        let (found, answers, arms) = self.exec_folds();
        for &(id, c, t, f) in &arms {
            self.insts[id as usize].op = Op::Select(c, t, f);
        }
        if !answers.is_empty() {
            let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
            for (id, answer) in answers {
                repl[id as usize] = Some(match answer {
                    Answer::Known(k) => self.bool(k),
                    Answer::Vote(v) => v,
                });
            }
            self.rewrite_values(&repl);
        }
        found
    }

    /// What [`Self::fold_exec_masks`] would change, without changing it: what it found,
    /// the votes with their answers, and the selects with their new arms.
    #[allow(clippy::type_complexity)]
    pub(crate) fn exec_folds(&self) -> (ExecFolds, Vec<(u32, Answer)>, Vec<(u32, V, V, V)>) {
        let mut found = ExecFolds::default();
        let (mut answers, mut arms) = (Vec::new(), Vec::new());
        if self.blocks.is_empty() {
            return (found, answers, arms);
        }
        let tree = self.dominator_tree();
        let mut uses = vec![0usize; self.insts.len()];
        for block in &self.blocks {
            for &id in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(i) = v {
                        uses[i as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(i), ..)) = block.term {
                uses[i as usize] += 1;
            }
        }
        for &b in &tree.order {
            // predicate -> the answer of a vote on it in this block
            let mut votes: FxHashMap<V, Answer> = FxHashMap::default();
            if let [parent] = tree.preds[b][..]
                && let Some(Term::CondBr(cond, yes, no)) = self.blocks[parent].term
                && yes != no
            {
                let value = Answer::Known(b == yes);
                votes.insert(cond, value);
                // Only a vote made in the branching block itself. Our lowering also votes
                // where a lane mask is defined and branches on it later (`lane_mask`), and
                // lanes that left in between (a divergent branch, a loop they exit at
                // another iteration) were counted but are not here, so its answer need
                // not hold for the lanes that reach `b`.
                if matches!(cond, V::Inst(i) if self.blocks[parent].body.contains(&i))
                    && let Some(&[_, predicate]) = self.call_args(cond, "dx.op.waveAnyTrue")
                {
                    votes.insert(predicate, value);
                }
            }
            let mut made_here: FxHashSet<u32> = FxHashSet::default();
            for &id in &self.blocks[b].body {
                made_here.insert(id);
                let v = V::Inst(id);
                if let Some(&[_, predicate]) = self.call_args(v, "dx.op.waveAnyTrue") {
                    let first = *votes.entry(predicate).or_insert(Answer::Vote(v));
                    if first != Answer::Vote(v) {
                        answers.push((id, first));
                        found.votes += 1;
                    }
                }
                if let Op::Select(c, t, f) = self.insts[id as usize].op {
                    let inner = |arm: V, side: usize| match arm {
                        V::Inst(i) if uses[i as usize] == 1 && made_here.contains(&i) => {
                            match self.insts[i as usize].op {
                                Op::Select(ic, a, b) if ic == c => Some([a, b][side]),
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    let (nt, nf) = (inner(t, 0), inner(f, 1));
                    if nt.is_some() || nf.is_some() {
                        arms.push((id, c, nt.unwrap_or(t), nf.unwrap_or(f)));
                        found.selects += usize::from(nt.is_some()) + usize::from(nf.is_some());
                    }
                }
            }
        }
        (found, answers, arms)
    }
}

/// The answer of a wave vote [`Module::exec_folds`] knows: a constant, or an earlier
/// vote's in the same block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Known(bool),
    Vote(V),
}

/// What [`Module::fold_exec_masks`] finds: wave votes whose answer is known, and
/// select arms nested on their own condition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExecFolds {
    pub(crate) votes: usize,
    pub(crate) selects: usize,
}

impl ExecFolds {
    pub(crate) fn any(self) -> bool {
        self.votes + self.selects > 0
    }
}

/// Whether compute programs fold the wave votes and nested selects
/// [`Module::fold_exec_masks`] proves (`VICTORYX_EXEC_CLEANUP`): on unless the variable
/// says `0`, `off`, `false` or `no`. Exact: the same lanes compute the same values, only
/// votes whose answer is already fixed and selects that pick the same arm go. Part of the
/// shader cache's key (`crate::SWITCHES`).
pub(crate) fn exec_cleanup() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| exec_cleanup_value(std::env::var("VICTORYX_EXEC_CLEANUP").ok().as_deref()))
}

/// [`exec_cleanup`] of the variable's value (`None`: not set, which is on).
fn exec_cleanup_value(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        let v = v.trim();
        ["0", "off", "false", "no"].iter().any(|off| v.eq_ignore_ascii_case(off))
    })
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Op, Term, V, pred};
    use super::super::{ALL, DEAD, FOLD, GUARDS};

    fn make_base() -> (Module, usize, V, V) {
        let mut m = Module::default();
        let void = m.void();
        let sig = m.func_ty(void, vec![]);
        m.function("main", sig, None, true);
        let entry = m.new_block();
        let i32t = m.int(32);
        let tid_sig = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_sig);
        let tid_fn = m.function("dx.op.threadId.i32", tid_sig, Some(Attr::ReadNone), false);
        let op = m.i32(93);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let x = m.call(entry, tid_fn, vec![op, k0]);
        let y = m.call(entry, tid_fn, vec![op, k1]);
        (m, entry, x, y)
    }

    #[test]
    fn dedup_barriers_drops_dominated_back_to_back_barriers_and_stops_at_memory() {
        let (mut m, entry, _, _) = make_base();
        let void = m.void();
        let i32t = m.int(32);
        let bsig = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(bsig);
        let bar = m.function("dx.op.barrier", bsig, Some(Attr::NoDuplicate), false);
        let op80 = m.i32(80);
        let m9 = m.i32(9);
        let m1 = m.i32(1);
        m.call(entry, bar, vec![op80, m9]);
        m.call(entry, bar, vec![op80, m1]);
        let g = m.global("lds", i32t, 3);
        m.store(entry, g, m1);
        m.call(entry, bar, vec![op80, m1]);
        m.call(entry, bar, vec![op80, m9]);
        m.terminate(entry, Term::Ret);

        m.dedup_barriers();
        let modes: Vec<u32> = m.blocks[entry]
            .body
            .iter()
            .filter_map(|&id| m.barrier_mode(id))
            .collect();
        assert_eq!(modes, vec![9, 9], "dominated barriers dropped while store splits them");
    }

    #[test]
    fn narrow_barrier_modes_strips_uav_fence_without_uav_writes_and_keeps_after_uav_store() {
        let (mut m, entry, x, _) = make_base();
        let void = m.void();
        let i32t = m.int(32);
        let bsig = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(bsig);
        let bar = m.function("dx.op.barrier", bsig, Some(Attr::NoDuplicate), false);
        let op80 = m.i32(80);
        let m3 = m.i32(3); // SyncThreadGroup (1) | UAVFenceGlobal (2)
        let first = m.call(entry, bar, vec![op80, m3]);

        // Dummy UAV write call (`Attr::NoUnwind` -> Effect::Writes)
        let wsig = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(wsig);
        let wfn = m.function("dx.op.rawBufferStore.i32", wsig, Some(Attr::NoUnwind), false);
        m.call(entry, wfn, vec![x, x]);
        let second = m.call(entry, bar, vec![op80, m3]);
        m.terminate(entry, Term::Ret);

        m.narrow_barrier_modes();
        let V::Inst(first_id) = first else { unreachable!() };
        let V::Inst(second_id) = second else { unreachable!() };
        assert_eq!(m.barrier_mode(first_id), Some(1), "pre-write barrier drops UAV fence");
        assert_eq!(m.barrier_mode(second_id), Some(3), "post-write barrier keeps UAV fence");
    }

    #[test]
    fn simplify_select_trees_and_remove_guarded_selects_collapse_nested_guards() {
        let (mut m, entry, x, y) = make_base();
        let i32t = m.int(32);
        let void = m.void();
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k2 = m.i32(2);
        let c1 = m.cmp(entry, pred::NE, x, k0);
        let c2 = m.cmp(entry, pred::NE, y, k0);
        // select(c1, select(c2, x, k2), k2) -> select(c1 & c2, x, k2)
        let inner = m.select(entry, c2, x, k2);
        let outer = m.select(entry, c1, inner, k2);
        // Demanded inner select under same condition c1:
        let dup = m.select(entry, c1, x, y);
        let sum = m.bin(entry, Bin::Add, dup, k1);
        let guarded = m.select(entry, c1, sum, outer);

        let wsig = m.func_ty(void, vec![i32t]);
        m.ptr(wsig);
        let sink = m.function("dx.op.storeOutput.i32", wsig, Some(Attr::NoUnwind), false);
        m.call(entry, sink, vec![guarded]);
        m.terminate(entry, Term::Ret);

        m.optimise(DEAD | FOLD | GUARDS);
        let selects = m.blocks[entry]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Select(..)))
            .count();
        assert_eq!(
            selects, 1,
            "all 4 nested and guarded selects collapse to 1: select(c1, x + 1, 2)"
        );
    }

    #[test]
    fn fuse_same_cond_diamonds_merges_adjacent_matching_diamonds() {
        let (mut m, entry, x, y) = make_base();
        let i32t = m.int(32);
        let void = m.void();
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k2 = m.i32(2);
        let c = m.cmp(entry, pred::NE, x, k0);

        let t1 = m.new_block();
        let f1 = m.new_block();
        let j1 = m.new_block();
        let t2 = m.new_block();
        let f2 = m.new_block();
        let j2 = m.new_block();

        m.terminate(entry, Term::CondBr(c, t1, f1));
        let a1 = m.bin(t1, Bin::Add, x, k1);
        m.terminate(t1, Term::Br(j1));
        let b1 = m.bin(f1, Bin::Add, y, k1);
        m.terminate(f1, Term::Br(j1));
        let p1 = m.phi(j1, i32t);
        m.set_phi(p1, vec![(a1, t1), (b1, f1)]);
        m.terminate(j1, Term::CondBr(c, t2, f2));
        let a2 = m.bin(t2, Bin::Add, p1, k2);
        m.terminate(t2, Term::Br(j2));
        let b2 = m.bin(f2, Bin::Sub, p1, k2);
        m.terminate(f2, Term::Br(j2));
        let p2 = m.phi(j2, i32t);
        m.set_phi(p2, vec![(a2, t2), (b2, f2)]);

        let wsig = m.func_ty(void, vec![i32t]);
        m.ptr(wsig);
        let sink = m.function("dx.op.storeOutput.i32", wsig, Some(Attr::NoUnwind), false);
        m.call(j2, sink, vec![p2]);
        m.terminate(j2, Term::Ret);

        assert!(m.fuse_same_cond_diamonds());
        m.merge_linear_blocks();
        let cond_brs = m
            .blocks
            .iter()
            .filter(|blk| matches!(blk.term, Some(Term::CondBr(..))))
            .count();
        assert_eq!(cond_brs, 1, "two diamonds on the same condition fuse into one");
    }

    #[test]
    fn simplify_nextgen_idioms_folds_clamps_and_amd_strict_fp_blocks_legacy_mul_fold() {
        let (mut m, entry, x, y) = make_base();
        let i32t = m.int(32);
        let f32t = m.float();
        let void = m.void();

        // umin(umin(x, 10), 4) -> umin(x, 4)
        let bsig = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(bsig);
        let bfn = m.function("dx.op.binary.i32", bsig, Some(Attr::ReadNone), false);
        let op40 = m.i32(40);
        let k10 = m.i32(10);
        let k4 = m.i32(4);
        let inner = m.call(entry, bfn, vec![op40, x, k10]);
        let outer = m.call(entry, bfn, vec![op40, inner, k4]);

        // saturate(saturate(f)) -> saturate(f)
        let usig = m.func_ty(f32t, vec![i32t, f32t]);
        m.ptr(usig);
        let ufn = m.function("dx.op.unary.f32", usig, Some(Attr::ReadNone), false);
        let op7 = m.i32(7);
        let fx = m.cast(entry, super::super::super::Cast::Bitcast, x, f32t);
        let fy = m.cast(entry, super::super::super::Cast::Bitcast, y, f32t);
        let sat1 = m.call(entry, ufn, vec![op7, fx]);
        let sat2 = m.call(entry, ufn, vec![op7, sat1]);

        // Legacy mul guard: select(fx == 0.0 || fy == 0.0, 0.0, fx * fy) must NOT fold on AMD strict-FP
        let f0 = m.f32(0);
        let ezx = m.cmp(entry, pred::OEQ, fx, f0);
        let ezy = m.cmp(entry, pred::OEQ, fy, f0);
        let anyz = m.bin(entry, Bin::Or, ezx, ezy);
        let prod = m.bin(entry, Bin::Mul, fx, fy);
        let lmul = m.select(entry, anyz, f0, prod);

        let wsig_i = m.func_ty(void, vec![i32t]);
        m.ptr(wsig_i);
        let sink_i = m.function("dx.op.storeOutput.i32", wsig_i, Some(Attr::NoUnwind), false);
        let wsig_f = m.func_ty(void, vec![f32t]);
        m.ptr(wsig_f);
        let sink_f = m.function("dx.op.storeOutput.f32", wsig_f, Some(Attr::NoUnwind), false);
        m.call(entry, sink_i, vec![outer]);
        m.call(entry, sink_f, vec![sat2]);
        m.call(entry, sink_f, vec![lmul]);
        m.terminate(entry, Term::Ret);
        m.fast_fp = true;

        crate::emit::lower::TEST_HOST_AMD.set(Some(true));
        m.optimise(ALL);
        let lmul_ran = m.simplify_legacy_muls();
        crate::emit::lower::TEST_HOST_AMD.set(None);

        assert!(!lmul_ran, "simplify_legacy_muls must stay disabled under AMD strict-FP");
        let umin_calls = m.blocks[entry]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.binary.i32"))
            .count();
        let sat_calls = m.blocks[entry]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.unary.f32"))
            .count();
        let has_select = m.blocks[entry]
            .body
            .iter()
            .any(|&id| matches!(m.insts[id as usize].op, Op::Select(..)));
        assert_eq!(umin_calls, 1, "nested umin collapsed to single umin(x, 4)");
        assert_eq!(sat_calls, 1, "nested saturate collapsed to single saturate");
        assert!(has_select, "legacy mul zero guard preserved on AMD strict-FP");
    }

    /// A compute module with one thread id `x`, `dx.op.waveAnyTrue` and a store that
    /// keeps the values a test looks at alive.
    struct Votes {
        m: Module,
        entry: usize,
        x: V,
        any: u32,
        keep: u32,
    }

    impl Votes {
        fn new() -> Self {
            let (mut m, entry, x, _) = make_base();
            let (void, i1, i32t) = (m.void(), m.int(1), m.int(32));
            let any_sig = m.func_ty(i1, vec![i32t, i1]);
            m.ptr(any_sig);
            let V::Func(any) = m.function("dx.op.waveAnyTrue", any_sig, Some(Attr::NoUnwind), false)
            else {
                unreachable!()
            };
            let keep_sig = m.func_ty(void, vec![i32t, i1]);
            m.ptr(keep_sig);
            let V::Func(keep) =
                m.function("dx.op.rawBufferStore.i1", keep_sig, Some(Attr::NoUnwind), false)
            else {
                unreachable!()
            };
            Votes { m, entry, x, any, keep }
        }

        fn vote(&mut self, b: usize, p: V) -> V {
            let op = self.m.i32(113);
            self.m.call(b, V::Func(self.any), vec![op, p])
        }

        /// Stores `v`; returns the store, whose second operand is what it reads now.
        fn keep(&mut self, b: usize, v: V) -> u32 {
            let op = self.m.i32(140);
            let V::Inst(id) = self.m.call(b, V::Func(self.keep), vec![op, v]) else {
                unreachable!()
            };
            id
        }

        fn kept(&self, store: u32) -> V {
            let Op::Call(_, ref args) = self.m.insts[store as usize].op else {
                unreachable!()
            };
            args[1]
        }
    }

    #[test]
    fn a_vote_behind_a_branch_on_its_own_predicate_has_the_branch_answer() {
        let mut t = Votes::new();
        let (entry, x) = (t.entry, t.x);
        let k0 = t.m.i32(0);
        let c = t.m.cmp(entry, pred::NE, x, k0);
        let (yes, no, join) = (t.m.new_block(), t.m.new_block(), t.m.new_block());
        t.m.terminate(entry, Term::CondBr(c, yes, no));
        let a = t.vote(yes, c);
        let on_yes = t.keep(yes, a);
        t.m.terminate(yes, Term::Br(join));
        let b = t.vote(no, c);
        let on_no = t.keep(no, b);
        t.m.terminate(no, Term::Br(join));
        // a join learns nothing: both sides reach it
        let j = t.vote(join, c);
        let on_join = t.keep(join, j);
        t.m.terminate(join, Term::Ret);

        let found = t.m.fold_exec_masks();
        assert_eq!(found.votes, 2);
        let (yes_k, no_k) = (t.m.bool(true), t.m.bool(false));
        assert_eq!(t.kept(on_yes), yes_k);
        assert_eq!(t.kept(on_no), no_k);
        assert_eq!(t.kept(on_join), j, "a vote at a join keeps its own answer");
    }

    #[test]
    fn a_wave_skip_answers_the_same_vote_inside_it_and_a_block_votes_once() {
        let mut t = Votes::new();
        let (entry, x) = (t.entry, t.x);
        let k0 = t.m.i32(0);
        let p = t.m.cmp(entry, pred::NE, x, k0);
        let skip = t.vote(entry, p);
        let again = t.vote(entry, p);
        let in_entry = t.keep(entry, again);
        let (arm, join) = (t.m.new_block(), t.m.new_block());
        t.m.terminate(entry, Term::CondBr(skip, arm, join));
        let inner = t.vote(arm, p);
        let in_arm = t.keep(arm, inner);
        t.m.terminate(arm, Term::Br(join));
        t.m.terminate(join, Term::Ret);

        let found = t.m.fold_exec_masks();
        assert_eq!(found.votes, 2);
        assert_eq!(t.kept(in_entry), skip, "the second vote in a block reads the first");
        let yes_k = t.m.bool(true);
        assert_eq!(t.kept(in_arm), yes_k, "the wave that took the skip voted yes");
    }

    #[test]
    fn a_vote_made_before_a_divergent_branch_does_not_answer_past_it() {
        // v = waveAnyTrue(p) in entry, the lanes split on d, and those in `mid` branch on
        // v. Every lane with p set may have gone straight to `out`, so waveAnyTrue(p) in
        // `yes` can be false although v was true: it has to stay a vote.
        let mut t = Votes::new();
        let (entry, x) = (t.entry, t.x);
        let (k0, k1) = (t.m.i32(0), t.m.i32(1));
        let p = t.m.cmp(entry, pred::NE, x, k0);
        let v = t.vote(entry, p);
        let d = t.m.cmp(entry, pred::NE, x, k1);
        let (mid, yes, out) = (t.m.new_block(), t.m.new_block(), t.m.new_block());
        t.m.terminate(entry, Term::CondBr(d, mid, out));
        t.m.terminate(mid, Term::CondBr(v, yes, out));
        let again = t.vote(yes, p);
        let in_yes = t.keep(yes, again);
        t.m.terminate(yes, Term::Br(out));
        t.m.terminate(out, Term::Ret);

        let found = t.m.fold_exec_masks();
        assert_eq!(found.votes, 0);
        assert_eq!(t.kept(in_yes), again, "a vote from before the split is not repeated");
    }

    #[test]
    fn a_select_nested_on_its_own_condition_takes_the_inner_arm_only_when_alone() {
        let mut t = Votes::new();
        let (entry, x) = (t.entry, t.x);
        let (k0, k1, k2) = (t.m.i32(0), t.m.i32(1), t.m.i32(2));
        let c = t.m.cmp(entry, pred::NE, x, k0);
        // select(c, select(c, x, k1), k2) -> select(c, x, k2)
        let inner = t.m.select(entry, c, x, k1);
        let outer = t.m.select(entry, c, inner, k2);
        // the mirror image, with an inner select read twice: left as it is
        let shared = t.m.select(entry, c, k1, x);
        let mirror = t.m.select(entry, c, k2, shared);
        let twice = t.m.bin(entry, Bin::Add, mirror, shared);
        let sum = t.m.bin(entry, Bin::Add, outer, twice);
        let is_zero = t.m.cmp(entry, pred::EQ, sum, k0);
        t.keep(entry, is_zero);
        t.m.terminate(entry, Term::Ret);

        let found = t.m.fold_exec_masks();
        assert_eq!(found, super::ExecFolds { votes: 0, selects: 1 });
        let op = |v: V| {
            let V::Inst(i) = v else { unreachable!() };
            t.m.insts[i as usize].op.clone()
        };
        assert!(matches!(op(outer), Op::Select(cc, a, b) if cc == c && a == x && b == k2));
        assert!(matches!(op(mirror), Op::Select(cc, a, b) if cc == c && a == k2 && b == shared));
    }

    #[test]
    fn the_census_counts_what_the_fold_would_change_and_changes_nothing() {
        let mut t = Votes::new();
        let (entry, x) = (t.entry, t.x);
        let k0 = t.m.i32(0);
        let c = t.m.cmp(entry, pred::NE, x, k0);
        let (yes, join) = (t.m.new_block(), t.m.new_block());
        t.m.terminate(entry, Term::CondBr(c, yes, join));
        let a = t.vote(yes, c);
        let on_yes = t.keep(yes, a);
        t.m.terminate(yes, Term::Br(join));
        t.m.terminate(join, Term::Ret);

        assert_eq!(t.m.exec_fold_candidates(), super::ExecFolds { votes: 1, selects: 0 });
        assert_eq!(t.kept(on_yes), a, "counting changes nothing");
        t.m.set_pixel_stage();
        assert_eq!(t.m.exec_fold_candidates(), super::ExecFolds::default(), "compute only");
    }

    #[test]
    fn the_exec_cleanup_switch_is_on_unless_turned_off_and_keys_the_shader_cache() {
        assert!(super::exec_cleanup_value(None), "on when unset");
        for off in ["0", "off", "false", "no", " Off ", "FALSE", "No\n"] {
            assert!(!super::exec_cleanup_value(Some(off)), "{off:?} turns it off");
        }
        for on in ["1", " On ", "true", "yes", "", "2"] {
            assert!(super::exec_cleanup_value(Some(on)), "{on:?} leaves it on");
        }
        assert!(crate::SWITCHES.contains(&"VICTORYX_EXEC_CLEANUP"));
    }

    /// A vote behind a branch on its own predicate, kept by a store: the store's operand
    /// after [`Module::exec_cleanup_after_guards`], and the vote.
    fn cleaned_vote_behind_its_branch() -> (Votes, u32, V) {
        let mut t = Votes::new();
        let (entry, x) = (t.entry, t.x);
        let k0 = t.m.i32(0);
        let c = t.m.cmp(entry, pred::NE, x, k0);
        let (yes, join) = (t.m.new_block(), t.m.new_block());
        t.m.terminate(entry, Term::CondBr(c, yes, join));
        let a = t.vote(yes, c);
        let on_yes = t.keep(yes, a);
        t.m.terminate(yes, Term::Br(join));
        t.m.terminate(join, Term::Ret);

        t.m.exec_cleanup_after_guards();
        (t, on_yes, a)
    }

    #[test]
    fn the_cleanup_leaves_the_module_alone_while_the_switch_is_off() {
        if super::exec_cleanup() {
            return; // on (the default) in this test run's environment
        }
        let (t, on_yes, a) = cleaned_vote_behind_its_branch();
        assert_eq!(t.kept(on_yes), a);
    }

    #[test]
    fn the_cleanup_folds_the_vote_while_the_switch_is_on() {
        if !super::exec_cleanup() {
            return; // turned off in this test run's environment
        }
        let (mut t, on_yes, a) = cleaned_vote_behind_its_branch();
        let yes_k = t.m.bool(true);
        assert_ne!(yes_k, a);
        assert_eq!(t.kept(on_yes), yes_k, "the branch into the block already answers the vote");
    }

    #[test]
    fn a_nested_wave_skip_on_the_same_vote_goes_straight_into_its_arm() {
        // if (waveAnyTrue(p)) { if (waveAnyTrue(p)) { keep } }: the inner branch is known
        let mut t = Votes::new();
        let (entry, x) = (t.entry, t.x);
        let k0 = t.m.i32(0);
        let p = t.m.cmp(entry, pred::NE, x, k0);
        let outer = t.vote(entry, p);
        let (arm, inner_arm, inner_join, join) =
            (t.m.new_block(), t.m.new_block(), t.m.new_block(), t.m.new_block());
        t.m.terminate(entry, Term::CondBr(outer, arm, join));
        let inner = t.vote(arm, p);
        t.m.terminate(arm, Term::CondBr(inner, inner_arm, inner_join));
        t.keep(inner_arm, p);
        t.m.terminate(inner_arm, Term::Br(inner_join));
        t.m.terminate(inner_join, Term::Br(join));
        t.m.terminate(join, Term::Ret);

        assert!(t.m.fold_exec_masks().any());
        t.m.prune();
        assert!(matches!(t.m.blocks[arm].term, Some(Term::Br(b)) if b == inner_arm));
    }

    #[test]
    fn the_census_finds_reads_of_the_readers_own_quad_and_discards_outside_a_block() {
        let mut t = Votes::new();
        let (entry, x) = (t.entry, t.x);
        let (void, i1, i32t) = (t.m.void(), t.m.int(1), t.m.int(32));
        let lane_sig = t.m.func_ty(i32t, vec![i32t]);
        t.m.ptr(lane_sig);
        let lane_fn = t.m.function("dx.op.waveGetLaneIndex", lane_sig, Some(Attr::ReadOnly), false);
        let read_sig = t.m.func_ty(i32t, vec![i32t, i32t, i32t]);
        t.m.ptr(read_sig);
        let read_fn = t.m.function("dx.op.waveReadLaneAt.i32", read_sig, Some(Attr::NoUnwind), false);
        let (op111, op117) = (t.m.i32(111), t.m.i32(117));
        let lane = t.m.call(entry, lane_fn, vec![op111]);
        let not3 = t.m.i32(!3);
        let first = t.m.bin(entry, Bin::And, lane, not3);
        let k1 = t.m.i32(1);
        let second = t.m.bin(entry, Bin::Or, first, k1);
        let m60 = t.m.i32(60);
        let wave64_quad = t.m.bin(entry, Bin::And, lane, m60);
        let k2 = t.m.i32(2);
        let third = t.m.bin(entry, Bin::Add, wave64_quad, k2);
        let k4 = t.m.i32(4);
        let next_quad = t.m.bin(entry, Bin::Add, first, k4);
        for at in [first, second, third, next_quad, x] {
            let v = t.m.call(entry, read_fn, vec![op117, x, at]);
            let z = t.m.i32(0);
            let c = t.m.cmp(entry, pred::NE, v, z);
            t.keep(entry, c);
        }
        assert_eq!(t.m.quad_lane_reads(), 3, "neither the next quad nor a thread id is the quad");

        let discard_sig = t.m.func_ty(void, vec![i32t, i1]);
        t.m.ptr(discard_sig);
        let discard = t.m.function("dx.op.discard", discard_sig, Some(Attr::NoUnwind), false);
        let (op82, yes) = (t.m.i32(82), t.m.bool(true));
        let (abort, rest) = (t.m.new_block(), t.m.new_block());
        t.m.call(abort, discard, vec![op82, yes]);
        t.m.terminate(abort, Term::Ret);
        let z = t.m.i32(0);
        let c = t.m.cmp(entry, pred::EQ, x, z);
        t.m.terminate(entry, Term::CondBr(c, abort, rest));
        t.m.terminate(rest, Term::Ret);
        assert_eq!(t.m.discards_outside(abort), 0, "the watchdog's is the only discard");
        t.m.call(rest, discard, vec![op82, c]);
        assert_eq!(t.m.discards_outside(abort), 1);
    }
}

#[cfg(test)]
mod simplify_extra_tests {
    use super::*;

    fn kit() -> (Module, usize, V, V) {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let i32t = m.int(32);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let (k93, k0, k1) = (m.i32(93), m.i32(0), m.i32(1));
        let x = m.call(b, tid, vec![k93, k0]);
        let y = m.call(b, tid, vec![k93, k1]);
        (m, b, x, y)
    }

    #[test]
    fn guard_set_caps_dedupes_and_demand_record_keeps_the_first() {
        let (m, _, x, y) = kit();
        let v = |i: u32| V::Inst(i);

        let empty = GuardSet::empty();
        assert!(empty.slice().is_empty());
        let one = GuardSet::single(x, true);
        assert_eq!(one.slice(), &[(x, true)]);
        let dup = one.with(x, true);
        assert_eq!(dup.slice(), &[(x, true)]);
        let two = dup.with(x, false);
        assert_eq!(two.slice(), &[(x, true), (x, false)]);
        let mut full = two.with(y, true).with(v(7), false);
        assert_eq!(full.slice().len(), 4);
        full.push(v(9), true);
        assert_eq!(full.len as usize, 4);
        assert_eq!(full.slice()[3], (v(9), true), "the last slot is replaced");

        let mut demands = vec![Demand::Unused; 4];
        Demand::Always.record(&mut demands, v(1));
        Demand::When(full).record(&mut demands, v(1));
        assert!(demands[1] == Demand::Always, "the first record wins");
        Demand::record(Demand::When(one), &mut demands, v(2));
        Demand::record(Demand::When(one), &mut demands, v(2));
        assert!(demands[2] == Demand::When(one), "the same demand repeats");
        Demand::When(two).record(&mut demands, v(2));
        assert!(
            demands[2] == Demand::Always,
            "another demand merges to Always"
        );
        Demand::When(one).record(&mut demands, V::Const(0));
        assert!(demands[3] == Demand::Unused, "constants are not recorded");
        let _ = m;
    }

    #[test]
    fn guard_implies_follows_and_or_xor_select_and_negated_targets() {
        let (mut m, b, x, y) = kit();
        let k0 = m.i32(0);
        let i1 = m.int(1);
        let c0 = m.int_const(i1, 0);
        let c1 = m.int_const(i1, 1);
        let p = m.cmp(b, pred::NE, x, k0);
        let q = m.cmp(b, pred::NE, y, k0);

        assert_eq!(m.guard_implies(p, true, p, 4), Some(true));
        assert_eq!(
            m.guard_implies(p, false, p, 4),
            Some(false),
            "even at depth 0"
        );
        assert_eq!(m.guard_implies(p, true, q, 0), None);
        assert_eq!(m.guard_implies(p, true, q, 4), None);

        let and_pq = m.bin(b, Bin::And, p, q);
        assert_eq!(m.guard_implies(and_pq, true, p, 4), Some(true));
        assert_eq!(m.guard_implies(and_pq, true, q, 4), Some(true));
        assert_eq!(
            m.guard_implies(and_pq, false, p, 4),
            None,
            "false does not split and"
        );
        let or_pq = m.bin(b, Bin::Or, p, q);
        assert_eq!(m.guard_implies(or_pq, false, p, 4), Some(false));
        assert_eq!(m.guard_implies(or_pq, false, q, 4), Some(false));
        assert_eq!(
            m.guard_implies(or_pq, true, p, 4),
            None,
            "true does not split or"
        );

        let not_p = m.bin(b, Bin::Xor, p, c1);
        assert_eq!(m.guard_implies(not_p, true, p, 4), Some(false));
        assert_eq!(m.guard_implies(not_p, false, p, 4), Some(true));
        assert_eq!(
            m.guard_implies(p, true, not_p, 4),
            Some(false),
            "negated target"
        );
        assert_eq!(
            m.guard_implies(p, false, not_p, 4),
            Some(true),
            "negated target"
        );
        let not_q = m.bin(b, Bin::Xor, q, c1);
        assert_eq!(m.guard_implies(p, true, not_q, 4), None);

        let sel_p_01 = m.select(b, p, c1, c0);
        assert_eq!(m.guard_implies(sel_p_01, true, p, 4), Some(true));
        assert_eq!(m.guard_implies(sel_p_01, false, p, 4), Some(false));
        let sel_p_10 = m.select(b, p, c0, c1);
        assert_eq!(m.guard_implies(sel_p_10, true, p, 4), Some(false));
        assert_eq!(m.guard_implies(sel_p_10, false, p, 4), Some(true));
    }

    #[test]
    fn guards_imply_reads_each_guard_and_splits_and_or_targets() {
        let (mut m, b, x, y) = kit();
        let k0 = m.i32(0);
        let i1 = m.int(1);
        let c1 = m.int_const(i1, 1);
        let p = m.cmp(b, pred::NE, x, k0);
        let q = m.cmp(b, pred::NE, y, k0);

        let gs_p = GuardSet::single(p, true);
        assert_eq!(m.guards_imply(&gs_p, p, 4), Some(true));
        assert_eq!(m.guards_imply(&GuardSet::empty(), p, 4), None);
        let and_pq = m.bin(b, Bin::And, p, q);
        assert_eq!(m.guards_imply(&gs_p, and_pq, 4), None, "q is not known");
        let both = gs_p.with(q, true);
        assert_eq!(m.guards_imply(&both, and_pq, 4), Some(true));
        let no_and = GuardSet::single(p, false).with(q, false);
        assert_eq!(m.guards_imply(&no_and, and_pq, 4), Some(false));
        let or_pq = m.bin(b, Bin::Or, p, q);
        assert_eq!(m.guards_imply(&gs_p, or_pq, 4), Some(true));
        assert_eq!(m.guards_imply(&both, or_pq, 4), Some(true));
        let neither = GuardSet::single(q, false);
        assert_eq!(m.guards_imply(&neither, or_pq, 4), None);
        let no_or = GuardSet::single(p, false).with(q, false);
        assert_eq!(m.guards_imply(&no_or, or_pq, 4), Some(false));
        let one_true = GuardSet::single(p, true).with(q, false);
        assert_eq!(m.guards_imply(&one_true, or_pq, 4), Some(true));

        let not_p = m.bin(b, Bin::Xor, p, c1);
        let not_p_or_q = m.bin(b, Bin::Or, not_p, q);
        let gs = GuardSet::single(q, false).with(p, true);
        assert_eq!(
            m.guards_imply(&gs, not_p_or_q, 4),
            Some(false),
            "not_p is false and q is false"
        );
    }

    #[test]
    fn collect_conjuncts_flattens_under_negation_and_respects_capacity() {
        let (mut m, b, x, y) = kit();
        let k0 = m.i32(0);
        let i1 = m.int(1);
        let c1 = m.int_const(i1, 1);
        let p = m.cmp(b, pred::NE, x, k0);
        let q = m.cmp(b, pred::NE, y, k0);

        let or_pq = m.bin(b, Bin::Or, p, q);
        let xored = m.bin(b, Bin::Xor, or_pq, c1);
        let mut out = [(V::Inst(0), false); 16];
        let mut len = 0;
        m.collect_conjuncts(xored, true, &mut out, &mut len, 4);
        assert_eq!(len, 4);
        assert_eq!(
            &out[..len],
            &[(xored, true), (or_pq, false), (p, false), (q, false)]
        );

        let and_pq = m.bin(b, Bin::And, p, q);
        let mut out2 = [(V::Inst(0), false); 16];
        let mut len2 = 0;
        m.collect_conjuncts(and_pq, true, &mut out2, &mut len2, 4);
        assert_eq!(&out2[..len2], &[(and_pq, true), (p, true), (q, true)]);
        m.collect_conjuncts(p, true, &mut out2, &mut len2, 4);
        assert_eq!(len2, 3, "a repeated conjunct is recorded once");
        m.collect_conjuncts(and_pq, true, &mut out2, &mut len2, 0);
        assert_eq!(len2, 3, "a filled table stops at its capacity");
    }

    #[test]
    fn propagates_demand_and_unary_arg_check_names_and_opcodes() {
        let (mut m, b, x, y) = kit();
        let i32t = m.int(32);
        let bsig = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(bsig);
        let bfn = m.function("dx.op.binary.i32", bsig, Some(Attr::ReadNone), false);
        let usig = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(usig);
        let ufn = m.function("dx.op.unary.f32", usig, Some(Attr::ReadNone), false);
        let other = m.function("other", usig, Some(Attr::ReadNone), false);
        let k6 = m.i32(6);
        let k29 = m.i32(29);
        let k30 = m.i32(30);
        let k5 = m.i32(5);
        let add = m.bin(b, Bin::Add, x, y);
        let cmp = m.cmp(b, pred::NE, x, y);
        let u6 = m.call(b, ufn, vec![k6, x]);
        let u29 = m.call(b, ufn, vec![k29, x]);
        let u30 = m.call(b, ufn, vec![k30, x]);
        let u5 = m.call(b, ufn, vec![k5, x]);
        let call_other = m.call(b, other, vec![k6, x]);
        let call_bin = m.call(b, bfn, vec![k6, x, y]);
        let udyn = m.call(b, ufn, vec![x, x]);
        let sel = m.select(b, cmp, x, y);

        assert!(m.propagates_demand(&m.insts[inst_i(add) as usize].op));
        assert!(m.propagates_demand(&m.insts[inst_i(cmp) as usize].op));
        assert!(!m.propagates_demand(&m.insts[inst_i(sel) as usize].op));
        assert!(m.propagates_demand(&m.insts[inst_i(u6) as usize].op));
        assert!(m.propagates_demand(&m.insts[inst_i(u29) as usize].op));
        assert!(!m.propagates_demand(&m.insts[inst_i(u30) as usize].op));
        assert!(!m.propagates_demand(&m.insts[inst_i(u5) as usize].op));
        assert!(!m.propagates_demand(&m.insts[inst_i(call_other) as usize].op));
        assert!(m.propagates_demand(&m.insts[inst_i(call_bin) as usize].op));
        assert!(!m.propagates_demand(&m.insts[inst_i(udyn) as usize].op));

        assert_eq!(m.unary_arg(u6, "dx.op.unary.f32", 6), Some(x));
        assert_eq!(m.unary_arg(u29, "dx.op.unary.f32", 29), Some(x));
        assert_eq!(m.unary_arg(u29, "dx.op.unary.f32", 6), None);
        assert_eq!(m.unary_arg(u6, "dx.op.unary.f32", 5), None);
        assert_eq!(m.unary_arg(u6, "dx.op.unary.i32", 6), None);
        assert_eq!(
            m.unary_arg(call_bin, "dx.op.binary.i32", 6),
            None,
            "three args"
        );
        assert_eq!(m.unary_arg(x, "dx.op.unary.f32", 6), None);
    }

    fn inst_i(v: V) -> u32 {
        match v {
            V::Inst(i) => i,
            _ => panic!("not an instruction"),
        }
    }

    #[test]
    fn exec_cleanup_value_reads_off_words_and_anything_else_is_on() {
        assert!(exec_cleanup_value(None));
        for off in ["0", "off", "OFF", " false ", "False", "no", "NO", "\tNo "] {
            assert!(!exec_cleanup_value(Some(off)), "{off:?}");
        }
        for on in ["1", "on", "true", "yes", "", "tru", "nope", "disable"] {
            assert!(exec_cleanup_value(Some(on)), "{on:?}");
        }
    }
}
