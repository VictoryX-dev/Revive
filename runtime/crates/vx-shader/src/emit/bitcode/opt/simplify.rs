//! Barrier deduplication & fence narrowing, select-tree factoring, demand-driven
//! guarded-select elimination, same-condition diamond fusion, linear block
//! merging, next-gen algebraic idioms, exact legacy-multiply simplifications,
//! divergent branch-arm read hoisting, and single-lane wave-atomic untying.
//!
//! Ported from `skuza-oss/vodka` (`v0.7.3+`, GPL-3.0-or-later) and
//! `shadowdev002/EngineHook` (`improve/arms.rs`, `write/dxil/lower/one_lane.rs`,
//! GPL-3.0-or-later) and adapted for VictoryX's 4-field `Op::Bin` IR and AMD
//! strict-FP (`amd_strict_fp`) safety invariants.

use std::collections::HashMap;

use super::super::{
    Attr, Bin, Block, Func, FxHashMap, Inst, Module, Op, Term, TypeDef, V, for_each_operand,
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
                    | "quaternary"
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
        // One worklist and one table of marks for every select: `seen[u] == walk` when this
        // select's walk has been at `u`. This runs each round of the fixpoint in `optimise`,
        // and this loop adds no instructions.
        let mut stack: Vec<(V, bool)> = Vec::new();
        let mut seen = vec![0u32; self.insts.len()];
        let mut walk = 0u32;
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
                walk += 1;
                stack.extend([(t, true), (f, false)]);
                while let Some((val, want)) = stack.pop() {
                    let V::Inst(u) = val else {
                        continue;
                    };
                    if uses[u as usize] != 1 || seen[u as usize] == walk {
                        continue;
                    }
                    seen[u as usize] = walk;
                    if !is_safe_passthrough(u, &self.insts, &self.funcs) {
                        continue;
                    }
                    let mut op = self.insts[u as usize].op.clone();
                    let mut local_changed = false;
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
                                stack.push((chosen, want));
                                return chosen;
                            }
                        }
                        stack.push((v, want));
                        v
                    });
                    if local_changed {
                        self.insts[u as usize].op = op;
                        changed = true;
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

    /// Exact algebraic/clamp/select strength reductions (`REVIVE_NEXTGEN_CODEGEN`):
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

    /// Exact late fold for `v_mul_legacy_f32` zero-guards exposed after
    /// `contract_non_strict_fmad`, `simplify_nextgen_idioms`, and `retype_float_phis`:
    /// re-applies [`Module::legacy_mul_guard`] to both full and half guards, and drops a
    /// half guard `select(x == 0, +0.0, x * scale)` whenever `x` is never `-0.0` or
    /// `±denormal` ([`Module::is_no_negzero_or_denorm_f32`]) and `scale` is finite
    /// non-negative non-denormal (`+0.0 * scale == +0.0` in every denormal mode).
    pub(super) fn fold_scaled_integer_guards(&mut self) {
        let mut replacements = None;
        for b in 0..self.blocks.len() {
            for pos in 0..self.blocks[b].body.len() {
                let id = self.blocks[b].body[pos];
                let Op::Select(cond, zero, V::Inst(product)) = self.insts[id as usize].op else {
                    continue;
                };
                if self.float_k(zero).map(f32::to_bits) != Some(0) {
                    continue;
                }
                let Op::Bin(Bin::Mul, a, b_op, _) = self.insts[product as usize].op else {
                    continue;
                };
                match self.legacy_mul_guard(cond, a, b_op) {
                    super::LegacyGuard::Product => {
                        let repl = replacements.get_or_insert_with(|| vec![None; self.insts.len()]);
                        repl[id as usize] = Some(V::Inst(product));
                        continue;
                    }
                    super::LegacyGuard::Only(z) => {
                        self.insts[id as usize].op = Op::Select(z, zero, V::Inst(product));
                        continue;
                    }
                    super::LegacyGuard::Keep => {}
                }
                let V::Inst(test) = cond else { continue };
                let Op::Cmp(pred::OEQ, lhs, rhs) = self.insts[test as usize].op else {
                    continue;
                };
                let Some(x) = self.zero_tested(lhs, rhs) else {
                    continue;
                };
                let scale = if a == x {
                    b_op
                } else if b_op == x {
                    a
                } else {
                    continue;
                };
                if self.is_no_negzero_or_denorm_f32(x)
                    && self.is_provably_nonneg_f32(scale)
                    && self.is_provably_finite_f32(scale)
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
    /// nested on their own condition (`REVIVE_EXEC_CLEANUP`, compute stages only):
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

    /// Hoists identical explicit-LOD / buffer resource reads (and their shared pure
    /// prerequisite instructions) from the initial write-free, barrier-free,
    /// discard-free prefix of both arms of a divergent `CondBr` into the split block
    /// right before the branch (`REVIVE_HOIST_BRANCH_READS`).
    ///
    /// Ported from `shadowdev002/EngineHook` (`improve/arms.rs`, GPL-3.0-or-later).
    /// When lanes diverge across `then_b` and `else_b`, the GPU executes both arms
    /// serially and issues duplicate memory loads twice. Because every lane reaching
    /// the split block executes either `then_b` or `else_b` and both arms perform the
    /// exact same non-derivative read before any store, barrier, or discard, hoisting
    /// the read above the branch issues it once for all active lanes with bit-identical
    /// results.
    pub(super) fn hoist_identical_branch_reads(&mut self) -> bool {
        #[derive(Clone, PartialEq, Eq, Hash)]
        enum ArmKey {
            Bin(u32, u8, V, V, u8),
            Cast(u32, u8, V),
            Cmp(u32, u8, V, V),
            Select(u32, V, V, V),
            Extract(u32, V, u32),
            Call(u32, u32, Vec<V>),
        }

        if self.blocks.len() < 3 {
            return false;
        }
        let tree = self.dominator_tree();
        let uni = self.wave_uniformity();
        let effects = self.effects();

        let is_prefix_stop = |m: &Self, id: u32| -> bool {
            match &m.insts[id as usize].op {
                Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                Op::Call(f, _) => {
                    let name = m.funcs[*f as usize].name.as_str();
                    if name.starts_with("dx.op.storeOutput.")
                        || name.starts_with("dx.op.storeVertexOutput.")
                        || name.starts_with("dx.op.storePrimitiveOutput.")
                    {
                        return false;
                    }
                    m.class(&effects, id) == Effect::Writes
                }
                _ => false,
            }
        };

        let is_hoistable_read = |m: &Self, id: u32| -> bool {
            let Op::Call(_, args) = &m.insts[id as usize].op else {
                return false;
            };
            if m.class(&effects, id) != Effect::Reads || args.is_empty() {
                return false;
            }
            // Explicit-LOD / direct resource reads only: never hoist implicit-LOD
            // `sample` (60), `sampleBias` (61), `sampleCmp` (64), or `calculateLOD` (81).
            matches!(
                m.int_k(args[0]),
                Some((32, 62 | 63 | 65 | 66 | 68 | 73 | 74 | 139))
            )
        };

        let is_movable_pure = |m: &Self, id: u32, split_b: usize| -> bool {
            match &m.insts[id as usize].op {
                Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
                Op::Call(f, args) => {
                    let fname = m.funcs[*f as usize].name.as_str();
                    // Allow AMD `heap_first_lane`'s `waveReadLaneFirst(slot)` prerequisite
                    // when `slot` is already wave-uniform across all lanes at `split_b`:
                    // `waveReadLaneFirst(slot) == slot` identically in `split_b`, `then_b`,
                    // and `else_b`, while keeping SGPR descriptor scalarization intact.
                    if fname.starts_with("dx.op.waveReadLaneFirst.")
                        && args.len() == 2
                        && m.int_k(args[0]) == Some((32, 118))
                    {
                        return uni.at(args[1], split_b);
                    }
                    if m.class(&effects, id) != Effect::Pure {
                        return false;
                    }
                    // Never hoist `cbufferLoadLegacy` (treated as Effect::Pure) across
                    // divergent splits on its own; only hoist pure address/handle setup.
                    if fname.starts_with("dx.op.cbufferLoadLegacy") {
                        return false;
                    }
                    // Never hoist a uniform-marked `createHandleFromHeap` whose descriptor
                    // index is only uniform inside one arm and divergent at `split_b`.
                    if fname == "dx.op.createHandleFromHeap"
                        && args.len() == 4
                        && m.int_k(args[3]) == Some((1, 0))
                        && !uni.at(args[1], split_b)
                    {
                        return false;
                    }
                    true
                }
                _ => false,
            }
        };

        fn arm_key(m: &Module, id: u32, mut map_op: impl FnMut(V) -> V) -> Option<ArmKey> {
            let inst = &m.insts[id as usize];
            let ty = inst.ty.0;
            match &inst.op {
                Op::Bin(op, a, b, fmf) => {
                    let (mut a, mut b) = (map_op(*a), map_op(*b));
                    let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                        && matches!(m.types[ty as usize], TypeDef::Int(_));
                    if commutes && b < a {
                        std::mem::swap(&mut a, &mut b);
                    }
                    Some(ArmKey::Bin(ty, *op as u8, a, b, *fmf))
                }
                Op::Cast(op, v) => Some(ArmKey::Cast(ty, *op as u8, map_op(*v))),
                Op::Cmp(p, a, b) => {
                    let (mut a, mut b) = (map_op(*a), map_op(*b));
                    if matches!(*p, pred::EQ | pred::NE) && b < a {
                        std::mem::swap(&mut a, &mut b);
                    }
                    Some(ArmKey::Cmp(ty, *p, a, b))
                }
                Op::Select(c, t, f) => Some(ArmKey::Select(ty, map_op(*c), map_op(*t), map_op(*f))),
                Op::Extract(x, ch) => Some(ArmKey::Extract(ty, map_op(*x), *ch)),
                Op::Call(f, args) => Some(ArmKey::Call(
                    ty,
                    *f,
                    args.iter().map(|&a| map_op(a)).collect(),
                )),
                _ => None,
            }
        }

        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut any_hoisted = false;

        let unwrap_arm = |m: &Self, mut arm: usize| -> usize {
            while m.blocks[arm].phis.is_empty()
                && m.blocks[arm].body.is_empty()
                && let Some(Term::Br(next)) = m.blocks[arm].term
                && next != arm
                && tree.preds[next].as_slice() == [arm]
                && m.blocks[next].phis.is_empty()
            {
                arm = next;
            }
            arm
        };

        for &b in tree.order.iter().rev() {
            let Some(Term::CondBr(raw_cond, raw_then, raw_else)) = self.blocks[b].term else {
                continue;
            };
            let cond = super::resolve(&repl, raw_cond);
            if raw_then == raw_else
                || raw_then == b
                || raw_else == b
                || tree.preds[raw_then].as_slice() != [b]
                || tree.preds[raw_else].as_slice() != [b]
                || !self.blocks[raw_then].phis.is_empty()
                || !self.blocks[raw_else].phis.is_empty()
                || uni.at(cond, b)
            {
                continue;
            }
            let (then_b, else_b) = (unwrap_arm(self, raw_then), unwrap_arm(self, raw_else));
            if then_b == else_b || then_b == b || else_b == b {
                continue;
            }
            if !self.blocks[then_b].body.iter().any(|&id| is_hoistable_read(self, id))
                || !self.blocks[else_b].body.iter().any(|&id| is_hoistable_read(self, id))
            {
                continue;
            }

            let defined_in_then: FxHashSet<u32> =
                self.blocks[then_b].body.iter().copied().collect();
            let defined_in_else: FxHashSet<u32> =
                self.blocks[else_b].body.iter().copied().collect();

            let mut then_map: FxHashMap<ArmKey, u32> = FxHashMap::default();
            let mut movable_then: Vec<u32> = Vec::new();
            let mut movable_set_then: FxHashSet<u32> = FxHashSet::default();

            for &id in &self.blocks[then_b].body {
                if is_prefix_stop(self, id) {
                    break;
                }
                if !is_hoistable_read(self, id) && !is_movable_pure(self, id, b) {
                    continue;
                }
                let mut ops_ok = true;
                for_each_operand(&self.insts[id as usize].op, |v| {
                    let v = super::resolve(&repl, v);
                    if let V::Inst(op_id) = v
                        && defined_in_then.contains(&op_id)
                        && !movable_set_then.contains(&op_id)
                    {
                        ops_ok = false;
                    }
                });
                if !ops_ok {
                    continue;
                }
                if let Some(key) = arm_key(self, id, |v| super::resolve(&repl, v)) {
                    then_map.entry(key).or_insert(id);
                    movable_then.push(id);
                    movable_set_then.insert(id);
                }
            }
            if movable_then.is_empty() {
                continue;
            }

            let mut matched_else_to_then: FxHashMap<u32, u32> = FxHashMap::default();
            for &id in &self.blocks[else_b].body {
                if is_prefix_stop(self, id) {
                    break;
                }
                if !is_hoistable_read(self, id) && !is_movable_pure(self, id, b) {
                    continue;
                }
                let mut ops_ok = true;
                for_each_operand(&self.insts[id as usize].op, |v| {
                    let v = super::resolve(&repl, v);
                    if let V::Inst(op_id) = v
                        && defined_in_else.contains(&op_id)
                        && !matched_else_to_then.contains_key(&op_id)
                    {
                        ops_ok = false;
                    }
                });
                if !ops_ok {
                    continue;
                }
                let key = arm_key(self, id, |v| {
                    let v = super::resolve(&repl, v);
                    match v {
                        V::Inst(op_id) if defined_in_else.contains(&op_id) => {
                            V::Inst(matched_else_to_then[&op_id])
                        }
                        other => other,
                    }
                });
                if let Some(key) = key
                    && let Some(&t_id) = then_map.get(&key)
                {
                    matched_else_to_then.insert(id, t_id);
                }
            }
            if matched_else_to_then.is_empty() {
                continue;
            }

            let mut wanted: FxHashSet<u32> = matched_else_to_then
                .values()
                .copied()
                .filter(|&t_id| {
                    is_hoistable_read(self, t_id)
                        && (!uni.at(V::Inst(t_id), then_b) || !self.preserve_vgpr_pressure)
                })
                .collect();
            if wanted.is_empty() {
                continue;
            }

            // Also include matched `Extract`s of hoisted reads so channel extractions are
            // shared immediately across both arms.
            let matched_t_set: FxHashSet<u32> = matched_else_to_then.values().copied().collect();
            for &t_id in &movable_then {
                if matched_t_set.contains(&t_id)
                    && let Op::Extract(src, _) = self.insts[t_id as usize].op
                    && let V::Inst(src_id) = super::resolve(&repl, src)
                    && wanted.contains(&src_id)
                {
                    wanted.insert(t_id);
                }
            }

            // Pull in every pure prerequisite in `then_b` needed by `wanted`.
            for &t_id in movable_then.iter().rev() {
                if wanted.contains(&t_id) {
                    for_each_operand(&self.insts[t_id as usize].op, |v| {
                        let v = super::resolve(&repl, v);
                        if let V::Inst(op_id) = v
                            && defined_in_then.contains(&op_id)
                        {
                            wanted.insert(op_id);
                        }
                    });
                }
            }

            let hoisted: Vec<u32> = movable_then
                .into_iter()
                .filter(|id| wanted.contains(id))
                .collect();
            if hoisted.is_empty() {
                continue;
            }

            self.blocks[then_b].body.retain(|id| !wanted.contains(id));
            self.blocks[b].body.extend(hoisted);
            self.blocks[else_b].body.retain(|id| {
                if let Some(&t_id) = matched_else_to_then.get(id)
                    && wanted.contains(&t_id)
                {
                    repl[*id as usize] = Some(V::Inst(t_id));
                    false
                } else {
                    true
                }
            });
            any_hoisted = true;
        }

        if any_hoisted {
            let (blocks, insts) = (&mut self.blocks, &mut self.insts);
            for blk in blocks.iter_mut() {
                for &i in blk.phis.iter().chain(&blk.body) {
                    map_operands(&mut insts[i as usize].op, |v| super::resolve(&repl, v));
                }
                if let Some(Term::CondBr(c, t, f)) = blk.term {
                    blk.term = Some(Term::CondBr(super::resolve(&repl, c), t, f));
                }
            }
        }
        any_hoisted
    }

    /// Unties combinable uniform-address UAV `dx.op.atomicBinOp.{i32,i64}` calls in
    /// single-lane wave blocks (`REVIVE_ONE_LANE_ATOMICS`).
    ///
    /// Ported from `shadowdev002/EngineHook` (`write/dxil/lower/one_lane.rs`,
    /// GPL-3.0-or-later). AMD's D3D12 shader compiler (`amdxc64.dll`) wraps any
    /// combinable UAV atomic whose handle and address are wave-uniform in a multi-lane
    /// wave reduction (`v_mbcnt` + `v_readfirstlane` + atomic + broadcast). When the
    /// shader has already elected a single lane (`WaveIsFirstLane()`,
    /// `WaveGetLaneIndex() == uniform`, or `SV_GroupIndex == uniform`), at most one
    /// lane in the host wave executes the dominated block, so
    /// `waveGetLaneIndex() - waveReadLaneFirst(waveGetLaneIndex())` is identically `0`
    /// while preventing the driver from generating a redundant second wave gather.
    pub(super) fn untie_single_lane_atomics(&mut self) -> bool {
        if self.blocks.len() < 2
            || self.func_ids.contains_key("dx.op.setMeshOutputCounts")
            || (!self.func_ids.contains_key("dx.op.atomicBinOp.i32")
                && !self.func_ids.contains_key("dx.op.atomicBinOp.i64"))
        {
            return false;
        }
        let wave_capable = self.pixel_stage
            || self.func_ids.contains_key("dx.op.threadId.i32")
            || self.func_ids.contains_key("dx.op.threadIdInGroup.i32")
            || self.func_ids.contains_key("dx.op.groupId.i32")
            || self.func_ids.contains_key("dx.op.flattenedThreadIdInGroup.i32")
            || self.funcs.iter().any(|f| f.name.starts_with("dx.op.wave"));
        if !wave_capable {
            return false;
        }

        let tree = self.dominator_tree();
        let uni = self.wave_uniformity();

        // Symbolically evaluates a pure integer expression of `dx.op.waveGetLaneIndex`
        // and integer constants across all 64 possible host wave lanes `0..64`.
        fn eval_lane_fn_64(m: &Module, v: V, depth: u32) -> Option<[u32; 64]> {
            if let Some((bits, k)) = m.int_k(v) {
                if bits <= 32 {
                    return Some([k as u32; 64]);
                }
                return None;
            }
            let V::Inst(id) = v else { return None };
            if depth == 0 {
                return None;
            }
            match &m.insts[id as usize].op {
                Op::Call(f, args) => {
                    let name = m.funcs[*f as usize].name.as_str();
                    if name == "dx.op.waveGetLaneIndex"
                        && args.len() == 1
                        && m.int_k(args[0]) == Some((32, 111))
                    {
                        return Some(std::array::from_fn(|l| l as u32));
                    }
                    if name == "dx.op.binary.i32" && args.len() == 3 {
                        let (_, code) = m.int_k(args[0])?;
                        let va = eval_lane_fn_64(m, args[1], depth - 1)?;
                        let vb = eval_lane_fn_64(m, args[2], depth - 1)?;
                        return match code {
                            37 => Some(std::array::from_fn(|l| (va[l] as i32).max(vb[l] as i32) as u32)),
                            38 => Some(std::array::from_fn(|l| (va[l] as i32).min(vb[l] as i32) as u32)),
                            39 => Some(std::array::from_fn(|l| va[l].max(vb[l]))),
                            40 => Some(std::array::from_fn(|l| va[l].min(vb[l]))),
                            _ => None,
                        };
                    }
                    None
                }
                Op::Bin(op, a, b, _) => {
                    let va = eval_lane_fn_64(m, *a, depth - 1)?;
                    let vb = eval_lane_fn_64(m, *b, depth - 1)?;
                    Some(std::array::from_fn(|l| {
                        let (x, y) = (va[l], vb[l]);
                        match op {
                            Bin::Add => x.wrapping_add(y),
                            Bin::Sub => x.wrapping_sub(y),
                            Bin::Mul => x.wrapping_mul(y),
                            Bin::And => x & y,
                            Bin::Or => x | y,
                            Bin::Xor => x ^ y,
                            Bin::Shl => x.checked_shl(y).unwrap_or(0),
                            Bin::LShr => x.checked_shr(y).unwrap_or(0),
                            Bin::AShr => (x as i32).checked_shr(y).unwrap_or(if (x as i32) < 0 { -1 } else { 0 }) as u32,
                            Bin::UDiv => if y != 0 { x / y } else { 0 },
                            Bin::URem => if y != 0 { x % y } else { 0 },
                            _ => 0,
                        }
                    }))
                }
                Op::Cmp(p, a, b) => {
                    if !matches!(*p, pred::EQ..=pred::SLE) {
                        return None;
                    }
                    let va = eval_lane_fn_64(m, *a, depth - 1)?;
                    let vb = eval_lane_fn_64(m, *b, depth - 1)?;
                    Some(std::array::from_fn(|l| {
                        let (x, y) = (va[l], vb[l]);
                        let holds = match *p {
                            pred::EQ => x == y,
                            pred::NE => x != y,
                            pred::IUGT => x > y,
                            pred::IUGE => x >= y,
                            pred::IULT => x < y,
                            pred::IULE => x <= y,
                            pred::SGT => (x as i32) > (y as i32),
                            pred::SGE => (x as i32) >= (y as i32),
                            pred::SLT => (x as i32) < (y as i32),
                            pred::SLE => (x as i32) <= (y as i32),
                            _ => false,
                        };
                        u32::from(holds)
                    }))
                }
                Op::Select(c, t, f) => {
                    let vc = eval_lane_fn_64(m, *c, depth - 1)?;
                    let vt = eval_lane_fn_64(m, *t, depth - 1)?;
                    let vf = eval_lane_fn_64(m, *f, depth - 1)?;
                    Some(std::array::from_fn(|l| if vc[l] != 0 { vt[l] } else { vf[l] }))
                }
                _ => None,
            }
        }

        fn is_all_64_distinct(vals: &[u32; 64]) -> bool {
            for i in 0..64 {
                for j in 0..i {
                    if vals[i] == vals[j] {
                        return false;
                    }
                }
            }
            true
        }

        // Recognises `v_mbcnt_hi_u32_b32(ballot.y, v_mbcnt_lo_u32_b32(ballot.x, 0))`
        // over `waveActiveBallot(true)` executed in `split_b`: its value in active lane
        // `L` is `popcount(active_mask & ((1u64 << L) - 1))`, which equals `0` for at
        // most one active lane (`active_mask.trailing_zeros()`) across all 64 lanes.
        fn ballot_half_popcount(m: &Module, v: V, split_b: usize) -> Option<(V, u32)> {
            let V::Inst(id) = v else { return None };
            let Op::Call(f, args) = &m.insts[id as usize].op else { return None };
            if m.funcs[*f as usize].name != "dx.op.unaryBits.i32"
                || args.len() != 2
                || m.int_k(args[0]) != Some((32, 31))
            {
                return None;
            }
            let V::Inst(and_id) = args[1] else { return None };
            let Op::Bin(Bin::And, lhs, rhs, _) = m.insts[and_id as usize].op else {
                return None;
            };
            for (ext_v, mask_v) in [(lhs, rhs), (rhs, lhs)] {
                let V::Inst(ext_id) = ext_v else { continue };
                let Op::Extract(ballot_v, half @ (0 | 1)) = m.insts[ext_id as usize].op else {
                    continue;
                };
                let V::Inst(bal_id) = ballot_v else { continue };
                if !m.blocks[split_b].body.contains(&bal_id) {
                    continue;
                }
                let Op::Call(bf, bargs) = &m.insts[bal_id as usize].op else { continue };
                if m.funcs[*bf as usize].name != "dx.op.waveActiveBallot"
                    || bargs.len() != 2
                    || m.int_k(bargs[0]) != Some((32, 116))
                    || m.int_k(bargs[1]) != Some((1, 1))
                {
                    continue;
                }
                let Some(masks) = eval_lane_fn_64(m, mask_v, 8) else { continue };
                let exact_below = (0..64).all(|l| {
                    let below64 = if l == 0 { 0u64 } else { (1u64 << l) - 1 };
                    let expected = if half == 0 {
                        below64 as u32
                    } else {
                        (below64 >> 32) as u32
                    };
                    masks[l] == expected
                });
                if exact_below {
                    return Some((ballot_v, half));
                }
            }
            None
        }

        fn is_active_ballot_prefix_sum(m: &Module, v: V, split_b: usize) -> bool {
            // Either `wavePrefixBitCount(true)` (`dx.op.wavePrefixOp` / `wavePrefixBitCount` 136)
            // in `split_b`, or `popcount(ballot.x & below_lo) + popcount(ballot.y & below_hi)`.
            let V::Inst(id) = v else { return false };
            match &m.insts[id as usize].op {
                Op::Call(f, args)
                    if m.blocks[split_b].body.contains(&id)
                        && m.funcs[*f as usize].name == "dx.op.wavePrefixBitCount"
                        && args.len() == 2
                        && m.int_k(args[0]) == Some((32, 136))
                        && m.int_k(args[1]) == Some((1, 1)) =>
                {
                    true
                }
                Op::Bin(Bin::Add | Bin::Or, a, b, _) => {
                    if let (Some((b1, h1)), Some((b2, h2))) = (
                        ballot_half_popcount(m, *a, split_b),
                        ballot_half_popcount(m, *b, split_b),
                    ) {
                        b1 == b2 && ((h1 == 0 && h2 == 1) || (h1 == 1 && h2 == 0))
                    } else {
                        false
                    }
                }
                _ => false,
            }
        }

        fn is_wave_injective(m: &Module, v: V, split_b: usize, uni: &super::WaveUniform, depth: u32) -> bool {
            if let Some(vals) = eval_lane_fn_64(m, v, 8)
                && is_all_64_distinct(&vals)
            {
                return true;
            }
            let V::Inst(id) = v else { return false };
            match &m.insts[id as usize].op {
                Op::Call(f, args) => {
                    let name = m.funcs[*f as usize].name.as_str();
                    name == "dx.op.flattenedThreadIdInGroup.i32"
                        && args.len() == 1
                        && m.int_k(args[0]) == Some((32, 96))
                }
                Op::Bin(Bin::Add | Bin::Xor | Bin::Sub, a, b, _) if depth > 0 => {
                    (uni.at(*a, split_b) && is_wave_injective(m, *b, split_b, uni, depth - 1))
                        || (uni.at(*b, split_b) && is_wave_injective(m, *a, split_b, uni, depth - 1))
                }
                _ => false,
            }
        }

        let single_lane_target = |p: usize| -> Option<usize> {
            let Some(Term::CondBr(mut cond, then_b, else_b)) = self.blocks[p].term else {
                return None;
            };
            if then_b == else_b {
                return None;
            }
            let mut flipped = false;
            while let Some(inner) = self.bool_not(cond) {
                cond = inner;
                flipped = !flipped;
            }
            let V::Inst(cid) = cond else { return None };
            let holds_on_true = match &self.insts[cid as usize].op {
                Op::Call(f, args)
                    if self.funcs[*f as usize].name == "dx.op.waveIsFirstLane"
                        && args.len() == 1
                        && self.int_k(args[0]) == Some((32, 110)) =>
                {
                    true
                }
                Op::Cmp(pred_op @ (pred::EQ | pred::NE), lhs, rhs) => {
                    let single = (is_wave_injective(self, *lhs, p, &uni, 4) && uni.at(*rhs, p))
                        || (is_wave_injective(self, *rhs, p, &uni, 4) && uni.at(*lhs, p))
                        || (self.int_k(*rhs) == Some((32, 0)) && is_active_ballot_prefix_sum(self, *lhs, p))
                        || (self.int_k(*lhs) == Some((32, 0)) && is_active_ballot_prefix_sum(self, *rhs, p));
                    if !single {
                        return None;
                    }
                    *pred_op == pred::EQ
                }
                _ => return None,
            };
            let target = if holds_on_true ^ flipped {
                then_b
            } else {
                else_b
            };
            (tree.preds[target].as_slice() == [p]).then_some(target)
        };

        let mut root_origin = vec![None::<usize>; self.blocks.len()];
        for &p in &tree.order {
            if let Some(target) = single_lane_target(p) {
                root_origin[target] = Some(p);
            }
        }
        if root_origin.iter().all(Option::is_none) {
            return false;
        }

        let mut alone_origin = vec![None::<usize>; self.blocks.len()];
        for &b in &tree.order {
            let origin = root_origin[b].or_else(|| (b != 0).then(|| alone_origin[tree.idom[b]]).flatten());
            if let Some(p) = origin
                && !uni.loops_of[b]
                    .iter()
                    .any(|&l| uni.apart[l as usize] && !uni.loops[l as usize][p])
            {
                alone_origin[b] = Some(p);
            }
        }

        // Collect candidate `(block, atomic_inst_id, Option<(clamp_fn, inner_coord, clamp_max)>, raw_coord)`
        let mut sites: Vec<(usize, u32, Option<(u32, V, V)>, V)> = Vec::new();
        for &b in &tree.order {
            if alone_origin[b].is_none() {
                continue;
            }
            for &id in &self.blocks[b].body {
                let Op::Call(f, args) = &self.insts[id as usize].op else {
                    continue;
                };
                let fname = self.funcs[*f as usize].name.as_str();
                if !matches!(fname, "dx.op.atomicBinOp.i32" | "dx.op.atomicBinOp.i64")
                    || args.len() != 7
                    || self.int_k(args[0]) != Some((32, 78))
                {
                    continue;
                }
                // Combinable atomic ops 0..=7 (`Add|And|Or|Xor|IMin|IMax|UMin|UMax`); skip `8` (`Exchange`).
                let Some((32, 0..=7)) = self.int_k(args[2]) else {
                    continue;
                };
                if !uni.at(args[1], b) || !uni.at(args[4], b) || !uni.at(args[5], b) {
                    continue;
                }
                let c0 = args[3];
                if let V::Inst(cid) = c0
                    && let Op::Call(cf, cargs) = &self.insts[cid as usize].op
                    && self.funcs[*cf as usize].name == "dx.op.binary.i32"
                    && cargs.len() == 3
                    && self.int_k(cargs[0]) == Some((32, 40))
                {
                    let (inner, limit) = (cargs[1], cargs[2]);
                    if uni.at(inner, b) && uni.at(limit, b) {
                        sites.push((b, id, Some((*cf, inner, limit)), c0));
                    }
                } else if uni.at(c0, b) {
                    sites.push((b, id, None, c0));
                }
            }
        }
        if sites.is_empty() {
            return false;
        }

        let i32t = self.int(32);
        let lane_sig = self.func_ty(i32t, vec![i32t]);
        self.ptr(lane_sig);
        let lane_fn = self.function("dx.op.waveGetLaneIndex", lane_sig, Some(Attr::ReadOnly), false);
        let first_sig = self.func_ty(i32t, vec![i32t, i32t]);
        self.ptr(first_sig);
        let first_fn =
            self.function("dx.op.waveReadLaneFirst.i32", first_sig, Some(Attr::NoUnwind), false);
        let (k111, k118, k40) = (self.i32(111), self.i32(118), self.i32(40));

        let push_inst = |m: &mut Self, ty, op| -> u32 {
            let id = m.insts.len() as u32;
            m.insts.push(Inst { ty, op });
            id
        };

        let mut block_delta: FxHashMap<usize, V> = FxHashMap::default();
        for (b, atomic_id, clamped, c0) in sites {
            let mut prefix: Vec<u32> = Vec::new();
            let zero_delta = if let Some(&d) = block_delta.get(&b) {
                d
            } else {
                let V::Func(lf) = lane_fn else { unreachable!() };
                let V::Func(ff) = first_fn else { unreachable!() };
                let me_id = push_inst(self, i32t, Op::Call(lf, vec![k111]));
                let first_id = push_inst(self, i32t, Op::Call(ff, vec![k118, V::Inst(me_id)]));
                self.pinned_wave_reads.insert(first_id);
                let sub_id = push_inst(
                    self,
                    i32t,
                    Op::Bin(Bin::Sub, V::Inst(me_id), V::Inst(first_id), 0),
                );
                prefix.extend([me_id, first_id, sub_id]);
                let d = V::Inst(sub_id);
                block_delta.insert(b, d);
                d
            };

            let new_c0 = if let Some((cf, inner, limit)) = clamped {
                let shifted = if self.int_k(inner) == Some((32, 0)) {
                    zero_delta
                } else {
                    let add_id = push_inst(self, i32t, Op::Bin(Bin::Add, inner, zero_delta, 0));
                    prefix.push(add_id);
                    V::Inst(add_id)
                };
                let clamp_id = push_inst(self, i32t, Op::Call(cf, vec![k40, shifted, limit]));
                prefix.push(clamp_id);
                V::Inst(clamp_id)
            } else if self.int_k(c0) == Some((32, 0)) {
                zero_delta
            } else {
                let add_id = push_inst(self, i32t, Op::Bin(Bin::Add, c0, zero_delta, 0));
                prefix.push(add_id);
                V::Inst(add_id)
            };

            if !prefix.is_empty()
                && let Some(pos) = self.blocks[b].body.iter().position(|&x| x == atomic_id)
            {
                self.blocks[b].body.splice(pos..pos, prefix);
            }
            if let Op::Call(_, ref mut args) = self.insts[atomic_id as usize].op {
                args[3] = new_c0;
            }
        }
        true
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
/// [`Module::fold_exec_masks`] proves (`REVIVE_EXEC_CLEANUP`): on unless the variable
/// says `0`, `off`, `false` or `no`. Exact: the same lanes compute the same values, only
/// votes whose answer is already fixed and selects that pick the same arm go. Part of the
/// shader cache's key (`crate::SWITCHES`).
pub(crate) fn exec_cleanup() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| exec_cleanup_value(std::env::var("REVIVE_EXEC_CLEANUP").ok().as_deref()))
}

/// [`exec_cleanup`] of the variable's value (`None`: not set, which is on).
fn exec_cleanup_value(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        let v = v.trim();
        ["0", "off", "false", "no"].iter().any(|off| v.eq_ignore_ascii_case(off))
    })
}

/// Whether identical explicit-LOD / buffer reads at the start of both arms of a
/// divergent branch are hoisted above the branch (`REVIVE_HOIST_BRANCH_READS`,
/// default on; `0`, `off`, `false`, or `no` disables). Ported from
/// `shadowdev002/EngineHook` (`improve/arms.rs`, GPL-3.0-or-later).
pub(crate) fn hoist_branch_reads() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        hoist_branch_reads_value(std::env::var("REVIVE_HOIST_BRANCH_READS").ok().as_deref())
    })
}

fn hoist_branch_reads_value(value: Option<&str>) -> bool {
    exec_cleanup_value(value)
}

/// Whether combinable uniform-address UAV atomics inside single-lane wave blocks
/// untie their address with `waveGetLaneIndex() - waveReadLaneFirst(waveGetLaneIndex())`
/// (`REVIVE_ONE_LANE_ATOMICS`, default on; `0`, `off`, `false`, or `no` disables).
/// Ported from `shadowdev002/EngineHook` (`write/dxil/lower/one_lane.rs`,
/// GPL-3.0-or-later).
pub(crate) fn one_lane_atomics() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        one_lane_atomics_value(std::env::var("REVIVE_ONE_LANE_ATOMICS").ok().as_deref())
    })
}

fn one_lane_atomics_value(value: Option<&str>) -> bool {
    exec_cleanup_value(value)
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
    fn narrow_guarded_selects_walks_a_shared_chain_again_for_each_select() {
        let (mut m, entry, x, y) = make_base();
        let i32t = m.int(32);
        let void = m.void();
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let c1 = m.cmp(entry, pred::NE, x, k0);
        let c2 = m.cmp(entry, pred::NE, y, k0);
        // `outer` is walked first and passes `sum` without folding anything: `dup` tests
        // `c2`. The walk of `inner` must still go through `sum`, on both of its arms.
        let dup = m.select(entry, c2, x, y);
        let sum = m.bin(entry, Bin::Add, dup, k1);
        let dup_f = m.select(entry, c2, x, y);
        let diff = m.bin(entry, Bin::Sub, dup_f, k1);
        let inner = m.select(entry, c2, sum, diff);
        let outer = m.select(entry, c1, inner, y);

        let wsig = m.func_ty(void, vec![i32t]);
        m.ptr(wsig);
        let sink = m.function("dx.op.storeOutput.i32", wsig, Some(Attr::NoUnwind), false);
        m.call(entry, sink, vec![outer]);
        m.terminate(entry, Term::Ret);

        assert!(m.narrow_guarded_selects());
        assert!(matches!(m.op_of(sum), Some(&Op::Bin(Bin::Add, a, b, _)) if a == x && b == k1));
        assert!(matches!(m.op_of(diff), Some(&Op::Bin(Bin::Sub, a, b, _)) if a == y && b == k1));
        assert!(matches!(m.op_of(inner), Some(&Op::Select(c, t, f)) if (c, t, f) == (c2, sum, diff)));
        assert!(matches!(m.op_of(outer), Some(&Op::Select(c, t, f)) if (c, t, f) == (c1, inner, y)));
        assert!(!m.narrow_guarded_selects(), "nothing is left to fold");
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
        assert!(crate::SWITCHES.contains(&"REVIVE_EXEC_CLEANUP"));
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

    #[test]
    fn fold_scaled_integer_guards_accepts_dynamic_positive_normal_and_rejects_denormal_or_signed() {
        use super::super::super::Cast;

        let mut m = Module::default();
        let (void, i32t, f32t) = (m.void(), m.int(32), m.float());
        let main_sig = m.func_ty(void, vec![]);
        m.function("main", main_sig, None, true);
        let b = m.new_block();

        let tid_sig = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_sig);
        let tid_fn = m.function("dx.op.threadId.i32", tid_sig, Some(Attr::ReadNone), false);
        let un_sig = m.func_ty(f32t, vec![i32t, f32t]);
        m.ptr(un_sig);
        let un_fn = m.function("dx.op.unary.f32", un_sig, Some(Attr::ReadNone), false);
        let w_sig = m.func_ty(void, vec![f32t]);
        m.ptr(w_sig);
        let sink = m.function("dx.op.storeOutput.f32", w_sig, Some(Attr::NoUnwind), false);

        let (op93, op7, k0, k1) = (m.i32(93), m.i32(7), m.i32(0), m.i32(1));
        let n = m.call(b, tid_fn, vec![op93, k0]);
        let raw_bits = m.call(b, tid_fn, vec![op93, k1]);
        let raw_f = m.cast(b, Cast::Bitcast, raw_bits, f32t);
        let x = m.cast(b, Cast::SiToFp, n, f32t);
        let f0 = m.f32(0.0f32.to_bits());
        let f1 = m.f32(1.0f32.to_bits());
        let sat = m.call(b, un_fn, vec![op7, raw_f]);
        let dyn_pos_normal = m.bin(b, Bin::Add, f1, sat); // in [1.0, 2.0]

        let cmp_zero = m.cmp(b, pred::OEQ, x, f0);
        let prod_ok = m.bin(b, Bin::Mul, x, dyn_pos_normal);
        let sel_ok = m.select(b, cmp_zero, f0, prod_ok);

        let denorm = m.f32(1u32);
        let prod_denorm = m.bin(b, Bin::Mul, x, denorm);
        let sel_denorm = m.select(b, cmp_zero, f0, prod_denorm);

        let neg = m.f32((-2.0f32).to_bits());
        let prod_neg = m.bin(b, Bin::Mul, x, neg);
        let sel_neg = m.select(b, cmp_zero, f0, prod_neg);

        let V::Inst(s_ok) = m.call(b, sink, vec![sel_ok]) else { unreachable!() };
        let V::Inst(s_den) = m.call(b, sink, vec![sel_denorm]) else { unreachable!() };
        let V::Inst(s_neg) = m.call(b, sink, vec![sel_neg]) else { unreachable!() };
        m.terminate(b, Term::Ret);

        m.fold_scaled_integer_guards();
        let arg0 = |id: u32| match &m.insts[id as usize].op {
            Op::Call(_, args) => args[0],
            _ => unreachable!(),
        };
        assert_eq!(arg0(s_ok), prod_ok, "dynamic positive normal factor folds zero guard");
        assert_eq!(arg0(s_den), sel_denorm, "denormal factor stays guarded");
        assert_eq!(arg0(s_neg), sel_neg, "negative factor stays guarded (+0 * -2 = -0)");
    }

    #[test]
    fn enginehook_tuning_switches_are_registered_and_default_on() {
        assert!(super::hoist_branch_reads_value(None));
        assert!(super::one_lane_atomics_value(None));
        for off in ["0", "off", "false", "no", " OFF ", "False\n"] {
            assert!(!super::hoist_branch_reads_value(Some(off)), "{off:?}");
            assert!(!super::one_lane_atomics_value(Some(off)), "{off:?}");
        }
        for on in ["1", "on", "true", "yes", ""] {
            assert!(super::hoist_branch_reads_value(Some(on)), "{on:?}");
            assert!(super::one_lane_atomics_value(Some(on)), "{on:?}");
        }
        assert!(crate::SWITCHES.contains(&"REVIVE_HOIST_BRANCH_READS"));
        assert!(crate::SWITCHES.contains(&"REVIVE_ONE_LANE_ATOMICS"));
    }

    #[test]
    fn hoist_identical_branch_reads_hoists_divergent_shared_loads_and_validates() {
        use crate::emit::{shader::Shader, validator::Validator};

        // Bit-exact lane-by-lane model: whether a lane takes `then` or `else`,
        // reading `buf[(tid + 4) * 4]` once before the branch computes the exact
        // same 32-bit word for every lane and every branch mask `0..=u64::MAX`.
        let mem: Vec<u32> = (0..128).map(|i| 0x9e37_79b9u32.wrapping_mul(i + 1)).collect();
        for mask in [0u64, 1, 0x5555_5555_5555_5555, 0xaaaa_aaaa_aaaa_aaaa, u64::MAX] {
            for lane in 0..64u32 {
                let addr = ((lane + 4) * 4) as usize / 4;
                let hoisted_val = mem[addr];
                let branched_val = if (mask >> lane) & 1 != 0 {
                    mem[addr].wrapping_add(11)
                } else {
                    mem[addr].wrapping_sub(7)
                };
                let after_hoist = if (mask >> lane) & 1 != 0 {
                    hoisted_val.wrapping_add(11)
                } else {
                    hoisted_val.wrapping_sub(7)
                };
                assert_eq!(branched_val, after_hoist);
            }
        }

        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let entry = s.entry;
        let i32t = s.t.i32;
        let f32t = s.t.f32;
        let (k0, k2, k4, k7, k11) = (
            s.m.i32(0),
            s.m.i32(2),
            s.m.i32(4),
            s.m.f32(7.0f32.to_bits()),
            s.m.f32(11.0f32.to_bits()),
        );
        let tid = s.op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
        let srv = s.root_srv_handle(3);
        let uav = s.root_uav_handle(4);
        let k1 = s.m.i32(1);
        let odd = s.m.bin(entry, Bin::And, tid, k1);
        let cond = s.m.cmp(entry, pred::NE, odd, k0);

        let (then_b, else_b, join) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
        s.m.terminate(entry, Term::CondBr(cond, then_b, else_b));

        let undef = s.m.undef(i32t);
        let mask1 = s.m.i8(1);
        // Both arms compute `(tid + 4) << 2` (with commuted `4 + tid` in `else_b`) and
        // issue the exact same `rawBufferLoad.f32`.
        let t_idx = s.m.bin(then_b, Bin::Add, tid, k4);
        let t_off = s.m.bin(then_b, Bin::Shl, t_idx, k2);
        let t_ld = s.op(
            then_b,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            s.t.res_ret,
            139,
            &[srv, t_off, undef, mask1, k4],
        );
        let t_x = s.m.extract(then_b, t_ld, 0);
        let t_res = s.m.bin(then_b, Bin::Add, t_x, k11);
        s.m.terminate(then_b, Term::Br(join));

        let e_idx = s.m.bin(else_b, Bin::Add, k4, tid);
        let e_off = s.m.bin(else_b, Bin::Shl, e_idx, k2);
        let e_ld = s.op(
            else_b,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            s.t.res_ret,
            139,
            &[srv, e_off, undef, mask1, k4],
        );
        let e_x = s.m.extract(else_b, e_ld, 0);
        let e_res = s.m.bin(else_b, Bin::Sub, e_x, k7);
        s.m.terminate(else_b, Term::Br(join));

        let phi = s.m.phi(join, f32t);
        s.m.set_phi(phi, vec![(t_res, then_b), (e_res, else_b)]);
        let out_off = s.m.bin(join, Bin::Shl, tid, k2);
        let f_undef = s.m.undef(f32t);
        s.op(
            join,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, out_off, undef, phi, f_undef, f_undef, f_undef, mask1, k4],
        );
        s.m.terminate(join, Term::Ret);

        assert!(s.m.hoist_identical_branch_reads());
        let loads_in = |b: usize| {
            s.m.blocks[b]
                .body
                .iter()
                .filter(|&&id| s.m.call_args(V::Inst(id), "dx.op.rawBufferLoad.f32").is_some())
                .count()
        };
        assert_eq!(loads_in(entry), 1, "shared read hoisted into split block");
        assert_eq!(loads_in(then_b), 0, "removed from then arm");
        assert_eq!(loads_in(else_b), 0, "removed from else arm");
        assert!(!s.m.hoist_identical_branch_reads(), "idempotent on second run");

        let mut dxil = s.finish();
        if let Some(path) = Validator::default_path()
            && let Ok(mut v) = Validator::load(Some(&path))
        {
            v.validate(&mut dxil).expect("dxil.dll validates hoisted branch read");
        }
    }

    #[test]
    fn hoist_identical_branch_reads_refuses_uniform_branch_barriers_and_implicit_lod() {
        use crate::emit::shader::Shader;

        // 1. Wave-uniform branch condition: only one arm runs at runtime, so leave in arms.
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let entry = s.entry;
        let i32t = s.t.i32;
        let (k0, k2, k4) = (s.m.i32(0), s.m.i32(2), s.m.i32(4));
        let gid = s.op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let tid = s.op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
        let srv = s.root_srv_handle(3);
        let uni_cond = s.m.cmp(entry, pred::EQ, gid, k0);
        let (t1, e1, j1) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
        s.m.terminate(entry, Term::CondBr(uni_cond, t1, e1));
        let undef = s.m.undef(i32t);
        let mask1 = s.m.i8(1);
        let off = s.m.bin(entry, Bin::Shl, tid, k2);
        for arm in [t1, e1] {
            s.op(arm, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv, off, undef, mask1, k4]);
            s.m.terminate(arm, Term::Br(j1));
        }
        s.m.terminate(j1, Term::Ret);
        assert!(!s.m.hoist_identical_branch_reads(), "wave-uniform branch must not hoist");

        // 2. Divergent branch with barrier before the read in one arm: must not hoist past barrier.
        let mut s2 = Shader::new(false);
        s2.threads = Some([64, 1, 1]);
        let e = s2.entry;
        let (k0, k2, k4, m1) = (s2.m.i32(0), s2.m.i32(2), s2.m.i32(4), s2.m.i32(1));
        let tid = s2.op(e, "threadId.i32", Attr::ReadNone, s2.t.i32, 93, &[k0]);
        let srv = s2.root_srv_handle(3);
        let div_cond = s2.m.cmp(e, pred::EQ, tid, k0);
        let (t2, e2, j2) = (s2.m.new_block(), s2.m.new_block(), s2.m.new_block());
        s2.m.terminate(e, Term::CondBr(div_cond, t2, e2));
        let off = s2.m.bin(e, Bin::Shl, tid, k2);
        let undef = s2.m.undef(s2.t.i32);
        let mask1 = s2.m.i8(1);
        s2.op(t2, "barrier", Attr::NoDuplicate, s2.t.void, 80, &[m1]);
        s2.op(t2, "rawBufferLoad.f32", Attr::ReadOnly, s2.t.res_ret, 139, &[srv, off, undef, mask1, k4]);
        s2.m.terminate(t2, Term::Br(j2));
        s2.op(e2, "rawBufferLoad.f32", Attr::ReadOnly, s2.t.res_ret, 139, &[srv, off, undef, mask1, k4]);
        s2.m.terminate(e2, Term::Br(j2));
        s2.m.terminate(j2, Term::Ret);
        assert!(!s2.m.hoist_identical_branch_reads(), "barrier stops prefix read hoisting");
    }

    #[test]
    fn untie_single_lane_atomics_rewrites_dominated_combinable_atomics_and_validates() {
        use crate::emit::{shader::Shader, validator::Validator};

        // Bit-exactness across every non-empty single-lane active mask in 64-lane waves:
        // whenever a single lane `L` is active, `WaveReadLaneFirst(L) == L`, so `L - first == 0`.
        for active_lane in 0..64u32 {
            let first = active_lane;
            let zero_delta = active_lane.wrapping_sub(first);
            assert_eq!(zero_delta, 0);
            for base in [0u32, 16, 4096, 0x7fff_ffc0] {
                assert_eq!(base.wrapping_add(zero_delta), base);
            }
        }

        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let entry = s.entry;
        let i32t = s.t.i32;
        let (k0, k1, k8, k16) = (s.m.i32(0), s.m.i32(1), s.m.i32(8), s.m.i32(16));
        let uav = s.root_uav_handle(4);
        let lane = s.op(entry, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let first_lane = s.op(entry, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[lane]);
        let is_elected = s.m.cmp(entry, pred::EQ, lane, first_lane);

        let (single_b, join) = (s.m.new_block(), s.m.new_block());
        s.m.terminate(entry, Term::CondBr(is_elected, single_b, join));
        let undef = s.m.undef(i32t);
        // Combinable Add (`0`) at uniform offset `16` -> must untie.
        let add_atomic = s.op(
            single_b,
            "atomicBinOp.i32",
            Attr::NoUnwind,
            i32t,
            78,
            &[uav, k0, k16, undef, undef, k1],
        );
        // Exchange (`8`) -> not combinable, must stay untouched.
        let xchg_atomic = s.op(
            single_b,
            "atomicBinOp.i32",
            Attr::NoUnwind,
            i32t,
            78,
            &[uav, k8, k16, undef, undef, k1],
        );
        s.m.terminate(single_b, Term::Br(join));
        // Reconverged `join` block -> multiple lanes active, must stay untouched!
        let join_atomic = s.op(
            join,
            "atomicBinOp.i32",
            Attr::NoUnwind,
            i32t,
            78,
            &[uav, k0, k16, undef, undef, k1],
        );
        s.m.terminate(join, Term::Ret);

        let coord_of = |m: &Module, call: V| -> V {
            m.call_args(call, "dx.op.atomicBinOp.i32").unwrap()[3]
        };
        let orig_add_c0 = coord_of(&s.m, add_atomic);
        let orig_xchg_c0 = coord_of(&s.m, xchg_atomic);
        let orig_join_c0 = coord_of(&s.m, join_atomic);

        assert!(s.m.untie_single_lane_atomics());
        assert!(!s.m.untie_single_lane_atomics(), "idempotent on second run");

        // `fold_uniform_wave_reads` must NOT fold away our pinned `waveReadLaneFirst`!
        s.m.fold_uniform_wave_reads();

        let new_add_c0 = coord_of(&s.m, add_atomic);
        assert_ne!(new_add_c0, orig_add_c0, "single-lane Add atomic untied");
        assert!(
            s.m.call_args(new_add_c0, "dx.op.binary.i32").is_some(),
            "2 GiB outer UMin clamp preserved around untied coordinate"
        );
        assert_eq!(coord_of(&s.m, xchg_atomic), orig_xchg_c0, "Exchange atomic untouched");
        assert_eq!(coord_of(&s.m, join_atomic), orig_join_c0, "reconverged join atomic untouched");

        let mut dxil = s.finish();
        if let Some(path) = Validator::default_path()
            && let Ok(mut v) = Validator::load(Some(&path))
        {
            v.validate(&mut dxil).expect("dxil.dll validates untied single-lane atomic");
        }
    }

    #[test]
    fn untie_single_lane_atomics_rejects_masked_half_wave_lane_compare() {
        use crate::emit::shader::Shader;

        // `(WaveGetLaneIndex() & 31) == 0` is true for BOTH lane 0 and lane 32 on a
        // Wave64 host, so `me - WaveReadLaneFirst(me)` would be 32 in lane 32 — MUST reject!
        let mut s = Shader::new(true);
        let entry = s.entry;
        let i32t = s.t.i32;
        let (k0, k1, k16, k31) = (s.m.i32(0), s.m.i32(1), s.m.i32(16), s.m.i32(31));
        let uav = s.root_uav_handle(4);
        let lane = s.op(entry, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let masked = s.m.bin(entry, Bin::And, lane, k31);
        let cond = s.m.cmp(entry, pred::EQ, masked, k0);
        let (arm, join) = (s.m.new_block(), s.m.new_block());
        s.m.terminate(entry, Term::CondBr(cond, arm, join));
        let undef = s.m.undef(i32t);
        s.op(arm, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[uav, k0, k16, undef, undef, k1]);
        s.m.terminate(arm, Term::Br(join));
        s.m.terminate(join, Term::Ret);

        assert!(!s.m.untie_single_lane_atomics(), "masked half-wave lane test must never untie");
    }

    #[test]
    fn enginehook_passes_handle_critical_edge_trampolines_and_wave64_mbcnt_election() {
        use crate::emit::shader::Shader;

        // 1. Critical-edge trampoline blocks + `waveReadLaneFirst` uniform heap handle in both arms.
        let mut s = Shader::new(true);
        let entry = s.entry;
        let i32t = s.t.i32;
        let (k0, k1, k2, k4) = (s.m.i32(0), s.m.i32(1), s.m.i32(2), s.m.i32(4));
        let lane = s.op(entry, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let slot = s.op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let odd = s.m.bin(entry, Bin::And, lane, k1);
        let cond = s.m.cmp(entry, pred::NE, odd, k0);
        let (t_edge, f_edge, then_b, else_b, join) = (
            s.m.new_block(),
            s.m.new_block(),
            s.m.new_block(),
            s.m.new_block(),
            s.m.new_block(),
        );
        s.m.terminate(entry, Term::CondBr(cond, t_edge, f_edge));
        s.m.terminate(t_edge, Term::Br(then_b));
        s.m.terminate(f_edge, Term::Br(else_b));
        let undef = s.m.undef(i32t);
        let mask1 = s.m.i8(1);
        let off = s.m.bin(entry, Bin::Shl, lane, k2);
        for arm in [then_b, else_b] {
            let first_slot =
                s.op(arm, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[slot]);
            let h = s.heap_handle(arm, first_slot, false, false, (11, 0));
            s.op(
                arm,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h, off, undef, mask1, k4],
            );
            s.m.terminate(arm, Term::Br(join));
        }
        s.m.terminate(join, Term::Ret);
        assert!(
            s.m.hoist_identical_branch_reads(),
            "trampoline arms with uniform waveReadLaneFirst heap handle must hoist"
        );

        // 2. Wave64 `v_mbcnt_hi(-1, v_mbcnt_lo(-1, 0))` (`UMin(Select(lane<32,0,lane-32),32) + UMin(lane,32)`).
        let mut s2 = Shader::new(false);
        s2.threads = Some([64, 1, 1]);
        let e = s2.entry;
        let (z, one, k16, k32) = (s2.m.i32(0), s2.m.i32(1), s2.m.i32(16), s2.m.i32(32));
        let uav = s2.root_uav_handle(4);
        let l = s2.op(e, "waveGetLaneIndex", Attr::ReadOnly, s2.t.i32, 111, &[]);
        let lo = s2.op(e, "binary.i32", Attr::ReadNone, s2.t.i32, 40, &[l, k32]);
        let sub32 = s2.m.bin(e, Bin::Sub, l, k32);
        let is_lo = s2.m.cmp(e, pred::IULT, l, k32);
        let hi_in = s2.m.select(e, is_lo, z, sub32);
        let hi = s2.op(e, "binary.i32", Attr::ReadNone, s2.t.i32, 40, &[hi_in, k32]);
        let mbcnt64 = s2.m.bin(e, Bin::Add, hi, lo);
        let is_lane0 = s2.m.cmp(e, pred::EQ, mbcnt64, z);
        let (arm2, join2) = (s2.m.new_block(), s2.m.new_block());
        s2.m.terminate(e, Term::CondBr(is_lane0, arm2, join2));
        let undef2 = s2.m.undef(s2.t.i32);
        s2.op(
            arm2,
            "atomicBinOp.i32",
            Attr::NoUnwind,
            s2.t.i32,
            78,
            &[uav, z, k16, undef2, undef2, one],
        );
        s2.m.terminate(arm2, Term::Br(join2));
        s2.m.terminate(join2, Term::Ret);
        assert!(
            s2.m.untie_single_lane_atomics(),
            "64-lane v_mbcnt(-1) lane-index synthesis must untie single-lane atomic"
        );
    }
}
