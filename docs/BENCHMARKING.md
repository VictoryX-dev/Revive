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

Use the launcher or match its [runtime settings](RUNTIME_SWITCHES.md). For a
warm comparison, run **Prepare now** first. Offline preparation forces
`REVIVE_WARM_FROM_BLOBS=1`. Normal play can skip unused pipelines that are
already on disk. Keep the same cache, driver and launch options across repeats
and report any pipeline stalls in the measured sections. New areas may still
need pipelines that were absent from the recording.

### Required context for any report

1. **Hardware:** CPU, GPU and video memory, RAM, Windows version, graphics driver version.
2. **Build:** commit and `build-info` output.
3. **Settings:** console profile (Series X or S), output resolution, upscaler and quality, ray tracing on or off, frame generation on or off, frame cap.
4. **Workload:** the harness config or scene list, and the number of runs.
5. **Variables:** every `REVIVE_*` set beyond the launcher's defaults.

---

## 2. The benchmark harness (`REVIVE_BENCH`)

The harness is described in full in [runtime/docs/benchmark-harness.md](../runtime/docs/benchmark-harness.md). With `REVIVE_BENCH=<path.toml>` (or `builtin:smoke`, `builtin:cruise`, `builtin:spikes`) the runtime:

1. waits for the player to be in the world (pressing through the menus; time while pipelines are still being made is not counted), then lets the camera settle;
2. locks time of day and weather;
3. for each `[[spot]]`: teleports there, measures `<spot>_idle`, then glides along the spot's heading and measures `<spot>_cruise`;
4. saves the pipeline cache and exits with code 0.

Each measured spot logs one line to stderr:

```text
BENCH_FRAMES spot=<name> frames=<n> avg_fps=<x> low1_fps=<x> low01_fps=<x> p50_ms=<x> p95_ms=<x> p99_ms=<x> max_ms=<x>
```

`frames` counts the title's own frames (with frame generation, generated frames are not counted). `avg_fps` is 1000 / mean frame time; `low1_fps` and `low01_fps` are 1000 / mean of the slowest 1% and 0.1%; percentiles are nearest-rank.

- **Bookmarks:** `REVIVE_BENCH_COORDS=1` logs the player's position every 5 s and appends a `[[spot]]` to `%LOCALAPPDATA%\VictoryX\bench_bookmarks.toml` on **Ctrl+F11** (`vx-hle/src/bench.rs` keeps this shared bookmark path so spot lists work interchangeably across forks, while ReVIve's runtime data and cache stay isolated in `%LOCALAPPDATA%\ReVIve\{data,cache}`).
- **Ray tracing on and off:** `REVIVE_RT=0` turns host ray tracing off for comparison.
- **No cap:** the launcher sets `REVIVE_FRAME_RATE=60` by default; add `REVIVE_FRAME_RATE=1000` as a test switch for uncapped numbers.
- With both harness variables unset, nothing of the harness runs and the title is not patched for it.

### Recognizing incomplete recordings

For a continuous test using controller input, see the
[58-second walking route](../runtime/tools/frame-report/README.md#check-a-controller-walk).

When using `REVIVE_BENCH_CSV`, give each run a fresh destination. Check
for a successful exit, `BENCH_COMPLETE:` and `BENCH_RECORD_WRITTEN` with
`overflowed=0`. Match the recorded frame count to the number of CSV data rows
before comparing runs.

On a fatal GPU error the recorder tries to save up to the last 300 captured
frames beside the requested CSV. For example, `walk.csv` can produce
`walk.1234.partial.csv`, where 1234 is the process ID. The log marks a saved
tail with `BENCH_RECORD_PARTIAL`. Use it for crash diagnosis only. An
unavailable recorder lock, an existing file or a write failure can prevent
capture. The failure path skips the wait sampler and leaves earlier results
alone.

---

## 3. The reference result

🟢 **Confirmed in gameplay**, build `2026.12.08-r6` (mean of two runs): Ryzen 7 7800X3D, RX 9070 XT 16 GB, 32 GB RAM, Windows 11, Series X profile, 3840×2160 output, FSR 4 Quality, ray tracing on, no frame generation, uncapped. Seven fixed scenes (standing, shooting, driving, flying), started through the launcher: **38.4 FPS average** (`2026.12.07-r5`: 36.1; `2026.12.06-r4`: 35.2). On post-r8 builds with FSR frame generation 2× and the dedicated swap-chain present queue (`REVIVE_PRESENT_QUEUE`), 1% lows across the seven scenes improved from ~20 FPS to 28–43 FPS, and native **AMD FSR Ray Regeneration 1.2.1** (`REVIVE_FSR_RR=1`) has been verified live in gameplay on the RX 9070 XT at 2560×1440 FSR Quality (60 FPS). The full tables are in [README.md](../README.md#performance).

The pre-r4 legacy core ran the same scenes at 7–19 FPS with ray tracing and 13–22 FPS without.

---

## 4. Comparing builds

1. Same machine, same settings, same harness config, same cache state (first-start compile done for both builds).
2. At least two full runs per build; report the mean and say how far the runs differ.
3. Report averages and 1% lows per scene; standing and traversal scenes behave very differently ([KNOWN_ISSUES.md](KNOWN_ISSUES.md) §2), so never merge them into one number without the per-scene table.
4. Label anything else, such as a micro-benchmark or a `#[ignore = "benchmark"]` test, as **Synthetic fixtures**.

### Compare two run logs offline

From the repository root, with Python 3.9 or newer:

    python runtime/tools/frame-report/compare.py run-before.log run-after.log

The tool prints a Markdown table. Use one log per matched scene. It includes **all**
complete reporting windows, including startup if present. For a specific time range
use [frame_report.py](../runtime/tools/frame-report/README.md). Neither tool measures
generated frames or replaces the harness's per-scene lows.

The card's busy share ("the card about N% busy") is only in the frame line while the
card's clock runs. With `REVIVE_CARD_CLOCK=auto` (the default) that is while the HUD
shows, with `REVIVE_CARD_TIMES` or `REVIVE_BENCH_CSV`, or in a diagnostics build;
otherwise the line says the busy share is unknown. Set `REVIVE_CARD_CLOCK=1` on
both builds for logs you mean to compare by the busy share.

**Synthetic fixture.** All values below are invented. Each event occupies one line.
The first four illustrate optional settings and recording. Only the last four
contribute to the table.

```log
2026-01-01T00:00:01.000000Z  INFO vx_gpu::cardmem: card memory: budget 8192 MB (--card-budget); the lower of it and the system's holds
2026-01-01T00:00:02.000000Z  INFO vx_gpu::mips: kept mip levels: no more than this kept (REVIVE_KEPT_MIPS_MB) mb=256
2026-01-01T00:00:03.000000Z  INFO vx_gpu::heapfeed: the fed graphics heap: REVIVE_FEED_DIRECT=0; fed through staged copies
2026-01-01T00:00:05.000000Z  INFO vx_gpu::framerec: BENCH_RECORD_START: recording every frame (REVIVE_BENCH_CSV) first_segment="wait"
2026-01-01T00:00:10.000000Z  INFO vx_gpu::host: times between presents over 200 frames: shortest 19.0 ms, median 24.5, 95th percentile 32.0, 99th 36.0, longest 41.0; change from one to the next: median 1.5 ms, 95th percentile 4.5, largest 14.0
2026-01-01T00:00:10.000010Z  INFO vx_gpu::host: 40.0 fps, 25.0 ms/frame (5.0 ms preparing: copies 0.4 ms 2.0 MB; 6.0 ms on the GPU; 0.2 ms copying back 1.0 MB), 8200 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; the card about 75% busy
2026-01-01T00:00:10.000020Z  INFO vx_gpu::host:   card memory, the system's count: the card's own in use 6144 MB of a budget of 10240 MB, the PC's shared with the card in use 256 MB of 16384 MB
2026-01-01T00:00:10.000030Z  INFO vx_gpu::cardzones: the card's time by what ran (REVIVE_CARD_TIMES), per frame over 200 frames: graphics queue 18.25 ms in 1 kinds, compute queue 0.00 ms in 0 kinds, 0.0 marks not taken (list full); the heaviest as ms a frame (stretches a frame, the longest stretch in ms): draws: vertex 0000000000000001 + pixel 0000000000000002 18.250 (8200.0, 0.030); the draws of all pipelines by their last stage's program (the pixel program where there is one), the heaviest thirty of 1 as ms a frame: pixel 0000000000000002 18.250
```

- `cardmem` requests an 8192 MiB limit, `mips` caps kept mip textures at 256 MiB,
  `heapfeed` reports staged copies and `framerec` starts per-frame CSV recording.
  None of these is a measurement of memory use.
- `host` shows 32 ms for the 95th percentile of present intervals. **d95** is the
  *second* 95th percentile, 4.5 ms here, for the absolute change between consecutive
  intervals. The table takes the median of window d95s, not a pooled percentile.
- FPS comes from frame-weighted ms/frame. This window counts toward both overall
  and heavy FPS (8200 ≥ 8000 draws/frame). The threshold applies to the printed
  window average. Draw count alone does not tell you whether the camera moved.
- CPU preparation is 5 ms/frame. The 6 ms labelled `on the GPU` measures a host wait.
  GPU time here is the graphics queue's 18.25 ms/frame from `cardzones`, available
  with `REVIVE_CARD_TIMES=1` when the frame counts match. Do not add these timings.
- Peak local memory uses the largest reported local usage (6144 MiB here), excluding
  shared memory. Peaks between reports can be missed. Partial coverage and the heavy
  subset show (matching windows/total windows). No samples means `n/a`.

---

## 5. In-game observation

- **F9 performance HUD** (`REVIVE_PERF_OVERLAY=1` from the start, `REVIVE_PERF_OVERLAY=benchmark` for the benchmark preset; Shift+F9 goes through the presets): frame rate and time over the last second, 1% and 0.1% lows and min/avg/max of the last minute, a frame-time graph with the target line, card load, CPU load, memory (per pool in the detailed preset), upscaler, frame generation, resolution and pipelines made. Presets, position, size and look: `runtime/docs/environment-variables.md`, Performance HUD. Useful for spotting problems; use the harness for numbers.
- **Tracy:** a `tracy` build is a Tracy client on 127.0.0.1 (port 8086, `TRACY_PORT`); `REVIVE_TRACY_FINE=1` adds zones on very hot paths. See `runtime/crates/vx-tracy/src/lib.rs`.
