//! Where a scalar value comes from, so that the edges of a join bringing one
//! value under different names count as bringing one: a value through the
//! scalar moves that copy it, parked lane saves and restores among them, and
//! through joins whose other edges all bring one value; the write of a scalar
//! instruction that reads nothing but its operands, the same instruction's
//! write from operands of the same origins standing for the first, as two
//! copies of one stretch of code make it; and a dword of memory a scalar load
//! reads, the same dword a second load reads at the same address standing for
//! the first, as the console's compiler loads a constant again rather than keep
//! it in a register.
//!
//! Ported from `iamsandakelum/ravana` (`4806dcc4`, GPL-3.0-or-later).

use rustc_hash::FxHashMap as HashMap;

use crate::gfx10::{Fields, NULL, Operand};
use crate::ir::{Inst, PARKED, Program, Reg, Value};

/// How many moves, joins and load addresses a value is followed through.
const DEPTH: u32 = 32;

/// The last SGPR that holds a dword rather than a condition register.
const LAST_DWORD_SGPR: u8 = 105;

/// The parts of names of scalar instructions whose writes depend on more than
/// their operands: the program counter, hardware registers, relative register
/// moves and calls.
const IMPURE: [&str; 7] = [
    "getpc", "getreg", "movrel", "setpc", "swappc", "call", "rfe",
];

/// Inline integer constant source codes (0..=64, -1..=-16).
const INLINE_INTEGERS: std::ops::RangeInclusive<u8> = 128..=208;

/// Inline float constant source codes.
const INLINE_FLOATS: std::ops::RangeInclusive<u8> = 240..=248;

/// Where an SSA value is defined in [`Program`].
#[derive(Debug, Clone, Copy)]
enum Def {
    Inst { block: usize, inst: usize, write: usize },
    Phi { block: usize, index: usize },
}

/// An operand of a scalar computation, by what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum KeyOperand {
    Inline(u8),
    Literal(u32),
    Null,
    Read(Value),
}

/// What two values made apart can both hold: a scalar instruction's write from
/// its operands, or a dword a scalar load reads.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Held {
    /// Write `write` of a pure scalar instruction named `name`.
    Computed {
        name: &'static str,
        write: usize,
        operands: Vec<KeyOperand>,
        immediate: Option<u16>,
        reads: Vec<Value>,
    },
    /// A dword a scalar load reads without asking for coherence.
    Dword {
        buffer: bool,
        address: Vec<Value>,
        soffset_const: Option<u8>,
        byte: i64,
    },
}

/// Whether `reg` is a dword SGPR or a scalar parked in a VGPR lane by `ir::unspill`.
#[inline]
fn is_scalar_data_reg(reg: Reg) -> bool {
    matches!(reg, Reg::S(c) if c <= LAST_DWORD_SGPR || c >= PARKED)
}

/// The dwords `inst` writes paired with those it copies when it is an
/// `s_mov_b32` or `s_mov_b64` reading and writing only scalar data registers,
/// as many of each.
fn scalar_copy(inst: &Inst) -> Option<impl Iterator<Item = (Value, Value)> + '_> {
    if !matches!(inst.name(), "s_mov_b32" | "s_mov_b64") {
        return None;
    }
    if inst.writes.is_empty() || inst.writes.len() != inst.reads.len() {
        return None;
    }
    let all_scalar = |list: &[(Reg, Value)]| list.iter().all(|&(r, _)| is_scalar_data_reg(r));
    if !all_scalar(&inst.writes) || !all_scalar(&inst.reads) {
        return None;
    }
    Some(
        inst.writes
            .iter()
            .zip(&inst.reads)
            .map(|(&(_, dst), &(_, src))| (dst, src)),
    )
}

/// The origins of a program's scalar values, found as asked.
pub(super) struct Origins<'a> {
    ir: &'a Program,
    defs: HashMap<Value, Def>,
    found: HashMap<Value, Value>,
    held: HashMap<Held, Value>,
}

impl<'a> Origins<'a> {
    /// Builds the origin index for `ir`.
    pub(super) fn new(ir: &'a Program) -> Self {
        let mut defs = HashMap::default();
        for (block, b) in ir.blocks.iter().enumerate() {
            for (index, phi) in b.phis.iter().enumerate() {
                defs.insert(phi.value, Def::Phi { block, index });
            }
            for (inst, op) in b.insts.iter().enumerate() {
                for (write, &(_, v)) in op.writes.iter().enumerate() {
                    defs.insert(v, Def::Inst { block, inst, write });
                }
            }
        }
        Self {
            ir,
            defs,
            found: HashMap::default(),
            held: HashMap::default(),
        }
    }

    /// Whether every value of `values` comes from one origin.
    pub(super) fn one(&mut self, values: &[Value]) -> bool {
        let Some((&first, rest)) = values.split_first() else {
            return true;
        };
        let origin = self.origin(first, DEPTH);
        rest.iter().all(|&value| self.origin(value, DEPTH) == origin)
    }

    /// The origin of `value`, followed through at most `depth` more steps: the
    /// value itself where nothing says otherwise, and while it is being
    /// followed so that a loop's join comes back to itself.
    fn origin(&mut self, value: Value, depth: u32) -> Value {
        if let Some(&found) = self.found.get(&value) {
            return found;
        }
        if depth == 0 {
            return value;
        }
        self.found.insert(value, value);
        let ir = self.ir;
        let origin = match self.defs.get(&value).copied() {
            Some(Def::Inst { block, inst, write }) => {
                self.written(&ir.blocks[block].insts[inst], write, value, depth - 1)
            }
            Some(Def::Phi { block, index }) => {
                let args = &ir.blocks[block].phis[index].args;
                self.joined(args, value, depth - 1)
            }
            None => value,
        };
        self.found.insert(value, origin);
        origin
    }

    fn written(&mut self, op: &Inst, write: usize, value: Value, depth: u32) -> Value {
        if let Some((_, copied)) = scalar_copy(op).and_then(|mut pairs| pairs.nth(write)) {
            return self.origin(copied, depth);
        }
        let held = self
            .computed(op, write, depth)
            .or_else(|| self.dword(op, write, depth));
        held.map_or(value, |held| *self.held.entry(held).or_insert(value))
    }

    fn computed(&mut self, op: &Inst, write: usize, depth: u32) -> Option<Held> {
        let Fields::Sop { src, imm, .. } = &op.fields else {
            return None;
        };
        let name = op.name();
        if name.is_empty() || IMPURE.iter().any(|part| name.contains(part)) {
            return None;
        }
        let mut operands = Vec::with_capacity(src.len());
        for &field in src {
            match field {
                Operand::Const(code)
                    if INLINE_INTEGERS.contains(&code) || INLINE_FLOATS.contains(&code) =>
                {
                    operands.push(KeyOperand::Inline(code));
                }
                Operand::Literal(lit) => {
                    operands.push(KeyOperand::Literal(lit));
                }
                Operand::Scalar { code: NULL, .. } => {
                    operands.push(KeyOperand::Null);
                }
                Operand::Scalar { code, dwords } => {
                    for at in 0..dwords {
                        let read = op.read(Reg::S(code.checked_add(at)?))?;
                        operands.push(KeyOperand::Read(self.origin(read, depth)));
                    }
                }
                _ => return None,
            }
        }
        let mut reads = Vec::with_capacity(op.reads.len());
        for &(_, read) in &op.reads {
            reads.push(self.origin(read, depth));
        }
        Some(Held::Computed {
            name,
            write,
            operands,
            immediate: *imm,
            reads,
        })
    }

    fn joined(&mut self, args: &[Value], value: Value, depth: u32) -> Value {
        let mut brought = None;
        for &arg in args {
            let origin = self.origin(arg, depth);
            if origin == value || brought == Some(origin) {
                continue;
            }
            if brought.is_some() {
                return value;
            }
            brought = Some(origin);
        }
        brought.unwrap_or(value)
    }

    fn dword(&mut self, op: &Inst, write: usize, depth: u32) -> Option<Held> {
        let Fields::Smem {
            data,
            base,
            offset,
            soffset,
            cache,
        } = &op.fields
        else {
            return None;
        };
        let name = op.name();
        let buffer = name.starts_with("s_buffer_load_dword");
        if !buffer && !name.starts_with("s_load_dword") {
            return None;
        }
        if cache.glc || cache.dlc {
            return None;
        }
        let Some(Operand::Scalar { code: data_code, .. }) = *data else {
            return None;
        };
        let (Reg::S(reg_code), _) = *op.writes.get(write)? else {
            return None;
        };
        let place = reg_code.checked_sub(data_code)?;
        let mut address = Vec::new();
        let Operand::Scalar { code: base_code, dwords: base_dwords } = *base else {
            return None;
        };
        for at in 0..base_dwords {
            let read = op.read(Reg::S(base_code.checked_add(at)?))?;
            address.push(self.origin(read, depth));
        }
        let soffset_const = match *soffset {
            Operand::Scalar { code: NULL, .. } => None,
            Operand::Scalar { code, dwords } => {
                for at in 0..dwords {
                    let read = op.read(Reg::S(code.checked_add(at)?))?;
                    address.push(self.origin(read, depth));
                }
                None
            }
            Operand::Const(c) if INLINE_INTEGERS.contains(&c) => Some(c),
            _ => return None,
        };
        Some(Held::Dword {
            buffer,
            address,
            soffset_const,
            byte: i64::from(*offset) + 4 * i64::from(place),
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Block, Exit, Phi, Program};

    const S_ENDPGM: u32 = 0xBF81_0000;

    const fn s_mov_b32(dst: u8, src: u8) -> u32 {
        0xBE80_0000 | (dst as u32) << 16 | 3 << 8 | src as u32
    }

    const fn s_mov_b64(dst: u8, src: u8) -> u32 {
        0xBE80_0000 | (dst as u32) << 16 | 4 << 8 | src as u32
    }

    const fn s_add_u32(dst: u8, src0: u8, src1: u8) -> u32 {
        0x8000_0000 | (dst as u32) << 16 | src0 as u32 | (src1 as u32) << 8
    }

    const fn s_getpc_b64(dst: u8) -> u32 {
        0xBE80_0000 | (dst as u32) << 16 | 0x1f << 8
    }

    /// `s_load_dword s<data>, s[<base>:<base+1>], <offset>`, soffset `soffset`
    /// (125 is NULL), with the cache bits set by `glc`.
    const fn s_load_dword(data: u8, base: u8, offset: u32, soffset: u8, glc: bool) -> [u32; 2] {
        let w0 = 0x3D << 26 | (data as u32) << 6 | (base as u32) >> 1 | (glc as u32) << 16;
        let w1 = (soffset as u32) << 25 | (offset & 0x1f_ffff);
        [w0, w1]
    }

    fn program(words: &[u32]) -> Program {
        let mut all = words.to_vec();
        all.push(S_ENDPGM);
        let bytes = all
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        crate::ir::build(&bytes, true, 8).expect("build")
    }

    /// The SSA value written by write `write` of instruction `inst` of block 0.
    fn written(p: &Program, inst: usize, write: usize) -> Value {
        p.blocks[0].insts[inst].writes[write].1
    }

    fn names(p: &Program) -> Vec<&'static str> {
        p.blocks[0].insts.iter().map(Inst::name).collect()
    }

    #[test]
    fn one_is_true_for_empty_and_single_and_false_for_distinct_unknowns() {
        let p = program(&[]);
        let mut o = Origins::new(&p);
        assert!(o.one(&[]));
        assert!(o.one(&[Value(7)]));
        assert!(o.one(&[Value(7), Value(7)]));
        assert!(!o.one(&[Value(7), Value(8)]));
    }

    #[test]
    fn scalar_moves_share_their_source_origin() {
        // s1 = s0; s2 = s1; s3 = s4.
        let p = program(&[s_mov_b32(1, 0), s_mov_b32(2, 1), s_mov_b32(3, 4)]);
        assert_eq!(names(&p)[..3], ["s_mov_b32", "s_mov_b32", "s_mov_b32"]);
        let read0 = p.blocks[0].insts[0].reads[0].1;
        let s1 = written(&p, 0, 0);
        let s2 = written(&p, 1, 0);
        let s3 = written(&p, 2, 0);
        let read4 = p.blocks[0].insts[2].reads[0].1;
        let mut o = Origins::new(&p);
        assert!(o.one(&[read0, s1]));
        assert!(o.one(&[read0, s2]));
        assert!(o.one(&[s2, s1]));
        assert!(!o.one(&[read0, read4]));
        assert!(!o.one(&[s2, s3]));
    }

    #[test]
    fn s_mov_b64_copies_both_dwords() {
        // s[2:3] = s[0:1].
        let p = program(&[s_mov_b64(2, 0)]);
        assert_eq!(names(&p)[0], "s_mov_b64");
        let inst = &p.blocks[0].insts[0];
        assert_eq!(inst.reads.len(), 2, "reads: {:?}", inst.reads);
        assert_eq!(inst.writes.len(), 2, "writes: {:?}", inst.writes);
        let (r0, r1) = (inst.reads[0].1, inst.reads[1].1);
        let (w0, w1) = (inst.writes[0].1, inst.writes[1].1);
        let mut o = Origins::new(&p);
        assert!(o.one(&[w0, r0]));
        assert!(o.one(&[w1, r1]));
        assert!(!o.one(&[w0, r1]));
    }

    #[test]
    fn same_scalar_computation_shares_an_origin_but_operand_order_does_not() {
        // s2 = s0 + s1; s3 = s0 + s1; s4 = s1 + s0.
        let p = program(&[s_add_u32(2, 0, 1), s_add_u32(3, 0, 1), s_add_u32(4, 1, 0)]);
        assert_eq!(names(&p)[..3], ["s_add_u32", "s_add_u32", "s_add_u32"]);
        let (s2, s3, s4) = (written(&p, 0, 0), written(&p, 1, 0), written(&p, 2, 0));
        let mut o = Origins::new(&p);
        assert!(o.one(&[s2, s3]));
        assert!(!o.one(&[s2, s4]));
    }

    #[test]
    fn getpc_writes_keep_their_own_origin() {
        // s[4:5] = pc; s[6:7] = pc.
        let p = program(&[s_getpc_b64(4), s_getpc_b64(6)]);
        assert_eq!(names(&p)[..2], ["s_getpc_b64", "s_getpc_b64"]);
        let (a0, a1) = (written(&p, 0, 0), written(&p, 0, 1));
        let (b0, b1) = (written(&p, 1, 0), written(&p, 1, 1));
        let mut o = Origins::new(&p);
        assert!(!o.one(&[a0, b0]));
        assert!(!o.one(&[a1, b1]));
        assert!(o.one(&[a0, a0]));
    }

    #[test]
    fn dword_loads_at_the_same_address_share_an_origin() {
        // s4 = [s[0:1] + 0x10]; s5 = [s[0:1] + 0x10]; s6 = [s[0:1] + 0x14];
        // s7 = the first load again, asking for coherence (glc).
        let mut words = Vec::new();
        words.extend(s_load_dword(4, 0, 0x10, 125, false));
        words.extend(s_load_dword(5, 0, 0x10, 125, false));
        words.extend(s_load_dword(6, 0, 0x14, 125, false));
        words.extend(s_load_dword(7, 0, 0x10, 125, true));
        let p = program(&words);
        assert_eq!(
            names(&p)[..4],
            [
                "s_load_dword",
                "s_load_dword",
                "s_load_dword",
                "s_load_dword"
            ]
        );
        let (s4, s5, s6, s7) = (
            written(&p, 0, 0),
            written(&p, 1, 0),
            written(&p, 2, 0),
            written(&p, 3, 0),
        );
        let mut o = Origins::new(&p);
        assert!(o.one(&[s4, s5]));
        assert!(!o.one(&[s4, s6]));
        assert!(!o.one(&[s4, s7]));
    }

    #[test]
    fn dword_loads_through_a_copied_address_share_an_origin() {
        // s[2:3] = s[0:1]; s4 = [s[0:1] + 0x10]; s5 = [s[2:3] + 0x10].
        let mut words = vec![s_mov_b64(2, 0)];
        words.extend(s_load_dword(4, 0, 0x10, 125, false));
        words.extend(s_load_dword(5, 2, 0x10, 125, false));
        let p = program(&words);
        assert_eq!(
            names(&p)[..3],
            ["s_mov_b64", "s_load_dword", "s_load_dword"]
        );
        let (s4, s5) = (written(&p, 1, 0), written(&p, 2, 0));
        let mut o = Origins::new(&p);
        assert!(o.one(&[s4, s5]));
    }

    #[test]
    fn only_dword_sgprs_and_parked_scalars_are_copy_data_registers() {
        // s105 = s0; vcc_lo (106) = s0.
        let p = program(&[s_mov_b32(105, 0), s_mov_b32(106, 0)]);
        let read0 = p.blocks[0].insts[0].reads[0].1;
        let s105 = written(&p, 0, 0);
        let vcc = written(&p, 1, 0);
        let mut o = Origins::new(&p);
        assert!(o.one(&[s105, read0]));
        assert!(!o.one(&[vcc, read0]));
    }

    #[test]
    fn joins_bring_one_origin_only_when_every_edge_does() {
        let mut p = program(&[s_mov_b32(1, 0)]);
        let s0 = p.blocks[0].insts[0].reads[0].1;
        let s1 = p.blocks[0].insts[0].writes[0].1;
        p.blocks.push(Block {
            offset: 4,
            preds: vec![],
            phis: vec![
                // A copy on one edge, the source on the other.
                Phi {
                    reg: Reg::S(2),
                    value: Value(20),
                    args: vec![s0, s1],
                },
                // An unknown value on one edge.
                Phi {
                    reg: Reg::S(3),
                    value: Value(21),
                    args: vec![s0, Value(99)],
                },
                // A loop join coming back to itself.
                Phi {
                    reg: Reg::S(4),
                    value: Value(22),
                    args: vec![Value(22), s0],
                },
                // Every edge the same value.
                Phi {
                    reg: Reg::S(5),
                    value: Value(23),
                    args: vec![s0, s0],
                },
                // One edge of the first join, one edge of the unknown one.
                Phi {
                    reg: Reg::S(6),
                    value: Value(24),
                    args: vec![Value(22), Value(21)],
                },
            ],
            insts: vec![],
            exit: Exit::End,
        });
        let mut o = Origins::new(&p);
        assert!(o.one(&[Value(20), s0]));
        assert!(!o.one(&[Value(21), s0]));
        assert!(o.one(&[Value(22), s0]));
        assert!(o.one(&[Value(23), s0]));
        assert!(!o.one(&[Value(24), s0]));
        assert!(o.one(&[Value(20), Value(22), s1]));
        assert!(!o.one(&[Value(20), Value(21)]));
    }
}
