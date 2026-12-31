import copy
import math
import unittest

from tune_score import score


def pair(before=0.1, after=0.09):
    base = dict(ms=before, calls=2.0, fps=60, p99_ms=20, windows=10, total_windows=10)
    return base, dict(base, ms=after)


class TuneScoreTests(unittest.TestCase):
    def rejected(self, pairs, reason):
        result = score(pairs)
        self.assertFalse(result["accepted"])
        self.assertIn(reason, " ".join(result["reasons"]))
        self.assertTrue(math.isfinite(result["median_gain_ms"]))
        self.assertTrue(math.isfinite(result["median_gain_pct"]))
        return result

    def test_paired_medians_are_independent_of_order_and_do_not_mutate_input(self):
        pairs = [pair(0.1, 0.08), pair(0.4, 0.36), pair(0.2, 0.19)]
        original = copy.deepcopy(pairs)
        result = score(pairs)
        self.assertTrue(result["accepted"], result)
        self.assertEqual(result["reasons"], [])
        self.assertAlmostEqual(result["median_gain_ms"], 0.02)
        self.assertAlmostEqual(result["median_gain_pct"], 10)
        self.assertEqual(pairs, original)
        self.assertEqual(score(pairs[::-1]), result)

    def test_requires_independent_runs_even_with_many_windows(self):
        self.rejected([], "3 independent")
        self.rejected([pair(), pair()], "3 independent")
        self.rejected([pair()] * 3, "reuses")
        a, b = pair()
        self.rejected([(a, b), pair(), (a, pair()[1])], "reuses")
        self.assertTrue(score([pair(), pair(), pair()])["accepted"])

    def test_bad_measurements_are_never_dropped_to_make_a_winner(self):
        for key in pair()[0]:
            for value in (0, -1, math.nan, math.inf, -math.inf, "1", True, None, 10**400):
                with self.subTest(key=key, value=value):
                    bad = pair()
                    bad[1][key] = value
                    self.rejected([pair(), pair(), pair(), bad], key)
            bad = pair()
            del bad[0][key]
            self.rejected([bad, pair(), pair()], key)
        for bad in ((), (None, {}), pair(1e-310, 1.0)):
            self.rejected([pair(), bad, pair()], "pair 2")

    def test_requires_valid_sufficient_matched_coverage(self):
        for n, total in ((5.5, 6), (9, 9.5), (11, 10), (4, 4), (8, 10), (9, 10), (12, 12)):
            with self.subTest(windows=n, total=total):
                changed = pair()
                changed[0].update(windows=n, total_windows=total)
                self.rejected([changed, pair(), pair()], "window")
        sparse = pair()
        for run in sparse:
            run.update(windows=8)
        self.rejected([sparse, pair(), pair()], "coverage")
        matched = pair()
        matched[1].update(windows=11, total_windows=11)
        self.assertTrue(score([matched, pair(), pair()])["accepted"])

    def test_rejects_workload_changes_and_savings_explained_by_fewer_calls(self):
        for calls in (1.93, 2.07):
            changed = pair()
            changed[1]["calls"] = calls
            self.rejected([pair(), changed, pair()], "calls per frame")
        for changed in (pair(0.1, 0.099), pair(0.067, 0.06566)):  # Slower and tied per call.
            changed[1]["calls"] = 1.96
            self.rejected([pair(), changed, pair()], "per call")

    def test_inclusive_coverage_workload_and_game_limits(self):
        pairs = [pair(), pair(), pair()]
        for base, trial in pairs:
            base.update(windows=18, total_windows=20)
            trial.update(windows=19, total_windows=20, calls=1.94, fps=59.4, p99_ms=20.4)
        pairs[0][1].update(calls=2.06, fps=58.2, p99_ms=21)
        result = score(pairs)
        self.assertTrue(result["accepted"], result)

    def test_both_gain_floors_must_hold_in_the_same_two_thirds_of_pairs(self):
        small = pair(0.01, 0.007)
        marginal = pair(1, 0.96)
        self.rejected([small, marginal, pair(1, 0.01)], "two thirds")
        self.rejected([pair(), small, pair(), marginal], "two thirds")
        boundary = [pair(0.1, 0.095), pair(0.1, 0.095), small]
        self.assertTrue(score(boundary)["accepted"])
        self.assertTrue(score([pair(), pair(), pair(), marginal])["accepted"])

    def test_no_ties_or_reversals_even_if_the_median_is_good(self):
        for after in (0.1, 0.101):
            result = self.rejected([pair(), pair(), pair(0.1, after)], "per frame")
            self.assertAlmostEqual(result["median_gain_pct"], 10)

    def test_game_regression_limits_apply_to_medians_and_individual_runs(self):
        for key, typical, severe, reason in (("fps", 59, 58, "FPS"), ("p99_ms", 20.6, 21.1, "p99")):
            with self.subTest(key=key):
                pairs = [pair(), pair(), pair()]
                pairs[0][1][key] = typical
                self.assertTrue(score(pairs)["accepted"])
                pairs[1][1][key] = typical
                self.rejected(pairs, "median paired")
                pairs[1] = pair()
                pairs[0][1][key] = severe
                self.rejected(pairs, reason)
