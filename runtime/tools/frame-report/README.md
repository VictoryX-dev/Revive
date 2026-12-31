# Compare frame timing windows

Run with Python 3.9 or newer. Give the log, a start (inclusive), an end
(exclusive) and a new output stem. Use the same scene and settings for each run.

    python frame_report.py run.log 2026-01-01T09:00:00-03:00 2026-01-01T12:02:00Z sample
    python -m unittest

This example selects two minutes starting at noon UTC. Both boundaries and
the presentation summary timestamps must include `Z` or a numeric offset
such as `+05:30`. Fractions of a second may contain up to six digits. The
tool compares instants in UTC and writes UTC timestamps ending in `Z`.
It rejects missing offsets, invalid timestamps and empty or reversed intervals.

The CSV keeps individual reports, selected by the timestamp of the presentation
summary. The JSON gives FPS from frame-weighted milliseconds, the median of
window P95 values and the largest reported interval. A full-run P95 cannot be
reconstructed from window percentiles. Boundaries select whole reports.

Optional GPU columns need REVIVE_CARD_TIMES=1 and a matching frame count.
The logger lists only the heaviest zones. A missing zone stays unknown and
coverage counts reports containing each metric. Queue waits may overlap.

## Compare pipeline startup

    python -B startup.py first.log repeat.log
    python -B startup.py --json first.log repeat.log

Pass one or more run logs in comparison order. Each must contain one
timestamped graphics pipeline residency message and its input release summary.
The tool reads the logs without changing them. It prints numbered CSV rows
or a JSON array, omitting paths and log text. Missing optional metrics and
undefined percentages are blank in CSV and `null` in JSON. An invalid run
stops the comparison before any rows are printed.

`residency_to_input_s` includes the time before workers started.
`queue_done_to_input_s` starts once the runtime has finished adding recorded
jobs to the queue. Workers can already be processing them. `queue_ms` includes
`pretranslate_ms`. Avoid adding these times or the overlapping `*_thread_s`
totals. `bench_wait_s` measures only the benchmark's own wait for input.

`driver_creations` adds successful loads from cached blobs and creations
without blobs. `uncached_driver_pct` uses that total and excludes skipped
blobs. `shader_hit_pct` uses shader hits plus misses. Compare similar job
counts, settings and hardware. See the [December 15 replay](../../../docs/startup-replay.md)
for an example that runs without game files.

## Compare measured scenes

    python spots.py first.log second.log > spots.csv

Give one complete `builtin:smoke` or `builtin:cruise` benchmark per log. The CSV
numbers runs in argument order and includes only measured spots. It omits filenames,
coordinates, raw messages and shader IDs. It rejects missing spots, failed benchmark
steps and overflowed frame windows. Check the exit status before using the CSV.

`first_render` and `first_output` come from the first logged upscaler dispatch. A match
is evidence for 1:1 rendering at that dispatch. It does not establish that dynamic
resolution stayed fixed throughout the run. Missing dimensions stay blank.

`wait_ms` is the longest pipeline wait logged between the spot markers. `driver_ms`
and `translate_ms` are the corresponding pipeline creation costs, which can overlap
the caller's wait. Multiple threads may report the same pipeline. Adding their waits
would overstate the stall. Blanks mean no such wait was logged.

## Check a controller walk

Use the same copy of an on-foot save with open ground for each run. Keep the
live save separate by pointing `REVIVE_DATA_DIR` at a disposable copy. Set
`REVIVE_BENCH` to the absolute path of [walk.toml](walk.toml) and
`REVIVE_BENCH_CSV` to a new file such as `first.csv`. Save the matching
runtime log as `first.log`. Repeat with a fresh pair of filenames.

    python -B walk.py first.log second.log > walks.csv

The route locks noon and weather, then holds the left stick forward through
four turns and straight sections lasting 58 seconds in total. The report
omits setup and the first interval that crosses into the walk. It checks
frame continuity, timing, row counts, completion and recorder overflow.
Each section needs at least two position samples on foot, with more than
one metre between consecutive samples. A blocked player or missing evidence
invalidates the comparison. Sampling cannot rule out a stop between readings.
The output includes no player coordinates.

If the straight section runs into an obstacle, use [orbit.toml](orbit.toml)
for **all** runs of a separate comparison. It backs away for four seconds,
then holds the same movement and camera inputs through four timed sections.
Use the same save and check that the area behind the player is clear.

    python -B walk.py --orbit first.log second.log > orbits.csv

This mode checks the lead-in in both recordings and excludes it from the
score. Both routes require movement throughout the 58 measured seconds.
The log records hold names and durations but cannot verify stick values.

Use `startup.py` on the same logs to compare the time spent waiting for
input. The walk score alone cannot show work done before the first step.
Record the graphics settings separately. The route sets no console or
resolution options and cannot verify equivalent scenes across different saves.

## Check for a frame cap during movement

    python -B frame_limit.py --orbit cap60.log cap120.log

Use the same controller route and save with a matching CSV for each log.
Keep the runtime's stdout in the log or a matching `.out` file. Omit
`--orbit` for the straight walk. Use native FSR, Series X, ray tracing on
and frame generation off. The tool checks the live render and swap-chain
sizes and reports the cap applied to the title and the selected frame
interval separately. A device request for 16.667 ms may have been shortened
by the runtime. Check the selected interval and actual throughput together.

`fastest_60_ms` is the shortest span of 60 consecutive measured intervals.
`under_950ms_pct` is the share of overlapping spans shorter than 950 ms,
leaving 50 ms of margin below one second for jitter. These spans are not
independent samples. Compare averages and lows separately. The draw bands
show how frame time changes with scene load. GPU idle time is an estimate,
and CPU time waiting for the GPU can overlap other work. Keep GPU timing
probes separate and compare the same adapter, FSR version, queue mode,
tearing setting, pack and quality settings. The measurements describe
title frames, not monitor scanout.

Check `workers`, `title_async` and `queue` together. The game has twelve
context slots. Expanding beyond five recording workers turns off its own
async compute, even if the host queue policy is `SeparateCompute`. A null
field means its startup message is missing or unrecognized. Use the same
build for worker comparisons and record both sides of this tradeoff.

`motion` reports the sum of distances between consecutive sampled positions
in metres, the sampled duration, the mean speed and the fastest interval.
The positions exclude setup and the orbit lead-in. These straight-line
estimates miss movement between samples. Compare speeds to spot a sprint
or a detour on an otherwise valid walk. The score still includes all
measured frames.

`slowest_frame` keeps the counters from the longest measured interval
together. Use `title_frame` to locate the CSV record. Its `end_ms` is
relative to the start of the scored intervals. The first occurrence wins
ties. Counters can overlap, and each covers only the work it measures.
For example, zero recorded pipeline wait does not identify what stalled.

## Measure GPU work on the controller route

    python -B motion_gpu.py --orbit run.log trace.tsv

Use the matching `run.csv` and a fresh `REVIVE_CARD_TIMES_FILE` from a
separate run with `REVIVE_CARD_TIMES=1`. Omit `--orbit` for the straight
walk. The tool verifies the walk and checks report order, frame counts,
queue totals and row counts against the log. It selects only full reporting
windows between the start of the walk and completion and rejects reported
missed marks inside that interval. The first and last report numbers can
also be passed to `shader_profile.py`.

The per-frame means weight each window by its frame count. Queue totals
exclude gaps and can overlap. Ray Regeneration passes are already included
in those totals. `graphics_ms` breaks down the graphics queue by label.
Dispatches here run on that queue, separate from the compute queue.
`layer_calls_ms` shows CPU time in Present and frame-event waits when every
selected report has matching counters. These measurements can overlap with
GPU work and with each other. An omitted counter means the capture lacks
evidence. The runtime rounds individual wait reports to 0.01 ms. Use a
separate run without timestamps for FPS comparisons.

To compare the projected decal passes on the same route, run this once
per capture with the matching CSV and TSV.

    python -B motion_gpu.py --orbit run.log trace.tsv --compute 1f1fbd86759b3da2 --compute e4a9f58e3acfcf7b

Each `--compute` takes a lowercase 16-digit shader hash. The report lists
milliseconds and stretches per frame separately for each queue, plus
the number of selected windows containing that shader. Windows where
it did not run contribute zero. A shader missing from all selected
windows fails the comparison. Check that the run used the intended
replacement and compare stretch counts before crediting a speedup.

## Prioritize shaders from measured gameplay

Use a separate profiling run with `REVIVE_CARD_TIMES=1`, a fresh
`REVIVE_CARD_TIMES_FILE` and `REVIVE_SHADER_NAMES` unset. Select consecutive
reports fully inside gameplay. Match the TSV headers to the log in order,
including the first, potentially partial startup window when counting.
For example, if reports 10 through 19 cover the scene, run

    python -B shader_profile.py trace.tsv --first 10 --last 19 --output gameplay.tsv

The tool weights each program row by the number of frames in its report,
including frames in other selected reports where that program was absent.
It ignores queue gaps, copies and other work that can mention a shader.
Only the first and fourth TSV columns are used for ranking. A draw can
name two stages sharing one time, so avoid adding the stage totals.

Use `revive-runtime compile-shader-pack --card-times gameplay.tsv --top 512 --output candidate.bin`
with the same runtime and cache. Use an absolute output path outside the live
cache. Point `REVIVE_SHADER_PACK` at that file for the candidate run and check
the path and entry count in the `shader pack: in use` log line. Repeat the
route with timing probes off, recording pipeline warmup separately. A short
profile can favor one location over the rest of the game.

## Compare native Series X sessions

    python history.py december.log current.log > history.csv

For redirected standard output, pass `--split` to also read a matching
`.out` file next to each log. A combined launcher log needs no sidecar.
Use the same recording for both streams of each run.

The tool expects the recent English runtime messages for Series X, a 60 FPS
initial cap, ray tracing on and frame generation off. It rejects known frame
generation switches, mismatched GPUs, different FSR versions, missing first
dispatches and non-native render sizes. Check later settings changes manually.

Each report gets equal weight. The FPS column averages the reported rates
directly. The interval counters and percentiles can cover slightly different
frames because the rate uses completed one-second buckets. The median of
the reports' P95s describes a typical window. It cannot give the run's P95.

Each numbered run starts with an aggregate over reports of at least 3,000
draws per frame. Subsequent rows split the same reports by draw count. The
cutoff filters out straightforward menus. It can include transitions and
exclude lighter gameplay. Different scenes can cost very different amounts at
the same draw count. Use this report to find trends, then check scene timings
separately. The CSV omits paths and hardware names.

## Compare crash reports locally

Run `python triage.py path/to/reports` on a directory, one or more run logs, or
launcher report ZIPs. The tool groups run logs by exit code. For a host GPU failure
it also shows the device removal reason when the log contains one. It prints counts
without filenames, account names, settings or raw messages.

ZIPs are read in place. Only `run-*.log` members are counted, up to 512 MiB of
uncompressed run logs per archive. Extract any outer ZIP containing other ZIPs first.
Each copy counts separately, so overlapping reports can include the same run twice.
The aggregate `crashes.log` is excluded because it can cover multiple sessions.

## Check a frame-time budget

`compare.py` takes two whole logs. Add `--target-fps` to print a second table
after the usual one. Without the option the output does not change.

    python compare.py before.log after.log --target-fps 60

The budget is 1000 / FPS, so 60 FPS allows 16.67 ms per frame. The table includes

- the frame-weighted average ms/frame, which says whether the run sustains the
  target overall. It can be within budget while many frames are late.
- the median window P95, and the median and worst window P99, which show the slow
  frames. These are percentiles of individual log windows.
- how many windows have their average, and their P99, within budget.

The log times the title's own (native) presents. Generated frames are not counted,
so with frame generation on, set the target to the native rate. Use 60 for 2x output at
120 FPS. The table cannot show the displayed rate or the pacing of generated frames.

The log rounds to 0.1 ms, so a value up to 0.05 ms over the budget counts as within.
Logs without a 99th percentile show `n/a`. Partial coverage is marked
`[windows with P99/all windows]`. The exit code stays the same when a run exceeds the budget.

## Compare Windows section allocation

    python section_probe.py

Requires 64-bit Python on 64-bit Windows. It compares a 96 MiB anonymous
section committed up front with two ways of committing a reserved section
in steps. No game, cache, persistent files or system setting changes are
needed. The [method and results](../../../docs/cache-benchmarks.md#windows-section-allocation)
explain the system-wide counters and the limits of these timings.

## Measure duplicate shader writes

    python -B cache_growth.py reference/shaders trial/shaders

Make a private copy of a closed cache for the trial. Use that copy for
preparation and play. After the runtime exits, pass the two directories
containing `shaders.index` and `shaders.data` in the order shown above.
The read-only report requires contiguous VXSH2 packs and checks that the
trial extends the original index and data byte for byte. It rejects torn,
recovered or repacked files that no longer have this layout.

The JSON counts appended records and bytes, including how many exactly
match an original encoded record under any key. It checks index CRCs and
compares complete records, without decoding shaders. Data byte totals
exclude the index. Identical bytes indicate repeated writes. They do
not establish that two translation settings are interchangeable or
that a record can safely be removed.

## Inspect pixel shader input signatures

From this directory, point the read-only probe at an older shader cache.

```powershell
python -B link_probe.py "$env:LOCALAPPDATA/VictoryX/cache/shaders" --shards 256
```

Omit `--shards` for a 16-folder sample. The probe reads legacy VSH2 pixel
records only. It skips unrelated stages and formats, including packed v5
caches. It prints aggregate counts and byte totals without file names or
shader contents. A cache without supported records produces an error.
See [pixel shader input signatures](../../../docs/cache-benchmarks.md#pixel-shader-input-signatures)
for how to interpret the counts.

## Test compute shader profiles on a local capture

Use Python 3.9 or later and run these commands from this directory. Ranking
only reads a completed `orbit.toml` capture with matching `.log`, `.out`,
`.csv` and `.tsv` files. Record it with `REVIVE_CARD_TIMES=1` and set
`REVIVE_CARD_TIMES_FILE` to the TSV path. The probe must have warm caches,
the native 2560×1440 route, a 120 FPS clock and cap, no dropped draws and
no pipeline blocking during movement.

```powershell
$probe = 'E:\Trials\reference\orbit.log'
python -B shader_tune.py $probe --limit 8
```

The list ranks compute work on the graphics queue by GPU milliseconds per
frame. The shortlist excludes replacements and requires at least five
complete sampling windows with the shader present in every window. GPU
time spent on a shader is an upper bound on the savings from that shader.

Screening and gameplay currently target Windows with an RX 9070 XT. Use a
trusted runtime bundle matching the source checkout, a populated local
cache and a repeatable save. Keep the release DXC version fixed for any
runtime rebuilds. Close the game first. Each output directory
must be new and outside the checkout and live data and cache directories.

```powershell
$tools = python -B build_tuner.py | ConvertFrom-Json
if ($LASTEXITCODE) { throw 'Tuner build failed' }
$params = @($probe, '--runtime', 'E:\Runtime\revive-runtime.exe',
            '--source', "$env:LOCALAPPDATA\ReVIve",
            '--extract', $tools.extract, '--harness', $tools.harness)
python -B shader_tune.py @params --out E:\Trials\screen-01
```

This extracts selected programs from the local pipeline cache and runs
each variant in a separate WARP software-renderer process. The comparison
requires changed bytecode and repeatable, bit-identical output with writes
across eight synthetic inputs. These samples cannot prove visual equivalence
in every scene. A crash, timeout or missing proof ends testing for that
shader. Use `--exhaustive` to continue after insufficient writes. Screening
alone never launches the game.

```powershell
$game = 'E:\Title\game.exe'
python -B shader_tune.py @params --game $game --search --cache E:\Trials\decisions --out E:\Trials\search-01
```

Allow space for two copies of the cache, private save snapshots, temporary
shader dumps and logs. A normal exit or handled failure removes the scratch
data. Keep the remaining evidence local. Logs can contain machine paths.

* The default trial takes the first passing profile for the highest-cost
  eligible shader. Use `--shader 26b8bbb2e7ae4dc6` to target a specific
  hash from your list. Use `--choice 2` for the second passing profile,
  `--search` to measure all passing profiles for one shader, or `--width 2`
  to test two shaders together as one group.
* Each profile or group gets two warmups and at least three measured pairs
  (AB, BA, AB). A is the original translation. Only B gets process-local
  overrides. Both use Series X, full textures, FSR native, Ray Regeneration,
  frame generation off and separate compute. Both disable the shader pack
  because overrides change its compatibility key. Loose replacements stay
  in place. Warmup checks the original program and independently reproduces
  both in-game DXIL binaries byte for byte before timing.
* Warmups can expose different graphics pipelines. The tuner gives both
  private caches the same list of drawn pipeline keys before timing and
  records the counts in `residency.json`. Compiled shaders, driver blobs
  and pipeline descriptions remain private to each arm.
* To investigate a stall on the next trial, add `--warm-from E:\Trials\previous`
  with the folder containing that trial's `trial.json` and logs. A matching
  run can contribute up to 400 graphics pipeline keys from movement waits
  and newly drawn pipelines recorded in `*-drawn.json`. This includes
  draws below the individual wait threshold. Both arms receive the same hints
  before launch. The added count goes into `hints.json`. This uses a separate
  decision cache and never reuses a previous score.
* A failed capture stops the trial. Inspect the logs, frame CSVs and GPU
  TSVs alongside `rank.json`, `screen.json` and `production.json`.
  `coverage.json` splits reference cost across replaced, unscreened,
  failed and passing shaders. It lists the five heaviest in each group. The
  per-run metrics cover movement only. When the tuner reports a blocked
  frame, look for `pipeline wait:` in that run's log. With card timing
  enabled, the runtime reports individual in-play waits of at least 2 ms,
  including shader stages and hashes. The frame CSV sums waits across
  threads, so its total may exceed the duration of a single wait. A
  complete trial writes
  `scores.json` with reasons for rejection.
* Each shader must improve per frame and per dispatch stretch in every
  pair. At least two thirds of pairs must save both 5% and 0.005 ms per
  frame. The scorer also checks coverage, dispatch counts, FPS and p99
  frame time. A group passes only if every member passes together.
* Only the tuner reads its decision cache. It rechecks a winner against the
  current shader screen and retimes it on the same hardware, driver, runtime,
  harness, game, save, settings and route. A completed failed retest retires
  that entry. Interrupted trials keep the previous decision. No command
  here changes the launcher profile or installs a shader override.
