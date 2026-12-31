import unittest

from frame_limit import analyze
from test_history import META
from test_walk import capture, event


def sample(rate=120):
    log, frames = capture(orbit=True)
    metadata = [line.replace("frame_rate 60", f"frame_rate {rate}").replace(
        "width=2560 height=1440", "width=2560 height=1440 tearing=true") for line in META]
    clock = event(0, "frame interval: requested and selected interval=16.667ms selected=8.333333ms")
    rows = [frames[0] + ",draws,card_idle_ms,gpu_wait_ms,submit_cpu_ms"]
    rows += [row + (",8000,0,4,2" if "hold:return" in row else ",4100,3,0,2") for row in frames[1:]]
    return metadata + [clock] + log, rows


class FrameLimitTests(unittest.TestCase):
    def test_scored_frames_and_different_clock_and_menu_rates(self):
        log, rows = sample()
        result = analyze(log, rows, orbit=True)
        self.assertEqual(result["title_cap"], 120)
        self.assertEqual(result["selected_ms"], 8.333333)
        self.assertEqual(result["fastest_60_ms"], 1200)
        self.assertEqual(result["under_950ms_pct"], 0)
        self.assertEqual(result["score"]["frames"], result["overall"]["frames"])
        self.assertEqual(result["by_draws"]["7000_plus"]["frames"], 400)
        self.assertEqual(result["by_draws"]["7000_plus"]["fps"], 25)
        self.assertTrue(result["tearing"])
        self.assertFalse(result["gpu_probe"])
        slower = [s.replace("selected=8.333333ms", "selected=16.667ms") for s in log]
        mismatch = analyze(slower, rows, orbit=True)
        self.assertEqual(mismatch["selected_ms"], 16.667)
        self.assertEqual(mismatch["title_cap"], 120)

    def test_distinguishes_probes_and_rejects_changing_clock_or_settings(self):
        log, rows = sample()
        self.assertTrue(analyze(log + ["event (REVIVE_CARD_TIMES)"], rows, orbit=True)["gpu_probe"])
        for bad in (log + ["frame generation: on"],
                    [s for s in log if "selected=" not in s],
                    [s.replace("tearing=true", "") for s in log],
                    [s.replace("in_vehicle=false", "in_vehicle=true") for s in log],
                    log[:-2] + [event(60, "frame interval: requested and selected selected=16.667ms")] + log[-2:]):
            with self.assertRaises(ValueError):
                analyze(bad, rows, orbit=True)

    def test_title_async_and_host_compute_are_separate(self):
        log, rows = sample()
        queue = "host device: title compute queue policy native=true mode=SeparateCompute"
        eight = "recording threads: 8 (index bytes [21, 22, 23] for the added ones), 100 setters reach each; async compute off"
        five = "recording threads: 5 (native, async compute enabled; set REVIVE_SUBRENDER_WORKERS=6..8)"
        report = analyze(log + [queue, eight], rows, orbit=True)
        self.assertEqual(report["queue"], "SeparateCompute")
        self.assertEqual(report["workers"], 8)
        self.assertIs(report["title_async"], False)
        self.assertIs(analyze(log + [queue, five], rows, orbit=True)["title_async"], True)
        self.assertIsNone(analyze(log + [queue], rows, orbit=True)["title_async"])
        with self.assertRaises(ValueError):
            analyze(log + [queue, five, eight], rows, orbit=True)

    def test_slowest_frame_excludes_setup_and_keeps_counters_from_that_frame(self):
        log, rows = sample()
        result = analyze(log, rows, orbit=True)
        worst = result["slowest_frame"]
        self.assertEqual(worst["segment"], "hold:arc")
        self.assertEqual(worst["end_ms"], 14000 - 80 + 12000 + 60)
        self.assertEqual(worst["frame_ms"], result["score"]["max_ms"])
        self.assertEqual(worst["draws"], 4100)
        self.assertEqual(worst["pso_blocked_ms"], 5)
        self.assertEqual(worst["gpu_wait_ms"], 0)
        self.assertEqual(worst["card_idle_ms"], 3)

    def test_pose_speed_excludes_setup_and_flags_a_faster_section_without_dropping_frames(self):
        log, rows = sample()
        original = analyze(log, rows, orbit=True)
        self.assertEqual(original["motion"], dict(sampled_seconds=52, displacement_sum_m=104,
                                                 mean_mps=2, peak_interval_mps=2))
        changed = [s.replace("x=38.00 ", "x=63.00 ").replace("x=8.00 ", "x=750.00 ") for s in log]
        result = analyze(changed, rows, orbit=True)
        self.assertEqual(result["motion"]["peak_interval_mps"], 7)
        self.assertGreater(result["motion"]["mean_mps"], 2)
        self.assertEqual(result["score"], original["score"])

    def test_bad_counters_and_missing_frames(self):
        log, rows = sample()
        for bad in (rows[:-1], [row.replace(",4100,3,", ",4100,nan,") for row in rows],
                    [row.replace("draws,card_idle_ms", "draws,unknown_ms") for row in rows]):
            with self.assertRaises(ValueError):
                analyze(log, bad, orbit=True)
