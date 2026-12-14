"""Only synthetic reports, including the example printed in the guide."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import compare
from frame_report import windows

HERE = Path(__file__).resolve().parent


def sample(frames, ms, draws):
    return [
        f"2026-01-01T00:01:00Z times between presents over {frames} frames: "
        "median 22.0, 95th percentile 30.0, longest 48.0; "
        "change from one to the next: median 1.0 ms, 95th percentile 3.0, largest 8.0",
        f"{1000 / ms:.1f} fps, {ms} ms/frame ({ms} ms preparing: copies 0.0 ms 0.0 MB; "
        f"10.0 ms on the GPU; 0.0 ms copying back 0.0 MB), {draws} draws/frame; dropped per frame: 0",
    ]


class CompareTest(unittest.TestCase):
    def test_mixed_windows(self):
        lines = sample(100, 20, 7999) + [
            "  card memory, the system's count: the card's own in use 900 MB of a budget of 2000 MB, "
            "the PC's shared with the card in use 123 MB of 32768 MB",
            "the card's time by what ran (VICTORYX_CARD_TIMES), per frame over 99 frames: graphics queue 8.00 ms",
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
            "the card's time by what ran (VICTORYX_CARD_TIMES), per frame over 200 frames: graphics queue 0.00 ms",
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
