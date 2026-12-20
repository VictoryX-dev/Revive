//! Whole-wave sections (decision 0003): code between `s_or_saveexec -1`
//! (or `s_nand_saveexec 0`) and the restore of the saved mask runs in every lane of the console's
//! wave, the inactive ones included, which is how the compiler expands
//! HLSL wave reductions and prefix sums (an identity put into the inactive
//! lanes with `v_cndmask`, then DPP, `v_permlanex16` and `v_readlane`
//! steps). A host lane that is elsewhere cannot run that code, so each
//! section is simulated on the console's lanes with symbolic values, and a
//! value it leaves is lowered by what it turned out to be: the reduction or
//! prefix of one operation over the lanes' (masked) inputs, which DXIL's
//! wave operations compute over the host's active lanes. No instruction
//! sequence is matched; any step the simulation does not model leaves the
//! values it writes unknown.

use rustc_hash::FxHashMap as HashMap;

use crate::gfx10::{Dpp, Fields, NULL, Operand};
use crate::ir::{EXEC, Inst, Program, Reg, Value};

/// An associative operation and its identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    AddU,
    AddF,
    /// A sum of 16-bit floats in the low halves (`v_add_f16`), each addition rounded to 16
    /// bits: not associative, so only the balanced tree over the lanes in their order is
    /// followed (see [`buddies`]), which is how the compiler sums a wave.
    AddH,
    MinU,
    MaxU,
    MinI,
    MaxI,
    MinF,
    MaxF,
    Or,
    And,
    Xor,
}

impl Op {
    fn of(name: &str) -> Option<Op> {
        Some(match name {
            // the low dword of a 64-bit sum (`v_add_co_ci_u32` carries into
            // the high one) is the 32-bit sum of the low dwords
            "v_add_nc_u32" | "v_add_co_u32" => Op::AddU,
            "v_add_f32" => Op::AddF,
            "v_add_f16" => Op::AddH,
            "v_min_u32" => Op::MinU,
            "v_max_u32" => Op::MaxU,
            "v_min_i32" => Op::MinI,
            "v_max_i32" => Op::MaxI,
            "v_min_f32" => Op::MinF,
            "v_max_f32" => Op::MaxF,
            "v_or_b32" => Op::Or,
            "v_and_b32" => Op::And,
            "v_xor_b32" => Op::Xor,
            _ => return None,
        })
    }

    /// Whether `k` leaves the other operand unchanged.
    fn identity(self, k: u32) -> bool {
        match self {
            Op::AddU | Op::AddH | Op::Or | Op::Xor | Op::MaxU => k == 0,
            Op::AddF => k == 0 || k == 0x8000_0000,
            Op::MinU | Op::And => k == u32::MAX,
            Op::MinI => k == 0x7FFF_FFFF,
            Op::MaxI => k == 0x8000_0000,
            Op::MinF => k == 0x7F80_0000,
            Op::MaxF => k == 0xFF80_0000,
        }
    }

    /// Counting a lane twice changes the result.
    fn counts(self) -> bool {
        matches!(self, Op::AddU | Op::AddF | Op::AddH | Op::Xor)
    }
}

/// Whether the lane sets `a` and `b` are the two halves of one aligned run of lanes: lanes
/// 2k and 2k+1, then two such pairs side by side, and so on up to the two halves of the
/// wave. Sums joined only that way form the balanced tree over the lanes in their order,
/// whichever of the two a lane adds to the other (the addition is commutative).
fn buddies(a: u64, b: u64) -> bool {
    let n = a.count_ones();
    if n != b.count_ones() || !n.is_power_of_two() || n == 64 {
        return false;
    }
    let run = |s: u64| {
        let first = s.trailing_zeros();
        (first.is_multiple_of(n) && s >> first == (1u64 << n) - 1).then_some(first)
    };
    match (run(a), run(b)) {
        (Some(x), Some(y)) => x.min(y) % (2 * n) == 0 && x.abs_diff(y) == n,
        _ => false,
    }
}

/// A lane's value inside a section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sym {
    Unknown,
    K(u32),
    /// The lane's own value of a VGPR value from before the section.
    Own(Value),
    /// A uniform value from before the section.
    Uni(Value),
    /// `op` over `lanes` of `mask ? src : ident` (`op` none: one lane).
    Red {
        op: Option<Op>,
        src: Value,
        mask: Value,
        ident: u32,
        lanes: u64,
    },
    /// Low (`!high`) or high (`high`) 32 bits of the 64-bit float sum over
    /// `lanes` of `mask ? f64(lo, hi) : 0.0`.
    Red64F {
        lo: Value,
        hi: Value,
        mask: Value,
        lanes: u64,
        high: bool,
    },
}

/// What a value a section leaves holds in every lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shape {
    K(u32),
    Value(Value),
    /// The lane's own `mask ? src : ident`.
    Masked(Value, Value, u32),
    /// `op` over every lane.
    Active(Op, Value, Value, u32),
    /// Low (`!high`) or high (`high`) 32 bits of the 64-bit float sum over every lane.
    ActiveF64(Value, Value, Value, bool),
    /// `op` over the lanes below (`inclusive`: and including) each lane.
    Prefix(Op, Value, Value, u32, bool),
}

/// The section starting at instruction `start` of a block: its restore
/// index and the shapes of the values it writes.
pub(crate) struct Section {
    pub end: usize,
    pub shapes: HashMap<Value, Shape>,
}

/// Every whole-wave section of `block`, by start index.
pub(crate) fn sections(p: &Program, block: usize) -> HashMap<usize, Section> {
    let insts = &p.blocks[block].insts;
    let wave: u32 = if p.wave64 { 64 } else { 32 };
    let mut out = HashMap::default();
    let mut i = 0;
    while i < insts.len() {
        let inst = &insts[i];
        // EXEC becomes every lane: `s_or_saveexec -1` or `s_nand_saveexec 0`.
        let all = match inst.name() {
            "s_or_saveexec_b64" | "s_or_saveexec_b32" => Some(Operand::Const(193)),
            "s_nand_saveexec_b64" | "s_nand_saveexec_b32" => Some(Operand::Const(128)),
            _ => None,
        };
        let start = all.is_some_and(
            |k| matches!(&inst.fields, Fields::Sop { src, .. } if src.first() == Some(&k)),
        );
        let saved = match &inst.fields {
            Fields::Sop {
                dst: Some(Operand::Scalar { code, .. }),
                ..
            } if start => inst.write(Reg::S(*code)),
            _ => None,
        };
        let Some(saved) = saved else {
            i += 1;
            continue;
        };
        let end = (i + 1..insts.len()).find(|&j| {
            insts[j].write(Reg::S(EXEC)).is_some()
                && insts[j].read(Reg::S(saved_code(inst))) == Some(saved)
        });
        let Some(end) = end else {
            break;
        };
        let shapes = simulate(&insts[i + 1..end], wave, saved);
        out.insert(i, Section { end, shapes });
        i = end + 1;
    }
    out
}

fn saved_code(inst: &Inst) -> u8 {
    match &inst.fields {
        Fields::Sop {
            dst: Some(Operand::Scalar { code, .. }),
            ..
        } => *code,
        _ => NULL,
    }
}

/// The lane `l` reads with DPP, whether it reads 0 instead, and whether it
/// writes; `None` for patterns not modelled.
fn dpp_lane(d: Dpp, l: u32) -> Option<(u32, bool, bool)> {
    match d {
        Dpp::Lanes { sel, .. } => Some(((l & !7) | (sel >> (3 * (l & 7)) & 7), false, true)),
        Dpp::Row {
            ctrl,
            row_mask,
            bank_mask,
            bound_ctrl,
            ..
        } => {
            let (row, pos, n) = (l & !15, l & 15, u32::from(ctrl & 15));
            let enabled = row_mask >> (l >> 4 & 3) & 1 != 0 && bank_mask >> (l >> 2 & 3) & 1 != 0;
            let (src, inside) = match ctrl {
                0..=0xFF => ((l & !3) | (u32::from(ctrl) >> (2 * (l & 3)) & 3), true),
                0x101..=0x10F => (l + n, pos + n < 16),
                0x111..=0x11F => (l.wrapping_sub(n), pos >= n),
                0x121..=0x12F => (row | (pos.wrapping_sub(n) & 15), true),
                0x140 => (l ^ 15, true),
                0x141 => (l ^ 7, true),
                0x150..=0x15F => (row | n, true),
                0x160..=0x16F => (l ^ n, true),
                _ => return None,
            };
            match (inside, bound_ctrl) {
                (true, _) => Some((src, false, enabled)),
                (false, true) => Some((l, true, enabled)),
                (false, false) => Some((l, false, false)),
            }
        }
    }
}

fn combine(op: Op, a: Sym, b: Sym) -> Sym {
    match (a, b) {
        (Sym::K(k), x) | (x, Sym::K(k)) if op.identity(k) => x,
        (
            Sym::Red {
                op: oa,
                src,
                mask,
                ident,
                lanes: la,
            },
            Sym::Red {
                op: ob,
                src: sb,
                mask: mb,
                ident: ib,
                lanes: lb,
            },
        ) if (src, mask, ident) == (sb, mb, ib)
            && op.identity(ident)
            && oa.is_none_or(|o| o == op)
            && ob.is_none_or(|o| o == op)
            && (!op.counts() || la & lb == 0)
            && (op != Op::AddH || buddies(la, lb)) =>
        {
            Sym::Red {
                op: Some(op),
                src,
                mask,
                ident,
                lanes: la | lb,
            }
        }
        _ => Sym::Unknown,
    }
}

fn simulate(insts: &[Inst], wave: u32, saved: Value) -> HashMap<Value, Shape> {
    let all = if wave == 64 {
        u64::MAX
    } else {
        u64::from(u32::MAX)
    };
    let mut exec = all;
    let mut vec: HashMap<Value, Vec<Sym>> = HashMap::default();
    let mut uni: HashMap<Value, Sym> = HashMap::default();
    // Masks the section derives from the saved EXEC (`s_and` with it).
    let mut masked = vec![saved];
    for inst in insts {
        let name = inst.name();
        if inst.write(Reg::S(EXEC)).is_some() {
            // Constant lane sets (prefix sums); anything else ends what
            // the simulation can follow.
            let lo = name
                .starts_with("s_mov_b")
                .then(|| constant(inst))
                .flatten();
            let Some(k) = lo else {
                return shapes(vec, uni, wave);
            };
            exec = (if name == "s_mov_b64" {
                k
            } else {
                (exec & !0xFFFF_FFFF) | (k & 0xFFFF_FFFF)
            }) & all;
            continue;
        }
        if inst.write(Reg::S(EXEC + 1)).is_some() {
            let Some(k) = name
                .starts_with("s_mov_b")
                .then(|| constant(inst))
                .flatten()
            else {
                return shapes(vec, uni, wave);
            };
            exec = ((exec & 0xFFFF_FFFF) | ((k & 0xFFFF_FFFF) << 32)) & all;
            continue;
        }
        if let Fields::Sop { dst, src, .. } = &inst.fields {
            if name.starts_with("s_and_b")
                && src.iter().any(|o| matches!(*o, Operand::Scalar { code, .. } if inst.read(Reg::S(code)).is_some_and(|v| masked.contains(&v))))
                && let Some(&(_, w)) = inst.writes.iter().find(|w| matches!(w.0, Reg::S(_)))
            {
                masked.push(w);
            }
            if name == "s_mov_b32"
                && let (Some(Operand::Scalar { code: dc, .. }), Some(s0)) = (dst, src.first())
                && *dc != NULL
                && let Some(w) = inst.write(Reg::S(*dc))
            {
                let sym = match *s0 {
                    Operand::Scalar { code, .. } if code != NULL => inst
                        .read(Reg::S(code))
                        .map_or(Sym::Unknown, |x| uni.get(&x).copied().unwrap_or(Sym::Uni(x))),
                    Operand::Const(c) => crate::resource::inline(c).map_or(Sym::Unknown, Sym::K),
                    Operand::Literal(x) => Sym::K(x),
                    _ => Sym::Unknown,
                };
                uni.insert(w, sym);
            }
            for &(_, w) in &inst.writes {
                uni.entry(w).or_insert(Sym::Unknown);
            }
            continue;
        }
        let Fields::Valu(v) = &inst.fields else {
            for &(_, w) in &inst.writes {
                vec.insert(w, vec![Sym::Unknown; wave as usize]);
            }
            continue;
        };
        let lanes = |op: &Operand,
                     vec: &HashMap<Value, Vec<Sym>>,
                     uni: &HashMap<Value, Sym>|
         -> Vec<Sym> {
            let one = |s: Sym| vec![s; wave as usize];
            match *op {
                Operand::Vector { reg, .. } => match inst.read(Reg::V(reg)) {
                    Some(x) => vec
                        .get(&x)
                        .cloned()
                        .unwrap_or_else(|| (0..wave).map(|_| Sym::Own(x)).collect()),
                    None => one(Sym::Unknown),
                },
                Operand::Scalar { code, .. } if code != NULL => match inst.read(Reg::S(code)) {
                    Some(x) => one(uni.get(&x).copied().unwrap_or(Sym::Uni(x))),
                    None => one(Sym::Unknown),
                },
                Operand::Const(c) => one(crate::resource::inline(c).map_or(Sym::Unknown, Sym::K)),
                Operand::Literal(x) => one(Sym::K(x)),
                _ => one(Sym::Unknown),
            }
        };
        let modifiers = v.abs != 0 || v.neg != 0 || v.clamp || v.omod != 0 || v.sdwa.is_some();
        if name == "v_readlane_b32" {
            let (Some(Operand::Scalar { code, .. }), Some(src), Some(lane)) =
                (v.dst, v.src.first(), v.src.get(1))
            else {
                continue;
            };
            let l = match *lane {
                Operand::Const(c) => crate::resource::inline(c),
                Operand::Literal(x) => Some(x),
                _ => None,
            };
            let x = lanes(src, &vec, &uni);
            if let Some(w) = inst.write(Reg::S(code)) {
                let s = l
                    .and_then(|l| x.get(l as usize).copied())
                    .unwrap_or(Sym::Unknown);
                uni.insert(w, s);
            }
            continue;
        }
        if name == "v_add_f64"
            && !modifiers
            && v.dpp.is_none()
            && let Some(Operand::Vector { reg: dreg, .. }) = v.dst
            && let (Some(dst_lo), Some(dst_hi)) =
                (inst.write(Reg::V(dreg)), inst.write(Reg::V(dreg + 1)))
        {
            let pair_lanes = |op: Option<&Operand>| -> Option<(Vec<Sym>, Vec<Sym>)> {
                match *op? {
                    Operand::Vector { reg, .. } => Some((
                        lanes(&Operand::Vector { reg, dwords: 1 }, &vec, &uni),
                        lanes(
                            &Operand::Vector {
                                reg: reg + 1,
                                dwords: 1,
                            },
                            &vec,
                            &uni,
                        ),
                    )),
                    Operand::Scalar { code, .. } if code != NULL => Some((
                        lanes(&Operand::Scalar { code, dwords: 1 }, &vec, &uni),
                        lanes(
                            &Operand::Scalar {
                                code: code + 1,
                                dwords: 1,
                            },
                            &vec,
                            &uni,
                        ),
                    )),
                    _ => None,
                }
            };
            let old_lo = lanes(
                &Operand::Vector {
                    reg: dreg,
                    dwords: 1,
                },
                &vec,
                &uni,
            );
            let old_hi = lanes(
                &Operand::Vector {
                    reg: dreg + 1,
                    dwords: 1,
                },
                &vec,
                &uni,
            );
            let f64_term = |lo_s: Sym, hi_s: Sym| -> Option<(Value, Value, Value, u64)> {
                match (lo_s, hi_s) {
                    (
                        Sym::Red {
                            op: None,
                            src: lo,
                            mask: ml,
                            ident: 0,
                            lanes: ll,
                        },
                        Sym::Red {
                            op: None,
                            src: hi,
                            mask: mh,
                            ident: 0,
                            lanes: lh,
                        },
                    ) if ml == mh && ll == lh => Some((lo, hi, ml, ll)),
                    (
                        Sym::Red64F {
                            lo: lo1,
                            hi: hi1,
                            mask: m1,
                            lanes: l1,
                            high: false,
                        },
                        Sym::Red64F {
                            lo: lo2,
                            hi: hi2,
                            mask: m2,
                            lanes: l2,
                            high: true,
                        },
                    ) if (lo1, hi1, m1, l1) == (lo2, hi2, m2, l2) => Some((lo1, hi1, m1, l1)),
                    _ => None,
                }
            };
            let mut out_lo = vec![Sym::Unknown; wave as usize];
            let mut out_hi = vec![Sym::Unknown; wave as usize];
            if let (Some((alo, ahi)), Some((blo, bhi))) =
                (pair_lanes(v.src.first()), pair_lanes(v.src.get(1)))
            {
                for l in 0..wave as usize {
                    let (rl, rh) = match (f64_term(alo[l], ahi[l]), f64_term(blo[l], bhi[l])) {
                        (Some((lo1, hi1, m1, la)), Some((lo2, hi2, m2, lb)))
                            if (lo1, hi1, m1) == (lo2, hi2, m2) && la & lb == 0 =>
                        {
                            (
                                Sym::Red64F {
                                    lo: lo1,
                                    hi: hi1,
                                    mask: m1,
                                    lanes: la | lb,
                                    high: false,
                                },
                                Sym::Red64F {
                                    lo: lo1,
                                    hi: hi1,
                                    mask: m1,
                                    lanes: la | lb,
                                    high: true,
                                },
                            )
                        }
                        _ => (Sym::Unknown, Sym::Unknown),
                    };
                    out_lo[l] = if exec >> l & 1 != 0 { rl } else { old_lo[l] };
                    out_hi[l] = if exec >> l & 1 != 0 { rh } else { old_hi[l] };
                }
            }
            vec.insert(dst_lo, out_lo);
            vec.insert(dst_hi, out_hi);
            continue;
        }
        let Some(Operand::Vector { reg: dreg, .. }) = v.dst else {
            for &(_, w) in &inst.writes {
                uni.insert(w, Sym::Unknown);
            }
            continue;
        };
        let Some(dst) = inst.write(Reg::V(dreg)) else {
            continue;
        };
        let old = lanes(
            &Operand::Vector {
                reg: dreg,
                dwords: 1,
            },
            &vec,
            &uni,
        );
        // src0 as each lane fetches it (DPP), with the lanes that write.
        let src0 = v.src.first().map(|o| lanes(o, &vec, &uni));
        let mut writes = exec;
        let fetched: Option<Vec<Sym>> = match (v.dpp, &src0) {
            (Some(d), Some(s)) => {
                if exec != all {
                    vec.insert(dst, vec![Sym::Unknown; wave as usize]);
                    continue;
                }
                let mut f = Vec::with_capacity(wave as usize);
                let mut ok = true;
                for l in 0..wave {
                    match dpp_lane(d, l) {
                        Some((src, zero, on)) if src < wave => {
                            f.push(if zero { Sym::K(0) } else { s[src as usize] });
                            if !on {
                                writes &= !(1u64 << l);
                            }
                        }
                        _ => ok = false,
                    }
                }
                ok.then_some(f)
            }
            (None, Some(s)) => Some(s.clone()),
            _ => None,
        };
        let src = |k: usize| v.src.get(k).map(|o| lanes(o, &vec, &uni));
        let result: Vec<Sym> = match (name, fetched) {
            _ if modifiers => vec![Sym::Unknown; wave as usize],
            ("v_mov_b32", Some(a)) => a,
            ("v_bfrev_b32", Some(a)) => a
                .into_iter()
                .map(|s| match s {
                    Sym::K(k) => Sym::K(k.reverse_bits()),
                    _ => Sym::Unknown,
                })
                .collect(),
            ("v_cndmask_b32", Some(a)) => {
                let mask = match v.src.get(2) {
                    Some(&Operand::Scalar { code, .. }) => inst.read(Reg::S(code)),
                    _ => None,
                };
                let b = src(1).unwrap_or_default();
                (0..wave as usize)
                    .map(|l| match (a[l], b.get(l).copied(), mask) {
                        (Sym::K(ident), Some(Sym::Own(x)), Some(m)) if masked.contains(&m) => {
                            Sym::Red {
                                op: None,
                                src: x,
                                mask: m,
                                ident,
                                lanes: 1 << l,
                            }
                        }
                        _ => Sym::Unknown,
                    })
                    .collect()
            }
            ("v_permlanex16_b32", Some(a)) => {
                // Lanes of each row read the other row of their half; lane
                // i's pick is nibble i of {src2, src1}.
                let sel = |k: usize| match v.src.get(k) {
                    Some(&Operand::Const(c)) => crate::resource::inline(c),
                    Some(&Operand::Literal(x)) => Some(x),
                    _ => None,
                };
                match (sel(1), sel(2)) {
                    (Some(s1), Some(s2)) => {
                        let s = u64::from(s1) | u64::from(s2) << 32;
                        (0..wave)
                            .map(|l| {
                                let other = (l & !31) | ((l & 16) ^ 16);
                                let pick = (s >> (4 * (l & 15)) & 15) as u32;
                                a[(other | pick) as usize]
                            })
                            .collect()
                    }
                    _ => vec![Sym::Unknown; wave as usize],
                }
            }
            ("v_sub_nc_u32", Some(a)) => {
                // A prefix sum less the lane's own term: the exclusive one.
                let b = src(1).unwrap_or_default();
                (0..wave as usize)
                    .map(|l| match (a[l], b.get(l).copied()) {
                        (
                            Sym::Red {
                                op: None | Some(Op::AddU),
                                src,
                                mask,
                                ident: 0,
                                lanes,
                            },
                            Some(Sym::Red {
                                op: None | Some(Op::AddU),
                                src: s2,
                                mask: m2,
                                ident: 0,
                                lanes: l2,
                            }),
                        ) if (src, mask) == (s2, m2) && lanes & l2 == l2 => {
                            let rest = lanes & !l2;
                            if rest == 0 {
                                Sym::K(0)
                            } else {
                                Sym::Red {
                                    op: Some(Op::AddU),
                                    src,
                                    mask,
                                    ident: 0,
                                    lanes: rest,
                                }
                            }
                        }
                        _ => Sym::Unknown,
                    })
                    .collect()
            }
            (n, Some(a)) => match (Op::of(n), src(1)) {
                (Some(op), Some(b)) => (0..wave as usize)
                    .map(|l| combine(op, a[l], b[l]))
                    .collect(),
                _ => vec![Sym::Unknown; wave as usize],
            },
            _ => vec![Sym::Unknown; wave as usize],
        };
        let merged = (0..wave as usize)
            .map(|l| {
                if writes >> l & 1 != 0 {
                    result[l]
                } else {
                    old[l]
                }
            })
            .collect();
        vec.insert(dst, merged);
    }
    shapes(vec, uni, wave)
}

fn constant(inst: &Inst) -> Option<u64> {
    let Fields::Sop { src, .. } = &inst.fields else {
        return None;
    };
    let wide = inst.name() == "s_mov_b64";
    match *src.first()? {
        Operand::Scalar { code: NULL, .. } => Some(0),
        Operand::Const(c @ 128..=208) => {
            let x = crate::resource::inline(c)?;
            Some(if wide {
                i64::from(x as i32) as u64
            } else {
                u64::from(x)
            })
        }
        Operand::Const(c) if !wide => crate::resource::inline(c).map(u64::from),
        Operand::Literal(x) => Some(u64::from(x)),
        _ => None,
    }
}

/// The shape of each value, where every lane agrees on one.
fn shapes(
    vec: HashMap<Value, Vec<Sym>>,
    uni: HashMap<Value, Sym>,
    wave: u32,
) -> HashMap<Value, Shape> {
    let all = if wave == 64 {
        u64::MAX
    } else {
        u64::from(u32::MAX)
    };
    let mut out = HashMap::default();
    let single = |s: Sym| match s {
        Sym::K(k) => Some(Shape::K(k)),
        Sym::Own(x) | Sym::Uni(x) => Some(Shape::Value(x)),
        Sym::Red {
            op: Some(op),
            src,
            mask,
            ident,
            lanes,
        } if lanes == all => Some(Shape::Active(op, src, mask, ident)),
        Sym::Red64F {
            lo,
            hi,
            mask,
            lanes,
            high,
        } if lanes == all => Some(Shape::ActiveF64(lo, hi, mask, high)),
        _ => None,
    };
    for (v, s) in uni {
        if let Some(sh) = single(s) {
            out.insert(v, sh);
        }
    }
    for (v, lanes) in vec {
        if let Some(sh) = per_lane(&lanes, all) {
            out.insert(v, sh);
        }
    }
    out
}

fn per_lane(lanes: &[Sym], all: u64) -> Option<Shape> {
    let first = lanes[0];
    let own = |l: usize, s: Sym| match s {
        Sym::Red {
            op: None,
            src,
            mask,
            ident,
            lanes,
        } if lanes == 1 << l => Some((src, mask, ident)),
        _ => None,
    };
    if let Some(m) = own(0, first)
        && lanes.iter().enumerate().all(|(l, &s)| own(l, s) == Some(m))
    {
        return Some(Shape::Masked(m.0, m.1, m.2));
    }
    if lanes.iter().all(|&s| s == first) {
        return match first {
            Sym::K(k) => Some(Shape::K(k)),
            Sym::Uni(x) | Sym::Own(x) => Some(Shape::Value(x)),
            Sym::Red {
                op: Some(op),
                src,
                mask,
                ident,
                lanes,
            } if lanes == all => Some(Shape::Active(op, src, mask, ident)),
            Sym::Red64F {
                lo,
                hi,
                mask,
                lanes,
                high,
            } if lanes == all => Some(Shape::ActiveF64(lo, hi, mask, high)),
            _ => None,
        };
    }
    // Prefixes: lane l holds lanes 0..l (exclusive) or 0..=l (inclusive).
    let mut meta: Option<(Value, Value, u32, bool)> = None;
    let mut op_found: Option<Op> = None;
    for (l, &s) in lanes.iter().enumerate() {
        let below = (1u64 << l) - 1;
        let (op, src, mask, ident, set) = match s {
            Sym::Red {
                op,
                src,
                mask,
                ident,
                lanes,
            } => (op, src, mask, ident, lanes),
            // Lane 0 of an exclusive prefix holds the identity.
            Sym::K(_) if l == 0 => continue,
            _ => return None,
        };
        let inclusive = set == below | (1u64 << l);
        if !inclusive && set != below {
            return None;
        }
        if l == 0 && !inclusive {
            return None;
        }
        if op.is_none() && set.count_ones() != 1 {
            return None;
        }
        let lane_meta = (src, mask, ident, inclusive);
        match meta {
            None => meta = Some(lane_meta),
            Some(prev) if prev == lane_meta => {}
            _ => return None,
        }
        if let Some(o) = op {
            match op_found {
                None => op_found = Some(o),
                Some(prev) if prev == o => {}
                _ => return None,
            }
        }
    }
    let (src, mask, ident, inclusive) = meta?;
    let op = op_found?;
    if !op.identity(ident) {
        return None;
    }
    match lanes[0] {
        Sym::K(k) if !inclusive && k == ident => {}
        Sym::Red { .. } if inclusive => {}
        _ => return None,
    }
    Some(Shape::Prefix(op, src, mask, ident, inclusive))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx10::{self, Encoding};
    use crate::ir::Inst;

    fn red(op: Option<Op>, src: u32, mask: u32, ident: u32, lanes: u64) -> Sym {
        Sym::Red {
            op,
            src: Value(src),
            mask: Value(mask),
            ident,
            lanes,
        }
    }

    fn sop(word: u32) -> Inst {
        let mut bytes = word.to_le_bytes().to_vec();
        bytes.extend_from_slice(&0xBF81_0000u32.to_le_bytes()); // s_endpgm
        let ins = gfx10::decode(&bytes)
            .expect("decode")
            .into_iter()
            .next()
            .expect("inst");
        let fields = ins.fields(false);
        Inst {
            machine: ins,
            fields,
            reads: Vec::new(),
            writes: Vec::new(),
        }
    }

    // SOP1 `s_mov_b32` (opcode 3) / `s_mov_b64` (opcode 4): dst at 22:16, src at 7:0.
    const fn mov(opcode: u32, dst: u8, src: u8) -> u32 {
        0xBE80_0000 | (dst as u32) << 16 | opcode << 8 | src as u32
    }

    #[test]
    fn op_of_maps_the_arithmetic_names_and_rejects_others() {
        for (name, op) in [
            ("v_add_nc_u32", Op::AddU),
            ("v_add_co_u32", Op::AddU),
            ("v_add_f32", Op::AddF),
            ("v_add_f16", Op::AddH),
            ("v_min_u32", Op::MinU),
            ("v_max_u32", Op::MaxU),
            ("v_min_i32", Op::MinI),
            ("v_max_i32", Op::MaxI),
            ("v_min_f32", Op::MinF),
            ("v_max_f32", Op::MaxF),
            ("v_or_b32", Op::Or),
            ("v_and_b32", Op::And),
            ("v_xor_b32", Op::Xor),
        ] {
            assert_eq!(Op::of(name), Some(op), "{name}");
        }
        assert_eq!(Op::of("v_mul_f32"), None);
        assert_eq!(Op::of("v_add_u16"), None);
        assert_eq!(Op::of(""), None);
    }

    #[test]
    fn op_identity_and_counts_follow_the_operation() {
        for (op, ident) in [
            (Op::AddU, 0),
            (Op::AddH, 0),
            (Op::Or, 0),
            (Op::Xor, 0),
            (Op::MaxU, 0),
            (Op::AddF, 0),
            (Op::AddF, 0x8000_0000),
            (Op::MinU, u32::MAX),
            (Op::And, u32::MAX),
            (Op::MinI, 0x7FFF_FFFF),
            (Op::MaxI, 0x8000_0000),
            (Op::MinF, 0x7F80_0000),
            (Op::MaxF, 0xFF80_0000),
        ] {
            assert!(op.identity(ident), "{op:?} {ident:#x}");
        }
        assert!(!Op::AddU.identity(1));
        assert!(!Op::AddF.identity(1));
        assert!(!Op::MinU.identity(0));
        assert!(!Op::Or.identity(1));
        assert!(!Op::And.identity(0));
        assert!(!Op::MaxI.identity(0));
        assert!(!Op::MaxF.identity(0x7F80_0000));

        for op in [Op::AddU, Op::AddF, Op::AddH, Op::Xor] {
            assert!(op.counts(), "{op:?}");
        }
        for op in [
            Op::MinU,
            Op::MaxU,
            Op::MinI,
            Op::MaxI,
            Op::MinF,
            Op::MaxF,
            Op::Or,
            Op::And,
        ] {
            assert!(!op.counts(), "{op:?}");
        }
    }

    #[test]
    fn buddies_accepts_only_aligned_pairs_of_one_size() {
        assert!(buddies(0b0001, 0b0010));
        assert!(buddies(0b0010, 0b0001));
        assert!(buddies(0b0100, 0b1000));
        assert!(buddies(0b0011, 0b1100));
        assert!(buddies(0b1100, 0b0011));
        assert!(buddies(0b0011_0000, 0b1100_0000));
        assert!(buddies(0b0000_1111, 0b1111_0000));
        // Unaligned, identical, non-power-of-two and far-apart sets are not buddies.
        assert!(!buddies(0b0110, 0b1001));
        assert!(!buddies(0b0011, 0b0011));
        assert!(!buddies(0b0111, 0b111000));
        assert!(!buddies(0b0001, 0b0100));
        assert!(!buddies(0b1111, 0b1111_0000_0000));
        assert!(!buddies(0, 0));
        assert!(!buddies(u64::MAX, u64::MAX));
    }

    #[test]
    fn dpp_lanes_selects_within_each_group_of_eight() {
        let identity = (0..8u32).fold(0u32, |sel, g| sel | g << (3 * g));
        for l in 0..16u32 {
            let d = Dpp::Lanes {
                sel: identity,
                fi: false,
            };
            assert_eq!(dpp_lane(d, l), Some((l, false, true)), "lane {l}");
        }
        let to_seven = 0x3F_FFFFu32;
        let d = Dpp::Lanes {
            sel: to_seven,
            fi: true,
        };
        assert_eq!(dpp_lane(d, 0), Some((7, false, true)));
        assert_eq!(dpp_lane(d, 3), Some((7, false, true)));
        assert_eq!(dpp_lane(d, 8), Some((15, false, true)));
        assert_eq!(dpp_lane(d, 9), Some((15, false, true)));
    }

    #[test]
    fn dpp_row_follows_control_masks_and_bounds() {
        let row = |ctrl: u16, row_mask: u8, bank_mask: u8, bound_ctrl: bool| Dpp::Row {
            ctrl,
            row_mask,
            bank_mask,
            bound_ctrl,
            fi: false,
        };
        let full = |ctrl: u16, bound_ctrl: bool| row(ctrl, 0xF, 0xF, bound_ctrl);
        // Quad permutation 01_00_11_00: lanes 0..3 read 0, 3, 0, 1.
        let quad = full(0x4C, false);
        assert_eq!(dpp_lane(quad, 0), Some((0, false, true)));
        assert_eq!(dpp_lane(quad, 1), Some((3, false, true)));
        assert_eq!(dpp_lane(quad, 2), Some((0, false, true)));
        assert_eq!(dpp_lane(quad, 3), Some((1, false, true)));
        // Row shift right by one: lane 15 leaves the row.
        assert_eq!(dpp_lane(full(0x101, false), 0), Some((1, false, true)));
        assert_eq!(dpp_lane(full(0x101, false), 15), Some((15, false, false)));
        assert_eq!(dpp_lane(full(0x101, true), 15), Some((15, true, true)));
        // Row shift left by one: lane 0 leaves the row.
        assert_eq!(dpp_lane(full(0x111, false), 0), Some((0, false, false)));
        assert_eq!(dpp_lane(full(0x111, true), 0), Some((0, true, true)));
        assert_eq!(dpp_lane(full(0x111, false), 5), Some((4, false, true)));
        // Rotate, mirrors, broadcasts and xor stay inside the row.
        assert_eq!(dpp_lane(full(0x121, false), 0), Some((15, false, true)));
        assert_eq!(dpp_lane(full(0x121, false), 5), Some((4, false, true)));
        assert_eq!(dpp_lane(full(0x140, false), 2), Some((13, false, true)));
        assert_eq!(dpp_lane(full(0x141, false), 2), Some((5, false, true)));
        assert_eq!(dpp_lane(full(0x150, false), 9), Some((0, false, true)));
        assert_eq!(dpp_lane(full(0x155, false), 9), Some((5, false, true)));
        assert_eq!(dpp_lane(full(0x161, false), 2), Some((3, false, true)));
        // A cleared row or bank mask disables the write.
        assert_eq!(
            dpp_lane(row(0x4C, 0, 0xF, false), 0),
            Some((0, false, false))
        );
        assert_eq!(
            dpp_lane(row(0x4C, 0xF, 0, false), 0),
            Some((0, false, false))
        );
        // Patterns the simulation does not model.
        assert_eq!(dpp_lane(full(0x100, false), 0), None);
        assert_eq!(dpp_lane(full(0x130, false), 0), None);
        assert_eq!(dpp_lane(full(0x170, false), 0), None);
    }

    #[test]
    fn combine_drops_identity_and_merges_matching_reductions() {
        let own = Sym::Own(Value(3));
        assert_eq!(combine(Op::Or, Sym::K(0), own), own);
        assert_eq!(combine(Op::Or, own, Sym::K(0)), own);
        assert_eq!(combine(Op::AddF, Sym::K(0x8000_0000), own), own);
        assert_eq!(combine(Op::And, Sym::K(u32::MAX), own), own);
        assert_eq!(combine(Op::AddU, Sym::K(1), own), Sym::Unknown);

        let a = red(None, 1, 2, 0, 0b0001);
        let b = red(None, 1, 2, 0, 0b0010);
        assert_eq!(
            combine(Op::AddU, a, b),
            red(Some(Op::AddU), 1, 2, 0, 0b0011)
        );
        // A counting operation does not merge overlapping lanes; Or tolerates them.
        assert_eq!(
            combine(Op::AddU, a, red(None, 1, 2, 0, 0b0011)),
            Sym::Unknown
        );
        assert_eq!(
            combine(Op::Or, a, red(None, 1, 2, 0, 0b0011)),
            red(Some(Op::Or), 1, 2, 0, 0b0011)
        );
        // Different source, mask or identity.
        assert_eq!(
            combine(Op::AddU, a, red(None, 9, 2, 0, 0b0010)),
            Sym::Unknown
        );
        assert_eq!(
            combine(Op::AddU, a, red(None, 1, 9, 0, 0b0010)),
            Sym::Unknown
        );
        assert_eq!(
            combine(Op::AddU, a, red(None, 1, 2, 1, 0b0010)),
            Sym::Unknown
        );
        // An existing operation that differs.
        assert_eq!(
            combine(Op::AddU, red(Some(Op::Or), 1, 2, 0, 0b0001), b),
            Sym::Unknown
        );
        // AddH only joins the aligned halves of one balanced tree.
        assert_eq!(
            combine(Op::AddH, a, b),
            red(Some(Op::AddH), 1, 2, 0, 0b0011)
        );
        assert_eq!(
            combine(Op::AddH, a, red(None, 1, 2, 0, 0b0100)),
            Sym::Unknown
        );
    }

    #[test]
    fn constant_reads_sop1_inline_values_and_literals() {
        assert_eq!(constant(&sop(mov(3, 0, 128))), Some(0)); // 0
        assert_eq!(constant(&sop(mov(3, 0, 129))), Some(1));
        assert_eq!(constant(&sop(mov(3, 0, 192))), Some(64));
        assert_eq!(constant(&sop(mov(3, 0, 193))), Some(0xFFFF_FFFF)); // -1
        assert_eq!(constant(&sop(mov(3, 0, 208))), Some(0xFFFF_FFF0)); // -16
        assert_eq!(constant(&sop(mov(3, 0, 240))), Some(0x3F00_0000)); // 0.5
        assert_eq!(
            constant(&sop(mov(3, 0, 245))),
            Some(u64::from((-2.0f32).to_bits()))
        );
        assert_eq!(constant(&sop(mov(3, 0, 248))), Some(0x3E22_F983));
        assert_eq!(constant(&sop(mov(3, 0, 125))), Some(0)); // null
        assert_eq!(constant(&sop(mov(3, 0, 1))), None); // s1
        assert_eq!(constant(&sop(mov(3, 0, 106))), None); // vcc_lo
        assert_eq!(constant(&sop(mov(3, 0, 209))), None); // no inline value
        // 64-bit moves sign-extend the negative inline range and drop the floats.
        assert_eq!(constant(&sop(mov(4, 0, 193))), Some(u64::MAX));
        assert_eq!(constant(&sop(mov(4, 0, 194))), Some((-2i64) as u64));
        assert_eq!(constant(&sop(mov(4, 0, 130))), Some(2));
        assert_eq!(constant(&sop(mov(4, 0, 240))), None);
        assert_eq!(constant(&sop(mov(4, 0, 1))), None);
        // A literal, and a non-SOP instruction.
        let literal = |opcode: u16, value: u32| Inst {
            machine: gfx10::Instruction {
                offset: 0,
                encoding: Encoding::Sop1,
                opcode,
                words: vec![0],
            },
            fields: Fields::Sop {
                dst: None,
                src: vec![Operand::Literal(value)],
                imm: None,
            },
            reads: Vec::new(),
            writes: Vec::new(),
        };
        assert_eq!(constant(&literal(3, 0x1234_5678)), Some(0x1234_5678));
        assert_eq!(constant(&literal(4, 0x1234_5678)), Some(0x1234_5678));
        let v_mov = 0x7E00_0000u32 | 1 << 17 | 1 << 9 | 256; // v_mov_b32 v1, v0
        assert_eq!(sop(v_mov).name(), "v_mov_b32");
        assert_eq!(constant(&sop(v_mov)), None);
    }

    #[test]
    fn per_lane_recovers_masked_uniform_and_whole_wave_shapes() {
        let all32 = u64::from(u32::MAX);
        let masked: Vec<Sym> = (0..32).map(|l| red(None, 1, 2, 0, 1 << l)).collect();
        assert_eq!(
            per_lane(&masked, all32),
            Some(Shape::Masked(Value(1), Value(2), 0))
        );
        let mut bad = masked.clone();
        bad[5] = red(None, 1, 2, 0, 1 << 6);
        assert_eq!(per_lane(&bad, all32), None);

        assert_eq!(per_lane(&vec![Sym::K(7); 4], all32), Some(Shape::K(7)));
        assert_eq!(
            per_lane(&vec![Sym::Own(Value(3)); 4], all32),
            Some(Shape::Value(Value(3)))
        );
        assert_eq!(
            per_lane(&vec![Sym::Uni(Value(3)); 4], all32),
            Some(Shape::Value(Value(3)))
        );
        assert_eq!(per_lane(&vec![Sym::Unknown; 4], all32), None);

        assert_eq!(
            per_lane(&vec![red(Some(Op::AddU), 1, 2, 0, all32); 4], all32),
            Some(Shape::Active(Op::AddU, Value(1), Value(2), 0))
        );
        assert_eq!(
            per_lane(&vec![red(Some(Op::AddU), 1, 2, 0, 0b11); 4], all32),
            None
        );

        let f64 = |high| Sym::Red64F {
            lo: Value(1),
            hi: Value(2),
            mask: Value(3),
            lanes: all32,
            high,
        };
        assert_eq!(
            per_lane(&vec![f64(false); 2], all32),
            Some(Shape::ActiveF64(Value(1), Value(2), Value(3), false))
        );
        assert_eq!(
            per_lane(&vec![f64(true); 2], all32),
            Some(Shape::ActiveF64(Value(1), Value(2), Value(3), true))
        );
        // A 32-lane mask is not every lane of a 64-lane wave.
        assert_eq!(per_lane(&vec![f64(false); 2], u64::MAX), None);
    }

    #[test]
    fn per_lane_recovers_inclusive_and_exclusive_prefixes() {
        let all32 = u64::from(u32::MAX);
        let inclusive: Vec<Sym> = (0..32)
            .map(|l| red(Some(Op::AddU), 1, 2, 0, (1u64 << (l + 1)) - 1))
            .collect();
        assert_eq!(
            per_lane(&inclusive, all32),
            Some(Shape::Prefix(Op::AddU, Value(1), Value(2), 0, true))
        );
        let mut mixed = inclusive.clone();
        mixed[2] = red(Some(Op::AddU), 1, 2, 0, (1u64 << 2) - 1); // exclusive where others are inclusive
        assert_eq!(per_lane(&mixed, all32), None);
        let mut wrong_set = inclusive.clone();
        wrong_set[2] = red(Some(Op::AddU), 1, 2, 0, 0b101);
        assert_eq!(per_lane(&wrong_set, all32), None);
        let mut wrong_op = inclusive.clone();
        wrong_op[3] = red(Some(Op::Or), 1, 2, 0, (1u64 << 4) - 1);
        assert_eq!(per_lane(&wrong_op, all32), None);
        let mut wrong_ident = inclusive.clone();
        wrong_ident[0] = red(Some(Op::AddU), 1, 2, 5, 1);
        assert_eq!(per_lane(&wrong_ident, all32), None);

        let mut exclusive: Vec<Sym> = (0..32)
            .map(|l| {
                if l == 0 {
                    Sym::K(0)
                } else {
                    red(Some(Op::AddU), 1, 2, 0, (1u64 << l) - 1)
                }
            })
            .collect();
        assert_eq!(
            per_lane(&exclusive, all32),
            Some(Shape::Prefix(Op::AddU, Value(1), Value(2), 0, false))
        );
        exclusive[0] = Sym::K(1);
        assert_eq!(per_lane(&exclusive, all32), None);
        exclusive[0] = red(Some(Op::AddU), 1, 2, 0, 0);
        assert_eq!(per_lane(&exclusive, all32), None);
        // A single constant is uniform; an unknown lane is nothing.
        assert_eq!(per_lane(&[Sym::K(0)], all32), Some(Shape::K(0)));
        assert_eq!(per_lane(&[Sym::Unknown], all32), None);
    }
}
