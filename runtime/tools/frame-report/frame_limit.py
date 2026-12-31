"""Compare the title's applied cap, selected clock and actual frames during movement."""
import argparse
import csv
import json
import math
from pathlib import Path
import re
import statistics

from history import clean, native_profile
import walk


def clock_ms(lines):
    """Use the last clock selected before walking, including any settings reapply."""
    selected = None
    moving = False
    for line in lines:
        if "BENCH_STEP: hold input" in line and re.search(r"\bname=walk\b", line):
            if selected is None:
                raise ValueError("no selected frame clock before movement")
            moving = True
        if "BENCH_COMPLETE:" in line:
            break
        if ("frame interval: requested and selected" in line or
                "frame interval: the settings' frame-rate cap changed" in line):
            match = re.search(r"\bselected=(\d+(?:\.\d+)?)ms\b", line)
            if not match or not 0 < float(match[1]) < math.inf:
                raise ValueError("invalid or unsupported clock duration")
            value = float(match[1])
            if moving and value != selected:
                raise ValueError("clock changed during measurement")
            selected = value
    if not moving:
        raise ValueError("missing walk start")
    return selected


def metrics(rows):
    times = [float(r["frame_ms"]) for r in rows]
    return dict(frames=len(rows), fps=round(1000 / statistics.fmean(times), 3),
                **{k: round(statistics.fmean(float(r[k]) for r in rows), 4)
                   for k in ("draws", "card_idle_ms", "gpu_wait_ms", "submit_cpu_ms")})


def route_motion(points):
    """Measure straight-line displacement between sampled poses, including turns."""
    seconds = (points[-1][0] - points[0][0]).total_seconds()
    steps = [(math.dist(a, b), (end - start).total_seconds())
             for (start, a), (end, b) in zip(points, points[1:])]
    distance = math.fsum(d for d, _ in steps)
    return dict(sampled_seconds=round(seconds, 3), displacement_sum_m=round(distance, 3),
                mean_mps=round(distance / seconds, 3),
                peak_interval_mps=round(max(d / dt for d, dt in steps), 3))


def slowest_frame(rows):
    """Keep simultaneous counters together, even if another frame waited longer."""
    row = max(rows, key=lambda r: float(r["frame_ms"]))
    start = float(rows[0]["t_ms"]) - float(rows[0]["frame_ms"])
    return dict(segment=row["segment"], title_frame=int(row["title_frame"]),
                end_ms=round(float(row["t_ms"]) - start, 3),
                draws=int(row["draws"]), dropped_draws=int(row["dropped_draws"]),
                **{name: float(row[name]) for name in (
                    "frame_ms", "card_idle_ms", "gpu_wait_ms", "pso_blocked_ms", "submit_cpu_ms")})


def scheduling(lines):
    """Keep title-side scheduling distinct from the host queue policy."""
    titles = {m.groups() for line in lines if (m := re.search(
        r"recording threads: (\d+) \(.*?async compute (enabled|off)\b", line))}
    queues = {m[1] for line in lines if (m := re.search(
        r"title compute queue policy\b.*?\bmode=(\w+)", line))}
    if len(titles) > 1 or len(queues) > 1:
        raise ValueError("ambiguous recording or queue configuration")
    workers, state = next(iter(titles), (None, None))
    return dict(workers=int(workers) if workers else None,
                title_async=state == "enabled" if state else None,
                queue=next(iter(queues), None))


def analyze(log, frames, *, orbit=False):
    lines = [clean(line) for line in log]
    output, version, adapter, cap = native_profile(lines)
    selected = clock_ms(lines)
    swaps = [re.search(r"\btearing=(true|false)\b", s) for s in lines
             if "swap chain: presenting to a window" in s]
    if len(swaps) != 1 or not swaps[0]:
        raise ValueError("missing or ambiguous tearing state")
    rows, positions = [], []
    score = walk.score(lines, frames, orbit=orbit, on_frame=rows.append,
                       on_position=positions.append)
    for row in rows:
        try:
            if int(row["draws"]) < 0 or not all(0 <= float(row[k]) < math.inf
                    for k in ("card_idle_ms", "gpu_wait_ms", "submit_cpu_ms")):
                raise ValueError("invalid frame counters")
        except KeyError as exc:
            raise ValueError(f"missing counter {exc}") from exc
    # A single short catch-up frame does not demonstrate sustained throughput.
    # The first measured interval starts at the end of the excluded boundary frame.
    if len(rows) < 60:
        raise ValueError("need at least 60 complete intervals")
    times = [float(r["frame_ms"]) for r in rows]
    windows = [math.fsum(times[i:i + 60]) for i in range(len(times) - 59)]
    bands = {}
    for name, low, high in (("under_5000", 0, 5000), ("5000_6999", 5000, 7000),
                            ("7000_plus", 7000, math.inf)):
        batch = [r for r in rows if low <= int(r["draws"]) < high]
        if batch:
            bands[name] = metrics(batch)
    return dict(resolution=output, fsr=version, adapter=adapter, title_cap=cap,
                selected_ms=selected, tearing=swaps[0][1] == "true",
                gpu_probe=any("(REVIVE_CARD_TIMES)" in line for line in lines),
                fastest_60_ms=round(min(windows), 3),
                under_950ms_pct=round(100 * sum(t < 950 for t in windows) / len(windows), 2),
                score=score, overall=metrics(rows), by_draws=bands,
                motion=route_motion(positions), slowest_frame=slowest_frame(rows),
                **scheduling(lines))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--orbit", action="store_true")
    parser.add_argument("logs", nargs="+", type=Path)
    args = parser.parse_args()
    reports = []
    for i, path in enumerate(args.logs, 1):
        try:
            log = path.read_text(encoding="utf-8-sig", errors="replace").splitlines()
            stdout = path.with_suffix(".out")
            if stdout.exists():
                log += stdout.read_text(encoding="utf-8-sig", errors="replace").splitlines()
            with path.with_suffix(".csv").open(encoding="utf-8-sig", newline="") as frames:
                reports.append(analyze(log, frames, orbit=args.orbit))
        except (OSError, ValueError, csv.Error) as exc:
            parser.error(f"run {i}: {exc}")
    print(json.dumps(reports, indent=2))


if __name__ == "__main__":
    main()
