//! What every lane of a console wave holds alike, and where the whole wave stands together.
//!
//! A console wave64 compute program run as two host waves of 32 is exact only if the two
//! halves agree on everything the console has once per wave: its scalar registers, and the way
//! it goes at every branch it takes as one. The halves can only give each other values where
//! both stand (a group barrier must be reached by every thread), so the lowering has to know
//!
//! - which blocks every lane of the console wave runs together ([`Alike::all`]): no branch at
//!   which lanes may part lies between the entry and the block;
//! - which values are the same in every lane of the console wave ([`Alike::holds`]): a scalar
//!   made of such values, a VGPR written lane by lane from them, a load at such an address, a
//!   join of them where the lanes arrive together, a value the halves exchange. The compiler
//!   keeps wave-uniform data in VGPRs and fetches it with `v_readfirstlane`; of such a value
//!   each lane's own copy is the first lane's, and nothing needs exchanging.
//!
//! The two depend on each other (a branch on values alike in every lane is taken by the whole
//! wave; a join is alike only where the lanes arrive together), so they are found together as
//! the greatest fixed point: everything is taken to be alike and the wave to stay together,
//! and whatever a rule does not carry is struck until nothing changes. That is sound because
//! each rule only relies on what happened earlier in the wave's run: the first instruction to
//! make two lanes differ, or the first branch at which lanes part, would have to be one whose
//! rule holds, with everything before it alike.
//!
//! Scalars count too. Structurisation gives every lane its own copy of the scalar registers,
//! and trusts a branch on SCC to go one way for the whole wave. That is not so for a scalar
//! joined behind a branch lanes take differently, or carried out of a loop lanes leave at
//! different rounds, or taken from one host wave only (a wave OR that steers a loop over own
//! bits): a branch on such a scalar counts as one at which lanes may part, so no barrier is
//! put behind it.
//!
//! Only used for the programs `by_hash` names (`by_hash::ALIKE`).

use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use super::wave::{self, Shape};
use crate::gfx10::{Fields, Operand};
use crate::ir::{EXEC, Inst, Program, Reg, Value};
use crate::structure::{Atom, Bool, LaneExit, Structured};

/// A natural loop: its blocks, and its blocks that end in a branch with a way out.
struct Loop {
    header: usize,
    blocks: Vec<bool>,
    exits: Vec<usize>,
}

pub(super) struct Alike {
    /// Values (scalars, SCC, VGPR dwords) alike in every lane of the console wave where they
    /// are written.
    same: HashSet<Value>,
    /// Block writing each value (none: a program input).
    def: HashMap<Value, usize>,
    loops: Vec<Loop>,
    /// Per block: the loops it lies in.
    inside: Vec<Vec<usize>>,
    /// Per loop: every branch out of it is taken by the whole wave.
    left_together: Vec<bool>,
    /// Per block closed by a branch: the whole wave goes one way.
    pub together: Vec<bool>,
    /// Per branch block: the blocks only reached one way from it (its region).
    regions: Vec<(usize, Vec<bool>)>,
    /// Per block: every lane of the console wave that has not ended runs it together.
    pub all: Vec<bool>,
    /// The `v_readfirstlane` results that are the lane's own value (`find`'s `own_reads`).
    own: Vec<Value>,
}

impl Alike {
    /// Whether `v` is the same in every lane of the console wave that reads it in block `at`.
    pub(super) fn holds(&self, v: Value, at: usize) -> bool {
        self.same.contains(&v) && self.one_round(v, at)
    }

    /// Whether the lanes in block `at` all hold `v` from the same round of every loop around
    /// its writer: `at` is in the loop, or the wave leaves the loop together.
    fn one_round(&self, v: Value, at: usize) -> bool {
        match self.def.get(&v) {
            None => true,
            Some(&d) => self.inside[d].iter().all(|&l| self.loops[l].blocks[at] || self.left_together[l]),
        }
    }

    /// The branches on lane masks (by block) to take by the whole wave next: those at which
    /// lanes may part whose regions hold a block of `needs`, and those whose regions hold a
    /// place where a scalar that such a region's branch goes by is made ([`Alike::makers`]).
    ///
    /// A branch on a scalar the lanes do not hold alike is not one the halves can vote on. It
    /// may only be so because the wave does not stand together where the scalar is made (a
    /// first-lane read behind a branch on a lane mask, a wave OR that steers the loop the
    /// branch closes): the branches on lane masks around those places are taken by the wave
    /// first, and the branch is looked at again.
    pub(super) fn branches_around(
        &self,
        p: &Program,
        st: &Structured,
        needs: &[usize],
    ) -> Option<Vec<usize>> {
        let wave_any = |d: usize| st.wave_any.get(d).copied().flatten().is_some();
        let mut out = Vec::new();
        let mut made = vec![false; p.blocks.len()];
        let mut seen = HashSet::default();
        for (d, region) in &self.regions {
            if self.together[*d]
                || !needs
                    .iter()
                    .any(|&b| region.get(b).copied().unwrap_or(false))
            {
                continue;
            }
            if wave_any(*d) {
                out.push(*d);
            } else if let LaneExit::Branch { when, .. } = st.exits[*d] {
                for atom in st.bools.support(when) {
                    if let Atom::Uniform(v) | Atom::Lane(v) = atom
                        && !self.holds(v, *d)
                    {
                        self.makers(p, st, v, &mut made, &mut seen);
                    }
                }
            }
        }
        for (d, region) in &self.regions {
            if !self.together[*d]
                && wave_any(*d)
                && !out.contains(d)
                && region.iter().zip(&made).any(|(&inside, &m)| inside && m)
            {
                out.push(*d);
            }
        }
        Some(out)
    }

    /// Marks in `made` the blocks not every lane runs where the wave would have to stand
    /// together for `v` to be alike, by the rules [`find`] judges values with: a value a
    /// whole-wave section leaves by its shape (a reduction over the wave: the section's
    /// block), any other by [`rule`]: a first-lane or lane read (the halves give it where both
    /// stand), a mask operation whose SCC or number is read as data, the writer of a lane mask
    /// a ballot reads, and the blocks a join is reached from. Through the values not alike that
    /// `v` is made of: operands, not EXEC (it only masks); for a lane mask as an operand, the
    /// lane bits it stands for. What `rule` takes as alike nowhere ([`alike_nowhere`], and a
    /// lane's own first-lane read: a waterfall loop's) marks nothing and is not followed.
    fn makers(
        &self,
        p: &Program,
        st: &Structured,
        v: Value,
        made: &mut [bool],
        seen: &mut HashSet<Value>,
    ) {
        let is_mask = |x: Value| st.masks.contains_key(&x) || st.highs.contains_key(&x);
        let exec = |r: Reg| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1);
        let mut mark = |b: usize| {
            if !self.all[b] {
                made[b] = true;
            }
        };
        let mut sections: HashMap<usize, HashMap<usize, wave::Section>> = HashMap::default();
        let mut work = vec![v];
        while let Some(v) = work.pop() {
            // (a value once: SSA values have one writer, and a loop's joins lead back to
            // values already followed)
            if !seen.insert(v) {
                continue;
            }
            let Some(&d) = self.def.get(&v) else { continue };
            let block = &p.blocks[d];
            if let Some(phi) = block.phis.iter().find(|ph| ph.value == v) {
                for (&q, &arg) in block.preds.iter().zip(&phi.args) {
                    mark(q);
                    if !self.holds(arg, q) {
                        work.push(arg);
                    }
                }
                continue;
            }
            let Some(i) = block
                .insts
                .iter()
                .position(|i| i.writes.iter().any(|w| w.1 == v))
            else {
                continue;
            };
            let inst = &block.insts[i];
            let mut from = Vec::new();
            // inside a whole-wave section: by what the simulation found the value to be, as
            // `find` judges it (before any rule)
            let in_block = sections.entry(d).or_insert_with(|| wave::sections(p, d));
            if let Some((_, sec)) = in_block.iter().find(|(s, sec)| i > **s && i < sec.end) {
                match sec.shapes.get(&v) {
                    Some(&Shape::Value(x)) => from.push(x),
                    // a reduction over the wave: the halves exchange it where both stand
                    Some(Shape::Active(..) | Shape::ActiveF64(..)) => mark(d),
                    // a constant is alike, any other shape alike nowhere
                    _ => {}
                }
                work.extend(from.into_iter().filter(|&x| !self.holds(x, d)));
                continue;
            }
            if alike_nowhere(inst) {
                continue;
            }
            match (&inst.fields, inst.name()) {
                (Fields::Valu(_), "v_readfirstlane_b32") => {
                    if !self.own.contains(&v) {
                        mark(d);
                    }
                    continue;
                }
                (Fields::Valu(_), "v_readlane_b32") => {
                    mark(d);
                    continue;
                }
                (Fields::Sop { .. }, _)
                    if inst
                        .writes
                        .iter()
                        .any(|&(r, w)| matches!(r, Reg::S(_)) && (is_mask(w) || exec(r))) =>
                {
                    mark(d);
                    continue;
                }
                (Fields::Sop { .. }, _) if super::lower::reads_mask_as_data(st, inst) => {
                    for &(r, x) in &inst.reads {
                        if exec(r) || is_mask(x) {
                            let lo = st.highs.get(&x).copied().unwrap_or(x);
                            if let Some(&w) = self.def.get(&lo) {
                                mark(w);
                            }
                        } else {
                            from.push(x);
                        }
                    }
                }
                _ => {
                    for &(r, x) in inst.reads.iter().filter(|r| !exec(r.0)) {
                        let lo = st.highs.get(&x).copied().unwrap_or(x);
                        match st.masks.get(&lo) {
                            Some(&m) if matches!(r, Reg::S(_)) && is_mask(x) => {
                                from.extend(st.bools.support(m).into_iter().filter_map(
                                    |a| match a {
                                        Atom::Uniform(u) | Atom::Lane(u) => Some(u),
                                        _ => None,
                                    },
                                ));
                            }
                            _ => from.push(x),
                        }
                    }
                }
            }
            work.extend(from.into_iter().filter(|&x| !self.holds(x, d)));
        }
    }
}

/// The analysis of `p` as `st` structures it. `own_reads`: `v_readfirstlane` results that are
/// the lane's own value by another rule (a waterfall loop's descriptor dwords), which differ
/// from lane to lane. `None` with an indirect exit.
pub(super) fn find(p: &Program, st: &Structured, own_reads: &[Value]) -> Option<Alike> {
    let n = p.blocks.len();
    let regions = super::lower::branch_regions(st, true)?;
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut index = vec![usize::MAX; n];
    for (k, &b) in order.iter().enumerate() {
        index[b] = k;
    }
    let idom = crate::ir::idoms(&p.blocks, &order, &index);
    let dominates = |a: usize, mut b: usize| loop {
        if a == b {
            break true;
        }
        let d = idom.get(b).copied().unwrap_or(usize::MAX);
        if d == b || d == usize::MAX {
            break false;
        }
        b = d;
    };
    let succ = |b: usize| -> Vec<usize> {
        match st.exits[b] {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
            LaneExit::End | LaneExit::Indirect => Vec::new(),
        }
    };
    let reached = |b: usize| index[b] != usize::MAX;
    // ---- loops ----
    let mut loops: Vec<Loop> = Vec::new();
    for &h in &order {
        let mut work: Vec<usize> = p.blocks[h].preds.iter().copied().filter(|&q| reached(q) && dominates(h, q)).collect();
        if work.is_empty() {
            continue;
        }
        let mut blocks = vec![false; n];
        blocks[h] = true;
        while let Some(b) = work.pop() {
            if !blocks[b] {
                blocks[b] = true;
                work.extend(p.blocks[b].preds.iter().copied().filter(|&q| reached(q)));
            }
        }
        let exits = (0..n)
            .filter(|&b| blocks[b] && matches!(st.exits[b], LaneExit::Branch { .. }) && succ(b).iter().any(|&t| !blocks[t]))
            .collect();
        loops.push(Loop { header: h, blocks, exits });
    }
    let inside: Vec<Vec<usize>> = (0..n).map(|b| (0..loops.len()).filter(|&l| loops[l].blocks[b]).collect()).collect();
    // ---- the blocks between a join and its dominator ----
    // (from the dominator on without passing the join, and from which the join is reached
    // without passing the dominator: where the lanes arriving at the join may have parted)
    let between = |b: usize| -> Vec<usize> {
        let d = idom[b];
        if d == usize::MAX || d == b {
            return Vec::new();
        }
        let mut fwd = vec![false; n];
        let mut work = vec![d];
        while let Some(x) = work.pop() {
            if fwd[x] || x == b {
                continue;
            }
            fwd[x] = true;
            work.extend(succ(x));
        }
        let mut back = vec![false; n];
        let mut work: Vec<usize> = p.blocks[b].preds.to_vec();
        while let Some(x) = work.pop() {
            if back[x] || !reached(x) {
                continue;
            }
            back[x] = true;
            if x != d {
                work.extend(p.blocks[x].preds.iter().copied());
            }
        }
        (0..n).filter(|&x| fwd[x] && back[x]).collect()
    };
    let joins: HashMap<usize, Vec<usize>> =
        (0..n).filter(|&b| reached(b) && !p.blocks[b].phis.is_empty()).map(|b| (b, between(b))).collect();
    // ---- everything alike until a rule says otherwise ----
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let mut def: HashMap<Value, usize> = HashMap::default();
    let mut same: HashSet<Value> = HashSet::default();
    for &(reg, v) in &p.inputs {
        // (the wave's scalars on entry; not the lanes' thread ids)
        if matches!(reg, Reg::S(c) if c != EXEC && c != EXEC + 1) {
            same.insert(v);
        }
    }
    let sections: Vec<HashMap<usize, wave::Section>> = (0..n).map(|b| wave::sections(p, b)).collect();
    for (b, block) in p.blocks.iter().enumerate() {
        for phi in &block.phis {
            def.insert(phi.value, b);
            if reached(b) && !matches!(phi.reg, Reg::S(c) if c == EXEC || c == EXEC + 1) && !is_mask(phi.value) {
                same.insert(phi.value);
            }
        }
        for inst in &block.insts {
            for &(reg, w) in &inst.writes {
                def.insert(w, b);
                // A lane mask is no number. One a compare wrote stands for the lanes' own bits
                // of the compare (`Atom::Lane`), alike when what it compares is.
                let compare = matches!(inst.fields, Fields::Valu(_)) && matches!(reg, Reg::S(_)) && is_mask(w);
                if reached(b) && (compare || !is_mask(w)) && !matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1) {
                    same.insert(w);
                }
            }
        }
    }
    let mut a = Alike {
        same,
        def,
        left_together: vec![true; loops.len()],
        loops,
        inside,
        together: vec![true; n],
        regions,
        all: vec![true; n],
        own: own_reads.to_vec(),
    };
    loop {
        // the branches the whole wave takes one way, and where it stands together
        let bool_alike = |a: &Alike, b: Bool, at: usize| {
            st.bools.support(b).iter().all(|atom| match *atom {
                Atom::Uniform(v) | Atom::Lane(v) => a.holds(v, at),
                _ => false,
            })
        };
        let together: Vec<bool> = (0..n)
            .map(|b| match st.exits[b] {
                LaneExit::Branch { when, .. } => st.wide.contains(&b) || bool_alike(&a, when, b),
                _ => true,
            })
            .collect();
        a.together = together;
        a.left_together = a.loops.iter().map(|l| l.exits.iter().all(|&e| a.together[e])).collect();
        let mut all = vec![true; n];
        for (d, region) in &a.regions {
            if !a.together[*d] {
                for b in (0..n).filter(|&b| region[b]) {
                    all[b] = false;
                }
            }
        }
        a.all = all;
        let mut struck: Vec<Value> = Vec::new();
        for &b in &order {
            let block = &p.blocks[b];
            // joins: every lane arrives by the same edge, with a value alike on it
            if !block.phis.is_empty() {
                let lp = a.loops.iter().position(|l| l.header == b);
                let latches = block.preds.iter().filter(|&&q| reached(q) && dominates(b, q)).count();
                let arrive = match lp {
                    Some(l) => {
                        let lo = &a.loops[l];
                        let entries = block.preds.iter().filter(|&&q| reached(q)).count() - latches;
                        let inner = latches <= 1
                            || (0..n).all(|x| !lo.blocks[x] || a.together[x]);
                        let outer = entries <= 1 || joins[&b].iter().all(|&x| lo.blocks[x] || a.together[x]);
                        inner && outer
                    }
                    None => joins[&b].iter().all(|&x| a.together[x]),
                };
                for phi in &block.phis {
                    if !a.same.contains(&phi.value) {
                        continue;
                    }
                    let ok = arrive
                        && block.preds.iter().zip(&phi.args).all(|(&q, &arg)| !reached(q) || a.holds(arg, q));
                    if !ok {
                        struck.push(phi.value);
                    }
                }
            }
            for (i, inst) in block.insts.iter().enumerate() {
                if !inst.writes.iter().any(|w| a.same.contains(&w.1)) {
                    continue;
                }
                // inside a whole-wave section: by what the simulation found the value to be
                if let Some((_, sec)) = sections[b].iter().find(|(s, sec)| i > **s && i < sec.end) {
                    for &(_, w) in &inst.writes {
                        let ok = match sec.shapes.get(&w) {
                            Some(&Shape::K(_)) => true,
                            Some(&Shape::Value(v)) => a.holds(v, b),
                            // a reduction over the wave: the halves exchange it where both stand
                            Some(&Shape::Active(..) | &Shape::ActiveF64(..)) => a.all[b],
                            _ => false,
                        };
                        if !ok && a.same.contains(&w) {
                            struck.push(w);
                        }
                    }
                    continue;
                }
                let (numbers, bits) = rule(p, st, &a, b, i, inst, own_reads, &bool_alike);
                for &(reg, w) in &inst.writes {
                    let compare = matches!(inst.fields, Fields::Valu(_)) && matches!(reg, Reg::S(_)) && is_mask(w);
                    let ok = if compare { bits } else { numbers };
                    if !ok && a.same.contains(&w) {
                        struck.push(w);
                    }
                }
            }
        }
        if struck.is_empty() {
            return Some(a);
        }
        for v in struck {
            a.same.remove(&v);
        }
    }
}

/// Whether instruction `i` of block `b` writes numbers alike in every lane of the console
/// wave, and (a compare, a carry) lane bits alike in every lane, given what is alike so far.
#[allow(clippy::too_many_arguments)]
fn rule(
    p: &Program,
    st: &Structured,
    a: &Alike,
    b: usize,
    i: usize,
    inst: &Inst,
    own_reads: &[Value],
    bool_alike: &dyn Fn(&Alike, Bool, usize) -> bool,
) -> (bool, bool) {
    let name = inst.name();
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let exec = |r: Reg| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1);
    // a lane mask as an operand: every lane's bit of it alike
    let mask_alike = |v: Value| {
        let lo = st.highs.get(&v).copied().unwrap_or(v);
        st.masks.get(&lo).is_some_and(|&m| bool_alike(a, m, b))
    };
    // every register the instruction reads as an operand (not EXEC, which masks it, nor the
    // old value of a VGPR it writes, which only lanes outside EXEC keep)
    let operands = || {
        let regs = crate::ir::operand_reads(p, inst);
        inst.reads.iter().filter(|r| regs.contains(&r.0) && !exec(r.0)).all(|&(reg, x)| match reg {
            Reg::S(_) if is_mask(x) => mask_alike(x),
            _ => a.holds(x, b),
        })
    };
    // lanes outside EXEC keep the old value: alike only if every lane is outside or none is,
    // and the old value is alike too
    let guard = || match st.guards[b][i] {
        None => true,
        Some(g) => {
            bool_alike(a, g, b)
                && inst.writes.iter().filter(|w| matches!(w.0, Reg::V(_))).all(|w| inst.read(w.0).is_none_or(|old| a.holds(old, b)))
        }
    };
    match &inst.fields {
        Fields::Sop { .. } => {
            let masky = inst.writes.iter().any(|&(r, w)| matches!(r, Reg::S(_)) && (is_mask(w) || exec(r)));
            if masky {
                // SCC of a mask operation as data is "some lane of the wave has it": the halves
                // exchange it where both stand
                (a.all[b], false)
            } else if super::lower::reads_mask_as_data(st, inst) {
                // a ballot: the halves exchange it where the mask is written, if both stand
                // there
                let ok = inst.reads.iter().all(|&(reg, x)| {
                    if exec(reg) || is_mask(x) {
                        let lo = st.highs.get(&x).copied().unwrap_or(x);
                        a.def.get(&lo).is_none_or(|&d| a.all[d])
                    } else {
                        a.holds(x, b)
                    }
                });
                (ok, false)
            } else {
                (inst.reads.iter().all(|&(_, x)| a.holds(x, b)), false)
            }
        }
        Fields::Smem { .. } => (inst.reads.iter().all(|&(_, x)| a.holds(x, b)), false),
        Fields::Valu(v) => {
            match name {
                "v_readfirstlane_b32" => {
                    if inst.writes.iter().any(|w| own_reads.contains(&w.1)) {
                        return (false, false);
                    }
                    // of a value alike in every lane, the lane's own; else the halves
                    // exchange the first lane's where both stand
                    let src = match v.src.first() {
                        Some(&Operand::Vector { reg, .. }) => inst.read(Reg::V(reg)),
                        _ => None,
                    };
                    return (src.is_some_and(|x| a.holds(x, b)) || a.all[b], false);
                }
                // the lane that holds it gives it to both halves where both stand
                "v_readlane_b32" => return (a.all[b], false),
                _ => {}
            }
            if alike_nowhere(inst) {
                return (false, false);
            }
            let ops = operands();
            (ops && guard(), ops)
        }
        // a load at an address alike in every lane reads one value
        Fields::Buffer { .. } | Fields::Image { .. } if !alike_nowhere(inst) => {
            (operands() && guard(), false)
        }
        _ => (false, false),
    }
}

/// Whether [`rule`] takes what `inst` writes as alike nowhere, whatever else is alike and
/// wherever the wave stands: the DPP and SDWA forms, `v_mbcnt`, `v_cmpx`, the lane operations
/// but the first-lane and lane reads, a VALU that names EXEC as a source (a lane mask read lane
/// by lane), and the memory instructions but buffer and image loads (LDS loads, stores and
/// atomics). [`Alike::makers`] neither marks nor follows such a value.
fn alike_nowhere(inst: &Inst) -> bool {
    let name = inst.name();
    match &inst.fields {
        Fields::Sop { .. } | Fields::Smem { .. } => false,
        Fields::Valu(v) => {
            let reads_exec = v.src.iter().any(
                |o| matches!(*o, Operand::Scalar { code, .. } if code == EXEC || code == EXEC + 1),
            );
            !matches!(name, "v_readfirstlane_b32" | "v_readlane_b32")
                && (v.dpp.is_some()
                    || v.sdwa.is_some()
                    || name.starts_with("v_mbcnt")
                    || name.starts_with("v_cmpx")
                    || name.contains("lane")
                    || reads_exec)
        }
        Fields::Buffer { .. } => !name.starts_with("buffer_load_"),
        Fields::Image { .. } => !["image_load", "image_sample", "image_gather"]
            .iter()
            .any(|k| name.starts_with(k)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structure;

    // Synthetic GFX10 words (SOP1, SOP2, SOPC, SOPP, VOP1, VOPC). Scalar operand codes: s0-s105,
    // vcc 106, exec 126, the integers 0-64 from 128; a VGPR as a VALU source from 256.
    const fn sop1(op: u32, sdst: u32, ssrc0: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | op << 8 | ssrc0
    }
    const fn sop2(op: u32, sdst: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0x8000_0000 | op << 23 | sdst << 16 | ssrc1 << 8 | ssrc0
    }
    const fn sopc(op: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0xBF00_0000 | op << 16 | ssrc1 << 8 | ssrc0
    }
    /// A branch from `at` to `to` (byte offsets).
    const fn sopp_branch(op: u32, at: u32, to: u32) -> u32 {
        0xBF80_0000 | op << 16 | ((to - at - 4) / 4)
    }
    const fn vop1(op: u32, vdst: u32, src0: u32) -> u32 {
        0x7E00_0000 | vdst << 17 | op << 9 | src0
    }
    const fn vopc(op: u32, src0: u32, vsrc1: u32) -> u32 {
        0x7C00_0000 | op << 17 | vsrc1 << 9 | src0
    }
    const VCC: u32 = 106;
    const EXEC_LO: u32 = 126;
    /// src0 of a VOP1 word followed by a DPP word.
    const DPP: u32 = 0xFA;
    const fn int(n: u32) -> u32 {
        128 + n
    }
    const fn v(n: u32) -> u32 {
        256 + n
    }
    const S_MOV_B32: u32 = 0x03;
    const S_BCNT1_I32_B64: u32 = 0x10;
    const S_AND_SAVEEXEC_B64: u32 = 0x24;
    const S_AND_B64: u32 = 0x0f;
    const S_OR_B64: u32 = 0x11;
    const S_CMP_EQ_U32: u32 = 0x06;
    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_CBRANCH_SCC1: u32 = 0x05;
    const S_CBRANCH_EXECZ: u32 = 0x08;
    const V_MOV_B32: u32 = 0x01;
    const V_READFIRSTLANE_B32: u32 = 0x02;
    const V_CMP_EQ_U32: u32 = 0xc2;
    const V_CMP_GT_U32: u32 = 0xc4;

    /// `words` (checked to decode as `listing`) as a wave64 program, structured and analysed.
    fn analysed(
        words: &[u32],
        listing: &[&str],
        own: impl Fn(&Program) -> Vec<Value>,
    ) -> (Program, Structured, Alike) {
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let text: Vec<String> = crate::gfx10::decode(&code)
            .unwrap()
            .iter()
            .map(|i| i.text(true))
            .collect();
        assert_eq!(text, listing);
        let p = crate::ir::build(&code, true, 8).unwrap();
        let st = structure::structure(&p).unwrap();
        let a = find(&p, &st, &own(&p)).unwrap();
        (p, st, a)
    }

    fn block_at(p: &Program, offset: usize) -> usize {
        p.blocks.iter().position(|b| b.offset == offset).unwrap()
    }

    /// The value the instruction at `offset` writes to `reg`.
    fn written(p: &Program, offset: usize, reg: Reg) -> Value {
        p.blocks
            .iter()
            .flat_map(|b| &b.insts)
            .find(|i| i.machine.offset == offset)
            .and_then(|i| i.write(reg))
            .unwrap()
    }

    /// A first-lane read behind a branch on a lane mask makes the scalar that a later branch
    /// (around a block where the halves must meet) goes by: the halves cannot vote on that
    /// scalar branch, so the lane-mask branch around the read is the one to take by the whole
    /// wave. Where every lane runs the read, the scalar branch is the wave's already.
    #[test]
    fn branches_around_widen_the_lane_branch_around_a_scalar_branch_maker() {
        let behind = [
            sop1(S_MOV_B32, 4, int(0)),
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x0c, 0x14),
            vop1(V_READFIRSTLANE_B32, 4, v(0)),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            sopc(S_CMP_EQ_U32, 4, int(0)),
            sopp_branch(S_CBRANCH_SCC1, 0x1c, 0x24),
            vop1(V_MOV_B32, 1, int(0)),
            S_ENDPGM,
        ];
        let (p, st, a) = analysed(
            &behind,
            &[
                "s_mov_b32 s4, 0",
                "v_cmp_gt_u32 vcc, 4, v0",
                "s_and_saveexec_b64 s[0:1], vcc",
                "s_cbranch_execz label_0014",
                "v_readfirstlane_b32 s4, v0",
                "s_or_b64 exec, exec, s[0:1]",
                "s_cmp_eq_u32 s4, 0",
                "s_cbranch_scc1 label_0024",
                "v_mov_b32 v1, 0",
                "s_endpgm",
            ],
            |_| Vec::new(),
        );
        let (lanes, read, scalar, need) = (
            block_at(&p, 0),
            block_at(&p, 0x10),
            block_at(&p, 0x14),
            block_at(&p, 0x20),
        );
        // (the shape the test is about: a lane-mask branch around the read, and a branch on a
        // scalar the lanes do not hold alike around the block of `needs`)
        assert!(st.wave_any[lanes].is_some() && !a.together[lanes] && !a.all[read]);
        assert!(st.wave_any[scalar].is_none() && !a.together[scalar]);
        assert!(!a.holds(written(&p, 0x10, Reg::S(4)), read));
        assert_eq!(a.branches_around(&p, &st, &[need]), Some(vec![lanes]));

        let together = [
            vop1(V_READFIRSTLANE_B32, 4, v(0)),
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x0c, 0x14),
            vop1(V_MOV_B32, 2, int(1)),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            sopc(S_CMP_EQ_U32, 4, int(0)),
            sopp_branch(S_CBRANCH_SCC1, 0x1c, 0x24),
            vop1(V_MOV_B32, 1, int(0)),
            S_ENDPGM,
        ];
        let (p, st, a) = analysed(
            &together,
            &[
                "v_readfirstlane_b32 s4, v0",
                "v_cmp_gt_u32 vcc, 4, v0",
                "s_and_saveexec_b64 s[0:1], vcc",
                "s_cbranch_execz label_0014",
                "v_mov_b32 v2, 1",
                "s_or_b64 exec, exec, s[0:1]",
                "s_cmp_eq_u32 s4, 0",
                "s_cbranch_scc1 label_0024",
                "v_mov_b32 v1, 0",
                "s_endpgm",
            ],
            |_| Vec::new(),
        );
        assert!(a.together[block_at(&p, 0x14)]);
        assert_eq!(
            a.branches_around(&p, &st, &[block_at(&p, 0x20)]),
            Some(vec![])
        );
    }

    /// The other values [`rule`] takes as alike only where every lane stands: a ballot (at the
    /// writer of the mask it counts) and the SCC of a mask operation; a first-lane read
    /// followed through a plain VALU operation of it, but not through a DPP one, which (as a
    /// lane's own first-lane read) is alike nowhere and marks nothing.
    #[test]
    fn makers_are_where_rule_needs_the_wave_together() {
        let words = [
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x08, 0x28),
            vopc(V_CMP_EQ_U32, int(0), 1),
            sop1(S_BCNT1_I32_B64, 4, VCC),
            sop2(S_AND_B64, 6, VCC, EXEC_LO),
            vop1(V_READFIRSTLANE_B32, 5, v(0)),
            vop1(V_MOV_B32, 3, 5),
            // (DPP: row_shr:1 of v3, every row and bank)
            vop1(V_MOV_B32, 2, DPP),
            0xFF01_1103,
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            S_ENDPGM,
        ];
        let listing = [
            "v_cmp_gt_u32 vcc, 4, v0",
            "s_and_saveexec_b64 s[0:1], vcc",
            "s_cbranch_execz label_0028",
            "v_cmp_eq_u32 vcc, 0, v1",
            "s_bcnt1_i32_b64 s4, vcc",
            "s_and_b64 s[6:7], vcc, exec",
            "v_readfirstlane_b32 s5, v0",
            "v_mov_b32 v3, s5",
            "v_mov_b32 v2, v3 row_shr:1",
            "s_or_b64 exec, exec, s[0:1]",
            "s_endpgm",
        ];
        let makers = |p: &Program, st: &Structured, a: &Alike, v: Value| -> Vec<usize> {
            let mut made = vec![false; p.blocks.len()];
            a.makers(p, st, v, &mut made, &mut HashSet::default());
            (0..made.len()).filter(|&b| made[b]).collect()
        };
        let (p, st, a) = analysed(&words, &listing, |_| Vec::new());
        let inside = block_at(&p, 0x0c);
        assert!(!a.all[inside]);
        let count = written(&p, 0x10, Reg::S(4));
        let scc = written(&p, 0x14, Reg::Scc);
        let first = written(&p, 0x18, Reg::S(5));
        let copy = written(&p, 0x1c, Reg::V(3));
        for v in [count, scc, first, copy] {
            assert!(!a.holds(v, inside));
            assert_eq!(makers(&p, &st, &a, v), vec![inside]);
        }
        let shifted = written(&p, 0x20, Reg::V(2));
        assert!(!a.holds(shifted, inside));
        assert_eq!(makers(&p, &st, &a, shifted), Vec::<usize>::new());
        let (p, st, a) = analysed(&words, &listing, |p| vec![written(p, 0x18, Reg::S(5))]);
        assert_eq!(
            makers(&p, &st, &a, written(&p, 0x18, Reg::S(5))),
            Vec::<usize>::new()
        );
    }
}

#[cfg(test)]
mod alike_more_tests {
    use super::*;
    use crate::ir::{NONE, inst_of};

    const VCC: u32 = 106;
    const EXEC_LO: u32 = 126;
    const S_AND_B64: u32 = 0x0f;
    const S_OR_B64: u32 = 0x11;
    const S_MOV_B32: u32 = 0x03;
    const V_MOV_B32: u32 = 0x01;
    const V_READFIRSTLANE_B32: u32 = 0x02;
    const V_CMP_EQ_U32: u32 = 0xc2;
    const S_ENDPGM: u32 = 0xBF81_0000;

    const fn sop1(op: u32, sdst: u32, ssrc0: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | op << 8 | ssrc0
    }
    const fn sop2(op: u32, sdst: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0x8000_0000 | op << 23 | sdst << 16 | ssrc1 << 8 | ssrc0
    }
    const fn vop1(op: u32, vdst: u32, src0: u32) -> u32 {
        0x7E00_0000 | vdst << 17 | op << 9 | src0
    }
    const fn vopc(op: u32, src0: u32, vsrc1: u32) -> u32 {
        0x7C00_0000 | op << 17 | vsrc1 << 9 | src0
    }
    const fn vop3(op: u32, vdst: u32, src0: u32, src1: u32) -> [u32; 2] {
        [
            0x35 << 26 | (op & 0x3FF) << 16 | vdst,
            (src1 & 0x1FF) << 9 | (src0 & 0x1FF),
        ]
    }
    const fn int(n: u32) -> u32 {
        128 + n
    }
    const fn v(n: u32) -> u32 {
        256 + n
    }

    fn words_bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn inst(words: &[u32]) -> Inst {
        let mut ended = words.to_vec();
        ended.push(S_ENDPGM);
        let code = words_bytes(&ended);
        let decoded =
            crate::gfx10::decode(&code).unwrap_or_else(|e| panic!("decode {words:#x?}: {e:?}"));
        assert_eq!(decoded.len(), 2, "one instruction and s_endpgm");
        inst_of(decoded.into_iter().next().unwrap(), true, 8)
            .unwrap_or_else(|e| panic!("inst_of {words:#x?}: {e:?}"))
            .unwrap_or_else(|| panic!("dropped by the IR: {words:#x?}"))
    }

    fn skeleton() -> (Program, Structured) {
        let p = crate::ir::build(
            &words_bytes(&[sop1(S_MOV_B32, 4, int(0)), S_ENDPGM]),
            true,
            8,
        )
        .unwrap();
        let st = crate::structure::structure(&p).unwrap();
        assert!(!st.guards[0].is_empty());
        (p, st)
    }

    fn alike(same_none: bool, all: bool) -> Alike {
        let mut same = HashSet::default();
        if same_none {
            same.insert(NONE);
        }
        Alike {
            same,
            def: HashMap::default(),
            loops: vec![],
            inside: vec![vec![]],
            left_together: vec![],
            together: vec![all],
            regions: vec![],
            all: vec![all],
            own: vec![],
        }
    }

    fn judged(p: &Program, st: &Structured, a: &Alike, i: &Inst, own: &[Value]) -> (bool, bool) {
        rule(p, st, a, 0, 0, i, own, &|_: &Alike, _: Bool, _: usize| {
            false
        })
    }

    /// `holds` needs both `same` and one round of every loop around the value's
    /// writer: a block inside the loop reads the value only once per round whatever
    /// the exit; a block after the loop does only when the wave leaves together;
    /// nested loops are checked one by one; an input (no def) is in one round.
    #[test]
    fn holds_requires_same_and_one_round_of_every_loop_around_the_writer() {
        let (v_in, v_loop, v_inner) = (Value(0), Value(1), Value(2));
        let outer = Loop {
            header: 0,
            blocks: vec![true, true, true, false, false],
            exits: vec![1],
        };
        let inner = Loop {
            header: 0,
            blocks: vec![true, true, false, false, false],
            exits: vec![1],
        };
        let mut same = HashSet::default();
        same.extend([v_in, v_loop, v_inner]);
        let mut def = HashMap::default();
        def.insert(v_loop, 2);
        def.insert(v_inner, 1);
        let mut a = Alike {
            same,
            def,
            loops: vec![outer, inner],
            inside: vec![vec![], vec![0, 1], vec![0], vec![0], vec![]],
            left_together: vec![true, true],
            together: vec![true; 5],
            regions: vec![],
            all: vec![true; 5],
            own: vec![],
        };
        assert!(a.holds(v_in, 4), "an input is alike everywhere");
        assert!(a.holds(v_loop, 2), "inside the loop");
        assert!(a.holds(v_loop, 1));
        assert!(a.holds(v_loop, 3), "after the loop, left together");
        assert!(a.holds(v_loop, 4));

        a.left_together[0] = false;
        assert!(
            !a.holds(v_loop, 3),
            "the lanes may leave the loop in different rounds"
        );
        assert!(!a.holds(v_loop, 4));
        assert!(a.holds(v_loop, 2), "still inside the loop");

        a.left_together[0] = true;
        a.left_together[1] = false;
        assert!(a.holds(v_inner, 1), "inside both loops");
        assert!(
            !a.holds(v_inner, 2),
            "outside the inner loop, inside the outer one"
        );
        assert!(!a.holds(v_inner, 3));
        assert!(!a.holds(v_inner, 4));
        a.left_together[1] = true;
        assert!(a.holds(v_inner, 2));
        assert!(a.holds(v_inner, 3), "outside both, both left together");
        assert!(a.holds(v_inner, 4));

        a.same.remove(&v_in);
        assert!(!a.holds(v_in, 4), "not same is never alike");
        a.same.remove(&v_loop);
        assert!(!a.holds(v_loop, 2));
    }

    #[test]
    fn alike_nowhere_names_lane_ops_dpp_sdwa_exec_and_memory_kinds() {
        let image = |op: u32, vdata: u32, vaddr: u32| {
            [
                0x3C << 26 | op << 18 | 1 << 8 | 1 << 3,
                3 << 21 | 4 << 16 | vdata << 8 | vaddr,
            ]
        };
        let cases: Vec<(Vec<u32>, &str, bool)> = vec![
            (vec![vop1(V_MOV_B32, 2, v(0))], "v_mov_b32", false),
            (
                vec![vop1(V_READFIRSTLANE_B32, 5, v(0))],
                "v_readfirstlane_b32",
                false,
            ),
            (
                vop3(0x360, 5, v(0), int(1)).to_vec(),
                "v_readlane_b32",
                false,
            ),
            (
                vop3(0x361, 5, v(0), int(1)).to_vec(),
                "v_writelane_b32",
                true,
            ),
            (
                vop3(0x365, 1, int(0), v(0)).to_vec(),
                "v_mbcnt_lo_u32_b32",
                true,
            ),
            (vec![vopc(0xd4, int(0), 0)], "v_cmpx_gt_u32", true),
            (vec![vopc(0xc4, int(0), 0)], "v_cmp_gt_u32", false),
            (vec![vop1(V_MOV_B32, 2, EXEC_LO)], "v_mov_b32", true),
            (
                vec![vop1(V_MOV_B32, 2, 0xFA), 0xFF01_1103],
                "v_mov_b32",
                true,
            ),
            (
                vec![vop1(V_MOV_B32, 2, 0xF9), 0x0000_0001],
                "v_mov_b32",
                true,
            ),
            (
                vec![0x38 << 26 | 0x00c << 18, 1 << 16 | 1 << 8],
                "buffer_load_dword",
                false,
            ),
            (
                vec![0x38 << 26 | 0x003 << 18, 1 << 16 | 1 << 8],
                "buffer_load_format_xyzw",
                false,
            ),
            (
                vec![0x38 << 26 | 0x01c << 18, 0x80 << 24 | 1 << 16 | 1 << 8],
                "buffer_store_dword",
                true,
            ),
            (
                vec![0x3A << 26 | 0x03 << 16, 0x0400_0000],
                "tbuffer_load_format_xyzw",
                true,
            ),
            (image(0x000, 1, 0).to_vec(), "image_load", false),
            (image(0x020, 1, 0).to_vec(), "image_sample", false),
            (image(0x047, 1, 0).to_vec(), "image_gather4_lz", false),
            (image(0x008, 1, 0).to_vec(), "image_store", true),
            (image(0x011, 1, 0).to_vec(), "image_atomic_add", true),
            (
                vec![0x3D << 26 | 0x02 << 18 | 4 << 6 | 2, 125 << 25],
                "s_load_dwordx4",
                false,
            ),
            (vec![sop1(S_MOV_B32, 4, int(0))], "s_mov_b32", false),
        ];
        for (words, name, expected) in cases {
            let i = inst(&words);
            assert_eq!(i.name(), name, "{words:#x?}");
            assert_eq!(alike_nowhere(&i), expected, "{name}");
        }
    }

    #[test]
    fn rule_valu_sources_guards_first_lane_and_compare_lane_bits() {
        let (p, st) = skeleton();
        let same = alike(true, true);
        let none = alike(false, true);
        let all_off = alike(true, false);
        let outer_off = alike(false, false);

        let mov = inst(&[vop1(V_MOV_B32, 1, v(0))]);
        assert_eq!(judged(&p, &st, &same, &mov, &[]), (true, true));
        assert_eq!(judged(&p, &st, &none, &mov, &[]), (false, false));
        assert_eq!(
            judged(&p, &st, &all_off, &mov, &[]),
            (true, true),
            "all does not matter here"
        );

        let exec_src = inst(&[vop1(V_MOV_B32, 2, EXEC_LO)]);
        assert_eq!(judged(&p, &st, &same, &exec_src, &[]), (false, false));
        let dpp = inst(&[vop1(V_MOV_B32, 2, 0xFA), 0xFF01_1103]);
        assert_eq!(judged(&p, &st, &same, &dpp, &[]), (false, false));
        let sdwa = inst(&[vop1(V_MOV_B32, 2, 0xF9), 0x0000_0001]);
        assert_eq!(judged(&p, &st, &same, &sdwa, &[]), (false, false));

        let first = inst(&[vop1(V_READFIRSTLANE_B32, 5, v(0))]);
        assert_eq!(first.name(), "v_readfirstlane_b32");
        assert_eq!(judged(&p, &st, &same, &first, &[]), (true, false));
        assert_eq!(
            judged(&p, &st, &none, &first, &[]),
            (true, false),
            "halves exchange where both stand"
        );
        assert_eq!(judged(&p, &st, &outer_off, &first, &[]), (false, false));
        assert_eq!(
            judged(&p, &st, &same, &first, &[NONE]),
            (false, false),
            "own read"
        );

        let readlane = inst(&vop3(0x360, 5, v(0), int(1)));
        assert_eq!(readlane.name(), "v_readlane_b32");
        assert_eq!(
            judged(&p, &st, &none, &readlane, &[]),
            (true, false),
            "all, whatever it reads"
        );
        assert_eq!(judged(&p, &st, &outer_off, &readlane, &[]), (false, false));

        let cmp = inst(&[vopc(V_CMP_EQ_U32, v(0), 0)]);
        assert_eq!(cmp.name(), "v_cmp_eq_u32");
        assert_eq!(judged(&p, &st, &same, &cmp, &[]), (true, true));
        assert_eq!(judged(&p, &st, &none, &cmp, &[]), (false, false));
        assert_eq!(judged(&p, &st, &all_off, &cmp, &[]), (true, true));
    }

    #[test]
    fn rule_guards_select_on_the_branch_condition_and_vec_loads_need_operands() {
        let (p, mut st) = skeleton();
        let same = alike(true, true);
        let mov = inst(&[vop1(V_MOV_B32, 1, v(0))]);
        let load = inst(&[0x38 << 26 | 0x00c << 18, 1 << 16 | 1 << 8]);
        assert_eq!(load.name(), "buffer_load_dword");
        let sample = inst(&[
            0x3C << 26 | 0x20 << 18 | 1 << 8 | 1 << 3,
            3 << 21 | 4 << 16 | 1 << 8,
        ]);
        assert_eq!(sample.name(), "image_sample");
        let store = inst(&[
            0x3C << 26 | 0x08 << 18 | 1 << 8 | 1 << 3,
            3 << 21 | 4 << 16 | 1 << 8,
        ]);
        assert_eq!(store.name(), "image_store");

        st.guards[0][0] = Some(Bool::TRUE);
        let guard_false = |_: &Alike, _: Bool, _: usize| false;
        let guard_true = |_: &Alike, _: Bool, _: usize| true;
        assert_eq!(
            rule(&p, &st, &same, 0, 0, &mov, &[], &guard_false),
            (false, true),
            "the guard gates numbers, not lane bits"
        );
        assert_eq!(
            rule(&p, &st, &same, 0, 0, &mov, &[], &guard_true),
            (true, true)
        );
        assert_eq!(
            rule(&p, &st, &same, 0, 0, &load, &[], &guard_false),
            (false, false)
        );
        assert_eq!(
            rule(&p, &st, &same, 0, 0, &load, &[], &guard_true),
            (true, false)
        );
        assert_eq!(
            rule(&p, &st, &same, 0, 0, &sample, &[], &guard_false),
            (false, false)
        );
        assert_eq!(
            rule(&p, &st, &same, 0, 0, &sample, &[], &guard_true),
            (true, false)
        );

        st.guards[0][0] = None;
        let none = alike(false, true);
        assert_eq!(judged(&p, &st, &same, &load, &[]), (true, false));
        assert_eq!(
            judged(&p, &st, &none, &load, &[]),
            (false, false),
            "the address and table are operands"
        );
        assert_eq!(judged(&p, &st, &same, &sample, &[]), (true, false));
        assert_eq!(judged(&p, &st, &none, &sample, &[]), (false, false));
        assert_eq!(
            judged(&p, &st, &same, &store, &[]),
            (false, false),
            "a store is alike nowhere"
        );
        let store_buf = inst(&[0x38 << 26 | 0x01c << 18, 0x80 << 24 | 1 << 16 | 1 << 8]);
        assert_eq!(judged(&p, &st, &same, &store_buf, &[]), (false, false));
    }

    #[test]
    fn rule_scalar_ops_masks_and_smem_follow_reads_and_all() {
        let (p, st) = skeleton();
        let same = alike(true, true);
        let none = alike(false, true);
        let all_off = alike(true, false);

        let mov = inst(&[sop1(S_MOV_B32, 4, 0)]);
        assert_eq!(mov.name(), "s_mov_b32");
        assert_eq!(judged(&p, &st, &same, &mov, &[]), (true, false));
        assert_eq!(judged(&p, &st, &none, &mov, &[]), (false, false));

        let and_mask = inst(&[sop2(S_AND_B64, 4, VCC, EXEC_LO)]);
        assert_eq!(and_mask.name(), "s_and_b64");

        let exec_write = inst(&[sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0)]);
        assert_eq!(exec_write.name(), "s_or_b64");
        assert_eq!(
            judged(&p, &st, &same, &exec_write, &[]),
            (true, false),
            "mask operation: all"
        );
        assert_eq!(judged(&p, &st, &all_off, &exec_write, &[]), (false, false));
        assert_eq!(
            judged(&p, &st, &none, &exec_write, &[]),
            (true, false),
            "all is true here"
        );

        let load = inst(&[0x3D << 26 | 0x02 << 18 | 4 << 6 | 2, 125 << 25]);
        assert_eq!(load.name(), "s_load_dwordx4");
        assert_eq!(judged(&p, &st, &same, &load, &[]), (true, false));
        assert_eq!(judged(&p, &st, &none, &load, &[]), (false, false));

        let others = inst(&[0xBF80_0000 | 0x04 << 16]);
        assert_eq!(others.name(), "s_cbranch_scc0");
        assert_eq!(judged(&p, &st, &same, &others, &[]), (false, false));
    }

    #[test]
    fn branches_around_skips_regions_without_a_needed_block_or_left_together() {
        let words = [
            vopc(0xc4, int(0), 0),
            sop1(0x24, 0, VCC),
            0xBF80_0000 | 0x08 << 16 | 1,
            vop1(V_MOV_B32, 1, int(1)),
            S_ENDPGM,
        ];
        let p = crate::ir::build(&words_bytes(&words), true, 8).unwrap();
        let st = crate::structure::structure(&p).unwrap();
        let n = p.blocks.len();
        let mut a = Alike {
            same: HashSet::default(),
            def: HashMap::default(),
            loops: vec![],
            inside: (0..n).map(|_| vec![]).collect(),
            left_together: vec![],
            together: vec![false; n],
            regions: vec![
                (0, (0..n).map(|b| b == 0).collect()),
                (1, (0..n).map(|b| b == 1).collect()),
            ],
            all: vec![false; n],
            own: vec![],
        };
        assert_eq!(
            a.branches_around(&p, &st, &[]),
            Some(vec![]),
            "nothing needed"
        );
        assert_eq!(
            a.branches_around(&p, &st, &[n - 1]),
            Some(vec![]),
            "no region holds it"
        );
        a.together[0] = true;
        let mut wave = vec![None; n];
        wave[0] = Some(true);
        wave[1] = Some(true);
        let mut st2 = st;
        st2.wave_any = wave;
        assert_eq!(
            a.branches_around(&p, &st2, &[0]),
            Some(vec![]),
            "a region together is skipped"
        );
        assert_eq!(
            a.branches_around(&p, &st2, &[1]),
            Some(vec![1]),
            "a wide branch whose region holds the block"
        );
    }
}
