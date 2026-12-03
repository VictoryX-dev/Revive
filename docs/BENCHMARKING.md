<div align="center">

# Benchmarking & Measurement Guide

![Build](https://img.shields.io/badge/Benchmarks-Release%20Package%20Only-6552FE?style=for-the-badge)
![Methodology](https://img.shields.io/badge/Validation-A%2FB%20%2B%20Matched%20Routes-22A06B?style=for-the-badge)

</div>

VictoryX holds performance claims to a strict bar: **every number must state its evidence class, hardware, profile and workload**, and **never mix synthetic micro-benchmarks with gameplay results**.

---

## 1. Use the release package for definitive numbers

| Build type | How it is built | Use for definitive benchmarks? |
| :--- | :--- | :---: |
| **Release package** | `scripts\package.ps1` (`--release`, thin LTO, 1 codegen unit, no `diagnostics` feature) | **Yes** |
| **Development build** | `scripts\dev-build.ps1` (`fast` profile: 64 codegen units, incremental) | **No** (rapid iteration only; ~2–3% slower on CPU benchmarks, uncalibrated in gameplay) |
| **Diagnostics build** | `scripts\dev-build.ps1 -Diag` (`diag` profile + `--features diagnostics`) | **A/B & profiling only** (adds tracing/counters and `VICTORY_AB` overhead) |

Always verify the build header printed at startup (`victory build ...`) or via `victory.exe build-info` (`version`, `commit`, `profile=release`, `features=none`).

### Required context for any benchmark report

Include all of the following when reporting gameplay measurements in an issue or pull request:

1. **Hardware:** CPU, GPU + VRAM, system RAM, Windows version and GPU driver version.
2. **Build:** exact commit hash and `victory build-info` output.
3. **Profile & display settings:** console profile (`series-s` or `series-x`), upscaler preset (e.g., FSR Quality), output resolution, VSync/VRR state, and whether Frame Generation, Ray Tracing and Ray Regeneration are disabled.
4. **Workload type:** steady scene vs traversal route (never compare a static camera window against a high-speed traversal window).
5. **Switches:** exact `VICTORY_*` overrides beyond launcher defaults.

---

## 2. Reading frame-cadence lines (`VICTORY_FRAME_METRICS=1`)

Enable `VICTORY_FRAME_METRICS=1` (works in release builds) to measure **native application `Present` intervals**, independent of host presentation pacing or Frame Generation.

Every **1,200 presents**, the runtime emits two log lines (`runtime/crates/victory-gpu/src/frame_metrics.rs`):

### Line 1: `application present cadence (VICTORY_FRAME_METRICS)`

| Field | Meaning |
| :--- | :--- |
| `first_present` / `last_present` | Present sequence range covered by this 1,200-frame window |
| `mean_us` | Mean inter-present interval in microseconds |
| `p50_us`, `p95_us`, `p99_us`, `p99_9_us`, `max_us` | Nearest-rank percentiles and worst single frame in microseconds |
| `app_present_fps` | `1_000_000 / mean_us` (native application FPS, excluding Frame Generation) |
| `low_1pct_fps` / `low_0_1pct_fps` | FPS corresponding to the mean of the slowest 1% (12 frames) and 0.1% (2 frames) |
| `misses` | Frames exceeding 16.667 ms (60 FPS budget) |
| `misses_45_fps` | Frames exceeding 22.222 ms (45 FPS budget) |
| `over_two_budgets` | Frames exceeding 33.334 ms (missed 30 FPS budget) |

### Line 2: Tail-frame attribution (`frames over 1.8 times their window's median`)

Immediately after the cadence line, VictoryX contrasts average subsystem costs on **heavy frames (> 1.8× window median)** against normal frames (e.g., texture sweep time, deferred release bursts, index-picked texture/view passes). Use this line to identify *what* caused P99 / P99.9 spikes rather than guessing.

### Per-frame CSV export (`VICTORY_FRAME_SAMPLES`)

Set `VICTORY_FRAME_SAMPLES=<new-csv-path>` to record every individual native `Present` interval to a CSV file (plus a `.status.json` summary at shutdown) for offline percentile or time-series plotting.

---

## 3. Reading memory lines (`memory breakdown` and `memory split`)

Every `VICTORY_MEM_LINE_S` seconds (default `10`; set `0` to disable), release and diagnostics builds emit two complementary lines:

### `memory breakdown` (`membreak.rs`)
Breaks down tracked runtime allocations:
- **Title memory (`xmem`):** CPU-only, GPU-visible cached, GPU-visible write-combined and physical-page section views (shared commit, not private bytes).
- **Shadow copies & windows:** host copies of title buffers, 4 MiB address windows, CPU staging sides of card buffers, pre-write `before` twins and the snapshot pool.
- **Upload staging & command allocators:** texture staging, staging pool blocks, live/idle host command lists and command allocators.
- **Shader/pipeline store & DXGI shared/local usage:** adapter VRAM usage vs DXGI budget, shared system-memory usage vs `VICTORY_SHARED_LINE_PCT` (default `90%`).

### `memory split` (`memcensus.rs`)
Splits Windows **process private bytes** into:
1. **GPU/card memory charge:** On Windows with D3D12 discrete GPUs (verified on RX 9070 XT), VRAM allocations are charged 1:1 (or more) to the process's private commit even though they do not reside in physical RAM.
2. **Host PC-side private memory:** title memory committed up front, console-address backing, live-tracked system-memory D3D12 heaps (upload, custom write-back committed, placed/tiled custom heaps, read-back), process heap, thread stacks and unattributed remainder.
3. **Shared commit (mapped views & images):** reported separately from private bytes.

> **Important:** Do not read raw Task Manager "Commit / Private bytes" (e.g. ~23 GB) as physical RAM usage — always check `memory split` to separate the ~10 GB GPU charge from host RAM-side usage.

> **Note on `VICTORY_MEM_CENSUS_S`:** Full address-space `QueryWorkingSetEx` walks default to **`0` (off)** because each walk stalls title memory calls for 450–600 ms. Do not enable `VICTORY_MEM_CENSUS_S` during frame-pacing benchmarks.

---

## 4. Reading submission and copy lines (`VICTORY_XFER`)

`VICTORY_XFER` defaults to `1` in release builds and logs `xfer per frame` every 5 seconds (`2` adds per-path breakdown and upload arena details; `0` disables). It reports:
- Megabytes copied and compared between title memory and host shadow buffers per frame.
- Submitting-lane stage timings (front, helper wait, steps, write-watch, card copies, late, heaps, tail).
- Stale pages refreshed and duplicated across overlapping windows.

---

## 5. Live in-session A/B testing (`VICTORY_AB`)

To eliminate scene-to-scene variance when evaluating a switch, **diagnostics builds** (`scripts\dev-build.ps1 -Diag`) support live alternating A/B testing via `runtime/crates/victory-gpu/src/ab.rs`:

```powershell
$env:VICTORY_AB = "20,VICTORY_PREP_PIPELINE"
```

### How `VICTORY_AB` works
- Format: `VICTORY_AB=<seconds>,<SWITCH_0>[,<SWITCH_1>...]` (interval > 1 s; up to 8 switches).
- Every `<seconds>` at a `Present` boundary, the runtime advances to the next bitmask phase (`0..2^k - 1`) and cycles repeatedly.
- The **first 1 second** of each phase is discarded as warm-up.
- At the end of each phase, an `A/B phase ...` line logs: frame count, mean, median, P90, P95, P99, `% over 33.3 ms`, draws/frame, GPU memory in use, private bytes and per-phase subsystem deltas (sweep slices, deferred releases, indirect batch/stale counts, index-picked texture passes).
- **Startup check:** At the first `Present`, `ab.rs` logs whether every requested switch is in its live-readable `READ` list. If a switch prints `NOT read while running`, its phases will not differ — test it via separate matched release runs instead.

### Validating an A/B result
1. Run at least 3–4 full alternating rounds in a steady camera scene (and separately on a repeatable traversal route if relevant).
2. Confirm the effect is consistent across **every** alternating round, not just a single transient phase.
3. **Never ship a switch to default-on from diagnostics A/B alone:** confirm the win (and verify zero regressions in memory, P99.9 or rendering correctness) in a matched **release-package** run (`scripts\package.ps1`, `features=none`).

---

## 6. Synthetic micro-benchmarks and hardware regression timing

When isolating a single subsystem without a title, use the synthetic benchmarks built into `scripts\run-regression.ps1 -Benchmark` or targeted `cargo test --release` fixtures (such as `victory-formats` `bcpack_paths_bench`, `victory-gpu` `bench_indirect_draw_barriers`, `guarded_alias_stress_cost`, `host::prep_pipeline` probes and `watch::ask_costs`). Always label these results explicitly as **Synthetic fixtures**.
