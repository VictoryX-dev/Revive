import hashlib
from contextlib import ExitStack
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import shader_tune
from motion_gpu import MARK
from test_frame_limit import sample
from test_startup import START
from test_tune_device import POLICY
from test_tune_route import ACTIVE, OPTIONS, WARM
from test_walk import event


FIRST, SECOND = "0123456789abcdef", "fedcba9876543210"
GROUP = {FIRST: "nohoistwide", SECOND: "nofixed"}
DEVICE = dict(hardware="card-1", driver="1.2")
PACK = "shader pack: off (REVIVE_SHADER_PACK=0)"
COMPLETE = "BENCH_COMPLETE: flushing caches and exiting cleanly"
STDOUT = "console   Xbox Series X\n" + OPTIONS


class EvidenceFixture(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        self.identify = stack.enter_context(patch("shader_tune.identify", return_value=DEVICE.copy()))

    def run_files(self, name, lines, stdout=STDOUT):
        log = self.root / f"{name}.log"
        log.write_text("\n".join(lines), encoding="utf-8-sig")
        log.with_suffix(".out").write_text(stdout, encoding="utf-8-sig")
        return log


class CheckRunTests(EvidenceFixture):
    def test_device_and_effective_settings_must_match(self):
        log = self.run_files("A1", [PACK, COMPLETE])
        shader_tune.check_run(log, DEVICE, GROUP)
        self.identify.assert_called_once_with(log)
        overridden = STDOUT.replace("settings.ini:", "settings.ini: texture_detail=low,")
        shader_tune.check_run(self.run_files("A1", [PACK, COMPLETE], overridden), DEVICE, GROUP)
        for change in (dict(driver="1.3"), dict(hardware="card-2")):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "adapter or driver"):
                shader_tune.check_run(log, dict(DEVICE, **change), GROUP)
        for stdout in (STDOUT.replace("Series X", "Series S"), STDOUT.replace("full", "low"),
                       STDOUT + "\nconsole   Xbox Series S", STDOUT + "\ntexture_detail=low"):
            with self.subTest(stdout=stdout), self.assertRaisesRegex(ValueError, "Series X"):
                shader_tune.check_run(self.run_files("A1", [PACK, COMPLETE], stdout), DEVICE, GROUP)

    def test_requires_explicit_pack_disable_and_completion(self):
        for lines in ([COMPLETE], [PACK], [PACK, "shader pack: in use", COMPLETE],
                      ["shader pack: off with the replacements (REVIVE_SHADER_REPLACE=0)", COMPLETE]):
            with self.subTest(lines=lines), self.assertRaisesRegex(ValueError, "pack|incomplete"):
                shader_tune.check_run(self.run_files("B1", lines), DEVICE, GROUP)

    def test_only_replacements_of_trial_hashes_mask_the_comparison(self):
        lines = [PACK, 'shader replaced hash="0123456789abcdee" stage="compute"',
                 f'shader replacement skipped hash="{FIRST}" stage="compute"', COMPLETE]
        shader_tune.check_run(self.run_files("A1", lines), DEVICE, GROUP)
        for token in (FIRST, f'"{SECOND}"'):
            with self.subTest(token=token), self.assertRaisesRegex(ValueError, "replacement"):
                log = self.run_files("A1", [f"shader replaced hash={token} stage=compute", *lines])
                shader_tune.check_run(log, DEVICE, GROUP)
        with self.assertRaisesRegex(ValueError, "replacement"):
            masked = f'shader replaced   \x1b[3mhash\x1b[0m="{FIRST}"'
            shader_tune.check_run(self.run_files("A1", [masked, *lines]), DEVICE, GROUP)


class WarmupTests(EvidenceFixture):
    def setUp(self):
        super().setUp()
        self.programs = self.root / "programs"
        self.programs.mkdir()
        for shader in GROUP:
            (self.programs / f"{shader}.bin").write_bytes(shader.encode())
        for arm in "AB":
            self.run_files(arm + "warm", [PACK, COMPLETE])
            (self.root / f"dxil-{arm}").mkdir()
            for shader in GROUP:
                self.dump(arm, shader, "cdxil").write_bytes(shader.encode())
                self.dump(arm, shader, "dxil").write_bytes((arm + shader).encode())

    def dump(self, arm, shader, extension):
        return self.root / f"dxil-{arm}" / f"{shader}.compute.{extension}"

    def verify(self):
        return shader_tune.verify_warmups(self.root, self.programs, GROUP, DEVICE)

    def test_records_both_runtime_digests_for_each_program(self):
        self.assertEqual(self.verify(), {
            shader: {arm: hashlib.sha256((arm + shader).encode()).hexdigest() for arm in "AB"}
            for shader in GROUP
        })

    def test_empty_inputs_do_not_match(self):
        (self.programs / f"{FIRST}.bin").write_bytes(b"")
        for arm in "AB":
            self.dump(arm, FIRST, "cdxil").write_bytes(b"")
        with self.assertRaisesRegex(ValueError, "input"):
            self.verify()

    def test_each_arm_must_match_screened_bytes_even_if_both_arms_agree(self):
        for arms in ("A", "B", "AB"):
            for arm in "AB":
                self.dump(arm, SECOND, "cdxil").write_bytes((FIRST if arm in arms else SECOND).encode())
            with self.subTest(arms=arms), self.assertRaisesRegex(ValueError, SECOND + ".*input"):
                self.verify()

    def test_other_shader_files_cannot_stand_in_for_missing_evidence(self):
        for path in (self.programs / f"{SECOND}.bin", self.dump("A", SECOND, "cdxil"),
                     self.dump("B", SECOND, "dxil")):
            data = path.read_bytes()
            path.unlink()
            with self.subTest(path=path.name), self.assertRaises((FileNotFoundError, ValueError)):
                self.verify()
            path.write_bytes(data)

    def test_each_shader_requires_nonempty_and_different_runtime_code(self):
        for arm in "AB":
            path = self.dump(arm, SECOND, "dxil")
            original = path.read_bytes()
            path.write_bytes(b"")
            with self.subTest(arm=arm), self.assertRaisesRegex(ValueError, SECOND + ".*runtime"):
                self.verify()
            path.write_bytes(original)
        self.dump("B", SECOND, "dxil").write_bytes(self.dump("A", SECOND, "dxil").read_bytes())
        with self.assertRaisesRegex(ValueError, SECOND + ".*no effect"):
            self.verify()

    def test_both_warmup_logs_are_checked_for_masked_shaders(self):
        for arm in "AB":
            self.run_files(arm + "warm", [PACK, f"shader replaced hash={SECOND}", COMPLETE])
            with self.subTest(arm=arm), self.assertRaisesRegex(ValueError, "replacement"):
                self.verify()
            self.run_files(arm + "warm", [PACK, COMPLETE])


class CaptureTests(EvidenceFixture):
    def setUp(self):
        super().setUp()
        lines, rows = sample()
        # Clear only measured drops and waits. The lead and boundary frames still have both.
        self.frames = "\n".join(rows).replace(",3,0.000,", ",0,0.000,").replace(",0,5.000,", ",0,0.000,")
        workers = "recording threads: 5 (native, async compute enabled)"
        lines.remove("console   Xbox Series X")
        self.lines = [PACK, POLICY, workers, START, WARM, ACTIVE, *lines]
        start = next(i for i, line in enumerate(self.lines) if "name=walk" in line)
        report = (MARK + "per frame over 100 frames: graphics queue 3.00 ms in 2 kinds, "
                  "compute queue 0.00 ms in 0 kinds, 0.0 marks not taken")
        self.lines.insert(start + 1, event(8, report))
        self.lines.insert(start + 3, event(13, report))
        # Only the second window is wholly within movement.
        self.trace = []
        for n in (1, 2):
            self.trace.extend([f"# report {n}, 100 frames", f"2\t0.25\t3\tcompute {FIRST}",
                               f"1\t2\t3\tcompute {SECOND}"])

    def capture(self):
        log = self.run_files("B1", self.lines)
        log.with_suffix(".csv").write_text(self.frames, encoding="utf-8-sig")
        log.with_suffix(".tsv").write_text("\n".join(self.trace), encoding="utf-8-sig")
        return shader_tune.capture(log, DEVICE, GROUP)

    def test_binds_frame_and_timing_files_to_per_shader_measurements(self):
        run = self.capture()
        self.assertEqual(run["name"], "B1")
        for key, name in (("frames", "B1.csv"), ("timings", "B1.tsv")):
            self.assertEqual(run[key], hashlib.sha256((self.root / name).read_bytes()).hexdigest())
        common = dict(windows=1, total_windows=1, fps=round(2494 / 57.92, 3), p99_ms=40)
        self.assertEqual(run["shaders"], {FIRST: dict(common, ms=2, calls=0.25),
                                          SECOND: dict(common, ms=1, calls=2)})

    def test_shader_only_in_lead_window_does_not_count(self):
        self.trace[-1] = self.trace[-1].replace(SECOND, "fedcba9876543211")
        with self.assertRaisesRegex(ValueError, SECOND + ".*absent"):
            self.capture()

    def test_rejects_replaced_shader_even_with_valid_timing_rows(self):
        self.lines.insert(1, f'shader replaced \x1b[3mhash\x1b[0m="{SECOND}" stage="compute"')
        with self.assertRaisesRegex(ValueError, "replac"):
            self.capture()

    def test_timed_run_also_requires_pack_to_be_disabled(self):
        self.lines.remove(PACK)
        with self.assertRaisesRegex(ValueError, "pack"):
            self.capture()

    def test_rejects_dropped_draws_in_movement_log(self):
        self.lines.insert(-2, event(64, "dropped per frame: 1 without a host pipeline"))
        with self.assertRaisesRegex(ValueError, "dropped draws"):
            self.capture()

    def test_rejects_dropped_draws_in_measured_frame(self):
        self.frames = self.frames.replace(",0,0.000,", ",1,0.000,", 1)
        with self.assertRaisesRegex(ValueError, "dropped draws"):
            self.capture()

    def test_rejects_wrong_queue_workers_or_route(self):
        original = self.lines
        for before, after in (("SeparateCompute", "SingleQueue"), ("enabled", "off"),
                              ("threads: 5", "threads: 0"), ("name=lead", "name=setup")):
            self.lines = [line.replace(before, after) for line in original]
            with self.subTest(before=before), self.assertRaises(ValueError):
                self.capture()


class TranslationTests(EvidenceFixture):
    def setUp(self):
        super().setUp()
        self.harness = self.root / "gpu_diff.exe"
        self.programs = self.root / "programs"
        self.dlls = self.root / "runtime"
        self.folder = self.root / "production"
        self.outputs = {shader: {arm: (arm + shader).encode() for arm in "AB"} for shader in GROUP}
        self.code = {
            shader: {arm: hashlib.sha256(data).hexdigest() for arm, data in pair.items()}
            for shader, pair in self.outputs.items()
        }
        runner = patch("shader_tune.subprocess.run", side_effect=self.emit)
        self.runner = runner.start()
        self.addCleanup(runner.stop)

    def emit(self, command, *, env, cwd, check, **kwargs):
        self.assertEqual(command, [self.harness.resolve(), "--ignored", "--exact", "profile_production_rdna4"])
        self.assertTrue(check)
        self.assertEqual(cwd, self.folder)
        self.assertEqual(env["VX_DIFF_HOST"], "rdna4")
        self.assertEqual(env["VX_DIFF_ADAPTER"], "warp")
        shader = Path(env["VX_DIFF_PROGRAMS"]).stem
        self.assertEqual(env["VX_DIFF_PROGRAMS"], str((self.programs / f"{shader}.bin").resolve()))
        self.assertEqual(env["VX_DIFF_PROFILE_B"], GROUP[shader])
        folder = Path(env["VX_DIFF_DUMP"])
        self.assertEqual(folder, self.folder.resolve())
        for arm, data in self.outputs[shader].items():
            (folder / f"{shader}.production.{arm.lower()}.dxil").write_bytes(data)

    def verify(self):
        shader_tune.verify_translations(self.harness, self.programs, GROUP, self.dlls,
                                        self.code, self.folder)

    def test_matching_generated_pairs_for_every_shader(self):
        self.verify()
        self.assertEqual(self.runner.call_count, len(GROUP))

    def test_rejects_mismatched_baseline(self):
        self.outputs[SECOND]["A"] = b"wrong baseline"
        with self.assertRaisesRegex(ValueError, SECOND + " A differs"):
            self.verify()

    def test_rejects_mismatched_candidate(self):
        self.outputs[SECOND]["B"] = b"wrong candidate"
        with self.assertRaisesRegex(ValueError, SECOND + " B differs"):
            self.verify()

    def test_requires_both_generated_files_even_after_successful_exit(self):
        del self.outputs[SECOND]["B"]
        with self.assertRaises(FileNotFoundError) as caught:
            self.verify()
        self.assertEqual(Path(caught.exception.filename).name, f"{SECOND}.production.b.dxil")

    def test_harness_failure_stops_verification(self):
        error = shader_tune.subprocess.CalledProcessError(101, self.harness)
        self.runner.side_effect = error
        with self.assertRaises(shader_tune.subprocess.CalledProcessError) as caught:
            self.verify()
        self.assertIs(caught.exception, error)
        self.runner.assert_called_once()


if __name__ == "__main__":
    unittest.main()
