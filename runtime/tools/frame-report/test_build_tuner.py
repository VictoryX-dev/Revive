from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch

import build_tuner


def artifact(kind, name, path):
    return dict(reason="compiler-artifact", target=dict(kind=[kind], name=name), executable=path)


def output(*messages):
    return subprocess.CompletedProcess(["cargo"], 0, stdout="\n".join(map(json.dumps, messages)))


@patch("build_tuner.subprocess.run")
class BuildTunerTests(unittest.TestCase):
    def test_builds_locked_host_targets_and_prints_only_selected_paths(self, run):
        extract = r"D:\custom target\examples\tune_extract.exe"
        harness = r"D:\custom target\deps\gpu_diff-a1b2.exe"
        run.side_effect = [
            output(dict(reason="build-script-executed"),
                   artifact("bin", "tune_extract", "wrong-kind"),
                   dict(artifact("example", "tune_extract", extract), fresh=True)),
            output(artifact("test", "other", "wrong-name"),
                   dict(artifact("test", "gpu_diff", "wrong-reason"), reason="compiler-message"),
                   artifact("test", "gpu_diff", harness),
                   dict(reason="build-finished", success=True)),
        ]
        with redirect_stdout(StringIO()) as stdout:
            build_tuner.main([])
        self.assertEqual(json.loads(stdout.getvalue()), dict(extract=extract, harness=harness))
        flags = ["--locked", "--profile", "fast", "-p", "vx-shader", "--features", "host"]
        self.assertEqual([call.args[0] for call in run.call_args_list], [
            ["cargo", "build", *flags, "--example", "tune_extract", "--message-format=json-render-diagnostics"],
            ["cargo", "test", "--no-run", *flags, "--test", "gpu_diff", "--message-format=json-render-diagnostics"],
        ])
        for call in run.call_args_list:
            self.assertEqual(call.kwargs["cwd"], Path(__file__).resolve().parents[2])
            self.assertTrue(call.kwargs["check"])

    def test_rejects_missing_or_ambiguous_harness_without_partial_output(self, run):
        for paths in ([None], ["first", "second"]):
            run.side_effect = [output(artifact("example", "tune_extract", "extract")),
                               output(*(artifact("test", "gpu_diff", p) for p in paths))]
            with self.subTest(paths=paths), redirect_stdout(StringIO()) as stdout, redirect_stderr(StringIO()) as err:
                with self.assertRaises(SystemExit) as exit_code:
                    build_tuner.main([])
                self.assertNotEqual(exit_code.exception.code, 0)
                self.assertIn("gpu_diff", err.getvalue())
                self.assertEqual(stdout.getvalue(), "")

    def test_cargo_failure_stops_before_second_command(self, run):
        run.side_effect = subprocess.CalledProcessError(101, ["cargo", "build"])
        with redirect_stdout(StringIO()) as stdout, redirect_stderr(StringIO()) as err:
            with self.assertRaises(SystemExit) as exit_code:
                build_tuner.main([])
        self.assertNotEqual(exit_code.exception.code, 0)
        self.assertIn("101", err.getvalue())
        self.assertEqual(stdout.getvalue(), "")
        run.assert_called_once()


if __name__ == "__main__":
    unittest.main()
