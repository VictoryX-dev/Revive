//! Place fixed signature reads after control-flow cleanup. A loadInput reads
//! one invocation's immutable signature, including for a helper invocation.
//! ReadNone alone says nothing about lanes (e.g. derivatives also use it).

use super::{
    Attr, Cast, Const, DEAD, JUMPS, Module, Op, REUSE, Term, Tree, V, for_each_operand,
    map_operands,
};

#[derive(Clone, Copy)]
struct Site {
    // For a phi, the predecessor on which the operand is read.
    block: usize,
    // None denotes the conditional terminator of that block.
    user: Option<u32>,
}

impl Module {
    /// Called only for pixel, vertex and geometry programs.
    pub(crate) fn place_stage_inputs(&mut self, passes: u32) {
        if passes & DEAD == 0
            || passes & (REUSE | JUMPS) == 0
            || (self.pixel_stage && !self.gfx_reg())
            || !self
                .funcs
                .iter()
                .any(|f| f.name.starts_with("dx.op.loadInput."))
        {
            return;
        }
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *ON.get_or_init(|| vx_core::switch::on_unless_off("REVIVE_SINK_INPUTS")) {
            self.sink_stage_inputs();
        } else if self.pixel_stage {
            // Retain the existing in-block scheduling when cross-block motion is off.
            self.local_inputs();
        }
    }

    pub(super) fn constant_input(&self, id: u32) -> bool {
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return false;
        };
        let func = &self.funcs[*f as usize];
        func.attr == Some(Attr::ReadNone)
            && func.name.starts_with("dx.op.loadInput.")
            && matches!(args.as_slice(), &[op, sig, row, col, V::Const(vertex)]
                if self.int_value(op) == Some(4)
                && [sig, row, col].into_iter().all(|v| self.int_value(v).is_some())
                && matches!(self.consts[vertex as usize].1, Const::Undef | Const::Int(_)))
    }

    /// The entry post-dominators are exactly the common dominators of all
    /// reachable exits. Count discard as an additional exit for helpers.
    /// Also reject irreducible control flow: natural loop depths alone
    /// would not detect every repeated block there.
    fn input_regions(&self, tree: &Tree) -> Option<Vec<bool>> {
        let mut last = None;
        let mut exits = Vec::new();
        for &b in &tree.order {
            if tree.preds[b]
                .iter()
                .any(|&p| tree.number[p] >= tree.number[b] && !Self::dominates(&tree.idom, b, p))
            {
                return None;
            }
            let exit = self.successors(b).is_empty();
            if exit {
                exits.push(b);
            }
            if exit
                || self.blocks[b]
                    .body
                    .iter()
                    .any(|&id| matches!(self.dx_call(id), Some(("dx.op.discard", _, _))))
            {
                last = Some(last.map_or(b, |prev| tree.common(prev, b)));
            }
        }
        // A terminal cycle may have no path to a return. Do not infer
        // reconvergence from the other arm's return in that case.
        let mut reaches_exit = vec![false; self.blocks.len()];
        while let Some(b) = exits.pop() {
            if !std::mem::replace(&mut reaches_exit[b], true) {
                exits.extend_from_slice(&tree.preds[b]);
            }
        }
        if tree.order.iter().any(|&b| !reaches_exit[b]) {
            return None;
        }
        let mut required = vec![false; self.blocks.len()];
        let mut b = last?;
        loop {
            required[b] = true;
            if b == 0 {
                break;
            }
            b = tree.idom[b];
        }
        Some(required)
    }

    pub(super) fn sink_stage_inputs(&mut self) -> bool {
        let changed = self.blocks.len() > 1 && self.sink_across_blocks();
        self.local_inputs();
        changed
    }

    fn sink_across_blocks(&mut self) -> bool {
        let tree = self.dominator_tree();
        let Some(required) = self.input_regions(&tree) else {
            return false;
        };
        let depths = self.loop_depths(&tree);
        let mut inputs = Vec::new();
        let mut casts = Vec::new();
        let mut slot = vec![usize::MAX; self.insts.len()];
        let mut uses = Vec::<Vec<Site>>::new();
        for &b in &tree.order {
            if depths[b] != 0 {
                continue;
            }
            for &id in &self.blocks[b].body {
                match self.insts[id as usize].op {
                    Op::Call(..) if self.constant_input(id) => inputs.push((b, id)),
                    Op::Cast(Cast::Bitcast | Cast::ZExt, V::Inst(src))
                        if self.constant_input(src) =>
                    {
                        casts.push((b, id));
                    }
                    _ => continue,
                }
                slot[id as usize] = uses.len();
                uses.push(Vec::new());
            }
        }
        if inputs.is_empty() {
            return false;
        }

        let sensitive = self.input_uses(&slot, &mut uses);
        let mut moved = vec![usize::MAX; self.insts.len()];
        let mut prefix = vec![Vec::new(); self.blocks.len()];
        let effects = self.effects();
        let mut changed = false;
        // A cast's new block is a use of the load. Plan these first, then
        // reverse the prefix to put loads ahead of their casts before local scheduling.
        for (def, id) in casts.into_iter().chain(inputs) {
            let sites = &mut uses[slot[id as usize]];
            for site in &mut *sites {
                if let Some(i) = site.user
                    && moved[i as usize] != usize::MAX
                {
                    site.block = moved[i as usize];
                }
            }
            if sites.is_empty()
                || sites
                    .iter()
                    .any(|s| tree.number.get(s.block).is_none_or(|&n| n == usize::MAX))
            {
                continue;
            }
            let common = |a, b| tree.common(a, b);
            let mut dst = sites.iter().map(|s| s.block).reduce(common).unwrap();
            if !Self::dominates(&tree.idom, def, dst) {
                continue;
            }
            while dst != def
                && (depths[dst] > depths[def] || sensitive[id as usize] && !required[dst])
            {
                dst = tree.idom[dst];
            }
            if dst != def {
                moved[id as usize] = dst;
                prefix[dst].push(id);
                changed = true;
            }

            // One early use group and one late group, separated by a slow
            // read on the dominator chain. Both definitions must be required
            // even for helpers. Never duplicate a cast or a loop read.
            if self.pixel_stage
                && required[dst]
                && self.constant_input(id)
                && sites.iter().any(|s| s.block == dst)
                && let Some(late) = sites
                    .iter()
                    .map(|s| s.block)
                    .filter(|&b| b != dst)
                    .reduce(common)
                && late != dst
                && required[late]
                && depths[late] == 0
            {
                let mut b = tree.idom[late];
                while b != dst {
                    if self.blocks[b]
                        .body
                        .iter()
                        .any(|&i| self.is_slow_read(&effects, i))
                    {
                        let copy = self.insts.len() as u32;
                        self.insts.push(self.insts[id as usize].clone());
                        prefix[late].push(copy);
                        for site in sites.iter().filter(|s| s.block != dst) {
                            self.retarget_input(*site, id, copy);
                        }
                        changed = true;
                        break;
                    }
                    b = tree.idom[b];
                }
            }
        }
        if changed {
            for &b in &tree.order {
                let body = &mut self.blocks[b].body;
                body.retain(|&i| moved[i as usize] == usize::MAX);
                if !prefix[b].is_empty() {
                    prefix[b].reverse();
                    prefix[b].append(body);
                    *body = std::mem::take(&mut prefix[b]);
                }
            }
        }
        changed
    }

    fn input_uses(&self, slot: &[usize], uses: &mut [Vec<Site>]) -> Vec<bool> {
        // Only allow known per-lane operations. Anything else
        // (including implicit-LOD reads, derivatives, wave/quad operations,
        // memory escapes and unknown calls) and control predicates are roots.
        // Trace their operands backwards, even through cyclic phi webs.
        let mut sensitive = vec![false; self.insts.len()];
        let mut work = Vec::new();
        let mut record = |v, block, user| {
            if let V::Inst(i) = v
                && let Some(sites) = uses.get_mut(slot[i as usize])
            {
                sites.push(Site { block, user });
            }
        };
        for (b, block) in self.blocks.iter().enumerate() {
            for &id in &block.phis {
                if let Op::Phi(inc) = &self.insts[id as usize].op {
                    for &(v, pred) in inc {
                        record(v, pred, Some(id));
                    }
                }
            }
            for &id in &block.body {
                let local = self.lane_local_use(id);
                for_each_operand(&self.insts[id as usize].op, |v| {
                    record(v, b, Some(id));
                    if !local && let V::Inst(i) = v {
                        work.push(i);
                    }
                });
            }
            if let Some(Term::CondBr(v @ V::Inst(i), _, _)) = block.term {
                record(v, b, None);
                work.push(i);
            }
        }
        while let Some(id) = work.pop() {
            if std::mem::replace(&mut sensitive[id as usize], true) {
                continue;
            }
            for_each_operand(&self.insts[id as usize].op, |v| {
                if let V::Inst(i) = v
                    && !sensitive[i as usize]
                {
                    work.push(i);
                }
            });
        }

        sensitive
    }

    fn retarget_input(&mut self, site: Site, id: u32, copy: u32) {
        let replace = |v| if v == V::Inst(id) { V::Inst(copy) } else { v };
        if let Some(i) = site.user {
            match &mut self.insts[i as usize].op {
                Op::Phi(inc) => {
                    for (v, pred) in inc {
                        if *pred == site.block {
                            *v = replace(*v);
                        }
                    }
                }
                op => map_operands(op, replace),
            }
        } else if let Some(Term::CondBr(v, _, _)) = &mut self.blocks[site.block].term {
            *v = replace(*v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::{Bin, pred};
    use crate::emit::shader::Shader;

    fn input(s: &mut Shader, sig: u32, int: bool) -> V {
        let args = [s.m.i32(sig), s.m.i32(0), s.m.i8(0), s.m.undef(s.t.i32)];
        let (name, ty) = if int {
            ("loadInput.i32", s.t.i32)
        } else {
            ("loadInput.f32", s.t.f32)
        };
        s.op(s.entry, name, Attr::ReadNone, ty, 4, &args)
    }

    fn id(v: V) -> u32 {
        let V::Inst(i) = v else {
            panic!("expected an instruction")
        };
        i
    }

    #[test]
    fn lca_of_siblings_and_first_local_use() {
        let mut s = Shader::new(true);
        let x = input(&mut s, 0, false);
        let y = input(&mut s, 1, false);
        let (fork, a, b) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
        let z = s.m.f32(0);
        let cond = s.m.bool(true);
        s.m.terminate(s.entry, Term::Br(fork));
        let before = s.m.bin(fork, Bin::Add, z, z);
        let user = s.m.bin(fork, Bin::Add, y, before);
        s.m.terminate(fork, Term::CondBr(cond, a, b));
        for arm in [a, b] {
            s.m.bin(arm, Bin::Mul, x, z);
            s.m.terminate(arm, Term::Ret);
        }
        assert!(s.m.sink_stage_inputs());
        assert_eq!(s.m.blocks[fork].body, [id(before), id(y), id(user), id(x)]);
        assert!(s.m.blocks[s.entry].body.is_empty());
    }

    #[test]
    fn loop_uses_stop_at_preheader() {
        let mut s = Shader::new(true);
        let x = input(&mut s, 0, true);
        let (pre, head, exit) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
        let cond = s.m.bool(false);
        s.m.terminate(s.entry, Term::Br(pre));
        s.m.terminate(pre, Term::Br(head));
        s.m.bin(head, Bin::Xor, x, x);
        s.m.terminate(head, Term::CondBr(cond, head, exit));
        s.m.terminate(exit, Term::Ret);
        assert!(s.m.sink_stage_inputs());
        assert_eq!(s.m.blocks[pre].body, [id(x)]);
    }

    #[test]
    fn phi_use_is_on_the_predecessor_edge() {
        let mut s = Shader::new(true);
        let x = input(&mut s, 0, false);
        let (arm, join) = (s.m.new_block(), s.m.new_block());
        let z = s.m.f32(0);
        let cond = s.m.bool(true);
        s.m.terminate(s.entry, Term::CondBr(cond, arm, join));
        let other = s.m.bin(arm, Bin::Add, z, z);
        s.m.terminate(arm, Term::Br(join));
        let phi = s.m.phi(join, s.t.f32);
        s.m.set_phi(phi, vec![(x, arm), (z, s.entry)]);
        s.m.terminate(join, Term::Ret);
        assert!(s.m.sink_stage_inputs());
        assert_eq!(s.m.blocks[arm].body, [id(other), id(x)]);
        assert!(s.m.blocks[join].body.is_empty());
    }

    #[test]
    fn reconverging_cast_and_phi_keep_cross_lane_inputs_out_of_the_arm() {
        for (name, code) in [
            ("unary.f32", 83),
            ("unary.f32", 86),
            ("sample.f32", 60),
            ("quadReadLaneAt.f32", 122),
            ("waveReadLaneFirst.f32", 118),
        ] {
            let mut s = Shader::new(true);
            let x = input(&mut s, 0, true);
            let f = s.m.cast(s.entry, Cast::Bitcast, x, s.t.f32);
            let (arm, join) = (s.m.new_block(), s.m.new_block());
            let cond = s.m.bool(true);
            let z = s.m.f32(0);
            s.m.terminate(s.entry, Term::CondBr(cond, arm, join));
            let scaled = s.m.bin(arm, Bin::Mul, f, f);
            s.m.terminate(arm, Term::Br(join));
            let phi = s.m.phi(join, s.t.f32);
            s.m.set_phi(phi, vec![(scaled, arm), (z, s.entry)]);
            // Only the opcode and operand graph matter in this IR test.
            s.op(join, name, Attr::ReadNone, s.t.f32, code, &[phi]);
            s.m.terminate(join, Term::Ret);
            assert!(!s.m.sink_stage_inputs(), "{name} {code}");
            assert_eq!(s.m.blocks[s.entry].body, [id(x), id(f)]);
        }
    }

    #[test]
    fn dynamic_rows_and_vertices_and_unproven_calls_stay_put() {
        let mut s = Shader::new(false);
        let z = s.m.i32(0);
        let col = s.m.i8(0);
        let index = s.m.bin(s.entry, Bin::Add, z, z);
        let exit = s.m.new_block();
        for (row, vertex, code) in [(index, z, 4), (z, index, 4), (z, z, 42)] {
            let v = s.op(
                s.entry,
                "loadInput.f32",
                Attr::ReadNone,
                s.t.f32,
                code,
                &[z, row, col, vertex],
            );
            s.m.bin(exit, Bin::Mul, v, v);
        }
        let v = s.op(
            s.entry,
            "loadInput.i32",
            Attr::ReadOnly,
            s.t.i32,
            4,
            &[z, z, col, z],
        );
        s.m.bin(exit, Bin::Add, v, v);
        s.m.terminate(s.entry, Term::Br(exit));
        s.m.terminate(exit, Term::Ret);
        let before = s.m.blocks[s.entry].body.clone();
        assert!(!s.m.sink_stage_inputs());
        assert_eq!(s.m.blocks[s.entry].body, before);
    }

    #[test]
    fn split_only_after_a_slow_read_at_a_required_loop_free_block() {
        let mut s = Shader::new(true);
        let x = input(&mut s, 0, false);
        let (mid, late, arm, join) = (
            s.m.new_block(),
            s.m.new_block(),
            s.m.new_block(),
            s.m.new_block(),
        );
        let early = s.m.bin(s.entry, Bin::Add, x, x);
        s.m.terminate(s.entry, Term::Br(mid));
        s.op(mid, "textureLoad.f32", Attr::ReadOnly, s.t.f32, 66, &[]);
        s.m.terminate(mid, Term::Br(late));
        let c = s.m.bool(true);
        s.m.terminate(late, Term::CondBr(c, arm, join));
        let y = s.m.bin(arm, Bin::Mul, x, x);
        s.m.terminate(arm, Term::Br(join));
        let p = s.m.phi(join, s.t.f32);
        s.m.set_phi(p, vec![(x, late), (y, arm)]);
        s.op(join, "unary.f32", Attr::ReadNone, s.t.f32, 85, &[p]);
        s.m.terminate(join, Term::Ret);
        assert!(s.m.sink_stage_inputs());
        assert_eq!(s.m.blocks[s.entry].body, [id(x), id(early)]);
        let copy = s.m.blocks[late].body[0];
        assert_ne!(copy, id(x));
        assert!(s.m.constant_input(copy));
        assert!(
            matches!(s.m.op_of(y),Some(Op::Bin(_,V::Inst(a),V::Inst(b),_)) if *a==copy && *b==copy)
        );
        assert_eq!(
            s.m.phi_incoming(p).unwrap(),
            [(V::Inst(copy), late), (y, arm)]
        );
    }

    #[test]
    fn discard_is_a_helper_boundary_even_without_a_branch() {
        let mut s = Shader::new(true);
        let x = input(&mut s, 0, false);
        let c = s.m.bool(false);
        let kill = s.op(s.entry, "discard", Attr::NoUnwind, s.t.void, 82, &[c]);
        let exit = s.m.new_block();
        s.m.terminate(s.entry, Term::Br(exit));
        s.op(exit, "unary.f32", Attr::ReadNone, s.t.f32, 85, &[x]);
        s.m.terminate(exit, Term::Ret);
        assert!(!s.m.sink_stage_inputs());
        assert_eq!(s.m.blocks[s.entry].body, [id(x), id(kill)]);
    }

    #[test]
    fn only_a_required_join_can_take_a_derivative_source() {
        for early_return in [true, false] {
            let mut s = Shader::new(true);
            let x = input(&mut s, 0, false);
            let bits = s.m.cast(s.entry, Cast::Bitcast, x, s.t.i32);
            let (arm, join) = (s.m.new_block(), s.m.new_block());
            let c = s.m.bool(false);
            s.m.terminate(s.entry, Term::CondBr(c, arm, join));
            s.m.terminate(
                arm,
                if early_return {
                    Term::Ret
                } else {
                    Term::Br(join)
                },
            );
            let f = s.m.cast(join, Cast::Bitcast, bits, s.t.f32);
            s.op(join, "unary.f32", Attr::ReadNone, s.t.f32, 83, &[f]);
            s.m.terminate(join, Term::Ret);
            assert_eq!(s.m.sink_stage_inputs(), !early_return);
            let dst = if early_return { s.entry } else { join };
            assert_eq!(&s.m.blocks[dst].body[..2], &[id(x), id(bits)]);
        }
    }

    #[test]
    fn a_backedge_carries_helper_demand_to_a_branch_before_the_loop() {
        let mut s = Shader::new(true);
        let x = input(&mut s, 0, false);
        let (arm, head, exit) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
        let c = s.m.bool(false);
        let z = s.m.f32(0);
        s.m.terminate(s.entry, Term::CondBr(c, arm, head));
        let y = s.m.bin(arm, Bin::Mul, x, x);
        s.m.terminate(arm, Term::Br(head));
        let a = s.m.phi(head, s.t.f32);
        let b = s.m.phi(head, s.t.f32);
        s.m.set_phi(a, vec![(z, s.entry), (y, arm), (b, head)]);
        s.m.set_phi(b, vec![(z, s.entry), (z, arm), (a, head)]);
        s.m.terminate(head, Term::CondBr(c, head, exit));
        s.op(exit, "unary.f32", Attr::ReadNone, s.t.f32, 85, &[b]);
        s.m.terminate(exit, Term::Ret);
        assert!(!s.m.sink_stage_inputs());
        assert_eq!(s.m.blocks[s.entry].body, [id(x)]);
    }

    #[cfg(windows)]
    #[test]
    fn validator_accepts_conditional_float_and_integer_loads_and_a_derivative_at_the_join() {
        use crate::emit::{container::SigElement, validator::Validator};
        let Some(path) = Validator::default_path() else {
            return;
        };
        let mut validator = Validator::load(Some(&path)).unwrap();
        let mut s = Shader::new(true);
        let el = |row, comp, interp| SigElement {
            name: ["SEED", "UV", "FLAGS"][row as usize].into(),
            index: 0,
            kind: 0,
            comp,
            interp,
            row: Some(row),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        };
        s.inputs = vec![el(0, 9, 2), el(1, 9, 2), el(2, 5, 1)];
        s.outputs = vec![SigElement {
            name: "SV_Target".into(),
            kind: 16,
            ..el(0, 9, 0)
        }];
        let seed = input(&mut s, 0, false);
        let x = input(&mut s, 1, false);
        let n = input(&mut s, 2, true);
        let zero = s.m.f32(0);
        let cond = s.m.cmp(s.entry, pred::OGT, seed, zero);
        let (arm, join) = (s.m.new_block(), s.m.new_block());
        s.m.terminate(s.entry, Term::CondBr(cond, arm, join));
        let y = s.m.cast(arm, Cast::UiToFp, n, s.t.f32);
        let product = s.m.bin(arm, Bin::Mul, x, y);
        s.m.terminate(arm, Term::Br(join));
        let p = s.m.phi(join, s.t.f32);
        s.m.set_phi(p, vec![(zero, s.entry), (product, arm)]);
        let dx = s.op(join, "unary.f32", Attr::ReadNone, s.t.f32, 85, &[seed]);
        let result = s.m.bin(join, Bin::Add, dx, p);
        let z = s.m.i32(0);
        let col = s.m.i8(0);
        s.op(
            join,
            "storeOutput.f32",
            Attr::NoUnwind,
            s.t.void,
            5,
            &[z, z, col, result],
        );
        s.m.terminate(join, Term::Ret);
        assert!(s.m.sink_stage_inputs());
        let mut dxil = s.finish_with(|s| {
            let body = &s.m.blocks[arm].body;
            assert!(body.contains(&id(x)) && body.contains(&id(n)));
            assert!(s.m.blocks[join].body.contains(&id(dx)));
        });
        validator.validate(&mut dxil).unwrap();
    }
}
