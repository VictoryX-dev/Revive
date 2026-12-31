from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch

import tune_play


SAVE = Path("7952987A/slot.dat")
PIPELINES = Path("pipelines/created-shaders.bin")
OVERRIDES = {"fedcba9876543210": "nofixed", "0123456789abcdef": "nohoistwide"}
FIXED = dict(ANTILAG2="0", ASYNC_COMPUTE="1", ASYNC_COMPUTE_QUEUE="1",
             DISPLAY_MODE="borderless", FRAME_GENERATION="off", FRAME_RATE="120",
             FSR_RR="1", LOG="info", RESOLUTION="2560x1440", SINGLE_QUEUE="0",
             TEXTURE_DETAIL="full", UPSCALER="fsr", UPSCALER_SCALE="native",
             SHADER_PACK="0", CARD_TIMES="1")


class TunePlayTests(unittest.TestCase):
    def setUp(self):
        self.stack = ExitStack()
        self.addCleanup(self.stack.close)
        base = Path(self.stack.enter_context(tempfile.TemporaryDirectory())).resolve()
        self.source = base / "live"
        self.root = base / "private trials"
        self.runtime = base / "runtime bin" / "runtime.exe"
        self.game = base / "test game.bin"
        self.route = base / "route.toml"
        self.stack.enter_context(patch.object(tune_play, "ROUTE", self.route))
        self.run = self.stack.enter_context(patch("tune_play.subprocess.run"))
        for path, content in ((self.runtime, b"runtime"), (self.game, b"game"), (self.route, b"route"),
                              (self.source / "data/7952987A/settings.ini", b"settings"),
                              (self.source / "data" / SAVE, b"original"),
                              (self.source / "cache" / PIPELINES, b"pipelines"),
                              (self.source / "cache/.revive-writer.lock", b"locked")):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)

    def launch(self, name, overrides, *, warm=False):
        return tune_play.launch(self.runtime, self.game, self.root, name, overrides, warm=warm)

    def test_overlap_with_unresolved_live_path_is_rejected(self):
        with self.assertRaises(ValueError):
            tune_play.prepare(self.source, self.source / "data/../cache/nested")
        self.assertFalse((self.source / "cache/nested").exists())

    def test_only_graphics_residency_keys_cross_between_private_warmups(self):
        relative = PIPELINES.with_name("drawn-pipelines.txt")
        original = b"a" * 32 + b"\n"
        (self.source / "cache" / relative).write_bytes(original)
        tune_play.prepare(self.source, self.root)
        for arm, extra in (("A", b"b"), ("B", b"c")):
            folder = self.root / f"cache-{arm}"
            (folder / PIPELINES).write_bytes(arm.encode())
            (folder / relative).write_bytes(original + extra * 32)
        result = tune_play.align_drawn_history(self.root)
        self.assertEqual((result["control_only"], result["candidate_only"], result["combined"]), (1, 1, 3))
        for arm in "AB":
            folder = self.root / f"cache-{arm}"
            self.assertEqual((folder / relative).read_bytes(), original + b"b" * 32 + b"\n" + b"c" * 32 + b"\n")
            self.assertEqual((folder / PIPELINES).read_bytes(), arm.encode())
        self.assertEqual((self.source / "cache" / relative).read_bytes(), original)
        again = tune_play.align_drawn_history(self.root)
        self.assertEqual(again["fingerprint"], result["fingerprint"])
        self.assertEqual(again["control_only"] + again["candidate_only"], 0)

    def test_torn_history_aborts_before_modifying_either_copy(self):
        tune_play.prepare(self.source, self.root)
        a, b = [self.root / f"cache-{arm}/pipelines/drawn-pipelines.txt" for arm in "AB"]
        a.write_bytes(b"a" * 32)
        b.write_bytes(b"b" * 31)
        with self.assertRaisesRegex(ValueError, "pipeline history"):
            tune_play.align_drawn_history(self.root)
        self.assertEqual(a.read_bytes(), b"a" * 32)
        self.assertEqual(b.read_bytes(), b"b" * 31)

    def test_prewarm_uses_only_graphics_waits_from_complete_matching_routes(self):
        trial = self.runtime.parent
        identity = dict(game="one", settings=FIXED)
        (trial / "trial.json").write_text(json.dumps(dict(scope=identity)), encoding="utf-8")
        key = "a" * 32
        line = ("INFO vx_gpu::pipeline::make: pipeline wait: where its time went ms=3 "
                f"warmed=true world=false frame=90 pso={key} shaders=[mesh abcd, pixel ef01]")
        start = "BENCH_STEP: hold input step=5 name=walk seconds=14.0"
        end = "BENCH_COMPLETE: done"
        other = line.replace(key, "b" * 32)
        (trial / "A1.log").write_text("\n".join([other, start, line, line, other.replace("mesh", "compute"),
            other.replace("warmed=true", "warmed=false"), other.replace("b" * 32, "b" * 31), end, other]))
        (trial / "B1.log").write_text("\n".join([start, other]))
        (trial / "unrelated.log").write_text("\n".join([start, other, end]))
        with self.assertRaisesRegex(ValueError, "different inputs"):
            tune_play.observed_waits(trial, dict(identity, game="two"))
        hints = tune_play.observed_waits(trial, identity)
        self.assertEqual(hints, {key.encode()})
        history = PIPELINES.with_name("drawn-pipelines.txt")
        original = b"c" * 32 + b"\n"
        (self.source / "cache" / history).write_bytes(original)
        tune_play.prepare(self.source, self.root)
        self.assertEqual(tune_play.align_drawn_history(self.root, hints)["added"], 1)
        for arm in "AB":
            self.assertIn(key.encode(), (self.root / f"cache-{arm}" / history).read_bytes().splitlines())
        self.assertEqual((self.source / "cache" / history).read_bytes(), original)
        (trial / "A1.log").unlink()
        with self.assertRaisesRegex(ValueError, "observed graphics"):
            tune_play.observed_waits(trial, identity)

    def test_seed_is_frozen_and_only_same_arm_cache_survives_warmup(self):
        tune_play.prepare(self.source, self.root)
        (self.source / "data" / SAVE).write_bytes(b"live progress")
        for arm, overrides in (("A", {}), ("B", OVERRIDES)):
            cache = self.root / f"cache-{arm}"
            self.assertFalse((cache / ".revive-writer.lock").exists())
            self.assertEqual((cache / PIPELINES).read_bytes(), b"pipelines")
            self.launch(arm + "-warm", overrides, warm=True)
            save = self.root / f"data-{arm}-warm" / SAVE
            self.assertEqual(save.read_bytes(), b"original")
            save.write_bytes(b"warm progress")
            (cache / PIPELINES).write_bytes(arm.encode())
        for arm, overrides in (("A", {}), ("B", OVERRIDES)):
            self.launch(arm + "1", overrides)
            env = self.run.call_args.kwargs["env"]
            self.assertEqual((Path(env["REVIVE_DATA_DIR"]) / SAVE).read_bytes(), b"original")
            self.assertEqual((Path(env["REVIVE_CACHE_DIR"]) / PIPELINES).read_bytes(), arm.encode())
        self.assertEqual((self.root / "seed" / SAVE).read_bytes(), b"original")
        self.assertEqual((self.source / "data" / SAVE).read_bytes(), b"live progress")
        self.assertEqual((self.source / "cache" / PIPELINES).read_bytes(), b"pipelines")
        self.assertEqual((self.source / "cache/.revive-writer.lock").read_bytes(), b"locked")

    def test_completed_trial_keeps_only_new_keys_and_can_reuse_short_waits(self):
        relative = PIPELINES.with_name("drawn-pipelines.txt")
        known, new, prior = (x * 32 for x in "abc")
        (self.source / "cache" / relative).write_text(known + "\n")
        tune_play.prepare(self.source, self.root)

        def finish(*args, **kwargs):
            folder = Path(kwargs["env"]["REVIVE_CACHE_DIR"])
            (folder / relative).write_text(f"{known}\n{new}\n")
            kwargs["stderr"].write(b"BENCH_STEP: hold input step=5 name=walk seconds=14.0\nBENCH_COMPLETE: ok\n")

        self.run.side_effect = finish
        self.launch("A1", {})
        self.assertEqual(json.loads((self.root / "A1-drawn.json").read_bytes()), [new])
        (self.root / "trial.json").write_text(json.dumps({"scope": FIXED}))
        (self.root / "hints.json").write_text(json.dumps({"keys": [prior]}))
        self.assertEqual(tune_play.observed_waits(self.root, FIXED), {new.encode(), prior.encode()})
        (self.root / "A1-drawn.json").write_text(json.dumps([new, "broken"]))
        with self.assertRaisesRegex(ValueError, "invalid graphics"):
            tune_play.observed_waits(self.root, FIXED)
        (self.root / "A1-drawn.json").write_text(json.dumps([f"{i:032x}" for i in range(401)]))
        with self.assertRaisesRegex(ValueError, "400"):
            tune_play.observed_waits(self.root, FIXED)

    def test_command_clean_environment_and_per_run_artifacts(self):
        tune_play.prepare(self.source, self.root)
        inherited = dict(PATH="keep", REVIVE_SHADER_PROFILES="stale", REVIVE_SHADER_SAVE="stale",
                         REVIVE_EXTRA="1", VICTORY_EXTRA="1", VICTORYX_EXTRA="1", VIRAGE_EXTRA="1",
                         VX_DIFF_PROGRAMS="other", BENCHMARK_RUN_DIR="other")
        self.stack.enter_context(patch.dict(os.environ, inherited, clear=True))
        for name, overrides, warm in (("A-warm", {}, True), ("B-warm", OVERRIDES, True),
                                      ("B1", OVERRIDES, False), ("A1", {}, False)):
            with self.subTest(name=name):
                log = self.launch(name, overrides, warm=warm)
                self.assertEqual(log, self.root / f"{name}.log")
                args, kwargs = self.run.call_args
                self.assertEqual(args[0], [self.runtime, "run", self.game, "--execute", "--console",
                                           "series-x", "--", "-skipToIIS"])
                self.assertEqual(kwargs["cwd"], self.runtime.parent)
                self.assertTrue(kwargs["check"])
                self.assertEqual(kwargs["timeout"], 360)
                self.assertEqual(Path(kwargs["stderr"].name), log)
                self.assertEqual(Path(kwargs["stdout"].name), log.with_suffix(".out"))
                cache = self.root / f"cache-{name[0]}"
                expected = dict(FIXED, BENCH=str(self.route), BENCH_CSV=str(log.with_suffix(".csv")),
                                CARD_TIMES_FILE=str(log.with_suffix(".tsv")), CACHE_DIR=str(cache),
                                PIPELINE_CACHE_DIR=str(cache / "pipelines"),
                                DATA_DIR=str(self.root / f"data-{name}"),
                                FSR_PATH=str(self.runtime.parent / "fidelityfx"))
                if overrides:
                    expected["SHADER_PROFILES"] = "0123456789abcdef=nohoistwide,fedcba9876543210=nofixed"
                if warm:
                    expected["SHADER_SAVE"] = str(self.root / f"dxil-{name[0]}")
                self.assertEqual(json.loads(log.with_suffix(".json").read_text(encoding="utf-8")), expected)
                env = {"REVIVE_" + k: v for k, v in expected.items()}
                self.assertEqual(kwargs["env"], dict(env, PATH="keep"))
                self.assertEqual(dict(os.environ), inherited)
        self.assertEqual(self.run.call_count, 4)

    def test_rejects_overlap_and_missing_settings_before_copying(self):
        # A regression here would otherwise copy the work directory into itself.
        copy = self.stack.enter_context(patch("tune_play.shutil.copytree"))
        for tree in ("cache", "data"):
            nested = self.source / tree / "work"
            with self.subTest(tree=tree), self.assertRaises(ValueError):
                tune_play.prepare(self.source, nested)
            self.assertFalse(nested.exists())
        (self.source / "data/7952987A/settings.ini").unlink()
        with self.assertRaises(ValueError):
            tune_play.prepare(self.source, self.root)
        self.assertFalse(self.root.exists())
        copy.assert_not_called()

    def test_rejects_invalid_arm_profile_or_missing_private_cache_before_launch(self):
        tune_play.prepare(self.source, self.root)
        for name, overrides in (("A1", OVERRIDES), ("B1", {}), ("C1", {}),
                                ("B2", {"*": "nofixed"}), ("B3", {"0123456789abcdef": "auto"})):
            with self.subTest(name=name), self.assertRaises(ValueError):
                self.launch(name, overrides)
        (self.root / "cache-A" / PIPELINES).unlink()
        with self.assertRaises(ValueError):
            self.launch("A2", {})
        self.run.assert_not_called()
        self.assertFalse(list(self.root.glob("data-*")))

    def test_scope_binds_device_settings_code_game_and_route_independent_of_location(self):
        device = dict(hardware="card", driver="1.2")
        seed = self.source / "data"
        original_seed = tune_play.scope(self.runtime, self.game, device, seed)
        (seed / SAVE).write_bytes(b"different progress")
        self.assertNotEqual(tune_play.scope(self.runtime, self.game, device, seed), original_seed)
        home = self.runtime.parent
        files = [self.runtime, home / "helper.dll"]
        for folder in ("shader-replace", "D3D12", "fidelityfx", "ags"):
            files.append(home / folder / "nested/file.bin")
        for path in files[1:]:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"library")
        scope = tune_play.scope(self.runtime, self.game, device)
        self.assertEqual(scope["device"], device)
        self.assertEqual(scope["console"], "series-x")
        self.assertEqual(scope["settings"], FIXED)
        for key, path in (("game", self.game), ("route", self.route), ("runtime", self.runtime)):
            self.assertEqual(scope[key], hashlib.sha256(path.read_bytes()).hexdigest())
        relocated = shutil.copytree(home, home.with_name("relocated"))
        (relocated / "capture.log").write_bytes(b"noise")
        self.assertEqual(tune_play.scope(relocated / self.runtime.name, self.game, device), scope)
        for path in files:
            with self.subTest(path=path):
                original = path.read_bytes()
                path.write_bytes(b"changed")
                changed = tune_play.scope(self.runtime, self.game, device)
                self.assertNotEqual(changed["bundle"], scope["bundle"])
                path.write_bytes(original)
        files[1].rename(home / "renamed.dll")
        self.assertNotEqual(tune_play.scope(self.runtime, self.game, device)["bundle"], scope["bundle"])


if __name__ == "__main__":
    unittest.main()
