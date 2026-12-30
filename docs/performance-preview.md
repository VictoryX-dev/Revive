# Performance preview

The **December 28 archive** contains the executables and supporting files
from the measured preview. Extract it into a separate writable folder.
`START-HERE.txt` gives the settings for the prepared Series X run.
The archive contains no game data, personal settings or populated cache.
Later source changes are listed below.

### Recording-only replay on the measured preview

Four additional passes used the same RX 9070 XT, the **Series X** preset,
2560 × 1440 at both input and output, full textures, default illumination,
ray tracing on, frame generation off and a 60 FPS cap. The built-in cruise
benchmark ran from separate copies of the same save. The table follows
launch order. The wait comes from the benchmark's input gate.

| Starting state | Wait | Stationary FPS | Outbound FPS | Return FPS |
| --- | ---: | ---: | ---: | ---: |
| Older full cache | 44.5 s | 54.37 | 57.36 | 57.82 |
| Recording only, prepared offline | 2.2 s | 53.16 | 58.19 | 58.16 |
| First cache reused after play | 2.2 s | 55.13 | 57.86 | 57.96 |
| Same cache again, Anti-Lag 2 on | 2.4 s | 51.66 | 57.29 | 57.95 |

The old cache contained 5,108,458,545 bytes. A separate empty cache
received only the four files described below, totaling 248,430,246 bytes.
That reduced the transfer by 95.1%. Preparation took about 49 seconds
for 83,861 jobs with six exclusions. The resulting cache used 871.5 MB
before play and 1.38 GB after the route. An older full cache can still
need fresh shader translations. It had 19,248 misses on the first pass.
The prepared recording had 19,245 hits and three misses.

Preparation moved work ahead of launch. The wait alone excludes that
work, menu time and world loading. The warm repeat matched the prepared
wait. The four-file selection was exercised directly against the existing
runtime. The new launcher command still needs a compiled integration test.

All 9,082 measured frame intervals across the twelve sections were free
of benchmark-defined hitches. The first run also recorded a 62.2 ms
interval outside those sections. Every section exceeded 16.67 ms at
P95. One pass per condition cannot separate variation between runs from
settings effects or establish Anti-Lag input latency. Keep the 60 FPS
goal open. See [startup measurement details](startup-replay.md).

## Tune the PC

The **web launcher** tunes a new installation when you first press **Play** with
untouched defaults. It leaves prior launches, existing game settings, unsaved
edits, explicit console or cap choices and test switches alone. To tune an
existing installation, open **Settings → Quick setup → Tune for this PC**.
Check the proposed values, then choose **Tune and save**. This saves the
displayed changes and leaves unrelated unsaved edits alone. **Detect and save**
on Play applies the same choices. An unconfigured desktop shortcut also runs
first-use tuning. Explicit command-line overrides apply to that launch only.

The policy checks the graphics card and available memory, CPU cores, RAM,
display size and refresh rate, and installed AA providers. Its recommendations
are estimates. It does not run a benchmark or continuously change resolution.
The RX 9070 XT test PC gets **Series X**, full textures, default Series X
global illumination, 2560 × 1440 at native scale and a 60 FPS cap. Smaller
cards can get Series S, lower resolutions or a lower cap. Quick setup flags
reduced render scale. The 60 FPS target here is for **Series X at 1:1**, with
frame generation off. Series S results are separate comparisons.

## Prepare before playing

1. Save your changes and close the game. Open **Warm-up → Prepare now**.
   The runtime reads the local pipeline recording and builds or reuses
   matching entries for the selected GPU and driver without running the title.
   Keep the launcher open. You can cancel and resume with **Prepare again**.
2. With no recording, import a trusted previous install using **Fix or import
   the cache**, or play once to record pipelines. The launcher does not
   ship a recording. New effects and unexplored areas can still trigger
   compilation during play.
3. Repeat after changing driver, GPU, shader options or runtime build. Expect
   a shorter check in the game as it loads resident objects. **Clear graphics
   cache** deletes the recording as well as compiled files. It is a recovery
   action, and is unnecessary for ordinary preparation.

For the command line, run the packaged runtime from its folder with the same
data and cache locations as the game.

```powershell
.\revive-runtime.exe prepare-pipelines "D:\Games\YourGame\Game.exe"
```

Append `--drawn-only` for compute pipelines and previously drawn graphics
pipelines and their recorded quad variants. The full command handles all
known entries. Progress reports count processed jobs, including skipped
entries. The launcher shows prepared and skipped counts separately. A device
failure, cancelled run, missing recording or failed cache write returns an
error. The game and preparation must have exclusive access to their shader
and pipeline folders. Use the same runtime executable for both.

### Preparation controls in the newer source

With an empty default pipeline folder, choose the earlier install under
**Fix or import the cache**. **Import recording only** previews the size
of the replay inputs. It copies the two creation catalogues and, when
present, the lists of drawn pipelines and quad variants. It leaves out
the old driver's compiled data and the streaming cache. A cancelled copy
does not publish a partial recording. The runtime validates individual
records during preparation. Choose **Prepare now** after the import.

**Import full cache** is still available and asks before replacing
matching files. That operation can leave already copied files in place
on cancellation. Neither import is available with a custom pipeline
folder or during an update, copy, game session or preparation.

**Prepare now** finishes on the Warm-up page. **Prepare and play** starts
the game once after a successful preparation. Keep that page open if you
want the automatic launch. Leaving the page disarms it. Cancelling,
changing the launch settings or a preparation error also prevents the
automatic start. On a fresh installation with untouched defaults, the
launcher tunes the PC before preparing for play.

A completed manual run can show the elapsed time, pipelines loaded from
cache, built or already on disk, and linked shader stages reused or sent
for translation. These are operation counts. A single recorded job may
use multiple stages or skip work, so the counts can differ from progress.
Older runtimes can finish successfully without reporting these details.

**Full** checks all recorded entries. **Drawn only** focuses on compute,
previously drawn graphics and recorded quad variants, including their base
pipelines. Either mode may need to compile new work during play. The
progress bar counts processed entries, including exclusions. The remaining
time estimate appears once there is enough progress and clears on a stall.
Compilation can finish before the final cache writes.

Preparation normally visits the driver even for existing entries. An
explicit `REVIVE_WARM_FROM_BLOBS=0` allows the runtime to bypass eligible
undrawn pipelines when the manifest and on-disk entry match. That option
can reduce preparation time at the expense of driver work on first use.

### Session performance in the newer web launcher

Open **Play → Session performance** after a run. Pick one of up to twelve
recent sessions. The launcher reads the selected log locally and keeps
up to 10,000 timing reports with at least 3,000 draws per frame. The graph
shows the most recent 48. Each report counts once in the mean. The
percentage measures reports at or above 59.5 FPS. Typical P95 is the
median of the reports’ individual 95th percentiles. The frame budget
readout compares that median with 16.67 ms for the 60 FPS goal. If a
lower cap is recorded, this readout follows that cap. The plot and
report share keep their 60 FPS reference. The intervals measure frames
rendered by the game and exclude generated frames. The first reporting
window omits CPU and GPU work that can include startup. The longest interval
can include scene changes or loading. These summaries cannot certify
a sustained frame budget or a one-percent low.

Choose **Set as reference**, then select a different session to see the
change in mean FPS, typical P95 and peak observed VRAM when available.
The comparison flags different or missing launch settings. Check the
scene and cache state even when all displayed settings match.

Queue activity estimates how long either GPU queue had work outstanding.
It includes waits, so it cannot tell you how busy the shader cores were.
VRAM and the operating system's budget are sampled periodically. The
budget can change during play, and a short spike may fall between samples.
The 50 ms counter counts reports containing at least one such frame.
A report with several long frames contributes one to that count.

The native label requires matching initial render, upscaler target and
swap-chain dimensions. An output size alone cannot establish internal
resolution. The settings describe initial conditions and can change in
the game. The pipeline wait appears only when the log includes a measured
input hold. Frames synthesized by a display proxy do not contribute to
game FPS.

## Set up a run

Open **Settings → Quick setup** in the web launcher. Select an installed AA provider
(FSR on the tested Radeon), choose **Native 1440p** or **Native 4K**, and set the cap to
**60 FPS** for play. The shortcuts request 2560 × 1440 or 3840 × 2160 at 1:1, turn off
frame generation and leave the existing provider and cap alone. Review your edits, then
choose **Save** or **Play**. Choosing **Off** for the upscaler lets the title render at
two thirds of the output dimensions.

The summary estimates the render size from explicit settings. It uses the runtime's
16-pixel grid and 4096-pixel lighting limit. A provider can still fail at initialization.
For FSR, confirm the first dispatch in the run log shows `render=2560x1440 upscale=2560x1440`
or `render=3840x2160 upscale=3840x2160`. Check the swap chain dimensions too.
**Ctrl+K** searches for settings. The language selector in the title bar changes launcher
navigation and common settings independently of the game. Untranslated text stays in English.

At 60 FPS the game has 16.67 ms to prepare each frame. Keep frame generation off when
measuring the game's own rate. Compare the same camera, save, graphics settings, driver and
cache state. A 15-second stationary sample tells you little about driving, a long session
or a cold pipeline cache.

Use the [built-in benchmark](../runtime/docs/benchmark-harness.md) for a controlled scene.
Run `builtin:cruise` against a fresh copy of the same data directory for each trial.
The benchmark moves the player and the title can autosave during a glide. Point
`REVIVE_DATA_DIR` at that disposable copy before launching. Keep a separate warm
pipeline cache between trials. Use the same high cap for headroom measurements.
Read the `BENCH_FRAMES` line for the measured spot. The [frame report](../runtime/tools/frame-report/README.md)
also compares complete runs with `--target-fps 60`. Whole-log comparisons can include menus.
Per-frame CSV segments can include settling time, so use the spot summaries for percentiles.

## Historical comparison on the RX 9070 XT

Of 314 local run logs, 16 recorded a first upscaler dispatch. Three identified
both the render and output sizes as 2560 × 1440. One enabled frame generation
partway through the run. Another started with it enabled. The remaining
December 15 session had Series X, a 60 FPS cap, FSR 4.1.2 at native scale and
ray tracing on. It ran borderless. The December 28 prepared run used a window.
Both logs identify the runtime as a development build. Neither establishes
performance at a particular unmodified revision.

The [history report](../runtime/tools/frame-report/README.md#compare-native-series-x-sessions)
averages the FPS reported in approximately five-second summaries. Each report
counts once. Frame intervals and one-second FPS buckets can have slightly
different boundaries. The first row includes all the rows below it and the earlier run's eleven reports above
8,000 draws. Each cell gives FPS and the number of reports in parentheses.

| Draws per frame | Dec 15 | Dec 28 prepared |
| --- | ---: | ---: |
| 3,000 or more | 48.58 (72) | 55.91 (15) |
| 4,000–4,999 | 49.08 (13) | 57.93 (3) |
| 5,000–5,999 | 50.42 (6) | 53.33 (4) |
| 6,000–6,999 | 49.77 (13) | 56.22 (5) |
| 7,000–7,999 | 48.90 (29) | 56.83 (3) |

The two runs averaged 6,689 and 6,686 draws in the 6,000–6,999 band.
The newer run was 6.45 FPS faster in that band, but the median of the
individual reports' 95th-percentile frame times rose from 21.0 to 22.7 ms.
Scenes, duration, display mode and sampler bias differed. The earlier run
also covered higher draw counts. These observations cannot isolate a code
change. The newer run's first high-draw report included a **520.7 ms** frame
during world settling. The measured benchmark spots below start later.
Zero hitches in those spots does not imply a hitch-free launch.

The December 22 run rendered at 1968 × 1104, so it is excluded from the FPS
comparison. It did show the cost of a cold cache. Between the graphics
pipeline residency message and input release, the runtime spent 428.0 seconds
and created 75,076 pipelines without cached blobs. The prepared run covered
the equivalent log interval in 4.45 seconds and created zero without blobs.
Existing cache contents, prior launches and offline preparation all contributed.
The December 15 warm run took 3.30 seconds for the same interval on a smaller
catalogue. The 2.4-second input wait below measures a shorter interval.

## Native measurements on 2026-12-28

The Windows 11 release build ran on a Ryzen 9 9950X3D, RX 9070 XT 16 GB
(driver 32.0.32031.5009) and 32 GB of RAM. These are short local measurements.
They count intervals between title presents. They do not measure display scanout.

- The runs used windowed output, ray tracing on, frame generation off, no mods and
  FSR at native scale. Rows marked 60 requested a 60 FPS cap. Other trials
  requested 1000 FPS to measure headroom. The selected
  adapter, swap chain size and first dispatch dimensions were checked in each log.
- Each run started from a separate copy of the same save. The pipeline cache was
  reused. The initial runs through S prepared 60, and the 4K run, used
  `REVIVE_WARM_FROM_BLOBS=1` and `REVIVE_HOLD_ALL_PIPELINES=0`.
  Later runs used the runtime defaults and saved settings.
  Previously unseen pipelines can still compile during play.
- The 1440p cruise benchmark locks time and weather, measures ten seconds stationary,
  then glides out and back at 30 m/s for fifteen seconds each. It takes the player's
  heading after the initial movement. A few degrees of variation change the route.
  The 4K smoke benchmark is a separate fifteen-second stationary test.
- Run `python runtime/tools/frame-report/spots.py first.log second.log` to compare
  the measured windows. The output includes the longest logged pipeline wait and
  its driver and translation times. It excludes the startup screens.

Each entry lists **average FPS / 1% low FPS**. All rows use native 1440p except the
last row. The largest frame time includes only the measured windows.

| Run | FSR | Stationary | Outbound | Return | Longest frame |
| --- | --- | ---: | ---: | ---: | ---: |
| Series X | 4.1.2 | 51.37 / 47.97 | 56.40 / 45.64 | 57.55 / 41.23 | 31.25 ms |
| S first run | 4.1.2 | 53.26 / 48.66 | 60.35 / 49.30 | 57.29 / 7.75 | 843.28 ms |
| S repeat | 4.1.2 | 54.30 / 50.82 | 62.73 / 48.20 | 63.65 / 45.51 | 24.36 ms |
| S capped 60 | 4.1.2 | 53.45 / 49.73 | 59.53 / 51.29 | 56.11 / 11.12 | 542.86 ms |
| X FSR 3.1 | 3.1.6 | 50.09 / 46.49 | 54.47 / 44.56 | 57.59 / 46.07 | 26.25 ms |
| S lighter | 3.1.6 | 53.68 / 47.88 | 61.58 / 37.53 | 58.11 / 8.30 | 814.20 ms |
| S prepared 60 | 4.1.2 | 56.46 / 42.65 | 59.53 / 43.27 | 58.89 / 42.58 | 24.80 ms |
| S settings 60 | 4.1.2 | 54.46 / 51.40 | 59.47 / 51.38 | 58.60 / 41.64 | 26.31 ms |
| X profiled 60 | 4.1.2 | 51.71 / 38.81 | 55.35 / 37.28 | 56.79 / 38.85 | 28.63 ms |
| X Wave32 + RT | 4.1.2 | 51.87 / 39.65 | 56.57 / 40.38 | 58.00 / 31.75 | 42.01 ms |
| X prepared 60 | 4.1.2 | 54.86 / 41.89 | 57.86 / 42.08 | 58.03 / 41.30 | 27.48 ms |
| Series X 4K | 4.1.2 | 17.93 / 10.73 | — | — | 123.06 ms |

**X prepared 60** used the tested preview runtime with the Series X preset, default
global illumination, full textures and the normal startup policy. The test
used a copy of the recording gathered across these trials. Offline preparation
processed 83,911 jobs in 49.8 seconds and preserved the original recording.
Six entries were deliberately excluded by the existing AMD glass prepass
workaround. The next launch reported 5,082 pipelines loaded from blobs,
78,823 passed over with cached blobs, zero created without a blob and a
2.4-second input hold. This measures the pipeline wait, not total load time.
No hitches were reported in the three measured windows. The longest frame
still exceeded the 16.67 ms target. The cache and driver already held data
from prior runs, so these numbers cannot predict a fresh installation.

All Series S trials used medium global illumination to avoid flicker on low.
The repeat and capped trials ran after additional pipelines had been compiled. The
lighter trial also requested medium directional and local shadows, medium volumetrics
and volumetric lighting, low reflections, FSR 3.1 and fast-trace acceleration
structures. These are exploratory combinations. Series X and X FSR 3.1
differ only in the requested AA version.

The two prepared Series S tests recorded zero hitches. The earlier capped
run hit a 542.86 ms frame. The cache accumulated new records between runs,
so this comparison cannot isolate the effect of offline preparation.
The X profiled run enabled `REVIVE_CARD_TIMES=1`. Its stationary graphics
queue used about 18–19 ms per frame, above the 16.67 ms budget. The instrumented
run included timestamp readback overhead. The X Wave32 + RT trial requested
`REVIVE_CS_WAVE32=1` and `REVIVE_RT_FAST_TRACE=1`, with normal profiling
off. Its startup waited 48.3 seconds on changed pipelines. Neither option
was enabled by default. Some of these exploratory runs overlapped compilation
of the next build, which can affect low percentiles.

The Series S repeat was the only headroom trial averaging above 60 FPS on both
glides. Even then, its 1% lows fell below 50 FPS in motion. No tested configuration
held the 16.67 ms budget across all three spots.

The two return frames above 800 ms in the initial Series S and lighter runs aligned
with waits on separate pipelines sharing a pixel shader. Driver creation took
760.2 ms and 781.8 ms respectively. Translation took 66.7 ms and 14.5 ms.
The waits overlapped across threads. Neither the short glides nor these stalls
establish the cause of the community's device-removal crashes.

## Changes after the measurements

The subsequent source edits protect the shader and pipeline indexes after a
partial write, report lost writer jobs, retain exclusive writer handles until
process exit and speed up decoding of manifest keys. An F10 restart uses the
same handoff as a title relaunch so the new process can wait for the prior
writer to exit. If both caches resolve to the same folder, they share one
lock. Import checks without execution leave the DirectStorage writer closed.
The catalogue now streams shader records, and preparation skips the
save-only indexes. The shared pipeline table and preparation use packed
keys. Changes also cover DirectStorage queue cleanup, staged upload buffer
reuse, texture copy plans, readback coalescing, ray tracing barriers and
frame pacing. These remain unmeasured on the device. The tested executable
predates those edits. See the [cache experiments](cache-benchmarks.md) for
separate measurements of the algorithms.

## ReVIve 130 integration

The seven community patches target `629f4dd08f69a18260e1167d8fb7c9b6550d62fb`.
All 15 files in the supplied checksum manifest matched. The changes below
are in the newer source. The December 28 measured ZIP predates them.

| Patch | What the source uses |
| --- | --- |
| 01 · `d0d22f6` | DualSense controller speech and haptic output over USB and Bluetooth, with build checks, format validation and fallback to main audio. |
| 02 · `18cc668` | Mouse and controller handoff, with cursor capture restored for wheel-only maps. |
| 03 · `3ab9f37` | Adapter and memory budget handling adapted to the current GPU selection and concurrent allocation paths. |
| 04 · `e680802` | Reuse of linked shader stages, keyed by the exact inputs required for linking. |
| 05 · `a562619` | GPU submission changes adapted to keep split work and readbacks ordered. |
| 06 · `860580f` | Preparation followed by play and a summary of cache operations, using the existing standalone `prepare-pipelines` command. |
| 07 · `129fd35` | Controller access to the pause menu, speaker settings and translated prompts. |

Standalone preparation uses a prior local recording. It avoids starting the
title, loading mods or opening saves. The launcher replacement, release
payload and animated artwork from the submission are omitted. See
[controls and input](../runtime/docs/controls-and-input.md) for controller
requirements and [cache measurements](cache-benchmarks.md#pixel-shader-input-signatures)
for the scope of shader reuse.

The newer source also queries supported [XeSS input ranges](https://github.com/intel/xess/blob/main/doc/xess_sr_developer_guide_english.md#dynamic-input-resolution)
when the SDK provides them. At 2560 × 1440, XeSS Ultra Performance now
requests 864 × 480. The old 848-pixel width fell below a third of the
output after rounding. Quick setup uses the same calculation. Native AA
still requires equal input and output dimensions.

In diagnostics builds, the ray tracing report separates
requested refits that needed a full build by reason. These are decisions
at the same point as the existing refit counter. Some requests can still
be rejected later, for example when scratch memory is unavailable. `amd_compaction_only`
counts otherwise compatible AMD requests with a compaction flag mismatch.
These counters leave the existing rebuild decisions intact.

## What changed in shader compilation

The register-pressure pass now keeps short lists of each block's reads, writes and
join definitions in place of three dense tables. It revisits a block only when a
successor has changed. The shader cache key changes, so expect a one-time rebuild.
Let it finish before comparing warm performance.

The old and new translators agreed on all 8,582 shaders in a local cache in both
wave modes. For the 48 heaviest shaders, CPU thread cycles fell by 2.6% in wave32
and 4.3% in wave64 in one paired run. In a separate sample of 358 shaders, the
best of three runs improved by 1.2% and 0.4% respectively. The smaller difference
is within measurement noise. Full-cache timings varied too much to estimate total
startup savings. These figures describe compiler work only.

## Checking for stale texture bindings

The newer source checks whether a repeated descriptor still points to the
same host texture. A streamed texture can reuse an address and format after
a release or two level changes. The old check could skip the replacement
and later clear the slot. Writes and submission drains now check the
published texture for each slot, including copies and mip handles. A
pending mip upload stays hidden until the runtime publishes it. A repeated
write also checks the resource behind an object or a format cast. Draws
keep the existing fast path.

In a diagnostics build with debug logging, look for `repeated texture records`
near the time the patches appear. The line appears only when the runtime
rechecks a replacement during that interval. `write` and `drain` count
decisions to make the view immediately, while `write_held` and `drain_held`
count decisions to wait. `object_write` counts repeated writes that need
to resolve a title object again, including when its host copy is still
missing. Each count covers the entire reporting interval. A decision to
make a view does not guarantee a successful upload.

For the NVIDIA reports, compare the same save, camera path, driver and
graphics settings on the older and updated runtimes. Include a second
pass through the area after textures have streamed in. A counter alone
cannot identify the cause of the patches. The change still needs a
visual comparison on affected hardware.

## Fatal GPU reports in earlier logs

The local archive contained 314 run logs. Sixteen had fatal GPU markers.
Eleven reported a device hang, three a driver internal error and one a
device reset. One showed a rejected command recording (`0x80070057`)
with no device removal reason. Three launcher name variants and two-line
localized driver messages occurred in this sample. The offline triage tool
recognizes all sixteen. These counts describe the saved runs on this PC.
They cannot diagnose the individual community reports or establish a
failure rate for the current source.

## Reproduce a problem

- **A crash during loading or at the same scene** — Open **Review crash and logs** on Play.
  The runtime uses `0x887A0005` for all host GPU failures. Find the first `host GPU failure`
  and the device removal reason, if recorded. Enable DRED in **Tools → Fix problems** for
  one reproduction, then disable it. DRED adds overhead.
- **First start with `0xC0000409`** — This [Windows fast fail](https://devblogs.microsoft.com/oldnewthing/20190108-00/?p=100655)
  has several possible causes. Save the original report and record the last loading step.
- **A crash after hours of play** — Include the elapsed time, last scene or action and
  whether reloading the same save reproduces it. Capture the report before repeated retries
  rotate the logs.
- **Black patches on clothing or terrain** — Record the build and driver, whether the
  patches move with the camera, and whether a second launch changes them. Compare one
  run with the test switch `REVIVE_SHADER_REPLACE=0`, then remove the switch.
  This comparison helps isolate replacement shaders. It can affect rendering and startup time.
- **Update failed** — Record the full error, package name and whether the game was still
  running. Close a program named in a file-lock warning before retrying. Keep saves and caches
  separate from the launcher install.

Create a local ZIP in **Tools → Crashes & logs → Make a crash report**. Check the contents
before sharing. Include the build, GPU, driver and reproduction steps. Keep game files, saves,
shader caches and proprietary libraries out of reports.

## Experimental Mochi pass

This opt-in experiment runs after FSR or XeSS on supported RDNA 3/4 cards on native Windows.
It needs a trusted, compatible VNR ABI 2 bridge and weights that you supply. Neither ships
here. The pass is based on the [public Jaxe interoperability example](https://github.com/JaxeMaster/Jaxe/blob/12b52233ea01347bd1f659c0e4b3b0e3e3cb4df7/crates/jaxe-gpu/src/nr.rs).
It handles the Mochi post-processing step only. It cannot load the
[AMD-NR OptiScaler package](https://github.com/3zwr1/AMD-NR---OptiScaler) directly.

1. Use an absolute folder containing `vodka_nr.dll`, its required dependencies and
   `dlssnr-amd/CC_SMALL_FP8.bin` or `dlssnr-amd/CC_SILVER_AARDWOLD.bin`.
2. Set `REVIVE_MOCHI_PATH` to that folder in the launcher's Test switches and restart.
3. Check the log for `native Mochi recorded`. Normal upscaling continues while the model
   loads. Missing files, incompatible devices or a refused ABI leave ordinary upscaling active.
   The integration skips unsupported lists, image layouts or extents.
4. Remove the switch and restart to disable it.

This pass adds GPU work and can change image quality. Its live bridge and model output still
need validation. Automated tests cover the frame layout, motion scaling, history resets,
missing assets and the lifetime of a frame ticket on D3D12.

## What informed this pass

The [PortWatch tracker](https://portwatch-vi.xyz/) led to related projects.
[Kelvaroq's memory pressure handling](https://github.com/fablinoo/kelvaroq/blob/233b89f471d19053ba3a5dbb10b76ae06cf6e372/engine/crates/kelvaroq-gpu/src/pipeline/pressure.rs)
is a useful comparison when testing pipeline retention under low VRAM.
[AnyPS5's full-image overwrite analysis](https://github.com/boykopovar/AnyPS5/blob/e91c1c80cb83d010213e45e0bedc5fc9cc44a10d/core/shader/recompiler/Optimization/src/ImageOverwriteProof.cpp#L1190)
illustrates why removing a texture copy needs evidence that every pixel is overwritten.
Those are research leads. This build retains the existing fallback copies and pipeline defaults.
See [dependency measurements](footprint.md) for the logging and command-line changes.

### Other rendering techniques to test

The latest [PortWatch](https://portwatch-vi.xyz/) review identified three
further opportunities to measure on the Series X route. None is enabled
in the preview or in the current source.

- [Tequila tracks writes per depth plane](https://github.com/recompdev/tequila/blob/7a1051a2343a1851d849b9f87ff1dbd120bbbac4/native/crates/tequila-pc/src/render/layouts.rs#L241-L292).
  Count the bytes saved where a dispatch overwrites every pixel. Retain
  copies for partial coverage, unexpected mip levels and unknown kernels.
  Compare depth and stencil contents at the next read.
- [Larp groups character deformation work](https://github.com/larp-more-better/larp-more-better/blob/8e9044a022072158ce0f7ff0b7ecd2151727cf10/crates/larp-gpu/src/char_graph.rs).
  First measure the number of matching sequences and their GPU time.
  Compare positions, normals and motion vectors over animation and camera
  cuts before trying a fused implementation.
- [Larp batches mesh dispatches](https://github.com/larp-more-better/larp-more-better/blob/8e9044a022072158ce0f7ff0b7ecd2151727cf10/crates/larp-gpu/src/mesh_multidraw.rs).
  Measure CPU submission time for consecutive compatible work. Break
  batches on resource hazards, state changes or ordering dependencies.

Any candidate needs identical 1:1 settings, matched camera motion, warmed
caches, image checks and frame-time percentiles. Results from other
projects cannot establish performance here.
