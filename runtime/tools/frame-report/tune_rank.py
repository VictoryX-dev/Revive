"""Rank compute shaders on the graphics queue during a verified orbit."""
from collections import Counter
import math
from pathlib import Path
import re

from history import clean
import motion_gpu


COMPUTE = re.compile(r"compute ([0-9a-f]{16})")
NAMED = re.compile(r"(.+) \[compute ([0-9a-f]{16})\]")
REPLACED = re.compile(r'\bshader replaced\s+hash=("?)([0-9a-f]{16})\1(?=\s|$)')


def coverage(rows, results):
    """Partition measured cost once per program. Passing a screen saves no time by itself."""
    groups = {k: [] for k in ("replacement", "unscreened", "no_pass", "passed")}
    for row in rows:
        trials = results.get(row["hash"])
        if row["replaced"]:
            key = "replacement"
        elif not trials:
            key = "unscreened"
        elif any(t["status"] == "passed" for t in trials.values()):
            key = "passed"
        else:
            key = "no_pass"
        groups[key].append(row)
    return {k: dict(shaders=len(group), ms_per_frame=math.fsum(r["ms"] for r in group),
                    heaviest=[dict(hash=r["hash"], ms_per_frame=r["ms"]) for r in group[:5]])
            for k, group in groups.items()}


def rank(log: Path) -> list[dict]:
    """Weight by all measured frames, including windows where a shader was absent.

    The TSV gives timed dispatch stretches per frame to three decimals. Above
    1000 frames, distinct counts can round to the same value. Consecutive
    dispatches may share a stretch.
    """
    lines = log.read_text(encoding="utf-8-sig", errors="replace").splitlines()
    trace = log.with_suffix(".tsv").read_text(encoding="utf-8-sig").splitlines()
    with log.with_suffix(".csv").open(encoding="utf-8-sig", newline="") as frames:
        route = motion_gpu.analyze(lines, frames, trace, orbit=True)
    replaced = {match[2] for line in lines if (match := REPLACED.search(clean(line)))}

    totals, dispatches, windows = Counter(), Counter(), Counter()
    names = {}
    first, last = route["first"], route["last"]
    for index, (count, rows) in enumerate(motion_gpu.reports(trace), 1):
        if not first <= index <= last:
            continue
        if count > 1000:
            raise ValueError(f"report {index} exceeds 1000 frames for reliable stretch counts")
        seen = set()
        for label, ms, stretches in rows:
            # A gap can end in a named shader. Full matches also exclude
            # every row with the runtime's " (compute queue)" suffix.
            if label.startswith(("between lists:", "draws:", "layer:")):
                continue
            if match := COMPUTE.fullmatch(label):
                key = match[1]
            elif match := NAMED.fullmatch(label):
                key = match[2]
                names[key] = match[1]
            else:
                continue
            if key in seen:
                raise ValueError(f"duplicate graphics shader {key} in report {index}")
            seen.add(key)
            totals[key] += ms * count
            calls = stretches * count
            if not math.isfinite(totals[key]) or not math.isfinite(calls):
                raise ValueError(f"nonfinite shader total in report {index}")
            dispatches[key] += round(calls)
        windows.update(seen)

    return [
        dict(hash=key, ms=totals[key] / route["frames"], windows=windows[key],
             total_windows=last - first + 1, replaced=key in replaced,
             dispatches=dispatches[key], frames=route["frames"], name=names.get(key, ""))
        for key in sorted(totals, key=lambda k: (-totals[k], k))
    ]
