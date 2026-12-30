//! RDNA nested-join structuring (`REVIVE_AMD_NESTS`): puts wide side joins of
//! a compute program inside one another for AMD's Windows D3D12 shader compiler
//! (`amdxc64.dll`).
//!
//! `amdxc64.dll` expects strictly nested branch diamonds. When branches jump
//! straight to a side join that is not the immediate post-dominator where the
//! enclosing branch tree reconverges, `amdxc64.dll` duplicates the code behind
//! that join for every incoming edge and keeps every copy's live values.
//! `CS_ScreenProbes_ActivateRays` ([`ACTIVATE_RAYS`], `0x39f0_e9ae_b156_a61c`)
//! has such a join with 222 incoming edges, causing `amdxc64.dll` to expand the
//! shader to 50,000â€“80,000 instructions and stall pipeline creation for 30â€“120
//! seconds.
//!
//! [`Module::nest_joins`] routes exits from each part of such a branch tree
//! through a linear chain of `meet` blocks behind it: each exiting edge records
//! its target number and any carried phi values, and the `meet` chain dispatches
//! to each side join in topological order before reaching the region's
//! post-dominator. Nothing executes twice, and every value and memory effect is
//! bit-exact.
//!
//! Ported and adapted from `Xiaohu`
//! (`crates/xiaohu-shader/src/emit/bitcode/opt/nests.rs`), originally by
//! **mandy**, under `GPL-3.0-or-later`, including the 1,200-seed
//! tangled-CFG equivalence test suite.

use super::super::{Attr, FxHashMap, Module, Op, Term, Ty, V, pred, successors};
use super::{FxHashSet, Tree};

const NONE: usize = usize::MAX;

/// `CS_ScreenProbes_ActivateRays` (`39f0e9aeb156a61c`), the compute program
/// whose 222-way side join causes `amdxc64.dll` code-duplication blowup.
pub(crate) const ACTIVATE_RAYS: u64 = 0x39f0_e9ae_b156_a61c;

/// Minimum side-join fan-in (`>= 16` forward incoming edges) required for
/// `Shader::finish` to structure side joins under `REVIVE_AMD_NESTS`.
pub(crate) const DEFAULT_NEST_WIDTH: usize = 16;

/// Mode for `REVIVE_AMD_NESTS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AmdNestsMode {
    /// `0` / `off` / `false` / `no`: completely disabled.
    Off,
    /// Unset / empty / `auto` (default): active on native Windows AMD
    /// (`host_is_amd() && !on_wine()`) for [`ACTIVATE_RAYS`] only.
    Auto,
    /// `1` / `on` / `true` / `yes`: active on AMD hosts (`host_is_amd()`) for
    /// [`ACTIVATE_RAYS`] only.
    Known,
    /// `here`: active on any host GPU (including NVIDIA / WARP / Wine) for
    /// [`ACTIVATE_RAYS`] only, mirroring Xiaohu's `here` for cross-vendor testing.
    Here,
    /// `all`: active on native Windows AMD (`host_is_amd() && !on_wine()`) for
    /// any safe compute shader with `widest_side_join >= 16`.
    All,
}

pub(crate) fn parse_amd_nests(raw: Option<&str>) -> AmdNestsMode {
    let Some(s) = raw else {
        return AmdNestsMode::Auto;
    };
    match s.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => AmdNestsMode::Off,
        "1" | "on" | "true" | "yes" => AmdNestsMode::Known,
        "here" => AmdNestsMode::Here,
        "all" => AmdNestsMode::All,
        "" | "auto" => AmdNestsMode::Auto,
        _ => AmdNestsMode::Auto,
    }
}

#[cfg(test)]
thread_local! {
    static TEST_AMD_NESTS_MODE: std::cell::Cell<Option<AmdNestsMode>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_test_amd_nests_mode<R>(mode: AmdNestsMode, f: impl FnOnce() -> R) -> R {
    crate::with_translation_setting(&TEST_AMD_NESTS_MODE, Some(mode), f)
}

pub(crate) fn amd_nests_mode() -> AmdNestsMode {
    #[cfg(test)]
    {
        TEST_AMD_NESTS_MODE.get().unwrap_or(AmdNestsMode::Auto)
    }
    #[cfg(not(test))]
    {
        static MODE: std::sync::OnceLock<AmdNestsMode> = std::sync::OnceLock::new();
        *MODE.get_or_init(|| {
            let raw = std::env::var_os("REVIVE_AMD_NESTS");
            let lossy = raw.as_ref().map(|v| v.to_string_lossy());
            parse_amd_nests(lossy.as_deref())
        })
    }
}

/// Pure decision function for whether `REVIVE_AMD_NESTS` activates on a
/// shader of stage `is_compute` and container `hash`.
///
/// Non-compute shaders (`!is_compute`, e.g. pixel, mesh, vertex, geometry) are
/// unconditionally excluded in every mode.
pub(crate) fn amd_nests_for(
    mode: AmdNestsMode,
    is_compute: bool,
    amd: bool,
    on_wine: bool,
    hash: u64,
) -> bool {
    if !is_compute {
        return false;
    }
    match mode {
        AmdNestsMode::Off => false,
        AmdNestsMode::Auto => amd && !on_wine && hash == ACTIVATE_RAYS,
        AmdNestsMode::Known => amd && hash == ACTIVATE_RAYS,
        AmdNestsMode::Here => hash == ACTIVATE_RAYS,
        AmdNestsMode::All => amd && !on_wine,
    }
}

/// Whether `REVIVE_AMD_NESTS` is active on this host for compute shader `hash`.
pub(crate) fn amd_nests_enabled(hash: u64) -> bool {
    amd_nests_for(
        amd_nests_mode(),
        true,
        crate::emit::host_is_amd(),
        crate::emit::on_wine(),
        hash,
    )
}

/// A tree of branches below one block whose joins lie aside.
struct Region {
    /// Those joins, in the order of the code.
    joins: Vec<usize>,
    /// Where all of its ways end.
    end: usize,
    /// The blocks before the first join, then those from each join on.
    parts: Vec<Vec<usize>>,
    /// Each block's place in the order of the code.
    number: Vec<usize>,
}

/// A block that leaves its part of a [`Region`].
struct Way {
    from: usize,
    /// The condition, where both its sides leave.
    on: Option<V>,
    /// The targets it leaves for (a join's number, or theirs plus one for the end)
    /// with what it brings to each one's joins of values.
    arms: Vec<(usize, Vec<V>)>,
}

/// How a value reaches a target through the chain.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Carried {
    /// The same on every way, made before the tree.
    Known(V),
    /// By this place of what the chain holds.
    Slot(usize),
}

struct Shape {
    tree: Tree,
    /// Each block's place in the order of the code.
    number: Vec<usize>,
    /// The header of the innermost loop each block is in, and the blocks of each loop by its header.
    inner: Vec<usize>,
    inside: FxHashMap<usize, Vec<bool>>,
}

/// The main way through a loop's body, or through the program: the blocks that
/// lead to its last one, and where the ways out of each meet if no block leaves it.
struct Course {
    stays: Vec<bool>,
    after: Vec<usize>,
}

impl Module {
    /// Puts the joins inside one another where one that lies aside takes `wide`
    /// ways or more. Returns how many trees of branches it changed; `0`: the
    /// program does what it did, with one latch a loop.
    #[cfg(test)]
    pub(crate) fn nest_joins(&mut self, wide: usize) -> usize {
        self.nest_joins_checked(wide, false)
    }

    /// [`Self::nest_joins`] with optional rejection of active-mask wave
    /// operations (`forbid_wave_ops`, used for unverified compute shaders
    /// outside [`ACTIVATE_RAYS`] under `REVIVE_AMD_NESTS=all`).
    ///
    /// Always rejects pixel-stage modules and any candidate region containing
    /// thread-group barriers (`Attr::NoDuplicate` / `dx.op.barrier`),
    /// implicit-LOD / screen-space derivative intrinsics, quad operations,
    /// helper-lane queries, or `discard`.
    pub(crate) fn nest_joins_checked(&mut self, wide: usize, forbid_wave_ops: bool) -> usize {
        if self.pixel_stage {
            return 0;
        }
        self.single_latches(true);
        if self
            .shape_of_joins()
            .is_some_and(|shape| self.widest_side_join(&shape) >= wide)
        {
            self.nest_all(forbid_wave_ops)
        } else {
            0
        }
    }

    /// [`Self::nest_joins_checked`] whatever their width.
    fn nest_all(&mut self, forbid_wave_ops: bool) -> usize {
        self.pass_plain_joins();
        let mut nested = 0;
        while let Some(region) = self.unnested(forbid_wave_ops) {
            self.nest(&region);
            nested += 1;
        }
        nested
    }

    /// Whether any block in `held` contains a barrier, discard, implicit-LOD or
    /// derivative intrinsic, quad operation, helper-lane query, or (when
    /// `forbid_wave_ops` is set) an active-mask-dependent wave intrinsic.
    fn region_has_hazards(&self, held: &[usize], forbid_wave_ops: bool) -> bool {
        for &b in held {
            for &inst_id in &self.blocks[b].body {
                let Op::Call(f, args) = &self.insts[inst_id as usize].op else {
                    continue;
                };
                let func = &self.funcs[*f as usize];
                if func.attr == Some(Attr::NoDuplicate) {
                    return true;
                }
                let short = func.name.strip_prefix("dx.op.").unwrap_or(&func.name);
                if short == "barrier"
                    || short == "discard"
                    || short == "isHelperLane"
                    || short.starts_with("quad")
                    || short.starts_with("calculateLOD")
                    || short.starts_with("writeSamplerFeedback")
                {
                    return true;
                }
                if short.starts_with("sample")
                    && !short.starts_with("sampleLevel")
                    && !short.starts_with("sampleGrad")
                    && !short.starts_with("sampleCmpLevelZero")
                {
                    return true;
                }
                if short.starts_with("unary.")
                    && let Some(op) = args.first().and_then(|&a| self.int_value(a))
                    && matches!(op, 83..=86)
                {
                    return true;
                }
                if forbid_wave_ops
                    && short.starts_with("wave")
                    && short != "waveGetLaneIndex"
                    && short != "waveGetLaneCount"
                {
                    return true;
                }
            }
        }
        false
    }

    /// `None`: a branch with one target twice, or a loop with two ways in.
    fn shape_of_joins(&self) -> Option<Shape> {
        let n = self.blocks.len();
        if n == 0 {
            return None;
        }
        let tree = self.dominator_tree();
        let mut number = vec![NONE; n];
        for (k, &b) in tree.order.iter().enumerate() {
            number[b] = k;
        }
        for &b in &tree.order {
            let to = successors(self.blocks[b].term);
            let twice = matches!(*to, [t, f] if t == f);
            if twice
                || to
                    .iter()
                    .any(|&s| number[s] <= number[b] && !Self::dominates(&tree.idom, s, b))
            {
                return None;
            }
        }
        let mut inner = vec![NONE; n];
        let mut inside = FxHashMap::default();
        // (the largest first: a block's last word is its innermost loop's)
        for lp in loops_of(self, &tree).into_iter().rev() {
            for (b, _) in lp.1.iter().enumerate().filter(|(_, inside)| **inside) {
                inner[b] = lp.0;
            }
            inside.insert(lp.0, lp.1);
        }
        Some(Shape {
            tree,
            number,
            inner,
            inside,
        })
    }

    /// The [`Course`] of the loop with the header `around` ([`NONE`]: of the program).
    fn course(&self, shape: &Shape, around: usize) -> Option<Course> {
        let Shape { tree, inside, .. } = shape;
        let held = |b: usize| inside.get(&around).is_none_or(|held| held[b]);
        let ends = |b: usize| match self.blocks[b].term {
            Some(Term::Ret) => around == NONE,
            term => successors(term).contains(&around),
        };
        let leads = |last: usize| {
            let mut stays = vec![false; self.blocks.len()];
            stays[last] = true;
            let mut work = vec![last];
            while let Some(b) = work.pop() {
                for &p in tree.preds[b].iter().filter(|&&p| held(p)) {
                    if b != around && !stays[p] {
                        stays[p] = true;
                        work.push(p);
                    }
                }
            }
            stays
        };
        let ways = tree
            .order
            .iter()
            .copied()
            .filter(|&b| held(b) && ends(b))
            .map(|b| (b, leads(b)));
        let (_, stays) = ways.max_by_key(|(b, stays)| {
            (stays.iter().filter(|&&s| s).count(), tree.preds[*b].len())
        })?;
        let mut cut = FxHashSet::default();
        for &b in tree.order.iter().filter(|&&b| stays[b]) {
            for &s in successors(self.blocks[b].term).iter() {
                if !stays[s] || s == around {
                    cut.insert((b, s));
                }
            }
        }
        Some(Course {
            stays,
            after: self.post_dominators_without(tree, &cut),
        })
    }

    /// The most ways into a join that is not where the branches it lies below end.
    fn widest_side_join(&self, shape: &Shape) -> usize {
        let Shape {
            tree,
            number,
            inner,
            ..
        } = shape;
        let mut courses: FxHashMap<usize, Option<Course>> = FxHashMap::default();
        let mut widest = 0;
        for &b in &tree.order[1..] {
            let ways = tree.preds[b]
                .iter()
                .filter(|&&p| number[p] < number[b])
                .count();
            let above = tree.idom[b];
            if ways < 2 || ways <= widest {
                continue;
            }
            let course = courses
                .entry(inner[above])
                .or_insert_with(|| self.course(shape, inner[above]));
            if course
                .as_ref()
                .is_some_and(|c| c.stays[b] && c.stays[above] && c.after[above] != b)
            {
                widest = ways;
            }
        }
        widest
    }

    /// A join with nothing in it that only goes on: each way into it goes where
    /// it goes. Returns how many did.
    fn pass_plain_joins(&mut self) -> usize {
        let Tree {
            order,
            mut preds,
            idom,
            ..
        } = self.dominator_tree();
        let header: Vec<bool> = (0..self.blocks.len())
            .map(|b| preds[b].iter().any(|&p| Self::dominates(&idom, b, p)))
            .collect();
        let mut passed = 0;
        for &e in order[1..].iter().rev() {
            let blk = &self.blocks[e];
            let Some(Term::Br(to)) = blk.term else {
                continue;
            };
            if preds[e].len() < 2
                || header[e]
                || header[to]
                || !blk.phis.is_empty()
                || !blk.body.is_empty()
            {
                continue;
            }
            let (straight, kept): (Vec<usize>, Vec<usize>) = preds[e]
                .iter()
                .partition(|&&p| !successors(self.blocks[p].term).contains(&to));
            if straight.is_empty() {
                continue;
            }
            for &p in &straight {
                self.turn(p, e, to);
            }
            for k in 0..self.blocks[to].phis.len() {
                let phi = self.blocks[to].phis[k] as usize;
                if let Op::Phi(incoming) = &mut self.insts[phi].op
                    && let Some(at) = incoming.iter().position(|x| x.1 == e)
                {
                    let v = incoming[at].0;
                    if kept.is_empty() {
                        incoming.swap_remove(at);
                    }
                    incoming.extend(straight.iter().map(|&p| (v, p)));
                }
            }
            if kept.is_empty() {
                preds[to].retain(|&p| p != e);
            }
            preds[to].extend(&straight);
            passed += straight.len();
            preds[e] = kept;
        }
        passed
    }

    /// The branch of block `at` goes to `to` in place of `from`.
    fn turn(&mut self, at: usize, from: usize, to: usize) {
        let via = |b: usize| if b == from { to } else { b };
        self.blocks[at].term = match self.blocks[at].term {
            Some(Term::Br(b)) => Some(Term::Br(via(b))),
            Some(Term::CondBr(c, t, f)) => Some(Term::CondBr(c, via(t), via(f))),
            other => other,
        };
    }

    /// The first safe tree of branches with a join aside.
    fn unnested(&self, forbid_wave_ops: bool) -> Option<Region> {
        let shape = self.shape_of_joins()?;
        let Shape {
            tree,
            number,
            inner,
            ..
        } = &shape;
        let mut courses: FxHashMap<usize, Option<Course>> = FxHashMap::default();
        let mut part = vec![NONE; self.blocks.len()];
        for &d in &tree.order {
            let ways = |j: usize| {
                tree.preds[j]
                    .iter()
                    .filter(|&&p| number[p] < number[j])
                    .count()
            };
            if tree.children[d].len() < 2 || !tree.children[d].iter().any(|&j| ways(j) > 1) {
                continue;
            }
            let around = inner[d];
            let course = courses
                .entry(around)
                .or_insert_with(|| self.course(&shape, around));
            let Some(Course { stays, after }) = course else {
                continue;
            };
            let end = after[d];
            if !stays[d] || end >= self.blocks.len() {
                continue;
            }
            let mut joins: Vec<usize> = tree.children[d]
                .iter()
                .copied()
                .filter(|&j| j != end && stays[j] && number[j] < number[end] && ways(j) > 1)
                .collect();
            if joins.is_empty() {
                continue;
            }
            joins.sort_unstable_by_key(|&j| number[j]);
            part[d] = 0;
            let mut held = vec![d];
            let mut work = vec![d];
            let mut whole = true;
            while let Some(b) = work.pop() {
                for &s in successors(self.blocks[b].term)
                    .iter()
                    .filter(|&&s| s != end && s != around && stays[s])
                {
                    if number[s] <= number[b] {
                        whole &= s != d && part[s] != NONE;
                    } else if part[s] == NONE {
                        whole &= Self::dominates(&tree.idom, d, s);
                        part[s] = 0;
                        held.push(s);
                        work.push(s);
                    }
                }
            }
            if whole && !self.region_has_hazards(&held, forbid_wave_ops) {
                held.sort_unstable_by_key(|&b| number[b]);
                for &b in &held[1..] {
                    part[b] = joins
                        .iter()
                        .position(|&j| j == b)
                        .map_or(part[tree.idom[b]], |k| k + 1);
                }
                let mut parts = vec![Vec::new(); joins.len() + 1];
                for &b in &held {
                    parts[part[b]].push(b);
                }
                return Some(Region {
                    joins,
                    end,
                    parts,
                    number: shape.number,
                });
            }
            for &b in &held {
                part[b] = NONE;
            }
        }
        None
    }

    /// Every way out of a part of `region` goes to one block behind it, with the
    /// number of where it is to go and what it brings there; those blocks, one
    /// after the other, send it on.
    fn nest(&mut self, region: &Region) {
        let last = region.joins.len();
        let targets: Vec<usize> = region.joins.iter().copied().chain([region.end]).collect();
        let meets: Vec<usize> = (0..last).map(|_| self.new_block()).collect();
        let ways = self.ways_out(region, &targets, &meets);
        let (carried, slots) = self.carried(region, &targets, &ways);
        for (to, &t) in targets.iter().enumerate() {
            let gone: FxHashSet<usize> = ways
                .iter()
                .flatten()
                .filter(|w| w.arms.iter().any(|a| a.0 == to))
                .map(|w| w.from)
                .collect();
            for k in 0..self.blocks[t].phis.len() {
                let phi = self.blocks[t].phis[k] as usize;
                if let Op::Phi(incoming) = &mut self.insts[phi].op {
                    incoming.retain(|x| !gone.contains(&x.1));
                }
            }
        }
        let mut needed = vec![vec![false; slots.len()]; last];
        for (to, how) in carried.iter().enumerate() {
            let Some(first) = ways
                .iter()
                .position(|out| out.iter().flat_map(|w| &w.arms).any(|a| a.0 == to))
            else {
                continue;
            };
            for how in how {
                if let Carried::Slot(slot) = *how {
                    needed[first..=to.min(last - 1)]
                        .iter_mut()
                        .for_each(|n| n[slot] = true);
                }
            }
        }
        let i32t = self.int(32);
        let mut before: Option<(V, Vec<V>)> = None;
        for (k, &meet) in meets.iter().enumerate() {
            let which = self.phi(meet, i32t);
            let mut incoming: Vec<(V, usize)> =
                before.iter().map(|b| (b.0, meets[k - 1])).collect();
            for w in &ways[k] {
                let to: Vec<Option<V>> =
                    w.arms.iter().map(|a| Some(self.i32(a.0 as u32))).collect();
                incoming.push((self.either(w, &to, i32t), w.from));
            }
            self.set_phi(which, incoming);
            let mut held: Vec<V> = slots.iter().map(|&ty| self.undef(ty)).collect();
            for slot in (0..slots.len()).filter(|&s| needed[k][s]) {
                let value = self.phi(meet, slots[slot]);
                let mut incoming: Vec<(V, usize)> =
                    before.iter().map(|b| (b.1[slot], meets[k - 1])).collect();
                for w in &ways[k] {
                    let place = |to: usize| {
                        carried[to]
                            .iter()
                            .position(|how| *how == Carried::Slot(slot))
                    };
                    let values: Vec<Option<V>> =
                        w.arms.iter().map(|a| place(a.0).map(|q| a.1[q])).collect();
                    incoming.push((self.either(w, &values, slots[slot]), w.from));
                }
                self.set_phi(value, incoming);
                held[slot] = value;
            }
            let number = self.i32(k as u32);
            let here = self.cmp(meet, pred::EQ, which, number);
            self.blocks[meet].term = Some(Term::CondBr(
                here,
                targets[k],
                meets.get(k + 1).copied().unwrap_or(region.end),
            ));
            self.arrive(targets[k], meet, &carried[k], &held);
            if k + 1 == last {
                self.arrive(region.end, meet, &carried[last], &held);
            }
            before = Some((which, held));
        }
    }

    /// What `way` brings of `values`, one a side: the choice where both leave.
    fn either(&mut self, way: &Way, values: &[Option<V>], ty: Ty) -> V {
        let nothing = self.undef(ty);
        let mut made = values.iter().copied().flatten().filter(|&v| v != nothing);
        match (way.on, made.next(), made.next()) {
            (Some(on), Some(t), Some(f)) if t != f => self.select(way.from, on, t, f),
            (_, one, _) => one.unwrap_or(nothing),
        }
    }

    /// Turns every way out of a part of `region` to the block of `meets` behind
    /// it, and gives them by part.
    fn ways_out(&mut self, region: &Region, targets: &[usize], meets: &[usize]) -> Vec<Vec<Way>> {
        let mut ways = Vec::with_capacity(meets.len());
        for (part, &meet) in region.parts.iter().zip(meets) {
            let mut out: Vec<Way> = Vec::new();
            for &b in part {
                let mut arms = Vec::new();
                for &t in successors(self.blocks[b].term)
                    .iter()
                    .filter(|&&t| region.number[t] > region.number[b])
                {
                    if let Some(to) = targets.iter().position(|&x| x == t) {
                        arms.push((
                            to,
                            self.blocks[t]
                                .phis
                                .iter()
                                .map(|&p| self.arriving(p, b))
                                .collect(),
                        ));
                    }
                }
                let on = match self.blocks[b].term {
                    Some(Term::CondBr(c, ..)) if arms.len() == 2 => Some(c),
                    _ => None,
                };
                match arms.first() {
                    None => continue,
                    Some(_) if on.is_some() => self.blocks[b].term = Some(Term::Br(meet)),
                    Some(&(to, _)) => self.turn(b, targets[to], meet),
                }
                out.push(Way { from: b, on, arms });
            }
            ways.push(out);
        }
        ways
    }

    /// What the join of values `phi` takes from block `from`.
    fn arriving(&self, phi: u32, from: usize) -> V {
        match &self.insts[phi as usize].op {
            Op::Phi(incoming) => incoming.iter().find(|x| x.1 == from).map(|x| x.0),
            _ => None,
        }
        .expect("a value for every way into a join")
    }

    /// How each value of each target gets there, and the types of the places the chain holds.
    fn carried(
        &self,
        region: &Region,
        targets: &[usize],
        ways: &[Vec<Way>],
    ) -> (Vec<Vec<Carried>>, Vec<Ty>) {
        let within: FxHashSet<u32> = region
            .parts
            .iter()
            .flatten()
            .skip(1)
            .flat_map(|&b| {
                self.blocks[b]
                    .phis
                    .iter()
                    .chain(&self.blocks[b].body)
                    .copied()
            })
            .collect();
        let mut slots: Vec<Ty> = Vec::new();
        let mut carried = Vec::with_capacity(targets.len());
        for (to, &t) in targets.iter().enumerate() {
            let mut taken = vec![false; slots.len()];
            let mut held = Vec::with_capacity(self.blocks[t].phis.len());
            for (q, &phi) in self.blocks[t].phis.iter().enumerate() {
                let arms = ways.iter().flatten().flat_map(|w| &w.arms);
                let mut values = arms.filter(|a| a.0 == to).map(|a| a.1[q]);
                let first = values
                    .next()
                    .filter(|v| !matches!(v, V::Inst(i) if within.contains(i)));
                if let Some(v) = first.filter(|&v| values.all(|x| x == v)) {
                    held.push(Carried::Known(v));
                    continue;
                }
                let ty = self.insts[phi as usize].ty;
                let slot = (0..slots.len())
                    .find(|&s| slots[s] == ty && !taken[s])
                    .unwrap_or_else(|| {
                        slots.push(ty);
                        taken.push(false);
                        slots.len() - 1
                    });
                taken[slot] = true;
                held.push(Carried::Slot(slot));
            }
            carried.push(held);
        }
        (carried, slots)
    }

    /// The joins of values of block `at` take from `meet` what the chain `held`.
    fn arrive(&mut self, at: usize, meet: usize, carried: &[Carried], held: &[V]) {
        for (k, how) in carried.iter().enumerate() {
            let phi = self.blocks[at].phis[k] as usize;
            let value = match *how {
                Carried::Known(v) => v,
                Carried::Slot(slot) => held[slot],
            };
            if let Op::Phi(incoming) = &mut self.insts[phi].op {
                incoming.push((value, meet));
            }
        }
    }

    /// Each reached block's immediate post-dominator without the edges `cut`
    /// ([`Self::blocks`]' length: the end of the program).
    fn post_dominators_without(&self, tree: &Tree, cut: &FxHashSet<(usize, usize)>) -> Vec<usize> {
        let exit = self.blocks.len();
        let (mut reverse, mut forward) = (vec![Vec::new(); exit + 1], vec![Vec::new(); exit + 1]);
        for &b in &tree.order {
            for &s in successors(self.blocks[b].term)
                .iter()
                .filter(|&&s| !cut.contains(&(b, s)))
            {
                reverse[s].push(b);
                forward[b].push(s);
            }
            if forward[b].is_empty() {
                reverse[exit].push(b);
                forward[b].push(exit);
            }
        }
        let mut seen = vec![false; exit + 1];
        let mut order = reverse_postorder(&reverse, exit, &mut seen);
        // (a loop nothing leaves without those edges ends where it is)
        let stuck: Vec<usize> = tree.order.iter().copied().filter(|&b| !seen[b]).collect();
        if !stuck.is_empty() {
            for b in stuck {
                reverse[exit].push(b);
                forward[b].push(exit);
            }
            seen.fill(false);
            order = reverse_postorder(&reverse, exit, &mut seen);
        }
        immediate_dominators(&order, &forward)
    }
}

/// The loops of the reached blocks, the smallest first: the header, and per
/// block whether it is in the loop.
fn loops_of(m: &Module, tree: &Tree) -> Vec<(usize, Vec<bool>)> {
    let mut latches_by_header: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
    for &b in &tree.order {
        for &s in successors(m.blocks[b].term).iter() {
            if Module::dominates(&tree.idom, s, b) {
                latches_by_header.entry(s).or_default().push(b);
            }
        }
    }
    let n_blocks = m.blocks.len();
    let mut loops: Vec<(usize, Vec<bool>, usize)> = Vec::with_capacity(latches_by_header.len());
    for (header, latches) in latches_by_header {
        if header == 0 {
            continue;
        }
        let mut in_loop = vec![false; n_blocks];
        in_loop[header] = true;
        let mut work = Vec::new();
        for latch in latches {
            if !in_loop[latch] {
                in_loop[latch] = true;
                work.push(latch);
            }
        }
        while let Some(b) = work.pop() {
            for &p in &tree.preds[b] {
                if !in_loop[p] {
                    in_loop[p] = true;
                    work.push(p);
                }
            }
        }
        let size = in_loop.iter().filter(|&&x| x).count();
        loops.push((header, in_loop, size));
    }
    loops.sort_by_key(|l| (l.2, l.0));
    loops.into_iter().map(|l| (l.0, l.1)).collect()
}

fn reverse_postorder(succs: &[Vec<usize>], start: usize, seen: &mut [bool]) -> Vec<usize> {
    let mut order = Vec::new();
    let mut stack = vec![(start, 0usize)];
    seen[start] = true;
    while let Some((b, i)) = stack.last_mut() {
        if *i < succs[*b].len() {
            let next = succs[*b][*i];
            *i += 1;
            if !seen[next] {
                seen[next] = true;
                stack.push((next, 0));
            }
        } else {
            order.push(*b);
            stack.pop();
        }
    }
    order.reverse();
    order
}

fn immediate_dominators(order: &[usize], preds: &[Vec<usize>]) -> Vec<usize> {
    let n = preds.len();
    let mut rpo = vec![usize::MAX; n];
    for (pos, &b) in order.iter().enumerate() {
        rpo[b] = pos;
    }
    let mut idom = vec![usize::MAX; n];
    if let Some(&entry) = order.first() {
        idom[entry] = entry;
    }
    let intersect = |mut a: usize, mut b: usize, idom: &[usize]| {
        while a != b {
            while rpo[a] > rpo[b] {
                a = idom[a];
            }
            while rpo[b] > rpo[a] {
                b = idom[b];
            }
        }
        a
    };
    let mut changed = true;
    while changed {
        changed = false;
        for &b in order.iter().skip(1) {
            let mut new_idom = usize::MAX;
            for &p in &preds[b] {
                if idom[p] != usize::MAX {
                    new_idom = if new_idom == usize::MAX {
                        p
                    } else {
                        intersect(p, new_idom, &idom)
                    };
                }
            }
            if new_idom != usize::MAX && idom[b] != new_idom {
                idom[b] = new_idom;
                changed = true;
            }
        }
    }
    idom
}

#[cfg(test)]
mod tests {
    use super::super::super::Bin;
    use super::*;

    /// What `m` stores for `inputs`, in order, and how it ended. A value read
    /// before it is made, or a join without one for the way taken: a panic.
    fn run(m: &Module, inputs: &[u32]) -> Vec<(u32, u32)> {
        let mut values: Vec<Option<u32>> = vec![None; m.insts.len()];
        let mut stored = Vec::new();
        let read = |values: &[Option<u32>], v: V| match v {
            V::Inst(i) => values[i as usize].expect("a value made before it is read"),
            v => m.int_value(v).unwrap_or(0) as u32,
        };
        let (mut at, mut from) = (0usize, usize::MAX);
        for _ in 0..20_000 {
            let block = &m.blocks[at];
            let joined: Vec<(u32, u32)> = block
                .phis
                .iter()
                .map(|&p| {
                    let Op::Phi(incoming) = &m.insts[p as usize].op else {
                        panic!("a join")
                    };
                    let mut given = incoming.iter().filter(|x| x.1 == from);
                    let v = given.next().expect("a value for the way taken").0;
                    assert!(given.next().is_none(), "one for each way");
                    (p, read(&values, v))
                })
                .collect();
            for (p, v) in joined {
                values[p as usize] = Some(v);
            }
            for &i in &block.body {
                let get = |v: V| read(&values, v);
                let v = match &m.insts[i as usize].op {
                    Op::Bin(Bin::Add, a, b, _) => get(*a).wrapping_add(get(*b)),
                    Op::Bin(Bin::Mul, a, b, _) => get(*a).wrapping_mul(get(*b)),
                    Op::Bin(Bin::Xor, a, b, _) => get(*a) ^ get(*b),
                    Op::Bin(Bin::And, a, b, _) => get(*a) & get(*b),
                    Op::Bin(Bin::Or, a, b, _) => get(*a) | get(*b),
                    Op::Cmp(pred::EQ, a, b) => u32::from(get(*a) == get(*b)),
                    Op::Cmp(pred::IULT, a, b) => u32::from(get(*a) < get(*b)),
                    Op::Select(c, t, f) => {
                        if get(*c) != 0 {
                            get(*t)
                        } else {
                            get(*f)
                        }
                    }
                    Op::Call(f, args) => {
                        let (a, b) = (get(args[0]), get(args[1]));
                        match m.funcs[*f as usize].name.as_str() {
                            "dx.op.loadInput.i32" => inputs[(a ^ b) as usize % inputs.len()],
                            "dx.op.waveReadLaneFirst.i32" => {
                                inputs[(a ^ b) as usize % inputs.len()].rotate_left(7)
                            }
                            "dx.op.bufferLoad.i32" => inputs[(a ^ b) as usize % inputs.len()] & 3,
                            _ => {
                                stored.push((a, b));
                                0
                            }
                        }
                    }
                    _ => panic!("an instruction the tests do not make"),
                };
                values[i as usize] = Some(v);
            }
            from = at;
            at = match block.term.expect("an end") {
                Term::Ret => return stored,
                Term::Br(t) => t,
                Term::CondBr(c, t, f) => {
                    if read(&values, c) != 0 {
                        t
                    } else {
                        f
                    }
                }
            };
        }
        stored.push((u32::MAX, u32::MAX));
        stored
    }

    struct Kit {
        m: Module,
        b: usize,
        reads: V,
        writes: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let (i32t, void) = (m.int(32), m.void());
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit {
            m,
            b,
            reads,
            writes,
        }
    }

    /// A random program: a tangle of branches that go forward to any block, loops
    /// among them, with ways out of each.
    struct Tangle {
        k: Kit,
        rng: u64,
        input: V,
        table: V,
        ways_out: bool,
        turns: Vec<Turn>,
    }

    struct Turn {
        head: usize,
        exit: usize,
        count: V,
        times: V,
        out: Vec<(usize, Vec<V>)>,
        back: Vec<(usize, Vec<V>, V)>,
    }

    impl Tangle {
        fn next(&mut self, below: u64) -> u64 {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            self.rng % below
        }

        fn work(&mut self, b: usize, regs: &mut [V]) {
            for _ in 0..self.next(3) {
                let (x, y) = (regs[self.next(4) as usize], regs[self.next(4) as usize]);
                let op = [Bin::Add, Bin::Xor, Bin::Mul][self.next(3) as usize];
                let to = self.next(4) as usize;
                regs[to] = self.k.m.bin(b, op, x, y);
            }
            if self.next(3) == 0 {
                let (at, v) = (self.k.m.i32(b as u32), regs[self.next(4) as usize]);
                let writes = self.k.writes;
                self.k.m.call(b, writes, vec![at, v]);
            }
        }

        fn choice(&mut self, b: usize, regs: &[V], same: bool) -> V {
            let (row, bit) = (self.next(6) as u32, 1 << self.next(4));
            let [zero, row, bit] = [0, row, bit].map(|v| self.k.m.i32(v));
            let x = if same {
                let table = self.table;
                self.k.m.call(b, table, vec![zero, row])
            } else {
                regs[self.next(4) as usize]
            };
            let x = self.k.m.bin(b, Bin::And, x, bit);
            self.k.m.cmp(b, pred::EQ, x, zero)
        }

        fn web(
            &mut self,
            from: usize,
            regs: Vec<V>,
            blocks: usize,
            alike: u64,
            depth: u32,
        ) -> (usize, Vec<V>) {
            let all: Vec<usize> = (0..blocks).map(|_| self.k.m.new_block()).collect();
            let i32t = self.k.m.int(32);
            let phis: Vec<Vec<V>> = all
                .iter()
                .map(|&b| (0..4).map(|_| self.k.m.phi(b, i32t)).collect())
                .collect();
            let mut into: Vec<Vec<(usize, Vec<V>)>> = vec![Vec::new(); blocks];
            self.k.m.terminate(from, Term::Br(all[0]));
            into[0].push((from, regs));
            for n in 0..blocks {
                let mut regs: Vec<V> = phis[n].clone();
                let mut at = all[n];
                if into[n].is_empty() {
                    self.k.m.terminate(at, Term::Br(all[blocks - 1]));
                    continue;
                }
                if self.next(3) != 0 {
                    self.work(at, &mut regs);
                }
                if n + 1 == blocks {
                    self.join(&phis, &into);
                    return (at, regs);
                }
                if depth > 0 && self.next(6) == 0 {
                    (at, regs) = self.around(at, regs, alike, depth - 1);
                }
                let near = |s: &mut Self| n + 1 + s.next((blocks - n - 1).min(6) as u64) as usize;
                let far = blocks - 1 - self.next((blocks - n - 1).min(3) as u64) as usize;
                let (t, f) = (near(self), if self.next(2) == 0 { far } else { near(self) });
                if self.ways_out && self.next(6) == 0 {
                    let same = self.next(alike) != 0;
                    let c = self.choice(at, &regs, same);
                    let out = self.way_out(at, &regs);
                    self.k.m.terminate(at, Term::CondBr(c, out, all[t]));
                } else if t == f {
                    self.k.m.terminate(at, Term::Br(all[t]));
                } else {
                    let same = self.next(alike) != 0;
                    let c = self.choice(at, &regs, same);
                    self.k.m.terminate(at, Term::CondBr(c, all[t], all[f]));
                    into[f].push((at, regs.clone()));
                }
                into[t].push((at, regs));
            }
            unreachable!()
        }

        fn way_out(&mut self, at: usize, regs: &[V]) -> usize {
            let kind = self.next(3);
            let out = if kind == 0 { None } else { self.turns.pop() };
            let Some(mut turn) = out else {
                let out = self.k.m.new_block();
                let writes = self.k.writes;
                for (r, &v) in regs.iter().enumerate() {
                    let place = self.k.m.i32(2000 + r as u32);
                    self.k.m.call(out, writes, vec![place, v]);
                }
                self.k.m.terminate(out, Term::Ret);
                return out;
            };
            let to = if kind == 1 {
                turn.out.push((at, regs.to_vec()));
                turn.exit
            } else {
                let again = self.k.m.new_block();
                let count = self.count_on(again, &turn);
                turn.out.push((again, regs.to_vec()));
                turn.back.push((again, regs.to_vec(), count));
                again
            };
            self.turns.push(turn);
            to
        }

        fn count_on(&mut self, latch: usize, turn: &Turn) -> V {
            let one = self.k.m.i32(1);
            let count = self.k.m.bin(latch, Bin::Add, turn.count, one);
            let again = self.k.m.cmp(latch, pred::IULT, count, turn.times);
            self.k
                .m
                .terminate(latch, Term::CondBr(again, turn.head, turn.exit));
            count
        }

        fn join(&mut self, phis: &[Vec<V>], into: &[Vec<(usize, Vec<V>)>]) {
            for (phis, into) in phis.iter().zip(into) {
                for (r, &p) in phis.iter().enumerate() {
                    self.k
                        .m
                        .set_phi(p, into.iter().map(|(b, regs)| (regs[r], *b)).collect());
                }
            }
        }

        fn around(&mut self, from: usize, regs: Vec<V>, alike: u64, depth: u32) -> (usize, Vec<V>) {
            let (head, exit) = (self.k.m.new_block(), self.k.m.new_block());
            let i32t = self.k.m.int(32);
            self.k.m.terminate(from, Term::Br(head));
            let joins: Vec<V> = (0..5).map(|_| self.k.m.phi(head, i32t)).collect();
            let blocks = 3 + self.next(8) as usize;
            let times = 1 + self.next(3) as u32;
            let [zero, times] = [0, times].map(|v| self.k.m.i32(v));
            self.turns.push(Turn {
                head,
                exit,
                count: joins[4],
                times,
                out: Vec::new(),
                back: Vec::new(),
            });
            let (latch, end) = self.web(head, joins[..4].to_vec(), blocks, alike, depth);
            let mut turn = self.turns.pop().expect("this loop");
            let count = self.count_on(latch, &turn);
            turn.out.push((latch, end.clone()));
            turn.back.push((latch, end, count));
            for (r, &p) in joins[..4].iter().enumerate() {
                let round = turn.back.iter().map(|(b, regs, _)| (regs[r], *b));
                self.k
                    .m
                    .set_phi(p, std::iter::once((regs[r], from)).chain(round).collect());
            }
            let round = turn.back.iter().map(|x| (x.2, x.0));
            self.k.m.set_phi(
                joins[4],
                std::iter::once((zero, from)).chain(round).collect(),
            );
            let kept: Vec<V> = (0..4).map(|_| self.k.m.phi(exit, i32t)).collect();
            self.join(std::slice::from_ref(&kept), &[turn.out]);
            (exit, kept)
        }
    }

    fn tangled(seed: u64, blocks: usize, alike: u64, ways_out: bool) -> Module {
        let mut k = kit();
        let i32t = k.m.int(32);
        let fty = k.m.func_ty(i32t, vec![i32t, i32t]);
        let input =
            k.m.function("dx.op.loadInput.i32", fty, Some(Attr::ReadNone), false);
        let table = k.m.function(
            "dx.op.waveReadLaneFirst.i32",
            fty,
            Some(Attr::NoUnwind),
            false,
        );
        let first = k.b;
        let rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut t = Tangle {
            k,
            rng,
            input,
            table,
            ways_out,
            turns: Vec::new(),
        };
        let zero = t.k.m.i32(0);
        let regs: Vec<V> = (0..4)
            .map(|r| {
                let r = t.k.m.i32(r);
                t.k.m.call(first, t.input, vec![zero, r])
            })
            .collect();
        let (last, regs) = t.web(first, regs, blocks, alike, 2);
        for (r, v) in regs.into_iter().enumerate() {
            let at = t.k.m.i32(1000 + r as u32);
            t.k.m.call(last, t.k.writes, vec![at, v]);
        }
        t.k.m.terminate(last, Term::Ret);
        t.k.m
    }

    fn inputs_of(seed: u64) -> Vec<Vec<u32>> {
        let of = |n: u32| {
            (0..7u32)
                .map(|i| {
                    (seed as u32 ^ n)
                        .wrapping_mul(0x9E37_79B9)
                        .rotate_left(i * 5)
                })
                .collect()
        };
        (0..4).map(of).collect()
    }

    #[test]
    fn nested_joins_leave_what_tangled_programs_store() {
        let mut nested = 0;
        for seed in 1..=1200u64 {
            let blocks = 4 + (seed % 40) as usize;
            let inputs = inputs_of(seed);
            let mut m = tangled(seed, blocks, 1 + seed % 9, seed % 3 == 0);
            let expected: Vec<_> = inputs.iter().map(|i| run(&m, i)).collect();
            nested += m.nest_joins(2);
            let left = m.shape_of_joins().map(|shape| m.widest_side_join(&shape));
            assert_eq!(left, Some(0), "seed {seed}: a join from the side");
            for (i, want) in inputs.iter().zip(&expected) {
                assert_eq!(&run(&m, i), want, "seed {seed}");
            }
            assert_eq!(m.nest_joins(2), 0, "seed {seed}: a second time");
            m.single_latches(true);
            for (i, want) in inputs.iter().zip(&expected) {
                assert_eq!(&run(&m, i), want, "seed {seed}, one latch a loop");
            }
            let _ = m.write();
        }
        assert!(nested > 800, "{nested} regions nested");
    }

    #[test]
    fn a_join_from_the_side_is_met_by_every_way_out_of_its_tree() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let fty = k.m.func_ty(i32t, vec![i32t, i32t]);
        let table = k.m.function(
            "dx.op.waveReadLaneFirst.i32",
            fty,
            Some(Attr::NoUnwind),
            false,
        );
        let first = k.b;
        let zero = k.m.i32(0);
        let [a, b, c, side, end] = std::array::from_fn(|_| k.m.new_block());
        let test = |k: &mut Kit, at: usize, row: u32| {
            let row = k.m.i32(row);
            let v = k.m.call(at, table, vec![zero, row]);
            k.m.cmp(at, pred::EQ, v, zero)
        };
        let on = test(&mut k, first, 1);
        k.m.terminate(first, Term::CondBr(on, a, b));
        let on = test(&mut k, a, 2);
        k.m.terminate(a, Term::CondBr(on, side, c));
        let on = test(&mut k, b, 3);
        k.m.terminate(b, Term::CondBr(on, side, end));
        k.m.terminate(c, Term::Br(end));
        let from = k.m.phi(side, i32t);
        let (one, two, five) = (k.m.i32(1), k.m.i32(2), k.m.i32(5));
        k.m.set_phi(from, vec![(one, a), (two, b)]);
        let more = k.m.bin(side, Bin::Add, from, five);
        k.m.terminate(side, Term::Br(end));
        let out = k.m.phi(end, i32t);
        k.m.set_phi(out, vec![(more, side), (one, c), (five, b)]);
        k.m.call(end, k.writes, vec![zero, out]);
        k.m.terminate(end, Term::Ret);
        let mut m = k.m;
        let inputs = inputs_of(3);
        let expected: Vec<_> = inputs.iter().map(|i| run(&m, i)).collect();

        assert_eq!(m.nest_joins(3), 0, "two ways are not wide");
        assert_eq!(m.nest_joins(2), 1);
        assert!(
            inputs
                .iter()
                .zip(&expected)
                .all(|(i, want)| &run(&m, i) == want)
        );
        let shape = m.shape_of_joins().unwrap();
        assert_eq!(m.widest_side_join(&shape), 0);
        let meet = shape.tree.idom[side];
        assert!(successors(m.blocks[meet].term).contains(&end));
        assert_eq!(
            shape.tree.preds[meet].len(),
            3,
            "a branch whose two arms leave comes as one way"
        );
        assert!(
            m.blocks[b]
                .body
                .iter()
                .any(|&i| matches!(m.insts[i as usize].op, Op::Select(..)))
        );
    }

    #[test]
    fn a_way_out_of_the_program_does_not_hide_the_end_of_a_nest() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let fty = k.m.func_ty(i32t, vec![i32t, i32t]);
        let input =
            k.m.function("dx.op.loadInput.i32", fty, Some(Attr::ReadNone), false);
        let table = k.m.function(
            "dx.op.waveReadLaneFirst.i32",
            fty,
            Some(Attr::NoUnwind),
            false,
        );
        let first = k.b;
        let zero = k.m.i32(0);
        let [a, b, side, end, out] = std::array::from_fn(|_| k.m.new_block());
        let lane = k.m.call(first, input, vec![zero, zero]);
        let [on, on_a, on_b] = [1, 2, 3].map(|row| {
            let row = k.m.i32(row);
            let v = k.m.call(first, table, vec![zero, row]);
            k.m.cmp(first, pred::EQ, v, zero)
        });
        k.m.terminate(first, Term::CondBr(on, a, b));
        k.m.terminate(a, Term::CondBr(on_a, side, end));
        k.m.terminate(b, Term::CondBr(on_b, side, end));
        let gone = k.m.cmp(side, pred::EQ, lane, zero);
        k.m.terminate(side, Term::CondBr(gone, out, end));
        k.m.terminate(out, Term::Ret);
        k.m.call(end, k.writes, vec![zero, lane]);
        k.m.terminate(end, Term::Ret);
        let mut m = k.m;
        let inputs = inputs_of(5);
        let expected: Vec<_> = inputs.iter().map(|i| run(&m, i)).collect();
        assert_eq!(m.nest_joins(2), 1);
        assert!(
            inputs
                .iter()
                .zip(&expected)
                .all(|(i, want)| &run(&m, i) == want)
        );
        assert_eq!(m.widest_side_join(&m.shape_of_joins().unwrap()), 0);
    }

    #[test]
    fn a_join_with_nothing_in_it_is_passed() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let first = k.b;
        let [a, b, plain, other, end] = std::array::from_fn(|_| k.m.new_block());
        let [zero, one, two] = [0, 1, 2].map(|v| k.m.i32(v));
        let v = k.m.call(first, k.reads, vec![zero, one]);
        let on = k.m.cmp(first, pred::EQ, v, zero);
        k.m.terminate(first, Term::CondBr(on, a, b));
        let on = k.m.cmp(a, pred::EQ, v, one);
        k.m.terminate(a, Term::CondBr(on, plain, end));
        let on = k.m.cmp(b, pred::EQ, v, two);
        k.m.terminate(b, Term::CondBr(on, plain, other));
        k.m.terminate(plain, Term::Br(end));
        k.m.terminate(other, Term::Br(end));
        let out = k.m.phi(end, i32t);
        k.m.set_phi(out, vec![(one, plain), (two, a), (zero, other)]);
        k.m.call(end, k.writes, vec![zero, out]);
        k.m.terminate(end, Term::Ret);
        let mut m = k.m;
        let inputs = inputs_of(9);
        let expected: Vec<_> = inputs.iter().map(|i| run(&m, i)).collect();
        assert_eq!(
            m.pass_plain_joins(),
            1,
            "the way that has the end beside it keeps the block"
        );
        assert!(
            inputs
                .iter()
                .zip(&expected)
                .all(|(i, want)| &run(&m, i) == want)
        );
        assert_eq!(m.widest_side_join(&m.shape_of_joins().unwrap()), 0);
    }

    #[test]
    fn victoryx_amd_nests_switch_parsing_scope_and_cache_key() {
        assert!(
            crate::SWITCHES.contains(&"REVIVE_AMD_NESTS"),
            "REVIVE_AMD_NESTS must be in SWITCHES so cache keys stay isolated"
        );
        for v in [
            None,
            Some(""),
            Some("  "),
            Some("auto"),
            Some("AUTO"),
            Some("unknown"),
        ] {
            assert_eq!(parse_amd_nests(v), AmdNestsMode::Auto);
        }
        for v in ["0", "off", "OFF", "false", "no", " NO "] {
            assert_eq!(parse_amd_nests(Some(v)), AmdNestsMode::Off);
        }
        for v in ["1", "on", "ON", "true", "yes", " YES "] {
            assert_eq!(parse_amd_nests(Some(v)), AmdNestsMode::Known);
        }
        assert_eq!(parse_amd_nests(Some("here")), AmdNestsMode::Here);
        assert_eq!(parse_amd_nests(Some(" HERE ")), AmdNestsMode::Here);
        assert_eq!(parse_amd_nests(Some("all")), AmdNestsMode::All);
        assert_eq!(parse_amd_nests(Some(" ALL ")), AmdNestsMode::All);

        let other = 0x1234_5678_9abc_def0u64;
        // Non-compute stages are never nested under any mode.
        for mode in [
            AmdNestsMode::Off,
            AmdNestsMode::Auto,
            AmdNestsMode::Known,
            AmdNestsMode::Here,
            AmdNestsMode::All,
        ] {
            assert!(!amd_nests_for(mode, false, true, false, ACTIVATE_RAYS));
            assert!(!amd_nests_for(mode, false, true, false, other));
        }
        // Auto: only ACTIVATE_RAYS on native Windows AMD.
        assert!(amd_nests_for(
            AmdNestsMode::Auto,
            true,
            true,
            false,
            ACTIVATE_RAYS
        ));
        assert!(!amd_nests_for(
            AmdNestsMode::Auto,
            true,
            true,
            true,
            ACTIVATE_RAYS
        ));
        assert!(!amd_nests_for(
            AmdNestsMode::Auto,
            true,
            false,
            false,
            ACTIVATE_RAYS
        ));
        assert!(!amd_nests_for(AmdNestsMode::Auto, true, true, false, other));
        // Known (`1`): only ACTIVATE_RAYS on AMD.
        assert!(amd_nests_for(
            AmdNestsMode::Known,
            true,
            true,
            false,
            ACTIVATE_RAYS
        ));
        assert!(!amd_nests_for(
            AmdNestsMode::Known,
            true,
            false,
            false,
            ACTIVATE_RAYS
        ));
        assert!(!amd_nests_for(
            AmdNestsMode::Known,
            true,
            true,
            false,
            other
        ));
        // Here: ACTIVATE_RAYS on any host.
        assert!(amd_nests_for(
            AmdNestsMode::Here,
            true,
            false,
            false,
            ACTIVATE_RAYS
        ));
        assert!(amd_nests_for(
            AmdNestsMode::Here,
            true,
            true,
            true,
            ACTIVATE_RAYS
        ));
        assert!(!amd_nests_for(AmdNestsMode::Here, true, true, false, other));
        // All: any compute shader on native Windows AMD only.
        assert!(amd_nests_for(AmdNestsMode::All, true, true, false, other));
        assert!(!amd_nests_for(AmdNestsMode::All, true, true, true, other));
        assert!(!amd_nests_for(AmdNestsMode::All, true, false, false, other));
        // Off: never.
        assert!(!amd_nests_for(
            AmdNestsMode::Off,
            true,
            true,
            false,
            ACTIVATE_RAYS
        ));
    }

    fn build_side_join_with_call(func_name: &str, attr: Attr, opcode: u32) -> Module {
        let mut k = kit();
        let i32t = k.m.int(32);
        let fty = k.m.func_ty(i32t, vec![i32t, i32t]);
        let hazard = k.m.function(func_name, fty, Some(attr), false);
        let first = k.b;
        let [a, b, side, end] = std::array::from_fn(|_| k.m.new_block());
        let [zero, one, two] = [0, 1, 2].map(|v| k.m.i32(v));
        let v = k.m.call(first, k.reads, vec![zero, one]);
        let c0 = k.m.cmp(first, pred::EQ, v, zero);
        k.m.terminate(first, Term::CondBr(c0, a, b));
        let c1 = k.m.cmp(a, pred::EQ, v, one);
        k.m.terminate(a, Term::CondBr(c1, side, end));
        let op_v = k.m.i32(opcode);
        let hv = k.m.call(b, hazard, vec![op_v, v]);
        let c2 = k.m.cmp(b, pred::EQ, hv, two);
        k.m.terminate(b, Term::CondBr(c2, side, end));
        let p = k.m.phi(side, i32t);
        k.m.set_phi(p, vec![(one, a), (two, b)]);
        k.m.terminate(side, Term::Br(end));
        let out = k.m.phi(end, i32t);
        k.m.set_phi(out, vec![(p, side), (one, a), (two, b)]);
        k.m.call(end, k.writes, vec![zero, out]);
        k.m.terminate(end, Term::Ret);
        k.m
    }

    #[test]
    fn safety_guards_reject_pixel_stage_barriers_derivatives_quads_and_all_mode_wave_ops() {
        // Pure control baseline nests cleanly.
        let mut baseline = build_side_join_with_call("dx.op.bufferLoad.i32", Attr::ReadOnly, 68);
        assert_eq!(baseline.nest_joins_checked(2, true), 1);

        // Pixel-stage modules never run nest_joins.
        let mut pixel = build_side_join_with_call("dx.op.bufferLoad.i32", Attr::ReadOnly, 68);
        pixel.pixel_stage = true;
        let blocks_before = pixel.blocks.len();
        assert_eq!(pixel.nest_joins_checked(2, false), 0);
        assert_eq!(pixel.blocks.len(), blocks_before);

        // Barrier, derivative, implicit-LOD sample, quad op, helper-lane query, and discard
        // are unconditionally rejected inside candidate regions.
        for (name, attr, op) in [
            ("dx.op.barrier", Attr::NoDuplicate, 80),
            ("dx.op.unary.f32", Attr::ReadNone, 85),
            ("dx.op.sample.f32", Attr::ReadOnly, 60),
            ("dx.op.quadReadLaneAt.i32", Attr::NoUnwind, 122),
            ("dx.op.isHelperLane", Attr::ReadOnly, 221),
            ("dx.op.discard", Attr::NoUnwind, 82),
        ] {
            let mut m = build_side_join_with_call(name, attr, op);
            assert_eq!(
                m.nest_joins_checked(2, false),
                0,
                "hazard {name} (opcode {op}) must prevent region nesting"
            );
        }

        // Under `forbid_wave_ops = true` (REVIVE_AMD_NESTS=all on unverified shaders),
        // active-mask wave ops prevent nesting, while lane-index queries remain safe.
        let mut wave_op = build_side_join_with_call("dx.op.waveActiveOp.i32", Attr::NoUnwind, 119);
        assert_eq!(wave_op.nest_joins_checked(2, true), 0);
        let mut lane_idx = build_side_join_with_call("dx.op.waveGetLaneIndex", Attr::ReadOnly, 111);
        assert_eq!(lane_idx.nest_joins_checked(2, true), 1);
    }

    #[cfg(windows)]
    #[test]
    fn nested_wide_side_join_shader_passes_dxil_validator() {
        use crate::emit::shader::Shader;
        use crate::emit::validator::Validator;

        let build = || {
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let i32t = s.t.i32;
            let zero = s.m.i32(0);
            let tid = s.op(s.entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero]);
            let side = s.m.new_block();
            let end = s.m.new_block();

            // Build a 18-way binary branch tree jumping to `side` or `end`
            // (`widest_side_join == 18 >= DEFAULT_NEST_WIDTH`).
            let mut cur = s.entry;
            let mut side_in = Vec::with_capacity(18);
            let mut end_in = Vec::with_capacity(19);
            for step in 0..18u32 {
                let arm = s.m.new_block();
                let next = if step + 1 < 18 { s.m.new_block() } else { end };
                let mask_bit = s.m.i32(1 << (step & 15));
                let bit = s.m.bin(cur, Bin::And, tid, mask_bit);
                let take_arm = s.m.cmp(cur, pred::EQ, bit, zero);
                s.m.terminate(cur, Term::CondBr(take_arm, arm, next));
                if next == end {
                    end_in.push((tid, cur));
                }

                let k = s.m.i32(step * 3 + 1);
                let val = s.m.bin(arm, Bin::Add, tid, k);
                let c2 = s.m.cmp(arm, pred::EQ, val, k);
                s.m.terminate(arm, Term::CondBr(c2, side, end));
                side_in.push((val, arm));
                end_in.push((k, arm));
                cur = next;
            }

            let side_phi = s.m.phi(side, i32t);
            s.m.set_phi(side_phi, side_in);
            let seven = s.m.i32(7);
            let side_out = s.m.bin(side, Bin::Mul, side_phi, seven);
            s.m.terminate(side, Term::Br(end));
            end_in.push((side_out, side));

            let end_phi = s.m.phi(end, i32t);
            s.m.set_phi(end_phi, end_in);
            let uav = s.root_uav_handle(0);
            let u = s.m.undef(i32t);
            let mask = s.m.i8(1);
            let align = s.m.i32(4);
            let void = s.t.void;
            s.op(
                end,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                void,
                140,
                &[uav, zero, u, end_phi, u, u, u, mask, align],
            );
            s.m.terminate(end, Term::Ret);
            s.finish()
        };

        let _hash_guard = crate::emit::by_hash::enter_hash(ACTIVATE_RAYS);
        let unnested = with_test_amd_nests_mode(AmdNestsMode::Off, build);
        let mut nested = with_test_amd_nests_mode(AmdNestsMode::Here, build);
        assert_ne!(
            unnested, nested,
            "REVIVE_AMD_NESTS=here must structure 18-way side join on ACTIVATE_RAYS"
        );
        if let Some(val_path) = Validator::default_path() {
            let mut val = Validator::load(Some(&val_path)).expect("load Validator");
            val.validate(&mut nested)
                .expect("nested-join structured DXIL must pass dxil.dll validation");
        }
    }
}
