<div align="center">

<img src="assets/victoryx-banner.svg" alt="VictoryX — Xbox Series Compatibility Runtime for Windows" width="920" />

# V I C T O R Y X

### Xbox Series Compatibility Runtime for Windows

**Native execution. Accurate rendering. Better performance.**

![Rust](https://img.shields.io/badge/Rust-Systems%20Programming-E21224?style=for-the-badge&logo=rust&logoColor=white)
![Direct3D 12](https://img.shields.io/badge/Graphics-Direct3D%2012-E21224?style=for-the-badge)
![Windows](https://img.shields.io/badge/Platform-Windows-E21224?style=for-the-badge)
![Status](https://img.shields.io/badge/Status-Experimental-F59E0B?style=for-the-badge)
![Contributions](https://img.shields.io/badge/Contributions-Welcome-22A06B?style=for-the-badge)

[![GitHub stars](https://img.shields.io/github/stars/VictoryX-dev/VictoryX?style=for-the-badge&logo=github&color=E21224)](https://github.com/VictoryX-dev/VictoryX/stargazers)
[![Telegram](https://img.shields.io/badge/Telegram-Join%20the%20VictoryX%20channel-26A5E4?style=for-the-badge&logo=telegram&logoColor=white)](https://t.me/victoryx_updates)

### 📣 Follow development and get new builds first: **[t.me/victoryx_updates](https://t.me/victoryx_updates)**

[About](#about-victoryx) · [Install](#install-and-update) · [Progress](#development-progress) · [Performance](#performance) · [Architecture](#architecture) · [Roadmap](#roadmap) · [Documentation](#documentation) · [Contribute](#we-need-your-help) · [Acknowledgements](#acknowledgements) · [Licence](#licence)

---

**A community-driven effort to bring Xbox Series runtime compatibility to Windows through native x86-64 execution and Direct3D 12 translation.**

</div>

## About VictoryX

VictoryX is an experimental compatibility runtime written primarily in Rust. Rather than emulating an entire console, it executes compatible x86-64 title code in-process on Windows and translates the required console operating-system, memory and graphics behavior to the host platform.

Our goal is to build a correct, efficient and maintainable runtime that makes effective use of modern PC hardware — without hiding rendering defects or sacrificing accuracy to inflate FPS numbers.

VictoryX is under active development. It is not a general-purpose Xbox emulator, and broad title compatibility has not been established.

> **Since build 2026.12.06-r4, VictoryX runs on a new runtime core.** It follows the title's own memory and texture events instead of watching memory page by page, makes every pipeline before play, and replaces a set of the title's shaders with hand-written ones. It is about twice as fast as the previous core on the same scenes, with ray tracing on. Saves from earlier builds do not load in it.

> **New: smooth frame generation** (in the development builds after r8, which the launcher's Update button brings). Generated and real pictures now reach the screen evenly, about 10 ms apart at 2x instead of 20 and 6 ms in turn, and the game's own frames stay even with it on: 1 % lows with FSR frame generation up from about 20 to 28–43 FPS on the reference system.
>
> **New in 2026.12.08-r8:** an **installer** (`VictoryX-…-Setup.exe`: VictoryX with a desktop and Start menu shortcut, no folder to open) and an **Update button in the launcher**, so new builds come from GitHub without downloading them by hand ([how](#install-and-update)). **r7:** DualSense adaptive triggers, light bar and haptics work again; **PLAY GAME** turns into **CLOSE GAME** while the game runs. **r6:** an updated runtime with smoother driving and flying (1 % lows up to twice as high), black in-game phone photos fixed, and a new launcher: a poster of your game with **PLAY GAME**, a one-click **★ Best preset**, **Recommended for my PC**, a **Fix problems** page and a log zip for reports. [Download from Releases](https://github.com/VictoryX-dev/VictoryX/releases/tag/2026.12.08-r8).

### How we label claims

| Class | Badge | Meaning |
| :--- | :---: | :--- |
| **Confirmed in gameplay** | 🟢 | Measured in actual gameplay on the reference hardware described below. |
| **Synthetic fixtures** | 🔵 | Verified by unit tests or isolated fixtures, without gameplay confirmation. |
| **Experimental** | 🟡 | Behind an opt-in `VICTORYX_*` switch, or not yet validated beyond the reference system. |
| **Engineering targets** | ⚪ | Goals we are working toward, not achieved results or release promises. |

## Install and update

1. **Download** the newest `VictoryX-AMD-…-Setup.exe` from [Releases](https://github.com/VictoryX-dev/VictoryX/releases) (the ZIP beside it is the same build, to extract anywhere by hand).
2. **Run it and press Install.** VictoryX is installed for your Windows user into `%LOCALAPPDATA%\Programs\VictoryX` (another folder can be picked), with no administrator rights, and gets a **VictoryX shortcut on the desktop and in the Start menu**. The installer is not code-signed: if Windows SmartScreen warns, choose *More info* > *Run anyway*.
3. **Start VictoryX from the shortcut.** On the first start the guide asks for the game's `game_scarlett_master.exe`; then press **PLAY GAME**. The first start compiles every pipeline (5–15 minutes, a counter at the top of the window): leave it running.

**Updates come through the launcher.** When it opens, the launcher asks GitHub for the newest release. When a newer build is out, **UPDATE TO r…** appears at the foot of the sidebar: one click downloads it, VictoryX closes, updates itself in its folder and opens again. Your settings, saves and shader cache stay. The button works from build 2026.12.08-r8 on; from an older build, install r8 once with its Setup.

**To remove VictoryX:** Windows Settings > Apps > Installed apps > VictoryX > Uninstall. The program and its shortcuts go; your saves, settings and shader cache (`%LOCALAPPDATA%\VictoryX`) stay for a later install unless you tick them too.

## Development progress

| Subsystem | Current state |
| :--- | :--- |
| Native x86-64 execution | 🟢 Functional in tested workloads |
| Direct3D 12 translation | 🟢 Functional, ray tracing included |
| Xbox Series X and Series S profiles | 🟢 Both run; the launcher picks one by video memory |
| Pipeline compilation | 🟢 Every pipeline made at the start, none in the world: no compile stalls after loading |
| Upscaling and frame generation | 🟢 AMD FSR 4 (RX 9000) or FSR 3.1, FSR frame generation with even pacing (every picture shown from the swap chain's own queue); NVIDIA DLSS on NVIDIA cards (its DLLs are not included) |
| Install and updates | 🟢 Setup.exe with desktop and Start menu shortcuts and an uninstaller; the launcher updates itself from GitHub releases |
| Launcher | 🟢 Game poster and PLAY GAME, Best preset, Recommended for my PC, Fix problems page, log zip for reports, every game setting |
| In-game settings (F10) and performance panel (F9) | 🟢 Functional |
| Input | 🟢 Keyboard and mouse (remappable), DualSense over USB and Bluetooth, Xbox controllers |
| Traversal frame pacing | 🟡 Short hitches when moving fast into areas not loaded yet |
| Intel CPUs | 🟡 The title's AMD-only instructions are emulated; not validated |
| NVIDIA and Intel GPUs | ⚪ Wider validation needed |

## Performance

🟢 **Confirmed in gameplay** on the reference system, with the automated benchmark harness (`VICTORYX_BENCH`, [runtime/docs/benchmark-harness.md](runtime/docs/benchmark-harness.md)): seven fixed scenes (standing, shooting, driving, flying), started through the launcher. These are measurements on one system, not universal performance claims.

### Reference test system

| Component | Configuration |
| :--- | :--- |
| CPU | AMD Ryzen 7 7800X3D (8 cores, 16 threads) |
| GPU | AMD Radeon RX 9070 XT · 16 GB |
| RAM | 32 GB |
| OS | Windows 11 |
| Console profile | Xbox Series X |
| Rendering | 3840×2160 output, FSR 4 Quality, ray tracing on, frame generation off, no frame cap |

### Build 2026.12.08-r6 (mean of two runs)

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

Against 2026.12.07-r5, run alternately on the same day: 38.4 against 36.1 FPS, and the longest frames while driving and flying mostly 40–90 ms instead of 100–275 ms.

### Picture settings at 2560×1440 (warm runs, mean of the seven scenes)

| Setting | Average FPS | 1% low FPS |
| :--- | ---: | ---: |
| FSR Quality | 49.8 | 33.2 |
| **FSR Ultra Quality + sharpening 0.3 (Best preset)** | **48.3** | **31.6** |
| FSR Native AA | 41.3 | 26.3 |
| FSR Quality + FSR frame generation 2x (title frames) | 40.5 | 19.0 |

The launcher's **★ Best preset** sets FSR Ultra Quality (DLSS on NVIDIA), sharpening 0.3, no frame generation and Anti-Lag 2 or Reflex: almost Quality's frame rate with a sharper picture.

### Build 2026.12.06-r4 (mean of two runs)

| Scene | Average FPS | 1% low FPS |
| :--- | ---: | ---: |
| Spawn, standing (north) | 37.6 | 29.6 |
| Spawn, shooting (north) | 36.9 | 25.5 |
| Spawn, standing (south) | 38.3 | 33.7 |
| Spawn, shooting (south) | 36.9 | 31.4 |
| Driving east | 31.5 | 16.7 |
| Driving west | 30.9 | 18.6 |
| Flying north | 34.4 | 19.5 |
| **All seven** | **35.2** | |

The previous runtime core (build dev-2026.12.03) ran the same scenes at **7–19 FPS** with ray tracing and 13–22 FPS without.

### Engineering targets

| Target | Objective |
| :--- | :--- |
| Traversal | Fewer and shorter hitches when streaming new areas (1% lows while driving and flying) |
| Hardware | Validation on NVIDIA GPUs and Intel CPUs |
| Releases | Automated packages again (the release workflow needs a source for the compiled replacement shaders) |

## Architecture

```mermaid
flowchart TD
    A["Compatible x86-64 Title Code"] --> B["vx-loader (Map, Bind, TLS, Hooks, Crash Handler)"]
    B --> C["vx-hle (Console OS, Memory, Files, DirectStorage, Input, Audio, F10 Menu)"]
    C --> D["vx-gpu (D3D12.X Translation)"]
    D --> E["Title Memory Events: Heap Feed, Texture Events, Pager"]
    D --> F["Pipelines: Blob Cache, Start-up Warming"]
    D --> G["Ray Tracing, Upscalers, Frame Generation, Overlay"]
    D --> H["vx-shader (Console Shaders to Host DXIL) + Replacement Shaders"]
    E --> I["Host Direct3D 12 Device"]
    F --> I
    G --> I
    H --> I
    I --> J["Windows PC GPU"]
```

No game files are in this repository; the runtime refuses to write game-derived data inside the source tree (`runtime/crates/vx-core/src/policy.rs`), and CI scans every change for restricted content ([docs/DEVELOPMENT.md](docs/DEVELOPMENT.md)).

*High-level overview. See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the crate map and the data flow.*

The runtime lives in the `runtime/` Cargo workspace (ten `vx-*` library crates and the `victory` front end, which builds `victory.exe`), the Windows desktop launcher (`victoryx.exe`) in its own `launcher/` workspace.

## Roadmap

See [docs/ROADMAP.md](docs/ROADMAP.md).

- [x] Native execution, Direct3D 12 translation, Series X and Series S profiles
- [x] New runtime core: memory and texture events, pipeline blob cache, replacement shaders
- [x] Every pipeline made at the start (no compile stalls in the world)
- [x] Ray tracing, FSR 4 / FSR 3.1, frame generation
- [x] Launcher with every game setting, in-game F10 menu and F9 panel
- [x] New launcher: game poster, Best preset, Recommended for my PC, Fix problems, log zip
- [x] Installer with shortcuts, and updates from the launcher
- [x] Frame generation that is actually smooth (even pacing from a present queue of its own)
- [ ] Fewer traversal hitches
- [ ] Validation on NVIDIA GPUs and Intel CPUs
- [x] Automated development pre-releases again (every merge to main, with the Setup)

## Documentation

| Document | Contents |
| :--- | :--- |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Crate map, start-up, memory and texture events, pipelines, shaders |
| [docs/KNOWN_ISSUES.md](docs/KNOWN_ISSUES.md) | Open defects and limitations |
| [docs/ROADMAP.md](docs/ROADMAP.md) | Done, in progress, next |
| [docs/BENCHMARKING.md](docs/BENCHMARKING.md) | The benchmark harness and how to compare builds |
| [docs/RUNTIME_SWITCHES.md](docs/RUNTIME_SWITCHES.md) | The switches the launcher sets, and where every `VICTORYX_*` variable is documented |
| [docs/BUILDING.md](docs/BUILDING.md) | Prerequisites, building `victory.exe` and `victoryx.exe`, the compiled replacement shaders, packaging |
| [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) | Contributor workflow, CI steps and gates, asset-policy checks |
| [runtime/docs/](runtime/docs/) | Environment variables, controls and input, the benchmark harness |
| [CHANGELOG.md](CHANGELOG.md) | Milestone history |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to propose changes, run checks and submit pull requests |
| [SECURITY.md](SECURITY.md) | Private vulnerability reporting policy |
| [CREDITS.md](CREDITS.md) · [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) · [docs/PERMISSIONS.md](docs/PERMISSIONS.md) | Upstream credits, third-party licences and notices, and permissions |
| [docs/GOVERNANCE.md](docs/GOVERNANCE.md) | Repository settings, branch protection and the release environment |

## We need your help

VictoryX is at a point where fresh perspectives can make a real difference. You do not need to understand the entire runtime to contribute.

| If you know… | You can help with… |
| :--- | :--- |
| **Rust / systems programming** | Hot paths, safe concurrency, allocation and data structures |
| **Direct3D 12 / graphics programming** | Resource states, barriers, descriptors, pipelines, ray tracing |
| **Streaming and memory** | Texture and geometry streaming, residency, traversal hitches |
| **Rendering / shader systems** | Shader translation, replacement shaders, material rendering |
| **GPU profiling** | Bottlenecks, synchronization costs and frame pacing |
| **Hardware** | Reports from NVIDIA GPUs and Intel CPUs |
| **Testing / CI** | Reproductions, regression tests and build tooling |
| **Technical documentation** | Architecture explanations, contributor guides and reproducible benchmarks |

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) and our [Code of Conduct](CODE_OF_CONDUCT.md) before opening a pull request.

1. Open an issue or discussion describing the problem or proposed approach.
2. Coordinate substantial architectural changes before duplicating existing work.
3. Create a focused branch and keep unrelated changes separate.
4. Include a reproduction, regression test or reproducible measurement where applicable.
5. Submit a pull request explaining the change, its risks and how it was validated.

### Engineering principles

- **Correctness first:** no unsafe resource lifetime shortcuts or silently skipped rendering work.
- **Measure real improvements:** distinguish gameplay benchmarks from synthetic tests, experimental switches and targets.
- **Keep experiments reversible:** put risky changes behind documented `VICTORYX_*` switches.
- **Keep contributions reviewable:** explain why the change works, not just what changed.

## Building and testing

See [docs/BUILDING.md](docs/BUILDING.md) and [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md). In short: `cargo build --release -p victory` in `runtime/`, `cargo build --release` in `launcher/`; the runtime also needs the compiled replacement shaders (`shader-replace\`), which every release package carries.

**Do not attach proprietary title data, binaries, shader caches or console SDK materials to reports or tests.**

## Releases and distribution

- **Development builds** (`dev-…`) are published automatically on the [Releases](https://github.com/VictoryX-dev/VictoryX/releases) page for every merge to main, with the Setup and the ZIP; the launcher's Update button offers the newest. **Test builds** (`…-r…`) are published by hand.
- **Stable releases** remain under manual maintainer approval after verification.
- Each test build comes as **`VictoryX-…-Setup.exe`** (installs VictoryX for your Windows user, no administrator rights, with a desktop and Start menu shortcut; remove it under Settings > Apps) and as a ZIP to extract anywhere. A release must carry the Setup for the launcher's Update button to offer it ([Install and update](#install-and-update)).
- Release packages include AMD's FidelityFX DLLs, Microsoft's D3D12 Agility SDK runtime and the Visual C++ runtime with their licences and notices ([THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)); each package's `THIRD-PARTY-BINARIES.txt` lists them. They are never committed to the repository ([docs/BUILDING.md](docs/BUILDING.md)).

## Acknowledgements

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its contributors: the runtime is a modified fork of it, and of many of its forks.
- Every upstream project, fork and developer whose work is in the tree is listed in [CREDITS.md](CREDITS.md) and [NOTICE](NOTICE); licences and notices are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- **[XCL](https://github.com/ivall/xcl)**: builds before 2026.12.06-r4 used XCL's emulation of console-only CPU instructions (see [docs/PERMISSIONS.md](docs/PERMISSIONS.md)); the current runtime has its own.
- **AI-assisted engineering:** VictoryX is developed with substantial AI assistance under human direction. AI coding assistants wrote and changed much of the code, the tests and the documentation; the maintainers set the goals and decided what was merged (see [CREDITS.md](CREDITS.md#ai-assisted-engineering)).

## Legal and project scope

VictoryX is an independent, unofficial software research project. It is not affiliated with, endorsed by or sponsored by Microsoft, Xbox or any game publisher.

The project is intended to publish independently distributable runtime source code and synthetic test materials only. Do not submit proprietary game files, console firmware, SDK materials, copyrighted shader binaries, encryption keys or other unauthorized content, including through issues, discussions and pull requests.

Users and contributors are responsible for complying with applicable laws and licensing terms. A disclaimer does not grant rights to third-party material.

## Licence

**VictoryX is licensed under GPL-3.0-or-later.** See [LICENSE](LICENSE) and [NOTICE](NOTICE); upstream credits are in [CREDITS.md](CREDITS.md), third-party licences and notices in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), and the permissions the project relies on in [docs/PERMISSIONS.md](docs/PERMISSIONS.md).

---

<div align="center">

### Built with ambition. Improved through collaboration.

VictoryX has come a long way, but the most important work is still ahead.

**If you can help us make it faster, more accurate or more stable, we'd love to hear from you.**

⭐ Star the project · 💬 Join the discussion · 🛠️ Contribute

**VICTORYX**

</div>
