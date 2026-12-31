from pathlib import Path
import tempfile
import unittest

from motion_gpu import MARK
from test_walk import capture, event
from tune_rank import rank


A, B, C = "0123456789abcdef", "fedcba9876543210", "0123456789abcdee"
OTHER = "aaaaaaaaaaaaaaaa"


def recording(*, last_count=300):
    log, frames = capture(orbit=True)
    log.extend([
        event(1, f'shader replaced hash="{A}" stage="compute" file=shader-replace/{A}.compute.dxil'),
        event(1, f'shader replaced hash="{B}" stage="compute" file=pack.bin/{B}.compute.dxil'),
        event(1, f'shader replacement skipped hash="{C}" stage="compute"'),
    ])
    trace = []
    outside = [(90, 1, f"compute {OTHER}")]
    # The route runs from 7 to 65 s. Only the windows ending at 14 and 19 fit.
    for index, (t, count, rows) in enumerate([
        (4, 1001, outside),
        (9, 100, outside),
        (14, 100, [(2, 0.3, f"compute {A}"), (6, 2, f"compute {B}"),
                   (1, 1, f"Named pass [compute {C}]"), (1, 1, f"draws: mesh {OTHER}")]),
        (19, last_count, [(3, 0.017, f"compute {A}"), (1, 1, f"Named pass [compute {C}]")]),
        (67, 100, outside),
    ], 1):
        ms = sum(row[0] for row in rows)
        log.append(event(t, f"{MARK}per frame over {count} frames: graphics queue {ms:.2f} ms "
                            f"in {len(rows)} kinds, compute queue 12.00 ms in 1 kinds, 0.0 marks not taken"))
        trace.append(f"# report {index}, {count} frames")
        trace.extend(f"{cost}\t{calls}\t3\t{label}" for cost, calls, label in rows)
        trace.extend([f"12\t4\t3\tcompute {B} (compute queue)",
                      f"50\t1\t3\tbetween lists: after Named pass [compute {C}]"])
    return sorted(log), frames, trace


def ranked(log, frames, trace):
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "probe.log"
        for suffix, lines in ((".log", log), (".csv", frames), (".tsv", trace)):
            path.with_suffix(suffix).write_text("\n".join(lines), encoding="utf-8-sig")
        return rank(path)


class TuneRankTests(unittest.TestCase):
    def test_graphics_cost_coverage_and_replacements(self):
        self.assertEqual(ranked(*recording()), [
            dict(hash=A, ms=2.75, windows=2, total_windows=2, replaced=True, dispatches=35, frames=400, name=""),
            dict(hash=B, ms=1.5, windows=1, total_windows=2, replaced=True, dispatches=200, frames=400, name=""),
            dict(hash=C, ms=1, windows=2, total_windows=2, replaced=False, dispatches=400, frames=400, name="Named pass"),
        ])

    def test_rejects_equal_time_substitution_and_omitted_row(self):
        log, frames, trace = recording()
        # Replacing the draw preserves both the queue total and the kind count.
        for label in (f"Named pass [compute {C}]", f"compute {C}"):
            with self.subTest(label=label), self.assertRaisesRegex(ValueError, "duplicate.*report 3"):
                ranked(log, frames, [line.replace(f"draws: mesh {OTHER}", label) for line in trace])
        with self.assertRaisesRegex(ValueError, "graphics queue mismatch at report 3"):
            ranked(log, frames, [line for line in trace if not line.endswith(f"\tcompute {B}")])

    def test_named_compute_queue_row_is_ignored(self):
        log, frames, trace = recording()
        changed = [line.replace(f"compute {B} (compute queue)", f"Named pass [compute {C}] (compute queue)")
                   for line in trace]
        self.assertEqual(ranked(log, frames, changed), ranked(log, frames, trace))

    def test_dispatch_recovery_limit_only_applies_to_gameplay(self):
        rows = ranked(*recording(last_count=1000))
        self.assertEqual(rows[0]["dispatches"], 47)  # 30 + 0.017 * 1000
        with self.assertRaisesRegex(ValueError, "report 4.*1000"):
            ranked(*recording(last_count=1001))

    def test_invalid_ids_and_indirect_mentions_are_ignored(self):
        log, frames, trace = recording()
        for label in ("compute ab", f"compute {B}0", "compute gggggggggggggggg",
                      f"draws: mesh {C}", f"layer: foo [compute {B}]"):
            with self.subTest(label=label):
                changed = [line.replace(f"\tcompute {B}", "\t" + label) for line in trace]
                self.assertEqual([row["hash"] for row in ranked(log, frames, changed)], [A, C])

    def test_rejects_nonfinite_timing_incomplete_marks_and_bad_pairing(self):
        log, frames, trace = recording()
        for value in ("nan", "inf", "-inf"):
            with self.subTest(value=value), self.assertRaises(ValueError):
                ranked(log, frames, [line.replace("3\t0.017", value + "\t0.017") for line in trace])
        with self.assertRaisesRegex(ValueError, "nonfinite shader total"):
            ranked(log, frames, [line.replace("\t0.017\t", "\t1e308\t") for line in trace])
        with self.assertRaises(ValueError):
            ranked([line.replace("0.0 marks", "1.0 marks") for line in log], frames, trace)
        with self.assertRaises(ValueError):
            ranked(log, frames[:-1], trace)
        with self.assertRaises(ValueError):
            ranked(log, frames, trace[:-2])
