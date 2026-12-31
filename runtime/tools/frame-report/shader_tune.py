"""Opt-in RDNA4 compute tuning on an isolated, native 1440p Series X orbit."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory

import tune_cache
from history import clean
from tune_device import identify
from tune_play import align_drawn_history, digest, launch, observed_waits, prepare, scope
from tune_profiles import profiles
from tune_proof import clean_env, screen
from tune_rank import REPLACED, coverage, rank
from tune_route import validate
from tune_score import score


CONFIG = ("adapter", "fsr", "tearing", "workers", "queue", "title_async")


def write(path, value):
    with path.open("x", encoding="utf-8") as f:
        json.dump(value, f, indent=2, allow_nan=False)


def shortlist(rows, limit):
    return [r for r in rows if r["ms"] > 0 and not r["replaced"]
            and r["windows"] == r["total_windows"] and r["windows"] >= 5
            and r["hash"] != "0000000000000000"][:limit]


def choose(results, width, index):
    """Take one passing profile per program in GPU-cost order."""
    group = {}
    for h, trials in results.items():
        valid = [p for p in profiles(h) if trials.get(p, {}).get("status") == "passed"]
        if len(valid) > index:
            group[h] = valid[index]
        if len(group) == width:
            break
    return group


def check_run(log, device, overrides):
    if identify(log) != device:
        raise ValueError(f"{log.stem} used a different adapter or driver")
    lines = log.read_text(encoding="utf-8-sig", errors="replace")
    if ("shader pack: off (REVIVE_SHADER_PACK=0)" not in lines or
            "shader pack: in use" in lines or "BENCH_COMPLETE:" not in lines):
        raise ValueError(f"{log.stem} incomplete or inconsistent pack mode")
    replaced = {m[2] for line in lines.splitlines() if (m := REPLACED.search(clean(line)))}
    if set(overrides).intersection(replaced):
        raise ValueError("a replacement masked a trial shader")
    out = log.with_suffix(".out").read_text(encoding="utf-8-sig", errors="replace")
    consoles = [clean(line).split(maxsplit=1)[-1] for line in out.splitlines()
                if clean(line).startswith("console ")]
    textures = []
    for line in out.splitlines():
        saved, _, fixed = clean(line).lower().partition("fixed by the environment:")
        pattern = r"\btexture_detail\s*=\s*([^\s,;]*)"
        textures.extend(re.findall(pattern, fixed) or re.findall(pattern, saved))
    if consoles != ["Xbox Series X"] or set(textures) != {"full"}:
        raise ValueError("expected Series X and full textures")


def verify_warmups(root, programs, group, device):
    code = {}
    for arm in "AB":
        check_run(root / f"{arm}warm.log", device, group)
        for h in group:
            stem = root / f"dxil-{arm}" / f"{h}.compute"
            original = programs / f"{h}.bin"
            if not original.stat().st_size or digest(Path(f"{stem}.cdxil")) != digest(original):
                raise ValueError(f"{h} game input differs from screened program")
            dxil = Path(f"{stem}.dxil")
            if not dxil.stat().st_size:
                raise ValueError(f"{h} missing runtime code")
            code.setdefault(h, {})[arm] = digest(dxil)
    for h, hashes in code.items():
        if hashes["A"] == hashes["B"]:
            raise ValueError(f"{h} profile had no effect in the game")
    return code


def verify_translations(harness, programs, group, dlls, code, folder):
    """Make sure the tested compiler also reproduces both actual game DXILs.

    The WARP comparison alone cannot establish this. It pins descriptor
    indices for synthetic resources and may relax wave-size declarations.
    """
    folder.mkdir()
    for h, profile in group.items():
        env = clean_env()
        env.update(VX_DIFF_PROGRAMS=str((programs / f"{h}.bin").resolve()),
                   VX_DIFF_DUMP=str(folder.resolve()), VX_DIFF_HOST="rdna4",
                   VX_DIFF_ADAPTER="warp", VX_DIFF_PROFILE_B=profile)
        env["PATH"] = str(dlls.resolve()) + os.pathsep + env.get("PATH", "")
        subprocess.run([harness.resolve(), "--ignored", "--exact", "profile_production_rdna4"],
                       cwd=folder, env=env, check=True, timeout=45, stdout=subprocess.DEVNULL)
        for arm in "AB":
            produced = folder / f"{h}.production.{arm.lower()}.dxil"
            if digest(produced) != code[h][arm]:
                raise ValueError(f"{h} {arm} differs from the in-game translation")


def capture(log, device, group):
    check_run(log, device, group)
    route = validate(log)
    if not (route["title_async"] and route["queue"] == "SeparateCompute" and route["workers"]):
        raise ValueError("unexpected title or host queue configuration")
    timed = {r["hash"]: r for r in rank(log)}
    measurements = {}
    for h in group:
        row = timed.get(h)
        if not row or row["replaced"]:
            raise ValueError(f"{h} absent or replaced during movement")
        measurements[h] = dict(ms=row["ms"], calls=row["dispatches"] / row["frames"],
                               windows=row["windows"], total_windows=row["total_windows"],
                               fps=route["score"]["avg_fps"], p99_ms=route["score"]["p99_ms"])
    return dict(name=log.stem, frames=digest(log.with_suffix(".csv")),
                timings=digest(log.with_suffix(".tsv")), route=route, shaders=measurements)


def decide(runs, group):
    if not runs or len(runs) % 2:
        raise ValueError("expected complete pairs")
    for key in ("frames", "timings", "name"):
        if len({r[key] for r in runs}) != len(runs):
            raise ValueError("repeated capture")
    for key in CONFIG:
        if len({r["route"][key] for r in runs}) != 1:
            raise ValueError(f"{key} changed across runs")
    pairs = []
    for i in range(0, len(runs), 2):
        a, b = sorted(runs[i:i + 2], key=lambda x: x["name"])
        if (a["name"], b["name"]) != (f"A{i // 2 + 1}", f"B{i // 2 + 1}"):
            raise ValueError("expected baseline and candidate")
        pairs.append((a, b))
    return {h: score([(a["shaders"][h], b["shaders"][h]) for a, b in pairs]) for h in group}


def measure(runtime, game, root, group, identity, pairs, out):
    """Alternate AB and BA. Never drop or replace an unfavorable pair."""
    runs = []
    for i in range(1, pairs + 1):
        for arm in ("AB" if i % 2 else "BA"):
            name = f"{arm}{i}"
            log = launch(runtime, game, root, name, group if arm == "B" else {})
            run = capture(log, identity["device"], group)
            write(out / f"{name}-metrics.json", run)
            runs.append(run)
            print(name, run["route"]["score"], flush=True)
    if identity != scope(runtime, game, identity["device"], root / "seed"):
        raise ValueError("runtime, game or settings changed during trials")
    return decide(runs, group), {k: runs[0]["route"][k] for k in CONFIG}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path, help="previous known-good orbit .log with .csv, .out and .tsv")
    parser.add_argument("--limit", type=int, default=8, help="most expensive native compute programs")
    parser.add_argument("--shader", action="append", metavar="HASH",
                        help="restrict ranking to this eligible compute program (repeatable)")
    parser.add_argument("--out", type=Path, help="new directory for screening evidence")
    parser.add_argument("--runtime", type=Path, help="path to the packaged revive-runtime.exe")
    parser.add_argument("--source", type=Path, help="local ReVIve folder containing data and cache")
    parser.add_argument("--extract", type=Path, help="tune_extract executable")
    parser.add_argument("--harness", type=Path, help="gpu_diff test executable with host feature")
    parser.add_argument("--game", type=Path, help="also run isolated gameplay pairs on this title")
    parser.add_argument("--warm-from", type=Path,
                        help="include observed graphics pipeline keys from a matching local trial in both warmups")
    parser.add_argument("--pairs", type=int, default=3)
    parser.add_argument("--width", type=int, default=1, help="profiles to evaluate jointly per launch")
    parser.add_argument("--choice", type=int, default=1, help="one-based rank among passing profiles")
    parser.add_argument("--search", action="store_true",
                        help="benchmark every passing profile of the highest-ranked eligible shader")
    parser.add_argument("--exhaustive", action="store_true",
                        help="keep screening profiles even if synthetic inputs did not trigger writes")
    parser.add_argument("--cache", type=Path, help="local folder for tested groups, outside the live cache")
    args = parser.parse_args()
    if min(args.limit, args.width, args.pairs, args.choice) < 1:
        parser.error("limits and counts must be positive")
    if args.game and args.pairs < 3:
        parser.error("gameplay decisions require at least three independent pairs")
    if args.warm_from and not args.game:
        parser.error("--warm-from requires --game")
    if args.search and (not args.game or args.choice != 1 or args.width != 1):
        parser.error("--search requires --game, --width 1 and --choice 1")
    if not args.out and any([args.game, args.runtime, args.source, args.extract, args.harness, args.cache]):
        parser.error("supply --out to perform screening or gameplay")
    try:
        validate(args.log)
        ranked = rank(args.log)
        rows = shortlist(ranked, None if args.shader else args.limit)
        if args.shader:
            rows = [r for r in rows if r["hash"] in args.shader]
            if len(rows) != len(args.shader):
                parser.error("each requested shader must be unique, native and timed in every window")
        if not args.out:
            print(json.dumps(rows, indent=2))
            return
        if not rows or not all((args.runtime, args.source, args.extract, args.harness)):
            parser.error("screening needs eligible shaders, --runtime, --source, --extract and --harness")
        run(args, rows, ranked)
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        parser.error(str(exc))


def run(args, rows, ranked):
    device = identify(args.log)
    if (device["vendor"], device["device"]) != ("1002", "7550") or "9070 XT" not in device["name"]:
        raise ValueError("the available WARP host model is limited to RX 9070 XT")
    runtime, source, out = args.runtime.resolve(), args.source.resolve(), args.out.resolve()
    cache = args.cache.resolve() if args.cache else out / "decisions"
    for folder in (out, cache):
        if any((p / ".vx-root").is_file() or (p / "runtime/.vx-root").is_file()
               for p in (folder, *folder.parents)):
            raise ValueError("use a work directory outside the runtime source tree")
        if any(folder.is_relative_to((source / n).resolve()) for n in ("data", "cache")):
            raise ValueError("choose a workspace outside the live data and cache")
    out.mkdir(parents=True)
    write(out / "rank.json", rows)
    with TemporaryDirectory(dir=out) as scratch:
        programs = Path(scratch) / "programs"
        hashes = [r["hash"] for r in rows]
        subprocess.run([args.extract.resolve(), source / "cache/pipelines/created-shaders.bin",
                        programs, *hashes], check=True, env=clean_env(), stdout=subprocess.DEVNULL)
        harness_hash = digest(args.harness)
        results = screen(args.harness, programs, hashes, out / "screen", runtime.parent, 4,
                         exhaustive=args.exhaustive)
        if digest(args.harness) != harness_hash:
            raise ValueError("the differential harness changed during screening")
        write(out / "screen.json", results)
        costs = coverage(ranked, results)
        write(out / "coverage.json", costs)
        print(Counter(r["status"] for trials in results.values() for r in trials.values()))
        print(f"Reference cost of shaders with a passing variant: {costs['passed']['ms_per_frame']:.3f} ms/frame")
        group = choose(results, args.width, args.choice - 1)
        if not args.game or not group:
            print("No game started.", group)
            return
        contest(args, results, group, device, programs, cache, harness_hash)


def contest(args, results, group, device, programs, cache, harness_hash):
    """Keep distinct groups separate. Never merge independently measured winners."""
    cache = cache / hashlib.sha256((harness_hash + "".join(sorted(group))).encode("ascii")).hexdigest()
    contenders = [group]
    if args.search:
        shader, = group
        contenders = [{shader: p} for p in profiles(shader)
                      if results[shader].get(p, {}).get("status") == "passed"]
    best = None
    rejected_prior = None
    identity = None
    expected_config = None
    hints = None
    for candidate in contenders:
        out = args.out.resolve()
        if args.search:
            out = out / candidate[shader]
            out.mkdir()
        with TemporaryDirectory(dir=out) as scratch:
            root = Path(scratch) / "trial"
            runtime, game = args.runtime.resolve(), args.game.resolve()
            prepare(args.source.resolve(), root)
            current = scope(runtime, game, device, root / "seed")
            if identity is not None and current != identity:
                raise ValueError("the trial inputs changed between contenders")
            identity = current
            if args.warm_from:
                # Freeze this list for the entire search, independently of
                # which profile is being timed or what it subsequently draws.
                if hints is None:
                    hints = observed_waits(args.warm_from, identity)
                    cache = cache / hashlib.sha256(b"".join(sorted(hints))).hexdigest()
                write(out / "hints.json", align_drawn_history(root, hints))
            # A prior winner may only replace the default choice when the
            # exact same group has passed a fresh differential screen.
            cached = tune_cache.lookup(cache, identity)
            if (not args.search and args.choice == 1 and cached.keys() == candidate.keys()
                    and all(results[h].get(p, {}).get("status") == "passed"
                            for h, p in cached.items())):
                candidate = cached
            write(out / "trial.json", dict(scope=identity, overrides=candidate, harness=harness_hash))
            try:
                baseline = launch(runtime, game, root, "Awarm", {}, warm=True)
                check_run(baseline, device, candidate)
                launch(runtime, game, root, "Bwarm", candidate, warm=True)
                code = verify_warmups(root, programs, candidate, device)
                if digest(args.harness) != harness_hash:
                    raise ValueError("the compiler changed after screening")
                verify_translations(args.harness, programs, candidate, runtime.parent, code,
                                    Path(scratch) / "production")
                if digest(args.harness) != harness_hash:
                    raise ValueError("the compiler changed during verification")
                write(out / "production.json", code)
                write(out / "residency.json", align_drawn_history(root))
                scores, actual_config = measure(runtime, game, root, candidate, identity, args.pairs, out)
                if expected_config is not None and actual_config != expected_config:
                    raise ValueError("effective graphics settings changed between profiles")
                expected_config = actual_config
                write(out / "scores.json", scores)
                print(json.dumps(scores, indent=2))
                if scores.keys() == candidate.keys() and all(s["accepted"] for s in scores.values()):
                    gain = sum(s["median_gain_ms"] for s in scores.values())
                    if best is None or gain > best[0]:
                        best = gain, candidate, scores
                elif scores.keys() == candidate.keys() and candidate == cached:
                    rejected_prior = candidate
            finally:
                # Keep diagnostics. Temporary game assets and large caches go away.
                for path in root.iterdir():
                    if path.is_file():
                        path.replace(out / path.name)
    if digest(args.harness) != harness_hash:
        raise ValueError("the compiler changed during gameplay")
    if best is not None:
        print("Cached", tune_cache.save(cache, identity, best[1], best[2]))
    else:
        if rejected_prior and tune_cache.invalidate(cache, identity, rejected_prior):
            print("Retired the previous winner after a failed retest.")
        print("No candidate passed all gates. No profile saved.")


if __name__ == "__main__":
    main()
