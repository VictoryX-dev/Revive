<div align="center">

# Benchmarking & Measurement Guide

![Build](https://img.shields.io/badge/Benchmarks-Release%20Build%20Only-FF1A27?style=for-the-badge)
![Methodology](https://img.shields.io/badge/Validation-Fixed%20Scenes%20%2B%20Repeated%20Runs-22A06B?style=for-the-badge)

</div>

ReVIve holds performance claims to a strict bar: **every number states its evidence class, hardware, profile and workload**, and **synthetic tests are never mixed with gameplay results**.

---

## 1. Use a release build

| Build | How | For definitive numbers? |
| :--- | :--- | :---: |
| **Release package** | `scripts\package.ps1` (`cargo build --release -p victory`, no features) | **Yes** |
| **Release build** | `cargo build --release -p victory` in `runtime/` | Yes, if `build-info` says `profile=release`, `features=none` |
| **Diagnostics build** | `--profile diag --features diagnostics` | No: debug-level logs and debugging switches, not what players run |
| **Profiling build** | `--profile tracy --features tracy` | No: for Tracy captures only |

Check the build with `revive-runtime.exe build-info` (`version`, `commit`, `profile`, `features`, `rustc`).

Run through the launcher, or set what it sets ([RUNTIME_SWITCHES.md](RUNTIME_SWITCHES.md)); in particular `VICTORYX_WARM_FROM_BLOBS=1`, so no pipeline is compiled during a measurement. Measure only after the first-start compile has finished.

### Required context for any report

1. **Hardware:** CPU, GPU and video memory, RAM, Windows version, graphics driver version.
2. **Build:** commit and `build-info` output.
3. **Settings:** console profile (Series X or S), output resolution, upscaler and quality, ray tracing on or off, frame generation on or off, frame cap.
4. **Workload:** the harness config or scene list, and the number of runs.
5. **Variables:** every `VICTORYX_*` set beyond the launcher's defaults.

---

## 2. The benchmark harness (`VICTORYX_BENCH`)

The harness is described in full in [runtime/docs/benchmark-harness.md](../runtime/docs/benchmark-harness.md). With `VICTORYX_BENCH=<path.toml>` (or `builtin:smoke`, `builtin:cruise`) the runtime:

1. waits for the player to be in the world (pressing through the menus; time while pipelines are still being made is not counted), then lets the camera settle;
2. locks time of day and weather;
3. for each `[[spot]]`: teleports there, measures `<spot>_idle`, then glides along the spot's heading and measures `<spot>_cruise`;
4. saves the pipeline cache and exits with code 0.

Each measured spot logs one line to stderr:

```text
BENCH_FRAMES spot=<name> frames=<n> avg_fps=<x> low1_fps=<x> low01_fps=<x> p50_ms=<x> p95_ms=<x> p99_ms=<x> max_ms=<x>
```

`frames` counts the title's own frames (with frame generation, generated frames are not counted). `avg_fps` is 1000 / mean frame time; `low1_fps` and `low01_fps` are 1000 / mean of the slowest 1% and 0.1%; percentiles are nearest-rank.

- **Bookmarks:** `VICTORYX_BENCH_COORDS=1` logs the player's position every 5 s and appends a `[[spot]]` to `%LOCALAPPDATA%\VictoryX\bench_bookmarks.toml` on **Ctrl+F11**.
- **Ray tracing on and off:** `VICTORYX_RT=0` turns host ray tracing off for comparison.
- **No cap:** the launcher sets `VICTORYX_FRAME_RATE=60` by default; add `VICTORYX_FRAME_RATE=1000` as a test switch for uncapped numbers.
- With both harness variables unset, nothing of the harness runs and the title is not patched for it.

---

## 3. The reference result

🟢 **Confirmed in gameplay**, build `2026.12.08-r6` (mean of two runs): Ryzen 7 7800X3D, RX 9070 XT 16 GB, 32 GB RAM, Windows 11, Series X profile, 3840×2160 output, FSR 4 Quality, ray tracing on, no frame generation, uncapped. Seven fixed scenes (standing, shooting, driving, flying), started through the launcher: **38.4 FPS average** (`2026.12.07-r5`: 36.1; `2026.12.06-r4`: 35.2). On post-r8 builds with FSR frame generation 2× and the dedicated swap-chain present queue (`VICTORYX_PRESENT_QUEUE`), 1% lows across the seven scenes improved from ~20 FPS to 28–43 FPS. The full tables are in [README.md](../README.md#performance).

The pre-r4 legacy core ran the same scenes at 7–19 FPS with ray tracing and 13–22 FPS without.

---

## 4. Comparing builds

1. Same machine, same settings, same harness config, same cache state (first-start compile done for both builds).
2. At least two full runs per build; report the mean and say how far the runs differ.
3. Report averages and 1% lows per scene; standing and traversal scenes behave very differently ([KNOWN_ISSUES.md](KNOWN_ISSUES.md) §2), so never merge them into one number without the per-scene table.
4. Label anything else, such as a micro-benchmark or a `#[ignore = "benchmark"]` test, as **Synthetic fixtures**.

---

## 5. In-game observation

- **F9 performance HUD** (`VICTORYX_PERF_OVERLAY=1` from the start, `VICTORYX_PERF_OVERLAY=benchmark` for the benchmark preset; Shift+F9 goes through the presets): frame rate and time over the last second, 1% and 0.1% lows and min/avg/max of the last minute, a frame-time graph with the target line, card load, CPU load, memory (per pool in the detailed preset), upscaler, frame generation, resolution and pipelines made. Presets, position, size and look: `runtime/docs/environment-variables.md`, Performance HUD. Useful for spotting problems; use the harness for numbers.
- **Tracy:** a `tracy` build is a Tracy client on 127.0.0.1 (port 8086, `TRACY_PORT`); `VICTORYX_TRACY_FINE=1` adds zones on very hot paths. See `runtime/crates/vx-tracy/src/lib.rs`.
