"""Only synthetic reports, including the example printed in the guide."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import compare
from frame_report import windows

HERE = Path(__file__).resolve().parent


def sample(frames, ms, draws, p99=None):
    tail = "" if p99 is None else f"99th {p99}, "
    return [
        f"2026-01-01T00:01:00Z times between presents over {frames} frames: "
        f"median 22.0, 95th percentile 30.0, {tail}longest 48.0; "
        "change from one to the next: median 1.0 ms, 95th percentile 3.0, largest 8.0",
        f"{1000 / ms:.1f} fps, {ms} ms/frame ({ms} ms preparing: copies 0.0 ms 0.0 MB; "
        f"10.0 ms on the GPU; 0.0 ms copying back 0.0 MB), {draws} draws/frame; dropped per frame: 0",
    ]


class CompareTest(unittest.TestCase):
    def test_first_window_keeps_fps_but_excludes_partial_work(self):
        lines = sample(100, 20, 8000)[:1] + [
            "50.0 fps, 20.0 ms/frame (CPU and GPU work unavailable for the first window), "
            "8000 draws/frame; dropped per frame: 0 without a host pipeline",
            "the card's time by what ran (REVIVE_CARD_TIMES), partial, "
            "may include earlier work across 100 frames: graphics queue 78.00 ms",
        ] + sample(100, 25, 8000) + [
            "the card's time by what ran (REVIVE_CARD_TIMES), per frame over 100 frames: graphics queue 8.00 ms",
        ]
        rows = list(windows(lines, details=True))
        self.assertEqual(rows[0]["headline_fps"], 50.0)
        totals = compare.column(lines)
        self.assertEqual(totals["FPS"], "44.44")
        self.assertEqual(totals["CPU preparation (ms/frame)"], "25.00 (1/2)")
        self.assertEqual(totals["GPU graphics queue (ms/frame)"], "8.00 (1/2)")

    def test_mixed_windows(self):
        lines = sample(100, 20, 7999) + [
            "  card memory, the system's count: the card's own in use 900 MB of a budget of 2000 MB, "
            "the PC's shared with the card in use 123 MB of 32768 MB",
            "the card's time by what ran (REVIVE_CARD_TIMES), per frame over 99 frames: graphics queue 8.00 ms",
        ] + sample(50, 40, 8000) + sample(1000, 10, 8001)[:1]
        totals = compare.column(lines)
        self.assertEqual(totals["FPS"], "37.50")
        self.assertEqual(totals["FPS (>=8000 draws/frame)"], "25.00 (1/2)")
        self.assertEqual(totals["CPU preparation (ms/frame)"], "26.67")
        self.assertEqual(totals["GPU graphics queue (ms/frame)"], "n/a")
        self.assertEqual(totals["Peak reported local memory (MiB)"], "900 (1/2)")
        self.assertEqual(totals["Median window d95 (ms)"], "3.00")
        legacy = next(windows(lines))
        self.assertNotIn("d95", legacy)
        self.assertNotIn("local_mib", legacy)

    def test_missing_is_not_zero(self):
        complete = sample(200, 25, 8100) + [
            "the card's time by what ran (REVIVE_CARD_TIMES), per frame over 200 frames: graphics queue 0.00 ms",
        ]
        older = sample(100, 50, 8200)
        older[0] = older[0].split(";")[0]
        self.assertEqual(compare.column(older)["Median window d95 (ms)"], "n/a")
        totals = compare.column(older + complete)
        self.assertEqual(totals["Median window d95 (ms)"], "3.00 (1/2)")
        self.assertEqual(totals["GPU graphics queue (ms/frame)"], "0.00 (1/2)")

    def test_guide_and_cli(self):
        guide = (HERE.parents[2] / "docs/BENCHMARKING.md").read_text(encoding="utf-8")
        example = guide.split("### Compare two run logs offline", 1)[1]
        fixture = example.split("```log\n", 1)[1].split("```", 1)[0]
        with tempfile.TemporaryDirectory() as tmp:
            before, after = (Path(tmp) / name for name in ("before.log", "after.log"))
            before.write_text(fixture, encoding="utf-8")
            after.write_text("\n".join(sample(100, 25, 7999)), encoding="utf-8")
            cmd = [sys.executable, str(HERE / "compare.py"), str(before), str(after)]
            out = subprocess.check_output(cmd, text=True)
            self.assertIn("| FPS (>=8000 draws/frame) | 40.00 (1/1) | n/a |", out)
            self.assertIn("| Median window d95 (ms) | 4.50 | 3.00 |", out)
            self.assertIn("| GPU graphics queue (ms/frame) | 18.25 | n/a |", out)
            self.assertIn("| Peak reported local memory (MiB) | 6144 | n/a |", out)
            self.assertNotIn(tmp, out)
            after.write_text("unrelated log", encoding="utf-8")
            result = subprocess.run(cmd, text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertIn("after.log", result.stderr)

    def test_budget_uses_logged_window_p99(self):
        # Average fits 60 FPS in both windows; the second window's p99 does not.
        lines = sample(300, 16.0, 100, p99=16.7) + sample(100, 16.4, 100, p99=40.0)
        rows = list(windows(lines, details=True))
        self.assertEqual([r["p99"] for r in rows], [16.7, 40.0])
        self.assertNotIn("p99", next(windows(lines)))
        self.assertEqual(compare.budget(rows, 60), {
            "Average (ms/frame)": "16.10 (within)",
            "Median window p95 (ms)": "30.00 (over by 13.33)",
            "Median window p99 (ms)": "28.35 (over by 11.68)",
            "Worst window p99 (ms)": "40.00 (over by 23.33)",
            "Windows with average within budget": "2/2",
            "Windows with p99 within budget": "1/2",
        })

    def test_budget_allows_only_for_log_rounding(self):
        # 60 FPS is 16.667 ms, which the log prints as 16.7.
        for value, verdict in ((16.7, "16.70 (within)"), (16.8, "16.80 (over by 0.13)")):
            with self.subTest(value=value):
                rows = list(windows(sample(100, value, 100, p99=value), details=True))
                totals = compare.budget(rows, 60)
                self.assertEqual(totals["Average (ms/frame)"], verdict)
                self.assertEqual(totals["Worst window p99 (ms)"], verdict)

    def test_budget_missing_p99_is_unknown(self):
        older = sample(100, 10, 100)
        totals = compare.budget(list(windows(older, details=True)), 60)
        self.assertEqual(totals["Median window p99 (ms)"], "n/a")
        self.assertEqual(totals["Worst window p99 (ms)"], "n/a")
        self.assertEqual(totals["Windows with p99 within budget"], "n/a")
        rows = list(windows(older + sample(100, 10, 100, p99=12), details=True))
        totals = compare.budget(rows, 60)
        self.assertEqual(totals["Worst window p99 (ms)"], "12.00 (within) [1/2 windows]")
        self.assertEqual(totals["Windows with p99 within budget"], "1/1 [1/2 windows]")

    def test_budget_cli_only_adds_to_the_default_report(self):
        with tempfile.TemporaryDirectory() as tmp:
            before, after = (Path(tmp) / name for name in ("before.log", "after.log"))
            before.write_text("\n".join(sample(100, 25, 100, p99=36)), encoding="utf-8")
            after.write_text("\n".join(sample(100, 15, 100, p99=16)), encoding="utf-8")
            cmd = [sys.executable, str(HERE / "compare.py"), str(before), str(after)]
            default = subprocess.check_output(cmd, text=True)
            self.assertNotIn("budget", default.lower())
            out = subprocess.check_output([*cmd, "--target-fps", "60"], text=True)
            self.assertTrue(out.startswith(default))
            self.assertIn("60 FPS = 16.67 ms per title frame", out)
            self.assertIn("generated frames are not counted", out)
            self.assertIn("| Worst window p99 (ms) | 36.00 (over by 19.33) | 16.00 (within) |", out)
            for bad in ("0", "-60", "nan", "inf", "1e-320", "fast"):
                with self.subTest(bad=bad):
                    result = subprocess.run([*cmd, f"--target-fps={bad}"], text=True, capture_output=True)
                    self.assertEqual(result.returncode, 2)
                    self.assertEqual(result.stdout, "")
                    self.assertIn("--target-fps", result.stderr)
