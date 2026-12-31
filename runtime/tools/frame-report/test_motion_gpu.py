import unittest

from motion_gpu import analyze, LAYER, MARK, RR
from test_walk import capture, event


def sample():
    log, frames = capture(orbit=True)
    trace = []
    # The walk starts at 7 s and ends at 65 s. Only reports 3 and 4 fit.
    for i, t in enumerate((4, 9, 14, 19, 67), 1):
        n = 300 if i == 4 else 100
        cost = {3: 1, 4: 5}.get(i, 100)
        span = "partial, may include earlier work across" if i == 1 else "per frame over"
        log.append(event(t, f"{MARK}{span} {n} frames: graphics queue {cost}.00 ms in 1 kinds, "
                            "compute queue 1.00 ms in 1 kinds, 0.0 marks not taken (list full)"))
        trace.extend([f"# report {i}, {n} frames", f"{cost}\t1\t2\t{RR} dispatch",
                      "1\t1\t2\tcompute ab (compute queue)", "50\t3\t5\tbetween lists",
                      "20\t1\t2\tbetween lists: copies (compute queue)"])
    return sorted(log), frames, trace


class MotionGpuTests(unittest.TestCase):
    def test_complete_frame_weighted_windows_keep_queues_separate(self):
        result = analyze(*sample(), orbit=True)
        self.assertEqual((result["first"], result["last"], result["frames"]), (3, 4, 400))
        self.assertEqual(result["graphics_ms"], {"ray regeneration": 4})
        self.assertEqual(result["layer_calls_ms"], {})
        self.assertEqual(result["per_frame"], {"graphics queue ms": 4, "compute queue ms": 1,
                                              "graphics gaps ms": 50,
                                              RR + " dispatch ms": 4, RR + " dispatch stretches": 1})

    def test_present_and_waits_require_complete_matching_reports(self):
        log, frames, trace = sample()
        def layer(t, n, ms):
            return event(t, f"{LAYER}{n} frames: the present {ms}.00 (1.0, 3.00); "
                            "blocking waits for a frame event 0.00 (1.0, 0.00); "
                            "of the waits for a frame event 0.0 a frame slept, 0.00 ms")

        one = layer(14, 100, 1)
        two = layer(19, 300, 3)
        def costs(*extra):
            return analyze(sorted(log + list(extra)), frames, trace, orbit=True)["layer_calls_ms"]

        self.assertEqual(costs(one, two), {"the present": 2.5, "blocking waits for a frame event": 0,
                                          "sleeps during event waits": 0})
        self.assertEqual(costs(one), {})
        self.assertEqual(costs(one, two, two), {})
        self.assertEqual(costs(one, layer(19, 301, 3)), {})
        self.assertEqual(costs(one, layer(20, 300, 3)), {})

    def test_shader_costs_split_queues_and_count_absent_windows(self):
        log, frames, trace = sample()
        key = "1234567890abcdef"
        # Report 3 has 100 frames and report 4 has 300. Only the latter
        # contains this shader on the graphics queue.
        trace = [s.replace("compute ab", "compute " + key)
                 .replace("5\t1\t2\t" + RR + " dispatch", "5\t1\t2\tcompute " + key)
                 .replace("between lists: copies", "between lists: compute " + key) for s in trace]
        result = analyze(log, frames, trace, orbit=True, compute=[key, key])
        self.assertEqual(result["compute_shaders"], [
            dict(shader=key, queue="compute", ms=1, stretches=1, reports=2),
            dict(shader=key, queue="graphics", ms=3.75, stretches=0.75, reports=1),
        ])
        for invalid in ("ab", "bad-hash", "deadbeefdeadbeef"):
            with self.assertRaises(ValueError):
                analyze(log, frames, trace, orbit=True, compute=[invalid])

    def test_rejects_bad_pairing_and_invalid_times_even_outside_route(self):
        log, frames, trace = sample()
        for bad in (trace[:-5], trace + trace, trace[5:], trace[:-1] + ["nan\t1\t1\tx"],
                    [x.replace("4, 300 frames", "4, 301 frames") for x in trace],
                    [x.replace("5\t1\t2\tlayer", "6\t1\t2\tlayer") for x in trace],
                    [x.replace(" (compute queue)", "") for x in trace]):
            with self.assertRaises(ValueError):
                analyze(log, frames, bad, orbit=True)

    def test_rejects_missing_marks_or_motion(self):
        log, frames, trace = sample()
        with self.assertRaises(ValueError):
            analyze([x.replace("0.0 marks", "1.0 marks") for x in log], frames, trace, orbit=True)
        with self.assertRaises(ValueError):
            analyze([x for x in log if "BENCH_COORDS:" not in x], frames, trace, orbit=True)
        with self.assertRaises(ValueError):
            analyze(log, frames[:-1], trace, orbit=True)
