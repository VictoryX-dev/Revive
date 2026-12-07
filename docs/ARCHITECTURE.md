<div align="center">

# Architecture

![Workspace](https://img.shields.io/badge/Workspace-10%20Runtime%20Crates%20%2B%20Launcher-6552FE?style=for-the-badge)
![Backend](https://img.shields.io/badge/Graphics-Direct3D%2012-6552FE?style=for-the-badge)

</div>

VictoryX is an in-process compatibility runtime written in Rust (edition 2024). The title's x86-64 code runs natively inside the host Windows process; VictoryX implements the console system APIs it imports and translates its Direct3D 12.X command streams and shaders onto host Direct3D 12. This page describes the runtime core of build 2026.12.06-r4.

---

## Repository layout

Two independent Cargo workspaces:

- **`runtime/`**: ten `vx-*` library crates and the front end `apps/victory` (`victory.exe`; `--version` prints `victoryx-runtime …`). Also `shaders/replace/` (hand-written replacement shaders), `locales/` (the in-game menu's languages) and `docs/` (environment variables, controls, the benchmark harness).
- **`launcher/`**: the Windows desktop launcher (`victoryx.exe`, `eframe`/`egui`). It compiles one runtime file into itself, `runtime/crates/vx-game/src/settings.rs` (the table of game settings).

### Runtime crates (`runtime/crates/*`)

| Crate | Responsibility |
| :--- | :--- |
| `vx-core` | Shared plumbing: paths (`VICTORYX_GAME_DIR`, `_CACHE_DIR`, `_DATA_DIR`), the guard that keeps game-derived data out of the source tree (`policy.rs`), logging, i18n |
| `vx-pe` | Read-only analysis of PE32+ images and COFF import libraries |
| `vx-loader` | Prepares, maps and binds the title's image in-process; TLS, detours and hooks, thread start-up, the crash handler and the emulation of AMD-only CPU instructions |
| `vx-hle` | The console system API surface the title imports (`modules/`: kernel, xmem, files, DirectStorage, audio, GameInput, XGameRuntime and others), the F10 settings menu (`settings/`) and the benchmark harness (`bench.rs`) |
| `vx-gpu` | D3D12.X objects, command streams and GPU memory on host D3D12; pipelines, ray tracing, upscalers, frame generation, the overlay and F9 panel |
| `vx-shader` | Xbox shader containers (DXBC/DXIL with precompiled GFX10 code) to host DXIL |
| `vx-formats` | Platform data formats: tiled texture layouts, BCPack, XMA |
| `vx-pipeline` | Offline conversion of the user's game data with a content-addressed cache |
| `vx-game` | Everything specific to the title: containers, build identities, hook tables and patches |
| `vx-tracy` | Tracy profiler instrumentation; compiles to nothing without the `tracy` feature |

Front end subcommands (`victory.exe <command>`): `run`, `inspect`, `census`, `lib-exports`, `shader-info`, `translate`, `config`, `zip-logs`, `nv-profile`, `build-info`.

---

## Execution flow

```mermaid
flowchart TD
    Launcher["victoryx.exe (environment, command line)"] --> Front["victory.exe run <exe> --execute"]
    Front --> Loader["vx-loader (prepare, map, bind, TLS, hooks, crash handler)"]
    Loader --> Title["Native x86-64 Title Code"]
    Title -->|"OS / memory / files / input / audio"| HLE["vx-hle"]
    HLE -->|"Allowed host APIs"| Win["Host Windows"]
    Title -->|"D3D12.X calls"| GPU["vx-gpu"]
    Title -->|"Heap, texture and pager events (hooks)"| GPU
    GPU -->|"Pipeline creation"| Shader["vx-shader + replacement shaders"]
    GPU --> Host["Host Direct3D 12 device"]
```

### Loading and imports

`vx-loader` makes a lightly patched copy of the image (a DLL with no entry point, import directory or TLS callbacks), lets Windows map and relocate it, maps the DLLs the title ships beside it the same way, and binds every import itself: an implementation in `vx-hle::modules` first, then the host if `HostPolicy` allows that DLL, then the title's DLLs; anything unresolved gets a generated stub (`run --unimplemented trap|zero`). Before the title runs, the front end places the hooks of `vx_game::hooks` for the exact build (each checks the function's first bytes before it writes).

### AMD-only CPU instructions

The title was compiled for the console's Zen 2 CPU. The loader's vectored exception handler (`vx-loader/src/crash.rs`) emulates instructions a host CPU may lack: `console_insn::emulate` first, then `emulate_amd_only` (`clzero`, `monitorx`/`mwaitx`, `clwb` and the title's whole `clwb` write-back loops, SSE4a `extrq`/`insertq`). `console_insn.rs` also covers `rdpru` and `rdpid`, and does a `clzero` loop in one exception. This is the runtime's own code; Intel CPUs are not validated yet.

---

## Title memory and the graphics heap

On the console, CPU and GPU share memory and GPU addresses are CPU addresses. The previous core kept host copies of title memory current by watching it page by page. The r4 core follows the title's own events instead:

- **The graphics heap (`heapfeed.rs`):** the title's graphics heap is one buffer in the card's memory, uploaded whole once. Front-end hooks (`apps/victory/src/heap_events.rs`) turn each of the title's "this range is written" statements into a copy queued for the copy queue ahead of the next submission. Nothing is read back or compared; the ranges only the card writes are never a copy's destination.
- **Placed textures (`texevents.rs`, `texheap.rs`):** a texture view the title places is made and uploaded at the title's events (creation, rewrite, release), in event order, into heaps that stay (D3D12 Memory Allocator). No title memory is read when the view is used.
- **Streamed memory (`pager.rs`, `streamed.rs`, `pieces.rs`, `mips.rs`):** the layer replaces the title's pager with its own allocator over one arena; placed streamed chunks are final from placement to release, and streamed mip levels live under handles.
- **The alias pool (`poolheap.rs`):** render targets and pass-lifetime resources share one host heap exactly where the title has them share physical pages.
- **Other title buffers (`shadow.rs`, `watch.rs`):** buffers outside these still get a host copy brought up to date before a submission, from write-watch dirty pages (or read-only guards on physical-page views).

The card's memory budget (`cardmem.rs`) decides when texture heaps may grow; `mips.rs` drops kept textures to make room.

---

## Pipelines

- **Blob cache (`vx-gpu/src/pipeline/blobs.rs`):** each host pipeline's `GetCachedBlob` is a file of its own, named by a hash of its whole host description (kind, root signature, translated shader code, graphics state), written once by a writer thread and handed back at creation. A blob the driver refuses (another adapter or driver) is replaced. The list of the title's creations (`created`) lets the next start make them in advance.
- **Start-up warm-up:** at the menu, every listed pipeline is made while the title's input is held, with a counter on screen. With `VICTORYX_WARM_FROM_BLOBS=1`, which the launcher always sets, a pipeline whose blob is on disk is created from it too instead of passed over: the driver's own shader cache is per program, so a new folder or build would otherwise compile them at their first draw in the world. The first start compiles everything (about 15 minutes on the reference system); later starts are short.

---

## Shaders

- **Translation (`vx-shader`):** the DXBC container (`dxbc`) and its DXIL part with the console's additions (`dxil`) give the GFX10 code (`gfx10`), which is lifted to an IR (`ir`), structured (`structure`), its resources traced (`resource`) and emitted as host DXIL (`emit`). Rules for single programs are keyed by hash (`emit/by_hash`).
- **Shader cache (`vx-gpu/src/shader_cache.rs`):** translated shaders are kept under the cache folder, keyed by the container's content, the translator (BLAKE3 of its sources and settings) and the rules by hash that apply to the program. A changed translator never serves an old translation; an edited rule retranslates only its programs.
- **Replacement shaders (`vx-gpu/src/shader_replace.rs`, `runtime/shaders/replace/`):** hand-written HLSL for programs whose translation is the wrong shape, named `<hash>.<stage>.hlsl`. `apps/victory/build.rs` compiles them to `.dxil` (both descriptor-heap layouts, 1,000,000 and 2,097,152 slots) and copies their `.views` (ray-traced structure views) and `.interface` (for a program that does not translate) files beside them. The translation still runs and supplies the binding interface; only the code is replaced. The folder is `VICTORYX_SHADER_REPLACE`, else `shader-replace\` beside `victory.exe`, else `shader-replace\` one or two folders up (a build's `target\shader-replace`, beside `target\release\` or `target\<triple>\release\`). `run` stops at start when none is found. The binding contract is in `runtime/shaders/replace/README.md`.

---

## Rendering features and in-game UI

- **Ray tracing (`rt.rs`, `bvh.rs`):** the title's calls into its BVH builder are answered with host D3D12 structures built in their place. `VICTORYX_RT=0` turns host ray tracing off.
- **Upscaling and frame generation:** AMD FSR 4 / FSR 3.1 and FSR frame generation (`ffx.rs`, `fsr.rs`, `fsrfg.rs`), NVIDIA DLSS on NVIDIA cards (`dlss.rs`, `dlssfg.rs`; its DLLs are not shipped), and the layer's own generator (`mvfg.rs`).
- **F10 menu (`vx-hle/src/settings/`):** the settings menu over the game. Values reach the title's settings blocks at the title's own apply points; options take effect live, at a frame reset, or at the next start (`vx_game::settings`). Saved beside the saves (`settings.ini`, `menu_style.ini`).
- **F9 performance panel (`vx-gpu/src/overlay/perf.rs`):** frame rate and time, 1% and 0.1% lows, card load, memory per pool and pipelines made. `VICTORYX_PERF_OVERLAY=1` shows it from the start.

---

## The launcher

`victoryx.exe` detects the hardware (`hw.rs`), builds the run's environment and command line (`profile.rs`: every inherited `VICTORYX_*` cleared, then the `SWITCHES` table, see [RUNTIME_SWITCHES.md](RUNTIME_SWITCHES.md)), edits the game's settings files (*Game settings*), handles the one-time compile and *Rebuild pipelines* (*First start*), and starts the game at high priority with live logging. Data lives under `%LOCALAPPDATA%\VictoryX\game` (`data\`, `cache\`). It refuses to launch when no `shader-replace` folder is found beside `victory.exe` or two folders up and `VICTORYX_SHADER_REPLACE` is not set (`session.rs`, `launch_blockers`).
