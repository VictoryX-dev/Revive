//! [`Module::spill_loop_invariants_to_lds`] (`REVIVE_LDS_HOIST`; off unless asked for): the
//! values a loop computes again on every trip though they are one value for the whole
//! dispatch (a constant of a buffer the program cannot change, a view's slot from the host's
//! tables, and what is computed from those alone) are computed once, stored in thread-group
//! memory, and read from it where the loop read them.
//!
//! For the compute programs [`super::LICM`] is kept from (`OptProfile::NoHoistWide`: what it
//! moves out of a loop is live across the whole loop, in vector registers the program does
//! not have), whose group memory is idle. A value in group memory is live only from its read
//! to its use.
//!
//! Exact, as every pass here:
//! - A staged value is one value for every thread of the dispatch: it is made of constants,
//!   handles, the user data, reads of buffers the program cannot change
//!   ([`Module::fixed_read`], as [`super::FIXED`] takes them; a constant buffer of the
//!   title's memory only in a program that stores to no buffer, for a writable view may
//!   show that memory) and integer or exactly rounded float arithmetic on those alone. No
//!   phi, no thread's number, no texture, no wave operation, no undefined operand, nothing
//!   fast-FP may round another way.
//! - Every thread stores it before it reads it, and every store to a dword stores that one
//!   value: whichever thread's store a read meets, it reads the value.
//! - The originals stay where they are until nothing reads them ([`Module::drop_dead`]); what
//!   is computed at the fill is a copy.
//!
//! Where the copies run ([`LdsFill`]):
//! - [`LdsFill::Preheader`]: in the loop's preheader, and only what [`super::LICM`] would run
//!   there (a read through a view of the heap only from a block every trip runs, a read of a
//!   title's buffer only from a block the loop's entry runs), or what cannot fault wherever
//!   it runs (arithmetic, handles, the user data, the host's tables). The barrier after the
//!   stores waits for the group only where every thread reaches it once; elsewhere it is the
//!   memory barrier alone, which a thread may pass on its own (a wait some threads never
//!   reach is undefined).
//! - [`LdsFill::Entry`]: at the end of the entry block, which every thread runs once, behind
//!   one barrier that waits for the group, as `shaders/replace/7c1419b5888b6d38.compute.hlsl`
//!   does by hand. Every read of a staged value then runs whether its loop does or not.
//!
//! The DXIL: `@lds = external addrspace(3) global [N x i32]`, `store i32` and `load i32`
//! through `getelementptr` with constant indices, and `dx.op.barrier(80, 9)` (or `8`). A
//! barrier's mode must name memory (the validator's `InstrBarrierModeNoMemory`: mode 1, the
//! wait alone, is refused). A compute program's group memory is declared by the global alone:
//! no metadata, `PSV0` or `SFI0` field names it (`PSV0` holds a mesh program's only).

use super::super::{
    Attr, Bin, Cast, Const, FxHashMap, Inst, Module, Op, Term, Ty, TypeDef, V, for_each_operand,
    successors,
};
use super::{Effect, FixedFuncs, Tree, map_operands};
use crate::emit::shader::USER_DATA_SPACE;

/// The address space of thread-group shared memory.
const GROUP_SPACE: u32 = 3;
/// `dx.op.barrier`.
const BARRIER: u32 = 80;
/// A barrier's mode: wait for the group's threads.
const SYNC: u32 = 1;
/// A barrier's mode: the group memory written before it is what is read after it.
const GROUP_MEMORY: u32 = 8;
/// A loop with fewer values to stage is left alone.
pub(crate) const MIN_VALUES: usize = 24;
/// The most dwords staged (1 KiB of group memory).
pub(crate) const MAX_SLOTS: u32 = 256;
/// Without the pressure profile: the console vector registers a program must declare.
pub(crate) const MIN_NATIVE_VGPRS: u32 = 112;
/// A read of a staged value serves the uses within this many instructions after it in its
/// block; a later use reads again (a short life in a register each time).
const REUSE_WINDOW: usize = 24;

/// Where the staged values are computed and stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LdsFill {
    /// In each loop's preheader: nothing runs where [`super::LICM`] would not run it.
    Preheader,
    /// At the end of the entry block, behind a barrier that waits for the group.
    Entry,
}

/// What [`Module::spill_loop_invariants_to_lds`] stages.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LdsStage {
    pub fill: LdsFill,
    pub min_values: usize,
    pub max_slots: u32,
    pub min_native_vgprs: u32,
}

impl LdsStage {
    pub(crate) const fn new(fill: LdsFill) -> Self {
        LdsStage {
            fill,
            min_values: MIN_VALUES,
            max_slots: MAX_SLOTS,
            min_native_vgprs: MIN_NATIVE_VGPRS,
        }
    }
}

/// `REVIVE_LDS_HOIST` (off unless asked for): `1`, `on`, `true` or `preheader` stages at
/// each loop's preheader, `2` or `entry` at the end of the entry block.
pub(crate) fn lds_hoist() -> Option<LdsFill> {
    static MODE: std::sync::OnceLock<Option<LdsFill>> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| parse_lds_hoist(std::env::var("REVIVE_LDS_HOIST").ok().as_deref()))
}

/// [`lds_hoist`] of the variable's value (`None`: not set).
pub(crate) fn parse_lds_hoist(value: Option<&str>) -> Option<LdsFill> {
    let s = value?.trim();
    let is = |name: &str| s.eq_ignore_ascii_case(name);
    if s == "1" || is("on") || is("true") || is("preheader") {
        Some(LdsFill::Preheader)
    } else if s == "2" || is("entry") {
        Some(LdsFill::Entry)
    } else {
        None
    }
}

/// Where an instruction may run without a fault the program did not have.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Safe {
    /// Anywhere: no effect, and nothing it reads can be missing.
    Anywhere,
    /// Where every trip round the loop runs it (as [`super::LICM`] takes a constant-buffer
    /// read through a view of the heap).
    EveryTrip,
    /// Where the loop's entry runs it (as [`super::LICM`] takes a read of a title's buffer).
    OnEntry,
}

/// What a call is to the staging.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Callee {
    Other,
    /// `createHandleFromBinding`, `createHandleFromHeap`, `annotateHandle`.
    Handle,
    /// `cbufferLoadLegacy`.
    Constants,
    /// Integer `binary`, `unary` and `unaryBits`.
    PureInt,
    /// `rawBufferLoad`, `bufferLoad`.
    BufferLoad,
}

struct Classes {
    ff: FixedFuncs,
    /// No reached block stores to a buffer: every buffer read is of a buffer the program
    /// cannot change.
    every: bool,
    /// By function.
    kind: Vec<Callee>,
}

/// A natural loop.
struct Loop {
    header: usize,
    /// The one block outside the loop that branches to its header, where it does nothing
    /// else.
    pre: Option<usize>,
    blocks: Vec<bool>,
    size: usize,
    /// The blocks the loop's entry runs.
    guaranteed: Vec<bool>,
    /// The blocks every trip round the loop runs.
    every_trip: Vec<bool>,
}

/// The copies and stores of one fill.
struct Fill {
    block: usize,
    out: Vec<u32>,
    /// (dword, value, whether it is a float)
    stores: Vec<(u32, V, bool)>,
}

impl Module {
    /// Stages the dispatch-invariant values of the module's loops in thread-group memory
    /// (see the module's text). `None` and no change where the module is not one for it:
    /// no register pressure (`preserve_vgpr_pressure`, or `cfg.min_native_vgprs` console
    /// vector registers), group memory of its own, or no loop with `cfg.min_values` such
    /// values. Otherwise the new `[N x i32]` global and `N`, at most `cfg.max_slots`.
    ///
    /// For a compute program only: the caller declares the memory
    /// (`Shader::stage_loop_invariants`).
    pub(crate) fn spill_loop_invariants_to_lds(&mut self, cfg: LdsStage) -> Option<(V, u32)> {
        if self.blocks.len() < 2 || cfg.max_slots == 0 {
            return None;
        }
        let pressed = self.preserve_vgpr_pressure
            || self.native_vgprs.is_some_and(|v| v >= cfg.min_native_vgprs);
        if !pressed || self.globals.iter().any(|g| g.init.is_none()) {
            return None;
        }
        let tree = self.dominator_tree();
        let entry_fill = cfg.fill == LdsFill::Entry;
        if entry_fill && !tree.preds[0].is_empty() {
            return None;
        }
        let loops = self.stage_loops(&tree);
        if loops.is_empty() {
            return None;
        }
        let (n_blocks, n0) = (self.blocks.len(), self.insts.len());
        // Each block's loop: the largest it is in (with a preheader, where the fill is there).
        let mut home = vec![usize::MAX; n_blocks];
        for (l, lp) in loops.iter().enumerate() {
            if !entry_fill && lp.pre.is_none() {
                continue;
            }
            for b in 0..n_blocks {
                if lp.blocks[b] && home[b] == usize::MAX {
                    home[b] = l;
                }
            }
        }
        let mut def_block = vec![usize::MAX; n0];
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                def_block[i as usize] = b;
            }
        }
        let cx = self.stage_classes(&tree);

        // By instruction: one value for the whole dispatch; can be made again at its
        // block's fill; the buffer reads it is made of.
        let mut invariant = vec![false; n0];
        let mut movable = vec![false; n0];
        let mut weight = vec![0u32; n0];
        for &b in &tree.order {
            let l = home[b];
            for &i in &self.blocks[b].body {
                let Some(safe) = self.stage_class(i, &cx) else {
                    continue;
                };
                let (mut inv, mut mov) = (true, true);
                let mut w = u32::from(matches!(
                    &self.insts[i as usize].op,
                    Op::Call(f, _) if matches!(cx.kind[*f as usize], Callee::Constants | Callee::BufferLoad)
                ));
                for_each_operand(&self.insts[i as usize].op, |v| match v {
                    V::Const(_) => {}
                    V::Inst(j) => {
                        let j = j as usize;
                        let from = def_block[j];
                        if from == usize::MAX || !invariant[j] {
                            inv = false;
                            return;
                        }
                        w = w.saturating_add(weight[j]);
                        mov &= if entry_fill {
                            from == 0 || movable[j]
                        } else {
                            l != usize::MAX
                                && (!loops[l].blocks[from] || (movable[j] && home[from] == l))
                        };
                    }
                    _ => inv = false,
                });
                if !inv {
                    continue;
                }
                invariant[i as usize] = true;
                weight[i as usize] = w;
                let placed = if entry_fill {
                    true
                } else if l == usize::MAX {
                    false
                } else {
                    match safe {
                        Safe::Anywhere => true,
                        Safe::EveryTrip => loops[l].guaranteed[b] || loops[l].every_trip[b],
                        Safe::OnEntry => loops[l].guaranteed[b],
                    }
                };
                movable[i as usize] = mov && placed;
            }
        }

        // What stays where it is reads its operands there: a movable value such an
        // instruction reads is staged if it is a dword, and stays (reading staged values in
        // its turn) if it is not (a handle, a condition). Users before what they use.
        let mut read_in_place = vec![false; n0];
        for &b in &tree.order {
            for &p in &self.blocks[b].phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    if let V::Inst(j) = v {
                        read_in_place[j as usize] = true;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = self.blocks[b].term {
                read_in_place[c as usize] = true;
            }
        }
        let mut kept = vec![true; n0];
        let mut staged: Vec<u32> = Vec::new();
        for &b in tree.order.iter().rev() {
            let in_loop = home[b] != usize::MAX;
            for &i in self.blocks[b].body.iter().rev() {
                let iu = i as usize;
                if in_loop && movable[iu] {
                    let dword = weight[iu] > 0
                        && matches!(
                            self.types[self.insts[iu].ty.0 as usize],
                            TypeDef::Int(32) | TypeDef::Float
                        );
                    if dword {
                        kept[iu] = false;
                        if read_in_place[iu] {
                            staged.push(i);
                        }
                        continue;
                    }
                    if !read_in_place[iu] {
                        kept[iu] = false;
                        continue;
                    }
                }
                for_each_operand(&self.insts[iu].op, |v| {
                    if let V::Inst(j) = v {
                        read_in_place[j as usize] = true;
                    }
                });
            }
        }

        // The loops with enough to stage, the one with the most first; in a loop, the
        // values made of the most reads first (the dwords may run out).
        let mut groups: Vec<Vec<u32>> = vec![Vec::new(); loops.len()];
        for &i in &staged {
            groups[home[def_block[i as usize]]].push(i);
        }
        let mut order: Vec<usize> = (0..loops.len())
            .filter(|&l| groups[l].len() >= cfg.min_values.max(1))
            .collect();
        if order.is_empty() {
            return None;
        }
        order.sort_by_key(|&l| (std::cmp::Reverse(groups[l].len()), l));
        for &l in &order {
            groups[l].sort_by_key(|&i| (std::cmp::Reverse(weight[i as usize]), i));
        }
        let fills: Vec<(usize, Vec<usize>)> = if entry_fill {
            vec![(0, order)]
        } else {
            order
                .iter()
                .map(|&l| (loops[l].pre.expect("a home loop has one"), vec![l]))
                .collect()
        };

        // The copies, and a dword for each value copied (one for two values with one copy).
        let kinds = self.heap_index_kinds();
        let mut slot_of: FxHashMap<u32, (u32, bool)> = FxHashMap::default();
        let mut slots = 0u32;
        let mut made: Vec<Fill> = Vec::new();
        for (block, of_loops) in fills {
            let mut fill = Fill {
                block,
                out: Vec::new(),
                stores: Vec::new(),
            };
            let mut copies: FxHashMap<u32, V> = FxHashMap::default();
            let mut same: FxHashMap<String, V> = FxHashMap::default();
            let mut slot_at: FxHashMap<V, u32> = FxHashMap::default();
            for l in of_loops {
                for &i in &groups[l] {
                    // (what the fill's block can read as it is: made in the entry block,
                    // or outside the loop)
                    let there = |j: usize| {
                        if entry_fill {
                            def_block[j] == 0
                        } else {
                            !loops[l].blocks[def_block[j]]
                        }
                    };
                    let x =
                        self.stage_copy(i, &there, &mut copies, &mut same, &kinds, &mut fill.out);
                    let float = matches!(
                        self.types[self.insts[i as usize].ty.0 as usize],
                        TypeDef::Float
                    );
                    let slot = match slot_at.get(&x) {
                        Some(&s) => s,
                        None if slots == cfg.max_slots => continue,
                        None => {
                            slot_at.insert(x, slots);
                            fill.stores.push((slots, x, float));
                            slots += 1;
                            slots - 1
                        }
                    };
                    slot_of.insert(i, (slot, float));
                }
            }
            made.push(fill);
        }
        if slots == 0 {
            return None;
        }

        let i32t = self.int(32);
        let void = self.void();
        let arr = self.array(slots, i32t);
        let lds = self.global("lds", arr, GROUP_SPACE);
        let pty = self.ptr_in(i32t, GROUP_SPACE);
        let barrier = {
            let fty = self.func_ty(void, vec![i32t, i32t]);
            self.ptr(fty);
            let V::Func(f) = self.function("dx.op.barrier", fty, Some(Attr::NoDuplicate), false)
            else {
                unreachable!()
            };
            f
        };
        for Fill {
            block,
            mut out,
            stores,
        } in made
        {
            if stores.is_empty() {
                continue;
            }
            for (slot, x, float) in stores {
                let x = if float {
                    self.stage_emit(&mut out, i32t, Op::Cast(Cast::Bitcast, x))
                } else {
                    x
                };
                let (zero, k) = (self.i32(0), self.i32(slot));
                let p = self.stage_emit(&mut out, pty, Op::Gep(arr, lds, vec![zero, k]));
                self.stage_emit(&mut out, void, Op::Store(p, x));
            }
            let wait = entry_fill || self.stage_runs_once(&tree, block);
            let mode = if wait {
                SYNC | GROUP_MEMORY
            } else {
                GROUP_MEMORY
            };
            let (code, mode) = (self.i32(BARRIER), self.i32(mode));
            self.stage_emit(&mut out, void, Op::Call(barrier, vec![code, mode]));
            self.blocks[block].body.extend(out);
        }

        // The reads, where what stays read the values. (A value's own read each: two
        // values of one dword may index heap handles of two kinds, `heap_index_kinds`.)
        for &b in &tree.order {
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut new = Vec::with_capacity(body.len());
            let mut recent: FxHashMap<u32, (V, usize)> = FxHashMap::default();
            for u in body {
                if (u as usize) < n0 && kept[u as usize] {
                    let mut op = self.insts[u as usize].op.clone();
                    let mut changed = false;
                    map_operands(&mut op, |v| {
                        let V::Inst(s) = v else { return v };
                        let Some(&(slot, float)) = slot_of.get(&s) else {
                            return v;
                        };
                        changed = true;
                        if let Some(&(x, at)) = recent.get(&s)
                            && new.len() - at <= REUSE_WINDOW
                        {
                            return x;
                        }
                        let x = self.stage_read(&mut new, arr, lds, slot, float);
                        recent.insert(s, (x, new.len()));
                        x
                    });
                    if changed {
                        self.insts[u as usize].op = op;
                    }
                }
                new.push(u);
            }
            self.blocks[b].body = new;
        }
        // (a join reads on its edge: at the end of the block it comes from)
        let mut edge: FxHashMap<(usize, u32), V> = FxHashMap::default();
        for &b in &tree.order {
            for k in 0..self.blocks[b].phis.len() {
                let p = self.blocks[b].phis[k];
                let Op::Phi(mut incoming) = self.insts[p as usize].op.clone() else {
                    continue;
                };
                let mut changed = false;
                for (v, from) in incoming.iter_mut() {
                    let V::Inst(s) = *v else { continue };
                    let Some(&(slot, float)) = slot_of.get(&s) else {
                        continue;
                    };
                    *v = match edge.get(&(*from, s)) {
                        Some(&x) => x,
                        None => {
                            let mut tail = std::mem::take(&mut self.blocks[*from].body);
                            let x = self.stage_read(&mut tail, arr, lds, slot, float);
                            self.blocks[*from].body = tail;
                            edge.insert((*from, s), x);
                            x
                        }
                    };
                    changed = true;
                }
                if changed {
                    self.insts[p as usize].op = Op::Phi(incoming);
                }
            }
        }
        // (what nothing reads any more leaves its loop; a table it no longer reads may go,
        // and the globals after it move up)
        self.drop_dead();
        let lds = self.globals.iter().position(|g| g.init.is_none())?;
        Some((V::Global(lds as u32), slots))
    }

    /// The natural loops, the largest first.
    fn stage_loops(&self, tree: &Tree) -> Vec<Loop> {
        let n = self.blocks.len();
        let mut latches: Vec<Vec<usize>> = vec![Vec::new(); n];
        for &u in &tree.order {
            for &h in successors(self.blocks[u].term).iter() {
                if Module::dominates(&tree.idom, h, u) {
                    latches[h].push(u);
                }
            }
        }
        let mut loops = Vec::new();
        for &h in &tree.order {
            if latches[h].is_empty() {
                continue;
            }
            let mut blocks = vec![false; n];
            blocks[h] = true;
            let mut stack = Vec::new();
            for &u in &latches[h] {
                if !blocks[u] {
                    blocks[u] = true;
                    stack.push(u);
                }
            }
            while let Some(b) = stack.pop() {
                for &p in &tree.preds[b] {
                    if !blocks[p] {
                        blocks[p] = true;
                        stack.push(p);
                    }
                }
            }
            let outside: Vec<usize> = tree.preds[h]
                .iter()
                .copied()
                .filter(|&p| !blocks[p])
                .collect();
            let pre = match outside[..] {
                [p] if matches!(self.blocks[p].term, Some(Term::Br(t)) if t == h) => Some(p),
                _ => None,
            };
            let mut guaranteed = vec![false; n];
            let mut cur = h;
            loop {
                guaranteed[cur] = true;
                match self.blocks[cur].term {
                    Some(Term::Br(next)) if blocks[next] && !guaranteed[next] => cur = next,
                    _ => break,
                }
            }
            let every_trip = (0..n)
                .map(|b| {
                    blocks[b]
                        && latches[h]
                            .iter()
                            .all(|&u| Module::dominates(&tree.idom, b, u))
                })
                .collect();
            let size = blocks.iter().filter(|&&x| x).count();
            loops.push(Loop {
                header: h,
                pre,
                blocks,
                size,
                guaranteed,
                every_trip,
            });
        }
        loops.sort_by_key(|l| (std::cmp::Reverse(l.size), tree.number[l.header]));
        loops
    }

    fn stage_classes(&self, tree: &Tree) -> Classes {
        let effects = self.effects();
        let ff = self.fixed_funcs();
        let kind = self
            .funcs
            .iter()
            .enumerate()
            .map(|(idx, f)| {
                let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
                let pure = effects[idx] == Effect::Pure;
                if pure
                    && matches!(
                        name,
                        "createHandleFromBinding" | "createHandleFromHeap" | "annotateHandle"
                    )
                {
                    Callee::Handle
                } else if pure && name.starts_with("cbufferLoadLegacy") {
                    Callee::Constants
                } else if pure
                    && (name.starts_with("binary.i32")
                        || name.starts_with("unary.i32")
                        || name.starts_with("unaryBits.i32"))
                {
                    Callee::PureInt
                } else if ff.buf_load[idx] {
                    Callee::BufferLoad
                } else {
                    Callee::Other
                }
            })
            .collect();
        Classes {
            every: !self.stores_to_buffers(&tree.order),
            ff,
            kind,
        }
    }

    /// Whether `i` is of the kinds a staged value is made of, and where it may run. Not an
    /// operation with an undefined operand (two threads need not take it as one value;
    /// a buffer read's unused coordinate is undefined in every such read), a division, a
    /// float operation fast-FP may round another way, or a float conversion to an integer.
    fn stage_class(&self, i: u32, cx: &Classes) -> Option<Safe> {
        let inst = &self.insts[i as usize];
        let defined =
            |v: V| !matches!(v, V::Const(c) if matches!(self.consts[c as usize].1, Const::Undef));
        match &inst.op {
            Op::Bin(op, a, b, fmf) => {
                let exact = match self.types[inst.ty.0 as usize] {
                    TypeDef::Int(_) => matches!(
                        op,
                        Bin::Add
                            | Bin::Sub
                            | Bin::Mul
                            | Bin::And
                            | Bin::Or
                            | Bin::Xor
                            | Bin::Shl
                            | Bin::LShr
                            | Bin::AShr
                    ),
                    TypeDef::Float => {
                        !self.fast_fp && *fmf == 0 && matches!(op, Bin::Add | Bin::Sub | Bin::Mul)
                    }
                    _ => false,
                };
                (exact && defined(*a) && defined(*b)).then_some(Safe::Anywhere)
            }
            Op::Cast(c, v) => (matches!(
                c,
                Cast::Trunc | Cast::ZExt | Cast::SExt | Cast::Bitcast | Cast::UiToFp | Cast::SiToFp
            ) && defined(*v))
            .then_some(Safe::Anywhere),
            Op::Cmp(_, a, b) => (defined(*a) && defined(*b)).then_some(Safe::Anywhere),
            Op::Select(c, t, f) => {
                (defined(*c) && defined(*t) && defined(*f)).then_some(Safe::Anywhere)
            }
            Op::Extract(v, _) => defined(*v).then_some(Safe::Anywhere),
            Op::Call(f, args) => match cx.kind[*f as usize] {
                Callee::Handle | Callee::PureInt => {
                    args.iter().all(|&a| defined(a)).then_some(Safe::Anywhere)
                }
                Callee::Constants if !args.iter().all(|&a| defined(a)) => None,
                Callee::Constants if self.reads_user_data(args.get(1).copied(), &cx.ff) => {
                    Some(Safe::Anywhere)
                }
                // (a constant buffer of the title's memory, which a buffer store of
                // another thread may change under a view of that memory)
                Callee::Constants => cx.every.then_some(Safe::EveryTrip),
                Callee::BufferLoad if self.fixed_read(i, false, &cx.ff) => Some(Safe::Anywhere),
                Callee::BufferLoad if cx.every => Some(Safe::OnEntry),
                Callee::BufferLoad | Callee::Other => None,
            },
            _ => None,
        }
    }

    /// Whether `handle` is the user data's (`b0` of [`USER_DATA_SPACE`], bound by the root
    /// signature and filled by the host for every dispatch), annotated or not.
    fn reads_user_data(&self, handle: Option<V>, ff: &FixedFuncs) -> bool {
        let call = |v: V| -> Option<(u32, &[V])> {
            let V::Inst(a) = v else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            Some((*f, &args[..]))
        };
        let Some((mut f, mut args)) = handle.and_then(call) else {
            return false;
        };
        if Some(f) == ff.annotate {
            let Some(inner) = args.get(1).copied().and_then(call) else {
                return false;
            };
            (f, args) = inner;
        }
        if Some(f) != ff.binding {
            return false;
        }
        // The binding: (first, last, space, class), class 2 a CBV.
        let Some(&V::Const(bind)) = args.get(1) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
            return false;
        };
        let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
            Const::Int(x) => Some(x as u64 & 0xffff_ffff),
            _ => None,
        };
        field(2) == Some(u64::from(USER_DATA_SPACE)) && field(3) == Some(2)
    }

    /// Whether every thread runs block `b` exactly once: it is on no cycle, and every block
    /// the program ends in comes after it on every path.
    fn stage_runs_once(&self, tree: &Tree, b: usize) -> bool {
        let mut seen = vec![false; self.blocks.len()];
        let mut stack: Vec<usize> = successors(self.blocks[b].term).to_vec();
        while let Some(x) = stack.pop() {
            if x == b {
                return false;
            }
            if !std::mem::replace(&mut seen[x], true) {
                stack.extend(successors(self.blocks[x].term).iter());
            }
        }
        tree.order.iter().all(|&x| {
            !successors(self.blocks[x].term).is_empty() || Module::dominates(&tree.idom, b, x)
        })
    }

    /// A copy of `root` and of what it is made of that the fill's block cannot read as it is
    /// (`there`), at the end of `out`; one copy for two instructions that are the same
    /// there, except the indices of heap handles of different kinds
    /// ([`Module::heap_index_kinds`]).
    fn stage_copy(
        &mut self,
        root: u32,
        there: &dyn Fn(usize) -> bool,
        copies: &mut FxHashMap<u32, V>,
        same: &mut FxHashMap<String, V>,
        kinds: &[u8],
        out: &mut Vec<u32>,
    ) -> V {
        let mut stack = vec![(root, false)];
        while let Some((i, ready)) = stack.pop() {
            if copies.contains_key(&i) {
                continue;
            }
            if !ready {
                stack.push((i, true));
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(j) = v
                        && !there(j as usize)
                        && !copies.contains_key(&j)
                    {
                        stack.push((j, false));
                    }
                });
                continue;
            }
            let Inst { ty, mut op } = self.insts[i as usize].clone();
            map_operands(&mut op, |v| match v {
                V::Inst(j) if !there(j as usize) => copies[&j],
                _ => v,
            });
            let key = format!("{}:{}:{op:?}", kinds[i as usize], ty.0);
            let copy = match same.get(&key) {
                Some(&c) => c,
                None => {
                    let c = self.stage_emit(out, ty, op);
                    same.insert(key, c);
                    c
                }
            };
            copies.insert(i, copy);
        }
        copies[&root]
    }

    /// The staged value of dword `slot`, read at the end of `out`.
    fn stage_read(&mut self, out: &mut Vec<u32>, arr: Ty, lds: V, slot: u32, float: bool) -> V {
        let i32t = self.int(32);
        let pty = self.ptr_in(i32t, GROUP_SPACE);
        let (zero, k) = (self.i32(0), self.i32(slot));
        let p = self.stage_emit(out, pty, Op::Gep(arr, lds, vec![zero, k]));
        let x = self.stage_emit(out, i32t, Op::Load(p));
        if float {
            let f32t = self.float();
            self.stage_emit(out, f32t, Op::Cast(Cast::Bitcast, x))
        } else {
            x
        }
    }

    /// A new instruction at the end of `out`.
    fn stage_emit(&mut self, out: &mut Vec<u32>, ty: Ty, op: Op) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst { ty, op });
        out.push(i);
        V::Inst(i)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::super::super::{Attr, Bin, Cast, Module, Op, Term, TypeDef, V, pred, successors};
    use super::{LdsFill, LdsStage, parse_lds_hoist};
    use crate::emit::shader::{ROOT_CBV_SPACE, SLOT_TABLES};

    /// The functions the test programs call.
    struct Decls {
        user_data: V,
        binding: V,
        cbuf: V,
        raw: V,
        heap: V,
        annotate: V,
        thread: V,
        store: V,
        sink: V,
    }

    /// A module with `main`, the user data's handle in the entry block (block 0) and the
    /// declarations; marked as one under register pressure.
    fn module() -> (Module, Decls) {
        let mut m = Module::default();
        let (void, i1, i8t, i32t) = (m.void(), m.int(1), m.int(8), m.int(32));
        let i8p = m.ptr(i8t);
        let handle = m.named_struct("dx.types.Handle", vec![i8p]);
        let props = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let bind = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let cbuf_ret = m.named_struct("dx.types.CBufRet.i32", vec![i32t, i32t, i32t, i32t]);
        let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let declare = |m: &mut Module, name: &str, ret, params: Vec<_>, attr| {
            let ty = m.func_ty(ret, params);
            m.ptr(ty);
            m.function(name, ty, Some(attr), false)
        };
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let binding = declare(
            &mut m,
            "dx.op.createHandleFromBinding",
            handle,
            vec![i32t, bind, i32t, i1],
            Attr::ReadNone,
        );
        let annotate = declare(
            &mut m,
            "dx.op.annotateHandle",
            handle,
            vec![i32t, handle, props],
            Attr::ReadNone,
        );
        let heap = declare(
            &mut m,
            "dx.op.createHandleFromHeap",
            handle,
            vec![i32t, i32t, i1, i1],
            Attr::ReadNone,
        );
        let cbuf = declare(
            &mut m,
            "dx.op.cbufferLoadLegacy.i32",
            cbuf_ret,
            vec![i32t, handle, i32t],
            Attr::ReadOnly,
        );
        let raw = declare(
            &mut m,
            "dx.op.rawBufferLoad.i32",
            res_ret,
            vec![i32t, handle, i32t, i32t, i8t, i32t],
            Attr::ReadOnly,
        );
        let thread = declare(
            &mut m,
            "dx.op.threadId.i32",
            i32t,
            vec![i32t, i32t],
            Attr::ReadNone,
        );
        let store = declare(
            &mut m,
            "dx.op.rawBufferStore.i32",
            void,
            vec![i32t, handle, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t],
            Attr::NoUnwind,
        );
        let sink = declare(&mut m, "dx.op.sink", void, vec![i32t], Attr::NoUnwind);
        let entry = m.new_block();
        // (b0 of space 0, a CBV)
        let fields = [m.i32(0), m.i32(0), m.i32(0), m.i8(2)];
        let bound = m.aggregate(bind, &fields);
        let (k217, k0, no) = (m.i32(217), m.i32(0), m.bool(false));
        let h = m.call(entry, binding, vec![k217, bound, k0, no]);
        let p = [m.i32(13), m.i32(64)];
        let p = m.aggregate(props, &p);
        let k216 = m.i32(216);
        let user_data = m.call(entry, annotate, vec![k216, h, p]);
        m.preserve_vgpr_pressure = true;
        (
            m,
            Decls {
                user_data,
                binding,
                cbuf,
                raw,
                heap,
                annotate,
                thread,
                store,
                sink,
            },
        )
    }

    /// Dword `column` of row `row` of the constant buffer `handle`, read in `b`.
    fn constant(m: &mut Module, d: &Decls, b: usize, handle: V, row: u32, column: u32) -> V {
        let (k59, row) = (m.i32(59), m.i32(row));
        let r = m.call(b, d.cbuf, vec![k59, handle, row]);
        m.extract(b, r, column)
    }

    /// The view slot at byte `offset` of the host's table list (`t252`), read in `b` through
    /// a handle made there.
    fn table_slot(m: &mut Module, d: &Decls, b: usize, offset: u32) -> V {
        let (i8t, i32t) = (m.int(8), m.int(32));
        let bind = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let table = m.i32(u32::from(SLOT_TABLES));
        let fields = [table, table, m.i32(ROOT_CBV_SPACE), m.i8(0)];
        let bound = m.aggregate(bind, &fields);
        let (k217, no) = (m.i32(217), m.bool(false));
        let h = m.call(b, d.binding, vec![k217, bound, table, no]);
        let p = [m.i32(11), m.i32(0)];
        let p = m.aggregate(props, &p);
        let k216 = m.i32(216);
        let h = m.call(b, d.annotate, vec![k216, h, p]);
        let (k139, at, none) = (m.i32(139), m.i32(offset), m.undef(i32t));
        let (mask, align) = (m.i8(1), m.i32(4));
        let r = m.call(b, d.raw, vec![k139, h, at, none, mask, align]);
        m.extract(b, r, 0)
    }

    /// A constant buffer's handle from the view heap at `slot`, made in `b`.
    fn heap_view(m: &mut Module, d: &Decls, b: usize, slot: V) -> V {
        let (k218, no) = (m.i32(218), m.bool(false));
        let h = m.call(b, d.heap, vec![k218, slot, no, no]);
        let i32t = m.int(32);
        let props = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let p = [m.i32(13), m.i32(256)];
        let p = m.aggregate(props, &p);
        let k216 = m.i32(216);
        m.call(b, d.annotate, vec![k216, h, p])
    }

    /// `entry -> pre -> head (-> side) -> latch -> head | exit`: the loop runs 4 trips;
    /// each trip takes `body`'s values (made in `head`, or in `side`, which only the
    /// threads whose number is odd run) into a sum the program hands to `dx.op.sink` each
    /// trip and at its end. With `guard`, only the threads whose number is below 2 reach
    /// `pre`. Returns the module and (pre, head, side).
    fn program(
        guard: bool,
        body: impl FnOnce(&mut Module, &Decls, usize, usize) -> Vec<V>,
    ) -> (Module, [usize; 3]) {
        let (mut m, d) = module();
        let i32t = m.int(32);
        let [pre, head, side, latch, exit] = std::array::from_fn(|_| m.new_block());
        let (k93, k0, k1, k2, k4) = (m.i32(93), m.i32(0), m.i32(1), m.i32(2), m.i32(4));
        let tid = m.call(0, d.thread, vec![k93, k0]);
        if guard {
            let low = m.cmp(0, pred::IULT, tid, k2);
            m.terminate(0, Term::CondBr(low, pre, exit));
        } else {
            m.terminate(0, Term::Br(pre));
        }
        m.terminate(pre, Term::Br(head));
        let (iv, acc) = (m.phi(head, i32t), m.phi(head, i32t));
        let values = body(&mut m, &d, head, side);
        let odd = m.bin(head, Bin::And, tid, k1);
        let odd = m.cmp(head, pred::NE, odd, k0);
        m.terminate(head, Term::CondBr(odd, side, latch));
        m.terminate(side, Term::Br(latch));
        let mut sum = acc;
        for v in values {
            let v = if m.types[m.type_of(v).0 as usize] == TypeDef::Float {
                m.cast(latch, Cast::Bitcast, v, i32t)
            } else {
                v
            };
            sum = m.bin(latch, Bin::Add, sum, v);
        }
        m.call(latch, d.sink, vec![sum]);
        let next = m.bin(latch, Bin::Add, iv, k1);
        let more = m.cmp(latch, pred::IULT, next, k4);
        m.set_phi(iv, vec![(k0, pre), (next, latch)]);
        m.set_phi(acc, vec![(tid, pre), (sum, latch)]);
        m.terminate(latch, Term::CondBr(more, head, exit));
        let out = m.phi(exit, i32t);
        let mut ends = vec![(sum, latch)];
        if guard {
            ends.push((k0, 0));
        }
        m.set_phi(out, ends);
        m.call(exit, d.sink, vec![out]);
        m.terminate(exit, Term::Ret);
        (m, [pre, head, side])
    }

    /// `n` constants of the user data, read in the loop's header.
    fn user_constants(n: u32) -> impl Fn(&mut Module, &Decls, usize, usize) -> Vec<V> {
        move |m, d, head, _| {
            (0..n)
                .map(|k| constant(m, d, head, d.user_data, k / 4, k % 4))
                .collect()
        }
    }

    fn stage(fill: LdsFill, min_values: usize) -> LdsStage {
        LdsStage {
            min_values,
            ..LdsStage::new(fill)
        }
    }

    fn name(m: &Module, i: u32) -> Option<&str> {
        match &m.insts[i as usize].op {
            Op::Call(f, _) => Some(m.funcs[*f as usize].name.as_str()),
            _ => None,
        }
    }

    /// (constant-buffer reads, group-memory loads, group-memory stores, barrier modes) of
    /// block `b`.
    fn census(m: &Module, b: usize) -> (usize, usize, usize, Vec<i64>) {
        let body = &m.blocks[b].body;
        let count = |f: &dyn Fn(u32) -> bool| body.iter().filter(|&&i| f(i)).count();
        (
            count(&|i| name(m, i) == Some("dx.op.cbufferLoadLegacy.i32")),
            count(&|i| matches!(m.insts[i as usize].op, Op::Load(_))),
            count(&|i| matches!(m.insts[i as usize].op, Op::Store(..))),
            body.iter()
                .filter(|&&i| name(m, i) == Some("dx.op.barrier"))
                .map(|&i| match &m.insts[i as usize].op {
                    Op::Call(_, args) => m.int_value(args[1]).expect("a constant mode"),
                    _ => unreachable!(),
                })
                .collect(),
        )
    }

    /// What thread `thread` hands to `dx.op.sink`, run alone over the group memory `lds`. A
    /// read of a value no instruction made, or of a dword of group memory nothing stored,
    /// fails the test.
    fn run(m: &Module, thread: u64, lds: &mut [Option<u32>]) -> Vec<u64> {
        let word = |a: u64, b: u64, c: u64| {
            (a.wrapping_mul(0x9e37_79b9)
                .wrapping_add(b)
                .wrapping_mul(0x85eb_ca6b)
                .wrapping_add(c)
                ^ 0x5bd1_e995)
                & 0xffff_ffff
        };
        let mut val: HashMap<u32, [u64; 4]> = HashMap::new();
        let mut trace = Vec::new();
        let (mut b, mut from) = (0usize, usize::MAX);
        for _ in 0..10_000 {
            let get = |val: &HashMap<u32, [u64; 4]>, v: V| -> [u64; 4] {
                match v {
                    V::Inst(i) => *val
                        .get(&i)
                        .unwrap_or_else(|| panic!("%{i} read before it is made")),
                    V::Const(_) => [
                        m.int_value(v).map_or(0, |x| x as u64 & 0xffff_ffff),
                        0,
                        0,
                        0,
                    ],
                    V::Global(_) | V::Func(_) => [0; 4],
                }
            };
            let joined: Vec<(u32, [u64; 4])> = m.blocks[b]
                .phis
                .iter()
                .map(|&p| {
                    let Op::Phi(incoming) = &m.insts[p as usize].op else {
                        panic!()
                    };
                    let v = incoming
                        .iter()
                        .find(|x| x.1 == from)
                        .expect("an edge's value")
                        .0;
                    (p, get(&val, v))
                })
                .collect();
            val.extend(joined);
            for &i in &m.blocks[b].body {
                let float = m.types[m.insts[i as usize].ty.0 as usize] == TypeDef::Float;
                let x = match &m.insts[i as usize].op {
                    Op::Bin(op, a, c, _) => {
                        let (a, c) = (get(&val, *a)[0], get(&val, *c)[0]);
                        let (fa, fc) = (f32::from_bits(a as u32), f32::from_bits(c as u32));
                        let x = match op {
                            Bin::Add if float => u64::from((fa + fc).to_bits()),
                            Bin::Mul if float => u64::from((fa * fc).to_bits()),
                            Bin::Add => a.wrapping_add(c),
                            Bin::Sub => a.wrapping_sub(c),
                            Bin::Mul => a.wrapping_mul(c),
                            Bin::And => a & c,
                            Bin::Xor => a ^ c,
                            Bin::Shl => a << (c & 31),
                            other => panic!("{other:?}"),
                        };
                        [x & 0xffff_ffff, 0, 0, 0]
                    }
                    Op::Cast(Cast::Bitcast, v) => get(&val, *v),
                    Op::Cast(Cast::UiToFp, v) => {
                        [u64::from((get(&val, *v)[0] as f32).to_bits()), 0, 0, 0]
                    }
                    Op::Cmp(p, a, c) => {
                        let (a, c) = (get(&val, *a)[0], get(&val, *c)[0]);
                        let holds = match *p {
                            pred::IULT => a < c,
                            pred::NE => a != c,
                            pred::EQ => a == c,
                            other => panic!("predicate {other}"),
                        };
                        [u64::from(holds), 0, 0, 0]
                    }
                    Op::Select(c, t, f) => {
                        if get(&val, *c)[0] != 0 {
                            get(&val, *t)
                        } else {
                            get(&val, *f)
                        }
                    }
                    Op::Extract(v, n) => [get(&val, *v)[*n as usize], 0, 0, 0],
                    Op::Gep(_, _, index) => get(&val, index[1]),
                    Op::Load(p) => {
                        let at = get(&val, *p)[0] as usize;
                        [
                            u64::from(
                                lds[at].unwrap_or_else(|| panic!("dword {at} read before a store")),
                            ),
                            0,
                            0,
                            0,
                        ]
                    }
                    Op::Store(p, v) => {
                        lds[get(&val, *p)[0] as usize] = Some(get(&val, *v)[0] as u32);
                        [0; 4]
                    }
                    Op::Call(_, args) => {
                        let arg = |n: usize| get(&val, args[n])[0];
                        match name(m, i).unwrap() {
                            "dx.op.threadId.i32" => [thread, 0, 0, 0],
                            "dx.op.createHandleFromBinding" => [word(7, arg(2), 0), 0, 0, 0],
                            "dx.op.rawBufferLoad.i32" => {
                                std::array::from_fn(|k| word(arg(1), arg(2), 100 + k as u64))
                            }
                            "dx.op.createHandleFromHeap" => [word(11, arg(1), 0), 0, 0, 0],
                            "dx.op.annotateHandle" => get(&val, args[1]),
                            "dx.op.cbufferLoadLegacy.i32" => {
                                std::array::from_fn(|k| word(arg(1), arg(2), k as u64))
                            }
                            "dx.op.sink" => {
                                trace.push(arg(0));
                                [0; 4]
                            }
                            "dx.op.barrier" | "dx.op.rawBufferStore.i32" => [0; 4],
                            other => panic!("{other}"),
                        }
                    }
                    other => panic!("{other:?}"),
                };
                val.insert(i, x);
            }
            from = b;
            b = match m.blocks[b].term {
                Some(Term::Br(t)) => t,
                Some(Term::CondBr(c, t, f)) => {
                    if get(&val, c)[0] != 0 {
                        t
                    } else {
                        f
                    }
                }
                _ => return trace,
            };
        }
        panic!("the program does not end");
    }

    /// The traces of four threads of `m`, each over group memory nothing has stored to: a
    /// thread reads only the dwords it stored itself (it does not count on another's store).
    fn traces(m: &Module, dwords: usize) -> Vec<Vec<u64>> {
        (0..4).map(|t| run(m, t, &mut vec![None; dwords])).collect()
    }

    /// Stages `build`'s program and holds the staged program to the traces of the program
    /// as it was. Returns the staged module, its blocks, and the dwords.
    fn staged(
        guard: bool,
        cfg: LdsStage,
        build: impl Fn(&mut Module, &Decls, usize, usize) -> Vec<V>,
    ) -> (Module, [usize; 3], Option<u32>) {
        let (plain, _) = program(guard, &build);
        let (mut m, blocks) = program(guard, &build);
        let dwords = m.spill_loop_invariants_to_lds(cfg).map(|(lds, n)| {
            assert!(matches!(lds, V::Global(g) if m.globals[g as usize].init.is_none()));
            assert_eq!(m.globals.iter().filter(|g| g.init.is_none()).count(), 1);
            n
        });
        assert_eq!(
            traces(&m, dwords.unwrap_or(0) as usize),
            traces(&plain, 0),
            "the staged program computes what the program did"
        );
        (m, blocks, dwords)
    }

    /// The switch is part of what a kept translation was made with, and this file of the
    /// translator's sources (`vx-gpu` `shader_cache`).
    #[test]
    fn the_switch_and_the_source_are_registered() {
        assert!(crate::SWITCHES.contains(&"REVIVE_LDS_HOIST"));
        assert!(crate::sources().contains(&include_str!("lds_stage.rs")));
    }

    #[test]
    fn the_switch_is_off_unless_asked_for() {
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("off"),
            Some("false"),
            Some("3"),
            Some("yes"),
        ] {
            assert_eq!(parse_lds_hoist(off), None, "{off:?}");
        }
        for pre in ["1", " 1 ", "on", "TRUE", "preheader"] {
            assert_eq!(
                parse_lds_hoist(Some(pre)),
                Some(LdsFill::Preheader),
                "{pre}"
            );
        }
        for entry in ["2", "entry", "Entry"] {
            assert_eq!(
                parse_lds_hoist(Some(entry)),
                Some(LdsFill::Entry),
                "{entry}"
            );
        }
    }

    /// The loop's constants are stored once in its preheader and read from group memory
    /// in the loop; no constant-buffer read is left in the loop. Every thread reaches this
    /// preheader once, so its barrier waits for the group.
    #[test]
    fn constants_of_a_loop_are_staged_at_its_preheader() {
        let (m, [pre, head, _], dwords) =
            staged(false, stage(LdsFill::Preheader, 6), user_constants(6));
        assert_eq!(dwords, Some(6));
        let (reads, loads, stores, barriers) = census(&m, pre);
        // (rows 0 and 1: one read a row, of the copies)
        assert_eq!((reads, loads, stores), (2, 0, 6));
        assert_eq!(
            barriers,
            [9],
            "a memory barrier that waits where every thread comes once"
        );
        assert_eq!(
            name(&m, *m.blocks[pre].body.last().unwrap()),
            Some("dx.op.barrier")
        );
        assert_eq!(
            census(&m, head).0,
            0,
            "no read of the constants is left in the loop"
        );
        let in_loop: usize = (0..m.blocks.len())
            .filter(|&b| b != pre)
            .map(|b| census(&m, b).1)
            .sum();
        assert_eq!(in_loop, 6, "one read of group memory for each use");
    }

    /// A preheader only some threads reach: the barrier is the memory barrier alone (a wait
    /// the other threads never reach is undefined).
    #[test]
    fn a_preheader_some_threads_skip_gets_no_wait() {
        let (m, [pre, ..], dwords) = staged(true, stage(LdsFill::Preheader, 4), user_constants(4));
        assert_eq!(dwords, Some(4));
        assert_eq!(census(&m, pre).3, [8]);
    }

    /// At the entry: the stores and one barrier that waits end the entry block, whoever
    /// reaches the loop.
    #[test]
    fn the_entry_fill_ends_the_entry_block_with_a_wait() {
        let (m, [pre, head, _], dwords) = staged(true, stage(LdsFill::Entry, 4), user_constants(4));
        assert_eq!(dwords, Some(4));
        let (_, loads, stores, barriers) = census(&m, 0);
        assert_eq!((loads, stores), (0, 4));
        assert_eq!(barriers, [9]);
        assert_eq!(
            name(&m, *m.blocks[0].body.last().unwrap()),
            Some("dx.op.barrier")
        );
        assert_eq!(census(&m, pre), (0, 0, 0, vec![]));
        assert_eq!(census(&m, head).0, 0);
    }

    /// Fewer values than asked for, no register pressure, or group memory of the
    /// program's own: nothing changes.
    #[test]
    fn a_module_that_is_not_one_for_it_is_left_as_it_is() {
        let (m, _, dwords) = staged(false, stage(LdsFill::Preheader, 7), user_constants(6));
        assert_eq!(dwords, None);
        assert!(m.globals.is_empty());

        let (mut m, _) = program(false, user_constants(6));
        let before = m.listing();
        m.preserve_vgpr_pressure = false;
        m.native_vgprs = Some(111);
        assert!(
            m.spill_loop_invariants_to_lds(stage(LdsFill::Preheader, 1))
                .is_none()
        );
        assert_eq!(m.listing(), before);
        m.native_vgprs = Some(112);
        assert!(
            m.spill_loop_invariants_to_lds(stage(LdsFill::Preheader, 1))
                .is_some()
        );

        let (mut m, _) = program(false, user_constants(6));
        let i32t = m.int(32);
        let arr = m.array(4, i32t);
        m.global("lds", arr, 3);
        let before = m.listing();
        assert!(
            m.spill_loop_invariants_to_lds(stage(LdsFill::Entry, 1))
                .is_none()
        );
        assert_eq!(m.listing(), before);
    }

    /// A value made with the thread's number is not one value for the group: it and what
    /// is made of it stay; the constants beside it are staged.
    #[test]
    fn a_threads_own_value_is_not_staged() {
        let (m, [_, head, _], dwords) =
            staged(false, stage(LdsFill::Preheader, 1), |m, d, head, _| {
                let (k93, k0) = (m.i32(93), m.i32(0));
                let tid = m.call(head, d.thread, vec![k93, k0]);
                let a = constant(m, d, head, d.user_data, 0, 0);
                let own = m.bin(head, Bin::Add, a, tid);
                let b = constant(m, d, head, d.user_data, 1, 1);
                vec![own, b]
            });
        assert_eq!(
            dwords,
            Some(2),
            "the two constants; not the sum with the thread's number"
        );
        let body = &m.blocks[head].body;
        assert!(
            body.iter()
                .any(|&i| name(&m, i) == Some("dx.op.threadId.i32"))
        );
        assert!(
            body.iter()
                .any(|&i| matches!(m.insts[i as usize].op, Op::Bin(Bin::Add, ..)))
        );
    }

    /// A constant read through a view of the heap in a block only some trips run: left in
    /// the loop at the preheader (nothing runs where it did not), staged at the entry. The
    /// slot the view is found by, a constant of the user data, is staged by both, and the
    /// handle stays in the loop, made from the dword.
    #[test]
    fn a_read_some_trips_skip_is_staged_only_at_the_entry() {
        let build = |m: &mut Module, d: &Decls, head: usize, side: usize| {
            let slot = constant(m, d, head, d.user_data, 0, 0);
            let view = heap_view(m, d, side, slot);
            let c = constant(m, d, side, view, 3, 2);
            // (`side` does not come before the latch: what it makes is handed over there)
            let k5 = m.i32(5);
            let c = m.bin(side, Bin::Add, c, k5);
            m.call(side, d.sink, vec![c]);
            vec![slot]
        };
        let (m, [_, _, side], dwords) = staged(false, stage(LdsFill::Preheader, 1), build);
        assert_eq!(dwords, Some(1), "the slot");
        assert_eq!(
            census(&m, side).0,
            1,
            "the constant's read stays in its block"
        );
        assert!(
            m.blocks[side]
                .body
                .iter()
                .any(|&i| name(&m, i) == Some("dx.op.createHandleFromHeap"))
        );

        let (m, [_, _, side], dwords) = staged(false, stage(LdsFill::Entry, 1), build);
        assert_eq!(
            dwords,
            Some(2),
            "the slot, and what the block makes of the constant"
        );
        assert_eq!(census(&m, side), (0, 1, 0, vec![]));
        assert_eq!(
            census(&m, 0).0,
            2,
            "the user data's row and the view's, once each"
        );
    }

    /// A view's slot from the host's table list, read in a block only some trips run: it
    /// cannot fault wherever it runs (the list is bound for every dispatch, and a read past
    /// it reads zeros), so it is staged at the preheader too. The handle made from it and
    /// the read through that handle stay in their block.
    #[test]
    fn a_slot_from_the_hosts_tables_is_staged_from_any_block() {
        let (m, [pre, _, side], dwords) =
            staged(false, stage(LdsFill::Preheader, 1), |m, d, _, side| {
                let slot = table_slot(m, d, side, 64);
                let view = heap_view(m, d, side, slot);
                let c = constant(m, d, side, view, 1, 0);
                m.call(side, d.sink, vec![c]);
                Vec::new()
            });
        assert_eq!(dwords, Some(1));
        let raw = |b: usize| {
            let read = |&&i: &&u32| name(&m, i) == Some("dx.op.rawBufferLoad.i32");
            m.blocks[b].body.iter().filter(read).count()
        };
        assert_eq!((raw(pre), raw(side)), (1, 0));
        assert_eq!(census(&m, side), (1, 1, 0, vec![]));
    }

    /// A program that stores to a buffer may change the memory its constant buffers show
    /// (under a writable view of it), one thread for another: a constant read through a
    /// view stays in the loop, even with the fill at the entry. The user data is the
    /// host's, and the slot read from it is staged.
    #[test]
    fn a_program_that_stores_to_a_buffer_keeps_its_views_constants() {
        let build = |stores: bool| {
            move |m: &mut Module, d: &Decls, head: usize, side: usize| {
                let slot = constant(m, d, head, d.user_data, 0, 0);
                let view = heap_view(m, d, head, slot);
                let c = constant(m, d, head, view, 2, 3);
                if stores {
                    let i32t = m.int(32);
                    let (k140, k0, none) = (m.i32(140), m.i32(0), m.undef(i32t));
                    let (mask, align) = (m.i8(1), m.i32(4));
                    m.call(
                        side,
                        d.store,
                        vec![k140, view, k0, none, c, none, none, none, mask, align],
                    );
                }
                vec![c]
            }
        };
        let (m, [_, head, _], dwords) = staged(false, stage(LdsFill::Entry, 1), build(false));
        assert_eq!((dwords, census(&m, head).0), (Some(1), 0), "the constant");
        let (m, [_, head, _], dwords) = staged(false, stage(LdsFill::Entry, 1), build(true));
        assert_eq!(
            (dwords, census(&m, head).0),
            (Some(1), 1),
            "the slot; the constant is read in the loop"
        );
    }

    /// The same read in two blocks of the loop is one copy and one dword; each use reads
    /// it for itself.
    #[test]
    fn two_reads_of_one_constant_share_a_dword() {
        let (m, [pre, _, side], dwords) =
            staged(false, stage(LdsFill::Preheader, 2), |m, d, head, side| {
                let a = constant(m, d, head, d.user_data, 2, 1);
                let b = constant(m, d, side, d.user_data, 2, 1);
                m.call(side, d.sink, vec![b]);
                vec![a]
            });
        assert_eq!(dwords, Some(1));
        assert_eq!(census(&m, pre), (1, 0, 1, vec![9]));
        assert_eq!(census(&m, side), (0, 1, 0, vec![]));
    }

    /// The dwords run out: what has none stays in the loop, whole.
    #[test]
    fn values_past_the_last_dword_stay_in_the_loop() {
        let cfg = LdsStage {
            max_slots: 2,
            ..stage(LdsFill::Preheader, 4)
        };
        let (m, [pre, head, _], dwords) = staged(false, cfg, user_constants(8));
        assert_eq!(dwords, Some(2));
        assert_eq!(census(&m, pre).2, 2);
        assert_eq!(
            census(&m, head).0,
            6,
            "the six left are still read in the loop"
        );
    }

    /// A float constant is stored and read as its bits; arithmetic on constants moves with
    /// them, the staged value being the last a kept instruction reads. With fast-FP a float
    /// operation stays in the loop (its rounding is the driver's choice there), on dwords.
    #[test]
    fn floats_are_staged_as_their_bits() {
        let build = |m: &mut Module, d: &Decls, head: usize, _: usize| {
            let f32t = m.float();
            let a = constant(m, d, head, d.user_data, 0, 0);
            let a = m.cast(head, Cast::UiToFp, a, f32t);
            let b = constant(m, d, head, d.user_data, 0, 1);
            let b = m.cast(head, Cast::Bitcast, b, f32t);
            vec![m.bin(head, Bin::Mul, a, b)]
        };
        let (m, [pre, head, _], dwords) = staged(false, stage(LdsFill::Preheader, 1), build);
        assert_eq!(dwords, Some(1), "the product");
        let mul = |b: usize| {
            m.blocks[b]
                .body
                .iter()
                .filter(|&&i| matches!(m.insts[i as usize].op, Op::Bin(Bin::Mul, ..)))
                .count()
        };
        assert_eq!((mul(pre), mul(head)), (1, 0));

        let (plain, _) = program(false, build);
        let (mut m, [pre, head, _]) = program(false, build);
        m.fast_fp = true;
        assert_eq!(
            m.spill_loop_invariants_to_lds(stage(LdsFill::Preheader, 1))
                .map(|x| x.1),
            Some(2)
        );
        assert_eq!(traces(&m, 2), traces(&plain, 0));
        let mul = |b: usize| {
            m.blocks[b]
                .body
                .iter()
                .filter(|&&i| matches!(m.insts[i as usize].op, Op::Bin(Bin::Mul, ..)))
                .count()
        };
        assert_eq!(
            (mul(pre), mul(head)),
            (0, 1),
            "the product stays, of two staged operands"
        );
    }

    /// Every value an instruction reads is made on every path to it, and every block's
    /// branch still leads where it led.
    #[test]
    fn the_staged_module_is_well_formed() {
        for fill in [LdsFill::Preheader, LdsFill::Entry] {
            let (m, ..) = staged(true, stage(fill, 4), user_constants(12));
            let tree = m.dominator_tree();
            let mut place = HashMap::new();
            for &b in &tree.order {
                let blk = &m.blocks[b];
                for (at, &i) in blk.phis.iter().chain(&blk.body).enumerate() {
                    assert!(place.insert(i, (b, at)).is_none(), "%{i} is in two places");
                }
            }
            for &b in &tree.order {
                let blk = &m.blocks[b];
                for (at, &i) in blk.body.iter().enumerate() {
                    let at = at + blk.phis.len();
                    super::for_each_operand(&m.insts[i as usize].op, |v| {
                        let V::Inst(j) = v else { return };
                        let (from, made) = place[&j];
                        assert!(
                            if from == b {
                                made < at
                            } else {
                                Module::dominates(&tree.idom, from, b)
                            },
                            "%{i} reads %{j} before it is made"
                        );
                    });
                }
                assert!(successors(blk.term).iter().all(|&s| s < m.blocks.len()));
            }
        }
    }
}
