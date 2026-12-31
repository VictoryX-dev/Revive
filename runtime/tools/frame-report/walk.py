"""Score a controller walk only when the log confirms movement on foot."""
import argparse
import csv
import math
from pathlib import Path
import re
import statistics
import sys

from frame_report import timestamp
from history import clean
from spots import number

HOLDS = (("walk", 14), ("turn", 12), ("arc", 16), ("return", 16))
TAGS = tuple("hold:" + name for name, _ in HOLDS)
LEAD = ("lead", 4)
COLUMNS = {"t_ms", "frame_ms", "title_frame", "segment", "dropped_draws", "pso_blocked_ms"}


def motion(lines, *, orbit=False, on_position=None):
    """Use player positions to distinguish walking from stationary camera movement."""
    holds, positions = [], []
    lead = None
    started = locked = complete = False
    count = None
    for raw in lines:
        line = clean(raw)
        if "BENCH_START:" in line:
            if started:
                raise ValueError("expected one launch")
            started = True
        elif ("BENCH_RECORD_PARTIAL" in line or "BENCH_ERROR:" in line or
              "BENCH_STEP: noclip" in line or "host GPU failure:" in line or
              re.search(r"\bBENCH_\w*FAILED\b", line)):
            raise ValueError("failed or incompatible recording")
        elif "BENCH_ENV_APPLIED" in line:
            if not started or locked or "clock=12:00, weather=0 (locked)" not in line:
                raise ValueError("expected the walk's time and weather")
            locked = True
        elif "BENCH_STEP: hold input" in line:
            name = re.search(r"\bname=(\w+)\b", line)
            if not locked or complete or not name or len(holds) >= len(HOLDS):
                raise ValueError("unexpected hold order or duration")
            step = name[1], number(line, "seconds")
            at = timestamp(line.split()[0])
            if orbit and lead is None:
                if step != LEAD:
                    raise ValueError("expected orbit lead-in")
                lead = at
                continue
            if step != HOLDS[len(holds)]:
                raise ValueError("unexpected hold order or duration")
            if not holds and lead is not None and abs((at - lead).total_seconds() - LEAD[1]) > 0.6:
                raise ValueError("wrong orbit lead-in duration")
            holds.append(at)
        elif "BENCH_COORDS:" in line and (holds or lead is not None) and not complete:
            if not re.search(r"\bin_vehicle=false\b", line):
                raise ValueError("expected movement on foot")
            point = []
            for axis in "xyz":
                value = re.search(rf"\b{axis}=(-?\d+(?:\.\d+)?)(?=\s|$)", line)
                if not value or not math.isfinite(float(value[1])):
                    raise ValueError("missing or invalid coordinates")
                point.append(float(value[1]))
            positions.append((timestamp(line.split()[0]), point))
        elif "BENCH_COMPLETE:" in line:
            if complete or len(holds) != len(HOLDS):
                raise ValueError("incomplete or duplicate walk")
            complete = True
        elif "BENCH_RECORD_WRITTEN" in line:
            if not complete or count is not None or number(line, "overflowed") != 0:
                raise ValueError("incomplete or overflowed recording")
            count = number(line, "frames")
    if not count:
        raise ValueError("missing completed recording")
    if any(b[0] <= a[0] for a, b in zip(positions, positions[1:])):
        raise ValueError("unordered coordinate samples")
    samples = 0
    for i, (name, seconds) in enumerate(HOLDS):
        if i and abs((holds[i] - holds[i - 1]).total_seconds() - HOLDS[i - 1][1]) > 0.6:
            raise ValueError("gap between holds")
        points = [(t, p) for t, p in positions if 0 <= (t - holds[i]).total_seconds() < seconds
                  and (i + 1 == len(holds) or t < holds[i + 1])]
        if len(points) < 2 or any(math.dist(a, b) <= 1 for (_, a), (_, b) in zip(points, points[1:])):
            raise ValueError(f"unconfirmed movement during {name}")
        if on_position is not None:
            for point in points:
                on_position(point)
        samples += len(points)
    return count, samples


def score(log_lines, csv_lines, *, orbit=False, on_frame=None, on_position=None):
    expected, samples = motion(log_lines, orbit=orbit, on_position=on_position)
    rows = csv.DictReader(csv_lines, strict=True)
    if (not rows.fieldnames or not COLUMNS.issubset(rows.fieldnames)
            or len(set(rows.fieldnames)) != len(rows.fieldnames)):
        raise ValueError("missing or duplicate frame columns")
    durations = [0.0] * len(HOLDS)
    times = []
    peak_block = 0.0
    dropped = count = 0
    previous = None
    segment = -1
    lead_ms = None
    for row in rows:
        count += 1
        if None in row or None in row.values():
            raise ValueError("incomplete CSV row")
        at, ms, blocked = (float(row[key]) for key in ("t_ms", "frame_ms", "pso_blocked_ms"))
        frame, drops = int(row["title_frame"]), int(row["dropped_draws"])
        if (not all(map(math.isfinite, (at, ms, blocked))) or ms <= 0
                or min(at, blocked, frame, drops) < 0):
            raise ValueError("invalid frame data")
        if previous is not None:
            last, index = previous
            # t_ms and frame_ms are rounded independently to microseconds.
            if frame != index + 1 or at <= last or abs(at - last - ms) > 0.0011:
                raise ValueError("gap or duplicate in frame data")
        previous = at, frame
        tag = row["segment"]
        if segment == -1 and lead_ms is None and tag in ("env", "free"):
            continue
        if orbit and segment == -1 and tag == "hold:" + LEAD[0]:
            # The first interval can include a stall from player setup.
            lead_ms = 0.0 if lead_ms is None else lead_ms + ms
            continue
        if tag == "exit" and segment >= len(TAGS) - 1:
            segment = len(TAGS)
            continue
        if tag not in TAGS:
            raise ValueError("unexpected recording segment")
        current = TAGS.index(tag)
        if current != segment:
            if current != segment + 1:
                raise ValueError("unexpected hold order")
            segment = current
            if segment == 0:
                if orbit and (lead_ms is None or abs(lead_ms - LEAD[1] * 1000) > 600):
                    raise ValueError("missing or incomplete orbit lead-in")
                # The first interval straddles the end of the player setup.
                continue
        durations[segment] += ms
        times.append(ms)
        if on_frame is not None:
            on_frame(row)
        dropped += drops
        peak_block = max(peak_block, blocked)
    if count != expected or any(abs(ms - seconds * 1000) > 600
                                for ms, (_, seconds) in zip(durations, HOLDS)):
        raise ValueError("frame count or hold duration mismatch")
    times.sort()
    size = len(times)
    return dict(frames=size, samples=samples, seconds=round(sum(times) / 1000, 3),
                avg_fps=round(1000 / statistics.fmean(times), 3),
                low1_fps=round(1000 / statistics.fmean(times[-math.ceil(size / 100):]), 3),
                p99_ms=times[math.ceil(0.99 * size) - 1], max_ms=times[-1],
                over_50_ms=sum(x > 50 for x in times), dropped_draws=dropped,
                max_pso_block_ms=peak_block)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--orbit", action="store_true", help="require and exclude orbit.toml's four-second lead-in")
    parser.add_argument("logs", nargs="+", type=Path, help="each run.log must have a matching run.csv")
    args = parser.parse_args()
    reports = []
    for i, path in enumerate(args.logs, 1):
        if path.suffix.lower() == ".csv":
            parser.error(f"run {i} requires the log path, not its CSV")
        try:
            with path.open(encoding="utf-8-sig", errors="replace") as log, \
                    path.with_suffix(".csv").open(encoding="utf-8-sig", newline="") as frames:
                reports.append(dict(run=i, **score(log, frames, orbit=args.orbit)))
        except (OSError, ValueError, csv.Error) as exc:
            parser.error(f"run {i} could not be scored ({exc})")
    writer = csv.DictWriter(sys.stdout, fieldnames=list(reports[0]), lineterminator="\n")
    writer.writeheader()
    writer.writerows(reports)


if __name__ == "__main__":
    main()
