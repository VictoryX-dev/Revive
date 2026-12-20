//! Radeon driver branch workarounds: branches on plain (not negated)
//! conditions in every AMD program, and one fold for a skinning program.
//! Adapted from `skuza-oss/vodka` / `VGLALALA/vodka-rdna` (GPL-3.0-or-later);
//! the rewrite for every AMD program from `skuza-oss/vodka` 6c80430 and
//! b58628c (silverspell03's #3969). WARP and other vendors keep their usual
//! control flow, including divergent-loop handle lifetimes.

use super::{Module, Op, Term, V, pred};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum AmdBranches {
    Off,
    /// [`Module::branch_on_plain_conditions`].
    Plain,
    Skinning,
}

/// The shadow classifier, the program the plain-branch rewrite was first made for.
const CLASSIFIER: u64 = 0x9991e29feaa26e3e;
/// The skinning program of [`Module::fold_ped_search`].
const SKINNING: u64 = 0xdd24ff46af3ae6ee;

impl AmdBranches {
    /// The workaround for program `hash` on an AMD host (`amd`) or another; `everywhere`
    /// is [`plain_branches_everywhere`] (false: only the classifier branches on plain
    /// conditions, as before).
    pub(super) fn for_shader(amd: bool, hash: u64, everywhere: bool) -> Self {
        match (amd, hash) {
            (true, SKINNING) => Self::Skinning,
            (true, CLASSIFIER) => Self::Plain,
            (true, _) if everywhere => Self::Plain,
            _ => Self::Off,
        }
    }
}

/// Whether `VICTORYX_AMD_PLAIN_BRANCHES` is `all` (the default) rather than
/// `classifier`: every AMD program branches on plain conditions, not only the shadow
/// classifier. AMD's RDNA compiler (`amdxc64.dll`) was seen taking the wrong side of
/// `br i1 (xor i1 c, true)` in the classifier (lost direct light) and in the terrain
/// tessellation's chunk-evaluation compute programs (black terrain, stretched ground;
/// VODKA #3969). Exchanging the branch's two destinations instead of negating its
/// condition is the same program, so no picture changes but where the driver erred;
/// VODKA found 9 of 25,904 AMD translations change. Part of the shader cache's key
/// (`crate::SWITCHES`). `classifier` gives the old scope, for comparison.
pub(crate) fn plain_branches_everywhere() -> bool {
    static ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ALL.get_or_init(|| {
        !std::env::var_os("VICTORYX_AMD_PLAIN_BRANCHES")
            .is_some_and(|v| v.to_string_lossy().trim().eq_ignore_ascii_case("classifier"))
    })
}

impl Module {
    /// The shadow classifier (`9991e29feaa26e3e`) loses direct light on AMD
    /// drivers when a branch consumes `xor i1 c, true` (and so do other programs,
    /// [`plain_branches_everywhere`]). Keep the edges and phi predecessors
    /// identical by exchanging the destinations once per negation.
    pub(super) fn branch_on_plain_conditions(&mut self) -> bool {
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(mut c, mut t, mut f)) = self.blocks[b].term else {
                continue;
            };
            if t == f {
                continue;
            }
            // At most 64 negations a branch: an unreachable block can define a value
            // through itself (`x = xor x, true`), and an unbounded walk would never end,
            // stalling the translation (a first-draw freeze) instead of finishing it.
            for _ in 0..64 {
                let Some(inner) = self.bool_not(c) else { break };
                c = inner;
                std::mem::swap(&mut t, &mut f);
                changed = true;
            }
            self.blocks[b].term = Some(Term::CondBr(c, t, f));
        }
        changed
    }

    /// After the main rounds: fusing diamonds and the late merges can leave a branch on a
    /// fresh negation, so the rewrite runs once more, before dead code goes (which then
    /// drops the `xor`). Only with [`plain_branches_everywhere`], so `classifier` keeps the
    /// old emission.
    pub(super) fn plain_branches_late(&mut self, branches: AmdBranches, everywhere: bool) {
        if branches == AmdBranches::Plain && everywhere {
            self.branch_on_plain_conditions();
        }
    }

    /// RDNA 3/4 can take the wrong side of a repeated count test after a
    /// record search (`dd24ff46af3ae6ee`). A record other than -1 proves the
    /// first search ran. Fold only the repeated branch. Keeping the skip edge
    /// into the join is important: otherwise REUSE can share a handle from
    /// inside the divergent search loop with code after it, losing lanes on
    /// some compilers.
    pub(super) fn fold_ped_search(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let compare = |test: V, k: u32| {
            let V::Inst(i) = test else { return None };
            let Op::Cmp(op, a, b) = self.insts[i as usize].op else {
                return None;
            };
            if !matches!(op, pred::EQ | pred::NE) {
                return None;
            }
            let constant = Some((32, u64::from(k)));
            if self.int_k(a) == constant {
                Some((b, op == pred::EQ))
            } else if self.int_k(b) == constant {
                Some((a, op == pred::EQ))
            } else {
                None
            }
        };
        for &join in &tree.order {
            let Some(Term::CondBr(test, yes, no)) = self.blocks[join].term else {
                continue;
            };
            let Some((V::Inst(phi), equal)) = compare(test, u32::MAX) else {
                continue;
            };
            let found = if equal { no } else { yes };
            if yes == no
                || found == 0
                || tree.preds[found][..] != [join]
                || !self.blocks[join].phis.contains(&phi)
            {
                continue;
            }
            let Op::Phi(incoming) = &self.insts[phi as usize].op else {
                continue;
            };
            let missing = |v| self.int_k(v) == Some((32, u64::from(u32::MAX)));
            if !incoming.iter().any(|&(v, _)| missing(v))
                || incoming.len() != tree.preds[join].len()
                || incoming
                    .iter()
                    .any(|&(_, from)| !tree.preds[join].contains(&from))
                || tree.preds[join]
                    .iter()
                    .any(|p| !incoming.iter().any(|(_, from)| from == p))
            {
                continue;
            }
            // Every incoming edge that could give a record must be on the
            // non-empty side of the same count test. Search its dominators.
            let Some(mut arm) = incoming
                .iter()
                .filter_map(|&(v, from)| (!missing(v)).then_some(from))
                .reduce(|a, b| tree.common(a, b))
            else {
                continue;
            };
            while arm != 0 {
                if let [first] = tree.preds[arm][..]
                    && Self::dominates(&tree.idom, first, join)
                    && !Self::dominates(&tree.idom, arm, join)
                    && let Some(Term::CondBr(c, t, f)) = self.blocks[first].term
                    && t != f
                    && let Some((V::Inst(_), empty)) = compare(c, 0)
                    && arm == (if empty { f } else { t })
                    && let Some((again, t, f)) =
                        tree.order.iter().find_map(|&b| match self.blocks[b].term {
                            Some(Term::CondBr(test, t, f))
                                if test == c && t != f && Self::dominates(&tree.idom, found, b) =>
                            {
                                Some((b, t, f))
                            }
                            _ => None,
                        })
                {
                    let known = self.bool(!empty);
                    self.blocks[again].term = Some(Term::CondBr(known, t, f));
                    return true;
                }
                arm = tree.idom[arm];
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::super::{FACTS, FOLD};
    use super::*;
    use crate::emit::bitcode::{Attr, Bin};

    /// The shape of dd24ff46af3ae6ee's two record searches, cut down: `count == 0` skips
    /// the first search with "not found" (-1), the join of that with what it found is asked
    /// whether it is -1, and the "found" side tests `count == 0` again (or, without
    /// `second_on_same_test`, another value). Returns the module and the blocks (skip, body,
    /// work, exit).
    fn searches(second_on_same_test: bool) -> (Module, [usize; 4]) {
        let mut m = Module::default();
        let i32t = m.int(32);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let tid_fn = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let void_ty = m.void();
        let barrier_ty = m.func_ty(void_ty, vec![i32t, i32t]);
        let barrier_fn = m.function("dx.op.barrier", barrier_ty, Some(Attr::NoUnwind), false);
        let [entry, skip, search, join, body, skip2, work, exit] = [(); 8].map(|_| m.new_block());
        let (op_tid, op_bar, zero, one, seven, none) = (
            m.i32(93),
            m.i32(80),
            m.i32(0),
            m.i32(1),
            m.i32(7),
            m.i32(u32::MAX),
        );
        let count = m.call(entry, tid_fn, vec![op_tid, zero]);
        let empty = m.cmp(entry, pred::EQ, count, zero);
        m.terminate(entry, Term::CondBr(empty, skip, search));
        m.terminate(skip, Term::Br(join));
        let found = m.bin(search, Bin::Add, count, one);
        m.terminate(search, Term::Br(join));
        let record = m.phi(join, i32t);
        m.set_phi(record, vec![(none, skip), (found, search)]);
        let some = m.cmp(join, pred::NE, none, record);
        m.terminate(join, Term::CondBr(some, body, exit));
        let again = if second_on_same_test {
            empty
        } else {
            m.cmp(body, pred::EQ, count, seven)
        };
        m.bin(body, Bin::Add, record, one);
        m.terminate(body, Term::CondBr(again, skip2, work));
        m.terminate(skip2, Term::Br(exit));
        m.call(work, barrier_fn, vec![op_bar, one]);
        m.terminate(work, Term::Br(exit));
        m.terminate(exit, Term::Ret);
        (m, [skip, body, work, exit])
    }

    /// `searches(second_on_same_test)` optimised as on an AMD host or another.
    fn optimised(second_on_same_test: bool, amd: bool) -> (Module, [usize; 4]) {
        let (mut m, blocks) = searches(second_on_same_test);
        m.optimise_with_branches(
            FOLD | FACTS,
            AmdBranches::for_shader(amd, 0xdd24ff46af3ae6ee, true),
        );
        (m, blocks)
    }

    #[test]
    fn a_test_made_again_behind_a_not_found_join_is_folded_on_amd() {
        let (m, [skip, body, work, exit]) = optimised(true, true);
        let (orig, _) = searches(true);
        let Some(Term::Br(join)) = orig.blocks[skip].term else {
            unreachable!()
        };
        assert!(
            matches!(m.blocks[skip].term, Some(Term::Br(to)) if to == join),
            "the skip still joins the record search"
        );
        // `body` branches unconditionally to `work` (or `simplify_cfg` merges `work` into `body`).
        let reached = m.reached();
        let barriers: Vec<_> = m
            .blocks
            .iter()
            .enumerate()
            .filter(|(b, _)| reached[*b])
            .flat_map(|(b, block)| block.body.iter().map(move |&i| (b, i)))
            .filter_map(|(b, i)| match m.insts[i as usize].op {
                Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.barrier" => Some(b),
                _ => None,
            })
            .collect();
        assert!(barriers == [work] || barriers == [body], "barriers={barriers:?}");
        assert!(
            matches!(m.blocks[body].term, Some(Term::Br(to)) if to == work || to == exit),
            "body term={:?}",
            m.blocks[body].term
        );
    }

    #[test]
    fn other_hosts_keep_the_test_made_again() {
        let (m, [_, body, ..]) = optimised(true, false);
        assert!(matches!(m.blocks[body].term, Some(Term::CondBr(..))));
    }

    #[test]
    fn a_not_found_join_without_a_test_made_again_is_left_alone() {
        let (m, [skip, body, ..]) = optimised(false, true);
        let (unchanged, _) = searches(false);
        assert!(matches!(
            (m.blocks[skip].term, unchanged.blocks[skip].term),
            (Some(Term::Br(a)), Some(Term::Br(b))) if a == b
        ));
        assert!(matches!(m.blocks[body].term, Some(Term::CondBr(..))));
    }

    #[test]
    fn workarounds_are_scoped_to_the_vendor_and_program() {
        use AmdBranches::{Off, Plain, Skinning};
        // (hash, with VICTORYX_AMD_PLAIN_BRANCHES=all, with =classifier)
        for (hash, all, classifier) in [
            (0x9991e29feaa26e3e, Plain, Plain),
            (0xdd24ff46af3ae6ee, Skinning, Skinning),
            (0x67353810417f6c19, Plain, Off),
            (0, Plain, Off),
        ] {
            assert_eq!(AmdBranches::for_shader(true, hash, true), all);
            assert_eq!(AmdBranches::for_shader(true, hash, false), classifier);
            assert_eq!(AmdBranches::for_shader(false, hash, true), Off);
            assert_eq!(AmdBranches::for_shader(false, hash, false), Off);
        }
    }

    #[test]
    fn the_amd_branch_scope_keys_the_shader_cache() {
        assert!(crate::SWITCHES.contains(&"VICTORYX_AMD_PLAIN_BRANCHES"));
    }

    /// A branch on 65 negations of a condition (as a value defined through itself in an
    /// unreachable block would give without end): one pass strips 64, the next the last.
    #[test]
    fn the_plain_branch_walk_stops_after_64_negations() {
        let (mut m, _) = searches(true);
        let Some(Term::CondBr(c, t, f)) = m.term(0) else { unreachable!() };
        let yes = m.bool(true);
        let first = m.bin(0, Bin::Xor, c, yes);
        let outer = (0..64).fold(first, |v, _| m.bin(0, Bin::Xor, v, yes));
        m.blocks[0].term = Some(Term::CondBr(outer, t, f));
        assert!(m.branch_on_plain_conditions());
        // 64 exchanges leave the destinations as they were, on the innermost negation
        assert!(matches!(m.term(0), Some(Term::CondBr(v, a, b)) if (v, a, b) == (first, t, f)));
        assert!(m.branch_on_plain_conditions());
        assert!(matches!(m.term(0), Some(Term::CondBr(v, a, b)) if (v, a, b) == (c, f, t)));
        assert!(!m.branch_on_plain_conditions());
    }

    /// A negation a late merge leaves is undone by the late pass for every AMD program
    /// with `all`, and left alone otherwise (old emission).
    #[test]
    fn the_late_pass_undoes_a_late_negation_only_when_asked() {
        for (mode, everywhere, undone) in [
            (AmdBranches::Plain, true, true),
            (AmdBranches::Plain, false, false),
            (AmdBranches::Off, true, false),
            (AmdBranches::Skinning, true, false),
        ] {
            let (mut m, _) = searches(true);
            let Some(Term::CondBr(c, t, f)) = m.term(0) else { unreachable!() };
            let yes = m.bool(true);
            let not = m.bin(0, Bin::Xor, c, yes);
            m.blocks[0].term = Some(Term::CondBr(not, t, f));
            m.plain_branches_late(mode, everywhere);
            let expected = if undone { (c, f, t) } else { (not, t, f) };
            assert!(
                matches!(m.term(0), Some(Term::CondBr(v, a, b)) if (v, a, b) == expected),
                "{mode:?} everywhere={everywhere}"
            );
            m.drop_dead();
            let V::Inst(id) = not else { unreachable!() };
            assert_eq!(m.blocks[0].body.contains(&id), !undone, "{mode:?} everywhere={everywhere}: the xor");
        }
    }

    #[test]
    fn classifier_exchanges_targets_and_preserves_the_loop_phi() {
        let mut m = Module::default();
        let [entry, head, end] = [(); 3].map(|_| m.new_block());
        let i1 = m.int(1);
        let cond = m.phi(head, i1);
        let yes = m.bool(true);
        m.terminate(entry, Term::Br(head));
        let not = m.bin(head, Bin::Xor, yes, cond);
        m.set_phi(cond, vec![(yes, entry), (not, head)]);
        m.terminate(head, Term::CondBr(not, head, end));
        m.terminate(end, Term::Ret);
        assert!(m.branch_on_plain_conditions());
        assert!(
            matches!(m.term(head), Some(Term::CondBr(c, t, f)) if (c, t, f) == (cond, end, head))
        );
        assert!(!m.branch_on_plain_conditions());
        let V::Inst(p) = cond else { unreachable!() };
        assert!(
            matches!(&m.insts[p as usize].op, Op::Phi(inc) if inc.as_slice() == [(yes, entry), (not, head)])
        );
    }

    #[test]
    fn an_empty_search_that_can_still_supply_a_record_keeps_the_count_test() {
        let (mut m, [skip, body, ..]) = searches(true);
        let Some(Term::Br(join)) = m.term(skip) else {
            unreachable!()
        };
        let extra = m.new_block();
        let zero = m.i32(0);
        let one = m.i32(1);
        let Op::Phi(ref mut incoming) = m.insts[m.blocks[join].phis[0] as usize].op else {
            unreachable!()
        };
        incoming.push((one, extra));
        let gate = m.cmp(skip, pred::EQ, zero, one);
        m.blocks[skip].term = Some(Term::CondBr(gate, join, extra));
        m.terminate(extra, Term::Br(join));

        let Some(Term::CondBr(before, ..)) = m.term(body) else {
            unreachable!()
        };
        assert!(!m.fold_ped_search());
        assert!(matches!(m.term(body), Some(Term::CondBr(after, ..)) if after == before));
    }

    #[test]
    fn the_fold_preserves_exit_phis_and_join_values_used_after_the_search() {
        let (mut m, [skip, _, _, exit]) = searches(true);
        let Some(Term::Br(join)) = m.term(skip) else {
            unreachable!()
        };
        let i32t = m.int(32);
        let z = m.i32(0);
        let p = m.phi(exit, i32t);
        let tree = m.dominator_tree();
        let expected: Vec<_> = tree.preds[exit].iter().map(|&from| (z, from)).collect();
        m.set_phi(p, expected.clone());
        let record = V::Inst(m.blocks[join].phis[0]);
        let one = m.i32(1);
        let sum = m.bin(exit, Bin::Add, record, one);
        assert!(m.fold_ped_search());
        assert!(matches!(m.term(skip), Some(Term::Br(b)) if b == join));
        let V::Inst(phi) = p else { unreachable!() };
        let Op::Phi(incoming) = &m.insts[phi as usize].op else {
            unreachable!()
        };
        assert_eq!(incoming, &expected);
        let V::Inst(add) = sum else { unreachable!() };
        assert!(matches!(
            m.insts[add as usize].op,
            Op::Bin(Bin::Add, v, _, _) if v == record
        ));
    }
}
