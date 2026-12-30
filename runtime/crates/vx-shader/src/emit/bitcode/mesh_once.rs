//! Mesh programs that write each of their outputs in one place (`REVIVE_MESH_OUTPUTS_ONCE`,
//! [`crate::emit::mesh_outputs_once`]).
//!
//! Ported and adapted from Xiaohu's `crates/xiaohu-shader/src/emit/bitcode/mesh_once.rs`
//! (GPL-3.0-or-later). That a mesh program which writes each output once needs far less group
//! memory on a Radeon is **cokko22**'s find (Heatwave, GPL-3.0-or-later); the pass that does it,
//! with its tests, is **gamingwithhomie**'s (larp pull request 1447, GPL-3.0-or-later). See
//! `CREDITS.md`.
//!
//! The host draws every primitive of the count it was given, so the lowering writes a lane's
//! primitive culled at the top and again where the program exports it, and an output the console
//! program exports in several places is written in each. Only a lane's last write counts. AMD's
//! compiler (`amdxc64.dll`) sends an output on straight from the lane's registers where the
//! program writes it in one place, at the lane's own index; an output with more writes is
//! gathered in group memory (LDS) and copied out at the end, and that memory is what keeps an
//! RDNA card from running more waves of a mesh program at a time.
//!
//! The pass leaves every output it can follow with one write:
//!
//! - of several writes one after another in a block, only the last stays (the others are
//!   overwritten before anything could tell);
//! - the writes of an output written in several blocks are taken out, what they wrote is
//!   carried along the program's ways as values (phis where ways meet), together with whether
//!   one of them was reached, and the output is written once, at the end, by the lanes a write
//!   had reached.
//!
//! Unlike the pass it is ported from, this one makes no use of what the host does with an
//! output nothing wrote, nor of the counts: a lane writes at the end exactly the outputs it
//! wrote before, each with what its last write gave it, at its own index. A lane that wrote
//! nothing still writes nothing, and a way that ends before any of the writes ends as it did.
//! So the outputs and the counts are the same bit for bit, for every lane of every wave,
//! whatever the wave size (`REVIVE_MESH_WAVE32`) and however the counts reach the lanes (a
//! broadcast through group memory included). Where every write of an output stands under one
//! test (the lowering's `lane < count`), that test itself guards the write at the end; a write
//! every lane passes needs no guard.
//!
//! It runs last, on the program as it is written ([`crate::emit::shader::Shader::finish`]), and
//! only moves output writes: every other instruction, the float operations and their flags
//! among them, is the one the translation has without it.
//!
//! Outputs are each lane's own and no lane reads them, so where they stand among barriers and
//! the program's own memory accesses makes no difference. That holds only while every write is
//! at the writing lane's own index: a single write at any other index (a lane that also writes
//! `lane + 32` for a second wave, a loop over several indices, an index read from data) could
//! be of any lane's output, and the whole program is then left exactly as it is. So is one
//! whose counts are set more than once, in a loop, or not ahead of every write taken out, and
//! one with a return that the writes reach on one way and that is reached without the counts on
//! another. A program left alone is not touched at all: no block, instruction or constant is
//! made before the pass knows it can go through.

use std::collections::BTreeMap;
use std::ops::Range;

use super::{FxHashMap, Module, Op, Term, TypeDef, V, successors};

const FLAT_THREAD_ID: i64 = 96;
const SET_COUNTS: i64 = 168;
const EMIT_INDICES: i64 = 169;
const STORE_VERTEX: i64 = 171;
const STORE_PRIMITIVE: i64 = 172;

/// Which output a call writes: its opcode, then the signature element, row and column (0 for a
/// primitive's indices).
type Slot = (i64, i64, i64, i64);

/// The values of one write; those past the call's own repeat its first.
type Values = [V; 3];

/// An output written in several places.
struct Output {
    /// The call, as its first write has it.
    func: u32,
    args: Vec<V>,
    /// Where in `args` the values and the lane's index are.
    values: Range<usize>,
    index: usize,
    /// The writes: block and instruction, in the order of the blocks.
    writes: Vec<(usize, u32)>,
    /// Every write is a call of `func`.
    alike: bool,
}

/// The program's blocks as [`Module::analyze`] gives them, and what the pass needs of them.
struct Ways {
    rpo: Vec<usize>,
    preds: Vec<Vec<usize>>,
    idom: Vec<usize>,
    /// The block the counts are set in, and the blocks behind it on every way to them.
    top: usize,
    under: Vec<bool>,
    /// Where another way comes in beside a block's own (its dominance frontier).
    frontier: Vec<Vec<usize>>,
    /// The returns the writes taken out reach, and the block that follows them all.
    ends: Vec<usize>,
    end: usize,
}

impl Ways {
    /// Whether every way to `b` passes `a` (`a` itself included).
    fn dominates(&self, a: usize, mut b: usize) -> bool {
        loop {
            if a == b {
                return true;
            }
            if b == 0 {
                return false;
            }
            b = self.idom[b];
        }
    }

    /// The blocks, among those behind the counts, where the ways from `blocks` meet other ways.
    fn meets(&self, blocks: &[usize]) -> Vec<bool> {
        let mut meets = vec![false; self.under.len()];
        let mut work = blocks.to_vec();
        while let Some(b) = work.pop() {
            for &f in &self.frontier[b] {
                if self.under[f] && !std::mem::replace(&mut meets[f], true) {
                    work.push(f);
                }
            }
        }
        meets
    }
}

impl Output {
    fn of(&self, args: &[V]) -> Values {
        let given = &args[self.values.clone()];
        std::array::from_fn(|k| given.get(k).copied().unwrap_or(given[0]))
    }

    /// The blocks with a write, each once, in the order of the blocks.
    fn blocks(&self) -> Vec<usize> {
        let mut all: Vec<usize> = self.writes.iter().map(|w| w.0).collect();
        all.dedup();
        all
    }
}

/// The opcode of the mesh output call the `dx.op` function `name` makes, if it is one.
fn mesh_output_op(name: &str) -> Option<i64> {
    match name.strip_prefix("dx.op.")?.split('.').next()? {
        "setMeshOutputCounts" => Some(SET_COUNTS),
        "emitIndices" => Some(EMIT_INDICES),
        "storeVertexOutput" => Some(STORE_VERTEX),
        "storePrimitiveOutput" => Some(STORE_PRIMITIVE),
        _ => None,
    }
}

impl Module {
    /// Leaves every output of this mesh program with one write (see the module notes); the
    /// writes that took out, 0 for a program left exactly as it was.
    pub(in crate::emit) fn write_mesh_outputs_once(&mut self) -> usize {
        let (rpo, preds, idom) = self.analyze();
        let mut counts = None;
        let mut outputs = BTreeMap::<Slot, Output>::new();
        for &b in &rpo {
            for (at, &i) in self.blocks[b].body.iter().enumerate() {
                let Op::Call(func, args) = &self.insts[i as usize].op else { continue };
                let k = |n: usize| args.get(n).and_then(|&a| self.int_value(a));
                let code = k(0).filter(|c| matches!(*c, SET_COUNTS | EMIT_INDICES | STORE_VERTEX | STORE_PRIMITIVE));
                if code != mesh_output_op(&self.funcs[*func as usize].name) {
                    return 0; // (a call that is not what its opcode says)
                }
                let (slot, values, index) = match code {
                    None => continue,
                    Some(SET_COUNTS) => {
                        if counts.replace((b, at)).is_some() {
                            return 0;
                        }
                        continue;
                    }
                    Some(EMIT_INDICES) if args.len() == 5 => ((EMIT_INDICES, 0, 0, 0), 2..5, 1),
                    Some(code) if code != EMIT_INDICES && args.len() == 6 => {
                        let (Some(id), Some(row), Some(col)) = (k(1), k(2), k(3)) else { return 0 };
                        ((code, id, row, col), 4..5, 5)
                    }
                    Some(_) => return 0,
                };
                // (A write at another lane's index could be of any output.)
                if !self.is_lane_index(args[index]) {
                    return 0;
                }
                let output = outputs.entry(slot).or_insert_with(|| Output {
                    func: *func,
                    args: args.clone(),
                    values,
                    index,
                    writes: Vec::new(),
                    alike: true,
                });
                output.alike &= output.func == *func;
                output.writes.push((b, i));
            }
        }
        let Some((top, at)) = counts else { return 0 };
        outputs.retain(|_, o| o.alike && o.writes.len() > 1 && self.is_words(&o.args[o.values.clone()]));
        if outputs.is_empty() {
            return 0;
        }

        let mut under = vec![false; self.blocks.len()];
        for &b in &rpo {
            under[b] = b == top || (b != 0 && under[idom[b]]);
        }
        let written = outputs.values().flat_map(|o| &o.writes);
        if written.clone().any(|&(b, i)| {
            !under[b] || (b == top && self.blocks[b].body.iter().position(|&x| x == i) < Some(at))
        }) {
            return 0;
        }
        if self.flood(successors(self.blocks[top].term).to_vec())[top] {
            return 0; // (counts set in a loop)
        }
        // The outputs written in several blocks, which are written at the end: every return
        // their writes reach is an end. (One whose writes reach no return keeps them.)
        let mut is_end = vec![false; self.blocks.len()];
        let mut spread = Vec::new();
        for (slot, output) in &outputs {
            let blocks = output.blocks();
            if blocks.len() < 2 {
                continue;
            }
            let reached = self.flood(blocks);
            let returns = |b: usize| reached[b] && matches!(self.blocks[b].term, Some(Term::Ret));
            if rpo.iter().any(|&b| returns(b)) {
                rpo.iter().filter(|&&b| returns(b)).for_each(|&b| is_end[b] = true);
                spread.push(*slot);
            }
        }
        let ends: Vec<usize> = rpo.iter().copied().filter(|&b| is_end[b]).collect();
        if ends.iter().any(|&b| !under[b]) {
            return 0;
        }

        // From here on the program changes.
        let mut taken = 0;
        for output in outputs.values_mut() {
            let all = std::mem::take(&mut output.writes);
            for (n, &(b, i)) in all.iter().enumerate() {
                if all.get(n + 1).is_some_and(|next| next.0 == b) {
                    self.blocks[b].body.retain(|&x| x != i);
                    taken += 1;
                } else {
                    output.writes.push((b, i));
                }
            }
        }
        if spread.is_empty() {
            return taken;
        }

        let mut frontier = vec![Vec::new(); self.blocks.len()];
        for &b in rpo.iter().filter(|&&b| preds[b].len() > 1) {
            for &p in &preds[b] {
                let mut up = p;
                while up != idom[b] {
                    if frontier[up].last() != Some(&b) {
                        frontier[up].push(b);
                    }
                    up = idom[up];
                }
            }
        }
        let end = self.new_block();
        let ways = Ways { rpo, preds, idom, top, under, frontier, ends, end };

        // What each output holds at the end, and whether a write of it was reached: that once
        // for all the outputs written in the same blocks.
        let (mut flags, mut joins) = (Vec::new(), Vec::new());
        let mut reached = BTreeMap::<Vec<usize>, V>::new();
        let mut finals = Vec::with_capacity(spread.len());
        for slot in &spread {
            let output = &outputs[slot];
            let blocks = output.blocks();
            let meets = ways.meets(&blocks);
            let held = self.values_at_end(output, &meets, &ways, &mut joins);
            let written = match reached.get(&blocks) {
                Some(&written) => written,
                None => {
                    let written = self.written_at_end(&blocks, &meets, &ways, &mut flags);
                    reached.insert(blocks, written);
                    written
                }
            };
            finals.push((written, held));
        }
        let made = self.made_in();
        let same_flag = self.settle(&flags, true, &ways, &made);
        let same_value = self.settle(&joins, false, &ways, &made);
        for &b in &ways.ends {
            self.blocks[b].term = Some(Term::Br(end));
        }
        for slot in &spread {
            let output = &outputs[slot];
            for &(b, i) in &output.writes {
                self.blocks[b].body.retain(|&x| x != i);
            }
            taken += output.writes.len() - 1;
        }

        // The lane's index: the writes' own where it is on every way here, else anew.
        let first = &outputs[&spread[0]];
        let own = first.args[first.index];
        let lane = if self.reaches(own, end, &ways, &made) {
            own
        } else {
            let V::Inst(index) = own else { unreachable!("a lane index is a call") };
            let Op::Call(f, args) = self.insts[index as usize].op.clone() else {
                unreachable!("a lane index is a call")
            };
            self.call(end, V::Func(f), args)
        };
        // The outputs every lane wrote first, then those of each test in turn.
        let always = self.bool(true);
        let mut groups: Vec<(V, Vec<usize>)> = Vec::new();
        for (n, &(written, _)) in finals.iter().enumerate() {
            let written = same_flag.get(&written).copied().unwrap_or(written);
            match groups.iter_mut().find(|g| g.0 == written) {
                Some(group) => group.1.push(n),
                None => groups.push((written, vec![n])),
            }
        }
        groups.sort_by_key(|g| g.0 != always);
        let mut cur = end;
        for (written, members) in groups {
            let place = if written == always {
                cur
            } else {
                let (write, next) = (self.new_block(), self.new_block());
                self.blocks[cur].term = Some(Term::CondBr(written, write, next));
                self.blocks[write].term = Some(Term::Br(next));
                cur = next;
                write
            };
            for n in members {
                let output = &outputs[&spread[n]];
                let mut args = output.args.clone();
                for (arg, held) in args[output.values.clone()].iter_mut().zip(finals[n].1) {
                    *arg = same_value.get(&held).copied().unwrap_or(held);
                }
                args[output.index] = lane;
                self.call(place, V::Func(output.func), args);
            }
        }
        self.blocks[cur].term = Some(Term::Ret);
        taken
    }

    /// Whether a lane reached a write in one of `blocks` when it comes to the end: an `i1`, with
    /// the phis that takes, each noted in `flags` with its block.
    fn written_at_end(
        &mut self,
        blocks: &[usize],
        meets: &[bool],
        ways: &Ways,
        flags: &mut Vec<(usize, V)>,
    ) -> V {
        let (yes, no, i1) = (self.bool(true), self.bool(false), self.int(1));
        let mut out: Vec<Option<V>> = vec![None; ways.under.len()];
        let mut phis = Vec::new();
        for &b in ways.rpo.iter().filter(|&&b| ways.under[b]) {
            let start = if b == ways.top {
                no
            } else if meets[b] {
                let phi = self.phi(b, i1);
                phis.push((b, phi));
                phi
            } else {
                out[ways.idom[b]].expect("a block's dominator comes before it")
            };
            out[b] = Some(if blocks.contains(&b) { yes } else { start });
        }
        let from = |out: &[Option<V>], p: usize| out[p].expect("the ways in are behind the counts too");
        for &(b, phi) in &phis {
            self.set_phi(phi, ways.preds[b].iter().map(|&p| (from(&out, p), p)).collect());
        }
        flags.extend(phis);
        if let [only] = ways.ends[..] {
            return from(&out, only);
        }
        let phi = self.phi(ways.end, i1);
        self.set_phi(phi, ways.ends.iter().map(|&p| (from(&out, p), p)).collect());
        flags.push((ways.end, phi));
        phi
    }

    /// What `output` holds when a lane comes to the end, with the phis that takes, each noted
    /// in `joins` with its block. (Where no write was reached it is 0, which no lane writes:
    /// [`Self::written_at_end`].)
    fn values_at_end(
        &mut self,
        output: &Output,
        meets: &[bool],
        ways: &Ways,
        joins: &mut Vec<(usize, V)>,
    ) -> Values {
        let len = output.values.len();
        let mut last = vec![None; ways.under.len()];
        for &(b, i) in &output.writes {
            let Op::Call(_, args) = &self.insts[i as usize].op else { unreachable!("a write is a call") };
            last[b] = Some(output.of(args));
        }
        let zero = self.zero_like(output.args[output.values.start]);
        let mut out: Vec<Option<Values>> = vec![None; ways.under.len()];
        let mut phis = Vec::new();
        for &b in ways.rpo.iter().filter(|&&b| ways.under[b]) {
            let start = if b == ways.top {
                [zero; 3]
            } else if meets[b] {
                let own = self.joined(b, len, &[zero; 3], |_| Vec::new());
                phis.push((b, own));
                own
            } else {
                out[ways.idom[b]].expect("a block's dominator comes before it")
            };
            out[b] = Some(last[b].unwrap_or(start));
        }
        let from = |out: &[Option<Values>], p: usize| out[p].expect("the ways in are behind the counts too");
        for &(b, own) in &phis {
            for (k, &phi) in own.iter().enumerate().take(len) {
                self.set_phi(phi, ways.preds[b].iter().map(|&p| (from(&out, p)[k], p)).collect());
            }
        }
        let mut held = from(&out, ways.ends[0]);
        if ways.ends.len() > 1 {
            let incoming = |k: usize| ways.ends.iter().map(|&b| (from(&out, b)[k], b)).collect();
            held = self.joined(ways.end, len, &held, incoming);
            phis.push((ways.end, held));
        }
        joins.extend(phis.iter().flat_map(|&(b, own)| own.into_iter().take(len).map(move |phi| (b, phi))));
        held
    }

    /// Of `phis` (each with its block), those that hold just what one value in reach of them
    /// holds, with that value; for `flags`, also a branch's own condition where the ways in are
    /// the two sides of it (the lowering's `lane < count` around each write). They are taken out
    /// of their blocks, and the phis left name the values in their place.
    fn settle(&mut self, phis: &[(usize, V)], flags: bool, ways: &Ways, made: &[usize]) -> FxHashMap<V, V> {
        let mut same = FxHashMap::<V, V>::default();
        let resolve = |same: &FxHashMap<V, V>, mut v: V| {
            while let Some(&to) = same.get(&v) {
                v = to;
            }
            v
        };
        let incoming = |m: &Module, same: &FxHashMap<V, V>, phi: V| -> Vec<(V, usize)> {
            let V::Inst(i) = phi else { unreachable!("a phi") };
            let Op::Phi(all) = &m.insts[i as usize].op else { unreachable!("a phi") };
            all.iter().map(|&(v, from)| (resolve(same, v), from)).collect()
        };
        loop {
            let mut changed = false;
            for &(block, phi) in phis {
                if same.contains_key(&phi) {
                    continue;
                }
                let all = incoming(self, &same, phi);
                if let Some(one) = self.one_value(block, phi, &all, flags, ways, made) {
                    same.insert(phi, one);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        for &(block, phi) in phis {
            let V::Inst(i) = phi else { unreachable!("a phi") };
            if same.contains_key(&phi) {
                self.blocks[block].phis.retain(|&x| x != i);
            } else {
                let all = incoming(self, &same, phi);
                self.set_phi(phi, all);
            }
        }
        let all: Vec<V> = same.keys().copied().collect();
        for phi in all {
            let to = resolve(&same, phi);
            same.insert(phi, to);
        }
        same
    }

    /// The value that is what `phi` of `block` holds on every way in, if there is one in reach
    /// of the block: each of `incoming` is that value or the phi itself (a way round a loop,
    /// on which neither changes) or, for a flag (`flags`), a constant that the value is known
    /// to be on that way ([`Self::holds_on_edge`]).
    fn one_value(
        &self,
        block: usize,
        phi: V,
        incoming: &[(V, usize)],
        flags: bool,
        ways: &Ways,
        made: &[usize],
    ) -> Option<V> {
        let mut candidates: Vec<V> = Vec::new();
        let mut add = |v: V| {
            if v != phi && !candidates.contains(&v) {
                candidates.push(v);
            }
        };
        incoming.iter().for_each(|&(v, _)| add(v));
        for &(_, from) in incoming.iter().filter(|_| flags) {
            if let Some(Term::CondBr(c, t, f)) = self.blocks[from].term
                && t != f
            {
                add(c);
            }
            if let Some((c, _)) = self.guard_of(from, None, ways) {
                add(c);
            }
        }
        candidates.into_iter().find(|&c| {
            self.reaches(c, block, ways, made)
                && incoming.iter().all(|&(v, from)| {
                    v == c
                        || v == phi
                        || (flags
                            && self
                                .int_value(v)
                                .is_some_and(|k| self.holds_on_edge(c, from, block, ways) == Some(k != 0)))
                })
        })
    }

    /// The nearest branch that every way to `b` takes one side of: its condition (`c` only, if
    /// given) and whether that side is the one taken when it holds. A block with one way in,
    /// from a branch with two different sides, is run only by the lanes that took its side;
    /// so are the blocks behind it on every way to them, and the condition is not computed
    /// anew between there and them.
    fn guard_of(&self, mut b: usize, c: Option<V>, ways: &Ways) -> Option<(V, bool)> {
        while b != 0 {
            if let [q] = ways.preds[b][..]
                && let Some(Term::CondBr(x, t, f)) = self.blocks[q].term
                && t != f
                && c.is_none_or(|c| c == x)
            {
                return Some((x, b == t));
            }
            b = ways.idom[b];
        }
        None
    }

    /// What the condition `c` is known to be for a lane going from `from` to `to`, if anything.
    fn holds_on_edge(&self, c: V, from: usize, to: usize, ways: &Ways) -> Option<bool> {
        if let Some(Term::CondBr(x, t, f)) = self.blocks[from].term
            && x == c
            && t != f
        {
            return Some(to == t);
        }
        self.guard_of(from, Some(c), ways).map(|(_, side)| side)
    }

    /// Whether `v` can be read at the top of `block` (the end included): a constant, or a value
    /// made in a block on every way there (`made`: [`Self::made_in`]).
    fn reaches(&self, v: V, block: usize, ways: &Ways, made: &[usize]) -> bool {
        let V::Inst(i) = v else { return matches!(v, V::Const(_)) };
        let made = made[i as usize];
        if made == usize::MAX {
            false
        } else if block == ways.end {
            ways.ends.iter().all(|&e| ways.dominates(made, e))
        } else {
            made != block && ways.dominates(made, block)
        }
    }

    /// The block each instruction is in (`usize::MAX`: none).
    fn made_in(&self) -> Vec<usize> {
        let mut made = vec![usize::MAX; self.insts.len()];
        for (b, block) in self.blocks.iter().enumerate() {
            for &i in block.phis.iter().chain(&block.body) {
                made[i as usize] = b;
            }
        }
        made
    }

    /// `len` phis at the top of `block`, of the types of `like` and with the values `incoming`
    /// gives for each.
    fn joined(
        &mut self,
        block: usize,
        len: usize,
        like: &Values,
        incoming: impl Fn(usize) -> Vec<(V, usize)>,
    ) -> Values {
        let phis: Vec<V> = (0..len)
            .map(|k| {
                let ty = self.type_of(like[k]);
                let phi = self.phi(block, ty);
                self.set_phi(phi, incoming(k));
                phi
            })
            .collect();
        std::array::from_fn(|k| phis.get(k).copied().unwrap_or(phis[0]))
    }

    /// Whether `values` are all of one type that mesh outputs have here: `i32` or `f32`.
    fn is_words(&self, values: &[V]) -> bool {
        let ty = self.type_of(values[0]);
        matches!(self.types[ty.0 as usize], TypeDef::Int(32) | TypeDef::Float)
            && values.iter().all(|&v| self.type_of(v) == ty)
    }

    /// The zero of `v`'s type ([`Self::is_words`]).
    fn zero_like(&mut self, v: V) -> V {
        match self.types[self.type_of(v).0 as usize] {
            TypeDef::Float => self.f32(0),
            _ => self.i32(0),
        }
    }

    /// Whether `v` is the lane's index in its group.
    fn is_lane_index(&self, v: V) -> bool {
        let V::Inst(i) = v else { return false };
        matches!(&self.insts[i as usize].op, Op::Call(f, args)
            if self.funcs[*f as usize].name == "dx.op.flattenedThreadIdInGroup.i32"
                && args.len() == 1
                && self.int_value(args[0]) == Some(FLAT_THREAD_ID))
    }

    /// The blocks `from` and those they lead to.
    fn flood(&self, mut from: Vec<usize>) -> Vec<bool> {
        let mut seen = vec![false; self.blocks.len()];
        while let Some(b) = from.pop() {
            if !std::mem::replace(&mut seen[b], true) {
                from.extend(successors(self.blocks[b].term).iter());
            }
        }
        seen
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Bin, for_each_operand, pred};
    use super::*;
    use crate::emit::container::SigElement;
    use crate::emit::shader::{Mesh, Shader};
    use crate::emit::validator::Validator;
    use crate::emit::{with_mesh_outputs_once, with_undeclared_wave_size};

    const THREADS: u32 = 8;
    const GROUPS: i64 = 8;

    /// What the generated programs export in as many places as it comes: the indices, two columns
    /// of an integer vertex output, a primitive's output and a float vertex output.
    const SLOTS: [Slot; 5] = [
        (EMIT_INDICES, 0, 0, 0),
        (STORE_VERTEX, 1, 0, 0),
        (STORE_VERTEX, 1, 0, 1),
        (STORE_PRIMITIVE, 0, 0, 0),
        (STORE_VERTEX, 2, 0, 0),
    ];
    /// The float one of [`SLOTS`].
    const FLOAT: usize = 4;
    /// The floats written, as their bits: both zeros, a denormal and a NaN with a payload among
    /// them.
    const FLOATS: [u32; 6] = [0, 0x8000_0000, 0x3f80_0000, 0xc020_0000, 0x7fc0_1234, 1];

    type Memory = FxHashMap<i64, i64>;
    /// The counts a lane set, and of each output it wrote the index and the values of the last
    /// write.
    type Picture = (Option<(i64, i64)>, BTreeMap<Slot, Vec<i64>>);

    /// Every `setMeshOutputCounts`, `emitIndices`, `storeVertexOutput` and
    /// `storePrimitiveOutput` call `lane` of `group` reaches in `m`, in order, with the values of
    /// its arguments (the opcode first, a float constant as its bits). `lds` is the group's
    /// memory, by address.
    fn calls_in(m: &Module, lane: i64, group: i64, lds: &mut Memory) -> Vec<Vec<i64>> {
        let mut vals = FxHashMap::<u32, i64>::default();
        let get = |vals: &FxHashMap<u32, i64>, v: V| match v {
            V::Inst(i) => *vals.get(&i).unwrap_or_else(|| panic!("lane {lane} reads value {i} before it is made")),
            _ => m.int_value(v).or(m.float_bits(v).map(i64::from)).unwrap_or(0),
        };
        let mut out = Vec::new();
        let (mut b, mut prev) = (0usize, usize::MAX);
        for _ in 0..100_000 {
            let incoming: Vec<(u32, i64)> = m.blocks[b]
                .phis
                .iter()
                .map(|&p| {
                    let Op::Phi(inc) = &m.insts[p as usize].op else { unreachable!() };
                    let v = inc.iter().find(|(_, from)| *from == prev).map(|&(v, _)| v);
                    (p, get(&vals, v.unwrap_or_else(|| panic!("no value into block {b} from {prev}"))))
                })
                .collect();
            vals.extend(incoming);
            for &i in &m.blocks[b].body {
                let x = match &m.insts[i as usize].op {
                    Op::Bin(op, l, r, _) => {
                        let (l, r) = (get(&vals, *l) as u32, get(&vals, *r) as u32);
                        i64::from(match op {
                            Bin::Add => l.wrapping_add(r),
                            Bin::Sub => l.wrapping_sub(r),
                            Bin::Mul => l.wrapping_mul(r),
                            Bin::Shl => l.wrapping_shl(r),
                            Bin::LShr => l.wrapping_shr(r),
                            Bin::And => l & r,
                            Bin::Or => l | r,
                            Bin::Xor => l ^ r,
                            other => panic!("{other:?}"),
                        })
                    }
                    Op::Cmp(p, l, r) => {
                        let (l, r) = (get(&vals, *l) as u32, get(&vals, *r) as u32);
                        i64::from(match *p {
                            pred::EQ => l == r,
                            pred::NE => l != r,
                            pred::IUGT => l > r,
                            pred::IUGE => l >= r,
                            pred::IULT => l < r,
                            pred::IULE => l <= r,
                            other => panic!("compare {other}"),
                        })
                    }
                    Op::Select(c, t, f) => get(&vals, if get(&vals, *c) != 0 { *t } else { *f }),
                    Op::Gep(_, _, idx) => idx.last().map_or(0, |&v| get(&vals, v)),
                    Op::Load(ptr) => lds.get(&get(&vals, *ptr)).copied().unwrap_or(0),
                    Op::Store(ptr, v) => {
                        lds.insert(get(&vals, *ptr), get(&vals, *v));
                        0
                    }
                    Op::Call(_, args) => match args.first().and_then(|&a| m.int_value(a)) {
                        Some(94) => group,
                        Some(95 | FLAT_THREAD_ID) => lane,
                        Some(SET_COUNTS | EMIT_INDICES | STORE_VERTEX | STORE_PRIMITIVE) => {
                            out.push(args.iter().map(|&v| get(&vals, v)).collect());
                            0
                        }
                        _ => 0,
                    },
                    other => panic!("{other:?}"),
                };
                vals.insert(i, x);
            }
            prev = b;
            b = match m.blocks[b].term {
                Some(Term::Br(t)) => t,
                Some(Term::CondBr(c, t, f)) => {
                    if get(&vals, c) != 0 {
                        t
                    } else {
                        f
                    }
                }
                Some(Term::Ret) | None => return out,
            };
        }
        panic!("lane {lane} did not return");
    }

    /// What `lane` of `group` leaves behind it in `m` (the counts set once, and ahead of every
    /// write).
    fn picture(m: &Module, lane: i64, group: i64, lds: &mut Memory) -> Picture {
        let (mut counts, mut held) = (None, BTreeMap::new());
        for c in calls_in(m, lane, group, lds) {
            let (slot, last) = match c[0] {
                SET_COUNTS => {
                    assert!(held.is_empty(), "a write before the counts");
                    assert!(counts.replace((c[1], c[2])).is_none(), "counts set twice");
                    continue;
                }
                EMIT_INDICES => ((EMIT_INDICES, 0, 0, 0), c[1..5].to_vec()),
                code => ((code, c[1], c[2], c[3]), vec![c[5], c[4]]),
            };
            assert!(counts.is_some(), "a write before the counts");
            held.insert(slot, last);
        }
        (counts, held)
    }

    /// The pictures of every lane of `threads` in each group, the lanes of a group one after
    /// another over the same memory (lane 0 first: what it stores ahead of a barrier is there
    /// for the others).
    fn pictures(m: &Module, threads: u32) -> Vec<Picture> {
        let mut all = Vec::new();
        for group in 0..GROUPS {
            let mut lds = Memory::default();
            all.extend((0..i64::from(threads)).map(|lane| picture(m, lane, group, &mut lds)));
        }
        all
    }

    /// Every lane of every group sets the same counts in `after` as in `before` and ends with
    /// the same outputs written, each at the same index with the same bits; and in `after`
    /// nothing changed but what the pass says it changes.
    fn check_same(before: &Module, after: &Module, threads: u32, what: &str) {
        for (n, (was, now)) in pictures(before, threads).iter().zip(pictures(after, threads)).enumerate() {
            let (group, lane) = (n / threads as usize, n % threads as usize);
            assert_eq!(*was, now, "{what}, lane {lane}, group {group}");
        }
        well_formed(before, &format!("{what}, as it was"));
        well_formed(after, what);
        only_writes_moved(before, after, what);
    }

    /// That the code `m` reaches is in SSA form: every value made on every way to each of its
    /// uses, and a phi with one value for each way into its block.
    fn well_formed(m: &Module, what: &str) {
        let (rpo, preds, idom) = m.analyze();
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 {
                return false;
            }
            b = idom[b];
        };
        let mut made = FxHashMap::<u32, (usize, usize)>::default();
        for &b in &rpo {
            made.extend(m.blocks[b].phis.iter().map(|&i| (i, (b, 0))));
            made.extend(m.blocks[b].body.iter().enumerate().map(|(n, &i)| (i, (b, n + 1))));
        }
        // (`v` read in block `b` by its `n`th instruction, or at its end.)
        let read = |v: V, b: usize, n: usize| {
            let V::Inst(i) = v else { return };
            let &(at, k) = made.get(&i).unwrap_or_else(|| panic!("{what}: value {i} is read and never made"));
            assert!(if at == b { k < n } else { dominates(at, b) }, "{what}: value {i} of block {at} read in {b}");
        };
        for &b in &rpo {
            let block = &m.blocks[b];
            for &i in &block.phis {
                let Op::Phi(inc) = &m.insts[i as usize].op else { panic!("{what}: {i} is no phi") };
                let (mut from, mut ways): (Vec<usize>, _) = (inc.iter().map(|x| x.1).collect(), preds[b].clone());
                from.sort_unstable();
                ways.sort_unstable();
                assert_eq!(from, ways, "{what}: the ways into block {b}");
                inc.iter().for_each(|&(v, p)| read(v, p, usize::MAX));
            }
            for (n, &i) in block.body.iter().enumerate() {
                for_each_operand(&m.insts[i as usize].op, |v| read(v, b, n + 1));
            }
            if let Some(Term::CondBr(c, ..)) = block.term {
                read(c, b, usize::MAX);
            }
        }
    }

    fn is_write(m: &Module, i: u32) -> bool {
        matches!(&m.insts[i as usize].op, Op::Call(_, args)
            if matches!(m.int_value(args[0]), Some(EMIT_INDICES | STORE_VERTEX | STORE_PRIMITIVE)))
    }

    /// That `after` is `before` with output writes taken out of its blocks, phis added to them,
    /// and returns that go on to new blocks: every instruction of `before` is as it was (the
    /// float operations and their flags with it), in its block, in its order.
    fn only_writes_moved(before: &Module, after: &Module, what: &str) {
        for (i, was) in before.insts.iter().enumerate() {
            assert_eq!(format!("{:?}", after.insts[i]), format!("{was:?}"), "{what}: instruction {i}");
        }
        for (b, was) in before.blocks.iter().enumerate() {
            let now = &after.blocks[b];
            assert_eq!(now.phis[..was.phis.len()], was.phis[..], "{what}: the phis of block {b}");
            let (kept, gone): (Vec<u32>, Vec<u32>) = was.body.iter().partition(|i| now.body.contains(i));
            assert_eq!(now.body, kept, "{what}: block {b}");
            assert!(gone.iter().all(|&i| is_write(before, i)), "{what}: block {b} lost {gone:?}");
            match (was.term, now.term) {
                (Some(Term::Ret), Some(Term::Br(to))) => assert!(to >= before.blocks.len(), "{what}: block {b}"),
                (was, now) => assert_eq!(format!("{now:?}"), format!("{was:?}"), "{what}: the end of block {b}"),
            }
        }
    }

    /// The writes of each output in the code reached.
    fn places(m: &Module) -> BTreeMap<Slot, usize> {
        let mut all = BTreeMap::new();
        for (b, _) in m.reached().iter().enumerate().filter(|(_, r)| **r) {
            for &i in &m.blocks[b].body {
                let Op::Call(_, args) = &m.insts[i as usize].op else { continue };
                let k = |n: usize| m.int_value(args[n]).unwrap();
                match m.int_value(args[0]) {
                    Some(EMIT_INDICES) => *all.entry((EMIT_INDICES, 0, 0, 0)).or_default() += 1,
                    Some(code @ (STORE_VERTEX | STORE_PRIMITIVE)) => {
                        *all.entry((code, k(1), k(2), k(3))).or_default() += 1;
                    }
                    _ => {}
                }
            }
        }
        all
    }

    /// The phis of the code reached that hold a flag (an `i1`).
    fn flags_carried(m: &Module) -> usize {
        let reached = m.reached();
        let flag = |&&i: &&u32| matches!(m.types[m.insts[i as usize].ty.0 as usize], TypeDef::Int(1));
        (0..m.blocks.len()).filter(|&b| reached[b]).map(|b| m.blocks[b].phis.iter().filter(flag).count()).sum()
    }

    /// The block of the code reached that writes `slot` (its one write), and the test it stands
    /// under: the condition of the branch that alone leads to it, if one does.
    fn the_write(m: &Module, slot: Slot) -> (usize, Option<V>) {
        let (_, preds, _) = m.analyze();
        let reached = m.reached();
        let mut found = None;
        for b in (0..m.blocks.len()).filter(|&b| reached[b]) {
            for &i in &m.blocks[b].body {
                let Op::Call(_, args) = &m.insts[i as usize].op else { continue };
                let k = |n: usize| m.int_value(args[n]).unwrap();
                let own = match m.int_value(args[0]) {
                    Some(EMIT_INDICES) => (EMIT_INDICES, 0, 0, 0),
                    Some(code @ (STORE_VERTEX | STORE_PRIMITIVE)) => (code, k(1), k(2), k(3)),
                    _ => continue,
                };
                if own == slot {
                    assert!(found.replace(b).is_none(), "{slot:?} is written twice");
                }
            }
        }
        let b = found.expect("the output is written");
        let test = match preds[b][..] {
            [p] => match m.blocks[p].term {
                Some(Term::CondBr(c, t, f)) if t == b && f != b => Some(c),
                _ => None,
            },
            _ => None,
        };
        (b, test)
    }

    fn element(name: &str, kind: u8, comp: u8, row: u32, cols: u8) -> SigElement {
        SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp,
            interp: if comp == 9 { 0 } else { 1 },
            row: Some(row),
            col: 0,
            cols,
            usage: (1 << cols) - 1,
            half: false,
        }
    }

    /// A mesh program of `threads` lanes with the outputs of [`SLOTS`], nothing in it yet.
    fn mesh_of(threads: u32) -> Shader {
        let mut s = Shader::new(false);
        s.threads = Some([threads, 1, 1]);
        s.mesh = Some(Mesh { max_vertices: threads, max_primitives: threads, topology: 2 });
        s.outputs =
            vec![element("SV_Position", 3, 9, 0, 4), element("TEXCOORD", 0, 4, 1, 2), element("NORMAL", 0, 9, 2, 1)];
        s.prims = vec![element("COLOR", 0, 4, 0, 1)];
        s
    }

    /// A mesh program being made up, with every value from the lane's and the group's index.
    struct Gen {
        s: Shader,
        seed: u64,
        lane: V,
        counts: (V, V),
        /// Whether lanes past the counts are kept from writing.
        guarded: bool,
        /// The tests of the lane against the two counts, where every write of a program stands
        /// under the same one (as the clean-up leaves them); else each write has its own.
        tests: Option<(V, V)>,
        /// The writes made of each of [`SLOTS`].
        written: [usize; 5],
    }

    impl Gen {
        fn below(&mut self, n: u64) -> u64 {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 7;
            self.seed ^= self.seed << 17;
            (self.seed >> 11) % n
        }

        fn any(&mut self, vars: &[V]) -> V {
            if self.below(3) == 0 {
                let k = self.below(9) as u32;
                return self.s.m.i32(k);
            }
            vars[self.below(vars.len() as u64) as usize]
        }

        /// One of [`FLOATS`], or one of two by a test in `b`.
        fn float(&mut self, b: usize, vars: &[V]) -> V {
            let k = |g: &mut Self| {
                let bits = FLOATS[g.below(FLOATS.len() as u64) as usize];
                g.s.m.f32(bits)
            };
            let x = k(self);
            if self.below(3) != 0 {
                return x;
            }
            let (c, y) = (self.condition(b, vars), k(self));
            self.s.m.select(b, c, x, y)
        }

        fn condition(&mut self, b: usize, vars: &[V]) -> V {
            let (x, y) = (self.any(vars), self.any(vars));
            let p = [pred::EQ, pred::NE, pred::IULT, pred::IUGE][self.below(4) as usize];
            self.s.m.cmp(b, p, x, y)
        }

        /// A write of `SLOTS[slot]` from `b`, for the lanes below the count if the program
        /// keeps the others from writing; the block after it.
        fn write(&mut self, b: usize, slot: usize, values: Values) -> usize {
            self.written[slot] += 1;
            let (code, id, row, col) = SLOTS[slot];
            let vertex = code == STORE_VERTEX;
            let (at, next) = if self.guarded {
                let (at, next) = (self.s.m.new_block(), self.s.m.new_block());
                let within = match self.tests {
                    Some((v, p)) => [p, v][usize::from(vertex)],
                    None => {
                        let count = [self.counts.1, self.counts.0][usize::from(vertex)];
                        self.s.m.cmp(b, pred::IULT, self.lane, count)
                    }
                };
                self.s.m.terminate(b, Term::CondBr(within, at, next));
                self.s.m.terminate(at, Term::Br(next));
                (at, next)
            } else {
                (b, b)
            };
            let void = self.s.t.void;
            if code == EMIT_INDICES {
                let [x, y, z] = values;
                self.s.op(at, "emitIndices", Attr::NoUnwind, void, 169, &[self.lane, x, y, z]);
            } else {
                let name = match (vertex, slot == FLOAT) {
                    (true, true) => "storeVertexOutput.f32",
                    (true, false) => "storeVertexOutput.i32",
                    (false, _) => "storePrimitiveOutput.i32",
                };
                let (id, row, col) = (self.s.m.i32(id as u32), self.s.m.i32(row as u32), self.s.m.i8(col as u8));
                self.s.op(at, name, Attr::NoUnwind, void, code as u32, &[id, row, col, values[0], self.lane]);
            }
            next
        }

        /// A write of `SLOTS[slot]` from `b` of values made up there.
        fn write_any(&mut self, b: usize, slot: usize, vars: &[V]) -> usize {
            let values = if slot == FLOAT {
                [self.float(b, vars); 3]
            } else {
                std::array::from_fn(|_| self.any(vars))
            };
            self.write(b, slot, values)
        }

        /// Up to five statements from `b` on; the block they end in, if not all ways returned.
        fn statements(&mut self, mut b: usize, vars: &[V], depth: u32, leave: Option<usize>) -> Option<usize> {
            let mut vars = vars.to_vec();
            for _ in 0..=self.below(5) {
                match self.below(9) {
                    0..=2 => {
                        let slot = self.below(SLOTS.len() as u64) as usize;
                        b = self.write_any(b, slot, &vars);
                    }
                    3 => {
                        let (x, y) = (self.any(&vars), self.any(&vars));
                        let op = [Bin::Add, Bin::Xor, Bin::Mul, Bin::And][self.below(4) as usize];
                        vars.push(self.s.m.bin(b, op, x, y));
                    }
                    4 | 5 if depth < 3 => {
                        let (yes, no, join) = (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
                        let c = self.condition(b, &vars);
                        self.s.m.terminate(b, Term::CondBr(c, yes, no));
                        let mut ways = Vec::new();
                        for side in [yes, no] {
                            if let Some(end) = self.statements(side, &vars, depth + 1, leave) {
                                self.s.m.terminate(end, Term::Br(join));
                                let own = self.any(&vars);
                                ways.push((own, end));
                            }
                        }
                        if ways.is_empty() {
                            return None;
                        }
                        let i32t = self.s.t.i32;
                        let met = self.s.m.phi(join, i32t);
                        self.s.m.set_phi(met, ways);
                        vars.push(met);
                        b = join;
                    }
                    6 if depth < 2 => {
                        let (head, exit) = (self.s.m.new_block(), self.s.m.new_block());
                        self.s.m.terminate(b, Term::Br(head));
                        let i32t = self.s.t.i32;
                        let n = self.s.m.phi(head, i32t);
                        let (zero, one) = (self.s.m.i32(0), self.s.m.i32(1));
                        let mut inner = vars.clone();
                        inner.push(n);
                        let mut incoming = vec![(zero, b)];
                        if let Some(end) = self.statements(head, &inner, depth + 1, Some(exit)) {
                            let passes = 1 + self.below(4) as u32;
                            let passes = self.s.m.i32(passes);
                            let next = self.s.m.bin(end, Bin::Add, n, one);
                            let again = self.s.m.cmp(end, pred::IULT, next, passes);
                            self.s.m.terminate(end, Term::CondBr(again, head, exit));
                            incoming.push((next, end));
                        }
                        self.s.m.set_phi(n, incoming);
                        if !self.s.m.reached()[exit] {
                            self.s.m.terminate(exit, Term::Ret);
                            return None;
                        }
                        b = exit;
                    }
                    7 => {
                        let (gone, on) = (self.s.m.new_block(), self.s.m.new_block());
                        let c = self.condition(b, &vars);
                        self.s.m.terminate(b, Term::CondBr(c, gone, on));
                        self.s.m.terminate(gone, Term::Ret);
                        b = on;
                    }
                    8 if leave.is_some() => {
                        let on = self.s.m.new_block();
                        let c = self.condition(b, &vars);
                        self.s.m.terminate(b, Term::CondBr(c, leave.unwrap(), on));
                        b = on;
                    }
                    _ => {}
                }
            }
            if depth > 0 && self.below(9) == 0 {
                self.s.m.terminate(b, Term::Ret);
                return None;
            }
            Some(b)
        }
    }

    /// A made-up mesh program: counts known or computed, lanes past them kept from writing
    /// (each write under a test of its own, or all under one) or not, the primitive culled at
    /// the top as the lowering does it or not, then writes of [`SLOTS`] among branches, loops,
    /// breaks and returns. With it, whether every output has a write, as the validator asks.
    fn made_up(seed: u64) -> (Shader, bool) {
        let mut s = mesh_of(THREADS);
        let (mut b, i32t, void) = (s.entry, s.t.i32, s.t.void);
        let lane = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let zero = s.m.i32(0);
        let group = s.op(b, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero]);
        let mut g = Gen {
            s,
            seed: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            lane,
            counts: (zero, zero),
            guarded: false,
            tests: None,
            written: [0; 5],
        };
        let vars = [lane, group];
        if g.below(4) == 0 {
            let (gone, on) = (g.s.m.new_block(), g.s.m.new_block());
            let c = g.condition(b, &[group]);
            g.s.m.terminate(b, Term::CondBr(c, gone, on));
            g.s.m.terminate(gone, Term::Ret);
            b = on;
        }
        // (The fourth kind: counts below the group's lanes and nothing that keeps the lanes
        // past them from writing. What those lanes write is theirs to write all the same.)
        let kind = g.below(4);
        g.counts = match kind {
            0 => {
                let all = g.s.m.i32(THREADS);
                (all, all)
            }
            1 => (g.s.m.i32(5), g.s.m.i32(3)),
            _ => {
                let (k3, k7) = (g.s.m.i32(3), g.s.m.i32(7));
                let v = g.s.m.bin(b, Bin::And, group, k7);
                let p = g.s.m.bin(b, Bin::Mul, group, k3);
                (v, g.s.m.bin(b, Bin::And, p, k7))
            }
        };
        g.guarded = matches!(kind, 1 | 2);
        let (v, p) = g.counts;
        g.s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[v, p]);
        if g.guarded && g.below(2) == 0 {
            g.tests = Some((g.s.m.cmp(b, pred::IULT, lane, v), g.s.m.cmp(b, pred::IULT, lane, p)));
        }
        if g.guarded && g.below(3) == 0 {
            // An empty meshlet ends before any write.
            let (gone, on) = (g.s.m.new_block(), g.s.m.new_block());
            let empty = g.s.m.cmp(b, pred::EQ, v, zero);
            g.s.m.terminate(b, Term::CondBr(empty, gone, on));
            g.s.m.terminate(gone, Term::Ret);
            b = on;
        }
        if g.below(4) != 0 {
            b = g.write(b, 0, [zero; 3]);
        }
        let (at, next) = (g.s.m.new_block(), g.s.m.new_block());
        let within = g.s.m.cmp(b, pred::IULT, lane, v);
        g.s.m.terminate(b, Term::CondBr(within, at, next));
        g.s.m.terminate(at, Term::Br(next));
        for col in 0..4 {
            let (col, one) = (g.s.m.i8(col), g.s.m.f32(1f32.to_bits()));
            g.s.op(at, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &[zero, zero, col, one, lane]);
        }
        if let Some(mut end) = g.statements(next, &vars, 0, None) {
            for slot in 0..SLOTS.len() {
                if g.written[slot] == 0 {
                    end = g.write_any(end, slot, &[lane]);
                }
            }
            g.s.m.terminate(end, Term::Ret);
        }
        let whole = g.written.iter().all(|&n| n > 0);
        (g.s, whole)
    }

    /// Whatever the ways through a program, each output is left with one write, and every lane
    /// ends with the outputs it wrote before, each holding what the last of its writes gave it:
    /// one a lane never wrote stays unwritten, and a lane past the counts that wrote still
    /// writes.
    #[test]
    fn outputs_hold_what_their_last_write_gave_them() {
        let (mut changed, mut never, mut past, mut carried) = (0, 0, 0, 0);
        for seed in 1..=4000 {
            let (mut s, _) = made_up(seed);
            let before = made_up(seed).0.m;
            well_formed(&before, &format!("program {seed} as it was made up"));
            let was = places(&before);
            let taken = s.m.write_mesh_outputs_once();
            let now = places(&s.m);
            assert!(now.values().all(|&n| n == 1), "program {seed}: {now:?}");
            assert_eq!(now.len(), was.len(), "program {seed}");
            assert_eq!(taken, was.values().sum::<usize>() - now.len(), "program {seed}");
            check_same(&before, &s.m, THREADS, &format!("program {seed}"));
            changed += usize::from(taken > 0);
            carried += flags_carried(&s.m);
            for (counts, held) in pictures(&before, THREADS).into_iter().step_by(3) {
                never += usize::from(counts.is_some() && !held.contains_key(&SLOTS[0]));
                past += usize::from(counts.is_some_and(|c| held.get(&SLOTS[0]).is_some_and(|i| i[0] >= c.1)));
            }
        }
        // (The programs have what is to be shown: several writes, lanes that never write their
        // primitive, lanes that write one past the count, and flags that no test stands for.)
        eprintln!("{changed} programs changed; {never} lanes never wrote, {past} wrote past the count");
        eprintln!("{carried} flags carried");
        assert!(changed > 2000, "{changed} programs changed");
        assert!(never > 1000 && past > 1000 && carried > 1000, "{never}, {past}, {carried}");
    }

    /// The finished programs pass the validator if they do with their writes where they were,
    /// and each of their outputs has one write.
    #[test]
    fn programs_with_outputs_written_once_validate() {
        let path = Validator::default_path();
        let mut validator = match Validator::load(path.as_deref()) {
            Ok(v) => v,
            Err(e) => {
                assert!(std::env::var_os("REVIVE_DXIL").is_none(), "REVIVE_DXIL is set but does not load: {e}");
                return;
            }
        };
        let (mut ran, mut refused) = (0, 0);
        for seed in 1..=400 {
            let (s, whole) = made_up(seed);
            if !whole || !places(&s.m).values().any(|&n| n > 1) {
                continue;
            }
            let mut as_it_was = with_mesh_outputs_once(false, || made_up(seed).0.finish());
            if validator.validate(&mut as_it_was).is_err() {
                refused += 1;
                continue;
            }
            let mut left = BTreeMap::new();
            let mut once = with_mesh_outputs_once(true, || s.finish_with(|s| left = places(&s.m)));
            if let Err(e) = validator.validate(&mut once) {
                panic!("program {seed}: {e}");
            }
            assert!(left.values().all(|&n| n == 1), "program {seed}: {left:?}");
            ran += 1;
        }
        eprintln!("{ran} programs, and {refused} refused as they were");
        assert!(ran > 150 && refused < ran / 5, "{ran} programs, and {refused} refused as they were");
    }

    /// A program of eight lanes: its entry block, the lane's index, the group's and 0.
    fn started() -> (Shader, usize, V, V, V) {
        let mut s = mesh_of(THREADS);
        let (b, i32t) = (s.entry, s.t.i32);
        let lane = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let zero = s.m.i32(0);
        let group = s.op(b, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero]);
        (s, b, lane, group, zero)
    }

    fn set_counts(s: &mut Shader, b: usize, vertices: V, primitives: V) {
        let void = s.t.void;
        s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[vertices, primitives]);
    }

    /// Sets both counts to the group's lanes.
    fn count_all(s: &mut Shader, b: usize) {
        let all = s.m.i32(THREADS);
        set_counts(s, b, all, all);
    }

    fn indices(s: &mut Shader, b: usize, at: V, v: V) {
        let void = s.t.void;
        s.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[at, v, v, v]);
    }

    /// A write of column `col` of the integer vertex output.
    fn vertex(s: &mut Shader, b: usize, col: u8, v: V, at: V) {
        let (void, id, row, col) = (s.t.void, s.m.i32(1), s.m.i32(0), s.m.i8(col));
        s.op(b, "storeVertexOutput.i32", Attr::NoUnwind, void, 171, &[id, row, col, v, at]);
    }

    /// A block entered from `b` where `c` holds, and the block both go on to.
    fn under(s: &mut Shader, b: usize, c: V) -> (usize, usize) {
        let (at, next) = (s.m.new_block(), s.m.new_block());
        s.m.terminate(b, Term::CondBr(c, at, next));
        s.m.terminate(at, Term::Br(next));
        (at, next)
    }

    /// The pass leaves `s` exactly as it is: its code, and everything it is written from.
    fn left_alone(mut s: Shader, what: &str) {
        let all = |m: &Module| (m.listing(), m.write(), m.blocks.len(), m.insts.len(), m.consts.len(), m.types.len());
        let was = all(&s.m);
        assert_eq!(s.m.write_mesh_outputs_once(), 0, "{what}");
        assert!(all(&s.m) == was, "{what}: the program changed");
    }

    /// The pass takes `writes` writes out of the program `make` makes, which then does as before.
    fn taken(make: impl Fn() -> Shader, writes: usize, what: &str) -> Module {
        let (before, mut s) = (make().m, make());
        assert_eq!(s.m.write_mesh_outputs_once(), writes, "{what}");
        check_same(&before, &s.m, THREADS, what);
        s.m
    }

    /// A program with a write that is not at the writing lane's own index keeps all its writes,
    /// whatever else it writes: a second wave's lane written by the first (`lane + 32`), a loop
    /// over several indices, an index chosen or read. Next to each stands the like of it at the
    /// lane's own index, which the pass takes.
    #[test]
    fn a_write_at_another_index_leaves_the_program_alone() {
        // What makes the index a write is at, from the entry block, the lane's index and 0.
        type Index = fn(&mut Shader, usize, V, V) -> V;
        let other: [(&str, Index); 7] = [
            ("lane + 32, a second wave's lane", |s, b, lane, _| {
                let k = s.m.i32(32);
                s.m.bin(b, Bin::Add, lane, k)
            }),
            ("lane + the group's lanes, a second pass", |s, b, lane, _| {
                let k = s.m.i32(THREADS);
                s.m.bin(b, Bin::Add, lane, k)
            }),
            ("lane | 0, the lane's index by another name", |s, b, lane, zero| s.m.bin(b, Bin::Or, lane, zero)),
            ("an index chosen", |s, b, lane, zero| {
                let c = s.m.cmp(b, pred::EQ, lane, zero);
                let k = s.m.i32(3);
                s.m.select(b, c, k, lane)
            }),
            ("the lane's index along one axis", |s, b, _, zero| {
                let i32t = s.t.i32;
                s.op(b, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[zero])
            }),
            ("a known index", |s, _, _, _| s.m.i32(2)),
            ("an index read from the group's memory", |s, b, _, zero| {
                s.lds_dwords = 2;
                let lds = s.lds();
                let at = s.m.element(b, lds, zero);
                s.m.load(b, at)
            }),
        ];
        for (what, index) in other {
            // The other index on a write of the output written twice, and on the one write of
            // another output.
            for alone in [false, true] {
                let make = |own: bool| {
                    let (mut s, b, lane, _, zero) = started();
                    count_all(&mut s, b);
                    let at = if own { lane } else { index(&mut s, b, lane, zero) };
                    indices(&mut s, b, lane, zero);
                    let c = s.m.cmp(b, pred::EQ, lane, zero);
                    let (side, end) = under(&mut s, b, c);
                    indices(&mut s, side, if alone { lane } else { at }, lane);
                    vertex(&mut s, end, 0, lane, if alone { at } else { lane });
                    s.m.terminate(end, Term::Ret);
                    s
                };
                left_alone(make(false), what);
                assert_eq!(places(&taken(|| make(true), 1, what))[&SLOTS[0]], 1, "{what}");
            }
        }
        // A loop over two indices, the second pass at another wave's lane.
        for own in [false, true] {
            let make = || {
                let (mut s, b, lane, _, zero) = started();
                count_all(&mut s, b);
                let (head, end, i32t) = (s.m.new_block(), s.m.new_block(), s.t.i32);
                s.m.terminate(b, Term::Br(head));
                let n = s.m.phi(head, i32t);
                let (one, two, k) = (s.m.i32(1), s.m.i32(2), s.m.i32(if own { 0 } else { 32 }));
                let past = s.m.bin(head, Bin::Mul, n, k);
                let at = if own { lane } else { s.m.bin(head, Bin::Add, lane, past) };
                indices(&mut s, head, at, n);
                let next = s.m.bin(head, Bin::Add, n, one);
                let again = s.m.cmp(head, pred::IULT, next, two);
                s.m.set_phi(n, vec![(zero, b), (next, head)]);
                s.m.terminate(head, Term::CondBr(again, head, end));
                indices(&mut s, end, lane, lane);
                s.m.terminate(end, Term::Ret);
                s
            };
            if own {
                taken(make, 1, "a loop at the lane's own index");
            } else {
                left_alone(make(), "a loop over lane and lane + 32");
            }
        }
    }

    /// Programs whose counts or calls the pass cannot follow keep all their writes; next to each
    /// stands the like of it that the pass takes.
    #[test]
    fn programs_it_cannot_follow_are_left_alone() {
        // Counts set on one of two ways to a return that writes reach.
        for both in [false, true] {
            let make = || {
                let (mut s, b, lane, _, zero) = started();
                let (with, end) = (s.m.new_block(), s.m.new_block());
                if both {
                    s.m.terminate(b, Term::Br(with));
                } else {
                    let c = s.m.cmp(b, pred::EQ, lane, zero);
                    s.m.terminate(b, Term::CondBr(c, with, end));
                }
                count_all(&mut s, with);
                indices(&mut s, with, lane, zero);
                let c = s.m.cmp(with, pred::NE, lane, zero);
                let (side, last) = under(&mut s, with, c);
                indices(&mut s, side, lane, lane);
                s.m.terminate(last, Term::Br(end));
                s.m.terminate(end, Term::Ret);
                s
            };
            if both {
                taken(make, 1, "counts on the one way to the return");
            } else {
                left_alone(make(), "a return with and without counts");
            }
        }
        // One of the writes in a block ahead of the counts.
        for ahead in [false, true] {
            let make = || {
                let (mut s, b, lane, _, zero) = started();
                let (one, two) = (s.m.new_block(), s.m.new_block());
                s.m.terminate(b, Term::Br(one));
                count_all(&mut s, if ahead { two } else { one });
                indices(&mut s, one, lane, zero);
                s.m.terminate(one, Term::Br(two));
                indices(&mut s, two, lane, lane);
                s.m.terminate(two, Term::Ret);
                s
            };
            if ahead {
                left_alone(make(), "a write in a block ahead of the counts");
            } else {
                taken(make, 1, "the counts ahead of both writes");
            }
        }
        // Counts set in a loop.
        let (mut s, b, lane, _, zero) = started();
        let (body, end) = (s.m.new_block(), s.m.new_block());
        s.m.terminate(b, Term::Br(body));
        count_all(&mut s, body);
        indices(&mut s, body, lane, zero);
        indices(&mut s, body, lane, lane);
        let c = s.m.cmp(body, pred::EQ, lane, zero);
        s.m.terminate(body, Term::CondBr(c, body, end));
        s.m.terminate(end, Term::Ret);
        left_alone(s, "counts set in a loop");
        // Counts after a write of their block, none, and two.
        for sets in [&[2][..], &[1], &[], &[0, 1], &[0, 2]] {
            let (mut s, b, lane, _, zero) = started();
            for step in 0..3 {
                if sets.contains(&step) {
                    count_all(&mut s, b);
                }
                if step < 2 {
                    indices(&mut s, b, lane, zero);
                }
            }
            s.m.terminate(b, Term::Ret);
            left_alone(s, &format!("counts set at {sets:?}"));
        }
        // A row that is not known, a call that is not what its name says, and one of too few
        // values.
        for odd in 0..4 {
            let make = || {
                let (mut s, b, lane, _, zero) = started();
                count_all(&mut s, b);
                indices(&mut s, b, lane, zero);
                indices(&mut s, b, lane, lane);
                let (void, col, vertex) = (s.t.void, s.m.i8(0), "storeVertexOutput.i32");
                match odd {
                    0 => {}
                    1 => drop(s.op(b, vertex, Attr::NoUnwind, void, 171, &[zero, lane, col, lane, lane])),
                    2 => drop(s.op(b, vertex, Attr::NoUnwind, void, 172, &[zero, zero, col, lane, lane])),
                    _ => drop(s.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[lane, zero, zero])),
                }
                s.m.terminate(b, Term::Ret);
                s
            };
            if odd == 0 {
                taken(make, 1, "two writes in a block");
            } else {
                left_alone(make(), &format!("an odd call ({odd})"));
            }
        }
    }

    /// One element written as a float in one place and as an integer in another keeps both writes;
    /// the program's other outputs are still written once.
    #[test]
    fn an_output_of_two_types_keeps_its_writes() {
        let make = || {
            let (mut s, b, lane, _, zero) = started();
            count_all(&mut s, b);
            let (void, col, half) = (s.t.void, s.m.i8(0), s.m.f32(0.5f32.to_bits()));
            s.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &[zero, zero, col, half, lane]);
            s.op(b, "storeVertexOutput.i32", Attr::NoUnwind, void, 171, &[zero, zero, col, lane, lane]);
            indices(&mut s, b, lane, zero);
            indices(&mut s, b, lane, lane);
            s.m.terminate(b, Term::Ret);
            s
        };
        let m = taken(make, 1, "an output of two types");
        assert_eq!(places(&m), BTreeMap::from([(SLOTS[0], 1), ((STORE_VERTEX, 0, 0, 0), 2)]));
    }

    /// The programs this is for: the primitive culled at the top and written again in two more
    /// places, each write under the lowering's test of the lane against the count (one value,
    /// as the clean-up leaves it), and the last under a test of the program's besides. One
    /// write is left, under that same test of the count, and no flag is carried for it.
    #[test]
    fn writes_under_the_test_of_the_count_leave_one_write_under_it() {
        let test = std::cell::Cell::new(V::Const(0));
        let make = || {
            let (mut s, b, lane, group, zero) = started();
            let (all, five) = (s.m.i32(THREADS), s.m.i32(5));
            let primitives = s.m.bin(b, Bin::And, group, five);
            set_counts(&mut s, b, all, primitives);
            let within = s.m.cmp(b, pred::IULT, lane, primitives);
            test.set(within);
            let (at, next) = under(&mut s, b, within);
            indices(&mut s, at, lane, zero);
            let (at, next) = under(&mut s, next, within);
            indices(&mut s, at, lane, group);
            let one = s.m.i32(1);
            let odd = s.m.bin(next, Bin::And, lane, one);
            let odd = s.m.cmp(next, pred::NE, odd, zero);
            let (some, next) = under(&mut s, next, odd);
            let (at, last) = under(&mut s, some, within);
            indices(&mut s, at, lane, lane);
            s.m.terminate(last, Term::Br(next));
            s.m.terminate(next, Term::Ret);
            s
        };
        let m = taken(make, 2, "the primitive written in three places");
        assert_eq!(places(&m), BTreeMap::from([(SLOTS[0], 1)]));
        assert_eq!(the_write(&m, SLOTS[0]).1, Some(test.get()));
        assert_eq!(flags_carried(&m), 0);
    }

    /// A lane that wrote nothing of an output writes nothing of it at the end (not a 0 in its
    /// place), with the counts saying nothing of it: only the lanes the program's own test let
    /// through write, under that test.
    #[test]
    fn a_lane_that_wrote_nothing_still_writes_nothing() {
        let test = std::cell::Cell::new(V::Const(0));
        let make = || {
            let (mut s, b, lane, _, zero) = started();
            count_all(&mut s, b);
            let (one, five) = (s.m.i32(1), s.m.i32(5));
            let odd = s.m.bin(b, Bin::And, lane, one);
            let odd = s.m.cmp(b, pred::NE, odd, zero);
            test.set(odd);
            let (some, end) = (s.m.new_block(), s.m.new_block());
            s.m.terminate(b, Term::CondBr(odd, some, end));
            indices(&mut s, some, lane, lane);
            let few = s.m.cmp(some, pred::IULT, lane, five);
            let (again, last) = under(&mut s, some, few);
            indices(&mut s, again, lane, zero);
            s.m.terminate(last, Term::Br(end));
            s.m.terminate(end, Term::Ret);
            s
        };
        let m = taken(make, 1, "a write only some lanes reach");
        assert_eq!(the_write(&m, SLOTS[0]).1, Some(test.get()));
        assert_eq!(flags_carried(&m), 0);
        for lane in 0..i64::from(THREADS) {
            let calls = calls_in(&m, lane, 0, &mut Memory::default());
            let want: &[i64] = if lane % 2 == 0 { &[] } else if lane < 5 { &[lane, 0, 0, 0] } else { &[lane; 4] };
            let written: Vec<&[i64]> = calls.iter().filter(|c| c[0] == EMIT_INDICES).map(|c| &c[1..]).collect();
            assert_eq!(written, if want.is_empty() { vec![] } else { vec![want] }, "lane {lane}");
        }
    }

    /// Lanes past the counts that wrote before still write, at their own index: where every
    /// lane writes on every way, the one write stands at the end under no test at all.
    #[test]
    fn lanes_past_the_counts_write_as_they_did() {
        let make = || {
            let (mut s, b, lane, group, zero) = started();
            let three = s.m.i32(3);
            set_counts(&mut s, b, three, three);
            let (yes, no, end) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
            let c = s.m.cmp(b, pred::EQ, group, zero);
            s.m.terminate(b, Term::CondBr(c, yes, no));
            indices(&mut s, yes, lane, lane);
            vertex(&mut s, yes, 0, group, lane);
            s.m.terminate(yes, Term::Br(end));
            indices(&mut s, no, lane, group);
            vertex(&mut s, no, 0, lane, lane);
            s.m.terminate(no, Term::Br(end));
            s.m.terminate(end, Term::Ret);
            s
        };
        let (before, m) = (make().m, taken(make, 2, "writes of every lane"));
        let tests = |m: &Module| m.blocks.iter().filter(|b| matches!(b.term, Some(Term::CondBr(..)))).count();
        assert_eq!((tests(&m), flags_carried(&m)), (tests(&before), 0));
        assert_eq!((the_write(&m, SLOTS[0]).1, the_write(&m, SLOTS[1]).1), (None, None));
        let last = calls_in(&m, 7, 1, &mut Memory::default());
        assert_eq!(last, [vec![SET_COUNTS, 3, 3], vec![EMIT_INDICES, 7, 1, 1, 1], vec![STORE_VERTEX, 1, 0, 0, 7, 7]]);
    }

    /// Of several writes of an output one after another in a block the last stays where it is,
    /// and nothing is added to the program.
    #[test]
    fn of_the_writes_of_one_block_the_last_stays() {
        let make = || {
            let (mut s, b, lane, group, zero) = started();
            count_all(&mut s, b);
            let six = s.m.i32(6);
            let within = s.m.cmp(b, pred::IULT, lane, six);
            let (at, end) = under(&mut s, b, within);
            for (round, v) in [zero, group, lane].into_iter().enumerate() {
                for col in 0..2 {
                    if round > 0 || col == 0 {
                        vertex(&mut s, at, col, v, lane);
                    }
                }
            }
            indices(&mut s, at, lane, lane);
            s.m.terminate(end, Term::Ret);
            s
        };
        let (before, m) = (make().m, taken(make, 3, "three writes of one column and two of another"));
        assert_eq!(places(&m), BTreeMap::from([(SLOTS[0], 1), (SLOTS[1], 1), (SLOTS[2], 1)]));
        let size = |m: &Module| (m.blocks.len(), m.insts.len(), m.consts.len());
        assert_eq!(size(&m), size(&before));
        let lane3 = calls_in(&m, 3, 2, &mut Memory::default());
        let column = |col: i64| vec![STORE_VERTEX, 1, 0, col, 3, 3];
        assert_eq!(lane3[1..], [column(0), column(1), vec![EMIT_INDICES, 3, 3, 3, 3]]);
    }

    /// Writes whose lane index is a call of their own each (none on every way to the end) are
    /// written at the end at an index asked for there; and a program with two returns the writes
    /// reach goes on from both to the one write.
    #[test]
    fn the_index_and_the_returns_are_joined_at_the_end() {
        let make = || {
            let (mut s, b, lane, group, zero) = started();
            count_all(&mut s, b);
            let (yes, no, i32t) = (s.m.new_block(), s.m.new_block(), s.t.i32);
            let c = s.m.cmp(b, pred::EQ, lane, zero);
            s.m.terminate(b, Term::CondBr(c, yes, no));
            for (side, v) in [(yes, group), (no, zero)] {
                let own = s.op(side, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
                indices(&mut s, side, own, v);
                s.m.terminate(side, Term::Ret);
            }
            s
        };
        let (before, m) = (make().m, taken(make, 1, "two returns"));
        assert_eq!(places(&m), BTreeMap::from([(SLOTS[0], 1)]));
        let asks = |i: &&super::super::Inst| matches!(&i.op, Op::Call(_, a) if a.len() == 1);
        let lanes = |m: &Module| m.insts.iter().filter(asks).count();
        assert_eq!(lanes(&m), lanes(&before) + 1);
    }

    /// A mesh program of `threads` lanes as the lowering makes one whose counts not every wave
    /// of the group can tell (`meshcounts.rs`): lane 0 puts them in the group's memory, and
    /// every lane reads them there behind a barrier. Then the primitive culled at the top and
    /// written in two more places, a vertex column written in three and a primitive output in
    /// two, each under the lowering's test of the lane against the count.
    fn with_counts_told(threads: u32, wave: Option<u32>) -> Shader {
        let mut s = mesh_of(threads);
        s.wave_size = wave;
        s.lds_dwords = 2;
        let (b, i32t, void) = (s.entry, s.t.i32, s.t.void);
        let lane = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let (zero, one) = (s.m.i32(0), s.m.i32(1));
        let group = s.op(b, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero]);
        // Counts of the lane's own making, which differ from lane to lane: lane 0's are told.
        let (k3, k5, most) = (s.m.i32(3), s.m.i32(5), s.m.i32(threads - 1));
        let v = s.m.bin(b, Bin::Mul, group, k3);
        let v = s.m.bin(b, Bin::Add, v, lane);
        let v = s.m.bin(b, Bin::And, v, most);
        let v = s.m.bin(b, Bin::Add, v, one);
        let p = s.m.bin(b, Bin::Mul, group, k5);
        let p = s.m.bin(b, Bin::Xor, p, lane);
        let p = s.m.bin(b, Bin::And, p, most);
        let first = s.m.cmp(b, pred::EQ, lane, zero);
        let (tell, c) = under(&mut s, b, first);
        let lds = s.lds();
        for (k, count) in [(zero, v), (one, p)] {
            let at = s.m.element(tell, lds, k);
            s.m.store(tell, at, count);
        }
        // (The barrier of a meeting, `lower::MEETING_MODE`: a sync of the threads and of the
        // group's memory.)
        let mode = s.m.i32(1 | 8);
        s.op(c, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
        let [v, p] = [zero, one].map(|k| {
            let at = s.m.element(c, lds, k);
            s.m.load(c, at)
        });
        set_counts(&mut s, c, v, p);
        let (in_v, in_p) = (s.m.cmp(c, pred::IULT, lane, v), s.m.cmp(c, pred::IULT, lane, p));
        let (at, next) = under(&mut s, c, in_p);
        indices(&mut s, at, lane, zero);
        let (at, next) = under(&mut s, next, in_v);
        for col in 0..4 {
            let (col, x) = (s.m.i8(col), s.m.f32(1f32.to_bits()));
            s.op(at, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &[zero, zero, col, x, lane]);
        }
        let normal = |s: &mut Shader, b: usize, bits: u32| {
            let (id, col, x) = (s.m.i32(2), s.m.i8(0), s.m.f32(bits));
            s.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &[id, zero, col, x, lane]);
        };
        let colour = |s: &mut Shader, b: usize, x: V| {
            let col = s.m.i8(0);
            s.op(b, "storePrimitiveOutput.i32", Attr::NoUnwind, void, 172, &[zero, zero, col, x, lane]);
        };
        vertex(&mut s, at, 0, zero, lane);
        vertex(&mut s, at, 1, group, lane);
        normal(&mut s, at, FLOATS[1]);
        // The program's own way through: the odd lanes of a wave of 32 write again, and of
        // those the ones in the upper half of a wave of 64 once more.
        let odd = s.m.bin(next, Bin::And, lane, one);
        let odd = s.m.cmp(next, pred::NE, odd, zero);
        let (some, end) = under(&mut s, next, odd);
        let (at, next) = under(&mut s, some, in_p);
        indices(&mut s, at, lane, group);
        colour(&mut s, at, lane);
        let (at, next) = under(&mut s, next, in_v);
        vertex(&mut s, at, 0, lane, lane);
        normal(&mut s, at, FLOATS[4]);
        let half = s.m.i32(32);
        let upper = s.m.bin(next, Bin::And, lane, half);
        let upper = s.m.cmp(next, pred::NE, upper, zero);
        let (more, last) = under(&mut s, next, upper);
        let sum = s.m.bin(more, Bin::Add, lane, group);
        let (at, next) = under(&mut s, more, in_p);
        indices(&mut s, at, lane, sum);
        colour(&mut s, at, sum);
        let (at, next) = under(&mut s, next, in_v);
        vertex(&mut s, at, 0, sum, lane);
        s.m.terminate(next, Term::Br(last));
        s.m.terminate(last, Term::Br(end));
        s.m.terminate(end, Term::Ret);
        s
    }

    /// The pass reads no wave size and no count: a group of one, two or four waves of 32 (or of
    /// one or two of 64), declared or not, its counts told through the group's memory, comes out
    /// the same program, in which every lane of every wave sets lane 0's counts and writes what
    /// it wrote before. The validator's verdict on the finished program is the one it has
    /// without the pass (it refuses a wave size on a mesh program either way).
    #[test]
    fn groups_of_several_waves_write_what_they_wrote() {
        let mut validator = Validator::load(Validator::default_path().as_deref()).ok();
        for threads in [32, 64, 128] {
            let mut listings = Vec::new();
            for wave in [None, Some(32), Some(64)] {
                let what = format!("{threads} lanes in waves of {wave:?}");
                let (before, mut s) = (with_counts_told(threads, wave).m, with_counts_told(threads, wave));
                assert_eq!(s.m.write_mesh_outputs_once(), 2 + 2 + 1 + 1, "{what}");
                assert!(places(&s.m).values().all(|&n| n == 1), "{what}");
                check_same(&before, &s.m, threads, &what);
                // Each write under the test of its count; one flag, for the primitive output,
                // which only the odd lanes below the count wrote. And the counts are lane 0's.
                assert_eq!(flags_carried(&s.m), 1, "{what}");
                let tests = [0, 1, 3, 4].map(|slot| the_write(&s.m, SLOTS[slot]).1.expect("a write under a test"));
                assert!(tests[0] != tests[1] && tests[1] == tests[3] && !tests[..2].contains(&tests[2]), "{what}");
                let told = pictures(&s.m, threads);
                assert!(told.chunks(threads as usize).all(|g| g.iter().all(|lane| lane.0 == g[0].0)), "{what}");
                let wrote = |n: usize| told.iter().any(|lane| lane.1.len() == n);
                assert!(wrote(0) && wrote(9), "{what}");
                listings.push(s.m.listing());
                let Some(validator) = validator.as_mut() else { continue };
                let finished = |once: bool| with_mesh_outputs_once(once, || with_counts_told(threads, wave).finish());
                let verdicts = [false, true].map(|once| validator.validate(&mut finished(once)));
                assert_eq!(verdicts[0].is_ok(), wave.is_none(), "{what}: {:?}", verdicts[0]);
                assert_eq!(verdicts[0], verdicts[1], "{what}");
                for once in [false, true] {
                    let mut dxil = with_undeclared_wave_size(|| finished(once));
                    validator.validate(&mut dxil).unwrap_or_else(|e| panic!("{what}, once {once}: {e}"));
                }
            }
            assert!(listings.windows(2).all(|l| l[0] == l[1]), "{threads} lanes");
        }
    }

    /// Finished, a program is the one it is without the switch wherever the pass has nothing to
    /// take: byte for byte.
    #[test]
    fn a_program_with_nothing_to_take_is_finished_as_it_was() {
        let make = |twice: bool| {
            let (mut s, b, lane, group, zero) = started();
            count_all(&mut s, b);
            let (void, x) = (s.t.void, s.m.f32(1f32.to_bits()));
            for col in 0..4 {
                let col = s.m.i8(col);
                s.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &[zero, zero, col, x, lane]);
            }
            indices(&mut s, b, lane, group);
            let c = s.m.cmp(b, pred::EQ, group, zero);
            let (side, end) = under(&mut s, b, c);
            // (The second write of the indices, or one at another lane's index besides.)
            let k = s.m.i32(if twice { 0 } else { 4 });
            let past = s.m.bin(side, Bin::Xor, lane, k);
            indices(&mut s, side, if twice { lane } else { past }, lane);
            s.m.terminate(end, Term::Ret);
            s
        };
        let finished = |twice: bool, once: bool| with_mesh_outputs_once(once, || make(twice).finish());
        assert!(finished(false, false) == finished(false, true), "a write at another index");
        assert!(finished(true, false) != finished(true, true), "the like of it at the lane's own");
    }
}
