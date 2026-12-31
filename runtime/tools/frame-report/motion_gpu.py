"""Measure only complete GPU timing windows within a verified controller route."""
import argparse
from collections import Counter
import csv
import json
import math
from pathlib import Path
import re

from frame_report import timestamp
from history import clean
from shader_profile import HEADER
import walk


MARK = "the card's time by what ran (REVIVE_CARD_TIMES), "
REPORT = re.compile(
    r"(per frame over|partial, may include earlier work across) (\d+) frames: "
    r"graphics queue (\d+\.\d+) ms in (\d+) kinds, compute queue (\d+\.\d+) ms in "
    r"(\d+) kinds, (\d+\.\d+) marks not taken"
)
QUEUES = ("graphics", "compute")
RR = "layer: FSR Ray Regeneration"
LAYER = "the title's frame in the layer (REVIVE_CARD_TIMES), per frame over "


def graphics_group(label):
    """Classify graphics queue work by the recorded label."""
    if label.startswith("draws:"):
        return "draws"
    if label.startswith("compute "):
        return "dispatches"
    if label == RR or label.startswith(RR + " "):
        return "ray regeneration"
    if label == "layer: FSR upscaling":
        return "FSR upscaling"
    return "other"


def layer_costs(line):
    """Optional CPU evidence. Never infer zero waits from missing counters."""
    values = {}
    for label in ("the present", "polls of a frame event", "blocking waits for a frame event"):
        match = re.search(rf"{label} (\d+\.\d+) \(", line)
        if match:
            values[label] = float(match[1])
    slept = re.search(r"a frame slept, (\d+\.\d+) ms", line)
    if slept:
        values["sleeps during event waits"] = float(slept[1])
    return values


def reports(lines):
    """Match the full TSV to the queue totals, including startup and empty reports."""
    current = 0
    for line in lines:
        header = HEADER.fullmatch(line.rstrip("\r\n"))
        if header:
            if current:
                yield frames, rows
            current += 1
            index, frames = map(int, header.groups())
            if index != current or not frames:
                raise ValueError("expected consecutive nonempty reports starting at 1")
            rows = []
            continue
        fields = line.rstrip("\r\n").split("\t")
        if not current or len(fields) != 4 or not fields[3]:
            raise ValueError("invalid GPU timing row")
        ms, count, peak = map(float, fields[:3])
        if not all(math.isfinite(x) and x >= 0 for x in (ms, count, peak)):
            raise ValueError("invalid GPU timing")
        rows.append((fields[3], ms, count))
    if current:
        yield frames, rows


def analyze(log, frame_rows, trace, *, orbit=False, compute=()):
    requested = set(compute)
    if any(not re.fullmatch(r"[a-f0-9]{16}", key) for key in requested):
        raise ValueError("expected a 16-digit lowercase compute shader hash")
    kernels = {f"compute {key}": key for key in requested}
    lines = [clean(line) for line in log]
    walk.score(lines, frame_rows, orbit=orbit)
    start = end = None
    windows = []
    calls = {}
    for line in lines:
        if "BENCH_STEP: hold input" in line and re.search(r"\bname=walk\b", line):
            start = timestamp(line.split()[0])
        elif "BENCH_COMPLETE:" in line:
            end = timestamp(line.split()[0])
        elif MARK in line:
            stamp = timestamp(line.split()[0])
            match = REPORT.match(line.partition(MARK)[2])
            if not match or (windows and stamp <= windows[-1][0]):
                raise ValueError("invalid or unordered GPU report")
            windows.append((stamp, match))
        elif LAYER in line and windows:
            # The runtime emits this after its queue report. Skip ambiguous pairs
            # if startup omitted empty reports or log streams are interleaved.
            stamp, match = windows[-1]
            delay = (timestamp(line.split()[0]) - stamp).total_seconds()
            index = len(windows)
            paired = line.partition(LAYER)[2].startswith(match[2] + " frames:")
            calls[index] = (layer_costs(line) if paired and 0 <= delay <= 0.1
                            and index not in calls else {})
    if start is None or end is None or abs((end - start).total_seconds() - sum(s for _, s in walk.HOLDS)) > 1:
        raise ValueError("unexpected route duration")

    sums = Counter()
    graphics, cpu, coverage = Counter(), Counter(), Counter()
    kernel_ms, kernel_calls, kernel_reports = Counter(), Counter(), Counter()
    selected = []
    frames = 0
    data = reports(trace)
    for index, (stamp, match) in enumerate(windows, 1):
        count, rows = next(data, (None, None))
        if count != int(match[2]):
            raise ValueError(f"missing report or frame count mismatch at {index}")
        keep = index > 1 and start <= windows[index - 2][0] and stamp <= end
        if keep and (match[1] != "per frame over" or float(match[7])):
            raise ValueError(f"incomplete GPU marks at {index}")
        totals, kinds = Counter(), Counter()
        seen = set()
        for label, ms, stretches in rows:
            queue = QUEUES[int(label.endswith(" (compute queue)"))]
            label = label.removesuffix(" (compute queue)")
            if label == "between lists":
                if keep:
                    sums[queue + " gaps ms"] += ms * count
                continue
            if label.startswith("between lists:"):
                continue  # Subtotals overlap. None of these gaps are in queue sums.
            totals[queue] += ms
            kinds[queue] += 1
            if keep and queue == "graphics":
                graphics[graphics_group(label)] += ms * count
            if keep and label in kernels:
                # Only direct program rows count. A gap can also name a shader.
                key = (kernels[label], queue)
                seen.add(key)
                kernel_ms[key] += ms * count
                kernel_calls[key] += stretches * count
            if keep and label in (RR, RR + " prepare", RR + " dispatch", RR + " scatter", RR + " recovery"):
                sums[label + " ms"] += ms * count
                sums[label + " stretches"] += stretches * count
        for queue, pos in zip(QUEUES, (3, 5)):
            # TSV rows are rounded to 5 decimals, the log total to 2.
            if (kinds[queue] != int(match[pos + 1]) or
                    abs(totals[queue] - float(match[pos])) > 0.005001 + kinds[queue] * 0.000005):
                raise ValueError(f"{queue} queue mismatch at report {index}")
            if keep:
                sums[queue + " queue ms"] += totals[queue] * count
        if keep:
            frames += count
            selected.append(index)
            kernel_reports.update(seen)
            for name, value in calls.get(index, {}).items():
                cpu[name] += value * count
                coverage[name] += count
    if next(data, None) is not None or not frames:
        raise ValueError("extra GPU reports or no complete gameplay window")
    result = dict(first=selected[0], last=selected[-1], frames=frames,
                  graphics_ms={k: round(v / frames, 5) for k, v in graphics.most_common()},
                  layer_calls_ms={k: round(v / frames, 5) for k, v in cpu.items()
                                  if coverage[k] == frames},
                  per_frame={k: round(v / frames, 3 if k.endswith(" stretches") else 5)
                             for k, v in sorted(sums.items())})
    if requested:
        missing = requested - {key for key, _ in kernel_ms}
        if missing:
            raise ValueError("compute shaders absent during movement: " + ", ".join(sorted(missing)))
        result["compute_shaders"] = [
            dict(shader=key, queue=queue, reports=kernel_reports[key, queue],
                 ms=round(total / frames, 6), stretches=round(kernel_calls[key, queue] / frames, 4))
            for (key, queue), total in sorted(kernel_ms.items())
        ]
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("trace", type=Path)
    parser.add_argument("--orbit", action="store_true")
    parser.add_argument("--compute", action="append", default=[], metavar="HASH",
                        help="include a compute shader's per-frame cost by queue, repeatable")
    args = parser.parse_args()
    try:
        with args.log.open(encoding="utf-8-sig", errors="replace") as log, \
                args.log.with_suffix(".csv").open(encoding="utf-8-sig", newline="") as frame_rows, \
                args.trace.open(encoding="utf-8-sig") as trace:
            result = analyze(log, frame_rows, trace, orbit=args.orbit, compute=args.compute)
    except (OSError, ValueError, csv.Error) as exc:
        parser.error(str(exc))
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
