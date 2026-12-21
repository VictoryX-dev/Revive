//! Jump threading for uniform diamonds. One arm can set a flag that fixes
//! the join's next branch. Registers recycled on that arm then never reach
//! the other successor, even if an ordinary SSA phi joins their values.
use crate::gfx10::{Fields, Operand, Valu};
use crate::ir::{Exit, Program, Reg, Value};
use crate::structure::{Atom, Bool, LaneExit, Structured};
use rustc_hash::FxHashMap as HashMap;

fn plain(v: &Valu) -> bool {
    v.abs == 0
        && v.neg == 0
        && v.opsel == 0
        && !v.clamp
        && v.omod == 0
        && v.sdwa.is_none()
        && v.dpp.is_none()
}

fn immediate(op: Operand) -> Option<u32> {
    match op {
        Operand::Const(c) => crate::resource::inline(c),
        Operand::Literal(n) => Some(n),
        _ => None,
    }
}

pub(super) fn constant_edges(p: &Program, st: &Structured) -> Vec<(usize, usize, usize)> {
    let mut constants = HashMap::default();
    for (b, block) in p.blocks.iter().enumerate() {
        for (i, inst) in block.insts.iter().enumerate() {
            if inst.name() == "v_mov_b32"
                && st.guards[b][i].is_none()
                && let Fields::Valu(v) = &inst.fields
                && plain(v)
                && let [src] = v.src.as_slice()
                && let Some(word) = immediate(*src)
                && let [(_, dst)] = inst.writes.as_slice()
            {
                constants.insert(*dst, word);
            }
        }
    }
    let mut edges = Vec::new();
    for (join, block) in p.blocks.iter().enumerate() {
        let LaneExit::Branch {
            when,
            taken,
            not_taken,
        } = st.exits[join]
        else {
            continue;
        };
        if when == Bool::TRUE || when == Bool::FALSE {
            continue;
        }
        // Keep memory accesses and wave operations at their original
        // reconvergence point. Only duplicate scalar ALU and comparisons.
        if !block.insts.iter().all(|i| match &i.fields {
            Fields::Sop { .. } => true,
            Fields::Sopp { .. } => i.name().starts_with("s_cbranch_"),
            Fields::Valu(_) => i.name().starts_with("v_cmp_"),
            _ => false,
        }) {
            continue;
        }
        let [a, b] = block.preds.as_slice() else {
            continue;
        };
        // A triangle has a direct edge from the fork to the join. A full
        // diamond has an unconditional jump at the end of each arm.
        let arm_from = |arm: usize| match p.blocks[arm].preds.as_slice() {
            &[fork] if p.blocks[arm].exit == Exit::Jump(join) => Some(fork),
            _ => None,
        };
        let fork = match (arm_from(*a), arm_from(*b)) {
            (Some(f), Some(g)) if f == g => f,
            (_, Some(f)) if f == *a => f,
            (Some(f), _) if f == *b => f,
            _ => continue,
        };
        if fork == join || a == b {
            continue;
        }
        let LaneExit::Branch { when: entry, .. } = st.exits[fork] else {
            continue;
        };
        if !st
            .bools
            .support(entry)
            .iter()
            .all(|a| matches!(a, Atom::Uniform(_)))
        {
            continue;
        }
        for (edge, &pred) in block.preds.iter().enumerate() {
            let value = |v: Value| {
                let input = block
                    .phis
                    .iter()
                    .find(|p| p.value == v)
                    .map_or(v, |p| p.args[edge]);
                constants.get(&input).copied()
            };
            // Restrict the branch's decision diagram to known comparisons.
            // Unknown tests stop the proof. Keep the original join for the
            // other arm, which may still go either way.
            let mut cond = when;
            while let Some((Atom::Lane(id), lo, hi)) = st.bools.node(cond) {
                let Some(inst) = block
                    .insts
                    .iter()
                    .find(|i| i.writes.iter().any(|&(_, v)| v == id))
                else {
                    break;
                };
                let Fields::Valu(v) = &inst.fields else { break };
                let [left, right] = v.src.as_slice() else {
                    break;
                };
                let operand = |op| match op {
                    Operand::Vector { reg, dwords: 1 } => value(inst.read(Reg::V(reg))?),
                    _ => immediate(op),
                };
                let (Some(x), Some(y)) = (operand(*left), operand(*right)) else {
                    break;
                };
                if !plain(v) {
                    break;
                }
                let yes = match inst.name() {
                    "v_cmp_eq_u32" | "v_cmp_eq_i32" => x == y,
                    "v_cmp_ne_u32" | "v_cmp_ne_i32" => x != y,
                    _ => break,
                };
                cond = if yes { hi } else { lo };
            }
            if cond == Bool::TRUE || cond == Bool::FALSE {
                edges.push((
                    pred,
                    join,
                    if cond == Bool::TRUE { taken } else { not_taken },
                ));
                break;
            }
        }
    }
    edges
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx10::{Dpp, NULL, Sdwa};
    use crate::ir;
    use crate::structure;

    fn words(ws: &[u32]) -> Vec<u8> {
        ws.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn program(ws: &[u32]) -> (ir::Program, Structured) {
        let p = ir::build(&words(ws), false, 4).expect("program builds");
        let st = structure::structure(&p).expect("program structures");
        (p, st)
    }

    #[test]
    fn plain_requires_every_valu_modifier_to_be_clear() {
        assert!(plain(&Valu::default()));
        let modified = [
            Valu {
                abs: 1,
                ..Valu::default()
            },
            Valu {
                neg: 1,
                ..Valu::default()
            },
            Valu {
                opsel: 1,
                ..Valu::default()
            },
            Valu {
                clamp: true,
                ..Valu::default()
            },
            Valu {
                omod: 1,
                ..Valu::default()
            },
            Valu {
                sdwa: Some(Sdwa {
                    dst_sel: 6,
                    dst_unused: 0,
                    src_sel: [0, 1],
                    sext: 0,
                }),
                ..Valu::default()
            },
            Valu {
                dpp: Some(Dpp::Lanes { sel: 0, fi: false }),
                ..Valu::default()
            },
            Valu {
                dpp: Some(Dpp::Row {
                    ctrl: 0,
                    row_mask: 0xf,
                    bank_mask: 0xf,
                    bound_ctrl: false,
                    fi: false,
                }),
                ..Valu::default()
            },
        ];
        for v in modified {
            assert!(!plain(&v), "{v:?}");
        }
        // Registers and sources are not modifiers.
        let v = Valu {
            dst: Some(Operand::Vector { reg: 0, dwords: 1 }),
            carry: Some(Operand::Scalar {
                code: 106,
                dwords: 1,
            }),
            src: vec![Operand::Const(128)],
            ..Valu::default()
        };
        assert!(plain(&v));
    }

    #[test]
    fn immediate_reads_only_inline_constants_and_literals() {
        assert_eq!(immediate(Operand::Const(128)), Some(0));
        assert_eq!(immediate(Operand::Const(192)), Some(64));
        assert_eq!(immediate(Operand::Const(193)), Some((-1i32) as u32));
        assert_eq!(immediate(Operand::Const(208)), Some((-16i32) as u32));
        assert_eq!(immediate(Operand::Const(240)), Some(0.5f32.to_bits()));
        assert_eq!(immediate(Operand::Const(241)), Some((-0.5f32).to_bits()));
        assert_eq!(immediate(Operand::Const(242)), Some(1.0f32.to_bits()));
        assert_eq!(immediate(Operand::Const(243)), Some((-1.0f32).to_bits()));
        assert_eq!(immediate(Operand::Const(244)), Some(2.0f32.to_bits()));
        assert_eq!(immediate(Operand::Const(245)), Some((-2.0f32).to_bits()));
        assert_eq!(immediate(Operand::Const(246)), Some(4.0f32.to_bits()));
        assert_eq!(immediate(Operand::Const(247)), Some((-4.0f32).to_bits()));
        assert_eq!(immediate(Operand::Const(248)), Some(0x3E22_F983));
        for c in [0u8, 127, 209, 239, 249, 250, 251, 252, 253, 254, 255] {
            assert_eq!(immediate(Operand::Const(c)), None, "const {c}");
        }
        assert_eq!(immediate(Operand::Literal(0xDEAD_BEEF)), Some(0xDEAD_BEEF));
        assert_eq!(immediate(Operand::Literal(0)), Some(0));
        assert_eq!(immediate(Operand::Vector { reg: 0, dwords: 1 }), None);
        assert_eq!(immediate(Operand::Scalar { code: 0, dwords: 1 }), None);
        assert_eq!(
            immediate(Operand::Scalar {
                code: NULL,
                dwords: 1
            }),
            None
        );
        assert_eq!(
            immediate(Operand::Attr {
                index: 0,
                chan: 0,
                high: false
            }),
            None
        );
    }

    #[test]
    fn constant_edges_ignores_a_straight_line_program() {
        // s_endpgm alone.
        let (p, st) = program(&[0xBF81_0000]);
        assert!(constant_edges(&p, &st).is_empty());
    }

    /// A uniform diamond whose arms set `v0` to `arm_b` / `arm_a`; the join
    /// compares `v0 == 1` and branches on VCC.
    fn diamond(arm_b: u32, arm_a: u32) -> Vec<u8> {
        // 0:  s_cmp_eq_u32 s0, s0          (SCC = 1, uniform)
        // 4:  s_cbranch_scc1 +2            (taken 16, not taken 8)
        // 8:  v_mov_b32 v0, <arm_b>        (arm B)
        // 12: s_branch +2                  (to 24)
        // 16: v_mov_b32 v0, <arm_a>        (arm A)
        // 20: s_branch +0                  (to 24)
        // 24: v_cmp_eq_u32 vcc, 1, v0      (join)
        // 28: s_cbranch_vccz +1            (taken 36, not taken 32)
        // 32: s_endpgm
        // 36: s_endpgm
        let inline = |n: u32| 128 + n;
        words(&[
            0xBF06_0000,
            0xBF85_0002,
            0x7E00_0000 | 1 << 9 | inline(arm_b),
            0xBF82_0002,
            0x7E00_0000 | 1 << 9 | inline(arm_a),
            0xBF82_0000,
            0x7C00_0000 | 0xC2 << 17 | 129,
            0xBF86_0001,
            0xBF81_0000,
            0xBF81_0000,
        ])
    }

    fn block_at(p: &ir::Program, offset: usize) -> usize {
        p.blocks
            .iter()
            .position(|b| b.offset == offset)
            .expect("block offset")
    }

    #[test]
    fn constant_edges_threads_the_first_decided_arm_of_a_uniform_diamond() {
        // Arm B first in join.preds sets v0 = 2, so `v0 == 1` is false and the
        // vccz branch is taken (36).
        let p = ir::build(&diamond(2, 1), false, 4).expect("program builds");
        let st = structure::structure(&p).expect("program structures");
        let (join, arm_b) = (block_at(&p, 24), block_at(&p, 8));
        let taken = block_at(&p, 36);
        assert_eq!(constant_edges(&p, &st), vec![(arm_b, join, taken)]);

        // Arm B sets v0 = 1, so it is true and the branch falls through (32).
        let p = ir::build(&diamond(1, 2), false, 4).expect("program builds");
        let st = structure::structure(&p).expect("program structures");
        let (join, arm_b) = (block_at(&p, 24), block_at(&p, 8));
        let not_taken = block_at(&p, 32);
        assert_eq!(constant_edges(&p, &st), vec![(arm_b, join, not_taken)]);
    }
}
