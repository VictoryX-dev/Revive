//! Exact integer range facts for raw view offsets (`VICTORYX_EXACT_OPT`).
//!
//! Why: a raw read through a view from a table or the heap reads at
//! `UMin(select(off + shift <u shift, off, off + shift), 0x7fff_ffc0)` (`Lower::shifted`, then
//! the 2 GiB bound of `Shader::op`). Where `off + shift` is provably at most the bound, both
//! guards are the sum itself, and the reads of one record, at `base + k` for a few `k`, can
//! merge into one wide read (`opt/wide.rs`). The light, decal and probe loops of the heavy
//! programs index their records by a loop counter and the lowest set bit of a wave's mask, which
//! [`Module::unsigned_max`] bounds by nothing today: a loop phi is bounded by itself plus one,
//! `firstbitlo` may be -1, an `or` smears its bound to all ones.
//!
//! The facts here are sound bounds (every value the instruction can have in any lane is at
//! most the bound), so a rewrite that only drops a guard the bound proves idle is exact for
//! every input. They are used only where a caller asks ([`Module::with_exact_ranges`]): by
//! [`Module::drop_proven_view_bounds`] and by the wide-load paths on offsets without the
//! 2 GiB bound. Never where a merge strips that bound (a merged read past it reads other
//! bytes than the reads it replaces, on a host view longer than 2 GiB): there the translation
//! keeps the facts of the translation without the switch, so it merges exactly the same reads.

use super::super::{Bin, Module, Op, Term, V, pred};
use super::{mask, opposite};

/// What a branch says about a value on one of its edges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cap {
    /// At most this.
    Below(u64),
    /// Not this.
    Not(u64),
}

/// How many unconditional blocks with one way in an edge fact is looked for through.
const EDGE_CHAIN: u32 = 4;

impl Module {
    /// Runs `f` with the exact range facts on ([`Self::exact_ranges`]; without the switch, as
    /// it is).
    pub(crate) fn with_exact_ranges<R>(&self, f: impl FnOnce() -> R) -> R {
        if !self.exact_ranges {
            return f();
        }
        let was = self.range_scope.replace(true);
        let r = f();
        self.range_scope.set(was);
        if !was {
            *self.range_preds.borrow_mut() = None;
            self.range_memo.borrow_mut().clear();
        }
        r
    }

    /// Whether [`Self::unsigned_max`] may use the exact range facts now.
    pub(super) fn exact_ranges_now(&self) -> bool {
        self.exact_ranges && self.range_scope.get()
    }

    /// Block `b`'s only predecessor, if it has exactly one.
    fn only_pred(&self, b: usize) -> Option<usize> {
        let mut cache = self.range_preds.borrow_mut();
        let preds = cache.get_or_insert_with(|| {
            let mut preds = vec![Vec::new(); self.blocks.len()];
            for (from, blk) in self.blocks.iter().enumerate() {
                for &to in super::successors(blk.term).iter() {
                    if let Some(p) = preds.get_mut(to) {
                        p.push(from);
                    }
                }
            }
            preds
        });
        match preds.get(b).map(Vec::as_slice) {
            Some(&[only]) if only != b => Some(only),
            _ => None,
        }
    }

    /// The block with phi `p` that `from` branches to.
    fn header_of(&self, from: usize, p: u32) -> Option<usize> {
        let term = self.blocks.get(from)?.term;
        super::successors(term)
            .iter()
            .copied()
            .find(|&s| self.blocks[s].phis.contains(&p))
    }

    /// Integer compares `(pred, a, b)` that hold whenever a lane takes the edge `from -> to`:
    /// from `from`'s branch (the conditions of an `and` it takes on true, of an `or` it takes
    /// on false), and, for a block entered from one other block only, from the edge into it,
    /// up to `chain` edges back: the lane came that way just before. No value those compares
    /// name changes on the way: each is defined in a block that dominates the compare's, and
    /// a block of the chain dominates none of those (it is reached through the compare's block
    /// only, and the entry block has no way in), so the chain runs no definition again.
    fn edge_compares(&self, from: usize, to: usize, chain: u32, out: &mut Vec<(u8, V, V)>) {
        match self.blocks.get(from).and_then(|b| b.term) {
            Some(Term::CondBr(c, t, f)) if t != f => {
                if to == t {
                    self.holding(c, true, 6, out);
                } else if to == f {
                    self.holding(c, false, 6, out);
                } else {
                    return;
                }
                if chain > 0 && let Some(up) = self.only_pred(from) {
                    self.edge_compares(up, from, chain - 1, out);
                }
            }
            Some(Term::Br(t)) if t == to && chain > 0 => {
                if let Some(up) = self.only_pred(from) {
                    self.edge_compares(up, from, chain - 1, out);
                }
            }
            _ => {}
        }
    }

    /// The compares that hold where condition `c` is `holds`.
    fn holding(&self, c: V, holds: bool, depth: u32, out: &mut Vec<(u8, V, V)>) {
        if depth == 0 {
            return;
        }
        match self.op_of(c) {
            Some(&Op::Bin(Bin::And, x, y, _)) if holds => {
                self.holding(x, true, depth - 1, out);
                self.holding(y, true, depth - 1, out);
            }
            Some(&Op::Bin(Bin::Or, x, y, _)) if !holds => {
                self.holding(x, false, depth - 1, out);
                self.holding(y, false, depth - 1, out);
            }
            Some(&Op::Bin(Bin::Xor, x, y, _)) => {
                if self.int_k(y) == Some((1, 1)) {
                    self.holding(x, !holds, depth - 1, out);
                } else if self.int_k(x) == Some((1, 1)) {
                    self.holding(y, !holds, depth - 1, out);
                }
            }
            Some(&Op::Cmp(p, a, b)) if (pred::EQ..=pred::SLE).contains(&p) => {
                out.push((if holds { p } else { opposite(p) }, a, b));
            }
            _ => {}
        }
    }

    /// What `facts` say about `v` (of `bits` bits), against constants: the least bound, or
    /// else a value it is not.
    fn cap_of(&self, v: V, facts: &[(u8, V, V)], bits: u32) -> Option<Cap> {
        let konst = |x: V| self.int_k(x).filter(|&(w, _)| w == bits).map(|(_, k)| k);
        let mut below: Option<u64> = None;
        let mut not = None;
        for &(p, a, b) in facts {
            // `v p k`, or `k p v` turned around.
            let (p, k) = if a == v && let Some(k) = konst(b) {
                (p, k)
            } else if b == v && let Some(k) = konst(a) {
                let turned = match p {
                    pred::IUGT => pred::IULT,
                    pred::IUGE => pred::IULE,
                    pred::IULT => pred::IUGT,
                    pred::IULE => pred::IUGE,
                    other => other,
                };
                (turned, k)
            } else {
                continue;
            };
            let cap = match p {
                // `v < 0` never holds: no lane takes the edge, any bound is sound.
                pred::IULT => k.saturating_sub(1),
                pred::IULE | pred::EQ => k,
                pred::NE => {
                    not = Some(k);
                    continue;
                }
                _ => continue,
            };
            below = Some(below.map_or(cap, |b| b.min(cap)));
        }
        below.map(Cap::Below).or(not.map(Cap::Not))
    }

    /// `p + 1` (or `1 + p`), with no flags.
    fn increments(&self, v: V, p: u32) -> bool {
        matches!(self.op_of(v), Some(&Op::Bin(Bin::Add, a, b, 0))
            if (a == V::Inst(p) && self.int_k(b).is_some_and(|(_, k)| k == 1))
                || (b == V::Inst(p) && self.int_k(a).is_some_and(|(_, k)| k == 1)))
    }

    /// An upper bound of loop counter `p` (a phi of `bits` bits whose incoming values are
    /// either `p + 1` or values from outside the loop) from the tests on the edges that bring
    /// `p + 1` back: each must say `p + 1 <= c` (`p + 1 <u K`, `p <u K - 1`, ...) or
    /// `p + 1 != c + 1`. By induction on the visits of the header, `p <= c`, `c` the largest
    /// of those bounds and of the values that enter: a value that enters is at most `c`; and
    /// if `p <= c` before a step (so `p + 1` does not pass 2^bits, as `c` is below it), `p + 1
    /// <= c + 1`, and an edge that says `p + 1 != c + 1` takes only `p + 1 <= c` back. The
    /// `!=` form needs that `c`: a counter that enters above it would pass the test.
    pub(super) fn induction_bound(
        &self,
        p: u32,
        incoming: &[(V, usize)],
        bits: u32,
        depth: u32,
    ) -> Option<u64> {
        let full = mask(bits);
        let (mut entering, mut below, mut not, mut steps) = (0u64, 0u64, None, false);
        let mut facts = Vec::new();
        for &(v, from) in incoming {
            if !self.increments(v, p) {
                entering = entering.max(self.unsigned_max(v, bits, depth.saturating_sub(1)));
                continue;
            }
            steps = true;
            facts.clear();
            let header = self.header_of(from, p)?;
            self.edge_compares(from, header, EDGE_CHAIN, &mut facts);
            // A bound on `p` itself on the edge bounds `p + 1` one above (no wrap below 2^bits).
            let prior = match self.cap_of(V::Inst(p), &facts, bits) {
                Some(Cap::Below(k)) if k < full => Some(Cap::Below(k + 1)),
                _ => None,
            };
            let cap = match (self.cap_of(v, &facts, bits), prior) {
                (Some(Cap::Below(a)), Some(Cap::Below(b))) => Cap::Below(a.min(b)),
                (Some(Cap::Below(a)), _) | (_, Some(Cap::Below(a))) => Cap::Below(a),
                (Some(not), None) => not,
                (None, _) => return None,
                (Some(Cap::Not(_)), Some(Cap::Not(_))) => unreachable!("prior is a bound"),
            };
            match cap {
                Cap::Below(k) => below = below.max(k),
                Cap::Not(k) => {
                    if not.is_some_and(|n| n != k) {
                        return None;
                    }
                    not = Some(k);
                }
            }
        }
        if !steps {
            return None;
        }
        let c = entering.max(below);
        match not {
            Some(k) if k == 0 || k - 1 < c => None,
            Some(k) => Some(k - 1),
            None => Some(c.min(full)),
        }
    }

    /// Whether `v` (an integer) is never 0 in any lane that has it.
    pub(super) fn never_zero(&self, v: V, depth: u32) -> bool {
        if let Some((_, k)) = self.int_k(v) {
            return k != 0;
        }
        if depth == 0 {
            return false;
        }
        let V::Inst(i) = v else { return false };
        match &self.insts[i as usize].op {
            &Op::Bin(Bin::Or, a, b, _) => self.never_zero(a, depth - 1) || self.never_zero(b, depth - 1),
            &Op::Select(_, a, b) => self.never_zero(a, depth - 1) && self.never_zero(b, depth - 1),
            // The first active lane's value: that lane runs this, so has its operand.
            Op::Call(f, args)
                if self.funcs[*f as usize].name == "dx.op.waveReadLaneFirst.i32"
                    && args.len() == 2 =>
            {
                self.never_zero(args[1], depth - 1)
            }
            // Each lane takes the value of the edge it came by: not 0 there.
            Op::Phi(incoming) if !incoming.is_empty() => incoming.iter().all(|&(x, from)| {
                if self.never_zero(x, depth - 1) {
                    return true;
                }
                let Some(header) = self.header_of(from, i) else { return false };
                let mut facts = Vec::new();
                self.edge_compares(from, header, EDGE_CHAIN, &mut facts);
                self.not_zero_by(x, &facts)
            }),
            _ => false,
        }
    }

    /// Whether `facts` say `x` is not 0: `x != 0`, `x >u 0`, `x == k` (k not 0), or `x` is
    /// `a ^ b` or `a - b` with `a != b`.
    fn not_zero_by(&self, x: V, facts: &[(u8, V, V)]) -> bool {
        let bits = self.int_bits(self.type_of(x)).unwrap_or(32);
        match self.cap_of(x, facts, bits) {
            Some(Cap::Not(0)) => return true,
            _ => {}
        }
        let zero = |v: V| self.int_k(v).is_some_and(|(_, k)| k == 0);
        let nonzero_k = |v: V| self.int_k(v).is_some_and(|(_, k)| k != 0);
        let pair = match self.op_of(x) {
            Some(&Op::Bin(Bin::Xor | Bin::Sub, a, b, _)) => Some((a, b)),
            _ => None,
        };
        facts.iter().any(|&(p, a, b)| {
            let on_x = |v: V, k: V| v == x && match p {
                pred::NE | pred::IUGT => zero(k),
                pred::EQ => nonzero_k(k),
                _ => false,
            };
            let turned = |v: V, k: V| v == x && match p {
                pred::NE | pred::IULT => zero(k),
                pred::EQ => nonzero_k(k),
                _ => false,
            };
            on_x(a, b)
                || turned(b, a)
                || (p == pred::NE
                    && pair.is_some_and(|(l, r)| (a, b) == (l, r) || (a, b) == (r, l)))
        })
    }

    /// The exact range facts of a call, if any: a lane read is at most its operand's bound
    /// (it is the operand of a lane that runs it), `countbits` at most the width, and
    /// `firstbitlo`/`firstbithi` of a value never 0 at most 31 (of 0 they are -1).
    pub(super) fn call_range(&self, name: &str, args: &[V], bits: u32, depth: u32) -> Option<u64> {
        match (name, args) {
            ("dx.op.waveReadLaneFirst.i32", &[_, x]) => Some(self.unsigned_max(x, bits, depth - 1)),
            ("dx.op.unaryBits.i32", &[op, x]) => match self.int_k(op)? {
                (_, 31) => Some(32),
                (_, 32 | 33) if self.never_zero(x, depth.min(8)) => Some(31),
                _ => None,
            },
            _ => None,
        }
    }

    /// A raw view's shift guard as `Lower::shifted` makes it, `select(off + shift <u shift,
    /// off, off + shift)` (or its compare turned around, or the select's arms swapped with the
    /// compare negated): `(off, shift, the sum, the compare)`. It is `UMax(off, off + shift)`
    /// for every input (`share_view_shift_bounds`).
    pub(super) fn select_shift_guard(&self, v: V) -> Option<(V, V, V, u32)> {
        let &Op::Select(V::Inst(cmp), t, f) = self.op_of(v)? else { return None };
        let &Op::Cmp(p, a, b) = &self.insts[cmp as usize].op else { return None };
        // `sum <u shift` (the sum wrapped): the select takes `off` on true; or negated.
        let (sum, shift, wrapped_on_true) = match p {
            pred::IULT => (a, b, true),
            pred::IUGT => (b, a, true),
            pred::IUGE => (a, b, false),
            pred::IULE => (b, a, false),
            _ => return None,
        };
        let (off, other) = if wrapped_on_true { (t, f) } else { (f, t) };
        if other != sum {
            return None;
        }
        match *self.op_of(sum)? {
            Op::Bin(Bin::Add, x, y, 0) if (x, y) == (off, shift) || (x, y) == (shift, off) => {
                Some((off, shift, sum, cmp))
            }
            _ => None,
        }
    }

    /// [`VICTORYX_EXACT_OPT`]: drops the shift guard and the 2 GiB bound of a raw access
    /// through a view from a table or the heap (`UMin(select(off + shift <u shift, off, off +
    /// shift), 0x7fff_ffc0)`, [`Self::select_shift_guard`]) where the exact range facts bound
    /// `off + shift` by `0x7fff_ffc0`: then the sum does not pass 2^32 (the select takes the
    /// sum) and is at most the bound (the minimum is the sum), in every lane, for every input.
    /// The access then reads at the sum, as it did, and its offset is open to the wide-load
    /// merge, which keeps every read where it was.
    ///
    /// No pass of the translation without the switch takes that select apart, so it merged
    /// none of these reads; and this runs once nothing more folds before the last merge.
    pub(super) fn drop_proven_view_bounds(&mut self) -> bool {
        if !self.exact_ranges {
            return false;
        }
        let mut repl = vec![None; self.insts.len()];
        let mut any = false;
        for blk in &self.blocks {
            for &id in &blk.body {
                let Some((guard, 0x7fff_ffc0)) = self.umin_limit(&self.insts[id as usize].op) else {
                    continue;
                };
                let Some((_, _, sum, _)) = self.select_shift_guard(guard) else {
                    continue;
                };
                if self.with_exact_ranges(|| self.unsigned_max(sum, 32, 8)) <= 0x7fff_ffc0 {
                    repl[id as usize] = Some(sum);
                    any = true;
                }
            }
        }
        if any {
            self.rewrite_values(&repl);
        }
        any
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Op, Term, V, pred};

    /// A module with `main` and its first block, plus a function giving an unknown `i32`.
    fn kit() -> (Module, usize, V) {
        let mut m = Module::default();
        m.set_exact_ranges(true);
        let void = m.void();
        let i32t = m.int(32);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let b = m.new_block();
        let (k93, k0) = (m.i32(93), m.i32(0));
        let x = m.call(b, tid, vec![k93, k0]);
        (m, b, x)
    }

    fn call1(m: &mut Module, b: usize, name: &str, opcode: u32, x: V) -> V {
        let i32t = m.int(32);
        let ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(ty);
        let f = m.function(name, ty, Some(Attr::ReadNone), false);
        let k = m.i32(opcode);
        m.call(b, f, vec![k, x])
    }

    fn exact(m: &Module, v: V) -> u64 {
        m.with_exact_ranges(|| m.unsigned_max(v, 32, 8))
    }

    /// `or`/`xor` are at most the sum of their operands' bounds, where `possible` smears the
    /// bound to all ones below its top bit: `(x << 9) | 32` is at most `0xffff_fe20`, not
    /// `0xffff_ffff`, so `+ 12` cannot wrap. Only inside the scope.
    #[test]
    fn or_and_xor_are_bounded_by_the_sum_inside_the_scope() {
        let (mut m, b, x) = kit();
        let (k9, k32, k12, k255) = (m.i32(9), m.i32(32), m.i32(12), m.i32(255));
        let hi = m.bin(b, Bin::Shl, x, k9);
        let rec = m.bin(b, Bin::Or, hi, k32);
        assert_eq!(m.unsigned_max(rec, 32, 8), 0xffff_ffff, "outside the scope: as before");
        assert_eq!(exact(&m, rec), 0xffff_fe20);
        let sum = m.bin(b, Bin::Add, rec, k12);
        assert_eq!(exact(&m, sum), 0xffff_fe2c);
        // Small operands: the smear is tighter (0xff | 0xc = 0xff), and stays.
        let small = m.bin(b, Bin::And, x, k255);
        let x2 = m.bin(b, Bin::Xor, small, k12);
        assert_eq!(exact(&m, x2), 0xff);
        // Without the switch the scope changes nothing.
        m.set_exact_ranges(false);
        assert_eq!(exact(&m, rec), 0xffff_ffff);
    }

    /// Inside the scope each `(value, bits, depth)` is bounded once: a tree of `or`/`xor`
    /// whose sides share a node (each level bounds both sides twice, smeared and as a sum)
    /// gives the same bound as level by level, and the memory goes with the scope.
    #[test]
    fn shared_or_trees_are_bounded_once_inside_the_scope() {
        let (mut m, b, x) = kit();
        let k255 = m.i32(255);
        let mut v = m.bin(b, Bin::And, x, k255);
        // Seven levels: the `and` is bounded one above the depth limit.
        for level in 0..7 {
            v = m.bin(b, if level % 2 == 0 { Bin::Or } else { Bin::Xor }, v, v);
        }
        assert_eq!(exact(&m, v), 0xff);
        assert!(m.range_memo.borrow().is_empty(), "cleared with the scope");
        assert_eq!(m.unsigned_max(v, 32, 8), 0xff, "outside the scope: smeared, as before");
        assert!(m.range_memo.borrow().is_empty(), "not kept outside the scope");
        // Nested scopes share the memory until the outer one ends.
        m.with_exact_ranges(|| {
            assert_eq!(exact(&m, v), 0xff);
            assert!(!m.range_memo.borrow().is_empty());
        });
        assert!(m.range_memo.borrow().is_empty());
    }

    /// A lane read is bounded as its operand; `countbits` by 32; `firstbitlo` only of a value
    /// that is never 0 (of 0 it is -1).
    #[test]
    fn lane_reads_and_bit_scans() {
        let (mut m, b, x) = kit();
        let (k255, k1) = (m.i32(255), m.i32(1));
        let small = m.bin(b, Bin::And, x, k255);
        let first = call1(&mut m, b, "dx.op.waveReadLaneFirst.i32", 118, small);
        assert_eq!(exact(&m, first), 255);
        assert_eq!(m.unsigned_max(first, 32, 8), 0xffff_ffff);
        // Not WaveReadLaneAt: the lane read may be inactive, its value undefined.
        let at = {
            let i32t = m.int(32);
            let ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
            m.ptr(ty);
            let f = m.function("dx.op.waveReadLaneAt.i32", ty, Some(Attr::ReadNone), false);
            let k = m.i32(117);
            m.call(b, f, vec![k, small, k1])
        };
        assert_eq!(exact(&m, at), 0xffff_ffff);
        let count = call1(&mut m, b, "dx.op.unaryBits.i32", 31, x);
        assert_eq!(exact(&m, count), 32);
        let low = call1(&mut m, b, "dx.op.unaryBits.i32", 32, x);
        assert_eq!(exact(&m, low), 0xffff_ffff, "x may be 0: firstbitlo -1");
        let ored = m.bin(b, Bin::Or, x, k1);
        let low = call1(&mut m, b, "dx.op.unaryBits.i32", 32, ored);
        assert_eq!(exact(&m, low), 31);
        // firstbitshi is -1 of -1 too: left alone.
        let shi = call1(&mut m, b, "dx.op.unaryBits.i32", 34, ored);
        assert_eq!(exact(&m, shi), 0xffff_ffff);
    }

    /// A loop `for (i = 0; i + 1 != 12; i++)` (the exit an `==`, folded into an `or` with
    /// another exit) bounds `i` by 11; `i + 1 <u 4096` by 4095. Without the test on the
    /// back edge, or entering above the `!=` bound, nothing.
    #[test]
    fn loop_counters_are_bounded_by_their_exit_tests() {
        for (entry, p, k, other_exit, want) in [
            (0u32, pred::EQ, 12u32, true, Some(11u64)),
            (0, pred::IUGE, 4096, false, Some(4095)),
            (5, pred::IUGE, 4096, true, Some(4095)),
            (100, pred::IUGE, 4096, false, Some(4095)),
            // Entering at 20 with `!= 12`: passes 12, runs until it wraps.
            (20, pred::EQ, 12, false, None),
            // A signed test bounds nothing unsigned.
            (0, pred::SGE, 4096, false, None),
        ] {
            let (mut m, pre, x) = kit();
            let i32t = m.int(32);
            let head = m.new_block();
            let exit = m.new_block();
            let (k1, kk, ke) = (m.i32(1), m.i32(k), m.i32(entry));
            m.terminate(pre, Term::Br(head));
            let iv = m.phi(head, i32t);
            let next = m.bin(head, Bin::Add, iv, k1);
            let stop = m.cmp(head, p, next, kk);
            let stop = if other_exit {
                let other = m.cmp(head, pred::EQ, x, k1);
                m.bin(head, Bin::Or, other, stop)
            } else {
                stop
            };
            m.set_phi(iv, vec![(ke, pre), (next, head)]);
            m.terminate(head, Term::CondBr(stop, exit, head));
            m.terminate(exit, Term::Ret);
            let got = exact(&m, iv);
            match want {
                Some(w) => assert_eq!(got, w, "entry {entry}, pred {p}, k {k}"),
                None => assert_eq!(got, 0xffff_ffff, "entry {entry}, pred {p}, k {k}"),
            }
            assert_eq!(m.unsigned_max(iv, 32, 8), 0xffff_ffff, "outside the scope");
        }
    }

    /// The test may be on the counter before the step (`i <u 4095` on the edge to the block
    /// that adds one and goes back), and on the edge into a block with one way in.
    #[test]
    fn a_test_on_the_counter_before_the_step_through_a_latch_block() {
        let (mut m, pre, _) = kit();
        let i32t = m.int(32);
        let head = m.new_block();
        let latch = m.new_block();
        let exit = m.new_block();
        let (k0, k1, k4095) = (m.i32(0), m.i32(1), m.i32(4095));
        m.terminate(pre, Term::Br(head));
        let iv = m.phi(head, i32t);
        let over = m.cmp(head, pred::IUGE, iv, k4095);
        m.terminate(head, Term::CondBr(over, exit, latch));
        let next = m.bin(latch, Bin::Add, iv, k1);
        m.terminate(latch, Term::Br(head));
        m.set_phi(iv, vec![(k0, pre), (next, latch)]);
        m.terminate(exit, Term::Ret);
        assert_eq!(exact(&m, iv), 4095);
        // The same with the latch entered from two blocks: no fact on its edge.
        let (mut m, pre, x) = kit();
        let head = m.new_block();
        let side = m.new_block();
        let latch = m.new_block();
        let exit = m.new_block();
        let (k0, k1, k4095) = (m.i32(0), m.i32(1), m.i32(4095));
        m.terminate(pre, Term::Br(head));
        let iv = m.phi(head, i32t);
        let over = m.cmp(head, pred::IUGE, iv, k4095);
        m.terminate(head, Term::CondBr(over, exit, side));
        let odd = m.cmp(side, pred::EQ, x, k1);
        m.terminate(side, Term::CondBr(odd, latch, latch));
        let next = m.bin(latch, Bin::Add, iv, k1);
        m.terminate(latch, Term::Br(head));
        m.set_phi(iv, vec![(k0, pre), (next, latch)]);
        m.terminate(exit, Term::Ret);
        assert_eq!(exact(&m, iv), 0xffff_ffff);
    }

    /// The bit walk: `m = ballot; if (m) do { i = firstbitlo(readfirstlane(m)); ...; m ^= 1 << i;
    /// } while (m != bit)` (here `m ^ bit != 0` as the `xor`'s operands differ). `i <= 31`.
    #[test]
    fn a_bit_walk_index_is_at_most_31() {
        for guarded in [true, false] {
            let (mut m, pre, x) = kit();
            let i32t = m.int(32);
            let enter = m.new_block();
            let head = m.new_block();
            let latch = m.new_block();
            let exit = m.new_block();
            let (k0, k1, k31) = (m.i32(0), m.i32(1), m.i32(31));
            let none = m.cmp(pre, pred::EQ, x, k0);
            if guarded {
                m.terminate(pre, Term::CondBr(none, exit, enter));
            } else {
                m.terminate(pre, Term::Br(enter));
            }
            m.terminate(enter, Term::Br(head));
            let mask = m.phi(head, i32t);
            let first = call1(&mut m, head, "dx.op.waveReadLaneFirst.i32", 118, mask);
            let low = call1(&mut m, head, "dx.op.unaryBits.i32", 32, first);
            let at = m.bin(head, Bin::And, low, k31);
            let bit = m.bin(head, Bin::Shl, k1, at);
            let last = m.cmp(head, pred::EQ, first, bit);
            m.terminate(head, Term::CondBr(last, exit, latch));
            let rest = m.bin(latch, Bin::Xor, bit, first);
            m.terminate(latch, Term::Br(head));
            m.set_phi(mask, vec![(x, enter), (rest, latch)]);
            m.terminate(exit, Term::Ret);
            let want = if guarded { 31 } else { 0xffff_ffff };
            assert_eq!(exact(&m, low), want, "entry guarded by m != 0: {guarded}");
        }
    }

    /// The bit walk as the translation makes it: the `m != bit` test in the loop's body, the
    /// way back from a latch block below it that tests a watchdog counter. The test above the
    /// latch holds on the way back (the latch is entered from the body only): `i <= 31`. Not
    /// when the latch has a second way in that skips the test, nor when the test is the other
    /// way round (the walk goes back where `m == bit`).
    #[test]
    fn a_bit_walk_tested_above_a_conditional_latch() {
        for (case, want) in [("tested", 31), ("second way in", 0xffff_ffff), ("back on equal", 0xffff_ffff)] {
            let (mut m, pre, x) = kit();
            let i32t = m.int(32);
            let enter = m.new_block();
            let head = m.new_block();
            let latch = m.new_block();
            let other = m.new_block();
            let exit = m.new_block();
            let (k0, k1, k31, k144) = (m.i32(0), m.i32(1), m.i32(31), m.i32(144));
            let none = m.cmp(pre, pred::EQ, x, k0);
            m.terminate(pre, Term::CondBr(none, exit, enter));
            m.terminate(enter, Term::Br(head));
            let mask = m.phi(head, i32t);
            let count = m.phi(head, i32t);
            let first = call1(&mut m, head, "dx.op.waveReadLaneFirst.i32", 118, mask);
            let low = call1(&mut m, head, "dx.op.unaryBits.i32", 32, first);
            let at = m.bin(head, Bin::And, low, k31);
            let bit = m.bin(head, Bin::Shl, k1, at);
            let last = m.cmp(head, pred::EQ, first, bit);
            let tick = m.bin(head, Bin::Add, count, k1);
            let rest = m.bin(head, Bin::Xor, bit, first);
            match case {
                "back on equal" => m.terminate(head, Term::CondBr(last, latch, exit)),
                "second way in" => {
                    // Lanes with bit 1 lowest go to the latch straight, untested.
                    let odd = m.cmp(head, pred::EQ, low, k1);
                    m.terminate(head, Term::CondBr(odd, latch, other));
                    m.terminate(other, Term::CondBr(last, exit, latch));
                }
                _ => m.terminate(head, Term::CondBr(last, exit, latch)),
            }
            let alive = m.cmp(latch, pred::IULT, tick, k144);
            m.terminate(latch, Term::CondBr(alive, head, exit));
            m.set_phi(mask, vec![(x, enter), (rest, latch)]);
            m.set_phi(count, vec![(k0, enter), (tick, latch)]);
            if case != "second way in" {
                m.terminate(other, Term::Ret);
            }
            m.terminate(exit, Term::Ret);
            assert_eq!(exact(&m, low), want, "{case}");
        }
    }

    /// The pass drops `UMin(select(off + shift <u shift, off, off + shift), 0x7fff_ffc0)` to
    /// `off + shift` where the facts bound the sum by `0x7fff_ffc0`; not where they do not, not
    /// for a select of another form (here its arms swapped), not without the switch.
    #[test]
    fn proven_view_bounds_are_dropped_and_only_those() {
        for (mask_k, guard, on, dropped) in [
            (0xffff, true, true, true),
            (0x7fff_ff00, true, true, true),
            (0x7fff_fff8, true, true, false),
            (0xffff, false, true, false),
            (0xffff, true, false, false),
        ] {
            let (mut m, b, x) = kit();
            m.set_exact_ranges(on);
            let i32t = m.int(32);
            let ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
            m.ptr(ty);
            let bin = m.function("dx.op.binary.i32", ty, Some(Attr::ReadNone), false);
            let void = m.void();
            let sink_ty = m.func_ty(void, vec![i32t]);
            m.ptr(sink_ty);
            let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);
            let (km, k12, k40, kl) = (m.i32(mask_k), m.i32(12), m.i32(40), m.i32(0x7fff_ffc0));
            let off = m.bin(b, Bin::And, x, km);
            let shift = m.bin(b, Bin::And, x, k12);
            let sum = m.bin(b, Bin::Add, off, shift);
            let wrapped = m.cmp(b, pred::IULT, sum, shift);
            let chosen = if guard { m.select(b, wrapped, off, sum) } else { m.select(b, wrapped, sum, off) };
            let clamp = m.call(b, bin, vec![k40, chosen, kl]);
            let V::Inst(user) = m.call(b, sink, vec![clamp]) else { unreachable!() };
            m.terminate(b, Term::Ret);
            assert_eq!(m.drop_proven_view_bounds(), dropped, "mask {mask_k:#x} guard {guard} on {on}");
            let Op::Call(_, ref args) = m.insts[user as usize].op else { unreachable!() };
            assert_eq!(args[0] == sum, dropped);
        }
    }

    /// [`Module::select_shift_guard`] knows the guard in each of its four spellings and
    /// nothing else: not a select whose other arm is not the sum, not a sum of other values,
    /// not a signed compare.
    #[test]
    fn the_select_shift_guard_in_its_spellings() {
        let (mut m, b, x) = kit();
        let (k7, k12) = (m.i32(7), m.i32(12));
        let off = m.bin(b, Bin::And, x, k7);
        let shift = m.bin(b, Bin::And, x, k12);
        let sum = m.bin(b, Bin::Add, shift, off);
        let other = m.bin(b, Bin::Add, off, off);
        let lt = m.cmp(b, pred::IULT, sum, shift);
        let gt = m.cmp(b, pred::IUGT, shift, sum);
        let ge = m.cmp(b, pred::IUGE, sum, shift);
        let le = m.cmp(b, pred::IULE, shift, sum);
        let slt = m.cmp(b, pred::SLT, sum, shift);
        let found = |m: &Module, v: V| m.select_shift_guard(v).map(|(o, s, t, _)| (o, s, t));
        for (c, wrapped_on_true) in [(lt, true), (gt, true), (ge, false), (le, false)] {
            let g = if wrapped_on_true { m.select(b, c, off, sum) } else { m.select(b, c, sum, off) };
            assert_eq!(found(&m, g), Some((off, shift, sum)));
            let swapped = if wrapped_on_true { m.select(b, c, sum, off) } else { m.select(b, c, off, sum) };
            assert_eq!(found(&m, swapped), None);
        }
        let not_sum = m.select(b, lt, off, other);
        assert_eq!(found(&m, not_sum), None);
        let signed = m.select(b, slt, off, sum);
        assert_eq!(found(&m, signed), None);
    }
}
#[cfg(test)]
mod range_extra_tests {
    use super::super::super::Attr;
    use super::*;

    fn kit() -> (Module, usize, V) {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let b = m.new_block();
        let (k93, k0) = (m.i32(93), m.i32(0));
        let x = m.call(b, tid, vec![k93, k0]);
        (m, b, x)
    }

    #[test]
    fn never_zero_follows_or_select_and_lane_first() {
        let (mut m, b, x) = kit();
        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let c2 = m.i32(2);
        let i32t = m.int(32);
        let z = m.bin(b, Bin::Sub, x, c2);

        assert!(m.never_zero(c1, 8));
        assert!(
            m.never_zero(c1, 0),
            "constants answer before the depth check"
        );
        assert!(!m.never_zero(c0, 8));
        assert!(!m.never_zero(x, 8));
        assert!(!m.never_zero(x, 0));

        let or1 = m.bin(b, Bin::Or, x, c1);
        let or_xx = m.bin(b, Bin::Or, x, z);
        assert!(m.never_zero(or1, 2));
        assert!(!m.never_zero(or1, 0), "depth stops before the op");
        assert!(!m.never_zero(or_xx, 2));
        let sel_kk = m.select(b, x, c1, c2);
        let sel_xk = m.select(b, x, x, c1);
        assert!(m.never_zero(sel_kk, 2));
        assert!(!m.never_zero(sel_xk, 2));

        let sig = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(sig);
        let lane = m.function(
            "dx.op.waveReadLaneFirst.i32",
            sig,
            Some(Attr::ReadNone),
            false,
        );
        let lane1 = m.call(b, lane, vec![c0, c1]);
        let lane_x = m.call(b, lane, vec![c0, x]);
        assert!(m.never_zero(lane1, 2));
        assert!(!m.never_zero(lane_x, 2));
        let sig3 = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(sig3);
        let lane3 = m.function(
            "dx.op.waveReadLaneFirst.i32",
            sig3,
            Some(Attr::ReadNone),
            false,
        );
        let long_lane = m.call(b, lane3, vec![c0, c1, c1]);
        assert!(!m.never_zero(long_lane, 2), "three arguments do not match");
        let at = m.function("dx.op.waveReadLaneAt.i32", sig, Some(Attr::ReadNone), false);
        let at_call = m.call(b, at, vec![c0, c1]);
        assert!(!m.never_zero(at_call, 2), "another name does not match");

        let empty = m.phi(b, i32t);
        assert!(!m.never_zero(empty, 3));
        let p = m.phi(b, i32t);
        m.set_phi(p, vec![(c1, b), (c2, b)]);
        assert!(m.never_zero(p, 3), "each incoming value is never 0");
        let q = m.phi(b, i32t);
        m.set_phi(q, vec![(x, b)]);
        assert!(
            !m.never_zero(q, 3),
            "unknown incoming form has no edge to h"
        );
    }

    fn edge_phi(which: u8) -> bool {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let entry = m.new_block();
        let mid = m.new_block();
        let h = m.new_block();
        let other = m.new_block();
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k93 = m.i32(93);
        let x = m.call(entry, tid, vec![k93, k0]);
        let z = m.call(entry, tid, vec![k93, k1]);
        let (cond, incoming) = match which {
            0 => (m.cmp(entry, pred::NE, x, k0), x),
            1 => (m.cmp(entry, pred::IUGT, x, k0), x),
            2 => (m.cmp(entry, pred::EQ, x, k1), x),
            3 => (m.cmp(entry, pred::EQ, x, k0), x),
            4 => (m.cmp(entry, pred::IULT, k0, x), x),
            5 => {
                let d = m.bin(entry, Bin::Sub, x, z);
                (m.cmp(entry, pred::NE, x, z), d)
            }
            6 => {
                let d = m.bin(entry, Bin::Xor, x, z);
                (m.cmp(entry, pred::NE, x, z), d)
            }
            7 => {
                let d = m.bin(entry, Bin::Add, x, z);
                (m.cmp(entry, pred::NE, x, z), d)
            }
            8 => (m.cmp(entry, pred::EQ, x, k0), x),
            _ => (m.cmp(entry, pred::NE, x, k0), x),
        };
        let phi = m.phi(h, i32t);
        if which == 9 {
            m.set_phi(phi, vec![(incoming, mid)]);
            m.terminate(entry, Term::CondBr(cond, mid, other));
            m.terminate(mid, Term::Br(h));
        } else {
            m.set_phi(phi, vec![(incoming, entry)]);
            if which == 8 {
                m.terminate(entry, Term::CondBr(cond, other, h));
            } else {
                m.terminate(entry, Term::CondBr(cond, h, other));
            }
            m.terminate(mid, Term::Ret);
        }
        m.terminate(h, Term::Ret);
        m.terminate(other, Term::Ret);
        m.never_zero(phi, 3)
    }

    #[test]
    fn never_zero_reads_the_compare_that_took_the_edge() {
        assert!(edge_phi(0), "x != 0 on the true edge");
        assert!(edge_phi(1), "x >u 0 on the true edge");
        assert!(edge_phi(2), "x == 1 on the true edge");
        assert!(!edge_phi(3), "x == 0 says nothing about zero");
        assert!(edge_phi(4), "0 <u x turned around");
        assert!(edge_phi(5), "Sub(x, z) with x != z");
        assert!(edge_phi(6), "Xor(x, z) with x != z");
        assert!(!edge_phi(7), "Add(x, z) with x != z");
        assert!(edge_phi(8), "x == 0 on the false edge is x != 0");
        assert!(
            edge_phi(9),
            "compare one jump back up the single-predecessor chain"
        );
    }

    #[test]
    fn call_range_bounds_lane_reads_and_bit_scans() {
        let (mut m, b, x) = kit();
        let k1 = m.i32(1);
        let k31 = m.i32(31);
        let k32 = m.i32(32);
        let k33 = m.i32(33);
        let k34 = m.i32(34);
        let k255 = m.i32(255);
        let small = m.bin(b, Bin::And, x, k255);
        let ored = m.bin(b, Bin::Or, x, k1);
        let full = u64::from(u32::MAX);

        assert_eq!(
            m.call_range("dx.op.waveReadLaneFirst.i32", &[k1, small], 32, 4),
            Some(255)
        );
        assert_eq!(
            m.call_range("dx.op.waveReadLaneFirst.i32", &[k1, x], 32, 4),
            Some(full)
        );
        assert_eq!(
            m.call_range("dx.op.waveReadLaneFirst.i32", &[k1], 32, 4),
            None
        );
        assert_eq!(
            m.call_range("dx.op.waveReadLaneAt.i32", &[k1, small], 32, 4),
            None
        );

        assert_eq!(
            m.call_range("dx.op.unaryBits.i32", &[k31, x], 32, 4),
            Some(32)
        );
        assert_eq!(
            m.call_range("dx.op.unaryBits.i32", &[k32, ored], 32, 4),
            Some(31)
        );
        assert_eq!(
            m.call_range("dx.op.unaryBits.i32", &[k33, ored], 32, 4),
            Some(31)
        );
        assert_eq!(m.call_range("dx.op.unaryBits.i32", &[k32, x], 32, 4), None);
        assert_eq!(
            m.call_range("dx.op.unaryBits.i32", &[k34, ored], 32, 4),
            None
        );
        assert_eq!(m.call_range("dx.op.unaryBits.i32", &[x, ored], 32, 4), None);
        assert_eq!(
            m.call_range("dx.op.unaryBits.i32", &[k31, x, k1], 32, 4),
            None
        );
        assert_eq!(
            m.call_range("dx.op.unaryBits.i32", &[k31, x], 32, 0),
            Some(32)
        );
        assert_eq!(m.call_range("dx.op.other.i32", &[k31, x], 32, 4), None);
    }
}
