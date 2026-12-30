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

Use `startup.py` on the same logs to compare the time spent waiting for
input. The walk score alone cannot show work done before the first step.
Record the graphics settings separately. The route sets no console or
resolution options and cannot verify equivalent scenes across different saves.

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
