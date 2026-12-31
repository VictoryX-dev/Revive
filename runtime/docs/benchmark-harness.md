# Automated benchmark harness (`REVIVE_BENCH`)

Ported from ReVIve's harness (`victory_hle::bench`, itself ReVIctory's) so
that ReVIve, ReVIve and ReVIctory can be measured on the same spots with the
same config file. It is measurement only: with `REVIVE_BENCH` and
`REVIVE_BENCH_COORDS` unset nothing of it runs, the title's code is not patched
for it, a present costs one relaxed atomic load (`vx_gpu::bench_frames`) and
an input poll one more (`vx_hle::bench::pad_state`).

## What a run does

With `REVIVE_BENCH=<path.toml>` (or `builtin:smoke`, `builtin:cruise`, `builtin:spikes`):

1. Waits for the player to be in the world, pressing `A` through the menus
   with synthetic GameInput presses (no window focus needed), then waits
   `world_settle_s` (16 s) for the post-load camera. While ReVIve keeps the
   title at its menu because pipelines are still being made (the
   compilation count on screen), every pad is held at rest, the harness's
   presses too: the step neither presses nor counts that time against its
   time-out, and logs `BENCH_WAIT_PIPELINES` when the hold starts, every
   30 s, and when it ends.
2. Locks the time of day and weather (`hour`, `minute`, `weather`).
3. Frees the player (leaves a vehicle with `Y`, nudges the left stick).
4. For each `[[spot]]`: teleports there, measures `<spot>_idle`, then
   noclip-glides along the spot's heading at `cruise_speed` for `cruise_s`
   and measures `<spot>_cruise`.
5. Saves the pipeline cache (what ReVIve's own end of a run does) and ends
   the process with exit code 0.

The config format, steps, defaults and log markers (`BENCH_WORLD_READY`,
`BENCH_SPOT_START`, `BENCH_SPOT_END`, `BENCH_FRAMES`, `BENCH_TELEPORT_OK`,
...) are ReVIve's, word for word; a bookmarks file written by any of the
three forks runs in all of them. Each measured spot is followed by one line of
per-frame statistics:

```text
BENCH_FRAMES spot=<name> frames=<n> avg_fps=<x> low1_fps=<x> low01_fps=<x> p50_ms=<x> p95_ms=<x> p99_ms=<x> max_ms=<x> hitches=<n> worst_hitch_ms=<x> n50=<n> n100=<n>
```

`frames` counts frame times (intervals between consecutive title frames the
host's frame meter counted right after `Present`; with frame generation only
the title's own frames). `avg_fps` is 1000 / mean frame time, `low1_fps` /
`low01_fps` are 1000 / mean of the slowest 1 % / 0.1 % of frame times,
percentiles are nearest-rank. The last four fields are ReVIve's own, after the
shared ones (scripts read fields by name): `hitches` counts frame times over
`max(2 × p50, p50 + 8 ms)` (PengVIn's hitch rule), `worst_hitch_ms` is the
longest of them (0 without any), and `n50` / `n100` count frame times over
50 / 100 ms.

The log goes to stderr (as every ReVIve log line; `REVIVE_LOG` filters it).

## Bookmarks (`REVIVE_BENCH_COORDS=1`)

Logs the player's position every 5 s (`BENCH_COORDS`) and appends a
`[[spot]]` to `%LOCALAPPDATA%\VictoryX\bench_bookmarks.toml` on **Ctrl+F11**
(ReVIve's F9 toggles its performance HUD; `vx-hle/src/bench.rs` intentionally
keeps `bench_bookmarks.toml` under `%LOCALAPPDATA%\VictoryX\` so bookmark files
stay shared across forks while ReVIve's saves, settings, and caches live in
`%LOCALAPPDATA%\ReVIve\{data,cache}`).

## How it reaches the game

- Game operations (teleport, time, weather) run as closures on the game's
  task queue 4, through the title's task-queue function (image offset
  `0x2e5b80`, `vx_loader::queue_hook`), patched only when one of the two
  switches is set, after all of ReVIve's own hooks. Its first bytes are
  compared first and another build is left alone (then the operations fail
  at once with `BENCH_TELEPORT_FAILED` / `BENCH_ENV_FAILED`, and spots are
  measured where the player stands). The glide is stepped by a closure
  queued at most once per begun frame from that call-in.
- The title functions it calls or reads (player position, `SetMatrix`, the
  clock, the weather, the queue's closure helpers) are byte-checked at start
  (`bench: verified title hooks`); ReVIve detours, patches and moves none of
  their compared bytes (its moved tables, `vx_game::subrender_table`, are
  not addressed by them).
- Presses are merged into the first connected pad, else into the keyboard's
  stand-in pad, so no pad comes or goes.

## Switches

| Switch | Values | Default | What it does |
|---|---|---|---|
| `REVIVE_BENCH` | `<path.toml>`, `builtin:smoke`, `builtin:cruise`, `builtin:spikes` | unset (off) | Runs the automated benchmark (and the bookmark watcher), then ends the process. |
| `REVIVE_BENCH_COORDS` | `1` | unset (off) | The coordinate log and the Ctrl+F11 bookmarks only. |
| `REVIVE_BENCH_CSV` | `<file.csv>` or folder | unset (off) | Records per-frame measurements and wait samples. Exclude [partial recordings](../../docs/BENCHMARKING.md#recognizing-incomplete-recordings) from scoring. |
| `REVIVE_RT` | `0`, `off` | unset (automatic) | Host ray tracing off, as on a device below tier 1.1, for measurements with and without it. |

For comparable numbers run every fork with the same upscaler, frame
generation and resolution settings and the least frame cap each allows
(ReVIve: `REVIVE_FRAME_RATE=1000`).
