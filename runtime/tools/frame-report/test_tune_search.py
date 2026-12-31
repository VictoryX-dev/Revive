from argparse import Namespace
from contextlib import ExitStack
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import ANY, patch

import shader_tune as tune


HOT, COOL = "fedcba9876543210", "0123456789abcdef"
FIRST, BEST, FAST, FAILED = "nohoistwide", "nofixed", "aggressivesinkrematwide", "nohoist"
SCOPE = dict(device={"driver": "1.2"}, runtime="original")
GROUP = {HOT: FIRST, COOL: FIRST}


def score(gain, accepted=True):
    return dict(accepted=accepted, median_gain_ms=gain)


def launch(runtime, game, root, name, overrides, *, warm):
    log = root / f"{name}.log"
    log.write_text(name, encoding="utf-8")
    return log


class ContestTests(unittest.TestCase):
    def setUp(self):
        self.stack = ExitStack()
        self.addCleanup(self.stack.close)

        def mock(name, **kwargs):
            return self.stack.enter_context(patch("shader_tune." + name, **kwargs))

        mock("profiles", return_value=[FIRST, FAILED, BEST, FAST])
        self.digest = mock("digest", return_value="test")
        mock("prepare", side_effect=lambda source, root: (root / "seed").mkdir(parents=True))
        mock("launch", side_effect=launch)
        mock("check_run")
        mock("verify_warmups", return_value={})
        mock("verify_translations")
        self.align = mock("align_drawn_history", return_value={"combined": 3})
        self.observed = mock("observed_waits", return_value={b"a" * 32})
        self.scope = mock("scope", return_value=SCOPE)
        self.measure = mock("measure", return_value=({}, {}))
        self.lookup = mock("tune_cache.lookup", return_value={})
        self.save = mock("tune_cache.save")
        self.invalidate = mock("tune_cache.invalidate")
        self.stack.enter_context(patch("builtins.print"))

    def contest(self, group, *, search=False, choice=1, warm_from=None):
        self.out = Path(self.stack.enter_context(TemporaryDirectory())).resolve()
        args = Namespace(out=self.out, runtime=self.out / "runtime", game=self.out / "game",
                         source=self.out / "source", harness=self.out / "harness",
                         search=search, choice=choice, pairs=3, warm_from=warm_from)
        trials = {p: dict(status="passed") for p in (FIRST, BEST, FAST)}
        trials[FAILED] = dict(status="rejected")
        tune.contest(args, {h: trials for h in group}, group, SCOPE["device"],
                     self.out / "programs", self.out / "cache", "test")

    def test_search_saves_only_the_best_accepted_profile(self):
        self.lookup.return_value = {HOT: FAST}
        scores = [{HOT: score(0.01)}, {HOT: score(0.03)}, {HOT: score(0.05, False)}]
        self.measure.side_effect = [(s, {}) for s in scores]
        self.contest({HOT: FIRST}, search=True)
        self.assertEqual([c.args[3] for c in self.measure.call_args_list],
                         [{HOT: FIRST}, {HOT: BEST}, {HOT: FAST}])
        self.save.assert_called_once_with(ANY, SCOPE, {HOT: BEST}, scores[1])

    def test_search_freezes_prior_waits_and_separates_cache_decisions(self):
        self.contest({HOT: FIRST}, search=True, warm_from=Path("earlier"))
        self.observed.assert_called_once_with(Path("earlier"), SCOPE)
        self.assertEqual(self.align.call_count, 6)
        self.assertEqual([c.args[1:] for c in self.align.call_args_list], [({b"a" * 32},), ()] * 3)
        keys = [c.args[0].relative_to(self.out / "cache") for c in self.lookup.call_args_list]
        self.assertEqual(len(set(keys)), 1)
        self.assertEqual(len(keys[0].parts), 2)

    def test_identity_drift_aborts_before_measuring_another_profile(self):
        self.scope.side_effect = [SCOPE, dict(SCOPE, runtime="changed")]
        self.measure.return_value = {HOT: score(0.01)}, {}
        with self.assertRaisesRegex(ValueError, "changed"):
            self.contest({HOT: FIRST}, search=True)
        self.measure.assert_called_once()
        self.save.assert_not_called()

    def test_no_partial_group_is_cached(self):
        for scores in ({HOT: score(0.01)}, {HOT: score(0.01), COOL: score(0.02, False)}):
            with self.subTest(scores=scores):
                self.measure.return_value = scores, {}
                self.contest(GROUP)
                self.save.assert_not_called()
                self.assertEqual(json.loads((self.out / "scores.json").read_bytes()), scores)

    def test_only_default_choice_reuses_an_exact_freshly_passed_group(self):
        second = {HOT: BEST, COOL: BEST}
        cases = [(second, 1, second), ({HOT: BEST}, 1, GROUP),
                 ({HOT: BEST, COOL: FAILED}, 1, GROUP),
                 ({HOT: BEST, COOL: "unscreened"}, 1, GROUP), (GROUP, 2, second)]
        for prior, choice, expected in cases:
            with self.subTest(prior=prior, choice=choice):
                self.lookup.return_value = prior
                self.measure.reset_mock()
                self.contest(GROUP if choice == 1 else second, choice=choice)
                self.measure.assert_called_once_with(ANY, ANY, ANY, expected, SCOPE, 3, self.out)

    def test_failed_search_keeps_diagnostics_without_saving_an_earlier_winner(self):
        scores = {HOT: score(0.01)}
        self.measure.side_effect = [(scores, {}), ValueError("capture failed")]
        with self.assertRaisesRegex(ValueError, "capture failed"):
            self.contest({HOT: FIRST}, search=True)
        self.save.assert_not_called()
        self.assertEqual(json.loads((self.out / FIRST / "scores.json").read_bytes()), scores)
        failed = self.out / BEST
        self.assertEqual(json.loads((failed / "trial.json").read_bytes())["overrides"], {HOT: BEST})
        self.assertEqual((failed / "Bwarm.log").read_bytes(), b"Bwarm")
        self.assertFalse((failed / "scores.json").exists())
        self.assertFalse(self.measure.call_args.args[2].exists())

    def test_only_a_complete_rejection_retires_the_cached_group(self):
        self.lookup.return_value = {HOT: BEST}
        self.measure.side_effect = [ValueError("incomplete"), ({}, {}), ({HOT: score(-0.02, False)}, {})]
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.contest({HOT: FIRST})
        self.contest({HOT: FIRST})
        self.invalidate.assert_not_called()
        self.contest({HOT: FIRST})
        self.invalidate.assert_called_once_with(ANY, SCOPE, {HOT: BEST})
        self.save.assert_not_called()

    def test_change_in_the_compiler_or_measured_configuration_blocks_caching(self):
        scores = {HOT: score(0.02)}
        self.measure.side_effect = [(scores, {"workers": n}) for n in (5, 6)]
        with self.assertRaisesRegex(ValueError, "effective graphics"):
            self.contest({HOT: FIRST}, search=True)
        self.digest.return_value = "rebuilt"
        with self.assertRaisesRegex(ValueError, "compiler changed"):
            self.contest({HOT: FIRST})
        self.save.assert_not_called()


if __name__ == "__main__":
    unittest.main()
