<div align="center">

# Roadmap

![Status](https://img.shields.io/badge/Phase-Active%20Optimization-FF1A27?style=for-the-badge)
![Evidence](https://img.shields.io/badge/Policy-Measured%20vs%20Targets-F59E0B?style=for-the-badge)

</div>

This roadmap separates **achieved milestones** from **engineering targets**. Targets are development goals, not release promises.

---

## Claim classes

- 🟢 **Confirmed in gameplay:** measured on the reference system (Ryzen 7 7800X3D, RX 9070 XT 16 GB, 32 GB RAM, Windows 11, Series X profile, 3840×2160 output, FSR 4 Quality, ray tracing on).
- 🔵 **Synthetic fixtures:** verified by unit tests or isolated fixtures only.
- 🟡 **Experimental:** behind an opt-in `REVIVE_*` switch, or not validated beyond the reference system.
- ⚪ **Engineering target:** a goal not yet achieved.

---

## Done

### Foundations
- [x] 🟢 Native in-process x86-64 execution: image preparation, import binding, TLS, hooks, crash handler (`vx-loader`, `vx-hle`).
- [x] 🟢 Direct3D 12.X translation onto host Direct3D 12 with hardware ray tracing (`vx-gpu`).
- [x] 🟢 Console shader translation to host DXIL with content-addressed caching (`vx-shader`, `vx-pipeline`).
- [x] 🟢 Xbox Series X and Series S profiles with VRAM-based auto-selection and stream budgeting.

### Event-driven runtime core & performance
- [x] 🟢 Event-driven graphics heap (`heapfeed.rs`), placed texture events (`texevents.rs`), custom pager (`pager.rs`), and split alias-pool heaps (`poolheap.rs`, `REVIVE_ALIAS_HEAP_MAX_MB`).
- [x] 🟢 Hand-written replacement shaders (`runtime/shaders/replace/`) compiled with pinned DXC 1.8.2502, plus 🔵 100%-promoted SM 6.6 root/table sidecars (`.cbvs`/`.srvs`/`.tsrvs`/`.tuavs`) and **AOT DXC Shader Pack** (`VICPACK1` / `shader-pack.bin`, `revive-runtime.exe compile-shader-pack` across `cs_6_6`, `ps_6_6`, `vs_6_6`, `ms_6_6`).
- [x] 🟢 Start-up & offline (`prepare-pipelines`) pipeline warm-up with parallel compilation (~6.4 min cold start on 16 threads, zero in-world compile stalls) and packed LZ4 blob cache (`VICBLOB2`, `blobs/pack.rs`).
- [x] 🟢 Live **AMD FSR Ray Regeneration 1.2.1** (`amd_fidelityfx_denoiser_dx12.dll` on RDNA 4 RX 9000, verified live in gameplay on RX 9070 XT at 2560×1440 FSR Quality 60 FPS with 1-spp reflection passthrough preserving water & translucent reflections).
- [x] 🔵 **NVIDIA DLSS 4 Transformer Ray Reconstruction** (`nvngx_dlssd.dll` Preset D on `v310+`, synthesized virtual reflected-point `SpecularMvec`), **Intel XeSS 3 + XeFG (2×–4×) + XeLL**, DittoSR, MVFG, camera-cut temporal resets (`REVIVE_CAMERA_CUT_RESET`), and **ultrawide output unlock** (`2560x1080`–`7680x2160`).
- [x] 🟢 Smooth frame generation via a dedicated high-priority swap-chain present queue (`REVIVE_PRESENT_QUEUE`): 1% lows raised from ~20 FPS to 28–43 FPS on reference RX 9070 XT (FSR FG 2×).
- [x] 🔵 Subrender worker expansion (`5 → 6..8`, `REVIVE_SUBRENDER_WORKERS`), Dynamic LPT render-phase scheduler, 4-way Phase 1 Lighting split, and 2-way Phase 11 split (`apps/victory/src/subrender.rs`).
- [x] 🔵 Resizable BAR `D3D12_HEAP_TYPE_GPU_UPLOAD` direct buffer objects (`REVIVE_REBAR_OBJECTS` with AVX2 64-byte dirty-line diffing) + opt-in NVIDIA NVAPI CVV (`REVIVE_CVV`), monotonic queue-wait deduplication (`REVIVE_ELIDE_REDUNDANT_QUEUE_WAITS`), hardware depth-twin predication & full-overwrite elision (`REVIVE_TWIN_PREDICATE`, `REVIVE_TWIN_OVERWRITE_SKIP`), cross-block VGPR rematerialization (`REVIVE_CROSS_BLOCK_REMAT`), and native **AMD AGS 6.3.1** device creation (`REVIVE_AMD_AGS`).
- [x] 🟢 3-level 64 KiB page-indexed metadata tables (`watch`/`titleviews`), `WaitOnAddress` atomic waits & render-fence parking (`REVIVE_FENCE_POLL_SLEEP`), `SmallVec` hot paths, `x86-64-v3` / AVX-512 fast paths, `FxHashMap`, `XXH3-128`, Windows 11 `IoRing` DirectStorage (🔵 registered 8 MiB buffers + 2-hit inflate cache admission), `libdeflate`, unordered copy-queue streaming (`REVIVE_PIECES_COPY_UNORDERED`), and adaptive VRAM mip streaming (`REVIVE_VRAM_ADAPTIVE`).
- [x] 🟢 Seven-scene 4K RT benchmark improved from 7–19 FPS (legacy core) to 35.2 FPS (r4) and **38.4 FPS** (r6) with halved worst-case driving/flying frame times.
- [x] 🟡 Native SIMD engine hooks (AVX-512/AVX2 occlusion rasterizer `REVIVE_OCCLUSION_RASTER`, SIMD batch-list fill `REVIVE_BATCH_LIST_FILL`) and Intel CPU fast paths (`REVIVE_NATIVE_CLEARING`, atomic SSE4a `insertq` native SSE2 thunks `REVIVE_PATCH_INSERTQ`, in-place `MWAITX` patching `REVIVE_PATCH_MWAITX`, AVX2 tiling/DSP `REVIVE_INTEL_SIMD`, Arrow Lake hybrid P+E scheduling; wider gameplay validation needed).

### Launcher, input, packaging & CI
- [x] 🟢 Web-UI desktop launcher (`launcher-web/`, Tauri 2 + WebView2, Nordic Slate & Cherry) shipped as `revive.exe`: game artwork, PLAY / CLOSE GAME with Fix it, Warm-up offline pipeline preparation & AOT DXC shader pack builder, graphical key bindings, isolated `%LOCALAPPDATA%\ReVIve\{data,cache,logs,backups,mods,sdk}` folders with safe `VictoryX` migration and foreign `settings.ini` guard, one-click SHA-256-verified vendor SDK & DXC 1.8.2502 installers, one-click NVIDIA `2048 MiB` shader heap + isolated DXCache setup, and anonymized report zip.
- [x] 🟢 DualSense/DualShock 4 native HID (adaptive triggers, light bar, speaker & haptics, capacitive touchpad) coexisting with `SDL3.dll` (Switch Pro, 8BitDo, generic pads).
- [x] 🟢 Standard Windows Installer (`.msi`, WiX Toolset v5) with per-user install, shortcuts, Apps integration, `msiexec` CLI support, and in-launcher GitHub self-updates, plus bundled pinned DXC `1.8.2502` (`dxc.exe`, `dxcompiler.dll`, `dxil.dll`) in release packages.
- [x] 🟢 Automated development pre-releases (`dev-…`) on every merge to `main` (`.github/workflows/release.yml`).
- [x] 🟢 Accelerated CI and release workflows (path-aware PR checks, shader/toolchain/NuGet/third-party caching, fast dry-run packaging, parallel ThinLTO).

---

## In progress and next

### Performance
- [ ] ⚪ **Traversal frame pacing:** further reduce streaming hitches while driving and flying into unloaded areas.

### Compatibility & validation
- [ ] ⚪ **Hardware validation:** broader gameplay testing and reproducible reports on NVIDIA GPUs and Intel CPUs.
- [ ] ⚪ **Reproducible benchmark reports** across diverse hardware configurations ([BENCHMARKING.md](BENCHMARKING.md)).

### Tooling & quality
- [ ] ⚪ **GPU hardware fixtures:** build automated real-GPU rendering regression fixtures for the current runtime core.
- [ ] ⚪ **CI hygiene:** expand `FmtGated` and `ClippyGated` in `.github/ci-exceptions.psd1` beyond `vx-pe` and `vx-pipeline`, and document `unsafe` blocks.

Stable releases stay under manual maintainer approval; third-party binaries are distributed only with their licences and notices ([THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md)).
