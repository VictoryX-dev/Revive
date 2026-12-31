"""Decide whether repeated, paired gameplay captures support a shader change."""
import math
from statistics import median
import sys


FIELDS = ("ms", "calls", "fps", "p99_ms", "windows", "total_windows")
# Only absorb floating point roundoff at inclusive thresholds.
EPS = 1e-12


def _invalid(reason):
    return dict(accepted=False, reasons=[reason], median_gain_ms=0.0, median_gain_pct=0.0)


def score(pairs: list[tuple[dict, dict]]) -> dict:
    """Score baseline/candidate pairs, giving each independent run equal weight.

    The caller must verify capture identity and the shader, queue and route.
    Reusing a run object is detectable here, copying a capture's metrics is not.
    Invalid input has no usable gain and returns zeros for both medians.
    """
    if not pairs:
        return _invalid("need at least 3 independent pairs")
    seen = set()
    reasons = []
    gains_ms, gains_pct, fps_ratios, p99_ratios = [], [], [], []
    wins = 0
    for i, pair in enumerate(pairs, 1):
        if not isinstance(pair, (tuple, list)) or len(pair) != 2:
            return _invalid(f"pair {i} needs a baseline and candidate")
        for side, run in zip(("baseline", "candidate"), pair):
            if not isinstance(run, dict):
                return _invalid(f"pair {i} missing {side} metrics")
            if id(run) in seen:
                return _invalid(f"pair {i} reuses a run, expected independent captures")
            seen.add(id(run))
            for key in FIELDS:
                value = run.get(key)
                if type(value) not in (int, float) or not 0 < value <= sys.float_info.max:
                    return _invalid(f"pair {i} {side} needs finite positive {key}")
            n, total = run["windows"], run["total_windows"]
            if int(n) != n or int(total) != total or n > total:
                return _invalid(f"pair {i} {side} has invalid window counts")
            if n < 5 or n / total < 0.90:
                reasons.append(f"pair {i} {side} needs at least 5 shader windows and 90% coverage")

        base, trial = pair
        # Five-second report boundaries can move by one window between launches.
        coverage = base["windows"] / base["total_windows"]
        trial_coverage = trial["windows"] / trial["total_windows"]
        if abs(base["total_windows"] - trial["total_windows"]) > 1:
            reasons.append(f"pair {i} differs by more than one total window")
        if abs(coverage - trial_coverage) > 0.05 + EPS:
            reasons.append(f"pair {i} window coverage differs by more than 5 percentage points")
        calls_ratio = trial["calls"] / base["calls"]
        if not 0.97 - EPS <= calls_ratio <= 1.03 + EPS:
            reasons.append(f"pair {i} calls per frame differ by more than 3%")

        gain = base["ms"] - trial["ms"]
        pct = gain / base["ms"] * 100
        fps = trial["fps"] / base["fps"]
        p99 = trial["p99_ms"] / base["p99_ms"]
        if not all(map(math.isfinite, (pct, fps, p99, calls_ratio))):
            return _invalid(f"pair {i} has a non-finite ratio")
        gains_ms.append(gain)
        gains_pct.append(pct)
        fps_ratios.append(fps)
        p99_ratios.append(p99)

        # A lower dispatch count alone can reduce time per frame.
        if gain <= 0 or trial["ms"] / base["ms"] >= calls_ratio - EPS:
            reasons.append(f"pair {i} must improve shader time per frame and per call")
        if gain >= 0.005 - EPS and pct >= 5 - EPS:
            wins += 1
        if fps < 0.97 - EPS:
            reasons.append(f"pair {i} FPS fell by more than 3%")
        if p99 > 1.05 + EPS:
            reasons.append(f"pair {i} frame p99 rose by more than 5%")

    if len(pairs) < 3:
        reasons.append("need at least 3 independent pairs")
    if 3 * wins < 2 * len(pairs):
        reasons.append("at least two thirds of pairs must save both 0.005 ms/frame and 5%")
    if median(fps_ratios) < 0.99 - EPS:
        reasons.append("median paired FPS loss exceeds 1%")
    if median(p99_ratios) > 1.02 + EPS:
        reasons.append("median paired frame p99 increase exceeds 2%")
    ms, pct = median(gains_ms), median(gains_pct)
    if not math.isfinite(ms) or not math.isfinite(pct):
        return _invalid("non-finite median gain")
    return dict(accepted=not reasons, reasons=reasons, median_gain_ms=ms, median_gain_pct=pct)
