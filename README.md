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
[![Fluxer](https://img.shields.io/badge/Fluxer-Join%20the%20ReVIve%20community-F42A42?style=for-the-badge)](https://fluxer.gg/yTRJDFQ7)
[![Telegram](https://img.shields.io/badge/Telegram-Join%20the%20ReVIve%20channel-F42A42?style=for-the-badge&logo=telegram&logoColor=white)](https://t.me/victoryx_updates)

### Join the community & get new builds first: **[Fluxer (`fluxer.gg/yTRJDFQ7`)](https://fluxer.gg/yTRJDFQ7)** · **[Telegram (`t.me/victoryx_updates`)](https://t.me/victoryx_updates)**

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
> - **Also in the launcher:** mods on/off and drag & drop to add one, automatic save backups before every launch, settings export/import, run history and a log viewer, and a crash report zip.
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

> **VictoryX is now Project ReVIve:** new name, logo and look across the launcher (`revive.exe`), the runtime (`revive-runtime.exe`), the installer (`ReVIve-AMD-….msi`) and the in-game menus. Your saves and settings stay shared in `%LOCALAPPDATA%\VictoryX\game\data`, ReVIve isolates its shader and pipeline cache to `%LOCALAPPDATA%\VictoryX\game\revive-cache` so other forks never contaminate it, every `REVIVE_*` switch keeps working, and installing the ReVIve `.msi` upgrades an installed VictoryX in place.

> **New performance HUD (F9):** the in-game panel rebuilt in the same black-and-red look, with presets (minimal, compact, standard, detailed, benchmark, custom; Shift+F9 cycles them), nine screen positions with offset and scale, themes, a frame-time bar graph that marks hitches, hitches per minute, frame-pacing quality, memory changes over the last minute and warning badges (VRAM near budget, pipelines compiling). Every option is in F10 and in the launcher's Game settings.

> **Smooth frame generation:** The swap chain now presents on its own dedicated high-priority queue (`REVIVE_PRESENT_QUEUE`, on by default), pacing generated and native frames evenly (~10 ms apart at 2× instead of alternating ~20 ms and 6–9 ms) without blocking the game thread. On the reference RX 9070 XT (FSR FG 2×, 7-scene benchmark), 1% lows jumped from **~20 FPS to 28–43 FPS**.

> **Standard Windows Installer (`.msi`) & automatic builds:** Releases now ship as a native Windows Installer (**`ReVIve-AMD-….msi`**) alongside a portable ZIP. Every merge to `main` publishes a `dev-…` pre-release automatically on [Releases](https://github.com/VictoryX-dev/Revive/releases), and the launcher's **Update** button downloads and installs newer `.msi` builds in place.

> **Under-the-hood runtime upgrades:**
> - **Packed LZ4 pipeline blob cache:** Cached PSO blobs are LZ4-compressed (`VICBLOB2`) and stored in an append-only data/index pack container (`pack.rs`), cutting cache size and warm-up I/O.
> - **Windows 11 `IoRing` DirectStorage & `libdeflate`:** Concurrent archive reads use Windows 11 `IoRing` (with `OVERLAPPED` fallback) and SIMD `libdeflate` decompression and CRC-32.
> - **Low-overhead GPU & CPU hot paths:** 3-level 64 KiB page-indexed metadata tables (`watch`/`titleviews`), `WaitOnAddress` atomic waits, stack-allocated `SmallVec` range/barrier lists, `x86-64-v3` (AVX2/FMA/BMI2) codegen, AVX-512BW fast paths, `FxHashMap`, `XXH3-128` transient checksums, and texture-streaming pacing improvements.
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
| **Storage** | Game dump on an SSD + ~6 GB free on `C:` for `%LOCALAPPDATA%\VictoryX\game\revive-cache` |
| **Launcher** | Microsoft Edge WebView2 runtime (built into Windows 11; on Windows 10 the launcher links to the download if it is missing) |

### Install steps

1. **Download** the newest **`ReVIve-AMD-….msi`** from [Releases](https://github.com/VictoryX-dev/Revive/releases) (the portable `.zip` beside it contains the exact same build if you prefer extracting by hand).
2. **Run the `.msi` installer.** ReVIve installs per-user into `%LOCALAPPDATA%\Programs\ReVIve` (you can choose any folder) with **no administrator rights required**, creates **Desktop and Start Menu shortcuts**, and registers cleanly in Windows Apps & Features. Because installers are not code-signed, if Windows SmartScreen warns, choose *More info* → *Run anyway*.
   - For scripted/unattended installs, standard Windows Installer flags work out of the box (e.g. `msiexec /i ReVIve-AMD-….msi /qn INSTALLFOLDER="D:\Games\ReVIve"`).
3. **Launch ReVIve** from the Desktop or Start Menu shortcut. On the first start, the walkthrough asks for your dump's main executable, then press **PLAY** (or F5). The first start compiles every pipeline up front (about 6–15 minutes with an on-screen progress counter; ~6.5 min on a 16-thread CPU) so gameplay has zero shader-compile stutters. Subsequent starts take seconds.

### Automatic updates & uninstall

- **In-launcher updates:** On startup, the launcher checks GitHub Releases for a newer `.msi` build. When one is available, **Install update** appears in the top bar and in the sidebar status panel: one click downloads the `.msi`, closes the launcher, runs Windows Installer in place (preserving your chosen install folder, settings, saves and shader cache), and reopens ReVIve automatically.
- **Clean uninstall:** Open **Windows Settings → Apps → Installed apps → ReVIve → Uninstall** (or run `msiexec /x`). Program files and shortcuts are removed cleanly; your saves, settings, logs and shader cache in `%LOCALAPPDATA%\VictoryX` are kept for future installs unless you delete that folder yourself.

> **Note:** Saves from builds before `2026.12.06-r4` do not load in the current runtime core.

## Development progress

| Subsystem | Current state |
| :--- | :--- |
| Native x86-64 execution | 🟢 Functional in tested workloads (`x86-64-v3`, AVX-512BW fast paths) |
| Direct3D 12 translation | 🟢 Functional, hardware ray tracing (DXR 1.1) included |
| Xbox Series X & Series S profiles | 🟢 Both run; launcher selects profile and stream budget by VRAM |
| Pipeline compilation & cache | 🟢 Every pipeline warmed at start-up; packed LZ4 blob container (`VICBLOB2`), zero in-world compile stalls |
| Upscaling & frame generation | 🟢 AMD FSR 4 (RX 9000) / FSR 3.1, smooth FSR frame generation on a dedicated present queue; NVIDIA DLSS on NVIDIA GPUs (DLLs not included) |
| Storage & decompression | 🟢 Windows 11 `IoRing` async DirectStorage (`OVERLAPPED` fallback) + SIMD `libdeflate` |
| Installer & updates | 🟢 Native Windows Installer (`.msi`) with shortcuts, Apps integration, `msiexec` CLI support and in-launcher GitHub updates |
| Desktop launcher | 🟢 Web launcher (`revive.exe`): your game's artwork, PLAY / CLOSE GAME with Fix it, Quality and Performance profiles, Set up for this PC, graphical key bindings, mods, save backups, Fix problems, anonymized report zip, full game settings |
| In-game UI (F10 & F9) | 🟢 F10 settings menu and F9 performance overlay |
| Input | 🟢 Remappable keyboard & mouse, DualSense/DualShock 4 (USB & Bluetooth, adaptive triggers, light bar, haptics), Xbox & SDL3 gamepads |
| Traversal frame pacing | 🟡 Improved significantly; short hitches remain when streaming into unloaded areas |
| Intel CPUs | 🟡 Console AMD-only instructions emulated (`console_insn.rs` / `crash.rs`); wider validation needed |
| NVIDIA & Intel GPUs | ⚪ Wider hardware validation needed |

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
- **First-start pipeline compile:** **6.4 minutes** from an empty cache (~76,000 pipelines) on the 16-thread reference system (down from 14.7 minutes before parallel start-up warming).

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
    L["revive.exe (Desktop Launcher)"] --> A["Compatible x86-64 Title Code"]
    A --> B["vx-loader (Map, Bind, TLS, Hooks, Crash Handler, CPU Insn Emulation)"]
    B --> C["vx-hle (Console OS, Memory, Files, IoRing DirectStorage, Input/SDL3, Audio, F10 Menu)"]
    C --> D["vx-gpu (D3D12.X Translation)"]
    D --> E["Title Memory Events: Heap Feed, Texture Events, Pager, 3-Level Page Tables"]
    D --> F["Pipelines: Packed LZ4 Blob Cache, Start-up Warming"]
    D --> G["Ray Tracing, FSR/DLSS, Dedicated Present Queue FG, F9 Overlay"]
    D --> H["vx-shader (Console Shaders → Host DXIL) + Replacement Shaders"]
    E --> I["Host Direct3D 12 Device"]
    F --> I
    G --> I
    H --> I
    I --> J["Windows PC GPU"]
```

No game files are ever stored in this repository. The runtime refuses to write game-derived data inside the source tree (`runtime/crates/vx-core/src/policy.rs`), and CI scans every change for restricted content ([docs/DEVELOPMENT.md](docs/DEVELOPMENT.md)).

The codebase is split into two independent Cargo workspaces plus the WiX MSI project:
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
- [x] Web-UI launcher shipped as `revive.exe` (Tauri 2): Nordic Slate & Cherry design, your game's own artwork, graphical key bindings
- [x] Modern F9 performance HUD and F10 menu look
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
- Release packages include AMD FidelityFX SDK 2.4.0 DLLs, Microsoft D3D12 Agility SDK 1.620.2, SDL3 3.4.22, the Visual C++ runtime, and the compiled replacement shaders (built with pinned DXC 1.8.2502), together with their licences, notices ([THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)), and exact source archive (`source-<commit>.zip`). Third-party binaries are never committed to Git.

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
