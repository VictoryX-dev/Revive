"""Print a Markdown comparison of two ReVIve run logs, without their paths."""
import argparse
from pathlib import Path
from statistics import median

from frame_report import summarize, windows


def column(lines):
    rows = list(windows(lines, details=True))
    summary = summarize(rows)
    heavy = [r for r in rows if (r.get("draws") or 0) >= 8000]
    jitter = [r["d95"] for r in rows if r.get("d95") is not None]
    memory = [r["local_mib"] for r in rows if r.get("local_mib") is not None]

    def covered(value, count):
        return value if count == len(rows) else f"{value} ({count}/{len(rows)})"

    def timing(key):
        value = summary[key]
        return "n/a" if value is None else covered(f"{value:.2f}", summary["coverage"][key])

    return {
        "Complete windows": str(len(rows)),
        "FPS": f"{summary['fps']:.2f}",
        "FPS (>=8000 draws/frame)": (
            f"{summarize(heavy)['fps']:.2f} ({len(heavy)}/{len(rows)})" if heavy else "n/a"
        ),
        "Median window d95 (ms)": covered(f"{median(jitter):.2f}", len(jitter)) if jitter else "n/a",
        "CPU preparation (ms/frame)": timing("prep"),
        "GPU graphics queue (ms/frame)": timing("gpu"),
        "Peak reported local memory (MiB)": covered(f"{max(memory):.0f}", len(memory)) if memory else "n/a",
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    args = parser.parse_args()

    def read(path):
        try:
            with path.open(encoding="utf-8-sig", errors="replace") as src:
                return column(src)
        except (ValueError, OSError) as exc:
            parser.error(f"{path.name}: {exc}")

    before, after = read(args.before), read(args.after)
    print("| Metric | Before | After |")
    print("| :--- | ---: | ---: |")
    for key in before:
        print(f"| {key} | {before[key]} | {after[key]} |")
