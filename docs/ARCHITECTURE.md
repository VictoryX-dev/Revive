<div align="center">

# Architecture

![Workspace](https://img.shields.io/badge/Workspace-3%20Cargo%20Workspaces%20%2B%20WiX%20MSI-FF1A27?style=for-the-badge)
![Backend](https://img.shields.io/badge/Graphics-Direct3D%2012-FF1A27?style=for-the-badge)

</div>

ReVIve is an in-process compatibility runtime written in Rust (edition 2024, targeting `x86-64-v3`). Compatible title x86-64 code executes natively inside the host Windows process; ReVIve implements the console system APIs it imports and translates its Direct3D 12.X command streams and shaders onto host Direct3D 12.

---

## Repository layout

Three independent Cargo workspaces plus the WiX MSI installer project:

- **`runtime/`**: ten `vx-*` library crates and the front end `apps/victory` (`revive-runtime.exe`; `--version` prints `revive-runtime …`). Also `shaders/replace/` (hand-written HLSL replacement shaders and `.views`/`.interface`/`.cbvs`/`.srvs`/`.tsrvs`/`.tuavs` sidecars), `locales/` (F10 menu translations), and `runtime/docs/` (environment variables, controls, benchmark harness).
- **`launcher-web/`**: the shipped Windows desktop launcher (`revive.exe`, Tauri 2 + WebView2, Nordic Slate & Cherry UI; see [../launcher-web/CONTRACT.md](../launcher-web/CONTRACT.md)). Compiles `launcher/`'s shared Rust logic modules through `#[path]` plus offline preparation (`preparation.rs`) and SHA-256-verified one-click vendor SDK/DXC installers (`sdk_install.rs`).
- **`launcher/`**: the shared Rust launcher core (`hw.rs`, `profile.rs`, `settings.rs`, `problems.rs`, `gamedata.rs`, `saves.rs`, `runs.rs`, `update.rs`) and the fallback `eframe`/`egui` front end (built and tested by CI, not shipped in release packages). Both launcher workspaces compile `runtime/crates/vx-game/src/settings.rs` directly.
- **`packaging/msi/`**: WiX Toolset v5 project (`ReVIve.wixproj`, `Package.wxs`) building the standard per-user Windows Installer (`.msi`).

### Runtime crates (`runtime/crates/*`)

| Crate | Responsibility |
| :--- | :--- |
| `vx-core` | Shared plumbing: isolated paths (`REVIVE_GAME_DIR`, `REVIVE_CACHE_DIR` → `%LOCALAPPDATA%\ReVIve\cache`, `REVIVE_DATA_DIR` → `%LOCALAPPDATA%\ReVIve\data`), legacy `VICTORYX_*` env fallback, the guard that keeps game-derived data out of the source tree (`policy.rs`), logging, i18n |
| `vx-pe` | Read-only analysis of PE32+ images and COFF import libraries |
| `vx-loader` | Prepares, maps and binds the title's image in-process; TLS, detours and hooks, thread start-up, crash handler, emulation of console AMD-only CPU instructions, atomic SSE4a `insertq` native SSE2 JIT thunks (`REVIVE_PATCH_INSERTQ`), and in-place `MONITORX`/`MWAITX` patching (`REVIVE_PATCH_MWAITX`) |
| `vx-hle` | Console system API surface (`modules/`: kernel, xmem, files, DirectStorage with registered Windows 11 `IoRing` worker buffers + 2-hit `ZLIB` inflate cache admission + `OVERLAPPED` fallback, audio/Opus + AVX2 DSP convolution, GameInput with native HID + SDL3, XGameRuntime), F10 settings menu (`settings/`), and benchmark harness (`bench.rs`) |
| `vx-gpu` | D3D12.X objects, AMD AGS 6.3.1 device creation (`REVIVE_AMD_AGS`), command streams, GPU memory (ReBAR `GPU_UPLOAD` + NVAPI CVV, split alias-pool heaps), 3-level 64 KiB page-indexed metadata tables, packed LZ4 pipeline blob cache (`VICBLOB2`), `VICPACK1` AOT shader pack loader, ray tracing (DXR 1.1 + static `PieceToken` BLAS reuse), native RT reflection denoisers (AMD FSR Ray Regeneration 1.2.1 & NVIDIA DLSS 4 Transformer Ray Reconstruction), upscalers & frame generators (FSR 4/3.1, DLSS, XeSS 3/XeFG/XeLL, DittoSR, MVFG) on a dedicated present queue, and F9 HUD |
| `vx-shader` | Xbox shader containers (DXBC/DXIL with precompiled GFX10 code) lifted to IR, structured, optimized (unified SM 6.6 binding promotion, cross-block VGPR rematerialization, diamond branch read hoisting, 1-lane wave atomics), and emitted as host DXIL or structured SM 6.6 HLSL (`hlsl_aot`: `cs_6_6`, `ps_6_6`, `vs_6_6`, `ms_6_6`) |
| `vx-formats` | Platform data formats: AVX2-accelerated tiled texture layouts, BCPack, XMA, SIMD `libdeflate` decompression and CRC-32 |
| `vx-pipeline` | Offline conversion of user game data with a content-addressed cache |
| `vx-game` | Title-specific metadata: containers, build identities, hook tables (subrender scheduler, occlusion rasterizer, batch-list fill, `CLZERO` clearing, camera/HUD hooks), settings table (including ultrawide presets and native denoisers), and patches |
| `vx-tracy` | Tracy profiler instrumentation; compiles to zero-cost no-ops without the `tracy` feature |

Front-end subcommands (`revive-runtime.exe <command>`): `prepare-pipelines`, `compile-shader-pack`, `inspect`, `census`, `lib-exports`, `shader-info`, `translate`, `run`, `config`, `zip-logs`, `nv-profile`, `build-info`.

---

## Execution flow

```mermaid
flowchart TD
    Launcher["revive.exe (launcher-web: Tauri 2 + WebView2, SDK/DXC installers, MSI updates)"] --> Front["revive-runtime.exe run / prepare-pipelines / compile-shader-pack"]
    Front --> Loader["vx-loader (prepare, map, bind, TLS, Subrender LPT & SIMD hooks, Intel thunks)"]
    Loader --> Title["Native x86-64 Title Code"]
    Title -->|"OS / memory / files / Registered IoRing / input / audio"| HLE["vx-hle"]
    HLE -->|"Allowed host APIs"| Win["Host Windows"]
    Title -->|"D3D12.X calls"| GPU["vx-gpu (D3D12 + AMD AGS 6.3.1)"]
    Title -->|"Heap, ReBAR, texture, camera and pager events (hooks)"| GPU
    GPU -->|"Pipeline creation (VICBLOB2 LZ4 blobs + VICPACK1 AOT pack)"| Shader["vx-shader (DXIL + SM 6.6 HLSL AOT) + promoted replacement shaders"]
    GPU --> Host["Host Direct3D 12 device + denoisers/upscalers + dedicated present queue"]
```

### Loading, imports, engine hooks, and CPU instructions

`vx-loader` prepares a lightly patched copy of the title image (no entry point, import directory, or TLS callbacks), lets Windows map and relocate it, maps companion DLLs the same way, and binds every import itself: `vx-hle::modules` first, then host DLLs allowed by `HostPolicy`, then the title's own DLLs, with unresolved imports routed to generated stubs (`--unimplemented trap|zero`). Before execution begins, `apps/victory` installs byte-verified hooks from `vx_game::hooks` (verifying expected code bytes and image BLAKE3 before patching), including:

- **Subrender worker expansion & Dynamic LPT scheduler (`apps/victory/src/subrender.rs`):** Relocates fixed 5-thread engine subrender arrays to expand parallel recording threads (`5 → 6..8`, `REVIVE_SUBRENDER_WORKERS`), pairs them with a Dynamic Longest-Processing-Time (LPT) render-phase scheduler, splits Phase 1 Lighting 4 ways and Phase 11 2 ways (`REVIVE_PHASE_SPLIT`), and boosts critical-path Lighting and RT Phase 78 workers.
- **Native SIMD & synchronization hooks:** Bit-exact AVX-512 / AVX2 software occlusion depth-tile rasterization (`REVIVE_OCCLUSION_RASTER`), unmasked AVX2/SSE2 batch-list sentinel fills (`REVIVE_BATCH_LIST_FILL`), pure arithmetic frame-heap 3× `DIV` elimination (`REVIVE_TTAS_SPINFIX=heap`), `WaitOnAddress` render-fence parking (`REVIVE_FENCE_POLL_SLEEP`), and native large-object clearing on CPUs lacking hardware `CLZERO` (`REVIVE_NATIVE_CLEARING`).

Because console title code targets Zen 2, `vx-loader` (`crash.rs`, `console_insn.rs`, `insn_patch.rs`) eliminates repeat `#UD` VEH traps on Intel CPUs by atomically patching SSE4a immediate `insertq` sites to `RFLAGS`- and unwind-preserving native SSE2 thunks (`REVIVE_PATCH_INSERTQ`) and patching 3-byte `monitorx`/`mwaitx` instructions in place (`REVIVE_PATCH_MWAITX`), with VEH emulation covering remaining console-only opcodes (`clzero`, `clwb`, `rdpru`, `rdpid`, `extrq`) and Core Ultra (Arrow Lake) hybrid P+E CPU Set scheduling + EcoQoS opt-out. ReVIve itself targets `x86-64-v3` (AVX2/FMA/BMI1/BMI2/POPCNT/LZCNT) with runtime AVX-512 fast paths, AVX2 texture tiling/detiling and DSP convolution (`REVIVE_INTEL_SIMD`), `FxHashMap`, SIMD `XXH3-128` transient checksums, `WaitOnAddress` atomic waits, and stack-allocated `SmallVec` range/barrier lists.

---

## Title memory, storage, and GPU resources

On the console, CPU and GPU share unified memory and GPU addresses are CPU addresses. ReVIve follows the title's own memory and texture events rather than polling pages per frame:

- **Graphics heap & Resizable BAR (`heapfeed.rs`, `bufobj.rs`):** The title's graphics heap lives in a single device-local buffer uploaded once; front-end hooks (`apps/victory/src/heap_events.rs`) convert CPU write notifications into queued copy-queue uploads ahead of submission. On discrete `GPU_UPLOAD` GPUs with `>= 11 GiB` VRAM, eligible `<= 512 KiB` CPU-written buffer objects and rings map directly into Resizable BAR CPU-visible VRAM (`REVIVE_REBAR_OBJECTS=auto`) using a host-RAM mirror and AVX2 64-byte dirty-line diffing (with opt-in NVIDIA NVAPI CPU-Visible VRAM fallback via `REVIVE_CVV=1`). GPU-only ranges are never read back or overwritten.
- **Placed textures (`texevents.rs`, `texheap.rs`):** Texture views are created, updated, and retired in exact event order inside persistent D3D12 Memory Allocator heaps (64-way cache-line-sharded lookup tables, `REVIVE_SHARDED_TEX_TABLES`, plus pager-unmap and last-owner eviction), with adaptive distance-band VRAM pressure mip streaming (`REVIVE_VRAM_ADAPTIVE`) and texture-streaming burst pacing.
- **Streamed memory (`pager.rs`, `streamed.rs`, `pieces.rs`, `mips.rs`):** Replaces the title's pager with a host arena allocator; streamed mip levels are managed by handle (`REVIVE_MIPS_READ_POOL` above 16 GiB RAM), and `cardmem.rs` / `mips.rs` evict kept textures under VRAM budget pressure.
- **Alias pool (`poolheap.rs`):** Render targets and pass-lifetime resources share split `<= 512 MiB` (`<= 128 MiB` on NVIDIA cards of up to 12 GB) minimum-growth D3D12 heaps (`REVIVE_ALIAS_HEAP_MAX_MB`, with retired heaps lowered to `D3D12_RESIDENCY_PRIORITY_LOW`) so fragmented WDDM video memory never spills a monolithic multi-gigabyte heap into system RAM.
- **Submission coalescing, depth twins & page tables (`watch.rs`, `titleviews`, `twin_overwrite.rs`):** Hot virtual-address metadata lookups use 3-level 64 KiB page-indexed tables; parallel subrender threads share immutable frame-half `GlobalTables` shadow snapshots (`REVIVE_GLOBAL_TABLE_SHADOW`); internal monotonic queue fence waits and prelude lists coalesce (`REVIVE_ELIDE_REDUNDANT_QUEUE_WAITS`, `REVIVE_FOLD_PRELUDES`); cross-list depth-twin copies are elided via D3D12 hardware predication and full-overwrite analysis (`REVIVE_TWIN_PREDICATE`, `REVIVE_TWIN_OVERWRITE_SKIP`); and native AMD GPU Services 6.3.1 (`REVIVE_AMD_AGS`) creates the host D3D12 device on Radeon adapters when `amd_ags_x64.dll` is present.
- **Async storage & decompression (`vx-hle`, `vx-formats`):** DirectStorage archive reads use Windows 11 `IoRing` with registered 8 MiB per-worker buffers (`REVIVE_DSTORAGE_IORING_REG`, falling back to `OVERLAPPED` on older Windows), a 2-hit `ZLIB` inflate cache admission filter (`REVIVE_INFLATE_ADMISSION`), and whole-buffer SIMD `libdeflate` decompression and CRC-32.

---

## Pipelines and shaders

- **Packed LZ4 blob cache (`vx-gpu/src/pipeline/blobs.rs`, `blobs/pack.rs`):** Each host pipeline's `GetCachedBlob` is compressed with LZ4 (`VICBLOB2`, backward-compatible with earlier blobs) and appended into a packed data/index container keyed by a full hash of the host pipeline description. Driver-rejected blobs (after driver or GPU changes) are recompiled and replaced automatically.
- **Offline preparation & start-up warm-up (`prepare-pipelines`, `REVIVE_HOLD_ALL_PIPELINES`):** **Warm-up → Prepare now** (`revive-runtime.exe prepare-pipelines <exe>`) builds and warms recorded pipelines offline without launching the title. In play, while the title is held at its menu, ReVIve warms listed pipelines across parallel workers with an on-screen progress counter (~6.4 minutes on a 16-thread CPU from an empty cache; seconds on warm starts via `warm-manifest-v1.bin`).
- **AOT DXC Shader Pack (`VICPACK1` / `shader-pack.bin`, `vx-shader/src/emit/hlsl_aot.rs`, `vx-gpu/src/shader_replace/pack.rs`):** `revive-runtime.exe compile-shader-pack` (and Warm-up's one-click **AOT DXC Shader Pack** builder) transpiles the costliest recorded `cs_6_6`, `ps_6_6`, `vs_6_6`, and `ms_6_6` programs to structured SM 6.6 HLSL (with `precise SV_Position` depth invariance for VS/MS), compiles both 1M-slot and 2,097,152-slot descriptor-heap variants with pinned DXC `1.8.2502` (`-HV 2021 -O3 -Gis -WX`), verifies bindings and paired GPU PSO creation, and packs them into an LZ4 + BLAKE3 `VICPACK1` container (`shader-pack.bin`) loaded automatically at startup (`REVIVE_SHADER_PACK`).
- **Shader translation (`vx-shader`) & cache (`shader_cache.rs`):** Console DXBC/DXIL containers with precompiled GFX10 code are lifted to IR, structured, resource-traced (unified SM 6.6 CBV/SRV/table-SRV/table-UAV/sampler promotion, cross-block VGPR rematerialization `REVIVE_CROSS_BLOCK_REMAT`, diamond branch read hoisting `REVIVE_HOIST_BRANCH_READS`, wave-coalesced 1-lane counter atomics `REVIVE_ONE_LANE_ATOMICS`), and emitted as host DXIL. Cached entries key on container bytes, translator identity, and per-hash rules.
- **Replacement shaders (`vx-gpu/src/shader_replace.rs`, `runtime/shaders/replace/`):** Hand-written HLSL programs (`<16-hex>.<stage>.hlsl`) compiled by `apps/victory/build.rs` with DXC (for both 1,000,000-slot and 2,097,152-slot descriptor heap layouts, plus `nvidia-od/` variants) alongside `.views`, `.interface`, and promoted SM 6.6 binding sidecars (`.cbvs`, `.srvs`, `.tsrvs`, `.tuavs`). Release packages compile these with pinned DXC `1.8.2502` and ship both `shader-replace\` and `dxc.exe` / `dxcompiler.dll` / `dxil.dll` beside `revive-runtime.exe`.

---

## Rendering, input, and UI

- **Ray tracing (`rt.rs`, `bvh.rs`):** Translates title BVH builds into native DXR 1.1 acceleration structures (`REVIVE_RT=0` disables host RT), with segregated compacted vs transient RT slabs (`REVIVE_RT_COMPACT_SEGREGATE`) and immutable `PieceToken` Window-A static BLAS build skipping and `BLAS_CACHE` sharing (`REVIVE_RT_STATIC_REUSE`).
- **Native RT reflection denoisers (`native_denoiser/`, `rr.rs`, `draw/denoise_hook.rs`):** Supports live **AMD FidelityFX Ray Regeneration 1.2.1** (`amd_fidelityfx_denoiser_dx12.dll` from SDK 2.4.0 on RDNA 4 RX 9000, `ray_regeneration` / `REVIVE_FSR_RR`) and **NVIDIA DLSS 4 Transformer Ray Reconstruction** (`nvngx_dlssd.dll`, Preset D by default on `v310+`, `ray_reconstruction` / `REVIVE_RR`, with synthesized virtual reflected-point `SpecularMvec`). When either native denoiser is active, `denoise_hook.rs` bypasses the console spatial bilateral filter and 25-tap opaque temporal reflection pre-blur (`REVIVE_RR_BYPASS_DENOISER=1`) with raw 1-spp passthrough while preserving water and translucent reflection resolves via the console stencil predicate.
- **Upscaling, ultrawide & smooth frame generation (`ffx.rs`, `fsr.rs`, `fsrfg.rs`, `dlss.rs`, `dlssfg.rs`, `xess.rs`, `host.rs`):** Supports AMD FSR 4 (RX 9000) / FSR 3.1, FSR frame generation, NVIDIA DLSS Super Resolution & DLSS Frame Generation (2×–6× with MFG unlocker), Intel **XeSS 3** Super Resolution + **XeFG** (2×–4×) + **XeLL** (`REVIVE_XESS_PATH`), DittoSR, and MVFG, with engine-hooked camera-cut temporal resets (`REVIVE_CAMERA_CUT_RESET`) and unlocked ultrawide resolutions (`2560x1080`, `3440x1440`, `3840x1600`, `3840x1080`, `5120x1440`, `5120x2160`, `7680x2160`), centered/edge HUD placement & scale, and live EV exposure offset. The swap chain presents on its own dedicated high-priority command queue (`REVIVE_PRESENT_QUEUE`), spacing generated and native frames evenly without blocking the game thread.
- **Input (`vx-hle/src/modules/gameinput`):** Remappable keyboard/mouse (`controls.ini`, direct 1:1 mouse camera on a dedicated raw-input thread), XInput/Xbox controllers, native HID driver for PlayStation DualSense and DualShock 4 (adaptive triggers, light bar, speaker audio and haptics over USB and Bluetooth, capacitive touchpad), and `SDL3.dll` for Switch Pro, 8BitDo, and generic gamepads (configured to leave PlayStation pads to native HID).
- **In-game F10 menu & F9 overlay:** F10 writes settings to `%LOCALAPPDATA%\ReVIve\data\7952987A\{settings.ini,menu_style.ini}`; F9 shows the customizable performance HUD (presets, nine positions with offsets, size, themes, 20 widgets; `hud_*` keys in `menu_style.ini`): FPS, frame time, 1% / 0.1% lows, min/avg/max, frame-time graph, hitches/min, pacing, GPU and CPU load, VRAM (and pools), RAM, upscaler, frame generation, resolution, pipeline compiles, clock, and session runtime.

---

## Desktop launcher and MSI installer

- **`revive.exe` (`launcher-web/`, sharing `launcher/src/*.rs`):** Tauri 2 + WebView2 Nordic Slate & Cherry desktop launcher with seven pages (`Play`, `Warm-up`, `Mods`, `Settings`, `Key bindings`, `Tools`, `Help & about`). Provides hardware detection (`hw.rs`), profile & switch planning (`profile.rs`), per-vendor stamped `settings.ini` seeding and automatic `settings.before-revive.bak` sanitization of copied/foreign `settings.ini` files, offline `prepare-pipelines` and **AOT DXC Shader Pack** (`shader-pack.bin`) builders, one-click SHA-256-verified vendor SDK & DXC `1.8.2502` installers (into `<runtime_dir>\<subdir>` or `%LOCALAPPDATA%\ReVIve\sdk\{dlss,xess,fidelityfx,ags,dxc}`), one-click NVIDIA `2048 MiB` shader heap + isolated DXCache setup, graphical key bindings, automatic pre-launch save backups (`%LOCALAPPDATA%\ReVIve\backups`), anonymized diagnostic report zips, and GitHub Release `.msi` self-updates (`update.rs`).
- **`packaging/msi/` (`ReVIve.wixproj`):** Standard per-user WiX Toolset v5 Windows Installer targeting `%LOCALAPPDATA%\Programs\ReVIve` (customizable, remembered across upgrades), creating Desktop and Start Menu shortcuts, registering in Windows Apps & Features, and leaving `%LOCALAPPDATA%\ReVIve` user data untouched across upgrades and uninstalls.
