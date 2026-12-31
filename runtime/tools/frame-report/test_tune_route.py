from pathlib import Path
import tempfile
import unittest

import frame_limit
from motion_gpu import MARK
from test_frame_limit import sample
from test_startup import RELEASE, START
from test_walk import event
from tune_route import validate


WARM = (RELEASE.replace("created_without_blob=7452", "created_without_blob=0")
        + " shader_cache_hits=6212 shader_cache_misses=0")
ACTIVE = "FSR Ray Regeneration: active, denoising indirect specular reflections render=2560x1440"
FALLBACK = "FSR Ray Regeneration: frame fell back to title reflection denoiser"
GPU = (MARK + "per frame over 220 frames: graphics queue 20.00 ms in 100 kinds, "
       "compute queue 2.00 ms in 12 kinds, 0.0 marks not taken")
OPTIONS = ("settings   settings.ini: upscaler_mode=quality, ray_regeneration=off; "
           "fixed by the environment: upscaler_mode=native (REVIVE_UPSCALER_SCALE), "
           "ray_regeneration=1 (REVIVE_FSR_RR), frame_generation=off (REVIVE_FRAME_GENERATION), "
           "texture_detail=full (REVIVE_TEXTURE_DETAIL)")


class TuneRouteTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "probe.log"
        log, rows = sample()
        # Leave setup, lead, boundary and exit drops and waits untouched.
        self.frames = "\n".join(rows).replace(",3,0.000,", ",0,0.000,").replace(",0,5.000,", ",0,0.000,")
        # Two report boundaries within the walk enclose one complete GPU window.
        index = next(i for i, line in enumerate(log) if "name=walk" in line)
        log.insert(index + 1, event(8, GPU))
        log.insert(index + 3, event(13, GPU))
        self.log = "\n".join([START, WARM, OPTIONS, FALLBACK, ACTIVE,
                              "shader replacements: folder read usable=107 refused=0"] + log)
        self.path.with_suffix(".csv").write_text(self.frames, encoding="utf-8-sig")

    def run_log(self, text):
        self.path.write_text(text, encoding="utf-8-sig")
        return validate(self.path)

    def test_exact_report_with_combined_or_redirected_stdout(self):
        lines = self.log.splitlines()
        expected = frame_limit.analyze(lines, self.frames.splitlines(), orbit=True)
        self.assertEqual(self.run_log(self.log), expected)
        stdout = [s for s in lines if s.startswith(("settings", "console", "dlss"))]
        self.path.with_suffix(".out").write_text("\n".join(stdout), encoding="utf-8-sig")
        self.assertEqual(self.run_log("\n".join(s for s in lines if s not in stdout)), expected)

    def test_profile_and_live_settings(self):
        for before, after in (("Series X", "Series S"), ("2560", "1920"),
                              ("render=2560x1440 upscale=", "render=1706x960 upscale="),
                              ("frame_rate 120", "frame_rate 60"), ("8.333333ms", "16.667ms"),
                              ("texture_detail=full", "texture_detail=2 levels down"),
                              ("upscaler_mode=native", "upscaler_mode=quality"),
                              ("frame_generation=off", "frame_generation=on"),
                              ("frame generation off", "frame generation on"),
                              ("ray_regeneration=1", "ray_regeneration=0"), (ACTIVE, ""),
                              (ACTIVE, ACTIVE.replace("2560", "1920")),
                              (OPTIONS, OPTIONS + "\nsettings   menu: texture_detail full -> low, at once")):
            with self.subTest(after=after), self.assertRaises(ValueError):
                self.run_log(self.log.replace(before, after))
        self.assertTrue(self.run_log(self.log.replace(OPTIONS, ""))["gpu_probe"])

    def test_interruption_reports_only_scored_frames(self):
        # Setup, boundary and exit have larger waits and drops than the inserted event.
        bad = self.frames.replace(",0,0.000,", ",2,10.390,", 1)
        self.path.with_suffix(".csv").write_text(bad, encoding="utf-8-sig")
        with self.assertRaisesRegex(ValueError, r"1 affected frame.*hold:walk frame 1014.*10\.390 ms.*2 dropped"):
            self.run_log(self.log)

    def test_requires_warm_cache_evidence_and_no_shader_failures(self):
        for before, after in ((WARM, ""), (WARM, WARM + "\n" + WARM),
                              ("created_without_blob=0", "created_without_blob=1"),
                              ("shader_cache_misses=0", "shader_cache_misses=5"),
                              ("shader_cache_hits=6212", "shader_cache_hits=0"),
                              ("refused=0", "refused=1")):
            with self.subTest(after=after), self.assertRaises(ValueError):
                self.run_log(self.log.replace(before, after))
        for error in ("shader: does not translate, its pipelines' draws are dropped",
                      "shader pack entry refused: invalid", "shader replacement refused: bad",
                      "shader compilation failed", "host pipeline: refused"):
            with self.subTest(error=error), self.assertRaises(ValueError):
                self.run_log(self.log + "\n" + error)

    def test_requires_complete_orbit_and_measured_probe(self):
        for before, after in (("name=lead", "name=setup"), ("BENCH_COMPLETE:", ""),
                              ("T12:01:05", "T12:01:12"), ("in_vehicle=false", "in_vehicle=true"),
                              (GPU, ""), (GPU, "other (REVIVE_CARD_TIMES)"), (event(13, GPU), ""),
                              (event(8, GPU), event(6, GPU)), (event(13, GPU), event(69, GPU)),
                              ("0.0 marks not taken", "1.0 marks not taken")):
            with self.subTest(before=before), self.assertRaises(ValueError):
                self.run_log(self.log.replace(before, after))
        for issue in (FALLBACK, "pipeline wait: where its time went ms=40", "dropped per frame: 1",
                      "dropped per frame: 0 without a host pipeline (0 being made), 1 indirect executions"):
            with self.subTest(issue=issue), self.assertRaises(ValueError):
                self.run_log(self.log.replace(GPU, GPU + "\n" + issue))

    def test_measured_counters_and_missing_or_bad_files(self):
        with self.assertRaises(ValueError):
            validate(self.path)
        csv = self.path.with_suffix(".csv")
        csv.unlink()
        with self.assertRaises(ValueError):
            self.run_log(self.log)
        for bad in (self.frames.rsplit("\n", 1)[0], self.frames + '\n"unfinished',
                    self.frames.replace(",0,0.000,", ",1,0.000,", 1),
                    self.frames.replace(",0,0.000,", ",0,0.001,", 1)):
            csv.write_text(bad, encoding="utf-8-sig")
            with self.assertRaises(ValueError):
                self.run_log(self.log)


if __name__ == "__main__":
    unittest.main()
