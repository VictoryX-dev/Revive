"""Validate a warmed, GPU-timed orbit before comparing shader captures."""
import csv
from pathlib import Path
import re

import frame_limit
from frame_report import timestamp
from history import clean
import motion_gpu
import startup
import walk


SETTINGS = {
    "texture_detail": {"full"},
    "frame_generation": {"off", "0", "false"},
    "ray_regeneration": {"on", "1", "true"},
    "upscaler": {"fsr"},
    "upscaler_mode": {"native"},
}
SHADER_FAILURE = re.compile(
    r"\bshaders?\b.*?\b(?:failed|failure|error|refused(?!=)|no translation|does not translate)\b"
    r"|shader replacements:.*\brefused=(?!0(?:\s|$))"
    r"|failed to (?:compile|translate).*shader|quad mask variant: does not translate"
    r"|host (?:mesh |graphics |compute )?pipeline: refused|signature link failed", re.I)
PSO_WAITS = ("pipeline wait:", "waited for its pipeline in play",
             "waited for it past the frame's budget", "title threads waited for pipelines being made")


def _settings(line):
    # One stdout line lists saved values first and environment overrides last.
    saved, _, fixed = line.lower().partition("fixed by the environment:")
    for key, allowed in SETTINGS.items():
        if not re.search(rf"\b{key}\b", line, re.I):
            continue
        pattern = rf"\b{key}\s*=\s*([^\s,;]*)"
        values = re.findall(pattern, fixed) or re.findall(pattern, saved)
        if any(value not in allowed for value in values):
            raise ValueError(f"unexpected {key} setting")
        if ("menu:" in saved and "->" in saved and "at the next start" not in saved
                or "given at once" in saved and not saved.endswith("; it took no change")):
            raise ValueError(f"{key} changed during the session")


def _check_log(lines):
    warm = startup.profile(lines)
    if (not warm["loaded_with_blob"] or warm["created_without_blob"] != 0
            or not warm["shader_cache_hits"] or warm["shader_cache_misses"] != 0):
        raise ValueError("expected warm pipeline and shader caches")

    ready = active = False
    start = end = None
    probes = []
    for line in lines:
        if line.startswith("settings") or re.match(r"(?:texture_detail|frame_generation|ray_regeneration)\s*=", line):
            _settings(line)
        if SHADER_FAILURE.search(line):
            raise ValueError("shader or pipeline failure")
        if startup.RELEASE in line:
            ready = True
        if "FSR Ray Regeneration:" in line:
            if re.search(r"FSR Ray Regeneration: active\b", line):
                active = True
                if "render=" in line and not re.search(r"\brender=2560x1440(?:\s|$)", line):
                    raise ValueError("unexpected Ray Regeneration render size")
            elif re.search(r"fell back|falling back|failed|disabled|\boff\b", line, re.I):
                # The first frame can fall back before FSR has its parameters.
                active = False
                if start is not None and end is None:
                    raise ValueError("Ray Regeneration failed during movement")
        if "BENCH_STEP: hold input" in line and re.search(r"\bname=walk\b", line):
            if not ready or not active:
                raise ValueError("expected warm pipelines and active FSR Ray Regeneration before walk")
            start = timestamp(line.split()[0])
        elif "BENCH_COMPLETE:" in line:
            end = timestamp(line.split()[0])
        if start is None or end is not None:
            continue
        if any(marker in line for marker in PSO_WAITS):
            raise ValueError("pipeline wait during movement")
        if "dropped per frame:" in line:
            if (not re.search(r"dropped per frame: 0(?:\.0+)?(?=\s|;|$)", line)
                    or re.search(r"\b[1-9]\d* indirect executions", line)):
                raise ValueError("dropped draws during movement")
        if motion_gpu.MARK in line:
            stamp = timestamp(line.split()[0])
            report = motion_gpu.REPORT.match(line.partition(motion_gpu.MARK)[2])
            if (not report or stamp < start or (probes and stamp <= probes[-1])
                    or not int(report[2]) or not int(report[4])):
                raise ValueError("invalid GPU timing report during movement")
            # Only the first window can overlap the excluded lead-in.
            if probes and (report[1] != "per frame over" or float(report[7])):
                raise ValueError("incomplete GPU timing report during movement")
            probes.append(stamp)
    duration = sum(seconds for _, seconds in walk.HOLDS)
    if start is None or end is None or abs((end - start).total_seconds() - duration) > 1:
        raise ValueError("unexpected orbit duration")
    if len(probes) < 2 or probes[-1] > end:
        raise ValueError("missing complete GPU timing window during movement")


def _interruption(log, lines):
    """Locate only interruptions inside scored intervals, ignoring setup and exit."""
    events = []

    def inspect(row):
        wait, drops = float(row["pso_blocked_ms"]), int(row["dropped_draws"])
        if wait or drops:
            events.append((wait, drops, row))

    with log.with_suffix(".csv").open(encoding="utf-8-sig", newline="") as frames:
        walk.score(lines, frames, orbit=True, on_frame=inspect)
    if not events:
        return "frame counters changed while reading the capture"
    wait, drops, row = max(events, key=lambda e: e[:2])
    return (f"{log.stem} has {len(events)} affected frame(s). Peak interruption at "
            f"{row['segment']} frame {row['title_frame']} with {wait:.3f} ms PSO wait "
            f"and {drops} dropped draws")


def validate(log: Path) -> dict:
    """Return the unchanged frame_limit report for a qualifying log and sibling CSV."""
    try:
        lines = log.read_text(encoding="utf-8-sig").splitlines()
        stdout = log.with_suffix(".out")
        if stdout != log and stdout.exists():
            lines.extend(stdout.read_text(encoding="utf-8-sig").splitlines())
        with log.with_suffix(".csv").open(encoding="utf-8-sig", newline="") as frames:
            report = frame_limit.analyze(lines, frames, orbit=True)
    except (OSError, csv.Error, OverflowError) as exc:
        raise ValueError(f"invalid capture: {exc}") from exc
    if report["resolution"] != "2560x1440":
        raise ValueError("expected native 2560x1440")
    if report["title_cap"] != 120 or abs(report["selected_ms"] - 1000 / 120) > 0.001:
        raise ValueError("expected a 120 FPS cap and clock")
    if not report["gpu_probe"]:
        raise ValueError("missing GPU timing probe")
    if report["score"]["dropped_draws"] or report["score"]["max_pso_block_ms"]:
        raise ValueError("dropped draws or PSO blocking during movement. " + _interruption(log, lines))
    _check_log([clean(line) for line in lines])
    return report
