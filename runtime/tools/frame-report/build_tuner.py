"""Build the shader tuner tools and print their executable paths as JSON."""
import argparse
import json
from pathlib import Path
import subprocess


RUNTIME = Path(__file__).resolve().parents[2]


def build(kind, name):
    action = ["test", "--no-run"] if kind == "test" else ["build"]
    command = ["cargo", *action, "--locked", "--profile", "fast", "-p", "vx-shader",
               "--features", "host", f"--{kind}", name, "--message-format=json-render-diagnostics"]
    result = subprocess.run(command, cwd=RUNTIME, check=True, stdout=subprocess.PIPE, encoding="utf-8")
    paths = set()
    for line in result.stdout.splitlines():
        if not line.startswith("{"):
            continue
        message = json.loads(line)
        target = message.get("target", {})
        path = message.get("executable")
        if (message.get("reason") == "compiler-artifact" and target.get("name") == name
                and target.get("kind") == [kind] and isinstance(path, str) and path):
            paths.add(path)
    if len(paths) != 1:
        raise ValueError(f"expected one executable for {kind} {name}, found {len(paths)}")
    return paths.pop()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args(argv)
    try:
        extract = build("example", "tune_extract")
        harness = build("test", "gpu_diff")
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        parser.error(str(exc))
    print(json.dumps({"extract": extract, "harness": harness}))


if __name__ == "__main__":
    main()
