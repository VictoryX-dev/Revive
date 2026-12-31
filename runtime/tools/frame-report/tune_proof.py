"""Run one isolated WARP comparison per local shader/profile pair."""
import os
from pathlib import Path
import re
import subprocess

from tune_profiles import profiles


def clean_env():
    return {k: v for k, v in os.environ.items()
            if not k.upper().startswith(("REVIVE_", "VICTORY_", "VICTORYX_", "VIRAGE_",
                                         "VX_DIFF_", "BENCHMARK_"))}


def _report_line(output):
    lines = [line for line in output.splitlines() if line.startswith("TUNE_PROOF ")]
    return lines[0] if len(lines) == 1 else ""


def _matching_report(line, shader, profile):
    """Require a stable, matching comparison of different DXIL across all eight seeds."""
    pairs = [token.partition("=") for token in line.split()[1:]]
    fields = {k: v for k, sep, v in pairs if sep}
    required = dict(name=shader, profile=profile, seeds="8", completed="8",
                    seed_ids="0,1,2,3,4,5,6,7", changed_dxil="1", complete="1",
                    deterministic="1", matching="1", unstable="0", differences="0")
    if len(fields) != len(pairs) or not required.items() <= fields.items():
        return None
    return fields


def parse_proof(output, shader, profile):
    """Accept only a passing comparison with writes on all eight seeds."""
    fields = _matching_report(_report_line(output), shader, profile)
    required = {"written_seeds": "8", "non_vacuous": "1", "pass": "1"}
    if (not fields or not required.items() <= fields.items()
            or any(not re.fullmatch(r"[1-9][0-9]{0,5}", fields.get(k, ""))
                   for k in ("written", "outputs"))
            or int(fields["written"]) > int(fields["outputs"])):
        return None
    return fields


def check(harness: Path, program: Path, profile: str, folder: Path, dlls: Path):
    shader = program.stem
    if profile not in profiles(shader) or any(c in str(program.resolve()) for c in ";,"):
        raise ValueError("invalid candidate or ambiguous container path")
    path = folder / f"{shader}-{profile}.txt"
    env = clean_env()
    env.update(VX_DIFF_PROGRAMS=str(program.resolve()), VX_DIFF_PROFILE_B=profile,
               VX_DIFF_ADAPTER="warp", VX_DIFF_HOST="rdna4", VX_DIFF_SEEDS="8",
               PATH=str(dlls.resolve()) + os.pathsep + env.get("PATH", ""))
    command = [harness.resolve(), "--ignored", "--nocapture", "--test-threads=1",
               "--exact", "gpu_diff_exact_opt"]
    with path.open("xb") as f:
        try:
            run = subprocess.run(command, env=env, cwd=folder, stdout=f,
                                 stderr=subprocess.STDOUT, timeout=45)
        except subprocess.TimeoutExpired:
            return dict(status="timeout")
    output = path.read_text(encoding="utf-8", errors="replace")
    # libtest exits with 101 for ordinary rejections. A signal or Windows
    # exception invalidates even a report printed just before the crash.
    if run.returncode < 0 or run.returncode >= 0x80000000 or "gpu_diff: this process crashed:" in output:
        return dict(status="crash", exit=run.returncode)
    line = _report_line(output)
    if not line:
        return dict(status="no proof", exit=run.returncode)
    if run.returncode == 0:
        proof = parse_proof(line, shader, profile)
        if proof:
            return dict(status="passed", proof=proof)
    return dict(status="rejected", detail=line)


def screen(harness, programs, shaders, folder, dlls, attempts, *, exhaustive=False):
    """Try more profiles after insufficient writes only in exhaustive mode."""
    folder.mkdir()
    results = {}
    for shader in shaders:
        for profile in profiles(shader)[:attempts]:
            proof = check(harness, programs / f"{shader}.bin", profile, folder, dlls)
            results.setdefault(shader, {})[profile] = proof
            print(shader, profile, proof["status"], flush=True)
            if proof["status"] in ("crash", "no proof", "timeout"):
                break
            if not exhaustive and proof["status"] == "rejected":
                # Another profile gets the same synthetic inputs and baseline.
                report = _matching_report(proof["detail"], shader, profile)
                if report and report.get("non_vacuous") == "0":
                    break
    return results
