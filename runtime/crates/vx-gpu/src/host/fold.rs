//! Fewer lists of ours per title submission (`REVIVE_FOLD_PRELUDES`) and
//! fewer fence signals (`REVIVE_GROUP_MARK_REUSE`): the planning, kept
//! free of D3D12 so it can be tested.
//!
//! With the fold, the work that went into a list of ours ahead of each title
//! list (the title's waits recorded again for a list submitted again, the
//! fills done on the card) is collected while title lists are not sent
//! (given back, elided as empty, or folded) and recorded into one list of
//! ours ahead of the next title list that is sent, or ahead of a list that
//! ends a fence group, or behind the last list. A title list that holds
//! nothing but title barrier calls is not sent: its barriers are recorded
//! at its place into that list of ours, where the list shares one with
//! other work of the same fence group. The card runs the same barriers,
//! copies and waits in the same order; only exact duplicates are dropped
//! (a full global barrier right behind another).
//!
//! Ported from `skuza-oss/vodka` (`crates/larp-gpu/src/host.rs`
//! `PreludeWork`, `queue_prelude`, `queue_barriers`, `can_fold_here`,
//! `plan_group_actions`; GPL-3.0-or-later), its default path only: nothing
//! is appended to a title list.

/// What a host list holds since it was opened (`HostList::work`): nothing
/// that runs.
pub(crate) const LIST_EMPTY: u8 = 0;
/// Title barrier calls only (`HostList::note_barriers`).
pub(crate) const LIST_BARRIERS: u8 = 1;
/// A command of another kind (`HostList::flush_pending_barriers`).
pub(crate) const LIST_COMMANDS: u8 = 2;

/// Work for the list of ours ahead of a title list, in order.
pub(crate) enum PreludeWork<T> {
    /// The title's wait for earlier work, recorded again
    /// (`crate::barriers::sync_on`).
    Sync,
    /// Fills done on the card (`HostList::prelude_fills`).
    Fills(Vec<T>),
    /// The barrier calls of title lists that held nothing else.
    TitleBarriers(Vec<crate::barriers::Batch>),
}

/// Whether `work` ends in a full global barrier: one more right behind it
/// does nothing.
pub(crate) fn ends_in_full_wait<T>(work: &[PreludeWork<T>]) -> bool {
    match work.last() {
        Some(PreludeWork::Sync) => true,
        Some(PreludeWork::TitleBarriers(batches)) => {
            batches.last().is_some_and(crate::barriers::Batch::full)
        }
        _ => false,
    }
}

/// A run's prelude work joins `work`: its wait recorded again (`sync`),
/// unless `work` already ends in a full wait, then its fills, joined to
/// fills right before them. A full wait between fills stays between them.
pub(crate) fn queue_prelude<T>(work: &mut Vec<PreludeWork<T>>, sync: bool, mut fills: Vec<T>) {
    if sync && !ends_in_full_wait(work) {
        work.push(PreludeWork::Sync);
    }
    if !fills.is_empty() {
        if let Some(PreludeWork::Fills(queued)) = work.last_mut() {
            queued.append(&mut fills);
        } else {
            work.push(PreludeWork::Fills(fills));
        }
    }
}

/// A folded list's barrier calls join `work`, in order; empty batches are
/// discarded without breaking adjacency tracking, and a full global barrier
/// right behind another full one is dropped.
pub(crate) fn queue_prelude_barriers<T>(
    work: &mut Vec<PreludeWork<T>>,
    batches: Vec<crate::barriers::Batch>,
) {
    let mut previous_full = ends_in_full_wait(work);
    let keep = |batch: &crate::barriers::Batch| {
        if batch.is_empty() {
            return false;
        }
        let full = batch.full();
        !(std::mem::replace(&mut previous_full, full) && full)
    };
    if let Some(PreludeWork::TitleBarriers(queued)) = work.last_mut() {
        queued.extend(batches.into_iter().filter(keep));
    } else {
        let mut batches = batches;
        batches.retain(keep);
        if !batches.is_empty() {
            work.push(PreludeWork::TitleBarriers(batches));
        }
    }
}

/// What the fold looks at of the run after a barrier-only one.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct NextRun {
    /// Its [`LIST_EMPTY`], [`LIST_BARRIERS`] or [`LIST_COMMANDS`].
    pub(crate) work: u8,
    /// Its wait recorded again goes ahead of it.
    pub(crate) sync: bool,
    /// It has fills done on the card.
    pub(crate) fills: bool,
}

/// Look through runs that contribute neither a GPU list nor a prelude.
/// A write mark always stops the lookahead, even on an empty run.
pub(crate) fn next_work(runs: impl Iterator<Item = (NextRun, bool, bool)>) -> Option<NextRun> {
    for (run, skipped, write_mark) in runs {
        if run.sync || run.fills || !skipped {
            return Some(run);
        }
        if write_mark {
            break;
        }
    }
    None
}

/// Whether a barrier-only run's barriers would share a list of ours with
/// other work of the same fence group: work already collected, or (unless
/// the run ends a group) a next run, not given back, that is barrier-only
/// too, or has a wait recorded again or fills. Otherwise the list is sent as
/// it is: folding it would only swap a title list for one of ours.
pub(crate) fn can_fold_here(
    has_prelude: bool,
    write_mark: bool,
    next: impl FnOnce() -> Option<NextRun>,
) -> bool {
    has_prelude
        || (!write_mark
            && next().is_some_and(|next| next.work == LIST_BARRIERS || next.sync || next.fills))
}

/// One run of a submission with the fold on, as the planning sees it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RunFacts {
    /// A list given back with nothing recorded since: not run.
    pub(crate) released: bool,
    /// It holds title barrier calls only (`HostList::barriers_only`).
    pub(crate) barriers_only: bool,
    /// It holds nothing that runs and is not sent
    /// (`should_elide_untouched`).
    pub(crate) elide: bool,
    /// It ends at a bottom-of-pipe value write: its group ends behind it.
    pub(crate) write_mark: bool,
}

/// What the submission does for one run with the fold on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RunAction {
    /// Its barriers go into the prelude work; the list is not sent.
    pub(crate) folded: bool,
    /// The title list is sent.
    pub(crate) send: bool,
    /// The work collected so far is recorded into a list of ours ahead of
    /// it: it is sent, or ends a fence group (no work crosses a group's end).
    pub(crate) flush: bool,
}

/// The run's [`RunAction`]: folded only if not given back, barrier-only and
/// sharing ([`can_fold_here`], asked only then).
pub(crate) fn plan_run(facts: RunFacts, can_fold: impl FnOnce() -> bool) -> RunAction {
    let folded = !facts.released && facts.barriers_only && can_fold();
    let send = !facts.released && !folded && !facts.elide;
    RunAction {
        folded,
        send,
        flush: send || facts.write_mark,
    }
}

/// Index of a standalone barrier that could share a later copy-back list.
/// A flush replaces the previous candidate. A mark always clears it, even
/// when attached to a skipped list. Unsent runs preserve adjacency.
pub(crate) fn tail_barrier(
    previous: Option<usize>,
    index: usize,
    facts: RunFacts,
    action: RunAction,
) -> Option<usize> {
    if action.flush {
        (action.send && facts.barriers_only && !facts.write_mark).then_some(index)
    } else {
        previous
    }
}

/// A tail of waits and barriers needs no extra lifetime management. Fills
/// stay on the normal pooled list, which owns their source shadows.
pub(crate) fn can_prefix_copy<T>(work: &[PreludeWork<T>]) -> bool {
    !work.iter().any(|op| matches!(op, PreludeWork::Fills(_)))
}

/// Whether the fold may run for a submission: a title submission sent
/// ahead, every run's list of the kind of the queue's lists of ours, no
/// list twice, and nothing that looks at every list on its own (device
/// removed data, captures, pass recordings).
pub(crate) fn fold_submission(
    switch: bool,
    own: bool,
    late: bool,
    same_kind: bool,
    unique: bool,
    watched: bool,
) -> bool {
    switch && !own && late && same_kind && unique && !watched
}

/// Whether no item of `items` comes twice.
pub(crate) fn all_unique(items: impl Iterator<Item = usize>) -> bool {
    let mut seen: Vec<usize> = items.collect();
    let n = seen.len();
    seen.sort_unstable();
    seen.dedup();
    seen.len() == n
}

/// One group end of [`crate::host::Host`]'s `send_groups`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum GroupAction {
    /// Send `lists[start..end]` and signal a new fence value.
    ExecuteAndSignal(usize, usize),
    /// No list since the last group end: its fence value is this one's
    /// (`REVIVE_GROUP_MARK_REUSE`).
    ReusePreviousMark,
    /// No list ahead of the first group end: signal the queue as it is.
    SignalEmpty,
}

/// The sends and signals for the group ends `ends`. With `reuse`, a group
/// end with no list since the last one takes that one's fence value instead
/// of a signal of its own: the card reaches both at the same point. `ends`
/// do not go down.
pub(crate) fn plan_group_actions(
    ends: &[usize],
    reuse: bool,
) -> impl Iterator<Item = GroupAction> + '_ {
    debug_assert!(
        ends.windows(2).all(|w| w[0] <= w[1]),
        "group ends go down: {ends:?}"
    );
    let mut start = 0;
    ends.iter().enumerate().map(move |(group, &end)| {
        if end > start {
            let action = GroupAction::ExecuteAndSignal(start, end);
            start = end;
            action
        } else if group != 0 && reuse {
            GroupAction::ReusePreviousMark
        } else {
            GroupAction::SignalEmpty
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::barriers::{Batch, FULL, Global};

    #[test]
    fn barrier_folding_requires_shared_work_in_the_same_fence_group() {
        let commands = || {
            Some(NextRun {
                work: LIST_COMMANDS,
                ..NextRun::default()
            })
        };
        let barriers = || {
            Some(NextRun {
                work: LIST_BARRIERS,
                ..NextRun::default()
            })
        };
        assert!(!can_fold_here(false, false, commands));
        assert!(!can_fold_here(false, false, || None));
        assert!(can_fold_here(false, false, barriers));
        assert!(can_fold_here(true, false, commands));
        assert!(can_fold_here(true, true, commands));
        assert!(!can_fold_here(false, true, barriers));
        assert!(can_fold_here(false, false, || Some(NextRun {
            work: LIST_COMMANDS,
            fills: true,
            sync: false
        })));
        assert!(can_fold_here(false, false, || Some(NextRun {
            work: LIST_EMPTY,
            sync: true,
            fills: false
        })));
    }

    #[test]
    fn folded_title_barriers_run_after_their_own_fills() {
        use PreludeWork::{Fills, TitleBarriers};

        let narrower = Global {
            sync: [0, 0],
            access: [0, 0],
        };
        let full = || Batch::new(&[FULL], &[]);
        let mut prelude = Vec::new();
        queue_prelude(&mut prelude, false, vec![1]);
        queue_prelude_barriers(&mut prelude, vec![full(), full()]);
        queue_prelude_barriers(&mut prelude, vec![Batch::new(&[narrower], &[]), full()]);
        queue_prelude(&mut prelude, true, vec![2]);
        queue_prelude_barriers(&mut prelude, vec![full()]);
        assert!(matches!(
            prelude.as_slice(),
            [Fills(first), TitleBarriers(global), Fills(second), TitleBarriers(tail)]
                if first == &[1] && second == &[2]
                    && global.iter().map(Batch::full).eq([true, false, true])
                    && tail.iter().map(Batch::full).eq([true])
        ));
    }

    #[test]
    fn folded_global_wait_shares_a_repeated_wait_only_when_adjacent() {
        use PreludeWork::{Fills, Sync, TitleBarriers};

        let mut prelude = Vec::new();
        queue_prelude(&mut prelude, true, vec![]);
        queue_prelude_barriers(&mut prelude, vec![Batch::new(&[FULL], &[])]);
        queue_prelude(&mut prelude, false, vec![1]);
        queue_prelude_barriers(&mut prelude, vec![Batch::new(&[FULL], &[])]);
        assert!(
            matches!(prelude.as_slice(), [Sync, Fills(fills), TitleBarriers(batches)]
            if fills == &[1] && batches.len() == 1 && batches[0].full())
        );
    }

    #[test]
    fn adjacent_preludes_preserve_wait_order() {
        use PreludeWork::{Fills, Sync};

        let mut prelude = Vec::new();
        queue_prelude(&mut prelude, true, vec![]);
        queue_prelude(&mut prelude, true, vec![1]);
        queue_prelude(&mut prelude, false, vec![2, 3]);
        queue_prelude(&mut prelude, true, vec![4]);
        assert!(
            matches!(prelude.as_slice(), [Sync, Fills(a), Sync, Fills(b)] if a == &[1, 2, 3] && b == &[4])
        );
    }

    #[test]
    fn a_wait_behind_folded_barriers_that_end_in_a_narrower_one_stays() {
        use PreludeWork::{Sync, TitleBarriers};

        let narrower = Global {
            sync: [0, 0],
            access: [0, 0],
        };
        let mut prelude: Vec<PreludeWork<u32>> = Vec::new();
        queue_prelude_barriers(
            &mut prelude,
            vec![Batch::new(&[FULL], &[]), Batch::new(&[narrower], &[])],
        );
        queue_prelude(&mut prelude, true, vec![]);
        assert!(matches!(prelude.as_slice(), [TitleBarriers(b), Sync] if b.len() == 2));
    }

    #[test]
    fn skipped_noop_lists_collapse_duplicate_write_marks_and_preserve_leading_signal() {
        assert_eq!(
            plan_group_actions(&[2, 2, 5, 5], true).collect::<Vec<_>>(),
            vec![
                GroupAction::ExecuteAndSignal(0, 2),
                GroupAction::ReusePreviousMark,
                GroupAction::ExecuteAndSignal(2, 5),
                GroupAction::ReusePreviousMark,
            ]
        );
        assert_eq!(
            plan_group_actions(&[0, 0, 3], true).collect::<Vec<_>>(),
            vec![
                GroupAction::SignalEmpty,
                GroupAction::ReusePreviousMark,
                GroupAction::ExecuteAndSignal(0, 3)
            ]
        );
        // Off: every group end signals, as before.
        assert_eq!(
            plan_group_actions(&[0, 2, 2], false)
                .collect::<Vec<_>>()
                .len(),
            3
        );
        assert!(plan_group_actions(&[2, 2], false).all(|a| a != GroupAction::ReusePreviousMark));
    }

    #[test]
    fn fold_requires_a_barrier_only_list_not_given_back_that_shares() {
        let barriers = RunFacts {
            barriers_only: true,
            ..RunFacts::default()
        };
        // Folded: not sent, its work flushed only where a group ends.
        assert_eq!(
            plan_run(barriers, || true),
            RunAction {
                folded: true,
                send: false,
                flush: false
            }
        );
        // Nothing to share with: sent as it is.
        assert_eq!(
            plan_run(barriers, || false),
            RunAction {
                folded: false,
                send: true,
                flush: true
            }
        );
        // Given back: never folded (its barriers must not run), never sent,
        // and the sharing is not even asked.
        let released = RunFacts {
            released: true,
            barriers_only: true,
            ..RunFacts::default()
        };
        assert_eq!(
            plan_run(released, || panic!("asked")),
            RunAction {
                folded: false,
                send: false,
                flush: false
            }
        );
        // Other work: sent, and not asked.
        assert_eq!(
            plan_run(RunFacts::default(), || panic!("asked")),
            RunAction {
                folded: false,
                send: true,
                flush: true
            }
        );
        // Empty: elided, its prelude work waits for the next list sent.
        let empty = RunFacts {
            elide: true,
            ..RunFacts::default()
        };
        assert_eq!(
            plan_run(empty, || panic!("asked")),
            RunAction {
                folded: false,
                send: false,
                flush: false
            }
        );
        // A group's end flushes even with the list not sent.
        let marked = RunFacts {
            released: true,
            write_mark: true,
            ..RunFacts::default()
        };
        assert_eq!(
            plan_run(marked, || true),
            RunAction {
                folded: false,
                send: false,
                flush: true
            }
        );
    }

    #[test]
    fn fold_runs_only_for_title_submissions_sent_ahead_of_one_kind_and_no_repeats() {
        assert!(fold_submission(true, false, true, true, true, false));
        assert!(!fold_submission(false, false, true, true, true, false));
        assert!(!fold_submission(true, true, true, true, true, false));
        assert!(!fold_submission(true, false, false, true, true, false));
        assert!(!fold_submission(true, false, true, false, true, false));
        assert!(!fold_submission(true, false, true, true, false, false));
        assert!(!fold_submission(true, false, true, true, true, true));
        assert!(all_unique([1usize, 5, 3].into_iter()));
        assert!(!all_unique([1usize, 5, 1].into_iter()));
        assert!(all_unique(std::iter::empty()));
    }

    /// A list sent in the model: ours (with its work, in order) or a title
    /// list (by run).
    #[derive(Debug, PartialEq, Eq)]
    enum Sent {
        Ours(Vec<String>),
        Title(usize),
    }

    /// A run of the model: its facts, whether its wait is recorded again,
    /// its fills, and its barrier calls (named).
    #[derive(Clone, Default)]
    struct Run {
        facts: RunFacts,
        sync: bool,
        fills: Vec<u32>,
        barriers: Vec<&'static str>,
    }

    /// A barrier call of the model: `full`, or a narrower global barrier
    /// named by one letter (its first sync word).
    fn batch(name: &str) -> Batch {
        if name == "full" {
            Batch::new(&[FULL], &[])
        } else {
            Batch::new(
                &[Global {
                    sync: [u32::from(name.as_bytes()[0]), 0],
                    access: [0, 0],
                }],
                &[],
            )
        }
    }

    fn names(work: &mut Vec<PreludeWork<u32>>) -> Vec<String> {
        work.drain(..)
            .flat_map(|w| match w {
                PreludeWork::Sync => vec!["sync".to_owned()],
                PreludeWork::Fills(f) => f.iter().map(|n| format!("fill {n}")).collect(),
                PreludeWork::TitleBarriers(b) => b
                    .iter()
                    .map(|b| {
                        if b.full() {
                            "full".to_owned()
                        } else {
                            char::from(b.globals()[0].sync[0] as u8).to_string()
                        }
                    })
                    .collect(),
            })
            .collect()
    }

    /// The submission loop of `crate::host` with the fold on (`fold`) or as
    /// before: the lists sent, in order, and the group ends.
    fn model(runs: &[Run], fold: bool) -> (Vec<Sent>, Vec<usize>) {
        let mut sent = Vec::new();
        let mut ends = Vec::new();
        let mut work: Vec<PreludeWork<u32>> = Vec::new();
        for (i, run) in runs.iter().enumerate() {
            if fold {
                queue_prelude(&mut work, run.sync, run.fills.clone());
                let next = || {
                    next_work(runs[i + 1..].iter().map(|next| {
                        let skip = next.facts.released || next.facts.elide;
                        let info = NextRun {
                            work: if next.facts.barriers_only {
                                LIST_BARRIERS
                            } else {
                                LIST_COMMANDS
                            },
                            sync: next.sync,
                            fills: !next.fills.is_empty(),
                        };
                        (info, skip, next.facts.write_mark)
                    }))
                };
                let action = plan_run(run.facts, || {
                    can_fold_here(!work.is_empty(), run.facts.write_mark, next)
                });
                if action.folded {
                    queue_prelude_barriers(
                        &mut work,
                        run.barriers.iter().map(|&n| batch(n)).collect(),
                    );
                }
                if action.flush && !work.is_empty() {
                    sent.push(Sent::Ours(names(&mut work)));
                }
                if action.send {
                    sent.push(Sent::Title(i));
                }
            } else {
                if run.sync {
                    sent.push(Sent::Ours(vec!["sync".to_owned()]));
                }
                if !run.fills.is_empty() {
                    sent.push(Sent::Ours(
                        run.fills.iter().map(|n| format!("fill {n}")).collect(),
                    ));
                }
                if !run.facts.released && !run.facts.elide {
                    sent.push(Sent::Title(i));
                }
            }
            if run.facts.write_mark {
                ends.push(sent.len());
            }
        }
        if fold && !work.is_empty() {
            sent.push(Sent::Ours(names(&mut work)));
        }
        (sent, ends)
    }

    fn ours(items: &[&str]) -> Sent {
        Sent::Ours(items.iter().map(|s| (*s).to_owned()).collect())
    }

    #[test]
    fn switch_off_keeps_today_order() {
        let runs = [
            Run {
                sync: true,
                fills: vec![1],
                ..Run::default()
            },
            Run {
                facts: RunFacts {
                    barriers_only: true,
                    ..RunFacts::default()
                },
                barriers: vec!["a"],
                ..Run::default()
            },
            Run {
                facts: RunFacts {
                    elide: true,
                    ..RunFacts::default()
                },
                fills: vec![2],
                ..Run::default()
            },
            Run {
                facts: RunFacts {
                    write_mark: true,
                    ..RunFacts::default()
                },
                ..Run::default()
            },
        ];
        let (sent, ends) = model(&runs, false);
        assert_eq!(
            sent,
            vec![
                ours(&["sync"]),
                ours(&["fill 1"]),
                Sent::Title(0),
                Sent::Title(1),
                ours(&["fill 2"]),
                Sent::Title(3)
            ]
        );
        assert_eq!(ends, vec![6]);
    }

    #[test]
    fn write_mark_flushes_prelude_before_group_end() {
        let barrier_only = |name| Run {
            facts: RunFacts {
                barriers_only: true,
                ..RunFacts::default()
            },
            barriers: vec![name],
            ..Run::default()
        };
        let runs = [
            barrier_only("a"),
            Run {
                facts: RunFacts {
                    write_mark: true,
                    ..RunFacts::default()
                },
                fills: vec![1],
                ..Run::default()
            },
            barrier_only("b"),
            barrier_only("c"),
        ];
        let (sent, ends) = model(&runs, true);
        // The first barrier-only run shares the write-mark run's fills, ahead
        // of it and inside its group; the two behind the group's end share a
        // list of their own behind it.
        assert_eq!(
            sent,
            vec![ours(&["a", "fill 1"]), Sent::Title(1), ours(&["b", "c"])]
        );
        assert_eq!(ends, vec![2]);
        // Every folded barrier lands in the group its list was in.
        let (before, _) = model(&runs, false);
        assert_eq!(before.len(), 5);
    }

    #[test]
    fn fold_across_unsent_runs_keeps_every_barrier_and_stops_at_marks_and_commands() {
        let barrier = |name| Run {
            facts: RunFacts {
                barriers_only: true,
                ..RunFacts::default()
            },
            barriers: vec![name],
            ..Run::default()
        };
        let mut runs = [
            barrier("a"),
            Run {
                facts: RunFacts {
                    elide: true,
                    ..RunFacts::default()
                },
                ..Run::default()
            },
            Run {
                facts: RunFacts {
                    released: true,
                    ..RunFacts::default()
                },
                ..Run::default()
            },
            barrier("b"),
        ];
        assert_eq!(model(&runs, false).0, [Sent::Title(0), Sent::Title(3)]);
        assert_eq!(model(&runs, true).0, [ours(&["a", "b"])]);
        runs[2].facts.write_mark = true;
        assert_eq!(
            model(&runs, true),
            (vec![Sent::Title(0), Sent::Title(3)], vec![1])
        );
        runs[2] = Run::default();
        assert_eq!(
            model(&runs, true).0,
            [Sent::Title(0), Sent::Title(2), Sent::Title(3)]
        );
        runs[1].sync = true;
        runs[1].fills.push(1);
        assert_eq!(
            model(&runs, true).0,
            [
                ours(&["a", "sync", "fill 1"]),
                Sent::Title(2),
                Sent::Title(3)
            ]
        );
    }

    #[test]
    fn folding_preserves_command_order_and_every_fence_in_mixed_batches() {
        // Flatten the model's lists to their actual operations. A mark is
        // observable even when no work at all precedes it.
        fn trace(runs: &[Run], fold: bool) -> (Vec<String>, usize) {
            let (lists, ends) = model(runs, fold);
            let mut out = Vec::new();
            let mut marks = ends.into_iter().peekable();
            let count = lists.len();
            for (i, list) in lists.into_iter().enumerate() {
                while marks.next_if_eq(&i).is_some() {
                    out.push("mark".into());
                }
                match list {
                    Sent::Ours(items) => out.extend(items),
                    Sent::Title(j) if runs[j].facts.barriers_only => {
                        out.extend(runs[j].barriers.iter().map(|name| name.to_string()));
                    }
                    Sent::Title(j) => out.push(format!("draw {j}")),
                }
            }
            for end in marks {
                assert_eq!(end, count);
                out.push("mark".into());
            }
            (out, count)
        }

        for case in 0..8usize.pow(4) {
            let runs: [Run; 4] = std::array::from_fn(|i| {
                let mut run = Run::default();
                match (case >> (3 * i)) & 7 {
                    0 => {}
                    1 => run.facts.released = true,
                    2 => run.facts.elide = true,
                    3 => {
                        run.facts.barriers_only = true;
                        run.barriers.push(["a", "b", "c", "d"][i]);
                    }
                    4 => run.facts.write_mark = true,
                    5 => {
                        run.facts.elide = true;
                        run.facts.write_mark = true;
                    }
                    6 => run.fills.push(i as u32),
                    _ => {
                        run.sync = true;
                        run.fills.push(i as u32);
                        run.facts.released = true;
                    }
                }
                run
            });
            let (expected, before) = trace(&runs, false);
            let (actual, after) = trace(&runs, true);
            assert_eq!(actual, expected, "case {case:o}");
            assert!(after <= before, "case {case:o}");
        }
    }

    #[test]
    fn consecutive_barriers_start_without_a_prelude_and_flush_at_a_mark() {
        let barrier = |name, write_mark| Run {
            facts: RunFacts {
                barriers_only: true,
                write_mark,
                ..RunFacts::default()
            },
            barriers: vec![name],
            ..Run::default()
        };
        let runs = [
            barrier("a", false),
            barrier("b", false),
            barrier("c", true),
            barrier("d", false),
            barrier("e", false),
        ];
        assert_eq!(model(&runs, false).0.len(), 5);
        assert_eq!(
            model(&runs, true),
            (vec![ours(&["a", "b", "c"]), ours(&["d", "e"])], vec![1])
        );
    }

    #[test]
    fn copyback_shares_only_the_unmarked_barrier_tail() {
        let barrier = RunFacts {
            barriers_only: true,
            ..RunFacts::default()
        };
        let empty = RunFacts {
            elide: true,
            ..RunFacts::default()
        };
        let marked = RunFacts {
            write_mark: true,
            ..empty
        };
        let plan = |runs: &[RunFacts]| {
            runs.iter().enumerate().fold(None, |tail, (i, &facts)| {
                tail_barrier(tail, i, facts, plan_run(facts, || false))
            })
        };
        assert_eq!(plan(&[barrier, empty]), Some(0));
        assert_eq!(plan(&[barrier, marked]), None);
        assert_eq!(plan(&[barrier, RunFacts::default()]), None);
        assert_eq!(plan(&[barrier, marked, barrier]), Some(2));
        assert_eq!(
            plan(&[RunFacts {
                write_mark: true,
                ..barrier
            }]),
            None
        );

        let mut work = vec![PreludeWork::Sync];
        queue_prelude_barriers(&mut work, vec![batch("a"), batch("b")]);
        assert!(can_prefix_copy(&work));
        assert_eq!(names(&mut work), ["sync", "a", "b"]);
        queue_prelude(&mut work, false, vec![9]);
        queue_prelude_barriers(&mut work, vec![batch("c")]);
        assert!(!can_prefix_copy(&work));
    }

    #[test]
    fn a_lone_barrier_only_list_is_sent_as_it_is() {
        let runs = [
            Run {
                facts: RunFacts {
                    barriers_only: true,
                    ..RunFacts::default()
                },
                barriers: vec!["a"],
                ..Run::default()
            },
            Run::default(),
        ];
        assert_eq!(model(&runs, true).0, vec![Sent::Title(0), Sent::Title(1)]);
    }

    #[test]
    fn preludes_of_unsent_runs_share_the_next_sent_runs_list_in_order() {
        let runs = [
            Run {
                facts: RunFacts {
                    elide: true,
                    ..RunFacts::default()
                },
                sync: true,
                fills: vec![1],
                ..Run::default()
            },
            Run {
                facts: RunFacts {
                    released: true,
                    ..RunFacts::default()
                },
                fills: vec![2],
                ..Run::default()
            },
            Run {
                sync: true,
                fills: vec![3],
                ..Run::default()
            },
        ];
        // The second wait is behind fills: kept.
        assert_eq!(
            model(&runs, true).0,
            vec![
                ours(&["sync", "fill 1", "fill 2", "sync", "fill 3"]),
                Sent::Title(2)
            ]
        );
    }

    #[test]
    fn queue_prelude_barriers_drops_empty_batches_without_breaking_full_dedup() {
        use PreludeWork::{Sync, TitleBarriers};

        let full = || Batch::new(&[FULL], &[]);
        let empty = Batch::default;

        // Only empty batches must leave the prelude empty (no no-op prelude list).
        let mut prelude: Vec<PreludeWork<u32>> = Vec::new();
        queue_prelude_barriers(&mut prelude, vec![empty(), empty()]);
        assert!(prelude.is_empty());

        // Empty batch between two FULL barriers must not defeat duplicate-FULL elision.
        queue_prelude_barriers(&mut prelude, vec![full(), empty(), full()]);
        assert!(matches!(prelude.as_slice(), [TitleBarriers(b)] if b.len() == 1 && b[0].full()));
        assert!(ends_in_full_wait(&prelude));

        // A Sync behind [full, empty] is still redundant.
        queue_prelude(&mut prelude, true, vec![]);
        assert!(matches!(prelude.as_slice(), [TitleBarriers(b)] if b.len() == 1 && b[0].full()));

        // A leading empty batch behind Sync must not let a trailing FULL survive.
        let mut synced: Vec<PreludeWork<u32>> = Vec::new();
        queue_prelude(&mut synced, true, vec![]);
        queue_prelude_barriers(&mut synced, vec![empty(), full()]);
        assert!(matches!(synced.as_slice(), [Sync]));
    }

    #[test]
    fn writes_only_elision_collapses_consecutive_write_marks_and_preserves_barrier_folding() {
        let barrier = |name| Run {
            facts: RunFacts {
                barriers_only: true,
                ..RunFacts::default()
            },
            barriers: vec![name],
            ..Run::default()
        };
        let writes_only = |write_mark| Run {
            facts: RunFacts {
                elide: true,
                write_mark,
                ..RunFacts::default()
            },
            ..Run::default()
        };

        // Consecutive write marks with a GPU-empty writes-only run in between produce
        // identical group ends so `plan_group_actions` reuses the previous fence mark.
        let runs = [
            Run {
                facts: RunFacts {
                    write_mark: true,
                    ..RunFacts::default()
                },
                ..Run::default()
            },
            writes_only(true),
            Run::default(),
        ];
        let (sent, ends) = model(&runs, true);
        assert_eq!(sent, vec![Sent::Title(0), Sent::Title(2)]);
        assert_eq!(ends, vec![1, 1]);
        assert_eq!(
            plan_group_actions(&ends, true).collect::<Vec<_>>(),
            vec![
                GroupAction::ExecuteAndSignal(0, 1),
                GroupAction::ReusePreviousMark
            ]
        );

        // A writes-only run without a write mark lets adjacent barrier-only runs fold.
        let across_unmarked = [barrier("a"), writes_only(false), barrier("b")];
        assert_eq!(
            model(&across_unmarked, true),
            (vec![ours(&["a", "b"])], vec![])
        );

        // A writes-only run with a write mark stops folding so barriers never cross the mark.
        let across_marked = [barrier("a"), writes_only(true), barrier("b")];
        assert_eq!(
            model(&across_marked, true),
            (vec![Sent::Title(0), Sent::Title(2)], vec![1])
        );

        // A barrier-only run that ends a fence group folds into preceding barrier work
        // and flushes right before the group end.
        let marked_barrier = [
            barrier("a"),
            Run {
                facts: RunFacts {
                    barriers_only: true,
                    write_mark: true,
                    ..RunFacts::default()
                },
                barriers: vec!["b"],
                ..Run::default()
            },
            Run::default(),
        ];
        assert_eq!(
            model(&marked_barrier, true),
            (vec![ours(&["a", "b"]), Sent::Title(2)], vec![1])
        );
    }

    #[test]
    fn trailing_work_goes_behind_the_last_list() {
        let runs = [
            Run::default(),
            Run {
                facts: RunFacts {
                    elide: true,
                    ..RunFacts::default()
                },
                fills: vec![7],
                ..Run::default()
            },
        ];
        assert_eq!(
            model(&runs, true).0,
            vec![Sent::Title(0), ours(&["fill 7"])]
        );
    }
}
