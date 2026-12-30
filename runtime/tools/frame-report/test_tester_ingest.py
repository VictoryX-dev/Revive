"""Unit tests for tester_ingest.py using synthetic zip-logs and card-times.tsv fixtures."""
from __future__ import annotations

import csv
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import zipfile

import tester_ingest

HERE = Path(__file__).resolve().parent


def _write_zip(dest: Path, entries: dict[str, str | bytes]) -> Path:
    with zipfile.ZipFile(dest, "w", compression=zipfile.ZIP_STORED) as archive:
        for name, content in entries.items():
            archive.writestr(name, content)
    return dest


def _amd_bundle(root: Path) -> Path:
    log = "\n".join(
        [
            "2026-12-29T10:00:00Z INFO vx_gpu::host: host device: selected high-performance adapter adapter=AMD Radeon RX 9070 XT vendor=0x1002 vram_mb=16384",
            "2026-12-29T10:00:00Z INFO vx_gpu::host: host device: identified AMD GPU generation generation=RDNA 4 device_id=0x7550",
            "2026-12-29T10:00:01Z INFO vx_gpu::host: Adrenalin 25.3.1",
            "2026-12-29T10:00:02Z INFO vx_gpu::fsr: first upscaler dispatch render=1706x960 upscale=2560x1440",
            "2026-12-29T10:00:05Z INFO vx_gpu::pipeline::make: pipeline wait: where its time went ms=142.5 driver=18.2 translate=2.1 pso=g:deadbeef+0x1234abcd",
            "2026-12-29T10:00:06Z INFO vx_gpu::pipeline::make: pipeline: a draw or dispatch waited for its pipeline in play ms=280 made_by_this_thread=false shaders=[Pixel(0x1234abcd), Vertex(0xcafebabe)] frame=320 pso=g:cafebabe+1234abcd",
            "2026-12-29T10:00:10Z INFO vx_gpu::host:   card memory, the system's count: the card's own in use 9800 MB of a budget of 14500 MB, the PC's shared with the card in use 200 MB of 16384 MB",
            "2026-12-29T10:00:20Z INFO vx_gpu::bench_frames: BENCH_FRAMES spot=cruise_out frames=600 avg_fps=112.50 low1_fps=84.20 low01_fps=68.40 p50_ms=8.500 p95_ms=11.200 p99_ms=11.876 max_ms=16.400 hitches=0 worst_hitch_ms=0.000 n50=0 n100=0",
            "exit code: Some(0)",
        ]
    )
    return _write_zip(
        root / "amd-rdna4-tester.zip",
        {
            "logs/run-1001.log": log,
            "options.ini": "preset = high\n",
            "data/7952987A/settings.ini": "resolution = 2560x1440\nupscaler = fsr\nupscaler_mode = quality\nframe_generation = 2x\nframe_generator = fsr\n",
        },
    )


def _nvidia_bundle(root: Path) -> Path:
    log = "\n".join(
        [
            "\x1b[2m2026-12-29T11:00:00Z\x1b[0m INFO vx_gpu::host: host device: selected high-performance adapter adapter=\"NVIDIA GeForce RTX 5080\" vendor=0x10de vram_mb=16384",
            "2026-12-29T11:00:01Z INFO vx_gpu::shader_replace: Blackwell driver=616.64",
            "2026-12-29T11:00:02Z WARN vx_gpu::shader_replace: shader replacement refused: .srvs/.tsrvs shift dword 4 collides with existing user_data; the translation is used",
            "2026-12-29T11:00:05Z INFO vx_gpu::host: times between presents over 200 frames: shortest 6.1 ms, median 8.0, 95th percentile 10.5, 99th 12.5, longest 18.0; change from one to the next: median 0.4 ms, 95th percentile 1.2, largest 3.1",
            "2026-12-29T11:00:05Z INFO vx_gpu::host: 120.0 fps, 8.333 ms/frame (1.2 ms preparing: copies 0.1 ms 1.0 MB; 7.1 ms on the GPU; 0.0 ms copying back 0.0 MB), 8200 draws/frame; dropped per frame: 0",
            "2026-12-29T11:00:05Z INFO vx_gpu::host:   card memory, the system's count: the card's own in use 11200 MB of a budget of 15000 MB, the PC's shared with the card in use 120 MB of 32768 MB",
            "2026-12-29T11:00:10Z ERROR vx_gpu::host: ReVIve: host GPU failure: device removed: Hung (0x887A0006)",
            "exit code: Some(-2005270523)",
        ]
    )
    return _write_zip(
        root / "nvidia-rtx5080-crash.zip",
        {
            "logs/run-2001.log": log.encode("utf-8"),
            "data/7952987A/settings.ini": "resolution = 3840x2160\nupscaler = dlss\nupscaler_mode = performance\nframe_generation = 4x\nframe_generator = dlss\n",
            "data/7952987A/crashes.log": "2026-12-29T11:00:10Z device removed: driver internal error (0x887A0020)\n",
        },
    )


def _intel_bundle(root: Path) -> Path:
    log = "\n".join(
        [
            "2026-12-29T12:00:00Z INFO vx_gpu::host: host device: selected high-performance adapter adapter=Intel(R) Arc(TM) B580 Graphics vendor=0x8086 vram_mb=12288",
            "2026-12-29T12:00:00Z INFO vx_gpu::host: D3D12 driver version: 32.0.101.6559",
            "2026-12-29T12:00:01Z INFO vx_gpu::xess: upscaler: XeSS ready",
            "2026-12-29T12:00:15Z INFO vx_gpu::bench_frames: BENCH_FRAMES spot=spawn frames=300 avg_fps=74.50 low1_fps=55.00 low01_fps=45.00 p50_ms=13.200 p95_ms=16.800 p99_ms=18.182 max_ms=24.000 hitches=0 worst_hitch_ms=0.000 n50=0 n100=0",
            "exit code: Some(0)",
        ]
    )
    return _write_zip(
        root / "intel-arc-b580.zip",
        {
            "bin/logs/run-3001.log": log,
            "options.ini": "quality_preset = medium\n",
            "data-beside-ReVIve/7952987A/settings.ini": "resolution = 1920x1080\nupscaler = xess\nupscaler_mode = balanced\nframe_generation = 2x\nframe_generator = xefg\n",
        },
    )


class TesterIngestTests(unittest.TestCase):
    def test_ingest_amd_nvidia_intel_zips_and_outputs(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _amd_bundle(root)
            _nvidia_bundle(root)
            _intel_bundle(root)

            md_out = root / "out" / "summary.md"
            csv_out = root / "out" / "summary.csv"
            json_out = root / "out" / "summary.json"

            cmd = [
                sys.executable,
                str(HERE / "tester_ingest.py"),
                "ingest",
                str(root),
                "--markdown",
                str(md_out),
                "--csv",
                str(csv_out),
                "--json",
                str(json_out),
            ]
            proc = subprocess.run(cmd, capture_output=True, text=True, check=True)
            self.assertEqual(proc.stderr, "")
            md_text = md_out.read_text(encoding="utf-8")
            self.assertEqual(proc.stdout, md_text)

            # Vendor grouping order: AMD -> NVIDIA -> Intel
            amd_idx = md_text.index("## AMD (1)")
            nv_idx = md_text.index("## NVIDIA (1)")
            intel_idx = md_text.index("## Intel (1)")
            self.assertLess(amd_idx, nv_idx)
            self.assertLess(nv_idx, intel_idx)

            payload = json.loads(json_out.read_text(encoding="utf-8"))
            self.assertEqual(payload["bundle_count"], 3)

            amd = payload["vendors"]["AMD"]["reports"][0]
            self.assertEqual(amd["adapter"], "AMD Radeon RX 9070 XT")
            self.assertEqual(amd["driver_version"], "25.3.1")
            self.assertEqual(amd["resolution"], "2560x1440")
            self.assertEqual(amd["preset"], "high")
            self.assertEqual(amd["upscaler"], "fsr (quality)")
            self.assertEqual(amd["fg_state"], "2x (fsr)")
            self.assertEqual(amd["avg_fps"], 112.5)
            self.assertEqual(amd["low1_fps"], 84.2)
            self.assertEqual(amd["low01_fps"], 68.4)
            self.assertEqual(amd["pso_wait_count"], 2)
            self.assertEqual(amd["pso_wait_max_ms"], 280.0)
            self.assertEqual(amd["pso_wait_hashes"], ["0xdeadbeef", "0x1234abcd", "0xcafebabe"])
            self.assertEqual(amd["vram_peak_used_mb"], 9800)
            self.assertEqual(amd["vram_peak_budget_mb"], 14500)

            nv = payload["vendors"]["NVIDIA"]["reports"][0]
            self.assertEqual(nv["adapter"], "NVIDIA GeForce RTX 5080")
            self.assertEqual(nv["driver_version"], "616.64")
            self.assertEqual(nv["avg_fps"], 120.0)
            self.assertEqual(nv["low1_fps"], 80.0)
            self.assertEqual(nv["p50_ms"], 8.0)
            self.assertEqual(nv["p99_ms"], 12.5)
            self.assertEqual(nv["dropped_per_frame"], 0.0)
            self.assertEqual(nv["shader_replace_refused_count"], 1)
            self.assertEqual(nv["device_removed_codes"], ["0x887A0006", "0x887A0005", "0x887A0020"])
            self.assertGreaterEqual(nv["d3d12_error_count"], 2)

            intel = payload["vendors"]["Intel"]["reports"][0]
            self.assertEqual(intel["adapter"], "Intel(R) Arc(TM) B580 Graphics")
            self.assertEqual(intel["driver_version"], "32.0.101.6559")
            self.assertEqual(intel["upscaler"], "xess (balanced)")
            self.assertEqual(intel["fg_state"], "2x (xefg)")

            with csv_out.open(encoding="utf-8", newline="") as f:
                csv_rows = list(csv.DictReader(f))
            self.assertEqual([r["vendor"] for r in csv_rows], ["AMD", "NVIDIA", "Intel"])

    def test_gate_passes_and_diffs_card_times_tsv(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            v3_csv = root / "v3.csv"
            v4_csv = root / "v4.csv"
            v3_cards = root / "v3_cards.tsv"
            v4_cards = root / "v4_cards.tsv"
            gate_json = root / "gate.json"

            # frame_report.py window CSV schema
            v3_csv.write_text(
                "utc,frames,p50,p95,worst,p99,ms,prep,draws,dropped\n"
                "2026-12-29T00:00:00Z,100,10.0,12.0,16.0,14.0,10.5,2.0,7000,0\n"
                "2026-12-29T00:00:01Z,100,10.0,12.0,15.0,14.0,10.5,2.0,7000,0\n",
                encoding="utf-8",
            )
            # Slight p50 noise (+0.15ms <= 0.25ms tolerance) and improved 1% low
            v4_csv.write_text(
                "utc,frames,p50,p95,worst,p99,ms,prep,draws,dropped\n"
                "2026-12-29T00:01:00Z,100,10.15,11.8,14.0,12.5,10.2,1.8,7000,0\n"
                "2026-12-29T00:01:01Z,100,10.15,11.8,14.5,12.5,10.2,1.8,7000,0\n",
                encoding="utf-8",
            )

            v3_cards.write_text(
                "# report 1, 100 frames\n"
                "2.50000\t10.000\t0.3000\tdraws: pixel 0xaaaa1111 + vertex 0xbbbb2222\n"
                "0.80000\t2.000\t0.4000\tcompute 0xcccc3333\n"
                "1.00000\t1.000\t1.0000\tlayer: FSR upscaling\n",
                encoding="utf-8",
            )
            v4_cards.write_text(
                "# report 1, 100 frames\n"
                "1.40000\t10.000\t0.2000\tdraws: pixel 0xaaaa1111 + vertex 0xbbbb2222\n"
                "1.15000\t2.000\t0.5500\tcompute 0xcccc3333\n"
                "1.00000\t1.000\t1.0000\tlayer: FSR upscaling\n",
                encoding="utf-8",
            )

            cmd = [
                sys.executable,
                str(HERE / "tester_ingest.py"),
                "gate",
                "--baseline-csv",
                str(v3_csv),
                "--candidate-csv",
                str(v4_csv),
                "--baseline-cards",
                str(v3_cards),
                "--candidate-cards",
                str(v4_cards),
                "--max-ms-regression",
                "0.25",
                "--json",
                str(gate_json),
            ]
            proc = subprocess.run(cmd, capture_output=True, text=True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn("Carbon V4 A/B Regression Gate: **PASS**", proc.stdout)
            self.assertIn("Top Improved Shaders / Zones", proc.stdout)
            self.assertIn("Top Regressed Shaders / Zones", proc.stdout)

            data = json.loads(gate_json.read_text(encoding="utf-8"))
            self.assertTrue(data["passed"])
            self.assertEqual(data["card_diff"]["top_improved"][0]["name"], "draws: pixel 0xaaaa1111 + vertex 0xbbbb2222")
            self.assertAlmostEqual(data["card_diff"]["top_improved"][0]["delta_ms"], -1.1, places=5)
            self.assertEqual(data["card_diff"]["top_regressed"][0]["name"], "compute 0xcccc3333")
            self.assertAlmostEqual(data["card_diff"]["top_regressed"][0]["delta_ms"], 0.35, places=5)

    def test_gate_fails_on_dropped_and_regressions_and_supports_approval(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            v3_csv = root / "v3_ingest.csv"
            v4_dropped = root / "v4_dropped.csv"
            v4_p50_reg = root / "v4_p50_reg.csv"
            v4_low1_reg = root / "v4_low1_reg.csv"

            v3_csv.write_text(
                "vendor,bundle,frames,avg_fps,low1_fps,p50_ms,p95_ms,p99_ms,max_ms,dropped_per_frame\n"
                "AMD,a.zip,500,100.0,80.0,10.0,11.5,12.5,15.0,0\n",
                encoding="utf-8",
            )
            # 1) Dropped > 0 must fail
            v4_dropped.write_text(
                "vendor,bundle,frames,avg_fps,low1_fps,p50_ms,p95_ms,p99_ms,max_ms,dropped_per_frame\n"
                "AMD,b.zip,500,100.0,80.0,10.0,11.5,12.5,15.0,0.5\n",
                encoding="utf-8",
            )
            # 2) p50 regression (+0.50ms > 0.25ms) must fail
            v4_p50_reg.write_text(
                "vendor,bundle,frames,avg_fps,low1_fps,p50_ms,p95_ms,p99_ms,max_ms,dropped_per_frame\n"
                "AMD,c.zip,500,95.0,80.0,10.5,11.5,12.5,15.0,0\n",
                encoding="utf-8",
            )
            # 3) 1% low regression: 80 fps (12.5ms) -> 70 fps (14.286ms), +1.786ms > 0.25ms must fail
            v4_low1_reg.write_text(
                "vendor,bundle,frames,avg_fps,low1_fps,p50_ms,p95_ms,p99_ms,max_ms,dropped_per_frame\n"
                "AMD,d.zip,500,98.0,70.0,10.0,12.0,14.286,18.0,0\n",
                encoding="utf-8",
            )

            base_cmd = [sys.executable, str(HERE / "tester_ingest.py"), "gate", "--baseline-csv", str(v3_csv)]
            for bad_csv in (v4_dropped, v4_p50_reg, v4_low1_reg):
                with self.subTest(bad_csv=bad_csv.name):
                    proc = subprocess.run([*base_cmd, "--candidate-csv", str(bad_csv)], capture_output=True, text=True)
                    self.assertEqual(proc.returncode, 1)
                    self.assertIn("Carbon V4 A/B Regression Gate: **FAIL**", proc.stdout)

            # Approving p50 regression flips exit code to 0
            proc_ok = subprocess.run(
                [*base_cmd, "--candidate-csv", str(v4_p50_reg), "--approve-p50"],
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc_ok.returncode, 0, proc_ok.stderr)
            self.assertIn("APPROVED", proc_ok.stdout)

    def test_gate_invalid_inputs_return_exit_2(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            v3_csv = root / "v3.csv"
            v3_csv.write_text("p50_ms,dropped\n10.0,0\n", encoding="utf-8")
            proc = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "tester_ingest.py"),
                    "gate",
                    "--baseline-csv",
                    str(v3_csv),
                    "--candidate-csv",
                    str(v3_csv),
                    "--baseline-cards",
                    str(root / "only_one.tsv"),
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 2)
            self.assertIn("--baseline-cards and --candidate-cards", proc.stderr)

    def test_gate_accepts_raw_victoryx_bench_csv(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            v3_raw = root / "v3_walk.csv"
            v4_raw = root / "v4_walk.csv"
            v3_lines = ["t_ms,frame_ms,segment,dropped_draws"]
            v4_lines = ["t_ms,frame_ms,segment,dropped_draws"]
            v3_lines.append("10.0,30.0,free,0")
            v4_lines.append("10.0,35.0,free,0")
            for i in range(100):
                v3_lines.append(f"{20 + i * 17.5:.1f},17.50,hold:walk,0")
                v4_lines.append(f"{20 + i * 17.0:.1f},17.00,hold:walk,0")
            v3_raw.write_text("\n".join(v3_lines) + "\n", encoding="utf-8")
            v4_raw.write_text("\n".join(v4_lines) + "\n", encoding="utf-8")
            proc = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "tester_ingest.py"),
                    "gate",
                    "--baseline-csv",
                    str(v3_raw),
                    "--candidate-csv",
                    str(v4_raw),
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn("Carbon V4 A/B Regression Gate: **PASS**", proc.stdout)

    def test_card_times_gameplay_only_filters_menu_and_avoids_between_lists_double_count(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base_csv = root / "base.csv"
            cand_csv = root / "cand.csv"
            frame_csv = "frames,p50_ms,low1_fps,avg_fps,dropped_per_frame\n300,8.0,115.0,125.0,0\n"
            base_csv.write_text(frame_csv, encoding="utf-8")
            cand_csv.write_text(frame_csv, encoding="utf-8")

            base_cards = root / "base-cards.tsv"
            cand_cards = root / "cand-cards.tsv"
            base_cards.write_text(
                "\n".join(
                    [
                        "# report 1, 18 frames",
                        "16.8000\t16.8000\t1\tbetween lists",
                        "0.3000\t0.3000\t1\tbetween lists: lists of one submission",
                        "16.5000\t16.5000\t1\tbetween lists: a submission not yet sent",
                        "0.1800\t0.1800\t1\t[mesh 1111111111111111, pixel 2222222222222222]",
                        "# report 2, 300 frames",
                        "0.3371\t0.3371\t1\tbetween lists",
                        "0.2000\t0.2000\t1\tbetween lists: lists of one submission",
                        "0.1371\t0.1371\t1\tbetween lists: a submission not yet sent",
                        "2.5000\t2.5000\t1\tupscale: FSR 3.1.5 (compute queue)",
                        "4.2000\t4.2000\t1\t[mesh aaaa1111aaaa1111, pixel bbbb2222bbbb2222]",
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            cand_cards.write_text(
                "\n".join(
                    [
                        "# report 1, 24 frames",
                        "19.8000\t19.8000\t1\tbetween lists",
                        "0.3000\t0.3000\t1\tbetween lists: lists of one submission",
                        "19.5000\t19.5000\t1\tbetween lists: a submission not yet sent",
                        "0.1800\t0.1800\t1\t[mesh 1111111111111111, pixel 2222222222222222]",
                        "# report 2, 300 frames",
                        "0.2000\t0.2000\t1\tbetween lists",
                        "0.2000\t0.2000\t1\tbetween lists: lists of one submission",
                        "0.0000\t0.0000\t1\tbetween lists: a submission not yet sent",
                        "2.5000\t2.5000\t1\tupscale: FSR 3.1.5 (compute queue)",
                        "3.1000\t3.1000\t1\t[mesh aaaa1111aaaa1111, pixel bbbb2222bbbb2222]",
                    ]
                )
                + "\n",
                encoding="utf-8",
            )

            b_game = tester_ingest.parse_card_times_tsv(base_cards)
            c_game = tester_ingest.parse_card_times_tsv(cand_cards)
            self.assertAlmostEqual(b_game["between lists: a submission not yet sent"], 0.1371, places=4)
            self.assertAlmostEqual(c_game["between lists: a submission not yet sent"], 0.0, places=4)

            diff_game = tester_ingest.diff_card_times(b_game, c_game, gameplay_only=True)
            self.assertTrue(diff_game["gameplay_only"])
            self.assertAlmostEqual(diff_game["baseline_active_ms"], 6.7, places=4)
            self.assertAlmostEqual(diff_game["candidate_active_ms"], 5.6, places=4)
            self.assertAlmostEqual(diff_game["baseline_total_ms"], 7.0371, places=4)
            self.assertAlmostEqual(diff_game["candidate_total_ms"], 5.8, places=4)

            b_all = tester_ingest.parse_card_times_tsv(base_cards, gameplay_only=False)
            c_all = tester_ingest.parse_card_times_tsv(cand_cards, gameplay_only=False)
            self.assertGreater(
                c_all["between lists: a submission not yet sent"],
                b_all["between lists: a submission not yet sent"],
            )

            proc_game = subprocess.run(
                [
                    sys.executable,
                    str(Path(__file__).with_name("tester_ingest.py")),
                    "gate",
                    "--baseline-csv",
                    str(base_csv),
                    "--candidate-csv",
                    str(cand_csv),
                    "--baseline-cards",
                    str(base_cards),
                    "--candidate-cards",
                    str(cand_cards),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc_game.returncode, 0, proc_game.stderr)
            self.assertIn("gameplay windows only", proc_game.stdout)
            self.assertIn("between lists: a submission not yet sent", proc_game.stdout)
            self.assertIn("-0.13710", proc_game.stdout)

            proc_menu = subprocess.run(
                [
                    sys.executable,
                    str(Path(__file__).with_name("tester_ingest.py")),
                    "gate",
                    "--baseline-csv",
                    str(base_csv),
                    "--candidate-csv",
                    str(cand_csv),
                    "--baseline-cards",
                    str(base_cards),
                    "--candidate-cards",
                    str(cand_cards),
                    "--include-menu-cards",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc_menu.returncode, 0, proc_menu.stderr)
            self.assertIn("all windows incl. menu", proc_menu.stdout)
            self.assertIn("Top Regressed Shaders / Zones", proc_menu.stdout)

    def test_card_times_synthetic_fallback_and_explicit_menu_only_fixture(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tiny = root / "tiny.tsv"
            tiny.write_text(
                "1.2000\t1.2000\t1\t[mesh aaaa, pixel bbbb]\n"
                "0.3000\t0.3000\t1\tbetween lists\n",
                encoding="utf-8",
            )
            parsed_tiny = tester_ingest.parse_card_times_tsv(tiny, gameplay_only=True)
            self.assertAlmostEqual(parsed_tiny["[mesh aaaa, pixel bbbb]"], 1.2, places=4)

            menu_only = root / "menu_only.tsv"
            menu_only.write_text(
                "# report 1, 20 frames\n"
                "16.5000\t16.5000\t1\tbetween lists: a submission not yet sent\n"
                "0.1500\t0.1500\t1\t[mesh 1111, pixel 2222]\n",
                encoding="utf-8",
            )
            self.assertEqual(tester_ingest.parse_card_times_tsv(menu_only, gameplay_only=True), {})
            parsed_with_menu = tester_ingest.parse_card_times_tsv(menu_only, gameplay_only=False)
            self.assertAlmostEqual(
                parsed_with_menu["between lists: a submission not yet sent"], 16.5, places=4
            )

    def test_ingest_about_txt_dlss_preset_advisor_alias_pool_and_cross_fork(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            zpath = root / "revive-report-20261229-132511.zip"
            log_text = "\n".join(
                [
                    "2026-12-29T13:25:11Z INFO vx_gpu: GPU 0: NVIDIA GeForce RTX 4060 Ti [10de:2803]",
                    "2026-12-29T13:25:11Z WARN victory: [advisor] NVIDIA shader heap is at default 512 MiB; this can cause 0x887A0005 Device Lost crashes",
                    "2026-12-29T13:25:11Z WARN victory: [advisor] fix once from an administrator PowerShell: revive-runtime.exe nv-profile --mb 2048",
                    "2026-12-29T13:25:11Z WARN settings: settings.ini line 3: unknown key `larp_legacy_flag`",
                    "2026-12-29T13:25:11Z INFO vx_gpu: poolheap: alias pool: 644 members, 3643 MB with memory of their own each (48% of the card's budget of 7500 MB): not shared",
                    '2026-12-29T13:25:11Z INFO vx_gpu::dlss: layer: dlss upscaling, mode="quality" preset="K" directory="C:\\Users\\<user>\\Downloads\\LarpMoreBetter-0.8.1\\dlss"',
                    "2026-12-29T13:25:11Z INFO vx_gpu::pipeline::make: pipelines (REVIVE_HOLD_ALL_PIPELINES): (Ported from skuza-oss/vodka)",
                    "2026-12-29T13:25:12Z INFO dstorage: using cache C:\\VictoryX\\game\\cache\\dstorage.bin",
                    "2026-12-29T13:25:12Z INFO vx_gpu: pipeline wait: pso=f18a14fc5d5e5cb343c35e429d63064b waited 42.5 ms",
                    "2026-12-29T13:25:12Z INFO vx_gpu: vram 2908/11316 MB wddm moved_mask=0xFF moved_out=128.5 MiB",
                    "2026-12-29T13:25:12Z INFO vx_gpu: auto_exposure=true pre-exposure passed 0 not finite",
                    "2026-12-29T13:25:12Z WARN vx_gpu: stuck auto exposure detected (white-out) luminance clamped",
                    "2026-12-29T13:25:20Z INFO victory: 240 frames, 120.0 fps, p50 8.100 ms, p95 9.200 ms, p99 10.000 ms, max 14.000 ms, 0 dropped",
                    "2026-12-29T13:25:25Z INFO victory: clean exit code 0",
                ]
            )
            with zipfile.ZipFile(zpath, "w") as zf:
                zf.writestr(
                    "about.txt",
                    "\n".join(
                        [
                            "* GPU 0: NVIDIA GeForce RTX 4060 Ti [10de:2803] driver 32.0.16.2147",
                            "  nv-profile shader heap: 512 MiB",
                            "REVIVE_DLSS_DIR=C:\\Users\\<user>\\Downloads\\LarpMoreBetter-0.8.1\\dlss",
                            "commandline=--console series-s",
                        ]
                    ),
                )
                zf.writestr(
                    "launcher.toml",
                    'console = "series-s"\ndlss_dir = "C:\\\\Users\\\\<user>\\\\Downloads\\\\LarpMoreBetter-0.8.1\\\\dlss"\n',
                )
                zf.writestr(
                    "game/settings.ini",
                    "[picture]\nupscaler = dlss\nupscaler_mode = quality\n\n[untested]\nglobal_illumination_quality = medium\nlarp_legacy_flag = true\n",
                )
                zf.writestr("logs/run-20261229-132511.log", log_text)

            rec = tester_ingest.ingest_zip(zpath)
            self.assertEqual(rec.vendor, "NVIDIA")
            self.assertEqual(rec.driver_version, "32.0.16.2147")
            self.assertEqual(rec.console_mode, "series-s")
            self.assertEqual(rec.dlss_preset, "K")
            self.assertEqual(rec.preset, "series-s (gi=medium)")
            self.assertEqual(rec.upscaler, "dlss (quality, preset K)")
            # [advisor] mentioning 0x887A0005 must NOT pollute device_removed_codes or d3d12_error_count.
            self.assertEqual(rec.device_removed_codes, [])
            self.assertEqual(rec.d3d12_error_count, 0)
            self.assertEqual(len(rec.advisor_warnings), 1)
            self.assertIn("512 MiB", rec.advisor_warnings[0])

            # Alias pool, WDDM moved_out, 32-hex PSO hash, and exposure warnings.
            self.assertEqual(rec.alias_pool_members, 644)
            self.assertEqual(rec.alias_pool_own_mb, 3643)
            self.assertEqual(rec.alias_pool_budget_pct, 48)
            self.assertFalse(rec.alias_pool_shared)
            self.assertEqual(rec.wddm_moved_out_mb, 128.5)
            self.assertIn("0xf18a14fc5d5e5cb343c35e429d63064b", rec.pso_wait_hashes)
            self.assertEqual(len(rec.exposure_warnings), 1)
            self.assertIn("white-out", rec.exposure_warnings[0].lower())

            # Cross-fork path warnings must catch LarpMoreBetter-0.8.1 + foreign keys + shared cache, NOT vodka prose.
            joined_cf = "\n".join(rec.cross_fork_warnings)
            self.assertIn("LarpMoreBetter-0.8.1", joined_cf)
            self.assertIn("REVIVE_DLSS_DIR", joined_cf)
            self.assertIn("launcher.toml:dlss_dir", joined_cf)
            self.assertNotIn("vodka", joined_cf.lower())
            self.assertIn("larp_legacy_flag", joined_cf)
            self.assertIn("VictoryX\\game\\cache", joined_cf)

            md = tester_ingest.render_ingest_markdown([rec])
            self.assertIn("| 32.0.16.2147 |", md)
            self.assertIn("| series-s (gi=medium) |", md)
            self.assertIn("| dlss (quality, preset K) |", md)
            self.assertIn("alias 3643 MB not shared", md)
            self.assertIn("[moved_out 128.5 MiB]", md)
            self.assertIn("| ok |", md)
            self.assertIn("### NVIDIA Diagnostics", md)

            csv_out = root / "out.csv"
            json_out = root / "out.json"
            tester_ingest.write_ingest_csv(csv_out, [rec])
            tester_ingest.write_ingest_json(json_out, [rec])
            import csv

            with csv_out.open(encoding="utf-8", newline="") as f:
                rows = list(csv.DictReader(f))
            self.assertEqual(rows[0]["console_mode"], "series-s")
            self.assertEqual(rows[0]["dlss_preset"], "K")
            self.assertEqual(rows[0]["wddm_moved_out_mb"], "128.5")
            payload = json.loads(json_out.read_text(encoding="utf-8"))
            self.assertEqual(payload["vendors"]["NVIDIA"]["reports"][0]["alias_pool_members"], 644)

    def test_ingest_dred_stalled_mid_list_and_shared_alias_pool(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            zpath = root / "revive-report-20261229-135410.zip"
            log_text = "\n".join(
                [
                    "2026-12-29T13:54:10Z INFO vx_gpu: GPU 0: NVIDIA GeForce RTX 4070 [10de:2786]",
                    "2026-12-29T13:54:10Z INFO vx_gpu: poolheap: alias pool: 644 members, 3643 MB with memory of their own each (48% of the card's budget of 7500 MB): shared in 512 MB of 644 heap",
                    "2026-12-29T13:54:11Z INFO vx_gpu: wddm_moved_out_bytes=536870912",
                    "2026-12-29T13:54:12Z ERROR vx_gpu: held by the relay at the removal: 2 flights, oldest first",
                    '2026-12-29T13:54:12Z ERROR vx_gpu: held by the relay at the removal, submission 3170 (graphics queue, fence 3174), list 0 (1 of 2 as they run): 500 commands noted, pipelines {"[mesh aaaabbbbccccdddd, pixel 1111222233334444]"}',
                    "2026-12-29T13:54:12Z ERROR vx_gpu:   command 0 (op 1): draw",
                    '2026-12-29T13:54:12Z ERROR vx_gpu: held by the relay at the removal, submission 3170 (graphics queue, fence 3174), list 1 (2 of 2 as they run): 569 commands noted, pipelines {"[mesh 45f081396c2c59ba, pixel 59b1ba494f18c894]", "[compute eeeeffff00001111]"}',
                    '2026-12-29T13:54:12Z ERROR vx_gpu: breadcrumbs (done/count, list) ["500/500 Some(0)", "6/569 Some(1)", "0/100 None"]; a list stopped at command 6 of 569 (op 5); command 6 (op 5): indirect [mesh adc5c689b0552cc2, pixel 64ea0f3428db6a24]; device removed: 0x887A0005',
                ]
            )
            with zipfile.ZipFile(zpath, "w") as zf:
                zf.writestr("logs/run-20261229-135410.log", log_text)

            rec = tester_ingest.ingest_zip(zpath)
            self.assertTrue(rec.alias_pool_shared)
            self.assertEqual(rec.alias_pool_shared_mb, 512)
            self.assertEqual(rec.wddm_moved_out_mb, 512.0)
            self.assertEqual(rec.device_removed_codes, ["0x887A0005"])
            self.assertEqual(len(rec.dred_stalled_breadcrumbs), 1)
            stalled = rec.dred_stalled_breadcrumbs[0]
            self.assertIn("6/569 Some(1)", stalled)
            self.assertIn("submission 3170 (graphics queue, fence 3174), list 1", stalled)
            self.assertIn("[mesh 45f081396c2c59ba, pixel 59b1ba494f18c894]", stalled)
            self.assertIn("indirect [mesh adc5c689b0552cc2, pixel 64ea0f3428db6a24]", stalled)

            md = tester_ingest.render_ingest_markdown([rec])
            self.assertIn("alias 512 MB shared", md)
            self.assertIn("DRED stalled mid-list breadcrumb(s)", md)
            self.assertIn("6/569 Some(1)", md)

    def test_ingest_revive_and_legacy_victoryx_envs_and_isolated_revive_paths(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            # 1. Clean isolated %LOCALAPPDATA%\ReVIve\{cache,data} with REVIVE_* switches emits zero cross-fork warnings.
            clean_zip = root / "revive-isolated-clean.zip"
            clean_log = "\n".join(
                [
                    '> revive-runtime.exe run "D:\\Games\\Title\\game.exe" --execute --console series-x',
                    "REVIVE_CACHE_DIR=C:\\Users\\<user>\\AppData\\Local\\ReVIve\\cache",
                    "REVIVE_DATA_DIR=C:\\Users\\<user>\\AppData\\Local\\ReVIve\\data",
                    "REVIVE_BENCH_CSV=C:\\Users\\<user>\\AppData\\Local\\ReVIve\\logs\\bench.csv",
                    "2026-12-30T10:00:00Z INFO vx_gpu::host: host device: selected high-performance adapter adapter=AMD Radeon RX 9070 XT vendor=0x1002 vram_mb=16384",
                    "2026-12-30T10:00:00Z INFO vx_gpu::host: Adrenalin 25.3.1",
                    "2026-12-30T10:00:01Z INFO dstorage: using cache C:\\Users\\<user>\\AppData\\Local\\ReVIve\\cache\\dstorage.bin",
                    "2026-12-30T10:00:10Z INFO vx_gpu::bench_frames: BENCH_FRAMES spot=spawn frames=300 avg_fps=96.00 low1_fps=78.00 low01_fps=65.00 p50_ms=10.400 p95_ms=12.100 p99_ms=12.820 max_ms=15.500 hitches=0 worst_hitch_ms=0.000 n50=0 n100=0",
                    "exit code: Some(0)",
                ]
            )
            _write_zip(
                clean_zip,
                {
                    "about.txt": "\n".join(
                        [
                            "* GPU 0: AMD Radeon RX 9070 XT [1002:7550] driver 25.3.1",
                            "REVIVE_CACHE_DIR=C:\\Users\\<user>\\AppData\\Local\\ReVIve\\cache",
                            "REVIVE_DATA_DIR=C:\\Users\\<user>\\AppData\\Local\\ReVIve\\data",
                            "REVIVE_RESOLUTION=2560x1440",
                            "REVIVE_UPSCALER=fsr",
                            "REVIVE_UPSCALER_SCALE=quality",
                        ]
                    ),
                    "launcher.toml": 'console = "series-x"\n',
                    "logs/run-20261230-100000.log": clean_log,
                },
            )
            clean_rec = tester_ingest.ingest_zip(clean_zip)
            self.assertEqual(clean_rec.vendor, "AMD")
            self.assertEqual(clean_rec.resolution, "2560x1440")
            self.assertEqual(clean_rec.upscaler, "fsr (quality)")
            self.assertEqual(clean_rec.cross_fork_warnings, [])

            # 2. Legacy VICTORYX_* switches and shared %LOCALAPPDATA%\VictoryX\game\{cache,data} are extracted and flagged.
            legacy_zip = root / "legacy-victoryx-shared.zip"
            legacy_log = "\n".join(
                [
                    "VICTORYX_CACHE_DIR=C:\\Users\\<user>\\AppData\\Local\\VictoryX\\game\\cache",
                    "VICTORYX_DATA_DIR=C:\\Users\\<user>\\AppData\\Local\\VictoryX\\game\\data",
                    "VICTORYX_BENCH_CSV=C:\\Users\\<user>\\AppData\\Local\\VictoryX\\logs\\bench.csv",
                    "VICTORYX_DLSS_PATH=C:\\Users\\<user>\\Downloads\\LarpMoreBetter-0.8.1\\dlss",
                    "2026-12-30T11:00:00Z INFO vx_gpu::host: host device: selected high-performance adapter adapter=\"NVIDIA GeForce RTX 4080\" vendor=0x10de vram_mb=16384",
                    "2026-12-30T11:00:10Z INFO vx_gpu::bench_frames: BENCH_FRAMES spot=spawn frames=300 avg_fps=110.00 low1_fps=88.00 low01_fps=75.00 p50_ms=9.100 p95_ms=10.800 p99_ms=11.360 max_ms=14.000 hitches=0 worst_hitch_ms=0.000 n50=0 n100=0",
                    "exit code: Some(0)",
                ]
            )
            _write_zip(
                legacy_zip,
                {
                    "about.txt": "\n".join(
                        [
                            "* GPU 0: NVIDIA GeForce RTX 4080 [10de:2704] driver 32.0.15.7216",
                            "VICTORYX_RESOLUTION=3840x2160",
                            "VICTORYX_UPSCALER=dlss",
                            "VICTORYX_UPSCALER_SCALE=balanced",
                            "VICTORYX_DLSS_PRESET=M",
                            "VICTORYX_DATA_DIR=C:\\Users\\<user>\\AppData\\Local\\VictoryX\\game\\data",
                        ]
                    ),
                    "logs/run-20261230-110000.log": legacy_log,
                },
            )
            legacy_rec = tester_ingest.ingest_zip(legacy_zip)
            self.assertEqual(legacy_rec.vendor, "NVIDIA")
            self.assertEqual(legacy_rec.resolution, "3840x2160")
            self.assertEqual(legacy_rec.dlss_preset, "M")
            self.assertEqual(legacy_rec.upscaler, "dlss (balanced, preset M)")
            joined_legacy_cf = "\n".join(legacy_rec.cross_fork_warnings)
            self.assertIn("VICTORYX_DLSS_PATH", joined_legacy_cf)
            self.assertIn("VictoryX\\game\\cache", joined_legacy_cf)
            self.assertIn("VictoryX\\game\\data", joined_legacy_cf)

            # 3. Overridden report pointing to shared VictoryX\game\data without LarpMoreBetter is still flagged.
            shared_only_zip = root / "overridden-shared-data.zip"
            _write_zip(
                shared_only_zip,
                {
                    "about.txt": "REVIVE_DATA_DIR=C:\\Users\\<user>\\AppData\\Local\\VictoryX\\game\\data\n",
                    "logs/run-20261230-120000.log": clean_log.replace("ReVIve\\data", "VictoryX\\game\\data"),
                },
            )
            shared_only_rec = tester_ingest.ingest_zip(shared_only_zip)
            self.assertTrue(
                any("VictoryX\\game\\data" in w for w in shared_only_rec.cross_fork_warnings),
                shared_only_rec.cross_fork_warnings,
            )


if __name__ == "__main__":
    unittest.main()
