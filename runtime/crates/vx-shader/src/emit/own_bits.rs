//! Wave ORs that only steer a loop over each lane's own bits.
//!
//! The title's light loops are "scalarised": the lanes' light masks are ORed over the wave and
//! the wave walks the set bits of the result together, each lane working only where its own
//! mask has the bit:
//!
//! ```text
//! merged = WaveActiveBitOr(mask);            // over the lanes that run
//! while (merged != 0) {
//!     bit = firstbitlow(merged);
//!     if (mask & (1 << bit)) { ... }         // the body
//!     merged ^= 1 << bit;
//! }
//! ```
//!
//! A console wave64 program in two host waves of 32 cannot exchange the halves' ORs where not
//! every lane runs (a group barrier must be reached by every thread). It does not have to: as
//! one thread runs it, the loop visits the bits of `merged` in rising order and does something
//! only at the bits of the thread's own mask, so any `merged` that holds the thread's own bits
//! gives that thread the same run. The host wave's own OR is such a value.
//!
//! That holds only if the OR is used for nothing else, and if a round of the loop at a bit the
//! thread does not have leaves nothing behind. [`find`] proves both for each wave OR, with no
//! instruction sequence taken on trust:
//!
//! - the OR and what derives from it as "the bits still to visit" (copies, the loop's join, the
//!   first-lane read of it, the set less the visited bit) are read only by the loop's own
//!   steps: the test for an empty set, the lowest set bit, the removal of that bit, the test
//!   that ends the loop;
//! - the lane's test is its own bit of the very value that was ORed, and "the body" is what a
//!   lane only reaches with that test true in the same round;
//! - outside the body the loop has no side effect and no cross-lane step, writes nothing that
//!   is read after the loop or carried into a later round, and is left only by the test for
//!   "no bits left";
//! - no lane mask that depends on the test is used outside the round that made it.
//!
//! Anything else is refused there as before ("a wave reduction where not every lane runs") and
//! left to the forms of the program in which every lane runs that code (`emit`'s retries: the
//! skips left out, the branches around it taken wave-wide), where the halves do exchange.

use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use super::wave::{self, Op, Shape};
use crate::gfx10::{Fields, NULL, Operand};
use crate::ir::{EXEC, Exit, Inst, Program, Reg, Value};
use crate::structure::{Atom, Bool, LaneExit, Structured};

type Why = &'static str;

const USED: Why = "a wave OR used as data";
const NO_LOOP: Why = "a wave OR that steers no loop over its bits";
const SHAPE: Why = "a loop over a wave OR's bits of another shape";
const TEST: Why = "a loop over a wave OR's bits whose lanes do not test their own bit";
const LEAVES: Why = "a value of a round over a wave OR's bits that outlives the round";
const EFFECT: Why = "an effect in a loop over a wave OR's bits outside the lanes' own bits";
const CROSS: Why = "a cross-lane step in a loop over a wave OR's bits outside the lanes' own bits";
const EXIT: Why = "a loop over a wave OR's bits left another way";
const STALE: Why = "a lane's own-bit test used outside its round";
const MASK: Why = "a wave OR over a mask a running lane may be outside";

/// What [`find`] proved.
#[derive(Debug, Default)]
pub(super) struct OwnBits {
    /// Wave ORs (the values their sections leave) a host wave may take over its own lanes.
    pub totals: HashSet<Value>,
    /// VGPR values of those loops that every lane of a host wave holds alike (the bits still
    /// to visit): a first-lane read of one is the lane's own value.
    pub alike: HashSet<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum User {
    Inst(usize, usize),
    Phi(usize, usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arg {
    Val(Value),
    K(u32),
    Other,
}

struct Ctx<'a> {
    p: &'a Program,
    st: &'a Structured,
    users: HashMap<Value, Vec<User>>,
    /// The instruction writing each value.
    def: HashMap<Value, (usize, usize)>,
    /// Values an instruction reads, directly or through joins.
    live: HashSet<Value>,
    idom: Vec<usize>,
    sections: Vec<HashMap<usize, wave::Section>>,
}

/// The values instruction `i` of block `b` uses: what its operands read, without EXEC (lane
/// masks are followed as booleans) and without the old value of a VGPR it writes, which only
/// lanes outside a guard keep.
fn used(p: &Program, st: &Structured, b: usize, i: usize) -> Vec<Value> {
    let inst = &p.blocks[b].insts[i];
    let ops = crate::ir::operand_reads(p, inst);
    let guarded = st.guards[b][i].is_some();
    inst.reads
        .iter()
        .filter(|&&(r, _)| match r {
            Reg::S(c) if c == EXEC || c == EXEC + 1 => false,
            Reg::V(_) => ops.contains(&r) || guarded,
            _ => true,
        })
        .map(|r| r.1)
        .collect()
}

fn value(inst: &Inst, op: &Operand) -> Option<Value> {
    match *op {
        Operand::Scalar { code, .. } if code != NULL => inst.read(Reg::S(code)),
        Operand::Vector { reg, .. } => inst.read(Reg::V(reg)),
        _ => None,
    }
}

/// The sources of a scalar or unmodified vector operation.
fn args(inst: &Inst) -> Vec<Arg> {
    let src: &[Operand] = match &inst.fields {
        Fields::Sop { src, .. } => src,
        Fields::Valu(v)
            if v.dpp.is_none()
                && v.sdwa.is_none()
                && v.abs == 0
                && v.neg == 0
                && !v.clamp
                && v.omod == 0 =>
        {
            &v.src
        }
        _ => &[],
    };
    src.iter()
        .map(|o| match (value(inst, o), o) {
            (Some(v), _) => Arg::Val(v),
            (None, &Operand::Const(c)) => crate::resource::inline(c).map_or(Arg::Other, Arg::K),
            (None, &Operand::Literal(x)) => Arg::K(x),
            _ => Arg::Other,
        })
        .collect()
}

/// The other source of a two-source operation that reads `a`.
fn other(inst: &Inst, a: Value) -> Option<Arg> {
    match args(inst)[..] {
        [Arg::Val(x), o] if x == a => Some(o),
        [o, Arg::Val(x)] if x == a => Some(o),
        _ => None,
    }
}

/// The scalar (not SCC) or vector dword an instruction writes, if it writes one.
fn result(inst: &Inst) -> Option<Value> {
    let mut w = inst.writes.iter().filter(|w| w.0 != Reg::Scc);
    match (w.next(), w.next()) {
        (Some(&(_, v)), None) => Some(v),
        _ => None,
    }
}

/// The same test as `wave_local`'s and `Lower::inst`'s `effect`, and the messages a program
/// sends.
fn effect(inst: &Inst) -> bool {
    let name = inst.name();
    matches!(inst.fields, Fields::Exp { .. })
        || matches!(inst.fields, Fields::Flat { .. }) && !name.starts_with("global_load_")
        || name.contains("store")
        || name.contains("atomic")
        || matches!(inst.fields, Fields::Ds { .. })
            && !(name.starts_with("ds_read") || name.starts_with("ds_swizzle") || name.contains("permute"))
        || matches!(name, "s_barrier" | "s_sendmsg" | "s_sendmsghalt")
}

impl Ctx<'_> {
    fn new<'a>(p: &'a Program, st: &'a Structured) -> Ctx<'a> {
        let mut users: HashMap<Value, Vec<User>> = HashMap::default();
        let mut def = HashMap::default();
        let mut live: HashSet<Value> = HashSet::default();
        for (b, block) in p.blocks.iter().enumerate() {
            for (k, phi) in block.phis.iter().enumerate() {
                for &a in &phi.args {
                    users.entry(a).or_default().push(User::Phi(b, k));
                }
            }
            for (i, inst) in block.insts.iter().enumerate() {
                for v in used(p, st, b, i) {
                    users.entry(v).or_default().push(User::Inst(b, i));
                    live.insert(v);
                }
                for &(_, w) in &inst.writes {
                    def.insert(w, (b, i));
                }
            }
        }
        // through joins
        let mut changed = true;
        while changed {
            changed = false;
            for block in &p.blocks {
                for phi in &block.phis {
                    if live.contains(&phi.value) {
                        for &a in &phi.args {
                            changed |= live.insert(a);
                        }
                    }
                }
            }
        }
        let order = crate::ir::reverse_postorder(&p.blocks);
        let mut index = vec![usize::MAX; p.blocks.len()];
        for (n, &b) in order.iter().enumerate() {
            index[b] = n;
        }
        let idom = crate::ir::idoms(&p.blocks, &order, &index);
        let sections = (0..p.blocks.len()).map(|b| wave::sections(p, b)).collect();
        Ctx {
            p,
            st,
            users,
            def,
            live,
            idom,
            sections,
        }
    }

    fn inst(&self, u: (usize, usize)) -> &Inst {
        &self.p.blocks[u.0].insts[u.1]
    }

    fn at(&self, u: (usize, usize)) -> usize {
        self.inst(u).machine.offset
    }

    /// Whether block `a` dominates block `b`.
    fn dominates(&self, a: usize, mut b: usize) -> bool {
        loop {
            if a == b {
                return true;
            }
            let d = self.idom.get(b).copied().unwrap_or(usize::MAX);
            if d == b || d == usize::MAX {
                return false;
            }
            b = d;
        }
    }

    fn readers(&self, v: Value) -> Vec<(usize, usize)> {
        let mut out: Vec<(usize, usize)> = self
            .users
            .get(&v)
            .into_iter()
            .flatten()
            .filter_map(|u| match *u {
                User::Inst(b, i) => Some((b, i)),
                User::Phi(..) => None,
            })
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The joins reading `v` whose value something reads.
    fn joins(&self, v: Value) -> Vec<(usize, usize)> {
        let mut out: Vec<(usize, usize)> = self
            .users
            .get(&v)
            .into_iter()
            .flatten()
            .filter_map(|u| match *u {
                User::Phi(b, k) if self.live.contains(&self.p.blocks[b].phis[k].value) => Some((b, k)),
                _ => None,
            })
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The loop of header `h`: the blocks that reach one of its back edges without passing it.
    fn natural_loop(&self, h: usize) -> Vec<bool> {
        let mut inside = vec![false; self.p.blocks.len()];
        let mut work: Vec<usize> = self.p.blocks[h]
            .preds
            .iter()
            .copied()
            .filter(|&q| self.dominates(h, q))
            .collect();
        if work.is_empty() {
            return inside;
        }
        inside[h] = true;
        while let Some(b) = work.pop() {
            if inside[b] {
                continue;
            }
            inside[b] = true;
            work.extend(self.p.blocks[b].preds.iter().copied());
        }
        inside
    }

    /// Whether `b` holds only in lanes where `a` does.
    fn implied(&self, b: Bool, a: Atom, memo: &mut HashMap<Bool, bool>) -> bool {
        if b == Bool::FALSE {
            return true;
        }
        if let Some(&r) = memo.get(&b) {
            return r;
        }
        let r = match self.st.bools.node(b) {
            None => false,
            Some((x, lo, _)) if x == a => lo == Bool::FALSE,
            Some((_, lo, hi)) => self.implied(lo, a, memo) && self.implied(hi, a, memo),
        };
        memo.insert(b, r);
        r
    }

    /// The conditional branch reading `scc`, as (its place, the block it goes to when SCC is
    /// set, the other one).
    fn branch(&self, scc: Value) -> Option<((usize, usize), usize, usize)> {
        let [u] = self.readers(scc)[..] else {
            return None;
        };
        let Exit::Branch { taken, not_taken } = self.p.blocks[u.0].exit else {
            return None;
        };
        if u.1 + 1 != self.p.blocks[u.0].insts.len() {
            return None;
        }
        match self.inst(u).name() {
            "s_cbranch_scc1" => Some((u, taken, not_taken)),
            "s_cbranch_scc0" => Some((u, not_taken, taken)),
            _ => None,
        }
    }

    /// One wave OR `t` of `x` over the lanes of `mask`, left by a section of block `sb`: the
    /// VGPR values its loop keeps alike, or where and why it is not such a loop.
    fn site(&self, sb: usize, t: Value, x: Value, mask: Value) -> Result<Vec<Value>, (usize, Why)> {
        let p = self.p;
        let st = self.st;
        let n = p.blocks.len();
        let here = p.blocks[sb].offset;
        let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
        // every lane that runs the section is one of the lanes ORed
        let &mb = st.masks.get(&mask).ok_or((here, MASK))?;
        if st.bools.meet(&[(st.reach[sb], true), (mb, false)]) {
            return Err((here, MASK));
        }
        // ---- the bits still to visit, and the loop's own steps ----
        let mut rem: HashSet<Value> = [t].into_iter().collect();
        let mut pattern: HashSet<(usize, usize)> = HashSet::default();
        let mut alike: Vec<Value> = Vec::new();
        // an unguarded copy
        let copy = |u: (usize, usize)| -> Option<Value> {
            let i = self.inst(u);
            (matches!(i.name(), "v_mov_b32" | "s_mov_b32") && args(i).len() == 1 && st.guards[u.0][u.1].is_none())
                .then(|| result(i))
                .flatten()
        };
        let mut init = vec![t];
        // (SCC, whether it is set when the OR is empty)
        let mut zero: Option<(Value, bool)> = None;
        for u in self.readers(t) {
            let i = self.inst(u);
            let name = i.name();
            if matches!(name, "s_cmp_eq_u32" | "s_cmp_lg_u32" | "s_cmp_eq_i32" | "s_cmp_lg_i32")
                && other(i, t) == Some(Arg::K(0))
                && zero.is_none()
                && let Some(scc) = i.write(Reg::Scc)
            {
                zero = Some((scc, name.contains("_eq_")));
                rem.insert(scc);
            } else if let Some(w) = copy(u) {
                init.push(w);
                rem.insert(w);
                if matches!(i.writes[0].0, Reg::V(_)) {
                    alike.push(w);
                }
            } else {
                return Err((self.at(u), USED));
            }
            pattern.insert(u);
        }
        // the loop's join of them
        let mut join: Option<(usize, usize)> = None;
        for &v in &init {
            if v != t
                && let Some(&u) = self.readers(v).first()
            {
                return Err((self.at(u), USED));
            }
            for j in self.joins(v) {
                if join.is_some_and(|q| q != j) {
                    return Err((p.blocks[j.0].offset, USED));
                }
                join = Some(j);
            }
        }
        let (h, k) = join.ok_or((here, NO_LOOP))?;
        let phi = &p.blocks[h].phis[k];
        let r = phi.value;
        rem.insert(r);
        let head = p.blocks[h].offset;
        let lp = self.natural_loop(h);
        if !lp[h] || lp[sb] {
            return Err((head, NO_LOOP));
        }
        // the set as a scalar: the first lane's copy of it
        let cur = if matches!(phi.reg, Reg::V(_)) {
            alike.push(r);
            let [u] = self.readers(r)[..] else {
                return Err((head, USED));
            };
            let i = self.inst(u);
            if i.name() != "v_readfirstlane_b32" || args(i).len() != 1 || !lp[u.0] {
                return Err((self.at(u), USED));
            }
            pattern.insert(u);
            let c = result(i).ok_or((self.at(u), SHAPE))?;
            if !self.joins(r).is_empty() {
                return Err((head, USED));
            }
            c
        } else {
            r
        };
        rem.insert(cur);
        // its lowest bit, the set without it, the tests for "that was the last"
        let mut idx: Option<Value> = None;
        let mut next: Option<(Value, Value)> = None;
        // (SCC, whether it is set while bits remain)
        let mut more: Vec<(Value, bool)> = Vec::new();
        let mut bits: Vec<Value> = Vec::new();
        for u in self.readers(cur) {
            let i = self.inst(u);
            let name = i.name();
            if !lp[u.0] {
                return Err((self.at(u), USED));
            }
            match (name, &args(i)[..]) {
                ("s_ff1_i32_b32", [Arg::Val(_)]) if idx.is_none() => idx = result(i),
                ("s_xor_b32", _) | ("s_andn2_b32", [Arg::Val(_), Arg::Val(_)]) if next.is_none() => {
                    let bit = match (name, &args(i)[..]) {
                        ("s_andn2_b32", [Arg::Val(c), Arg::Val(b)]) if *c == cur && *b != cur => *b,
                        ("s_xor_b32", _) => match other(i, cur) {
                            Some(Arg::Val(b)) if b != cur => b,
                            _ => return Err((self.at(u), USED)),
                        },
                        _ => return Err((self.at(u), USED)),
                    };
                    let w = result(i).ok_or((self.at(u), SHAPE))?;
                    next = Some((w, bit));
                    bits.push(bit);
                    if let Some(scc) = i.write(Reg::Scc) {
                        more.push((scc, true));
                        rem.insert(scc);
                    }
                }
                ("s_cmp_eq_u32" | "s_cmp_lg_u32" | "s_cmp_eq_i32" | "s_cmp_lg_i32", _) => {
                    let (Some(Arg::Val(b)), Some(scc)) = (other(i, cur), i.write(Reg::Scc)) else {
                        return Err((self.at(u), USED));
                    };
                    bits.push(b);
                    more.push((scc, name.contains("_lg_")));
                    rem.insert(scc);
                }
                _ => return Err((self.at(u), USED)),
            }
            pattern.insert(u);
        }
        if cur != r && !self.joins(cur).is_empty() {
            return Err((head, USED));
        }
        let (Some(idx), Some((nx, bit))) = (idx, next) else {
            return Err((head, SHAPE));
        };
        if bits.iter().any(|&b| b != bit) {
            return Err((head, SHAPE));
        }
        // the bit: 1 shifted by the lowest set bit's number (a shift takes five bits of it)
        let made = |v: Value| self.def.get(&v).map(|&u| (u, self.inst(u)));
        let shifted = match made(bit) {
            Some((u, i)) if i.name() == "s_lshl_b32" && lp[u.0] => match args(i)[..] {
                [Arg::K(1), Arg::Val(sh)] => Some(sh),
                _ => None,
            },
            _ => None,
        };
        let by_idx = shifted.is_some_and(|sh| {
            sh == idx
                || made(sh).is_some_and(|(_, i)| i.name() == "s_and_b32" && other(i, idx) == Some(Arg::K(31)))
        });
        if !by_idx {
            return Err((head, SHAPE));
        }
        // the set less the bit: back into the join, or tested for empty
        rem.insert(nx);
        let mut nexts = vec![nx];
        for u in self.readers(nx) {
            let i = self.inst(u);
            let name = i.name();
            if matches!(name, "s_cmp_eq_u32" | "s_cmp_lg_u32" | "s_cmp_eq_i32" | "s_cmp_lg_i32")
                && other(i, nx) == Some(Arg::K(0))
                && let Some(scc) = i.write(Reg::Scc)
            {
                more.push((scc, name.contains("_lg_")));
                rem.insert(scc);
            } else if let Some(w) = copy(u) {
                nexts.push(w);
                rem.insert(w);
                if matches!(i.writes[0].0, Reg::V(_)) {
                    alike.push(w);
                }
            } else {
                return Err((self.at(u), USED));
            }
            pattern.insert(u);
        }
        for &v in &nexts {
            if v != nx
                && let Some(&u) = self.readers(v).first()
            {
                return Err((self.at(u), USED));
            }
            if self.joins(v).iter().any(|&j| j != (h, k)) {
                return Err((head, USED));
            }
        }
        for (q, a) in p.blocks[h].preds.iter().zip(&phi.args) {
            let ok = if lp[*q] { nexts.contains(a) } else { init.contains(a) };
            if !ok {
                return Err((head, SHAPE));
            }
        }
        // the loop goes on while bits remain and is left when none does
        let mut leaves: HashSet<usize> = HashSet::default();
        for &(scc, set_while_more) in &more {
            if !self.joins(scc).is_empty() {
                return Err((head, USED));
            }
            if self.readers(scc).is_empty() {
                continue;
            }
            let (u, set, clear) = self.branch(scc).ok_or((head, USED))?;
            let (on, out) = if set_while_more { (set, clear) } else { (clear, set) };
            if !lp[u.0] || !lp[on] || lp[out] {
                return Err((self.at(u), SHAPE));
            }
            leaves.insert(u.0);
            pattern.insert(u);
        }
        if leaves.is_empty() {
            return Err((head, SHAPE));
        }
        // "no bit at all" skips the loop; what lies between that test and the loop runs only
        // when there is one
        let mut pre = vec![false; n];
        if let Some((scc, set_when_empty)) = zero {
            if !self.joins(scc).is_empty() {
                return Err((here, USED));
            }
            if !self.readers(scc).is_empty() {
                let (u, set, clear) = self.branch(scc).ok_or((here, USED))?;
                let (none, some) = if set_when_empty { (set, clear) } else { (clear, set) };
                if none == some || lp[u.0] {
                    return Err((self.at(u), SHAPE));
                }
                if some != h {
                    if p.blocks[some].preds[..] != [u.0] || !self.dominates(some, h) {
                        return Err((self.at(u), SHAPE));
                    }
                    for b in 0..n {
                        pre[b] = self.dominates(some, b) && !self.dominates(h, b);
                    }
                    for b in (0..n).filter(|&b| pre[b]) {
                        let inside = match p.blocks[b].exit {
                            Exit::End | Exit::Indirect => false,
                            ref e => e.successors().iter().all(|&s| pre[s] || s == h),
                        };
                        if !inside {
                            return Err((p.blocks[b].offset, SHAPE));
                        }
                    }
                }
                pattern.insert(u);
            }
        }
        // ---- the lane's test of its own bit ----
        // (the atom of the compare, its block, its index)
        let mut tests: Vec<(Atom, usize, usize)> = Vec::new();
        for u in self.readers(bit) {
            let i = self.inst(u);
            if i.name() != "v_and_b32" || other(i, bit) != Some(Arg::Val(x)) || st.guards[u.0][u.1].is_some() {
                continue;
            }
            let Some(y) = result(i) else { continue };
            for c in self.readers(y) {
                let ci = self.inst(c);
                if matches!(
                    ci.name(),
                    "v_cmp_ne_u32" | "v_cmpx_ne_u32" | "v_cmp_lg_u32" | "v_cmpx_lg_u32" | "v_cmp_ne_i32" | "v_cmpx_ne_i32"
                        | "v_cmp_lg_i32" | "v_cmpx_lg_i32"
                ) && other(ci, y) == Some(Arg::K(0))
                    && lp[c.0]
                {
                    tests.extend(ci.writes.iter().map(|w| (Atom::Lane(w.1), c.0, c.1)));
                }
            }
        }
        if tests.is_empty() {
            return Err((head, TEST));
        }
        let mut memo: Vec<HashMap<Bool, bool>> = vec![HashMap::default(); tests.len()];
        // what a lane only reaches with its own bit set, in the round of that test
        let mut body_block = vec![false; n];
        for b in (0..n).filter(|&b| lp[b]) {
            body_block[b] = tests.iter().enumerate().any(|(j, &(a, tb, _))| {
                b != tb && self.dominates(tb, b) && self.implied(st.reach[b], a, &mut memo[j])
            });
        }
        let body_inst = |b: usize, i: usize, memo: &mut Vec<HashMap<Bool, bool>>| {
            body_block[b]
                || lp[b]
                    && st.guards[b][i].is_some_and(|g| {
                        tests.iter().enumerate().any(|(j, &(a, tb, ti))| {
                            (b == tb && i > ti || b != tb && self.dominates(tb, b)) && self.implied(g, a, &mut memo[j])
                        })
                    })
        };
        // ---- a round outside the body leaves nothing behind ----
        for b in (0..n).filter(|&b| lp[b] || pre[b]) {
            for (i, inst) in p.blocks[b].insts.iter().enumerate() {
                if lp[b] && body_inst(b, i, &mut memo) {
                    continue;
                }
                let u = (b, i);
                for &(reg, w) in &inst.writes {
                    if rem.contains(&w) || is_mask(w) || matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1) {
                        continue;
                    }
                    for user in self.users.get(&w).into_iter().flatten() {
                        let stays = match *user {
                            User::Inst(b2, _) => lp[b2] || pre[b2],
                            User::Phi(b2, k2) => {
                                body_block[b2] || !self.live.contains(&p.blocks[b2].phis[k2].value)
                            }
                        };
                        if !stays {
                            return Err((self.at(u), LEAVES));
                        }
                    }
                }
                if pattern.contains(&u) {
                    continue;
                }
                if effect(inst) {
                    return Err((self.at(u), EFFECT));
                }
                let name = inst.name();
                let cross = name.starts_with("ds_swizzle")
                    || name.contains("permute")
                    || name.starts_with("v_mbcnt")
                    || name.contains("lane")
                    || matches!(&inst.fields, Fields::Valu(v) if v.dpp.is_some())
                    || super::lower::reads_mask_as_data(st, inst)
                    || self.sections[b].iter().any(|(&s, sec)| i >= s && i <= sec.end);
                if cross {
                    return Err((self.at(u), CROSS));
                }
                if used(p, st, b, i).iter().any(|v| rem.contains(v)) {
                    return Err((self.at(u), USED));
                }
            }
            // left only by "no bits left"; the body may leave it as it likes
            if lp[b] && !body_block[b] {
                let ok = match p.blocks[b].exit {
                    Exit::End | Exit::Indirect => false,
                    ref e => leaves.contains(&b) || e.successors().iter().all(|&s| lp[s]),
                };
                if !ok {
                    return Err((p.blocks[b].offset, EXIT));
                }
            }
        }
        // ---- no mask that depends on the test outlives its round ----
        let mut dep: HashSet<Atom> = tests.iter().map(|t| t.0).collect();
        let mut changed = true;
        while changed {
            changed = false;
            for (&id, edges) in &st.phi_masks {
                if !dep.contains(&Atom::Phi(id))
                    && edges.iter().any(|&e| st.bools.support(e).iter().any(|a| dep.contains(a)))
                {
                    dep.insert(Atom::Phi(id));
                    changed = true;
                }
            }
        }
        let mut seen: HashMap<Bool, bool> = HashMap::default();
        let mut tainted = |b: Bool| -> bool {
            *seen
                .entry(b)
                .or_insert_with(|| st.bools.support(b).iter().any(|a| dep.contains(a)))
        };
        for b in 0..n {
            if lp[b] && tests.iter().any(|&(_, tb, _)| self.dominates(tb, b)) {
                continue;
            }
            let stale = st.guards[b].iter().flatten().any(|&g| tainted(g))
                || matches!(st.exits[b], LaneExit::Branch { when, .. } if tainted(when));
            if stale {
                return Err((p.blocks[b].offset, STALE));
            }
        }
        for (&v, &m) in &st.masks {
            if !tainted(m) {
                continue;
            }
            for user in self.users.get(&v).into_iter().flatten() {
                let outside = match *user {
                    User::Inst(b2, _) => !lp[b2],
                    User::Phi(b2, k2) => !lp[b2] && self.live.contains(&p.blocks[b2].phis[k2].value),
                };
                if outside {
                    return Err((head, STALE));
                }
            }
        }
        Ok(alike)
    }
}

/// The wave ORs of `p` that only steer a loop over each lane's own bits (see the module
/// notes).
pub(super) fn find(p: &Program, st: &Structured) -> OwnBits {
    let mut out = OwnBits::default();
    let mut ctx: Option<Ctx> = None;
    for b in 0..p.blocks.len() {
        let sections = wave::sections(p, b);
        let mut starts: Vec<_> = sections.keys().copied().collect();
        starts.sort_unstable();
        for s in starts {
            let sec = &sections[&s];
            let mut left: Vec<_> = sec.shapes.iter().collect();
            left.sort_unstable_by_key(|(v, _)| v.0);
            for (&t, &shape) in left {
                let Shape::Active(Op::Or, x, mask, 0) = shape else {
                    continue;
                };
                let ctx = ctx.get_or_insert_with(|| Ctx::new(p, st));
                // (values only the section itself reads are not results)
                let inside = |u: &User| matches!(*u, User::Inst(b2, i) if b2 == b && i > s && i < sec.end);
                if ctx.users.get(&t).is_none_or(|us| us.iter().all(inside)) {
                    continue;
                }
                if let Ok(alike) = ctx.site(b, t, x, mask) {
                    out.totals.insert(t);
                    out.alike.extend(alike);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx10::decode;
    use crate::ir::{VCC, build};
    use crate::structure::structure;

    fn bytes(ws: &[u32]) -> Vec<u8> {
        ws.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn sop2(op: u16, sdst: u8, src0: u8, src1: u8) -> u32 {
        (0x2 << 30)
            | (u32::from(op) << 23)
            | (u32::from(sdst) << 16)
            | (u32::from(src1) << 8)
            | u32::from(src0)
    }

    fn sop1(op: u16, sdst: u8, src0: u8) -> u32 {
        (0x17D << 23) | (u32::from(sdst) << 16) | (u32::from(op) << 8) | u32::from(src0)
    }

    fn sopc(op: u16, src0: u8, src1: u8) -> u32 {
        (0x17E << 23) | (u32::from(op) << 16) | (u32::from(src1) << 8) | u32::from(src0)
    }

    fn sopp(op: u16, imm: u16) -> u32 {
        (0x17F << 23) | (u32::from(op) << 16) | u32::from(imm)
    }

    fn smem(op: u16, sdst: u8, sbase: u8, soffset: u8, offset: i32) -> [u32; 2] {
        let w0 =
            (0x3D << 26) | (u32::from(op) << 18) | (u32::from(sdst) << 6) | u32::from(sbase >> 1);
        let w1 = (offset as u32 & 0x1F_FFFF) | (u32::from(soffset) << 25);
        [w0, w1]
    }

    fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        (0x3F << 25) | (u32::from(vdst) << 17) | (u32::from(op) << 9) | u32::from(src0)
    }

    fn vop2(op: u16, vdst: u8, src0: u16, vsrc1: u8) -> u32 {
        (u32::from(op) << 25) | (u32::from(vdst) << 17) | (u32::from(vsrc1) << 9) | u32::from(src0)
    }

    fn vopc(op: u16, src0: u16, vsrc1: u8) -> u32 {
        (0x3E << 25) | (u32::from(op) << 17) | (u32::from(vsrc1) << 9) | u32::from(src0)
    }

    fn ds(op: u16) -> [u32; 2] {
        [(0x36 << 26) | (u32::from(op) << 18), 0]
    }

    /// `segment`: 0 FLAT, 1 SCRATCH, 2 GLOBAL.
    fn flat(segment: u32, op: u16) -> [u32; 2] {
        [(0x37 << 26) | (u32::from(op) << 18) | (segment << 14), 0]
    }

    fn mubuf(op: u16) -> [u32; 2] {
        [(0x38 << 26) | (u32::from(op) << 18), 0]
    }

    fn mimg(op: u16) -> [u32; 2] {
        [(0x3C << 26) | (u32::from(op) << 18), 0]
    }

    fn exp() -> [u32; 2] {
        [0x3E << 26, 0]
    }

    /// One instruction with no register effects, for the predicates that only read its name and fields.
    fn bare(w: &[u32]) -> Inst {
        let mut all = w.to_vec();
        all.push(sopp(0x001, 0));
        let list = decode(&bytes(&all)).unwrap_or_else(|e| panic!("decode {w:08x?}: {e}"));
        assert!(list.len() >= 1, "decoded: {w:08x?}");
        let machine = list[0].clone();
        let fields = machine.fields(false);
        Inst {
            machine,
            fields,
            reads: Vec::new(),
            writes: Vec::new(),
        }
    }

    /// A wave32 program of `ws` followed by `s_endpgm`, built and structured.
    fn program(ws: &[u32]) -> (Program, Structured) {
        let mut all = ws.to_vec();
        all.push(sopp(0x001, 0));
        let p = build(&bytes(&all), false, 64).expect("ir::build");
        let st = structure(&p).expect("structure");
        (p, st)
    }

    fn valu(inst: &Inst) -> &crate::gfx10::Valu {
        match &inst.fields {
            Fields::Valu(v) => v,
            other => panic!("not a VALU instruction: {other:?}"),
        }
    }

    /// The value of `reg` as read by `inst`.
    fn read(inst: &Inst, reg: Reg) -> Value {
        inst.read(reg).expect("register read")
    }

    #[test]
    fn effect_names_every_kind_of_side_effect() {
        let cases: Vec<(&str, Vec<u32>, bool)> = vec![
            ("s_barrier", vec![sopp(0x00a, 0)], true),
            ("s_sendmsg", vec![sopp(0x010, 0)], true),
            ("s_sendmsghalt", vec![sopp(0x011, 0)], true),
            ("s_nop", vec![sopp(0x000, 0)], false),
            ("s_endpgm", vec![sopp(0x001, 0)], false),
            ("ds_write_b32", ds(0x00d).to_vec(), true),
            ("ds_add_u32", ds(0x000).to_vec(), true),
            ("ds_read_b32", ds(0x036).to_vec(), false),
            ("ds_swizzle_b32", ds(0x035).to_vec(), false),
            ("ds_bpermute_b32", ds(0x0b3).to_vec(), false),
            ("ds_permute_b32", ds(0x0b2).to_vec(), false),
            ("flat_load_dword", flat(0, 0x00c).to_vec(), true),
            ("flat_store_dword", flat(0, 0x01c).to_vec(), true),
            ("scratch_load_dword", flat(1, 0x00c).to_vec(), true),
            ("global_load_dword", flat(2, 0x00c).to_vec(), false),
            ("global_store_dword", flat(2, 0x01c).to_vec(), true),
            ("global_atomic_add", flat(2, 0x032).to_vec(), true),
            ("buffer_load_dword", mubuf(0x00c).to_vec(), false),
            ("buffer_store_dword", mubuf(0x01c).to_vec(), true),
            ("buffer_atomic_add", mubuf(0x032).to_vec(), true),
            ("image_load", mimg(0x000).to_vec(), false),
            ("image_store", mimg(0x008).to_vec(), true),
            ("image_sample", mimg(0x020).to_vec(), false),
            ("exp", exp().to_vec(), true),
            ("s_load_dword", smem(0x000, 0, 0, NULL, 0).to_vec(), false),
            (
                "s_buffer_load_dword",
                smem(0x008, 0, 0, NULL, 0).to_vec(),
                false,
            ),
            ("v_add_f32", vec![vop2(0x03, 0, 256 + 1, 2)], false),
            ("v_mov_b32", vec![vop1(0x001, 0, 256 + 1)], false),
            ("s_mov_b32", vec![sop1(0x003, 0, 1)], false),
            ("s_add_u32", vec![sop2(0x000, 0, 1, 2)], false),
            ("s_cmp_eq_i32", vec![sopc(0x000, 0, 1)], false),
            ("v_cmp_eq_f32", vec![vopc(0x002, 256 + 1, 2)], false),
        ];
        for (name, w, want) in cases {
            let inst = bare(&w);
            assert_eq!(inst.name(), name, "decoded {name}");
            assert_eq!(effect(&inst), want, "{name}");
        }
    }

    #[test]
    fn args_reads_operands_constants_and_literals() {
        let one = 0x3F80_0000u32;
        let mut ws = vec![
            vop2(0x03, 0, 256 + 1, 2),
            vop2(0x03, 3, 0xFF, 4),
            one,
            vop2(0x03, 5, 0x85, 6),
            vop2(0x03, 7, 125, 8),
            vop2(0x03, 9, 0xC1, 10),
            vop2(0x03, 11, 0xF2, 12),
            vop1(0x001, 13, 0xF9),
            0,
            vop1(0x001, 14, 0xFA),
            0,
            vop1(0x001, 15, 0xE9),
            0,
            sop2(0x000, 0, 1, 2),
            sop2(0x000, 0, 1, 0xFF),
            0x10,
            sop2(0x000, 0, 0x85, 2),
            sop1(0x003, 0, 125),
            sop1(0x003, 0, 0x85),
            sopc(0x000, 0, 1),
        ];
        ws.extend(smem(0x000, 0, 0, NULL, 0));
        ws.push(vop2(0x01, 16, 256 + 17, 18));
        let (p, _) = program(&ws);
        let insts = &p.blocks[0].insts;
        let names: Vec<&str> = insts.iter().map(|i| i.name()).collect();
        assert_eq!(
            names,
            [
                "v_add_f32",
                "v_add_f32",
                "v_add_f32",
                "v_add_f32",
                "v_add_f32",
                "v_add_f32",
                "v_mov_b32",
                "v_mov_b32",
                "v_mov_b32",
                "s_add_u32",
                "s_add_u32",
                "s_add_u32",
                "s_mov_b32",
                "s_mov_b32",
                "s_cmp_eq_i32",
                "s_load_dword",
                "v_cndmask_b32",
                "s_endpgm",
            ]
        );

        let plain = &insts[0];
        assert_eq!(
            args(plain),
            [
                Arg::Val(read(plain, Reg::V(1))),
                Arg::Val(read(plain, Reg::V(2)))
            ]
        );

        let literal = &insts[1];
        assert_eq!(
            args(literal),
            [Arg::K(one), Arg::Val(read(literal, Reg::V(4)))]
        );

        // Inline constants: 0x85 is 133, the integer 5; 0xC1 is 193, -1; 0xF2 is 242, 1.0f32.
        assert_eq!(
            args(&insts[2]),
            [Arg::K(5), Arg::Val(read(&insts[2], Reg::V(6)))]
        );
        assert_eq!(
            args(&insts[3]),
            [Arg::Other, Arg::Val(read(&insts[3], Reg::V(8)))]
        );
        assert_eq!(
            args(&insts[4]),
            [Arg::K(u32::MAX), Arg::Val(read(&insts[4], Reg::V(10)))]
        );
        assert_eq!(
            args(&insts[5]),
            [Arg::K(one), Arg::Val(read(&insts[5], Reg::V(12)))]
        );

        // SDWA, DPP16 and DPP8 take no plain arguments.
        assert!(valu(&insts[6]).sdwa.is_some());
        assert!(valu(&insts[7]).dpp.is_some());
        assert!(valu(&insts[8]).dpp.is_some());
        for i in 6..=8 {
            assert_eq!(args(&insts[i]), [], "{}", insts[i].name());
        }

        let add = &insts[9];
        assert_eq!(
            args(add),
            [
                Arg::Val(read(add, Reg::S(1))),
                Arg::Val(read(add, Reg::S(2)))
            ]
        );
        let lit = &insts[10];
        assert_eq!(args(lit), [Arg::Val(read(lit, Reg::S(1))), Arg::K(0x10)]);
        assert_eq!(
            args(&insts[11]),
            [Arg::K(5), Arg::Val(read(&insts[11], Reg::S(2)))]
        );
        assert_eq!(args(&insts[12]), [Arg::Other]);
        assert_eq!(args(&insts[13]), [Arg::K(5)]);
        let cmp = &insts[14];
        assert_eq!(
            args(cmp),
            [
                Arg::Val(read(cmp, Reg::S(0))),
                Arg::Val(read(cmp, Reg::S(1)))
            ]
        );
        assert_eq!(
            args(&insts[15]),
            [],
            "a buffer load takes no plain arguments"
        );

        // v_cndmask_b32 reads its implicit VCC as a third source.
        let sel = &insts[16];
        assert_eq!(
            args(sel),
            [
                Arg::Val(read(sel, Reg::V(17))),
                Arg::Val(read(sel, Reg::V(18))),
                Arg::Val(read(sel, Reg::S(VCC))),
            ]
        );

        // other: the second source when `a` is the first, and nothing for three sources.
        assert_eq!(
            other(plain, read(plain, Reg::V(1))),
            Some(Arg::Val(read(plain, Reg::V(2))))
        );
        assert_eq!(
            other(plain, read(plain, Reg::V(2))),
            Some(Arg::Val(read(plain, Reg::V(1))))
        );
        assert_eq!(other(plain, read(plain, Reg::V(0))), None);
        assert_eq!(other(literal, read(literal, Reg::V(4))), Some(Arg::K(one)));
        assert_eq!(
            other(add, read(add, Reg::S(1))),
            Some(Arg::Val(read(add, Reg::S(2))))
        );
        assert_eq!(other(lit, read(lit, Reg::S(1))), Some(Arg::K(0x10)));
        assert_eq!(other(sel, read(sel, Reg::V(17))), None);
        assert_eq!(other(&insts[6], read(&insts[6], Reg::V(0))), None);
        assert_eq!(
            other(&insts[3], read(&insts[3], Reg::V(8))),
            Some(Arg::Other)
        );
    }

    #[test]
    fn result_is_the_single_non_scc_write() {
        let mut ws = vec![
            vop2(0x03, 0, 256 + 1, 2),
            sop2(0x000, 0, 1, 2),
            sopc(0x000, 0, 1),
            sop2(0x00f, 0, 1, 2),
            sop1(0x003, 0, 1),
            sopp(0x00a, 0),
        ];
        ws.extend(smem(0x000, 0, 0, NULL, 0));
        ws.extend(smem(0x001, 0, 0, NULL, 0));
        let (p, _) = program(&ws);
        let insts = &p.blocks[0].insts;
        assert_eq!(
            insts.iter().map(|i| i.name()).collect::<Vec<_>>(),
            [
                "v_add_f32",
                "s_add_u32",
                "s_cmp_eq_i32",
                "s_and_b64",
                "s_mov_b32",
                "s_barrier",
                "s_load_dword",
                "s_load_dwordx2",
                "s_endpgm",
            ]
        );
        let v = &insts[0];
        assert_eq!(result(v), v.write(Reg::V(0)));
        // s_add_u32 writes its destination and SCC: the destination alone.
        let add = &insts[1];
        assert!(add.writes.iter().any(|w| w.0 == Reg::Scc));
        assert_eq!(result(add), add.write(Reg::S(0)));
        // A compare writes only SCC.
        assert!(insts[2].writes.iter().all(|w| w.0 == Reg::Scc));
        assert_eq!(result(&insts[2]), None);
        // A 64-bit destination writes two dwords.
        assert_eq!(result(&insts[3]), None);
        assert_eq!(result(&insts[4]), insts[4].write(Reg::S(0)));
        // No destination at all.
        assert_eq!(result(&insts[5]), None);
        assert_eq!(result(&insts[6]), insts[6].write(Reg::S(0)));
        assert_eq!(result(&insts[7]), None);
    }

    #[test]
    fn used_drops_exec_and_the_old_destination() {
        let ws = vec![
            vop1(0x001, 0, 256 + 1),
            sop2(0x000, 0, 1, 2),
            sop1(0x004, 0, EXEC as u8),
            sop2(0x00f, 0, EXEC as u8, 1),
        ];
        let (p, st) = program(&ws);
        let insts = &p.blocks[0].insts;
        assert_eq!(
            insts.iter().map(|i| i.name()).collect::<Vec<_>>(),
            [
                "v_mov_b32",
                "s_add_u32",
                "s_mov_b64",
                "s_and_b64",
                "s_endpgm"
            ]
        );
        // The old value of v0 (kept for lanes outside EXEC) is not one of its operands.
        let mov = &insts[0];
        assert!(
            mov.reads.iter().any(|r| r.0 == Reg::V(0)),
            "the old destination: {:?}",
            mov.reads
        );
        assert_eq!(used(&p, &st, 0, 0), [read(mov, Reg::V(1))]);
        let add = &insts[1];
        assert_eq!(
            used(&p, &st, 0, 1),
            [read(add, Reg::S(1)), read(add, Reg::S(2))]
        );
        // Reading EXEC, alone or beside other sources, contributes no value.
        let to_exec = &insts[2];
        assert!(to_exec.reads.iter().any(|r| r.0 == Reg::S(EXEC)));
        assert_eq!(used(&p, &st, 0, 2), []);
        let and = &insts[3];
        assert_eq!(
            used(&p, &st, 0, 3),
            [read(and, Reg::S(1)), read(and, Reg::S(2))]
        );
    }

    #[test]
    fn find_finds_nothing_in_a_program_without_a_wave_or_loop() {
        let ws = vec![vop2(0x03, 0, 256 + 1, 2), sop2(0x000, 0, 1, 2)];
        let (p, st) = program(&ws);
        let own = find(&p, &st);
        assert!(own.totals.is_empty(), "{:?}", own.totals);
        assert!(own.alike.is_empty(), "{:?}", own.alike);
    }
}
