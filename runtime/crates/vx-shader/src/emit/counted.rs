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

    /// The passes the loop at `header` makes each time it is entered, if it
    /// counts to a literal (the module's comment). `back` tells the
    /// header's predecessors that are back edges.
    pub(super) fn passes(&self, header: usize, back: impl Fn(usize) -> bool) -> Option<u32> {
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
        // The back edge is taken while the compare gives this.
        let stays = on == (taken == header);
        let scc = branch.reads.iter().find(|r| r.0 == Reg::Scc)?.1;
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Block, Exit, Program};

    fn block(offset: usize, preds: Vec<usize>, exit: Exit) -> Block {
        Block {
            offset,
            preds,
            phis: Vec::new(),
            insts: Vec::new(),
            exit,
        }
    }

    #[test]
    fn holds_compares_relations_signed_and_unsigned() {
        let all = [Rel::Eq, Rel::Ne, Rel::Gt, Rel::Ge, Rel::Lt, Rel::Le];
        let results = |signed: bool, a: u32, b: u32| -> Vec<bool> {
            all.into_iter()
                .map(|rel| holds(rel, signed, a, b))
                .collect()
        };
        assert_eq!(
            results(false, 3, 3),
            vec![true, false, false, true, false, true]
        );
        assert_eq!(
            results(false, 4, 3),
            vec![false, true, true, true, false, false]
        );
        assert_eq!(
            results(false, 3, 4),
            vec![false, true, false, false, true, true]
        );
        assert_eq!(
            results(true, 3, 3),
            vec![true, false, false, true, false, true]
        );
        assert_eq!(
            all.into_iter()
                .map(|rel| holds(rel, true, u32::MAX, 0))
                .collect::<Vec<_>>(),
            vec![false, true, false, false, true, true],
            "-1 is below 0 signed"
        );
        assert_eq!(
            all.into_iter()
                .map(|rel| holds(rel, false, u32::MAX, 0))
                .collect::<Vec<_>>(),
            vec![false, true, true, true, false, false],
            "u32::MAX is above 0 unsigned"
        );
        assert_eq!(
            all.into_iter()
                .map(|rel| holds(rel, true, 0x8000_0000, 0x7FFF_FFFF))
                .collect::<Vec<_>>(),
            vec![false, true, false, false, true, true]
        );
        assert_eq!(
            all.into_iter()
                .map(|rel| holds(rel, false, 0x8000_0000, 0x7FFF_FFFF))
                .collect::<Vec<_>>(),
            vec![false, true, true, true, false, false]
        );
        assert!(holds(Rel::Eq, true, 0x8000_0000, 0x8000_0000));
    }

    #[test]
    fn immediate_accepts_integer_constants_and_literals_only() {
        for (op, expected) in [
            (Operand::Const(127), None),
            (Operand::Const(128), Some(0)),
            (Operand::Const(129), Some(1)),
            (Operand::Const(192), Some(64)),
            (Operand::Const(193), Some(u32::MAX)),
            (Operand::Const(194), Some(u32::MAX - 1)),
            (Operand::Const(208), Some(0xFFFF_FFF0)),
            (Operand::Const(209), None),
            (Operand::Const(239), None),
            (Operand::Const(240), None),
            (Operand::Const(248), None),
            (Operand::Const(251), None),
            (Operand::Literal(0), Some(0)),
            (Operand::Literal(0xDEAD_BEEF), Some(0xDEAD_BEEF)),
            (Operand::Scalar { code: 5, dwords: 1 }, None),
            (Operand::Vector { reg: 1, dwords: 1 }, None),
            (
                Operand::Attr {
                    index: 1,
                    chan: 0,
                    high: false,
                },
                None,
            ),
        ] {
            assert_eq!(immediate(op), expected, "{op:?}");
        }
    }

    #[test]
    fn empty_counted_lookups_yield_nothing_and_values_stand() {
        let p = Program {
            wave64: false,
            vgprs: 0,
            blocks: Vec::new(),
            inputs: Vec::new(),
        };
        let counted = Counted::new(&p);
        let v = Value(7);
        assert!(counted.inst(v).is_none());
        assert_eq!(counted.source(v), v);
        assert_eq!(counted.plus(v), (v, 0));
        assert_eq!(counted.constant(v), None);
    }

    #[test]
    fn passes_rejects_headers_without_one_simple_latch() {
        fn checked(blocks: Vec<Block>, back: impl Fn(usize) -> bool) -> Option<u32> {
            let p = Program {
                wave64: false,
                vgprs: 0,
                blocks,
                inputs: Vec::new(),
            };
            Counted::new(&p).passes(0, back)
        }

        let p = vec![block(0, Vec::new(), Exit::End)];
        assert_eq!(checked(p, |_| true), None);

        let p = vec![
            block(0, vec![1, 2], Exit::End),
            block(4, Vec::new(), Exit::End),
            block(8, Vec::new(), Exit::End),
        ];
        assert_eq!(checked(p, |_| true), None, "two back edges");

        for exit in [
            Exit::End,
            Exit::Jump(0),
            Exit::Indirect,
            Exit::Branch {
                taken: 0,
                not_taken: 0,
            },
        ] {
            let p = vec![block(0, vec![1], Exit::End), block(4, Vec::new(), exit)];
            assert_eq!(checked(p, |q| q == 1), None, "{exit:?}");
        }

        let p = vec![
            block(0, vec![1], Exit::End),
            block(4, Vec::new(), Exit::End),
        ];
        assert_eq!(checked(p, |_| false), None, "no back edge recognised");

        for (taken, not_taken) in [(0, 2), (2, 0)] {
            let p = vec![
                block(0, vec![1], Exit::End),
                block(4, Vec::new(), Exit::Branch { taken, not_taken }),
                block(8, Vec::new(), Exit::End),
            ];
            assert_eq!(checked(p, |q| q == 1), None, "no branch instruction");
        }
    }
}
