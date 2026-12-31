"""Compare native FSR Series X title frames in old logs by draws per frame."""
import argparse
import csv
from pathlib import Path
import re
import statistics
import sys

from spots import DISPATCH


def clean(line):
    return re.sub(r"\x1b\[[0-9;]*m", "", line).lstrip("\ufeff").strip()


GENERATION = re.compile(
    r"frame generation(?: \(proxy\))?: (?:on\b|context made|feature made)"
    r"|frame generation (?:shown:|active\b|by \S+ at the start|was turned on or off)"
    r"|pictures a second shown|\bgenerated_each=[1-9]\d*\b"
    r"|XeFG: SDK reported generated frames"
    r"|DLSS Frame Generation switched(?!.*\bon=false\b)", re.I)
RATES = re.compile(r": per second (\d+(?:\.\d+)?) frames generated"
                   r"(?: by DLSS and (\d+(?:\.\d+)?) by FSR)?")
STREAMLINE = re.compile(r"Streamline frame generation: (\d+) presents .*?\b(\d+) frames shown by DLSS-G")


def generation_used(line):
    # A proxy can be installed while generation is off. DLSS-G counts the
    # title's presents too, and the diagnostic rates can share a single line.
    lower = line.lower()
    if "generat" not in lower and "pictures a second shown" not in lower:
        return False
    if GENERATION.search(line):
        return True
    if match := STREAMLINE.search(line):
        return 0 < int(match[1]) < int(match[2])
    if match := RATES.search(line):
        return any(float(rate) > 0 for rate in match.groups() if rate)
    return False


DISPLAY = re.compile(r"\b(?:frame_rate|resolution|sync_interval|display_mode|scaling_mode"
                     r"|upscaler|upscaler_mode|frame_generation)\b")
FSR = re.compile(r'\bupscaler=(?:"FSR"|FSR)(?=\s|$)')


def display_changed(line, *, cap=60):
    if "swap chain: buffers made again for another size or format" in line:
        return True
    if "upscaler: the settings' choice taken at the title's frame reset" in line:
        # Also logged on startup, when FSR at native scale is expected.
        return not (FSR.search(line) and re.search(r"\bscale=1(?:\.0+)?(?=\s|$)", line))
    if "frame interval: the settings' frame-rate cap changed" in line:
        return not re.search(rf"\brate={cap}\b", line)
    if not line.startswith("settings"):
        return False
    if "given at once " in line:
        return bool(DISPLAY.search(line)) and not line.endswith("; it took no change")
    # Layer options can change without ever going through the title's manager.
    # Alt+Enter applies now, even when the new mode is also saved for next time.
    if "Alt+Enter: display_mode ->" in line:
        return True
    if "menu: " in line:
        change = line.split("menu: ", 1)[1].split(";", 1)[0]
        return bool(DISPLAY.match(change)) and "->" in change and "at the next start" not in change
    return False


def profile(lines):
    output, version, adapter, cap = native_profile(lines)
    if cap != 60:
        raise ValueError("expected a 60 FPS cap")
    return output, version, adapter


def native_profile(lines):
    """Require evidence of the settings instead of inferring them from the display."""
    lines = [clean(line) for line in lines]

    def unique(pattern, label):
        values = [m.groups() for line in lines if (m := pattern.search(line))]
        if len(values) != 1:
            raise ValueError(f"unknown or changing {label}")
        return values[0]

    render, output = unique(DISPATCH, "render size")
    w, h = unique(re.compile(r"swap chain: presenting to a window width=(\d+) height=(\d+)\b"),
                  "output size")
    if render != output or output != f"{w}x{h}" or not int(w) or not int(h):
        raise ValueError("render, upscale and swap chain sizes must match")
    for line in lines:
        if "first upscaler dispatch" in line and (
                not DISPATCH.search(line) or ("upscaler=" in line and not FSR.search(line))):
            raise ValueError("expected an FSR dispatch")
        if ": the title's upscaler context made" in line and "FSR: the title's" not in line:
            raise ValueError("unexpected upscaler context")
        if "the title's first settings apply:" in line:
            size = re.search(r"\bresolution (\d+x\d+)\b", line)
            if size and size[1] != output:
                raise ValueError("initial resolution differs from output")
    if unique(re.compile(r"^console\s+Xbox Series ([XS])\b"), "console") != ("X",):
        raise ValueError("expected Series X")
    if not any(re.search(r"host ray tracing: on\b", line) for line in lines) or any(
            re.search(r"host ray tracing: (?:turned )?off\b", line) for line in lines):
        raise ValueError("ray tracing not confirmed on")
    if not any("frame generation off at the start" in line for line in lines) or any(
            generation_used(line) for line in lines):
        raise ValueError("frame generation enabled or unknown")
    rate, = unique(re.compile(r"^settings\s+the title's first settings apply:.*?\bframe_rate (\d+)(?=\s|,|$)"),
                   "initial frame cap")
    cap = int(rate)
    if not 1 <= cap <= 1000:
        raise ValueError("invalid initial frame cap")
    if any(display_changed(line, cap=cap) for line in lines):
        raise ValueError("display settings changed during the session")
    version, = unique(re.compile(r'''FSR: the title's upscaler context made .*?\bruns="(\d+(?:\.\d+)*)"'''),
                      "FSR version")
    adapter, = unique(re.compile(r"host device: selected .*? adapter=(\S.*?) vendor="), "adapter")
    return output, version, adapter, cap


DECIMAL = r"[0-9]{1,10}(?:\.[0-9]{1,9})?"
INTERVALS = re.compile(
    rf"times between presents over ([0-9]{{1,10}}) frames: (?:shortest {DECIMAL} ms, )?"
    rf"median ({DECIMAL}), 95th percentile ({DECIMAL}), (?:99th {DECIMAL}, )?"
    rf"longest ({DECIMAL})(?:;|$)")
HEADLINE = re.compile(
    rf"(?<!\S)({DECIMAL}) fps, ({DECIMAL}) ms/frame(?: \(.*\))?, "
    rf"([0-9]{{1,10}}) draws/frame; dropped per frame: {DECIMAL};?(?=\s|$)")


def gameplay(lines):
    # Match the launcher's report pairs. The second P95 after the semicolon
    # measures changes, and must never fill in a missing interval percentile.
    pending = None
    for raw in lines:
        if len(raw.encode("utf-8")) >= 64 * 1024:
            pending = None
            continue
        line = clean(raw)
        if "times between presents" in line:
            pending = INTERVALS.search(line)
        elif "card memory," in line:
            pending = None
        elif pending and ("dropped per frame:" in line or " fps," in line or " draws/frame;" in line):
            timing, pending = pending, None  # Even a menu or broken headline consumes it.
            headline = HEADLINE.search(line)
            if not headline:
                continue
            frames, draws = int(timing[1]), int(headline[3])
            p50, p95, worst = map(float, timing.groups()[1:])
            fps, ms = float(headline[1]), float(headline[2])
            if (0 < frames <= 0xffffffff and 3000 <= draws <= 0xffffffff and
                    p50 <= p95 <= worst and p95 > 0 and fps > 0 and ms > 0):
                yield dict(frames=frames, draws=draws, p50=p50, p95=p95, worst=worst,
                           headline_fps=fps)


def groups(lines, *other_streams):
    # Redirected stdout and stderr have no shared ordering. Never pair a
    # dangling interval in one stream with a headline in the other.
    rows = [row for stream in (lines, *other_streams) for row in gameplay(stream)]
    if not rows:
        raise ValueError("no complete windows with at least 3,000 draws per frame")
    for low in [None, *sorted({int(r["draws"]) // 1000 * 1000 for r in rows})]:
        samples = rows if low is None else [r for r in rows if low <= r["draws"] < low + 1000]
        # The headline covers completed one-second buckets. Interval counts
        # can span slightly different frames, so give each headline one vote.
        yield dict(draw_band="3000+" if low is None else f"{low}-{low+999}",
                   windows=len(samples), intervals=sum(r["frames"] for r in samples),
                   fps=round(statistics.mean(r["headline_fps"] for r in samples), 2),
                   draws_per_frame=round(statistics.fmean(r["draws"] for r in samples), 1),
                   median_window_p50_ms=round(statistics.median(r["p50"] for r in samples), 2),
                   median_window_p95_ms=round(statistics.median(r["p95"] for r in samples), 2),
                   longest_ms=max(r["worst"] for r in samples))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("logs", nargs="+", type=Path)
    parser.add_argument("--split", action="store_true",
                        help="read a matching .out where present for redirected runtime stdout")
    args = parser.parse_args()
    output = []
    baseline = None
    for i, path in enumerate(args.logs, 1):
        try:
            def read(p):
                return p.read_text(encoding="utf-8-sig", errors="replace").splitlines()

            stdout = path.with_suffix(".out")
            extra = read(stdout) if args.split and stdout != path and stdout.is_file() else []
            lines = read(path)
            current = profile(extra + lines)
            if baseline and current != baseline:
                raise ValueError("different resolution, FSR version or adapter")
            baseline = current
            output.extend(dict(run=i, resolution=current[0], fsr=current[1], **row)
                          for row in groups(extra, lines))
        except OSError:
            parser.error(f"could not read run {i}")
        except ValueError as exc:
            parser.error(f"cannot use run {i} ({exc})")
    writer = csv.DictWriter(sys.stdout, fieldnames=list(output[0]), lineterminator="\n")
    writer.writeheader()
    writer.writerows(output)


if __name__ == "__main__":
    main()
