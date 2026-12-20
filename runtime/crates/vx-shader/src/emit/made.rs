//! First-lane reads of values made of scalars.
//!
//! The console compiler does a wave's scalar float arithmetic in VGPRs: it moves the scalars
//! in, computes in every lane of EXEC, and takes the result back with `v_readfirstlane` (a
//! light's direction normalised, a reciprocal, the bits of a mask still to walk kept across
//! a loop). Every lane of EXEC holds the same result, a function of the scalars alone.
//!
//! A console wave64 program in two host waves of 32 cannot ask "the first lane of EXEC" of
//! one host wave: the lane may be in the other one, and where EXEC is a guard (the wave took
//! the branch together, [`crate::structure::structure_wide`]) a host wave may have no lane in
//! EXEC at all. The lowering then makes the halves meet twice per read (who has a lane, then
//! its value: four group barriers), and such reads stand inside the loops over lights.
//!
//! None of that is needed for these values. What the lanes of EXEC hold is what the
//! instructions make of the scalars, so every thread can compute it for itself, whether its
//! own lane is in EXEC or not: the same instructions on the thread's scalars, without the
//! guards. [`find`] names the values for which that holds and the reads it serves; the
//! lowering keeps "what the scalars make" beside the register's value for them
//! (`Lower::free`) and gives a read that.
//!
//! What is proved, per value (nothing is taken from the shape of the code):
//!
//! - it is written by a plain vector instruction (no DPP, no SDWA, no lane operation, no
//!   carry) whose operands are scalars that are not lane masks, constants, and such values
//!   again; or by a select (`v_cndmask_b32`) between such operands on the result of a
//!   compare of such operands, which is one answer for the wave; or it joins such values;
//! - a lane that runs the instruction ran the instructions that made its operands (their
//!   guards follow from this one's and from what holds in the block), so in a lane of EXEC
//!   the operands are what the scalars made, not what the register held before;
//! - at the read, a lane of EXEC ran the instruction that made the value, and the console
//!   wave has a lane in EXEC: either the read has no guard (a thread that gets there is such
//!   a lane), or it stands where every lane runs, behind the edge of a wave-wide branch
//!   that is only taken with some lane of that EXEC. (With EXEC empty the console reads lane
//!   0's old register; the read is left to the exchange then.)
//!
//! A condition that must still hold later is only compared with one made earlier where the
//! lane bits it is built from cannot have been written again in between: both instructions
//! are dominated by the writers of those bits, and for a value carried around a loop by a
//! join the writers must dominate the join.

use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use crate::gfx10::{Fields, Operand};
use crate::ir::{EXEC, Inst, Program, Reg, Value};
use crate::structure::{Atom, Bool, LaneExit, Meets, Structured};

/// What [`find`] proved.
#[derive(Debug, Default)]
pub(super) struct Made {
    /// Values for which the lowering keeps what the scalars make beside the register's value.
    pub needed: HashSet<Value>,
    /// Compares (block, instruction) of such values that a select among them reads: lowered
    /// from what the scalars make of their operands, so that every thread has the answer.
    pub compares: HashSet<(usize, usize)>,
    /// The first-lane reads (block, instruction) that are given it.
    pub reads: HashSet<(usize, usize)>,
}

/// Under what a lane holds what the scalars make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    /// Every lane that holds the value at all (that got to where it is written).
    Every,
    /// The lanes in which this held when the value was written.
    When(Bool),
}

/// An instruction that can make a value of scalars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A plain vector instruction and the VGPR dword it writes, lane by lane, from its
    /// operands alone.
    Plain(Value),
    /// A compare and (the low dword of) the lane mask it writes.
    Compare(Value),
    /// A select on the lane mask `1`, writing `0`.
    Select(Value, Value),
}

fn kind(inst: &Inst) -> Option<Kind> {
    let Fields::Valu(v) = &inst.fields else {
        return None;
    };
    let name = inst.name();
    if v.dpp.is_some() || v.sdwa.is_some() {
        return None;
    }
    // (EXEC as an operand is a lane mask read as a number)
    if v.src.iter().any(|o| matches!(*o, Operand::Scalar { code, .. } if code == EXEC || code == EXEC + 1) || *o == Operand::Const(252)) {
        return None;
    }
    if name.starts_with("v_cmp_") {
        // (not `v_cmpx`: that one writes EXEC)
        let Some(Operand::Scalar { code, .. }) = v.dst else {
            return None;
        };
        return inst.write(Reg::S(code)).map(Kind::Compare);
    }
    if name.starts_with("v_cmp")
        || name.starts_with("v_mbcnt")
        || name.contains("lane")
        || name.contains("_co_")
        || name.contains("_ci_")
        || !matches!(v.dst, Some(Operand::Vector { .. }))
    {
        return None;
    }
    let &[(Reg::V(_), w)] = inst.writes.as_slice() else {
        return None;
    };
    // (a result of 16 bits keeps the other half of the register's old value, which a lane
    // outside EXEC does not have as the scalars made it)
    if partial(name) {
        return None;
    }
    if name == "v_cndmask_b32" {
        let Some(&Operand::Scalar { code, .. }) = v.src.get(2) else {
            return None;
        };
        return inst.read(Reg::S(code)).map(|m| Kind::Select(w, m));
    }
    Some(Kind::Plain(w))
}

/// Whether `name` writes 16 bits of its destination and keeps the rest.
pub(super) fn partial(name: &str) -> bool {
    if name.starts_with("v_pk_") || name.starts_with("v_cvt_pk") {
        return false;
    }
    if name.contains("mixlo") || name.contains("mixhi") {
        return true;
    }
    // the first type in the name is the result's (`v_cvt_f32_f16`: 32 bits)
    name.split('_')
        .find(|t| t.len() > 1 && t[1..].chars().all(|c| c.is_ascii_digit()) && matches!(&t[..1], "f" | "i" | "u" | "b"))
        .is_some_and(|t| t.ends_with("16") || t.ends_with('8'))
}

/// The registers an instruction reads as operands ([`crate::ir::operand_reads`]) and, for
/// one that adds into its destination (`v_fmac_f32` and the like), the destination: its old
/// value is an operand there, which the lowering reads as one.
pub(super) fn operands(p: &Program, inst: &Inst) -> Vec<Reg> {
    let mut regs = crate::ir::operand_reads(p, inst);
    let name = inst.name();
    let accumulates = name.contains("mac_") || name.starts_with("v_dot") && name.contains("c_");
    if accumulates && let Fields::Valu(v) = &inst.fields && let Some(Operand::Vector { reg, .. }) = v.dst {
        regs.push(Reg::V(reg));
    }
    regs
}

/// The registers of the lane mask a select reads (not operands made of scalars: the compare
/// that wrote the mask is asked instead).
fn select_mask(inst: &Inst) -> Option<u8> {
    match &inst.fields {
        Fields::Valu(v) if inst.name() == "v_cndmask_b32" => match v.src.get(2) {
            Some(&Operand::Scalar { code, .. }) => Some(code),
            _ => None,
        },
        _ => None,
    }
}

/// Joins [`implied`] takes apart one inside the other, and the steps it takes for one
/// question, before the answer is "not known".
const DEPTH: usize = 6;
const STEPS: usize = 256;

/// The masks a joined mask's bit can be a copy of: `x` is a lane mask joined at a block's
/// entry (EXEC put back after a branch's arms or around a loop: an [`Atom::Phi`]). A lane's
/// bit of it is the bit of the mask that came over the edge the lane arrived by. Where that
/// mask is again a joined mask's bare bit (loops that put EXEC back as they found it hand
/// the same bit round: the inner loop's join, the join behind it, the outer loop's), the
/// lane's bit is in the end a copy of a mask that came in from outside those joins.
///
/// Returns those masks with the blocks their edges leave, or `None` if there is none or the
/// copies cannot be followed. A join is only followed into another whose block lies under
/// `x`'s (dominated by it) and dominates the edge that brings its bit: from the moment the
/// outside mask came in until the lane stands anywhere under `x`'s block, the lane then
/// never left the blocks `x`'s block dominates (it would have had to come back in through
/// that block, by an edge from outside). So an outside mask still says now what it said
/// then if none of its lane bits is written under `x`'s block: the caller's check.
fn copied_from(
    p: &Program,
    st: &Structured,
    def: &HashMap<Value, (usize, Option<usize>)>,
    dominates: &dyn Fn(usize, usize) -> bool,
    x: Value,
) -> Option<(usize, Vec<(Bool, usize)>, bool)> {
    let join = |e: Bool| match st.bools.node(e) {
        Some((Atom::Phi(z), Bool::FALSE, Bool::TRUE)) if st.masks.get(&z) == Some(&e) => match def.get(&z) {
            Some(&(block, None)) => Some((z, block)),
            _ => None,
        },
        _ => None,
    };
    let (_, head) = join(*st.masks.get(&x)?)?;
    let (mut inside, mut work, mut outside) = (vec![x], vec![x], Vec::new());
    let mut handed_round = false;
    while let Some(y) = work.pop() {
        let (edges, &(block, _)) = (st.phi_masks.get(&y)?, def.get(&y)?);
        let preds = &p.blocks[block].preds;
        if edges.len() != preds.len() {
            return None;
        }
        for (&e, &q) in edges.iter().zip(preds) {
            match join(e) {
                Some((z, zb)) if st.phi_masks.contains_key(&z) && dominates(head, zb) && dominates(zb, q) => {
                    handed_round = true;
                    if !inside.contains(&z) {
                        inside.push(z);
                        work.push(z);
                    }
                }
                _ => outside.push((e, q)),
            }
        }
    }
    (!outside.is_empty()).then_some((head, outside, handed_round))
}

/// Whether `t` holds in every lane that is in block `at` with all of `facts` holding.
///
/// Where that does not follow from the conditions as they stand, a joined lane mask is
/// taken apart ([`copied_from`]), up to `depth` of them one inside the other:
/// - `t` itself a joined mask's bit holds if every mask it can be a copy of does;
/// - with a joined mask's bit among the facts, `t` follows if it does with the bit clear
///   and with the bit set together with each mask it can be a copy of.
///
/// That needs the lane to have come through the join's block (it dominates `at`; for a join
/// found on an edge of another, the block that edge leaves), and the masks to be built from
/// lane bits that are not written again between the join and where the facts are taken:
/// none whose writer is dominated by the join's block or by one of `through`, the blocks of
/// the joins already taken apart (a bit written in a loop the join heads would be the last
/// round's on the edge and this round's in `facts`).
#[allow(clippy::too_many_arguments)]
fn implied(
    p: &Program,
    st: &Structured,
    def: &HashMap<Value, (usize, Option<usize>)>,
    dominates: &dyn Fn(usize, usize) -> bool,
    (seen, steps): (&std::cell::RefCell<Meets>, &std::cell::Cell<usize>),
    (facts, at, through): (&[(Bool, bool)], usize, &[usize]),
    t: Bool,
    depth: usize,
) -> bool {
    // (a question that takes too many steps is answered "not known")
    if steps.get() == 0 {
        return false;
    }
    steps.set(steps.get() - 1);
    let mut all: Vec<(Bool, bool)> = facts.to_vec();
    all.push((t, false));
    if !st.bools.meet_seen(&all, &mut seen.borrow_mut()) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    // whether a lane bit `e` is built from may have been written again under one of `blocks`
    let stale = |e: Bool, blocks: &[usize]| {
        st.bools.support(e).iter().any(|a| {
            a.values().any(|v| def.get(&v).is_some_and(|&(d, _)| blocks.iter().any(|&j| dominates(j, d))))
        })
    };
    if let Some((Atom::Phi(x), Bool::FALSE, Bool::TRUE)) = st.bools.node(t)
        && st.masks.get(&x) == Some(&t)
        && let Some((head, outside, _)) = copied_from(p, st, def, dominates, x)
        && dominates(head, at)
    {
        let mut through = through.to_vec();
        through.push(head);
        if outside.iter().all(|&(e, _)| {
            !stale(e, &through) && implied(p, st, def, dominates, (seen, steps), (facts, at, &through), e, depth - 1)
        }) {
            return true;
        }
    }
    let joins: Vec<Value> = facts
        .iter()
        .flat_map(|f| st.bools.support(f.0))
        .filter_map(|a| match a {
            Atom::Phi(x) => Some(x),
            _ => None,
        })
        .collect();
    joins.into_iter().any(|x| {
        let Some(&bit) = st.masks.get(&x) else {
            return false;
        };
        let Some((head, outside, handed_round)) = copied_from(p, st, def, dominates, x) else {
            return false;
        };
        if !dominates(head, at) {
            return false;
        }
        let mut through = through.to_vec();
        through.push(head);
        // (handed round a loop, the bit is as old as the loop's start: `t` must not be
        // built from bits written in the loop either)
        if outside.iter().any(|&(e, _)| stale(e, &through)) || handed_round && stale(t, &through) {
            return false;
        }
        let with = |more: &[(Bool, bool)], at: usize| {
            let mut f = facts.to_vec();
            f.extend_from_slice(more);
            implied(p, st, def, dominates, (seen, steps), (&f, at, &through), t, depth - 1)
        };
        // (with the bit clear nothing new is known: only what already followed)
        with(&[(bit, false)], at) && outside.iter().all(|&(e, q)| with(&[(bit, true), (e, true)], q))
    })
}

/// The values made of scalars and the first-lane reads they serve. `all`: per block, whether
/// every lane runs it (`lower::all_lane_blocks`).
pub(super) fn find(p: &Program, st: &Structured, all: &[bool]) -> Made {
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut index = vec![usize::MAX; p.blocks.len()];
    for (n, &b) in order.iter().enumerate() {
        index[b] = n;
    }
    let idom = crate::ir::idoms(&p.blocks, &order, &index);
    let dominates = |a: usize, mut b: usize| loop {
        if a == b {
            return true;
        }
        let d = idom.get(b).copied().unwrap_or(usize::MAX);
        if d == b || d == usize::MAX {
            return false;
        }
        b = d;
    };
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    // where each value is written (program inputs: nowhere, before everything)
    let mut def: HashMap<Value, (usize, Option<usize>)> = HashMap::default();
    // the VGPR values made of scalars, and the compares' answers (by the mask's low dword)
    let mut tags: HashMap<Value, Tag> = HashMap::default();
    let mut answers: HashMap<Value, Tag> = HashMap::default();
    for &b in &order {
        let block = &p.blocks[b];
        for phi in &block.phis {
            def.insert(phi.value, (b, None));
            if matches!(phi.reg, Reg::V(_)) {
                tags.insert(phi.value, Tag::Every);
            }
        }
        for (i, inst) in block.insts.iter().enumerate() {
            for &(_, w) in &inst.writes {
                def.insert(w, (b, Some(i)));
            }
            let tag = st.guards[b][i].map_or(Tag::Every, Tag::When);
            match kind(inst) {
                Some(Kind::Plain(w) | Kind::Select(w, _)) => {
                    tags.insert(w, tag);
                }
                Some(Kind::Compare(m)) => {
                    answers.insert(m, tag);
                }
                None => {}
            }
        }
    }
    let seen = std::cell::RefCell::new(Meets::default());
    // whether the lane bits `t` is built from are all written before block `b` is entered,
    // every time it is (their writers dominate it)
    let settled = |t: Bool, b: usize| {
        st.bools.support(t).iter().all(|a| a.values().all(|v| def.get(&v).is_none_or(|&(d, _)| d != b && dominates(d, b))))
    };
    // whether `t` holds in every lane that is in block `at` with all of `facts` holding
    // (asked again and again while the set settles: each question is answered once)
    let asked: std::cell::RefCell<HashMap<(Vec<(Bool, bool)>, usize, Bool), bool>> = Default::default();
    let implies = |facts: &[(Bool, bool)], at: usize, t: Bool| {
        let key = (facts.to_vec(), at, t);
        if let Some(&known) = asked.borrow().get(&key) {
            return known;
        }
        let steps = std::cell::Cell::new(STEPS);
        let r = implied(p, st, &def, &dominates, (&seen, &steps), (facts, at, &[]), t, DEPTH);
        asked.borrow_mut().insert(key, r);
        r
    };
    let held = |facts: &[(Bool, bool)], at: usize, tag: Option<Tag>| match tag {
        None => false,
        Some(Tag::Every) => true,
        Some(Tag::When(t)) => implies(facts, at, t),
    };
    // The largest set that keeps itself: start from every candidate and take out what
    // fails, until nothing does. (A value carried around a loop is made of scalars if what
    // enters the loop is and what the loop makes of it is.)
    loop {
        let mut changed = false;
        for &b in &order {
            let block = &p.blocks[b];
            for phi in &block.phis {
                let Some(&old) = tags.get(&phi.value) else {
                    continue;
                };
                // The lanes that hold it over every edge: all of them, or those of one
                // condition the edges' own follow from (EXEC inside a loop and the wider
                // EXEC the loop was entered with).
                let args: Option<Vec<(Tag, usize)>> = phi
                    .args
                    .iter()
                    .enumerate()
                    .map(|(k, a)| Some((tags.get(a).copied()?, block.preds.get(k).copied()?)))
                    .collect();
                let tag = args.and_then(|args| {
                    // (`c`: what is known of a lane on each edge beyond what holds in the
                    // block the edge leaves)
                    let over = |c: &dyn Fn(usize) -> Option<Bool>| {
                        args.iter().enumerate().all(|(k, &(t, q))| {
                            let mut facts = vec![(st.reach[q], true)];
                            facts.extend(c(k).map(|c| (c, true)));
                            held(&facts, q, Some(t))
                        })
                    };
                    if over(&|_| None) {
                        return Some(Tag::Every);
                    }
                    if let Some(c) = args.iter().find_map(|&(t, _)| match t {
                        Tag::When(c) if settled(c, b) && over(&|_| Some(c)) => Some(c),
                        _ => None,
                    }) {
                        return Some(Tag::When(c));
                    }
                    // The lanes of EXEC as it is joined at this very block (a loop that
                    // narrows EXEC once it is entered): on each edge that is the mask the
                    // edge brings, and the join is written together with this one.
                    let exec = block.phis.iter().find(|x| x.reg == Reg::S(EXEC))?.value;
                    let (&bit, edges) = (st.masks.get(&exec)?, st.phi_masks.get(&exec)?);
                    (st.bools.node(bit) == Some((Atom::Phi(exec), Bool::FALSE, Bool::TRUE))
                        && edges.len() == args.len()
                        && over(&|k| Some(edges[k])))
                    .then_some(Tag::When(bit))
                });
                if tag != Some(old) {
                    changed = true;
                    match tag {
                        Some(t) => tags.insert(phi.value, t),
                        None => tags.remove(&phi.value),
                    };
                }
            }
            for (i, inst) in block.insts.iter().enumerate() {
                let Some(k) = kind(inst) else { continue };
                let there = match k {
                    Kind::Plain(w) | Kind::Select(w, _) => tags.contains_key(&w),
                    Kind::Compare(m) => answers.contains_key(&m),
                };
                if !there {
                    continue;
                }
                let mut facts = vec![(st.reach[b], true)];
                facts.extend(st.guards[b][i].map(|g| (g, true)));
                let mask = select_mask(inst);
                let mut ok = operands(p, inst).into_iter().all(|reg| match reg {
                    // (every vector instruction reads EXEC; [`kind`] takes none that names it)
                    Reg::S(c) if c == EXEC || c == EXEC + 1 => true,
                    Reg::S(c) if mask.is_some_and(|m| c == m || c == m + 1) => true,
                    Reg::S(_) => inst.read(reg).is_none_or(|x| !is_mask(x)),
                    Reg::V(_) => held(&facts, b, inst.read(reg).and_then(|x| tags.get(&x).copied())),
                    _ => false,
                });
                // a select: the lanes that run it ran the compare, whose answer is one for
                // the wave
                if let Kind::Select(_, m) = k {
                    ok = ok && held(&facts, b, answers.get(&m).copied());
                }
                if !ok {
                    match k {
                        Kind::Plain(w) | Kind::Select(w, _) => tags.remove(&w),
                        Kind::Compare(m) => answers.remove(&m),
                    };
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    // The reads.
    let mut made = Made::default();
    let Some(regions) = super::lower::lane_regions(st) else {
        return made;
    };
    for &b in &order {
        for (i, inst) in p.blocks[b].insts.iter().enumerate() {
            if inst.name() != "v_readfirstlane_b32" {
                continue;
            }
            let Fields::Valu(v) = &inst.fields else { continue };
            let Some(&Operand::Vector { reg, .. }) = v.src.first() else {
                continue;
            };
            let Some(w) = inst.read(Reg::V(reg)) else { continue };
            let guard = st.guards[b][i];
            let mut facts = vec![(st.reach[b], true)];
            facts.extend(guard.map(|g| (g, true)));
            // a lane of EXEC here ran the instruction that made the value
            if !held(&facts, b, tags.get(&w).copied()) {
                continue;
            }
            // and there is one
            if let Some(g) = guard {
                let some_lane = all.get(b).copied().unwrap_or(false)
                    && st.wide.iter().any(|&q| {
                        let LaneExit::Branch { when, taken, not_taken } = st.exits[q] else {
                            return false;
                        };
                        let Some(any) = st.wave_any.get(q).copied().flatten() else {
                            return false;
                        };
                        // the edge the wave only takes with some lane for it (`when` holding
                        // in one, or failing in one)
                        let s = if any { taken } else { not_taken };
                        taken != not_taken
                            && p.blocks[s].preds.as_slice() == [q]
                            && dominates(s, b)
                            && implies(&[(when, any), (st.reach[b], true)], b, g)
                    });
                if !some_lane {
                    continue;
                }
            }
            // What the read is made of, and whether every lane of the console wave that
            // holds it holds the same: see [`alike`].
            match alike(p, &def, &regions, w, b) {
                Ok((needed, compares)) => {
                    made.reads.insert((b, i));
                    made.needed.extend(needed);
                    made.compares.extend(compares);
                }
                Err(_) => {}
            }
        }
    }
    made
}

/// The values a first-lane read of `w` (in block `at`) is made of, and the compares among
/// them a select reads, if every lane of the console wave that gets to the read with `w`
/// holds the same value; else the block where that fails.
///
/// What a lane holds is what the scalars made along the lane's own path. That is one value
/// for the wave where every choice of path the values depend on is the whole wave's: no
/// value is made under a per-lane branch (in its region, [`super::lower::lane_regions`]) and
/// used where lanes that did not take that path, or took it another number of times (a
/// per-lane loop left at different rounds), stand too; and no join of them takes its value
/// by an edge that a per-lane branch chose. Each thread of the two host waves then computes
/// the value the console's first lane of EXEC holds, whichever lane that is.
fn alike(
    p: &Program,
    def: &HashMap<Value, (usize, Option<usize>)>,
    regions: &[(usize, Vec<bool>)],
    w: Value,
    at: usize,
) -> Result<(HashSet<Value>, HashSet<(usize, usize)>), usize> {
    // made in `d`, used in `u`: `d` in a per-lane region that `u` is not in
    let apart = |d: usize, u: usize| regions.iter().any(|(_, r)| r[d] && !r[u]);
    // a join some of whose ways in a per-lane branch chose
    let chosen = |b: usize| {
        regions.iter().any(|(x, r)| !r[b] && p.blocks[b].preds.iter().any(|&q| q == *x || r[q]))
    };
    let vectors = |b: usize, i: usize| {
        let inst = &p.blocks[b].insts[i];
        operands(p, inst)
            .into_iter()
            .filter(|r| matches!(r, Reg::V(_)))
            .filter_map(|r| inst.read(r))
            .collect::<Vec<Value>>()
    };
    let (mut needed, mut compares) = (HashSet::default(), HashSet::default());
    let mut seen: HashSet<(Value, usize)> = HashSet::default();
    let mut work = vec![(w, at)];
    while let Some((v, u)) = work.pop() {
        if !seen.insert((v, u)) {
            continue;
        }
        needed.insert(v);
        let Some(&(b, i)) = def.get(&v) else { continue };
        if apart(b, u) {
            return Err(p.blocks[u].offset);
        }
        match i {
            None => {
                if chosen(b) {
                    return Err(p.blocks[b].offset);
                }
                if let Some(phi) = p.blocks[b].phis.iter().find(|phi| phi.value == v) {
                    work.extend(phi.args.iter().map(|&a| (a, b)));
                }
            }
            Some(i) => {
                work.extend(vectors(b, i).into_iter().map(|a| (a, b)));
                if let Some(Kind::Select(_, m)) = kind(&p.blocks[b].insts[i])
                    && let Some(&(cb, Some(ci))) = def.get(&m)
                {
                    if apart(cb, b) {
                        return Err(p.blocks[b].offset);
                    }
                    compares.insert((cb, ci));
                    work.extend(vectors(cb, ci).into_iter().map(|a| (a, cb)));
                }
            }
        }
    }
    Ok((needed, compares))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::build;

    const S_ENDPGM: u32 = 0xBF81_0000;

    // VOP1: bits 31:25 = 0x3F, opcode at 16:9.
    const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    // VOP2: opcode at 31:25, vsrc1 at 16:9.
    const fn vop2(op: u8, vdst: u8, vsrc1: u8, src0: u16) -> u32 {
        (op as u32) << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    // VOPC: bits 31:25 = 0x3E, opcode at 24:17, vsrc1 at 16:9.
    const fn vopc(op: u16, vsrc1: u8, src0: u16) -> u32 {
        0x7C00_0000 | (op as u32) << 17 | (vsrc1 as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    // VOP3: bits 31:26 = 0x35, opcode at 25:16, vdst at 7:0.
    const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
        [
            0x35 << 26 | (op as u32 & 0x3FF) << 16 | vdst as u32,
            (src2 as u32 & 0x1FF) << 18 | (src1 as u32 & 0x1FF) << 9 | (src0 as u32 & 0x1FF),
        ]
    }

    // VOP3P: bits 31:26 = 0x33, opcode at 22:16, vdst at 7:0.
    const fn vop3p(op: u16, vdst: u8, src0: u16, src1: u16) -> [u32; 2] {
        [
            0x33 << 26 | (op as u32 & 0x7F) << 16 | vdst as u32,
            (src1 as u32 & 0x1FF) << 9 | (src0 as u32 & 0x1FF),
        ]
    }

    const V_CNDMASK_B32: u8 = 0x01;
    const V_DOT2C_F32_F16: u8 = 0x02;
    const V_ADD_F32: u8 = 0x03;
    const V_LSHRREV_B32: u8 = 0x16;
    const V_FMAC_F32: u8 = 0x2b;
    const V_ADD_F16: u8 = 0x32;

    const V_MOV_B32: u16 = 0x001;
    const V_READFIRSTLANE_B32: u16 = 0x002;
    const V_CVT_F16_F32: u16 = 0x00a;
    const V_CVT_F32_F16: u16 = 0x00b;

    const V_CMP_EQ_F32: u16 = 0x002;
    const V_CMPX_EQ_F32: u16 = 0x012;

    const V_PK_ADD_F16: u16 = 0x00f;
    const V_MAD_U64_U32: u16 = 0x176;
    const V_ADD_CO_U32: u16 = 0x30f;
    const V_MBCNT_LO_U32_B32: u16 = 0x365;

    /// `v<reg>` as a 9-bit source field; `s<code>` is the code itself.
    const fn v(reg: u8) -> u16 {
        256 + reg as u16
    }

    fn program(words: &[u32]) -> Program {
        let mut all = words.to_vec();
        all.push(S_ENDPGM);
        let bytes = all
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        build(&bytes, true, 8).expect("build")
    }

    fn first_kind(p: &Program) -> Option<Kind> {
        kind(&p.blocks[0].insts[0])
    }

    /// The SSA value written by write `write` of instruction `inst` of block 0.
    fn written(p: &Program, inst: usize, write: usize) -> Value {
        p.blocks[0].insts[inst].writes[write].1
    }

    fn names(p: &Program) -> Vec<&'static str> {
        p.blocks[0].insts.iter().map(Inst::name).collect()
    }

    #[test]
    fn partial_flags_16_and_8_bit_results_but_not_packed_or_32_bit() {
        for name in [
            "v_add_f16",
            "v_cvt_f16_f32",
            "v_add_i16",
            "v_lshlrev_b16",
            "v_add_u8",
        ] {
            assert!(partial(name), "{name}");
        }
        for name in [
            "v_mixlo_f16",
            "v_mixhi_f16",
            "v_fma_mixlo_f16",
            "v_fma_mixhi_f16",
        ] {
            assert!(partial(name), "{name}");
        }
        for name in [
            "v_add_f32",
            "v_cvt_f32_f16",
            "v_cndmask_b32",
            "v_mad_u32_u24",
            "v_dot2c_f32_f16",
            "v_pk_add_f16",
            "v_pk_fmac_f16",
            "v_cvt_pk_u8_f32",
            "v_lshrrev_b32",
        ] {
            assert!(!partial(name), "{name}");
        }
    }

    #[test]
    fn kind_accepts_plain_vector_instructions_and_rejects_16_bit_results() {
        let p = program(&[
            vop1(V_MOV_B32, 1, v(0)),        // v_mov_b32 v1, v0
            vop2(V_ADD_F32, 2, 3, v(1)),     // v_add_f32 v2, v1, v3
            vop2(V_LSHRREV_B32, 4, 5, v(2)), // v_lshrrev_b32 v4, v2, v5
            vop1(V_CVT_F32_F16, 6, v(4)),    // v_cvt_f32_f16 v6, v4
            vop2(V_ADD_F16, 7, 5, v(2)),     // v_add_f16 v7, v2, v5
            vop1(V_CVT_F16_F32, 8, v(2)),    // v_cvt_f16_f32 v8, v2
        ]);
        assert_eq!(
            names(&p)[..6],
            [
                "v_mov_b32",
                "v_add_f32",
                "v_lshrrev_b32",
                "v_cvt_f32_f16",
                "v_add_f16",
                "v_cvt_f16_f32"
            ]
        );
        for (inst, reg) in [(0, 1), (1, 2), (2, 4), (3, 6)] {
            let w = written(&p, inst, 0);
            assert_eq!(
                kind(&p.blocks[0].insts[inst]),
                Some(Kind::Plain(w)),
                "inst {inst}"
            );
            assert_eq!(p.blocks[0].insts[inst].writes[0].0, Reg::V(reg));
        }
        assert_eq!(kind(&p.blocks[0].insts[4]), None);
        assert_eq!(kind(&p.blocks[0].insts[5]), None);

        // A packed 16-bit pair writes one dword without keeping an old half.
        let packed = program(&vop3p(V_PK_ADD_F16, 1, v(0), v(2)));
        assert_eq!(names(&packed)[0], "v_pk_add_f16");
        assert_eq!(
            first_kind(&packed),
            Some(Kind::Plain(written(&packed, 0, 0)))
        );
    }

    #[test]
    fn kind_reads_a_selects_mask_dword() {
        let p = program(&[
            vop2(V_CNDMASK_B32, 2, 1, v(0)), // v_cndmask_b32 v2, v0, v1, vcc
            vop2(V_ADD_F32, 3, 1, v(0)),     // v_add_f32 v3, v0, v1
        ]);
        assert_eq!(names(&p)[..2], ["v_cndmask_b32", "v_add_f32"]);
        let select = &p.blocks[0].insts[0];
        let mask = select
            .read(Reg::S(crate::ir::VCC))
            .expect("the select reads vcc");
        assert_eq!(kind(select), Some(Kind::Select(written(&p, 0, 0), mask)));
        assert_eq!(select_mask(select), Some(crate::ir::VCC));
        assert_eq!(select_mask(&p.blocks[0].insts[1]), None);
    }

    #[test]
    fn kind_accepts_a_compare_to_vcc_and_rejects_a_cmpx_that_writes_exec() {
        let p = program(&[
            vopc(V_CMP_EQ_F32, 1, v(0)),  // v_cmp_eq_f32 vcc, v0, v1
            vopc(V_CMPX_EQ_F32, 1, v(0)), // v_cmpx_eq_f32 vcc, v0, v1
        ]);
        assert_eq!(names(&p)[..2], ["v_cmp_eq_f32", "v_cmpx_eq_f32"]);
        let compare = &p.blocks[0].insts[0];
        let vcc = compare
            .write(Reg::S(crate::ir::VCC))
            .expect("the compare writes vcc");
        assert_eq!(kind(compare), Some(Kind::Compare(vcc)));
        let cmpx = &p.blocks[0].insts[1];
        assert!(
            cmpx.writes.iter().any(|(r, _)| *r == Reg::S(EXEC)),
            "{:?}",
            cmpx.writes
        );
        assert_eq!(kind(cmpx), None);
    }

    #[test]
    fn kind_rejects_lane_operations_lane_mask_operands_and_carries() {
        let mut words = vec![
            vop1(V_READFIRSTLANE_B32, 10, v(0)), // v_readfirstlane_b32 s10, v0
        ];
        words.extend(vop3(V_MBCNT_LO_U32_B32, 1, v(0), v(1), 0)); // v_mbcnt_lo_u32_b32 v1, v0, v1
        words.extend(vop3(V_ADD_CO_U32, 1, v(0), v(1), 0)); // v_add_co_u32 v1, vcc, v0, v1
        words.push(vop1(V_MOV_B32, 1, EXEC as u16)); // v_mov_b32 v1, exec_lo
        words.push(vop1(V_MOV_B32, 1, 252)); // v_mov_b32 v1, 252
        words.extend(vop3(V_MAD_U64_U32, 1, v(0), v(1), v(2))); // v_mad_u64_u32 v[1:2], v0, v1, v[2:3]
        words.push(vop2(V_ADD_F32, 4, 1, v(0))); // v_add_f32 v4, v0, v1
        let p = program(&words);
        assert_eq!(
            names(&p)[..7],
            [
                "v_readfirstlane_b32",
                "v_mbcnt_lo_u32_b32",
                "v_add_co_u32",
                "v_mov_b32",
                "v_mov_b32",
                "v_mad_u64_u32",
                "v_add_f32",
            ]
        );
        assert!(matches!(
            p.blocks[0].insts[3].fields,
            Fields::Valu(ref v) if v.src[0] == Operand::Scalar { code: EXEC, dwords: 1 }
        ));
        assert!(matches!(
            p.blocks[0].insts[4].fields,
            Fields::Valu(ref v) if v.src[0] == Operand::Const(252)
        ));
        for inst in 0..6 {
            assert_eq!(
                kind(&p.blocks[0].insts[inst]),
                None,
                "inst {inst}: {}",
                names(&p)[inst]
            );
        }
        assert_eq!(
            kind(&p.blocks[0].insts[6]),
            Some(Kind::Plain(written(&p, 6, 0)))
        );
    }

    #[test]
    fn kind_rejects_dpp_and_sdwa_vector_instructions() {
        // src0 = 0xFA selects DPP16, 0xF9 selects SDWA; both read the extension word.
        let dpp = program(&[vop2(V_ADD_F32, 1, 2, 0xFA), 0]);
        let sdwa = program(&[vop2(V_ADD_F32, 1, 2, 0xF9), 0]);
        assert_eq!(names(&dpp)[0], "v_add_f32");
        assert_eq!(names(&sdwa)[0], "v_add_f32");
        assert!(matches!(dpp.blocks[0].insts[0].fields, Fields::Valu(ref v) if v.dpp.is_some()));
        assert!(matches!(sdwa.blocks[0].insts[0].fields, Fields::Valu(ref v) if v.sdwa.is_some()));
        assert_eq!(first_kind(&dpp), None);
        assert_eq!(first_kind(&sdwa), None);
    }

    #[test]
    fn operands_include_the_destination_only_for_accumulating_instructions() {
        let p = program(&[
            vop2(V_ADD_F32, 1, 2, v(0)),       // v_add_f32 v1, v0, v2
            vop2(V_FMAC_F32, 3, 2, v(0)),      // v_fmac_f32 v3, v0, v2
            vop2(V_DOT2C_F32_F16, 4, 2, v(0)), // v_dot2c_f32_f16 v4, v0, v2
        ]);
        assert_eq!(
            names(&p)[..3],
            ["v_add_f32", "v_fmac_f32", "v_dot2c_f32_f16"]
        );
        let plain = operands(&p, &p.blocks[0].insts[0]);
        assert!(
            plain.contains(&Reg::V(0)) && plain.contains(&Reg::V(2)),
            "{plain:?}"
        );
        assert!(!plain.contains(&Reg::V(1)), "{plain:?}");
        for (inst, dst) in [(1, 3), (2, 4)] {
            let regs = operands(&p, &p.blocks[0].insts[inst]);
            assert_eq!(
                regs.iter().filter(|r| **r == Reg::V(dst)).count(),
                1,
                "{regs:?}"
            );
            assert!(
                regs.contains(&Reg::V(0)) && regs.contains(&Reg::V(2)),
                "{regs:?}"
            );
        }
    }

    #[test]
    fn find_serves_a_first_lane_read_of_values_made_of_scalars_and_selects() {
        let p = program(&[
            vop1(V_MOV_B32, 1, 0),               // v_mov_b32 v1, s0
            vop1(V_MOV_B32, 2, 1),               // v_mov_b32 v2, s1
            vopc(V_CMP_EQ_F32, 2, v(1)),         // v_cmp_eq_f32 vcc, v1, v2
            vop2(V_CNDMASK_B32, 3, 2, v(1)),     // v_cndmask_b32 v3, v1, v2, vcc
            vop1(V_READFIRSTLANE_B32, 10, v(3)), // v_readfirstlane_b32 s10, v3
        ]);
        assert_eq!(
            names(&p)[..5],
            [
                "v_mov_b32",
                "v_mov_b32",
                "v_cmp_eq_f32",
                "v_cndmask_b32",
                "v_readfirstlane_b32"
            ]
        );
        let wide = HashSet::default();
        let st = crate::structure::structure_wide(&p, &wide).expect("structure");
        let all = crate::emit::lower::all_lane_blocks(&st).expect("all-lane blocks");
        let made = find(&p, &st, &all);
        assert_eq!(made.reads, [(0, 4)].into_iter().collect());
        assert_eq!(made.compares, [(0, 2)].into_iter().collect());
        let expected: HashSet<Value> = [0, 1, 3].into_iter().map(|i| written(&p, i, 0)).collect();
        assert_eq!(made.needed, expected);
        assert!(
            p.blocks[0].insts[4]
                .writes
                .iter()
                .all(|(r, _)| *r == Reg::S(10))
        );
    }
}
