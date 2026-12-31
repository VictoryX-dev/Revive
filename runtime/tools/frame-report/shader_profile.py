"""Prepare frame-weighted gameplay timings for compile-shader-pack --card-times."""
import argparse
import collections
import math
from pathlib import Path
import re
import sys


HEADER = re.compile(r"# report (\d+), (\d+) frames")
PROGRAM = re.compile(r"(?:compute [0-9a-f]{16}|draws: (?:vertex|mesh) [0-9a-f]{16}(?: \+ pixel [0-9a-f]{16})?)")
QUAD_MASK = re.compile(r"(draws: (?:vertex|mesh) ([0-9a-f]{16})) \+ pixel \2-quad-mask")


def profile(lines, first, last):
    """Keep complete selected reports, including frames where a shader was absent."""
    if not 1 <= first <= last:
        raise ValueError("expected a positive, inclusive range of reports")
    current = None
    frames = total = 0
    rows = 0
    sums = collections.Counter()
    for line in lines:
        line = line.rstrip("\r\n")
        header = HEADER.fullmatch(line)
        if header:
            index, frames = map(int, header.groups())
            if current is not None and (index != current + 1 or not rows):
                raise ValueError(f"gap, duplicate or empty report after {current}")
            if current is None and index > first:
                raise ValueError("first requested report missing")
            current, rows = index, 0
            if first <= index <= last:
                if frames == 0:
                    raise ValueError(f"report {index} has no frames")
                total += frames
            continue
        if current is None or line.startswith("#"):
            raise ValueError("invalid card-times header")
        rows += 1
        if not first <= current <= last:
            continue
        fields = line.split("\t")
        if len(fields) != 4 or not fields[3]:
            raise ValueError(f"malformed row in report {current}")
        values = [float(x) for x in fields[:3]]
        if not all(math.isfinite(x) and x >= 0 for x in values):
            raise ValueError(f"invalid timing in report {current}")
        # A queue gap may name the preceding shader. Its time is unrelated
        # to how expensive that shader was. Keep only direct pipeline rows.
        name = fields[3].removesuffix(" (compute queue)")
        # A synthetic depth-only mask has no pixel program in the catalogue.
        mask = QUAD_MASK.fullmatch(name)
        if mask:
            name = mask[1]
        if PROGRAM.fullmatch(name) and values[0] > 0:
            sums[name] += values[0] * frames
    if current is None or current < last or (current == last and not rows):
        raise ValueError("last requested report missing or empty")
    if not sums:
        raise ValueError("selected reports contain no recognized program rows with positive timings")
    # The pack compiler reads the first and fourth fields. It attributes a
    # combined graphics row to both stages, so preserve each pair once.
    return total, "".join(f"{ms / total:.10f}\t0\t0\t{name}\n" for name, ms in sums.most_common())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trace", type=Path)
    parser.add_argument("--first", type=int, required=True, help="first gameplay report number")
    parser.add_argument("--last", type=int, required=True, help="last gameplay report number (inclusive)")
    parser.add_argument("--output", type=Path, required=True, help="new TSV path")
    args = parser.parse_args()
    try:
        with args.trace.open(encoding="utf-8-sig") as src:
            frames, text = profile(src, args.first, args.last)
        with args.output.open("x", encoding="utf-8", newline="\n") as dest:
            dest.write(text)
    except (OSError, ValueError) as exc:
        parser.error(str(exc))
    print(f"{frames} frames, {len(text.splitlines())} timed pipeline rows", file=sys.stderr)


if __name__ == "__main__":
    main()
