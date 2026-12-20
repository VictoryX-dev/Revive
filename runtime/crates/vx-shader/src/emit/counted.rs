//! Loops that count to a literal: a loop whose one back edge is taken on a
//! compare of a counter with a constant, where the counter starts at a
//! constant and is stepped by a constant once a pass, ends after a number
//! of passes the code states. The lowering leaves the iteration limit
//! (`lower::LOOP_LIMIT`) off such a loop: the limit is for a loop whose end
//! depends on data, and it cut these short where the title counts past it
//! (three pixel programs that take 1,024 samples a pixel were left after
//! 128: a run's loop report).
//!
//! The shape, on the IR's values: the header has one back edge, from a
//! block that ends in `s_cbranch_scc0` or `s_cbranch_scc1`; SCC there is
//! made by `s_cmp_*` or `s_cmpk_*` (32 bits) of a value with a constant;
//! that value is one of the header's joins plus a constant (through
//! `s_add_*`, `s_sub_*`, `s_addk_i32` of constants and plain copies: a
//! loop the title's compiler unrolled steps its counter several times a
//! pass), and the join takes a constant from every entry and itself plus a
//! constant from the back edge. The values are SSA, so each is that
//! function of the join wherever its instruction stands in the loop; a
//! scalar instruction runs in every thread that reaches it
//! (`structure::Structured::guards`), so every thread makes the same
//! passes.
//!
//! Loops that walk the bits of a scalar mask are left without the limit
//! too ([`Counted::walk_passes`]; `VICTORYX_BOUNDED_LOOPS=0` keeps it on
//! them): they end within one pass more than the mask has bits, whatever
//! the mask.

use rustc_hash::FxHashMap as HashMap;

use crate::gfx10::{Fields, Operand};
use crate::ir::{Exit, Inst, Program, Reg, Value};

/// The most passes a count is followed for. A loop that counts further is
/// not told from one that does not end, and keeps the limit.
const FOLLOWED: u32 = 1 << 20;

#[derive(Clone, Copy)]
enum Rel {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
}

fn holds(rel: Rel, signed: bool, a: u32, b: u32) -> bool {
    let order = if signed { (a as i32).cmp(&(b as i32)) } else { a.cmp(&b) };
    match rel {
        Rel::Eq => order.is_eq(),
        Rel::Ne => order.is_ne(),
        Rel::Gt => order.is_gt(),
        Rel::Ge => order.is_ge(),
        Rel::Lt => order.is_lt(),
        Rel::Le => order.is_le(),
    }
}

fn immediate(op: Operand) -> Option<u32> {
    match op {
        // (the integers 0 to 64 and -1 to -16; not the floats and the flags)
        Operand::Const(c @ 128..=208) => crate::resource::inline(c),
        Operand::Literal(n) => Some(n),
        _ => None,
    }
}

/// A 32-bit scalar compare of a register with a constant: the relation,
/// whether it is signed, the constant, and the register's value.
fn compare(inst: &Inst) -> Option<(Rel, bool, u32, Value)> {
    let name = inst.name();
    let (immediate_form, rest) = match name.strip_prefix("s_cmpk_") {
        Some(rest) => (true, rest),
        None => (false, name.strip_prefix("s_cmp_")?),
    };
    let (rel, ty) = rest.split_once('_')?;
    let signed = match ty {
        "i32" => true,
        "u32" => false,
        _ => return None,
    };
    let rel = match rel {
        "eq" => Rel::Eq,
        "lg" => Rel::Ne,
        "gt" => Rel::Gt,
        "ge" => Rel::Ge,
        "lt" => Rel::Lt,
        "le" => Rel::Le,
        _ => return None,
    };
    let Fields::Sop { src, imm, .. } = &inst.fields else { return None };
    let k = match (immediate_form, src.as_slice(), imm) {
        (true, [Operand::Scalar { dwords: 1, .. }], Some(k)) => {
            if signed {
                *k as i16 as i32 as u32
            } else {
                u32::from(*k)
            }
        }
        (false, [Operand::Scalar { dwords: 1, .. }, k], _) => immediate(*k)?,
        _ => return None,
    };
    let [(Reg::S(_), v)] = inst.reads.as_slice() else { return None };
    Some((rel, signed, k, *v))
}

/// A register stepped by a constant: the value stepped and the step.
fn stepped(inst: &Inst) -> Option<(Value, u32)> {
    let Fields::Sop { src, imm, .. } = &inst.fields else { return None };
    let [(Reg::S(_), from)] = inst.reads.as_slice() else { return None };
    let step = match (inst.name(), src.as_slice(), imm) {
        ("s_add_i32" | "s_add_u32", [Operand::Scalar { dwords: 1, .. }, k], _)
        | ("s_add_i32" | "s_add_u32", [k, Operand::Scalar { dwords: 1, .. }], _) => immediate(*k)?,
        ("s_sub_i32" | "s_sub_u32", [Operand::Scalar { dwords: 1, .. }, k], _) => immediate(*k)?.wrapping_neg(),
        ("s_addk_i32", [], Some(k)) => *k as i16 as i32 as u32,
        _ => return None,
    };
    (step != 0).then_some((*from, step))
}

/// A program's values by the instruction that makes each.
pub(super) struct Counted<'a> {
    p: &'a Program,
    made: HashMap<Value, (usize, usize)>,
}

impl<'a> Counted<'a> {
    pub(super) fn new(p: &'a Program) -> Self {
        let mut made = HashMap::default();
        for (b, block) in p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                for &(_, v) in &inst.writes {
                    made.insert(v, (b, i));
                }
            }
        }
        Self { p, made }
    }

    fn inst(&self, v: Value) -> Option<&'a Inst> {
        let &(b, i) = self.made.get(&v)?;
        Some(&self.p.blocks[b].insts[i])
    }

    /// `v`, or the value it is a plain copy of (`s_mov_b32` of a register).
    fn source(&self, mut v: Value) -> Value {
        for _ in 0..8 {
            let Some(inst) = self.inst(v) else { break };
            let Fields::Sop { src, .. } = &inst.fields else { break };
            let ("s_mov_b32", [Operand::Scalar { dwords: 1, .. }], [(Reg::S(_), from)]) =
                (inst.name(), src.as_slice(), inst.reads.as_slice())
            else {
                break;
            };
            v = *from;
        }
        v
    }

    /// `v` as a value plus a constant: the value under its constant steps
    /// and plain copies.
    fn plus(&self, v: Value) -> (Value, u32) {
        let (mut v, mut by) = (self.source(v), 0u32);
        for _ in 0..64 {
            let Some((from, step)) = self.inst(v).and_then(stepped) else { break };
            by = by.wrapping_add(step);
            v = self.source(from);
        }
        (v, by)
    }

    /// The constant `v` is, where one instruction says so.
    fn constant(&self, v: Value) -> Option<u32> {
        let inst = self.inst(self.source(v))?;
        let Fields::Sop { src, imm, .. } = &inst.fields else { return None };
        match (inst.name(), src.as_slice(), imm) {
            ("s_mov_b32", [k], _) => immediate(*k),
            ("s_movk_i32", [], Some(k)) => Some(*k as i16 as i32 as u32),
            _ => None,
        }
    }

    /// The loop at `header`'s one back edge, if it is taken on SCC: its
    /// place among the header's predecessors, the SCC value the latch
    /// branches on, and whether the back edge is taken when SCC is set.
    fn back_edge(&self, header: usize, back: impl Fn(usize) -> bool) -> Option<(usize, Value, bool)> {
        let h = &self.p.blocks[header];
        let mut latches = h.preds.iter().enumerate().filter(|&(_, &q)| back(q));
        let (at, &latch) = latches.next()?;
        if latches.next().is_some() {
            return None;
        }
        let l = &self.p.blocks[latch];
        let Exit::Branch { taken, not_taken } = l.exit else { return None };
        if (taken == header) == (not_taken == header) {
            return None;
        }
        let branch = l.insts.last()?;
        let on = match branch.name() {
            "s_cbranch_scc1" => true,
            "s_cbranch_scc0" => false,
            _ => return None,
        };
        let scc = branch.reads.iter().find(|r| r.0 == Reg::Scc)?.1;
        Some((at, scc, on == (taken == header)))
    }

    /// The passes the loop at `header` makes each time it is entered, if it
    /// counts to a literal (the module's comment). `back` tells the
    /// header's predecessors that are back edges.
    pub(super) fn passes(&self, header: usize, back: impl Fn(usize) -> bool) -> Option<u32> {
        let h = &self.p.blocks[header];
        // The back edge is taken while the compare gives `stays`.
        let (at, scc, stays) = self.back_edge(header, back)?;
        let (rel, signed, k, tested) = compare(self.inst(scc)?)?;
        // The join the test reads, and what the back edge gives it.
        let (join, ahead) = self.plus(tested);
        let join = h.phis.iter().find(|f| f.value == join)?;
        if join.args.len() != h.preds.len() {
            return None;
        }
        let (mut start, mut step) = (None, 0);
        for (i, &arg) in join.args.iter().enumerate() {
            if i == at {
                let (from, by) = self.plus(arg);
                if from != join.value || by == 0 {
                    return None;
                }
                step = by;
            } else {
                let c = self.constant(arg)?;
                if start.is_some_and(|s| s != c) {
                    return None;
                }
                start = Some(c);
            }
        }
        let mut c = start?;
        for n in 1..=FOLLOWED {
            if holds(rel, signed, c.wrapping_add(ahead), k) != stays {
                return Some(n);
            }
            c = c.wrapping_add(step);
        }
        None
    }

    /// The most passes the loop at `header` makes each time it is entered,
    /// if it walks the bits of a scalar mask (`VICTORYX_BOUNDED_LOOPS`,
    /// [`bounded_loops`]): 33 for a 32-bit mask, 65 for a 64-bit one.
    ///
    /// The shape: the mask is a join of the header (one per dword), what
    /// enters it is anything (data); each pass makes the next mask from it
    /// by an instruction that keeps 0 at 0 and brings a mask of n bits to 0
    /// in at most n passes ([`Self::drained`]), the back edge gives the
    /// joins that next mask, and the back edge is taken exactly while it is
    /// not 0: on SCC from `s_cmp_lg`/`s_cmp_gt` (unsigned) of it with 0,
    /// the back edge taken when set; from `s_cmp_eq` with 0, taken when
    /// clear; or from the instruction itself (`s_andn2`, `s_and`, the
    /// shifts set SCC when their result is not 0), taken when set. The
    /// mask is then 0 after at most n passes, and the pass that makes it 0
    /// ends the loop (a mask that enters as 0 stays 0 and ends the first):
    /// n + 1 passes at most, whatever the data. A
    /// scalar instruction runs in every thread that reaches it, so every
    /// thread makes the same passes (as for [`Self::passes`]).
    ///
    /// The families follow larp-more-better's `bounded_loops`
    /// (`bitmask_drain_max_iters`; larp-more-better/larp-more-better
    /// 2f3d9c9, GPL-3.0-or-later), there on the translated code, here on
    /// the console's scalar instructions before translation.
    pub(super) fn walk_passes(&self, header: usize, back: impl Fn(usize) -> bool) -> Option<u32> {
        let h = &self.p.blocks[header];
        let (at, scc, stays) = self.back_edge(header, back)?;
        let maker = self.inst(scc)?;
        // The mask after a pass, by dwords, and the instruction that made it.
        let (after, drain) = match zero_test(maker, stays) {
            Some(tested) => {
                let tested: Vec<Value> = match tested.as_slice() {
                    [v] => vec![self.source(*v)],
                    _ => tested,
                };
                let drain = self.inst(tested[0])?;
                (tested, drain)
            }
            None if stays && sets_scc_by_result(maker) => (written(maker)?, maker),
            None => return None,
        };
        if written(drain)? != after {
            return None;
        }
        let before = self.drained(drain)?;
        if before.len() != after.len() {
            return None;
        }
        // Each dword of the mask a join of the header, given the next
        // mask's dword by the back edge.
        for (&b, &a) in before.iter().zip(&after) {
            let join = h.phis.iter().find(|f| f.value == b)?;
            if join.args.len() != h.preds.len() || self.source(join.args[at]) != a {
                return None;
            }
        }
        Some(32 * before.len() as u32 + 1)
    }

    /// The mask `drain` makes the next mask of, by dwords, if it keeps 0
    /// at 0 and brings a mask of n bits to 0 in at most n passes:
    ///
    /// - `s_andn2_b32/b64 m, b` with `b = s_lshl_b32/b64 1, s_ff1_i32_b32/b64 m`
    ///   (takes the lowest set bit off; of 0, nothing is left to take);
    /// - `s_bitset0_b32/b64 m, s_ff1_i32_b32/b64 m` (the same bit);
    /// - `s_and_b32 m, m - 1` (the lowest set bit, Kernighan's way; 32 bits);
    /// - `s_lshr_b32/b64` or `s_lshl_b32/b64` of `m` by a constant 1 or more
    ///   below the width (zeros come in, so n / k passes leave 0).
    fn drained(&self, drain: &Inst) -> Option<Vec<Value>> {
        let Fields::Sop { dst, src, .. } = &drain.fields else { return None };
        let name = drain.name();
        let (op, dwords) = match name.rsplit_once('_') {
            Some((op, "b32")) => (op, 1),
            Some((op, "b64")) => (op, 2),
            _ => return None,
        };
        let mask = |o: &Operand| self.sources(drain, o).filter(|m| m.len() == dwords);
        match (op, src.as_slice()) {
            ("s_andn2", [m, b]) => {
                let m = mask(m)?;
                let b = self.sources(drain, b)?;
                let bit = self.inst(*b.first()?)?;
                let ("s_lshl", [one, at]) = (bit.name().strip_suffix(width(dwords))?, bit_fields(bit)?) else {
                    return None;
                };
                if written(bit)? != b || !matches!(immediate(*one), Some(1)) {
                    return None;
                }
                self.lowest_bit_of(bit, at, &m, dwords).then_some(m)
            }
            ("s_bitset0", [at]) => {
                let m = mask(dst.as_ref()?)?;
                self.lowest_bit_of(drain, at, &m, dwords).then_some(m)
            }
            ("s_and", [x, y]) if dwords == 1 => {
                let (x, y) = (mask(x)?, mask(y)?);
                let less_one = |m: Value, t: Value| self.plus(t) == (m, u32::MAX);
                if less_one(x[0], y[0]) {
                    Some(x)
                } else if less_one(y[0], x[0]) {
                    Some(y)
                } else {
                    None
                }
            }
            ("s_lshr" | "s_lshl", [m, k]) => {
                if !(1..32 * dwords as u32).contains(&immediate(*k)?) {
                    return None;
                }
                mask(m)
            }
            _ => None,
        }
    }

    /// Whether `at`, an operand of `inst`, is `s_ff1_i32_b32/b64` of the
    /// mask `m` (`dwords` wide): the index of its lowest set bit.
    fn lowest_bit_of(&self, inst: &Inst, at: &Operand, m: &[Value], dwords: usize) -> bool {
        let Some(index) = self.sources(inst, at) else { return false };
        let [index] = index.as_slice() else { return false };
        let Some(ff1) = self.inst(*index) else { return false };
        let Fields::Sop { src, .. } = &ff1.fields else { return false };
        ff1.name() == ["s_ff1_i32_b32", "s_ff1_i32_b64"][dwords - 1]
            && matches!(src.as_slice(), [of] if self.sources(ff1, of).is_some_and(|of| of == m))
    }

    /// The values `inst` reads through the scalar operand `o`, by dwords,
    /// each under its plain copies ([`Self::source`]).
    fn sources(&self, inst: &Inst, o: &Operand) -> Option<Vec<Value>> {
        let &Operand::Scalar { code, dwords } = o else { return None };
        (0..dwords).map(|k| Some(self.source(inst.read(Reg::S(code.checked_add(k)?))?))).collect()
    }
}

/// Whether loops that walk the bits of a scalar mask get no iteration limit
/// ([`Counted::walk_passes`], `VICTORYX_BOUNDED_LOOPS`): on unless the
/// variable says `0`, `off`, `false` or `no`, which keeps the limit on such
/// a loop as before. Exact: such a loop ends within 65 passes, far below
/// the limit (`super::lower::LOOP_LIMIT`), so the limit never stops it and
/// only its counter goes. Part of the shader cache's key (`crate::SWITCHES`).
pub(super) fn bounded_loops() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| bounded_loops_value(std::env::var_os("VICTORYX_BOUNDED_LOOPS").as_deref()))
}

/// [`bounded_loops`] of the variable's value (`None`: not set, which is on).
fn bounded_loops_value(value: Option<&std::ffi::OsStr>) -> bool {
    !value.is_some_and(|v| {
        matches!(v.to_string_lossy().trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

/// `"_b32"` or `"_b64"`.
fn width(dwords: usize) -> &'static str {
    if dwords == 2 { "_b64" } else { "_b32" }
}

/// The source operands of a scalar instruction.
fn bit_fields(inst: &Inst) -> Option<&[Operand]> {
    let Fields::Sop { src, .. } = &inst.fields else { return None };
    Some(src)
}

/// The values a scalar instruction writes to its destination, by dwords.
fn written(inst: &Inst) -> Option<Vec<Value>> {
    let Fields::Sop { dst: Some(Operand::Scalar { code, dwords }), .. } = &inst.fields else { return None };
    (0..*dwords).map(|k| inst.write(Reg::S(code.checked_add(k)?))).collect()
}

/// Whether a scalar instruction sets SCC when its result is not 0, and
/// takes bits off (see [`Counted::drained`] for which take one each pass).
fn sets_scc_by_result(inst: &Inst) -> bool {
    matches!(
        inst.name(),
        "s_andn2_b32" | "s_andn2_b64" | "s_and_b32" | "s_lshr_b32" | "s_lshr_b64" | "s_lshl_b32" | "s_lshl_b64"
    )
}

/// The mask, by dwords, a compare with 0 tests for not 0, if the back edge
/// is taken exactly while it is not 0 (`stays`: taken when SCC is set).
fn zero_test(inst: &Inst, stays: bool) -> Option<Vec<Value>> {
    if let Some((rel, signed, 0, v)) = compare(inst) {
        let not_zero = match rel {
            Rel::Ne => true,
            Rel::Gt if !signed => true,
            Rel::Eq => false,
            _ => return None,
        };
        return (not_zero == stays).then(|| vec![v]);
    }
    let not_zero = match inst.name() {
        "s_cmp_lg_u64" => true,
        "s_cmp_eq_u64" => false,
        _ => return None,
    };
    let Fields::Sop { src, .. } = &inst.fields else { return None };
    let [Operand::Scalar { code, dwords: 2 }, k] = src.as_slice() else { return None };
    if immediate(*k) != Some(0) || not_zero != stays {
        return None;
    }
    (0..2).map(|i| inst.read(Reg::S(code.checked_add(i)?))).collect()
}

#[cfg(test)]
mod walk_tests {
    use super::Counted;

    const fn sop1(op: u32, sdst: u32, ssrc0: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | op << 8 | ssrc0
    }
    const fn sop2(op: u32, sdst: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0x8000_0000 | op << 23 | sdst << 16 | ssrc1 << 8 | ssrc0
    }
    const fn sopc(op: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0xBF00_0000 | op << 16 | ssrc1 << 8 | ssrc0
    }
    /// A branch by `offset` dwords from the next instruction.
    const fn sopp(op: u32, offset: i16) -> u32 {
        0xBF80_0000 | op << 16 | offset as u16 as u32
    }
    const fn inline(n: u32) -> u32 {
        128 + n
    }
    const MINUS_ONE: u32 = 193;
    const S_ENDPGM: u32 = 0xBF81_0000;

    const S_MOV_B32: u32 = 0x03;
    const S_MOV_B64: u32 = 0x04;
    const S_FF1_I32_B32: u32 = 0x13;
    const S_FF1_I32_B64: u32 = 0x14;
    const S_BITSET0_B32: u32 = 0x1B;
    const S_BITSET0_B64: u32 = 0x1C;

    const S_SUB_U32: u32 = 0x01;
    const S_ADD_I32: u32 = 0x02;
    const S_AND_B32: u32 = 0x0E;
    const S_ANDN2_B32: u32 = 0x14;
    const S_ANDN2_B64: u32 = 0x15;
    const S_LSHL_B32: u32 = 0x1E;
    const S_LSHL_B64: u32 = 0x1F;
    const S_LSHR_B32: u32 = 0x20;

    const S_CMP_EQ_U32: u32 = 0x06;
    const S_CMP_LG_U32: u32 = 0x07;
    const S_CMP_GT_U32: u32 = 0x08;
    const S_CMP_LG_U64: u32 = 0x13;

    const S_BRANCH: u32 = 0x02;
    const S_CBRANCH_SCC0: u32 = 0x04;
    const S_CBRANCH_SCC1: u32 = 0x05;

    /// The bound [`Counted::walk_passes`] finds for the one loop of the
    /// program `words` (checked to decode as `names`), and what
    /// [`Counted::passes`] finds for it.
    fn walk(words: &[u32], names: &[&str]) -> (Option<u32>, Option<u32>) {
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let decoded: Vec<&str> = crate::gfx10::decode(&code).unwrap().iter().map(|i| i.name().unwrap_or("?")).collect();
        assert_eq!(decoded, names);
        let p = crate::ir::build(&code, true, 8).unwrap();
        let mut rpo = vec![usize::MAX; p.blocks.len()];
        for (n, b) in crate::ir::reverse_postorder(&p.blocks).into_iter().enumerate() {
            rpo[b] = n;
        }
        let rpo = &rpo;
        let back_of = |b: usize| move |q: usize| rpo[q] != usize::MAX && rpo[b] <= rpo[q];
        let headers: Vec<usize> = (0..p.blocks.len())
            .filter(|&b| rpo[b] != usize::MAX && p.blocks[b].preds.iter().any(|&q| back_of(b)(q)))
            .collect();
        let [header] = headers.as_slice() else { panic!("one loop, found {headers:?}") };
        let c = Counted::new(&p);
        (c.walk_passes(*header, back_of(*header)), c.passes(*header, back_of(*header)))
    }

    /// `s_mov_b32 s4, s0` (the mask: data), the loop's `body` and its
    /// latch's branch back to the first of them, then the end.
    fn loop_of(body: &[u32], branch: u32) -> Vec<u32> {
        let mut w = vec![sop1(S_MOV_B32, 4, 0)];
        w.extend(body);
        w.push(sopp(branch, -(body.len() as i16 + 1)));
        w.push(S_ENDPGM);
        w
    }

    /// The lowest-bit walks of a 32-bit mask: `m &= ~(1 << ff1(m))` and
    /// `bitset0(m, ff1(m))`, tested by compares with 0 either way round or
    /// by the SCC of `s_andn2` itself.
    #[test]
    fn walks_by_the_lowest_set_bit_end_within_33_passes() {
        let take = [sop1(S_FF1_I32_B32, 5, 4), sop2(S_LSHL_B32, 6, inline(1), 5), sop2(S_ANDN2_B32, 4, 4, 6)];
        let names = ["s_mov_b32", "s_ff1_i32_b32", "s_lshl_b32", "s_andn2_b32"];
        let with = |extra: &[u32]| [&take[..], extra].concat();

        let words = loop_of(&with(&[sopc(S_CMP_LG_U32, 4, inline(0))]), S_CBRANCH_SCC1);
        let listing = [&names[..], &["s_cmp_lg_u32", "s_cbranch_scc1", "s_endpgm"]].concat();
        assert_eq!(walk(&words, &listing), (Some(33), None));

        let words = loop_of(&with(&[sopc(S_CMP_GT_U32, 4, inline(0))]), S_CBRANCH_SCC1);
        let listing = [&names[..], &["s_cmp_gt_u32", "s_cbranch_scc1", "s_endpgm"]].concat();
        assert_eq!(walk(&words, &listing).0, Some(33));

        let words = loop_of(&with(&[sopc(S_CMP_EQ_U32, 4, inline(0))]), S_CBRANCH_SCC0);
        let listing = [&names[..], &["s_cmp_eq_u32", "s_cbranch_scc0", "s_endpgm"]].concat();
        assert_eq!(walk(&words, &listing).0, Some(33));

        let words = loop_of(&take, S_CBRANCH_SCC1);
        let listing = [&names[..], &["s_cbranch_scc1", "s_endpgm"]].concat();
        assert_eq!(walk(&words, &listing).0, Some(33));

        let words = loop_of(
            &[sop1(S_FF1_I32_B32, 5, 4), sop1(S_BITSET0_B32, 4, 5), sopc(S_CMP_LG_U32, 4, inline(0))],
            S_CBRANCH_SCC1,
        );
        let listing = ["s_mov_b32", "s_ff1_i32_b32", "s_bitset0_b32", "s_cmp_lg_u32", "s_cbranch_scc1", "s_endpgm"];
        assert_eq!(walk(&words, &listing).0, Some(33));
    }

    /// `m &= m - 1` (either operand order, -1 added or 1 taken away) and
    /// shifts of the mask by a constant.
    #[test]
    fn kernighan_steps_and_shifts_end_within_33_passes() {
        let words = loop_of(&[sop2(S_ADD_I32, 6, 4, MINUS_ONE), sop2(S_AND_B32, 4, 4, 6)], S_CBRANCH_SCC1);
        let listing = ["s_mov_b32", "s_add_i32", "s_and_b32", "s_cbranch_scc1", "s_endpgm"];
        assert_eq!(walk(&words, &listing).0, Some(33));

        let words = loop_of(
            &[sop2(S_SUB_U32, 6, 4, inline(1)), sop2(S_AND_B32, 7, 6, 4), sop1(S_MOV_B32, 4, 7)],
            S_CBRANCH_SCC1,
        );
        let listing = ["s_mov_b32", "s_sub_u32", "s_and_b32", "s_mov_b32", "s_cbranch_scc1", "s_endpgm"];
        assert_eq!(walk(&words, &listing).0, Some(33));

        let words = loop_of(&[sop2(S_LSHR_B32, 4, 4, inline(1)), sopc(S_CMP_LG_U32, 4, inline(0))], S_CBRANCH_SCC1);
        let listing = ["s_mov_b32", "s_lshr_b32", "s_cmp_lg_u32", "s_cbranch_scc1", "s_endpgm"];
        assert_eq!(walk(&words, &listing).0, Some(33));
    }

    /// The same walks of a 64-bit mask: 65 passes at most.
    #[test]
    fn walks_of_a_64_bit_mask_end_within_65_passes() {
        let start = sop1(S_MOV_B64, 4, 0);
        let close = [sopc(S_CMP_LG_U64, 4, inline(0)), sopp(S_CBRANCH_SCC1, 0), S_ENDPGM];
        let mut words =
            vec![start, sop1(S_FF1_I32_B64, 6, 4), sop2(S_LSHL_B64, 8, inline(1), 6), sop2(S_ANDN2_B64, 4, 4, 8)];
        words.extend(close);
        words[5] = sopp(S_CBRANCH_SCC1, -5);
        let listing =
            ["s_mov_b64", "s_ff1_i32_b64", "s_lshl_b64", "s_andn2_b64", "s_cmp_lg_u64", "s_cbranch_scc1", "s_endpgm"];
        assert_eq!(walk(&words, &listing).0, Some(65));

        let mut words = vec![start, sop1(S_FF1_I32_B64, 6, 4), sop1(S_BITSET0_B64, 4, 6)];
        words.extend(close);
        words[4] = sopp(S_CBRANCH_SCC1, -4);
        let listing = ["s_mov_b64", "s_ff1_i32_b64", "s_bitset0_b64", "s_cmp_lg_u64", "s_cbranch_scc1", "s_endpgm"];
        assert_eq!(walk(&words, &listing).0, Some(65));
    }

    /// Loops that keep the limit: a count down from data (its passes are
    /// data), a bit that is not the mask's own, a mask whose next value
    /// does not come back to the join (its test never changes: only the
    /// limit would end it), a back edge taken while the mask is 0, a shift
    /// by 0, and a walk tested at the header with a plain jump back.
    #[test]
    fn loops_whose_end_depends_on_data_or_on_the_limit_keep_it() {
        let words = loop_of(&[sop2(S_ADD_I32, 4, 4, MINUS_ONE), sopc(S_CMP_LG_U32, 4, inline(0))], S_CBRANCH_SCC1);
        let listing = ["s_mov_b32", "s_add_i32", "s_cmp_lg_u32", "s_cbranch_scc1", "s_endpgm"];
        assert_eq!(walk(&words, &listing), (None, None));

        let words = loop_of(&[sop2(S_LSHL_B32, 6, inline(1), 1), sop2(S_ANDN2_B32, 4, 4, 6)], S_CBRANCH_SCC1);
        let listing = ["s_mov_b32", "s_lshl_b32", "s_andn2_b32", "s_cbranch_scc1", "s_endpgm"];
        assert_eq!(walk(&words, &listing).0, None);

        let words = loop_of(
            &[sop1(S_FF1_I32_B32, 5, 1), sop2(S_LSHL_B32, 6, inline(1), 5), sop2(S_ANDN2_B32, 4, 4, 6)],
            S_CBRANCH_SCC1,
        );
        let listing = ["s_mov_b32", "s_ff1_i32_b32", "s_lshl_b32", "s_andn2_b32", "s_cbranch_scc1", "s_endpgm"];
        assert_eq!(walk(&words, &listing).0, None);

        let words = loop_of(
            &[
                sop1(S_FF1_I32_B32, 5, 4),
                sop2(S_LSHL_B32, 6, inline(1), 5),
                sop2(S_ANDN2_B32, 7, 4, 6),
                sopc(S_CMP_LG_U32, 7, inline(0)),
            ],
            S_CBRANCH_SCC1,
        );
        let listing =
            ["s_mov_b32", "s_ff1_i32_b32", "s_lshl_b32", "s_andn2_b32", "s_cmp_lg_u32", "s_cbranch_scc1", "s_endpgm"];
        assert_eq!(walk(&words, &listing).0, None);

        let words = loop_of(
            &[
                sop1(S_FF1_I32_B32, 5, 4),
                sop2(S_LSHL_B32, 6, inline(1), 5),
                sop2(S_ANDN2_B32, 4, 4, 6),
                sopc(S_CMP_EQ_U32, 4, inline(0)),
            ],
            S_CBRANCH_SCC1,
        );
        let listing =
            ["s_mov_b32", "s_ff1_i32_b32", "s_lshl_b32", "s_andn2_b32", "s_cmp_eq_u32", "s_cbranch_scc1", "s_endpgm"];
        assert_eq!(walk(&words, &listing).0, None);

        let words = loop_of(&[sop2(S_LSHR_B32, 4, 4, inline(0)), sopc(S_CMP_LG_U32, 4, inline(0))], S_CBRANCH_SCC1);
        let listing = ["s_mov_b32", "s_lshr_b32", "s_cmp_lg_u32", "s_cbranch_scc1", "s_endpgm"];
        assert_eq!(walk(&words, &listing).0, None);

        let words = vec![
            sop1(S_MOV_B32, 4, 0),
            sopc(S_CMP_EQ_U32, 4, inline(0)),
            sopp(S_CBRANCH_SCC1, 4),
            sop1(S_FF1_I32_B32, 5, 4),
            sop2(S_LSHL_B32, 6, inline(1), 5),
            sop2(S_ANDN2_B32, 4, 4, 6),
            sopp(S_BRANCH, -6),
            S_ENDPGM,
        ];
        let listing = [
            "s_mov_b32",
            "s_cmp_eq_u32",
            "s_cbranch_scc1",
            "s_ff1_i32_b32",
            "s_lshl_b32",
            "s_andn2_b32",
            "s_branch",
            "s_endpgm",
        ];
        assert_eq!(walk(&words, &listing).0, None);
    }

    /// The switch is on unless the variable turns it off, and keys the
    /// shader cache.
    #[test]
    fn the_bounded_loops_switch_is_on_unless_turned_off_and_keys_the_shader_cache() {
        use std::ffi::OsStr;
        assert!(super::bounded_loops_value(None), "on when unset");
        for off in ["0", "off", "false", "no", " Off ", "FALSE", "No\n"] {
            assert!(!super::bounded_loops_value(Some(OsStr::new(off))), "{off:?} turns it off");
        }
        for on in ["1", " On ", "true", "yes", "", "2"] {
            assert!(super::bounded_loops_value(Some(OsStr::new(on))), "{on:?} leaves it on");
        }
        assert!(crate::SWITCHES.contains(&"VICTORYX_BOUNDED_LOOPS"));
    }

    /// The bound a walk gets lies far below the iteration limit, so a loop
    /// left without the limit makes the passes it made with it.
    #[test]
    fn walk_bounds_lie_below_the_iteration_limit() {
        assert!(65 < super::super::loop_limit());
    }
}
