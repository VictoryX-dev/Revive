from contextlib import ExitStack
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import shader_tune as tune


HOT = dict(hash="fedcba9876543210", ms=2, replaced=False, windows=5, total_windows=5)
COOL = dict(HOT, hash="0123456789abcdef", ms=1)
DEVICE = dict(vendor="1002", device="7550", name="AMD Radeon RX 9070 XT")


class TuneCliTests(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.root = Path(stack.enter_context(TemporaryDirectory()))
        self.log = self.root / "orbit.log"
        self.source = self.root / "live"
        (self.root / "harness").write_bytes(b"test harness")
        self.out = self.root / "results"
        self.inputs = ["--runtime", self.root / "runtime", "--source", self.source,
                       "--extract", self.root / "extract", "--harness", self.root / "harness"]
        self.validate = stack.enter_context(patch.object(tune, "validate"))
        self.rank = stack.enter_context(patch.object(tune, "rank", return_value=[HOT, COOL]))
        self.identify = stack.enter_context(patch.object(tune, "identify", return_value=DEVICE))
        self.extract = stack.enter_context(patch.object(tune.subprocess, "run"))
        self.screen = stack.enter_context(patch.object(tune, "screen"))
        stack.enter_context(patch.object(tune, "profiles", return_value=["nofixed"]))
        self.contest = stack.enter_context(patch.object(tune, "contest"))
        self.launch = stack.enter_context(patch.object(tune, "launch"))

    def main(self, *args):
        argv = ["shader_tune.py", str(self.log), *map(str, args)]
        with patch("sys.argv", argv), patch("sys.stdout", new_callable=StringIO) as stdout:
            tune.main()
            return stdout.getvalue()

    def error(self, message, *args):
        with patch("sys.stderr", new_callable=StringIO) as stderr, self.assertRaises(SystemExit) as exc:
            self.main(*args)
        self.assertEqual(exc.exception.code, 2)
        self.assertIn(message, stderr.getvalue())
        self.assertFalse(self.out.exists())
        self.extract.assert_not_called()
        self.screen.assert_not_called()
        self.contest.assert_not_called()

    def test_invalid_counts_and_missing_paths(self):
        for flag in ("--limit", "--pairs", "--width", "--choice"):
            with self.subTest(flag=flag):
                self.error("positive", flag, "0")
        self.error("three independent pairs", "--game", self.root, "--pairs", "2", "--out", self.out,
                   *self.inputs)
        for flag in ("--game", "--cache", "--runtime", "--source", "--extract", "--harness"):
            with self.subTest(flag=flag):
                self.error("supply --out", flag, self.root)
        for i in range(0, len(self.inputs), 2):
            with self.subTest(missing=self.inputs[i]):
                self.error("screening needs", "--out", self.out, *self.inputs[:i], *self.inputs[i + 2:])
        self.rank.return_value = []
        self.error("screening needs", "--out", self.out, *self.inputs)
        self.identify.assert_not_called()

    def test_search_requires_game_and_single_default_choice(self):
        self.error("--warm-from requires", "--warm-from", self.root)
        args = [*self.inputs, "--out", self.out, "--search"]
        self.error("--search requires", *args)
        for flag in ("--width", "--choice"):
            with self.subTest(flag=flag):
                self.error("--search requires", *args, "--game", self.root / "game", flag, 2)
        self.validate.assert_not_called()

    def test_shader_must_be_unique_and_eligible(self):
        self.rank.return_value = [HOT, dict(COOL, replaced=True)]
        self.error("unique", "--shader", HOT["hash"], "--shader", HOT["hash"])
        self.error("unique", "--shader", COOL["hash"])

    def test_ranking_only_validates_and_prints_json_without_probing_device(self):
        self.assertEqual(json.loads(self.main("--limit", 1)), [HOT])
        self.validate.assert_called_once_with(self.log)
        self.assertEqual(json.loads(self.main("--limit", 1, "--shader", COOL["hash"])), [COOL])
        self.identify.assert_not_called()
        self.extract.assert_not_called()
        self.screen.assert_not_called()
        self.assertEqual(list(self.root.iterdir()), [self.root / "harness"])

    def test_requires_matching_vendor_device_and_xt_model_before_extraction(self):
        for change in (dict(vendor="10de"), dict(device="7551"), dict(name="AMD Radeon RX 9070")):
            with self.subTest(change=change):
                self.identify.return_value = dict(DEVICE, **change)
                self.error("9070 XT", *self.inputs, "--out", self.out)

    def test_output_and_decisions_must_stay_outside_source_tree_and_live_storage(self):
        tree = self.root / "repo"
        tree.mkdir()
        (tree / ".vx-root").touch()
        for parent, message in ((tree, "source tree"), (self.source / "data", "live data"),
                                (self.source / "cache", "live data")):
            nested = parent / "nested" / "results"
            with self.subTest(parent=parent):
                self.error(message, *self.inputs, "--out", nested)
                self.error(message, *self.inputs, "--out", self.out, "--cache", nested)
                self.assertFalse(nested.parent.exists())

    def test_screen_only_or_no_passing_choice_never_starts_game(self):
        game = ["--game", self.root / "game"]
        passed = dict(status="passed")
        cases = [(passed, []), (passed, [*game, "--choice", 2]),
                 (dict(status="rejected", detail="TUNE_PROOF changed_dxil=0"), game),
                 (dict(status="timeout"), [*game, "--search"])]
        for i, (trial, options) in enumerate(cases):
            with self.subTest(trial=trial, options=options):
                out = self.root / str(i)
                self.screen.return_value = {HOT["hash"]: {"nofixed": trial}}
                self.main(*self.inputs, "--out", out, "--limit", 1, *options)
                self.assertEqual(json.loads((out / "rank.json").read_text()), [HOT])
                self.assertEqual(json.loads((out / "screen.json").read_text()), self.screen.return_value)
                self.contest.assert_not_called()
                self.launch.assert_not_called()


if __name__ == "__main__":
    unittest.main()
