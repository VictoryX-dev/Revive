import unittest

from walk import score


HOLDS = (("walk", 14), ("turn", 12), ("arc", 16), ("return", 16))


def event(t, message):
    return f"2026-12-28T12:{t // 60:02}:{t % 60:02}.000000Z  INFO vx_hle::bench::title: {message}"


def pose(t, *, moving=True):
    x = 2 * t if moving else 1
    return event(t, f"BENCH_COORDS: player pose x={x}.00 y=-10.00 z=4.00 heading=90.0 in_vehicle=false")


def capture(*, moving=True, orbit=False):
    log = [
        event(0, "BENCH_START: starting automated benchmark runner spec=route.toml steps=8"),
        event(1, "BENCH_ENV_APPLIED result=clock=12:00, weather=0 (locked)"),
        pose(2),  # Before the first hold.
    ]
    rows = ["t_ms,frame_ms,segment,title_frame,dropped_draws,pso_blocked_ms"]
    elapsed = 0

    def frame(segment, ms, drops=0, blocked=0):
        nonlocal elapsed
        elapsed += ms
        rows.append(f"{elapsed},{ms},{segment},{1000 + len(rows)},{drops},{blocked:.3f}")

    for _ in range(4):
        frame("free", 500, 99, 50)
    t = 3
    if orbit:
        log[0] = log[0].replace("steps=8", "steps=9")
        log.append(event(t, "BENCH_STEP: hold input step=4 name=lead seconds=4.0"))
        log.append(pose(t + 1))
        frame("hold:lead", 1200, 99, 50)  # Includes 700 ms of setup.
        for _ in range(7):
            frame("hold:lead", 500, 99, 50)
        t += 4
    for step, (name, seconds) in enumerate(HOLDS, 5 if orbit else 4):
        log.append(event(t, f"BENCH_STEP: hold input step={step} name={name} seconds={seconds}.0"))
        log.extend(pose(s, moving=moving) for s in range(t + 2, t + seconds, 5))
        t += seconds
        segment = "hold:" + name
        duration = seconds * 1000
        if name == "walk":
            frame(segment, 80, 99, 50)  # Interval starts outside the route.
            duration -= 80
        if name == "arc":
            frame(segment, 60, blocked=5)  # One hitch in place of three regular frames.
            duration -= 60
        ms = 40 if name == "return" else 20
        for i in range(duration // ms):
            frame(segment, ms, 3 if i == 0 else 0)
    frame("exit", 500, 99, 50)
    log.append(event(t, f"BENCH_COMPLETE: flushing caches and exiting cleanly total_s={t}.0"))
    log.append(event(t + 1, f"BENCH_RECORD_WRITTEN path=walk.csv frames={len(rows) - 1} overflowed=0"))
    return log, rows


class WalkTests(unittest.TestCase):
    def setUp(self):
        self.log, self.rows = capture()

    def test_orbit_excludes_lead_but_requires_it_in_both_recordings(self):
        log, rows = capture(orbit=True)
        self.assertEqual(score(log, rows, orbit=True), score(self.log, self.rows))
        with self.assertRaises(ValueError):
            score(log, rows)
        with self.assertRaises(ValueError):
            score(self.log, rows, orbit=True)
        with self.assertRaises(ValueError):
            score(log, self.rows, orbit=True)
        with self.assertRaises(ValueError):
            score([line.replace("in_vehicle=false", "in_vehicle=true") if "T12:00:04" in line else line
                   for line in log], rows, orbit=True)
        with self.assertRaises(ValueError):
            score([line.replace("T12:00:03", "T12:00:02") for line in log], rows, orbit=True)
        with self.assertRaises(ValueError):
            score(log, [line.replace("hold:lead", "free") if i < 7 else line
                        for i, line in enumerate(rows)], orbit=True)
        with self.assertRaises(ValueError):
            score(*capture(orbit=True, moving=False), orbit=True)

    def test_only_intervals_inside_the_route_count(self):
        row = score(iter(self.log), iter(self.rows))
        self.assertEqual(row["frames"], 696 + 600 + 798 + 400)
        self.assertEqual(row["seconds"], 57.92)
        self.assertAlmostEqual(row["avg_fps"], 2494 / 57.92, places=3)
        self.assertAlmostEqual(row["low1_fps"], 25000 / (60 + 24 * 40), places=3)
        self.assertEqual(row["p99_ms"], 40)
        self.assertEqual(row["max_ms"], 60)
        self.assertEqual(row["over_50_ms"], 1)
        self.assertEqual(row["dropped_draws"], 12)
        self.assertEqual(row["max_pso_block_ms"], 5)
        self.assertEqual(row["samples"], 11)

    def test_incomplete_repeated_or_overflowed_log(self):
        log = self.log
        broken = {
            "missing start": log[1:],
            "missing write": log[:-1],
            "missing completion": log[:-2] + log[-1:],
            "multiple runs": log + log,
            "partial": log[:-1] + [event(62, "BENCH_RECORD_PARTIAL")] + log[-1:],
            "overflow": log[:-1] + [log[-1].replace("overflowed=0", "overflowed=1")],
        }
        for case, bad in broken.items():
            with self.subTest(case=case), self.assertRaises(ValueError):
                score(bad, self.rows)

    def test_requires_locked_environment_and_ordered_holds(self):
        for old, new in (("weather=0", "weather=1"), ("clock=12:00", "clock=13:00"),
                         ("seconds=14.0", "seconds=13.0"), ("T12:00:17", "T12:00:18")):
            with self.subTest(old=old), self.assertRaises(ValueError):
                score((line.replace(old, new) for line in self.log), self.rows)
        with self.assertRaises(ValueError):
            score((line for line in self.log if "name=turn" not in line), self.rows)

    def test_no_movement(self):
        with self.assertRaises(ValueError):
            score(*capture(moving=False))

    def test_checks_every_sample_and_requires_two_per_hold(self):
        # Turn has just two samples. The setup sample cannot replace either one.
        sample = pose(19)
        for bad in ("", sample.replace("false", "true"), sample.replace("z=4.00", "z=nan"),
                    sample.replace("T12:00:19", "T12:00:24")):
            with self.subTest(replacement=bad), self.assertRaises(ValueError):
                score((bad if line == sample else line for line in self.log), self.rows)

    def test_truncated_csv_or_missing_columns(self):
        for rows in (self.rows[1:], self.rows[:-1], self.rows[:-1] + [self.rows[-1].rsplit(",", 1)[0]]):
            with self.assertRaises(ValueError):
                score(self.log, rows)

    def test_duplicate_or_skipped_title_frame_with_intact_timings(self):
        for offset in (-1, 1):
            rows = self.rows.copy()
            for i in (-2, -1):
                fields = rows[i].split(",")
                fields[3] = str(int(fields[3]) + offset)
                rows[i] = ",".join(fields)
            with self.subTest(offset=offset), self.assertRaises(ValueError):
                score(self.log, rows)

    def test_swapped_equal_duration_holds_in_log_or_csv(self):
        def swap(line):
            return line.replace("arc", "return") if "arc" in line else line.replace("return", "arc")

        with self.assertRaises(ValueError):
            score(map(swap, self.log), self.rows)
        with self.assertRaises(ValueError):
            score(self.log, map(swap, self.rows))

    def test_missing_or_short_csv_hold_even_with_the_right_frame_count(self):
        start = next(i for i, line in enumerate(self.rows) if "hold:turn" in line)
        for n in (50, 600):  # Shift one second or the whole turn into walk.
            rows = self.rows.copy()
            for i in range(start, start + n):
                rows[i] = rows[i].replace("hold:turn", "hold:walk")
            with self.subTest(frames=n), self.assertRaises(ValueError):
                score(self.log, rows)

    def test_invalid_frame_times_and_counters(self):
        for column, value in ((0, "nan"), (0, "2080"), (1, "inf"), (1, "0"), (1, "-20"), (1, "21"),
                              (4, "-1"), (5, "nan")):
            fields = self.rows[6].split(",")
            fields[column] = value
            rows = self.rows.copy()
            rows[6] = ",".join(fields)
            with self.subTest(column=column, value=value), self.assertRaises(ValueError):
                score(self.log, rows)


if __name__ == "__main__":
    unittest.main()
