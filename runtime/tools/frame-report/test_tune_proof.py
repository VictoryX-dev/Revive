import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from tune_proof import check, clean_env, parse_proof, screen


SHADER = "0123456789abcdef"
PROFILE = "nohoistwide"
PROGRAM = Path("local programs") / f"{SHADER}.bin"
HARNESS = Path("gpu_diff.exe")
DLLS = Path("local dlls")
PROOF = (f"TUNE_PROOF name={SHADER} profile={PROFILE} seeds=8 seed_ids=0,1,2,3,4,5,6,7 completed=8 "
         "changed_dxil=1 complete=1 deterministic=1 matching=1 non_vacuous=1 "
         "outputs=2 written=1 written_seeds=8 unstable=0 differences=0 pass=1")
FIELDS = dict(token.split("=") for token in PROOF.split()[1:])


def report(**changes):
    fields = dict(FIELDS, **changes)
    return "TUNE_PROOF " + " ".join(f"{key}={value}" for key, value in fields.items())


class ProofTests(unittest.TestCase):
    def test_accepts_one_complete_report_among_harness_messages(self):
        output = f"running 1 test\r\ntest gpu_diff_exact_opt ... \r\n{PROOF}\r\nok\r\n"
        self.assertEqual(parse_proof(output, SHADER, PROFILE), FIELDS)

    def test_requires_exactly_one_report_with_unique_complete_fields(self):
        for output in ("", "test result: ok", "diagnostic: " + PROOF, PROOF + "\n" + PROOF,
                       PROOF + "\nTUNE_PROOF pass=0", PROOF + " malformed"):
            with self.subTest(output=output):
                self.assertIsNone(parse_proof(output, SHADER, PROFILE))
        for key, value in FIELDS.items():
            token = f" {key}={value}"
            for output in (PROOF.replace(token, ""), PROOF + token):
                with self.subTest(output=output):
                    self.assertIsNone(parse_proof(output, SHADER, PROFILE))

    def test_pass_flag_cannot_override_wrong_identity_or_failed_comparisons(self):
        changes = dict(name="fedcba9876543210", profile="nofixed", seeds="7", completed="7",
                       seed_ids="0,1,2,3,4,5,6,6", written_seeds="7", changed_dxil="0",
                       complete="0", deterministic="0", matching="0", non_vacuous="0",
                       unstable="1", differences="1")
        changes["pass"] = "0"
        for key, value in changes.items():
            with self.subTest(key=key):
                line = PROOF.replace(f" {key}={FIELDS[key]}", f" {key}={value}")
                self.assertIsNone(parse_proof(line, SHADER, PROFILE))

    def test_output_counts_are_positive_bounded_and_consistent(self):
        for key in ("outputs", "written"):
            for value in ("", "0", "-1", "01", "1.0", "1_0", "1000000"):
                with self.subTest(key=key, value=value):
                    line = PROOF.replace(f"{key}={FIELDS[key]}", f"{key}={value}")
                    self.assertIsNone(parse_proof(line, SHADER, PROFILE))
        self.assertIsNone(parse_proof(PROOF.replace("written=1", "written=3"), SHADER, PROFILE))
        self.assertIsNotNone(parse_proof(PROOF.replace("written=1", "written=2"), SHADER, PROFILE))


class RunnerTests(unittest.TestCase):
    def setUp(self):
        runner = patch("tune_proof.subprocess.run")
        self.run = runner.start()
        self.addCleanup(runner.stop)

    def mock_responses(self, responses):
        responses = iter(responses)

        def emit(command, *, stdout, env, **kwargs):
            self.assertEqual(env["VX_DIFF_SEEDS"], "8")
            output, code = next(responses)
            stdout.write(output.encode("utf-8"))
            if isinstance(code, Exception):
                raise code
            return subprocess.CompletedProcess(command, code)

        self.run.side_effect = emit
        return responses

    def check_output(self, output, code=0):
        self.mock_responses([(output, code)])
        with tempfile.TemporaryDirectory() as folder:
            return check(HARNESS, PROGRAM, PROFILE, Path(folder), DLLS)

    def test_scrubs_overrides_case_insensitively_and_forces_warp_in_child_only(self):
        keep = dict(PATH="system", OTHER="kept")
        inherited = dict(keep, REVIVE_SHADER_PROFILES=f"{SHADER}=nofixed", revive_exact_opt="0",
                         Victory_A="1", VICTORYX_B="1", Virage_C="1", benchmark_run_dir="old",
                         BENCHMARK_METRICS_DIR="old", BENCHMARK_PORT_MANIFEST="old",
                         VX_DIFF_ADAPTER="hw", vx_diff_adapter="hw", VX_DIFF_FINISHED="old.txt",
                         VX_DIFF_PROGRAMS="other.bin", VX_DIFF_PROFILE_B="auto", VX_DIFF_HOST="adapter",
                         VX_DIFF_SEEDS="1", VX_DIFF_GROUPS="1,1,1", vx_diff_dump="old")
        with patch("tune_proof.os.environ", inherited.copy()):
            self.assertEqual(clean_env(), keep)
            self.assertEqual(self.check_output(PROOF), dict(status="passed", proof=FIELDS))
            self.assertEqual(os.environ, inherited)
        self.run.assert_called_once()
        self.assertEqual(self.run.call_args.args[0], [
            HARNESS.resolve(), "--ignored", "--nocapture", "--test-threads=1", "--exact", "gpu_diff_exact_opt"])
        options = self.run.call_args.kwargs
        self.assertEqual(options["env"], dict(
            keep, PATH=str(DLLS.resolve()) + os.pathsep + keep["PATH"],
            VX_DIFF_PROGRAMS=str(PROGRAM.resolve()), VX_DIFF_PROFILE_B=PROFILE,
            VX_DIFF_ADAPTER="warp", VX_DIFF_HOST="rdna4", VX_DIFF_SEEDS="8"))
        self.assertEqual(options["stderr"], subprocess.STDOUT)
        self.assertEqual(options["timeout"], 45)
        self.assertEqual(Path(options["stdout"].name), options["cwd"] / f"{SHADER}-{PROFILE}.txt")

    def test_requires_both_successful_exit_and_valid_proof(self):
        for code in (0, 101):
            with self.subTest(code=code):
                self.assertEqual(self.check_output("no device", code), {"status": "no proof", "exit": code})
        bad = PROOF.replace("matching=1", "matching=0")
        for line, code in ((bad, 0), (PROOF, 101)):
            with self.subTest(code=code):
                self.assertEqual(self.check_output(line, code), dict(status="rejected", detail=line))

    def test_timeout_trumps_complete_output_and_launch_errors_propagate(self):
        timeout = subprocess.TimeoutExpired("gpu_diff", 45)
        self.assertEqual(self.check_output(PROOF, timeout), dict(status="timeout"))
        with self.assertRaises(FileNotFoundError):
            self.check_output("", FileNotFoundError("missing harness"))

    def test_invalid_candidate_or_ambiguous_path_never_launches(self):
        with tempfile.TemporaryDirectory() as folder:
            for program, profile in ((PROGRAM, "auto"), (Path("a;b") / PROGRAM, PROFILE),
                                     (Path("a,b") / PROGRAM, PROFILE)):
                with self.subTest(program=program, profile=profile), self.assertRaises(ValueError):
                    check(HARNESS, program, profile, Path(folder), DLLS)
        self.run.assert_not_called()

    def test_existing_proof_is_never_reused_or_overwritten(self):
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder) / f"{SHADER}-{PROFILE}.txt"
            log.write_text(PROOF, encoding="utf-8")
            with self.assertRaises(FileExistsError):
                check(HARNESS, PROGRAM, PROFILE, Path(folder), DLLS)
            self.run.assert_not_called()
            self.assertEqual(log.read_text(encoding="utf-8"), PROOF)

    def screen_outputs(self, responses, shaders=(SHADER,), **kwargs):
        remaining = self.mock_responses(responses)
        with tempfile.TemporaryDirectory() as root, patch("builtins.print"):
            folder = Path(root) / "reports"
            results = screen(HARNESS, PROGRAM.parent, shaders, folder, DLLS, attempts=2, **kwargs)
            self.assertEqual({p.name for p in folder.iterdir()},
                             {f"{h}-{profile}.txt" for h in results for profile in results[h]})
            self.assertEqual(list(remaining), [])
            return results

    def test_screen_stops_only_failed_shader_even_when_exhaustive(self):
        other = "fedcba9876543210"
        failures = [
            (PROOF, subprocess.TimeoutExpired("gpu_diff", 45), {"status": "timeout"}),
            ("no device", 0, {"status": "no proof", "exit": 0}),
            ("no report", 101, {"status": "no proof", "exit": 101}),
            (PROOF + "\n" + PROOF, 0, {"status": "no proof", "exit": 0}),
            (PROOF, 0xC0000005, {"status": "crash", "exit": 0xC0000005}),
            ("", -11, {"status": "crash", "exit": -11}),
            ("gpu_diff: this process crashed: exception", 1, {"status": "crash", "exit": 1}),
        ]
        for exhaustive in (False, True):
            for output, code, failure in failures:
                with self.subTest(failure=failure, exhaustive=exhaustive):
                    results = self.screen_outputs([
                        (output, code), (report(name=other), 0), (report(name=other, profile="nofixed"), 0)
                    ], shaders=[SHADER, other], exhaustive=exhaustive)
                    self.assertEqual(results[SHADER], {PROFILE: failure})
                    self.assertEqual(list(results[other]), [PROFILE, "nofixed"])
                    self.assertTrue(all(r["status"] == "passed" for r in results[other].values()))

    def test_screen_skips_undercovered_shader_by_default_without_waiving_any_seeds(self):
        for written, seeds in ((0, 0), (1, 7)):
            with self.subTest(written_seeds=seeds):
                line = report(non_vacuous=0, written=written, written_seeds=seeds, **{"pass": 0})
                rejected = dict(status="rejected", detail=line)
                self.assertEqual(self.screen_outputs([(line, 101)]), {SHADER: {PROFILE: rejected}})
                results = self.screen_outputs([(line, 101), (report(profile="nofixed"), 0)],
                                              exhaustive=True)
                self.assertEqual(results[SHADER][PROFILE], rejected)
                self.assertEqual(results[SHADER]["nofixed"]["status"], "passed")

    def test_screen_continues_on_profile_specific_rejections(self):
        cases = [
            dict(changed_dxil=0, complete=0, completed=0, deterministic=0, matching=0,
                 outputs=0, written=0, written_seeds=0),
            dict(deterministic=0, matching=0, unstable=1),
            dict(matching=0, differences=1),
            dict(complete=0, completed=7),
        ]
        for changes in cases:
            with self.subTest(changes=changes):
                line = report(non_vacuous=0, **{"pass": 0, "written_seeds": 7, **changes})
                results = self.screen_outputs([(line, 101), (report(profile="nofixed"), 0)])
                self.assertEqual(results[SHADER][PROFILE], dict(status="rejected", detail=line))
                self.assertEqual(results[SHADER]["nofixed"]["status"], "passed")


if __name__ == "__main__":
    unittest.main()
