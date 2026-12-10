<div align="center">

# Architecture

![Workspace](https://img.shields.io/badge/Workspace-10%20Runtime%20Crates%20%2B%20Launcher-FF1A27?style=for-the-badge)
![Backend](https://img.shields.io/badge/Graphics-Direct3D%2012-FF1A27?style=for-the-badge)

</div>

ReVIve is an in-process compatibility runtime written in Rust (edition 2024, targeting `x86-64-v3`). Compatible title x86-64 code executes natively inside the host Windows process; ReVIve implements the console system APIs it imports and translates its Direct3D 12.X command streams and shaders onto host Direct3D 12.

---

## Repository layout

Two independent Cargo workspaces plus the WiX MSI installer project:

- **`runtime/`**: ten `vx-*` library crates and the front end `apps/victory` (`revive-runtime.exe`; `--version` prints `revive-runtime …`). Also `shaders/replace/` (hand-written HLSL replacement shaders), `locales/` (F10 menu translations), and `runtime/docs/` (environment variables, controls, benchmark harness).
- **`launcher/`**: the Windows desktop launcher (`revive.exe`, `eframe`/`egui`). Compiles one runtime file directly (`runtime/crates/vx-game/src/settings.rs`, the table of game settings).
- **`packaging/msi/`**: WiX Toolset v5 project (`ReVIve.wixproj`, `Package.wxs`) building the standard per-user Windows Installer (`.msi`).

### Runtime crates (`runtime/crates/*`)

| Crate | Responsibility |
| :--- | :--- |
| `vx-core` | Shared plumbing: paths (`VICTORYX_GAME_DIR`, `_CACHE_DIR`, `_DATA_DIR`), the guard that keeps game-derived data out of the source tree (`policy.rs`), logging, i18n |
| `vx-pe` | Read-only analysis of PE32+ images and COFF import libraries |
| `vx-loader` | Prepares, maps and binds the title's image in-process; TLS, detours and hooks, thread start-up, crash handler, and emulation of console AMD-only CPU instructions |
| `vx-hle` | Console system API surface (`modules/`: kernel, xmem, files, DirectStorage with Windows 11 `IoRing` + `OVERLAPPED` fallback, audio/Opus, GameInput with native HID + SDL3, XGameRuntime), F10 settings menu (`settings/`), and benchmark harness (`bench.rs`) |
| `vx-gpu` | D3D12.X objects, command streams, GPU memory, 3-level 64 KiB page-indexed metadata tables, packed LZ4 pipeline blob cache, ray tracing (DXR 1.1), upscalers (FSR 4/3.1, DLSS), dedicated present-queue frame generation, and F9 overlay |
| `vx-shader` | Xbox shader containers (DXBC/DXIL with precompiled GFX10 code) lifted to IR and emitted as host DXIL |
| `vx-formats` | Platform data formats: tiled texture layouts, BCPack, XMA, SIMD `libdeflate` decompression and CRC-32 |
| `vx-pipeline` | Offline conversion of user game data with a content-addressed cache |
| `vx-game` | Title-specific metadata: containers, build identities, hook tables, settings table, and patches |
| `vx-tracy` | Tracy profiler instrumentation; compiles to zero-cost no-ops without the `tracy` feature |

Front-end subcommands (`revive-runtime.exe <command>`): `run`, `inspect`, `census`, `lib-exports`, `shader-info`, `translate`, `config`, `zip-logs`, `nv-profile`, `build-info`.

---

## Execution flow

```mermaid
flowchart TD
    Launcher["revive.exe (environment, command line, MSI self-updates)"] --> Front["revive-runtime.exe run <exe> --execute"]
    Front --> Loader["vx-loader (prepare, map, bind, TLS, hooks, crash handler)"]
    Loader --> Title["Native x86-64 Title Code"]
    Title -->|"OS / memory / files / IoRing / input / audio"| HLE["vx-hle"]
    HLE -->|"Allowed host APIs"| Win["Host Windows"]
    Title -->|"D3D12.X calls"| GPU["vx-gpu"]
    Title -->|"Heap, texture and pager events (hooks)"| GPU
    GPU -->|"Pipeline creation (packed LZ4 blobs)"| Shader["vx-shader + replacement shaders"]
    GPU --> Host["Host Direct3D 12 device + dedicated present queue"]
```

### Loading, imports, and CPU instructions

`vx-loader` prepares a lightly patched copy of the title image (no entry point, import directory, or TLS callbacks), lets Windows map and relocate it, maps companion DLLs the same way, and binds every import itself: `vx-hle::modules` first, then host DLLs allowed by `HostPolicy`, then the title's own DLLs, with unresolved imports routed to generated stubs (`--unimplemented trap|zero`). Before execution begins, `apps/victory` installs build-verified hooks from `vx_game::hooks` (verifying expected prologue bytes before patching).

Because console title code targets Zen 2, the vectored exception handler (`vx-loader/src/crash.rs`, `console_insn.rs`) emulates instructions that non-AMD CPUs may lack (`clzero` loops in a single exception, `monitorx`/`mwaitx`, `clwb` loops, `rdpru`, `rdpid`, SSE4a `extrq`/`insertq`). ReVIve itself targets `x86-64-v3` (AVX2/FMA/BMI1/BMI2/POPCNT/LZCNT) with runtime AVX-512BW fast paths on hot loops, `rustc-hash` (`FxHashMap`), SIMD `xxhash-rust` (XXH3-128 transient checksums), `WaitOnAddress` atomic waits, and stack-allocated `SmallVec` hot range/barrier lists.

---

## Title memory, storage, and GPU resources

On the console, CPU and GPU share unified memory and GPU addresses are CPU addresses. ReVIve follows the title's own memory and texture events rather than polling pages per frame:

- **Graphics heap (`heapfeed.rs`):** The title's graphics heap lives in a single device-local buffer uploaded once; front-end hooks (`apps/victory/src/heap_events.rs`) convert CPU write notifications into queued copy-queue uploads ahead of submission. GPU-only ranges are never read back or overwritten.
- **Placed textures (`texevents.rs`, `texheap.rs`):** Texture views are created, updated, and retired in exact event order inside persistent D3D12 Memory Allocator heaps, with texture-streaming burst pacing to flatten CPU stutter cliffs.
- **Streamed memory (`pager.rs`, `streamed.rs`, `pieces.rs`, `mips.rs`):** Replaces the title's pager with a host arena allocator; streamed mip levels are managed by handle, and `cardmem.rs` / `mips.rs` evict kept textures under VRAM budget pressure.
- **Alias pool (`poolheap.rs`):** Render targets and pass-lifetime resources share a host heap wherever the title aliases physical pages.
- **3-level 64 KiB page-indexed metadata tables (`watch.rs`, `titleviews`):** Hot virtual-address metadata lookups use 3-level 64 KiB page-indexed tables instead of tree/hash scans; remaining non-event title buffers use write-watch dirty tracking (`shadow.rs`).
- **Async storage & decompression (`vx-hle`, `vx-formats`):** DirectStorage archive reads use Windows 11 `IoRing` (falling back to `OVERLAPPED` on older Windows) paired with whole-buffer SIMD `libdeflate` decompression and CRC-32.

---

## Pipelines and shaders

- **Packed LZ4 blob cache (`vx-gpu/src/pipeline/blobs.rs`, `blobs/pack.rs`):** Each host pipeline's `GetCachedBlob` is compressed with LZ4 (`VICBLOB2`, backward-compatible with earlier blobs) and appended into a packed data/index container keyed by a full hash of the host pipeline description. Driver-rejected blobs (after driver or GPU changes) are recompiled and replaced automatically.
- **Start-up warm-up:** While the title is held at its menu, ReVIve warms every known pipeline across parallel workers (up to 24 logical processors during start-up on AMD, capped in gameplay) with an on-screen progress counter (~6.5 minutes on a 16-thread CPU from an empty cache; seconds on warm starts). With `VICTORYX_WARM_FROM_BLOBS=1` (always set by the launcher), cached blobs are also instantiated before play so the driver never stalls mid-world.
- **Shader translation (`vx-shader`) & cache (`shader_cache.rs`):** Console DXBC/DXIL containers with precompiled GFX10 code are lifted to IR, structured, resource-traced, and emitted as host DXIL. Cached entries key on container bytes, translator source BLAKE3, and per-hash rules so edits retranslate only affected shaders.
- **Replacement shaders (`vx-gpu/src/shader_replace.rs`, `runtime/shaders/replace/`):** Hand-written HLSL programs (`<16-hex>.<stage>.hlsl`) compiled by `apps/victory/build.rs` with DXC (for both 1,000,000-slot and 2,097,152-slot descriptor heap layouts, plus `nvidia-od/` variants) alongside `.views` and `.interface` files. Release packages compile these with pinned DXC 1.8.2502 and ship `shader-replace\` beside `revive-runtime.exe`.

---

## Rendering, input, and UI

- **Ray tracing (`rt.rs`, `bvh.rs`):** Translates title BVH builds into native DXR 1.1 acceleration structures (`VICTORYX_RT=0` disables host RT).
- **Upscaling & smooth frame generation (`ffx.rs`, `fsr.rs`, `fsrfg.rs`, `dlss.rs`, `dlssfg.rs`, `host.rs`):** Supports AMD FSR 4 (RX 9000) / FSR 3.1, FSR frame generation, and NVIDIA DLSS (user-supplied DLLs). The swap chain presents on its own dedicated high-priority command queue (`VICTORYX_PRESENT_QUEUE`, on by default), spacing generated and native frames evenly without blocking the game thread behind graphics-queue work.
- **Input (`vx-hle/src/modules/gameinput`):** Remappable keyboard/mouse, XInput/Xbox controllers, native HID driver for PlayStation DualSense and DualShock 4 (adaptive triggers, light bar, haptics over USB and Bluetooth), and `SDL3.dll` for Switch Pro, 8BitDo, and generic gamepads (configured to leave PlayStation pads to native HID).
- **In-game F10 menu & F9 overlay:** F10 writes settings to `%LOCALAPPDATA%\VictoryX\game\data\7952987A\{settings.ini,menu_style.ini}`; F9 shows the performance HUD (presets, nine positions with offsets, size, themes; `hud_*` keys in `menu_style.ini`): FPS, frame time, 1% / 0.1% lows, min/avg/max, a frame-time graph, GPU and CPU load, VRAM (and its pools), RAM, upscaler, frame generation, resolution, pipeline compiles and a clock.

---

## Desktop launcher and MSI installer

- **`revive.exe` (`launcher/`):** Hardware detection (`hw.rs`), profile & switch planning (`profile.rs`), Play page with game poster and **★ Best preset** / **Recommended for my PC**, **Game Settings**, **Fix Problems** (plus anonymized report zip), **First Start**, **Your PC**, **Advanced**, **Help**, and GitHub Release `.msi` self-updates (`update.rs`).
- **`packaging/msi/` (`ReVIve.wixproj`):** Standard per-user WiX Toolset v5 Windows Installer targeting `%LOCALAPPDATA%\Programs\ReVIve` (customizable, remembered across upgrades), creating Desktop and Start Menu shortcuts, registering in Windows Apps & Features, and leaving `%LOCALAPPDATA%\VictoryX` user data untouched across upgrades and uninstalls.
