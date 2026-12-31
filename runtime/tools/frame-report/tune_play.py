"""Run a controlled Series X orbit on private cache and save copies."""
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess

from tune_proof import clean_env
from tune_profiles import profiles


ROUTE = Path(__file__).with_name("orbit.toml").resolve()
SETTINGS = dict(ANTILAG2="0", ASYNC_COMPUTE="1", ASYNC_COMPUTE_QUEUE="1",
                DISPLAY_MODE="borderless", FRAME_GENERATION="off", FRAME_RATE="120",
                FSR_RR="1", LOG="info", RESOLUTION="2560x1440", SINGLE_QUEUE="0",
                TEXTURE_DETAIL="full", UPSCALER="fsr", UPSCALER_SCALE="native",
                # The pack ABI includes *all* overrides. Never compare a stale
                # candidate pack against a usable control pack.
                SHADER_PACK="0", CARD_TIMES="1")


def digest(path):
    fingerprint = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            fingerprint.update(chunk)
    return fingerprint.hexdigest()


def scope(runtime, game, device, seed=None):
    """Fingerprint code and settings separately from the per-run file paths."""
    home = runtime.parent
    files = [runtime, *home.glob("*.dll")]
    for name in ("shader-replace", "D3D12", "fidelityfx", "ags"):
        files.extend(p for p in (home / name).rglob("*") if p.is_file())
    bundle = hashlib.sha256()
    for path in sorted(files):
        bundle.update(path.relative_to(home).as_posix().encode() + b"\0")
        bundle.update(bytes.fromhex(digest(path)))
    if seed is not None:
        # Include the settings and save snapshot without storing local file names.
        bundle.update(b"\0seed\0")
        for path in sorted(p for p in seed.rglob("*") if p.is_file()):
            bundle.update(path.relative_to(seed).as_posix().encode() + b"\0")
            bundle.update(bytes.fromhex(digest(path)))
    return dict(device=device, runtime=digest(runtime), bundle=bundle.hexdigest(),
                game=digest(game), route=digest(ROUTE), settings=SETTINGS, console="series-x")


def prepare(source, root):
    """Never use the live profile as a benchmark output, even for warmup."""
    root = root.resolve()
    for name in ("cache", "data"):
        directory = source / name
        if not directory.is_dir() or root.is_relative_to(directory.resolve()):
            raise ValueError(f"invalid or overlapping {name} and work paths")
    if not (source / "data/7952987A/settings.ini").is_file():
        raise ValueError("a local profile with settings and a repeatable save is required")
    root.mkdir()
    shutil.copytree(source / "data", root / "seed")
    for arm in ("A", "B"):
        shutil.copytree(source / "cache", root / f"cache-{arm}",
                        ignore=shutil.ignore_patterns(".revive-writer.lock"))


def _drawn(path):
    keys = set(path.read_bytes().splitlines())
    if not keys or any(not re.fullmatch(rb"[0-9a-f]{32}", key) for key in keys):
        raise ValueError("incomplete graphics pipeline history")
    return keys


def _hints(values):
    if not isinstance(values, list) or any(
            not isinstance(k, str) or not re.fullmatch(r"[0-9a-f]{32}", k) for k in values):
        raise ValueError("invalid graphics pipeline hints")
    return {k.encode("ascii") for k in values}


def observed_waits(folder, identity):
    """Recover graphics residency hints, never scores or binaries, from a prior local trial."""
    trial = json.loads((folder / "trial.json").read_bytes())
    if not isinstance(trial, dict) or trial.get("scope") != identity:
        raise ValueError("the previous trial has different inputs")
    keys = set()
    previous = folder / "hints.json"
    if previous.is_file():
        hints = json.loads(previous.read_bytes())
        if not isinstance(hints, dict):
            raise ValueError("invalid prior hints")
        keys.update(_hints(hints.get("keys", [])))
    for log in folder.glob("*.log"):
        if not re.fullmatch(r"[AB](?:warm|[1-9][0-9]*)", log.stem):
            continue
        pending = set()
        moving = False
        with log.open(encoding="utf-8-sig", errors="replace") as stream:
            for line in stream:
                if "BENCH_STEP: hold input" in line and " name=walk " in line:
                    moving = True
                if not moving:
                    continue
                if "BENCH_COMPLETE:" in line:
                    keys.update(pending)
                    drawn = folder / f"{log.stem}-drawn.json"
                    if drawn.is_file():
                        keys.update(_hints(json.loads(drawn.read_bytes())))
                    break
                if ("vx_gpu::pipeline::make: pipeline wait:" in line and " warmed=true " in line
                        and (match := re.search(r" pso=([0-9a-f]{32}) shaders=\[(?:mesh|vertex|pixel) ", line))):
                    pending.add(match[1].encode("ascii"))
    if not 0 < len(keys) <= 400:
        raise ValueError("expected 1 to 400 observed graphics pipeline hints")
    return keys


def align_drawn_history(root, extra=frozenset()):
    """Give both arms the same graphics residency hints after private warmups.

    make::key_of_described identifies the title stages and graphics state.
    No compiled shader, driver blob or pipeline descriptor crosses arms.
    """
    paths = [root / f"cache-{arm}/pipelines/drawn-pipelines.txt" for arm in "AB"]
    a, b = map(_drawn, paths)
    combined = a | b | extra
    shared = b"".join(k + b"\n" for k in sorted(combined))
    if a != b or combined != a:
        for path in paths:
            path.write_bytes(shared)
    return dict(control_only=len(a - b), candidate_only=len(b - a), combined=len(combined),
                added=len(combined - (a | b)), keys=[k.decode("ascii") for k in sorted(extra)],
                fingerprint=hashlib.sha256(shared).hexdigest())


def launch(runtime, game, root, name, overrides, *, warm=False):
    """A is always unmodified. Keep overrides process-local to candidate B."""
    if not re.fullmatch(r"[AB][a-zA-Z0-9_-]+", name):
        raise ValueError("invalid trial name")
    arm = name[0]
    if arm not in ("A", "B") or bool(overrides) != (arm == "B"):
        raise ValueError("expected baseline A or a nonempty candidate B")
    if any(v not in profiles(k) for k, v in overrides.items()):
        raise ValueError("unsupported hash or profile")
    cache = root / f"cache-{arm}"
    if not (cache / "pipelines/created-shaders.bin").is_file():
        raise ValueError("missing private cache")
    history = cache / "pipelines/drawn-pipelines.txt"
    before = _drawn(history) if history.is_file() and history.stat().st_size else set()
    data = root / f"data-{name}"
    shutil.copytree(root / "seed", data)
    log = root / (name + ".log")
    values = dict(SETTINGS, BENCH=ROUTE, BENCH_CSV=log.with_suffix(".csv"),
                  CACHE_DIR=cache, PIPELINE_CACHE_DIR=cache / "pipelines", DATA_DIR=data,
                  CARD_TIMES_FILE=log.with_suffix(".tsv"), FSR_PATH=runtime.parent / "fidelityfx")
    if overrides:
        values["SHADER_PROFILES"] = ",".join(f"{h}={p}" for h, p in sorted(overrides.items()))
    if warm:
        # Keep dump I/O out of timed trials. Confirm the production DXIL
        # changed; WARP can pin descriptors or omit a wave-size declaration.
        values["SHADER_SAVE"] = root / f"dxil-{arm}"
    env = clean_env()
    env.update({"REVIVE_" + key: str(value) for key, value in values.items()})
    command = [runtime, "run", game, "--execute", "--console", "series-x", "--", "-skipToIIS"]
    print(f"Starting {name}", flush=True)
    with log.with_suffix(".json").open("x", encoding="utf-8") as settings:
        json.dump(values, settings, default=str, sort_keys=True, indent=2)
    with log.open("xb") as err, log.with_suffix(".out").open("xb") as out:
        subprocess.run(command, cwd=runtime.parent, env=env, stdout=out, stderr=err,
                       timeout=360, check=True)
    # Keep only new title keys, including draws whose individual waits were
    # too short to be logged. Preserve them even if capture scoring rejects.
    if history.is_file():
        added = sorted(_drawn(history) - before)
        if added:
            with (root / f"{name}-drawn.json").open("x", encoding="ascii") as f:
                json.dump([k.decode("ascii") for k in added], f)
    return log
