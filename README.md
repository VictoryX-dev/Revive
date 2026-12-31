<div align="center">

<img src="assets/revive-banner.jpg" alt="Project ReVIve — Xbox Series Compatibility Runtime for Windows" width="920" />

# Project ReVIve

### Xbox Series Compatibility Runtime for Windows

**Native execution. Accurate rendering. Modern performance.**

![Rust](https://img.shields.io/badge/Rust-1.98.1%20(Edition%202024)-F42A42?style=for-the-badge&logo=rust&logoColor=white)
![Direct3D 12](https://img.shields.io/badge/Graphics-Direct3D%2012-F42A42?style=for-the-badge)
![Windows](https://img.shields.io/badge/Platform-Windows%20x64-F42A42?style=for-the-badge)
![Status](https://img.shields.io/badge/Status-Experimental-F59E0B?style=for-the-badge)
![Contributions](https://img.shields.io/badge/Contributions-Welcome-22A06B?style=for-the-badge)

[![GitHub stars](https://img.shields.io/github/stars/VictoryX-dev/Revive?style=for-the-badge&logo=github&color=F42A42)](https://github.com/VictoryX-dev/Revive/stargazers)
[![Releases](https://img.shields.io/github/v/release/VictoryX-dev/Revive?include_prereleases&style=for-the-badge&logo=github&color=F42A42)](https://github.com/VictoryX-dev/Revive/releases)
[![Fluxer](https://img.shields.io/badge/Fluxer-Join%20the%20ReVIve%20community-F42A42?style=for-the-badge)](https://fluxer.gg/csjrY4Ex)
[![Telegram](https://img.shields.io/badge/Telegram-Join%20the%20ReVIve%20channel-F42A42?style=for-the-badge&logo=telegram&logoColor=white)](https://t.me/victoryx_updates)

### Join the community & get new builds first: **[Fluxer (`fluxer.gg/csjrY4Ex`)](https://fluxer.gg/csjrY4Ex)** · **[Telegram (`t.me/victoryx_updates`)](https://t.me/victoryx_updates)**

[About](#about-revive) · [Install](#install-and-update) · [What's New](#whats-new) · [Progress](#development-progress) · [Performance](#performance) · [Architecture](#architecture) · [Roadmap](#roadmap) · [Documentation](#documentation) · [Contribute](#we-need-your-help) · [Licence](#licence)

---

**A community-driven effort to bring Xbox Series runtime compatibility to Windows through native x86-64 execution and Direct3D 12 translation.**

</div>

## About ReVIve

**Project ReVIve** (formerly **VictoryX**) is an experimental compatibility runtime written primarily in Rust. Rather than emulating an entire console, it executes compatible x86-64 title code natively in-process on Windows and translates the required console operating-system, memory, storage, input, audio and Direct3D 12.X graphics behaviour directly onto the host PC.

Our goal is a **correct, fast and maintainable** runtime that makes effective use of modern PC hardware — without hiding rendering defects or cutting correctness corners to inflate FPS numbers.

ReVIve is under active development. It is not a general-purpose Xbox emulator, and broad title compatibility has not been established.

## What's new

> **New launcher (`revive.exe`), Nordic Slate & Cherry:** the launcher in the releases is now the web-UI launcher (`launcher-web/`, Tauri 2 + WebView2), built on the same Rust logic as before, so it writes the same `launcher.toml`, start options and files.
> - **Pages:** Play, Warm-up, Mods, Settings, **Key bindings**, Tools, Help & about (keys 1–7), plus a search over every setting and action (**Ctrl+K**).
> - **Launch bar:** **PLAY / CLOSE GAME** (F5). When the game can't start, it says why in plain words and offers **Fix it**.
> - **Your game's own artwork:** the Play page shows the game's banner and icon, and a blurred, darkened copy behind the page. They are read at run time from your own game folder (`MicrosoftGame.Config`); ReVIve ships no game art.
> - **Key bindings:** a graphical editor for `controls.ini`, with an on-screen keyboard and mouse. Click a slot and press a key or mouse button. Conflicts can be swapped or kept, and there are Classic PC / Modern PC / Custom profiles. A **Mouse & sensitivity** tab has look and aiming speed, invert, mouse camera mode, keyboard driving and a live preview.
> - **Also in the launcher:** Warm-up offline pipeline preparation (`prepare-pipelines`) and one-click **AOT DXC Shader Pack** (`shader-pack.bin`) builder, one-click SHA-256-verified vendor SDK & DXC `1.8.2502` installers (`Settings → Upscaling & frames` / `Warm-up`: NVIDIA DLSS 4, Intel XeSS 3, AMD FidelityFX 2.4.0, AMD AGS 6.3.1, Microsoft D3D12 Agility SDK 1.620.2, SDL3 3.4.22, DXC 1.8.2502), one-click NVIDIA `2048 MiB` shader heap + isolated unlimited DXCache setup (`--isolate-dxcache`), mods on/off and drag & drop (`%LOCALAPPDATA%\ReVIve\mods`), automatic save backups before every launch (`%LOCALAPPDATA%\ReVIve\backups`), settings export/import, run history and a log viewer (`%LOCALAPPDATA%\ReVIve\logs`), and an anonymized crash report zip.
> - **Looks:** a slate canvas, Alizarin Cherry accents and frosted glass panels, with the emblem in the sidebar. Animations pause while the game runs, so the launcher costs nothing in game.
> - **Older installs:** a `victoryx.exe` left in the install folder now opens the new launcher too.
> - **Requirement:** the launcher needs the Microsoft Edge WebView2 runtime. It is built into Windows 11; if it is missing, the launcher says so and links to Microsoft's download page.
> - **The egui launcher** (`launcher/`) stays in the source as a fallback but is no longer shipped.

> **Modern performance HUD and F10 menu:** the F9 HUD has a new look in the same Nordic Slate & Cherry palette.
> - **HUD:** a large frame-rate figure, a thin frame-time line graph that marks hitches, paired figures in two columns (1% / 0.1% lows, CPU / GPU), slim VRAM and RAM bars, and a single warning line only when something needs attention. Text is flat on dark slate panels, so it stays readable over bright scenes.
> - 🔵 **Faster:** the HUD panel is painted about three times faster than before (standard preset at 1080p: 2.8 ms → 1.0 ms per redraw).
> - **F10 menu:** the emblem, glass cards and a description pane for the selected option.
> - **Unchanged:** every preset, position, scale and theme option still works, and the game's own image is not touched.

> **Fewer streaming hitches:** 🟢 texture and buffer uploads on the copy queue no longer wait behind the host queues' work by default (`REVIVE_PIECES_COPY_UNORDERED=0` restores the ordering). In A/B runs on the reference system this gave 8–12% higher average frame rates and cut the total hitch time of the benchmark route from about 3.6 s to 0.6 s.

> **Native ray-traced reflection denoisers, XeSS 3, ultrawide & AOT DXC shader packs:**
> - 🟢 **AMD FSR Ray Regeneration 1.2.1:** Native `amd_fidelityfx_denoiser_dx12.dll` (FidelityFX SDK 2.4.0, `ray_regeneration` / `REVIVE_FSR_RR`) on AMD Radeon RX 9000 (RDNA 4) GPUs, bypassing the console spatial/temporal reflection pre-blur with 1-spp specular passthrough (`REVIVE_RR_BYPASS_DENOISER`) while preserving water and translucent reflections — verified live in gameplay on RX 9070 XT at 2560×1440 FSR Quality (60 FPS).
> - 🔵 **NVIDIA DLSS 4 Transformer Ray Reconstruction:** Native `nvngx_dlssd.dll` (**Preset E** by default on `v310+`, `ray_reconstruction` / `REVIVE_RR`) with synthesized virtual reflected-point `SpecularMvec` (`RG16_FLOAT`) and tracked specular hit distances across all reflection trace variants.
> - **Upscalers & frame generation:** AMD FSR 4 (RX 9000) / FSR 3.1 + FSR FG, NVIDIA DLSS SR + DLSS FG (2×–6× with MFG unlocker), Intel **XeSS 3** Super Resolution + **XeFG** (2×–4×) + **XeLL** (`REVIVE_XESS_PATH`), DittoSR, MVFG, camera-cut temporal resets (`REVIVE_CAMERA_CUT_RESET`), and **ultrawide output unlock** (`2560x1080`, `3440x1440`, `3840x1600`, `3840x1080`, `5120x1440`, `5120x2160`, `7680x2160`) with centered/edge HUD placement & scale and live EV exposure offset.
> - 🔵 **AOT DXC Shader Pack (`VICPACK1` / `shader-pack.bin`):** Structured SM 6.6 HLSL ahead-of-time transpiler across `cs_6_6`, `ps_6_6`, `vs_6_6`, and `ms_6_6` (`revive-runtime.exe compile-shader-pack`, `REVIVE_SHADER_PACK`) with LZ4 + BLAKE3 verification, Warm-up one-click compilation, and bundled/one-click pinned DXC `1.8.2502` (`dxc.exe` + `dxcompiler.dll` + `dxil.dll`), alongside 100%-promoted SM 6.6 console-exact HLSL replacements (`.cbvs`/`.srvs`/`.tsrvs`/`.tuavs` sidecars).

> **VictoryX is now Project ReVIve (isolated `%LOCALAPPDATA%\ReVIve` folders):** new name, logo and look across the launcher (`revive.exe`), the runtime (`revive-runtime.exe`), the installer (`ReVIve-AMD-….msi`) and the in-game menus. User data and caches now live in isolated **`%LOCALAPPDATA%\ReVIve\data`** (`REVIVE_DATA_DIR`), **`%LOCALAPPDATA%\ReVIve\cache`** (`REVIVE_CACHE_DIR`), **`%LOCALAPPDATA%\ReVIve\logs`**, **`%LOCALAPPDATA%\ReVIve\backups`**, **`%LOCALAPPDATA%\ReVIve\mods`**, and **`%LOCALAPPDATA%\ReVIve\sdk\{dlss,xess,fidelityfx,ags,dxc}`** folders so other forks never overwrite `settings.ini` or contaminate caches. On first startup, ReVIve performs a safe one-way migration from `%LOCALAPPDATA%\VictoryX` (moving any ReVIve-only `revive-cache`, copying `saves\` & `storage\`, upgrading `launcher.toml`, and automatically backing up unstamped foreign/copied `settings.ini` files to `settings.before-revive.bak` before seeding clean per-GPU defaults stamped `; Project ReVIve settings (schema = 1)`). Legacy `VICTORYX_*` environment variables fall back automatically to `REVIVE_*`, and installing the ReVIve `.msi` upgrades an installed VictoryX in place.

> **New performance HUD (F9):** the in-game panel rebuilt in the same black-and-red look, with presets (minimal, compact, standard, detailed, benchmark, custom; Shift+F9 cycles them), nine screen positions with offset and scale, themes, a frame-time bar graph that marks hitches, hitches per minute, frame-pacing quality, memory changes over the last minute and warning badges (VRAM near budget, pipelines compiling). Every option is in F10 and in the launcher's Game settings.

> **Smooth frame generation:** The swap chain now presents on its own dedicated high-priority queue (`REVIVE_PRESENT_QUEUE`, on by default), pacing generated and native frames evenly (~10 ms apart at 2× instead of alternating ~20 ms and 6–9 ms) without blocking the game thread. On the reference RX 9070 XT (FSR FG 2×, 7-scene benchmark), 1% lows jumped from **~20 FPS to 28–43 FPS**.

> **Standard Windows Installer (`.msi`) & automatic builds:** Releases now ship as a native Windows Installer (**`ReVIve-AMD-….msi`**) alongside a portable ZIP. Every merge to `main` publishes a `dev-…` pre-release automatically on [Releases](https://github.com/VictoryX-dev/Revive/releases), and the launcher's **Update** button downloads and installs newer `.msi` builds in place.

> **Under-the-hood runtime upgrades:**
> - **Subrender Dynamic LPT scheduler & recording workers:** Expands recording threads (`5 → 6..8`, `REVIVE_SUBRENDER_WORKERS`) with a Dynamic LPT render-phase scheduler, 4-way Phase 1 Lighting split, and 2-way Phase 11 split (`REVIVE_PHASE_SPLIT`).
> - **Native SIMD engine hooks & Intel CPU fast paths:** Bit-exact AVX-512 / AVX2 software occlusion tile rasterizer (`REVIVE_OCCLUSION_RASTER`), unmasked SIMD batch-list sentinel fills (`REVIVE_BATCH_LIST_FILL`), native large-object `CLZERO` clearing on non-`CLZERO` CPUs (`REVIVE_NATIVE_CLEARING`), atomic SSE4a `insertq` native SSE2 JIT thunks (`REVIVE_PATCH_INSERTQ`), atomic `MONITORX`/`MWAITX` in-place patching (`REVIVE_PATCH_MWAITX`), AVX2 texture tiling/detiling & DSP convolution (`REVIVE_INTEL_SIMD`), and `WaitOnAddress` render-fence parking (`REVIVE_FENCE_POLL_SLEEP`).
> - **Resizable BAR, D3D12 coalescing & VRAM stability:** Direct CPU-mapped `D3D12_HEAP_TYPE_GPU_UPLOAD` buffer objects (`REVIVE_REBAR_OBJECTS` with AVX2 64-byte dirty-line diffing on `>= 11 GiB` discrete GPUs) + opt-in NVIDIA NVAPI CVV (`REVIVE_CVV`), monotonic queue-wait deduplication & prelude folding (`REVIVE_ELIDE_REDUNDANT_QUEUE_WAITS`), hardware depth-twin predication & full-overwrite elision (`REVIVE_TWIN_PREDICATE`, `REVIVE_TWIN_OVERWRITE_SKIP`), split placed alias-pool heaps (`REVIVE_ALIAS_HEAP_MAX_MB`), adaptive distance-band VRAM mip streaming (`REVIVE_VRAM_ADAPTIVE`), cross-block VGPR rematerialization (`REVIVE_CROSS_BLOCK_REMAT`), and native **AMD AGS 6.3.1** device creation (`REVIVE_AMD_AGS`).
> - **Packed LZ4 pipeline blob cache & AOT shader packs:** Cached PSO blobs are LZ4-compressed (`VICBLOB2`) in an append-only data/index pack container (`blobs/pack.rs`), paired with offline `prepare-pipelines` and `VICPACK1` AOT DXC shader packs (`shader-pack.bin`).
> - **Registered Windows 11 `IoRing` DirectStorage & `libdeflate`:** Concurrent archive reads use registered 8 MiB `IoRing` worker buffers (`REVIVE_DSTORAGE_IORING_REG`, `OVERLAPPED` fallback), a 2-hit `ZLIB` inflate cache admission filter (`REVIVE_INFLATE_ADMISSION`), and SIMD `libdeflate` decompression and CRC-32.
> - **Input:** keyboard and mouse with a graphical key-binding editor in the launcher, and DualSense adaptive triggers, light bar and haptics coexisting cleanly with `SDL3.dll` for Switch Pro, 8BitDo and generic gamepads.

### How we label claims

| Class | Badge | Meaning |
| :--- | :---: | :--- |
| **Confirmed in gameplay** | 🟢 | Measured in actual gameplay on the reference hardware described below. |
| **Synthetic fixtures** | 🔵 | Verified by unit tests or isolated fixtures, without gameplay confirmation. |
| **Experimental** | 🟡 | Behind an opt-in `REVIVE_*` switch, or not yet validated beyond the reference system. |
| **Engineering targets** | ⚪ | Goals we are working toward, not achieved results or release promises. |

## Install and update

### System requirements

| Component | Requirement |
| :--- | :--- |
| **OS** | Windows 10 (1909 or later, updated) or Windows 11, x64 |
| **CPU** | x86-64 with **AVX2** (`x86-64-v3`) |
| **GPU** | Direct3D 12 with **Shader Model 6.6** and **mesh shaders** (DXR 1.1 for ray tracing) |
| **RAM** | 16 GB minimum (with SSD page file enabled); **32 GB** recommended |
| **VRAM** | 16 GB+ for Series X profile; 8–12 GB for Series S profile (auto-selected by the launcher) |
| **Storage** | Game dump on an SSD + ~6 GB free on `C:` for `%LOCALAPPDATA%\ReVIve\cache` (saves & settings live in `%LOCALAPPDATA%\ReVIve\data`) |
| **Launcher** | Microsoft Edge WebView2 runtime (built into Windows 11; on Windows 10 the launcher links to the download if it is missing) |

### Install steps

1. **Download** the newest **`ReVIve-AMD-….msi`** from [Releases](https://github.com/VictoryX-dev/Revive/releases) (the portable `.zip` beside it contains the exact same build if you prefer extracting by hand).
2. **Run the `.msi` installer.** ReVIve installs per-user into `%LOCALAPPDATA%\Programs\ReVIve` (you can choose any folder) with **no administrator rights required**, creates **Desktop and Start Menu shortcuts**, and registers cleanly in Windows Apps & Features. Because installers are not code-signed, if Windows SmartScreen warns, choose *More info* → *Run anyway*.
   - For scripted/unattended installs, standard Windows Installer flags work out of the box (e.g. `msiexec /i ReVIve-AMD-….msi /qn INSTALLFOLDER="D:\Games\ReVIve"`).
3. **Launch ReVIve** from the Desktop or Start Menu shortcut. On the first start, the walkthrough asks for your dump's main executable, then press **PLAY** (or F5). The first start compiles every pipeline up front (about 6–15 minutes with an on-screen progress counter; ~6.5 min on a 16-thread CPU) so gameplay has zero shader-compile stutters. Subsequent starts take seconds.

### Automatic updates & uninstall

- **In-launcher updates:** On startup, the launcher checks GitHub Releases for a newer `.msi` build. When one is available, **Install update** appears in the top bar and in the sidebar status panel: one click downloads the `.msi`, closes the launcher, runs Windows Installer in place (preserving your chosen install folder, settings, saves and shader cache), and reopens ReVIve automatically.
- **Clean uninstall:** Open **Windows Settings → Apps → Installed apps → ReVIve → Uninstall** (or run `msiexec /x`). Program files and shortcuts are removed cleanly; your saves, settings, logs and shader cache in `%LOCALAPPDATA%\ReVIve` are kept for future installs unless you delete that folder yourself.

> **Note:** Saves from builds before `2026.12.06-r4` do not load in the current runtime core.

## Development progress

| Subsystem | Current state |
| :--- | :--- |
| Native x86-64 execution | 🟢 Functional in tested workloads (`x86-64-v3`, AVX-512BW fast paths) |
| Direct3D 12 translation | 🟢 Functional, hardware ray tracing (DXR 1.1) included |
| Xbox Series X & Series S profiles | 🟢 Both run; launcher selects profile and stream budget by VRAM |
| Pipeline compilation & cache | 🟢 Start-up & offline (`prepare-pipelines`) warm-up, packed LZ4 blob container (`VICBLOB2`), zero in-world compile stalls; 🔵 AOT DXC shader pack (`VICPACK1` / `shader-pack.bin`) & 100%-promoted SM 6.6 HLSL replacements |
| Upscaling, denoisers & frame generation | 🟢 AMD FSR 4 (RX 9000) / FSR 3.1, live **AMD FSR Ray Regeneration 1.2.1** (RX 9000), smooth FG on a dedicated present queue; 🔵 NVIDIA DLSS SR/FG & **DLSS 4 Transformer Ray Reconstruction** (Preset E), Intel **XeSS 3 + XeFG (2×–4×) + XeLL**, DittoSR, MVFG (one-click SHA-256 SDK installers) |
| Engine hooks, ReBAR & GPU optimization | 🔵 Subrender Dynamic LPT scheduler (`6..8` workers, 4-way Lighting & 2-way Phase 11 splits), ReBAR `GPU_UPLOAD` (`REVIVE_REBAR_OBJECTS`) & NVAPI CVV, AVX-512/AVX2 occlusion rasterizer, depth-twin predication/overwrite elision, AMD AGS 6.3.1, ultrawide unlock (`2560x1080`–`7680x2160`) |
| Storage & decompression | 🟢 Windows 11 `IoRing` async DirectStorage (`OVERLAPPED` fallback) + SIMD `libdeflate`; 🔵 registered 8 MiB `IoRing` buffers & 2-hit inflate cache admission |
| Installer & updates | 🟢 Native Windows Installer (`.msi`) with shortcuts, Apps integration, `msiexec` CLI support and in-launcher GitHub updates |
| Desktop launcher | 🟢 Web launcher (`revive.exe`): Nordic Slate & Cherry UI, your game's artwork, PLAY / CLOSE GAME with Fix it, Warm-up offline preparation & AOT shader pack builder, one-click vendor SDK & DXC 1.8.2502 installers, graphical key bindings, isolated `%LOCALAPPDATA%\ReVIve` data/cache & `settings.ini` guard |
| In-game UI (F10 & F9) | 🟢 F10 settings menu and customizable F9 performance HUD |
| Input | 🟢 Remappable keyboard & mouse, DualSense/DualShock 4 (USB & Bluetooth, adaptive triggers, light bar, speaker & haptics), Xbox & SDL3 gamepads |
| Traversal frame pacing | 🟡 Improved significantly (`REVIVE_PIECES_COPY_UNORDERED`, adaptive VRAM mip streaming); short hitches remain when streaming into unloaded areas |
| Intel CPUs | 🟡 Native `CLZERO` clearing, atomic SSE4a `insertq` native SSE2 thunks, in-place `MWAITX` patching, AVX2 tiling/DSP SIMD, and Arrow Lake hybrid P+E scheduling implemented; wider gameplay validation needed |
| NVIDIA & Intel GPUs | ⚪ NVIDIA 2048 MiB shader heap + isolated DXCache (`nv-profile`), `SPLIT_MAD`, `CLAMP_INDIRECT`, DLSS 4 RR, and XeSS 3 / XeFG implemented; wider hardware gameplay validation needed |

## Performance

🟢 **Confirmed in gameplay** on the reference system using the automated benchmark harness (`REVIVE_BENCH`, [runtime/docs/benchmark-harness.md](runtime/docs/benchmark-harness.md)): seven fixed scenes (standing, shooting, driving, flying), started through the launcher. Measurements are from one system, not universal guarantees.

### Reference test system

| Component | Configuration |
| :--- | :--- |
| **CPU** | AMD Ryzen 7 7800X3D (8 cores, 16 threads) |
| **GPU** | AMD Radeon RX 9070 XT · 16 GB |
| **RAM** | 32 GB |
| **OS** | Windows 11 |
| **Console profile** | Xbox Series X |
| **Baseline rendering** | 3840×2160 output, FSR 4 Quality, ray tracing on, frame generation off, uncapped |

### Build 2026.12.08-r6 (4K FSR 4 Quality, RT on, FG off — mean of two runs)

| Scene | Average FPS | 1% low FPS |
| :--- | ---: | ---: |
| Spawn, standing (north) | 40.5 | 33.1 |
| Spawn, shooting (north) | 40.5 | 35.3 |
| Spawn, standing (south) | 39.9 | 32.2 |
| Spawn, shooting (south) | 39.3 | 33.6 |
| Driving east | 35.6 | 15.8 |
| Driving west | 35.6 | 22.6 |
| Flying north | 37.6 | 19.8 |
| **All seven** | **38.4** | |

- **Progress vs earlier builds (same scenes, same settings):** `38.4 FPS` in r6 vs `36.1 FPS` in r5 (longest driving/flying frames down from 100–275 ms to 40–90 ms), `35.2 FPS` in r4, and **7–19 FPS** on the pre-r4 runtime core.
- **Smooth frame generation (post-r8 development builds, FSR FG 2×, 7-scene benchmark):** dedicated swap-chain present queue raised 1% lows from **~20 FPS to 28–33 FPS standing**, **17 → 26–29 FPS driving**, and **18 → 37–43 FPS in the city**.
- **Live AMD FSR Ray Regeneration 1.2.1 (`REVIVE_FSR_RR=1`, post-r8 development builds):** verified live in gameplay on the reference RX 9070 XT at 2560×1440 FSR Quality (60 FPS) with 1-spp reflection passthrough bypassing console spatial/temporal pre-blur while preserving water and translucent reflections.
- **First-start pipeline compile:** **6.4 minutes** from an empty cache (~76,000 pipelines) on the 16-thread reference system (down from 14.7 minutes before parallel start-up warming), or prepared ahead of launch via **Warm-up → Prepare now** (`revive-runtime.exe prepare-pipelines`).

### Picture presets at 2560×1440 (warm runs, mean of the seven scenes, FG off baseline)

| Setting | Average FPS | 1% low FPS |
| :--- | ---: | ---: |
| FSR Quality | 49.8 | 33.2 |
| **FSR Ultra Quality + sharpening 0.3 (★ Best preset)** | **48.3** | **31.6** |
| FSR Native AA | 41.3 | 26.3 |

The launcher's **★ Best preset** selects FSR Ultra Quality (DLSS on NVIDIA), sharpening `0.3`, no frame generation, and Reflex on NVIDIA (Anti-Lag 2 stays off on AMD: it lowered frame rates and made streaming hitches bigger) — near-Quality frame rates with a noticeably sharper image.

### Engineering targets

| Target | Objective |
| :--- | :--- |
| **Traversal pacing** | Fewer and shorter streaming hitches while driving and flying |
| **Hardware coverage** | Broader gameplay validation on NVIDIA GPUs and Intel CPUs |
| **Hardware test fixtures** | Automated GPU rendering regression fixtures for the current runtime core |

## Architecture

```mermaid
flowchart TD
    L["revive.exe (Web-UI Desktop Launcher, Tauri 2 + WebView2)"] --> A["Compatible x86-64 Title Code"]
    A --> B["vx-loader (Map, Bind, TLS, Subrender LPT Hooks, SIMD Hooks, Intel Thunks/Patchers)"]
    B --> C["vx-hle (Console OS, Memory, Files, Registered IoRing DirectStorage, Input/SDL3, Audio, F10 Menu)"]
    C --> D["vx-gpu (D3D12.X Translation & AMD AGS 6.3.1)"]
    D --> E["Title Memory Events: Heap Feed, ReBAR GPU_UPLOAD / CVV, Texture Events, Pager, 3-Level Page Tables"]
    D --> F["Pipelines: Packed LZ4 Blob Cache, Offline Prep & VICPACK1 AOT DXC Shader Pack"]
    D --> G["Ray Tracing, FSR 4/3.1 + Ray Regeneration, DLSS 4 + Ray Reconstruction, XeSS 3/XeFG, Present Queue FG, F9 HUD"]
    D --> H["vx-shader (Console Shaders → Host DXIL & SM 6.6 HLSL AOT) + Promoted SM 6.6 Replacement Shaders"]
    E --> I["Host Direct3D 12 Device"]
    F --> I
    G --> I
    H --> I
    I --> J["Windows PC GPU"]
```

No game files are ever stored in this repository. The runtime refuses to write game-derived data inside the source tree (`runtime/crates/vx-core/src/policy.rs`), and CI scans every change for restricted content ([docs/DEVELOPMENT.md](docs/DEVELOPMENT.md)).

The codebase is split into three independent Cargo workspaces plus the WiX MSI project:
- **`runtime/`**: ten `vx-*` library crates and the `victory` front end (`revive-runtime.exe`), plus `shaders/replace/`, `locales/`, and `runtime/docs/`.
- **`launcher-web/`**: the desktop launcher the releases ship as `revive.exe` (Tauri 2, WebView2). It compiles `launcher/`'s logic modules; see [launcher-web/CONTRACT.md](launcher-web/CONTRACT.md).
- **`launcher/`**: the launcher logic both front ends share, and the egui front end (`eframe`/`egui`), kept as a fallback and no longer shipped.
- **`packaging/msi/`**: the WiX Toolset v5 project (`ReVIve.wixproj`) that builds the standard Windows Installer (`.msi`).

*See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full crate map and subsystem breakdown.*

## Roadmap

See [docs/ROADMAP.md](docs/ROADMAP.md) for full details.

- [x] Native execution, Direct3D 12 translation, Series X and Series S profiles
- [x] Event-driven runtime core: heap feed, texture events, pager, replacement shaders
- [x] Start-up pipeline warm-up & packed LZ4 blob cache (zero in-world compile stalls)
- [x] Ray tracing (DXR 1.1), FSR 4 / FSR 3.1, and smooth frame generation on a dedicated present queue
- [x] Windows 11 `IoRing` async DirectStorage, `libdeflate`, `x86-64-v3` / AVX-512BW, 3-level page metadata tables
- [x] Redesigned black/red/white launcher: game poster, Best preset, Recommended for my PC, Fix Problems, report zip
- [x] Native Windows Installer (`.msi`) and automatic in-launcher GitHub updates
- [x] Automated development pre-releases on every merge to `main`
- [x] Web-UI launcher shipped as `revive.exe` (Tauri 2): Nordic Slate & Cherry design, your game's own artwork, graphical key bindings, isolated `%LOCALAPPDATA%\ReVIve` folders, one-click vendor SDK & DXC 1.8.2502 installers
- [x] Modern F9 performance HUD, F10 menu look, and ultrawide output unlock (`2560x1080`–`7680x2160`)
- [x] Live AMD FSR Ray Regeneration 1.2.1 (RDNA 4), NVIDIA DLSS 4 Transformer Ray Reconstruction, and Intel XeSS 3 / XeFG / XeLL
- [x] Offline pipeline preparation (`prepare-pipelines`), AOT DXC shader pack (`VICPACK1` / `shader-pack.bin`), 100%-promoted SM 6.6 HLSL replacements, Subrender Dynamic LPT scheduler (`6..8` workers), ReBAR `GPU_UPLOAD`, and native SIMD/Intel CPU fast paths
- [ ] Fewer traversal streaming hitches (copy-queue ordering off by default is a first step)
- [ ] Validation on NVIDIA GPUs and Intel CPUs
- [ ] Automated GPU hardware regression fixtures

## Documentation

| Document | Contents |
| :--- | :--- |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Crate map, loading, memory/texture events, packed LZ4 pipelines, shaders, present queue |
| [docs/KNOWN_ISSUES.md](docs/KNOWN_ISSUES.md) | Open defects and limitations with evidence classes |
| [docs/ROADMAP.md](docs/ROADMAP.md) | Completed milestones, active work, and engineering targets |
| [docs/BENCHMARKING.md](docs/BENCHMARKING.md) | Benchmark harness (`REVIVE_BENCH`) and measurement rules |
| [docs/RUNTIME_SWITCHES.md](docs/RUNTIME_SWITCHES.md) | Launcher-managed switches and commonly used `REVIVE_*` variables |
| [docs/BUILDING.md](docs/BUILDING.md) | Prerequisites, Cargo profiles, replacement shaders, `.msi`/`.zip` packaging |
| [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) | Contributor workflow, CI checks and caching, restricted-content scanning |
| [launcher/README.md](launcher/README.md) | Desktop launcher architecture, pages, CLI flags, and self-update flow |
| [launcher-web/CONTRACT.md](launcher-web/CONTRACT.md) | Web-UI launcher layout, page modules, Tauri commands, browser preview on mock data |
| [runtime/docs/](runtime/docs/) | Full `REVIVE_*` reference, controls and input, benchmark harness details |
| [CHANGELOG.md](CHANGELOG.md) | Release and milestone history |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to propose changes, run checks, and submit pull requests |
| [SECURITY.md](SECURITY.md) | Private vulnerability reporting policy |
| [CREDITS.md](CREDITS.md) · [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) · [docs/PERMISSIONS.md](docs/PERMISSIONS.md) | Upstream credits, third-party licences/notices, and recorded permissions |
| [docs/GOVERNANCE.md](docs/GOVERNANCE.md) | Branch protection, Actions policy, and release environments |
| [docs/FLUXER.md](docs/FLUXER.md) | Official Fluxer community server blueprint, release webhook automation, and bot |

## We need your help

ReVIve is at a stage where focused contributions make an immediate difference. You do not need to know the entire runtime to contribute.

| If you know… | You can help with… |
| :--- | :--- |
| **Rust / systems programming** | Hot paths, lock-free data structures, allocation and concurrency |
| **Direct3D 12 / graphics programming** | Resource states, barriers, descriptors, pipelines, ray tracing |
| **Streaming & memory** | Texture and geometry streaming, residency, traversal hitches |
| **Rendering / shader systems** | Shader IR translation, replacement HLSL shaders, material fidelity |
| **GPU profiling** | Frame pacing, synchronization bottlenecks, Tracy captures |
| **Hardware testing** | Structured reports from NVIDIA GPUs and Intel CPUs |
| **Testing / CI / tooling** | Regression tests, GPU hardware fixtures, packaging and build speed |
| **Technical documentation** | Architecture notes, contributor guides, reproducible benchmarks |

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) and our [Code of Conduct](CODE_OF_CONDUCT.md) before opening a pull request.

1. Open an issue or discussion describing the problem or proposed approach.
2. Coordinate substantial architectural changes before duplicating existing work.
3. Create a focused branch and keep unrelated changes separate.
4. Include a reproduction, regression test or reproducible measurement where applicable.
5. Submit a pull request explaining the change, its risks, and how it was validated.

### Engineering principles

- **Correctness first:** no unsafe resource lifetime shortcuts or silently skipped rendering work.
- **Measure real improvements:** distinguish gameplay benchmarks from synthetic tests, experimental switches and targets.
- **Keep experiments reversible:** put risky changes behind documented, off-by-default `REVIVE_*` switches.
- **Keep contributions reviewable:** explain *why* the change is sound, not just *what* changed.

## Building and testing

See [docs/BUILDING.md](docs/BUILDING.md) and [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

In short (Windows 10/11 x64 with Rust 1.98.1, Visual Studio C++ Build Tools, DXC, and .NET SDK for `.msi` packaging):

```powershell
# Runtime (revive-runtime.exe + compiled replacement shaders)
cd runtime
cargo build --release --locked -p victory

# Desktop launcher (revive.exe, the one the releases ship; needs the WebView2 runtime, built into Windows 11)
cd ..\launcher-web
cargo build --release --locked

# egui launcher (fallback, not shipped)
cd ..\launcher
cargo build --release --locked
```

The web launcher's pages can also be opened in a normal browser on mock data (`launcher-web/dev/preview.html`, see [launcher-web/CONTRACT.md](launcher-web/CONTRACT.md)).

Run local CI checks before opening a pull request:

```powershell
.\scripts\ci.ps1 -Step fmt
.\scripts\ci.ps1 -Step clippy
.\scripts\ci.ps1 -Step test
.\scripts\ci.ps1 -Step launcher
.\scripts\check-restricted.ps1
```

**Do not attach proprietary title data, binaries, shader caches or console SDK materials to reports or tests.**

## Releases and distribution

- **Development builds (`dev-…`)** are built and published automatically on [Releases](https://github.com/VictoryX-dev/Revive/releases) for every merge to `main` after CI passes, carrying the `.msi` installer, portable `.zip`, diagnostic `.zip`, and SHA-256 checksums.
- **Stable releases (`vX.Y.Z`)** remain under manual maintainer approval after verification.
- Each release ships a **`ReVIve-AMD-….msi`** (standard per-user Windows Installer with Desktop/Start Menu shortcuts, Windows Apps integration, and in-launcher self-updates) and a portable **`.zip`**.
- Release packages include AMD FidelityFX SDK 2.4.0 DLLs (upscaler, frame generation, loader, and Ray Regeneration denoiser), Microsoft D3D12 Agility SDK 1.620.2, SDL3 3.4.22, pinned Microsoft DirectXShaderCompiler 1.8.2502 (`dxc.exe`, `dxcompiler.dll`, `dxil.dll`), the Visual C++ runtime, and the compiled replacement shaders (with promoted SM 6.6 binding sidecars), together with their licences, notices ([THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)), and exact source archive (`source-<commit>.zip`). Optional vendor SDKs not bundled in the installer (NVIDIA DLSS 4, Intel XeSS 3, AMD AGS 6.3.1) can be installed with one click in the launcher (SHA-256 verified). Third-party binaries are never committed to Git.

## Acknowledgements

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its contributors: the runtime is a modified fork of it and several of its forks.
- Every upstream project, fork and developer whose work is in the tree is listed in [CREDITS.md](CREDITS.md) and [NOTICE](NOTICE); licences and notices are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- **[XCL](https://github.com/ivall/xcl)**: builds before `2026.12.06-r4` used XCL's emulation of console-only CPU instructions ([docs/PERMISSIONS.md](docs/PERMISSIONS.md)); the current runtime has its own implementation.
- **AI-assisted engineering:** ReVIve is developed with substantial AI assistance under human direction. AI coding assistants wrote and changed much of the code, tests and documentation; the maintainers set the goals and decide what is merged ([CREDITS.md](CREDITS.md#ai-assisted-engineering)).

## Legal and project scope

ReVIve is an independent, unofficial software research project. It is not affiliated with, endorsed by or sponsored by Microsoft, Xbox or any game publisher.

The project publishes independently distributable runtime source code and synthetic test materials only. Do not submit proprietary game files, console firmware, SDK materials, copyrighted shader binaries, encryption keys or other unauthorized content, including through issues, discussions and pull requests.

Users and contributors are responsible for complying with applicable laws and licensing terms. A disclaimer does not grant rights to third-party material.

## Licence

**ReVIve is licensed under GPL-3.0-or-later.** See [LICENSE](LICENSE) and [NOTICE](NOTICE); upstream credits are in [CREDITS.md](CREDITS.md), third-party licences and notices in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), and recorded permissions in [docs/PERMISSIONS.md](docs/PERMISSIONS.md).

---

<div align="center">

### Built with ambition. Improved through collaboration.

ReVIve has come a long way, but the most important work is still ahead.

**If you can help us make it faster, more accurate or more stable, we'd love to hear from you.**

⭐ Star the project · 💬 Join the discussion · 🛠️ Contribute

**PROJECT REVIVE**

</div>
