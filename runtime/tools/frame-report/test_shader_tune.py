from contextlib import ExitStack
from pathlib import Path
import unittest
from unittest.mock import call, patch

import shader_tune as tune


HOT, COOL = "fedcba9876543210", "0123456789abcdef"
GROUP = {HOT: "nohoistwide", COOL: "nofixed"}
ORDER = ("A1", "B1", "B2", "A2", "A3", "B3")


def sample(name):
    route = dict(adapter="GPU", fsr="4", tearing=True, workers=4, queue="SeparateCompute",
                 title_async=True, score=dict(avg_fps=60, p99_ms=20))
    metrics = dict(calls=2, windows=5, total_windows=5, fps=60, p99_ms=20)
    base = {"1": 0.1, "2": 0.2, "3": 0.6}[name[1]]
    trial = name.startswith("B")
    shaders = {HOT: dict(metrics, ms=base * 0.9 if trial else base),
               COOL: dict(metrics, ms=0.04 if trial else 0.05)}
    return dict(name=name, frames=name + ".csv", timings=name + ".tsv", route=route, shaders=shaders)


class ShaderTuneTests(unittest.TestCase):
    def test_shortlist_filters_before_limiting_in_cost_order(self):
        hot = dict(hash=HOT, ms=2, replaced=False, windows=5, total_windows=5)
        cool = dict(hot, hash=COOL, ms=1)
        rows = [dict(hot, replaced=True), dict(hot, windows=4, total_windows=4),
                dict(hot, total_windows=6), dict(hot, hash="0" * 16),
                hot, cool, dict(cool, ms=0)]
        self.assertEqual(tune.shortlist(rows, 1), [hot])
        self.assertEqual(tune.shortlist(rows, 8), [hot, cool])

    def test_reference_cost_counts_a_shader_once_even_with_multiple_passing_profiles(self):
        rows = [dict(hash=h, ms=ms, replaced=h == "replacement")
                for h, ms in [(HOT, 4), ("replacement", 3), ("other", 2), (COOL, 1)]]
        passed = dict(status="passed")
        costs = tune.coverage(rows, {HOT: {"a": passed, "b": passed}, COOL: {"a": dict(status="crash")}})
        self.assertEqual({k: v["ms_per_frame"] for k, v in costs.items()},
                         dict(replacement=3, unscreened=2, no_pass=1, passed=4))
        self.assertEqual(costs["passed"]["shaders"], 1)
        self.assertEqual(costs["replacement"]["heaviest"], [dict(hash="replacement", ms_per_frame=3)])

    def test_choose_counts_only_passing_profiles_in_canonical_order(self):
        passed = dict(status="passed")
        results = {"a" * 16: {"nohoistwide": dict(status="timeout"), "unknown": passed},
                   HOT: {"nofixed": passed, "nohoistwide": passed},
                   COOL: {"nohoistwide": dict(status="rejected"), "nofixed": passed}}
        with patch.object(tune, "profiles", return_value=["nohoistwide", "nofixed"]):
            self.assertEqual(tune.choose(results, 1, 0), {HOT: "nohoistwide"})
            self.assertEqual(tune.choose(results, 2, 0), GROUP)
            self.assertEqual(tune.choose(results, 2, 1), {HOT: "nofixed"})
            self.assertEqual(tune.choose(results, 2, 2), {})

    def test_one_losing_pair_cannot_be_averaged_away_across_pairs_or_shaders(self):
        runs = [sample(name) for name in ORDER]
        runs[2]["shaders"][COOL]["ms"] = 0.051  # B2 loses despite a faster combined time.
        scores = tune.decide(runs, GROUP)
        self.assertTrue(scores[HOT]["accepted"])
        self.assertFalse(scores[COOL]["accepted"])
        self.assertAlmostEqual(scores[COOL]["median_gain_ms"], 0.01)

    def test_rejects_stale_captures_and_incomplete_or_same_arm_pairs(self):
        for key in ("frames", "timings", "name"):
            runs = [sample(name) for name in ORDER]
            runs[-1][key] = runs[1][key]
            with self.subTest(key=key), self.assertRaises(ValueError):
                tune.decide(runs, GROUP)
        for names in ((), ORDER[:-1], ("A1", "A2"), ("B1", "B2"), ("A1", "B2")):
            with self.subTest(names=names), self.assertRaises(ValueError):
                tune.decide([sample(name) for name in names], GROUP)

    def test_rejects_identity_changes_even_between_complete_pairs(self):
        changes = dict(adapter="other", fsr="3", tearing=False, workers=8, queue="Single", title_async=False)
        for key, value in changes.items():
            runs = [sample(name) for name in ORDER]
            for run in runs[-2:]:
                run["route"][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                tune.decide(runs, GROUP)


class MeasureTests(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.identity = dict(device={"driver": "1.2"}, runtime="original")
        self.root, self.out = Path("trial"), Path("evidence")
        self.launch = stack.enter_context(patch.object(tune, "launch"))
        self.launch.side_effect = lambda runtime, game, root, name, overrides: root / f"{name}.log"
        self.capture = stack.enter_context(patch.object(tune, "capture"))
        self.capture.side_effect = lambda log, device, group: sample(log.stem)
        self.scope = stack.enter_context(patch.object(tune, "scope", return_value=self.identity.copy()))
        self.write = stack.enter_context(patch.object(tune, "write"))
        stack.enter_context(patch("builtins.print"))

    def measure(self):
        return tune.measure("runtime", "game", self.root, GROUP, self.identity, 3, self.out)

    def test_alternates_arms_and_scores_each_shader_with_baseline_first(self):
        scores, config = self.measure()
        self.assertEqual(config["workers"], 4)
        self.assertEqual(self.launch.call_args_list, [
            call("runtime", "game", self.root, n, GROUP if n.startswith("B") else {}) for n in ORDER])
        self.assertEqual(self.capture.call_args_list, [
            call(self.root / f"{n}.log", self.identity["device"], GROUP) for n in ORDER])
        self.assertEqual(self.write.call_args_list, [
            call(self.out / f"{n}-metrics.json", sample(n)) for n in ORDER])
        self.assertEqual({h: s["accepted"] for h, s in scores.items()}, {HOT: True, COOL: True})
        self.assertAlmostEqual(scores[HOT]["median_gain_ms"], 0.02)
        self.assertAlmostEqual(scores[COOL]["median_gain_ms"], 0.01)

    def test_failed_capture_stops_without_retry_or_decision(self):
        self.capture.side_effect = [sample("A1"), ValueError("invalid route")]
        with patch.object(tune, "decide") as decide, self.assertRaisesRegex(ValueError, "invalid route"):
            self.measure()
        self.assertEqual(self.launch.call_count, 2)
        self.assertEqual(self.write.call_count, 1)
        decide.assert_not_called()

    def test_failed_launch_cannot_reuse_a_stale_capture(self):
        self.launch.side_effect = OSError("launch failed")
        with patch.object(tune, "decide") as decide, self.assertRaises(OSError):
            self.measure()
        self.capture.assert_not_called()
        self.write.assert_not_called()
        decide.assert_not_called()

    def test_scope_change_blocks_decision_after_all_captures(self):
        self.scope.return_value["runtime"] = "changed"
        with patch.object(tune, "decide") as decide, self.assertRaises(ValueError):
            self.measure()
        self.assertEqual(self.capture.call_count, 6)
        decide.assert_not_called()


if __name__ == "__main__":
    unittest.main()
