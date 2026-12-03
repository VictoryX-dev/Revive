<div align="center">

# V I C T O R Y X

### Xbox Series Compatibility Runtime for Windows

**Native execution. Accurate rendering. Better performance.**

![Rust](https://img.shields.io/badge/Rust-Systems%20Programming-6552FE?style=for-the-badge&logo=rust&logoColor=white)
![Direct3D 12](https://img.shields.io/badge/Graphics-Direct3D%2012-6552FE?style=for-the-badge)
![Windows](https://img.shields.io/badge/Platform-Windows-6552FE?style=for-the-badge)
![Status](https://img.shields.io/badge/Status-Experimental-F59E0B?style=for-the-badge)
![Contributions](https://img.shields.io/badge/Contributions-Welcome-22A06B?style=for-the-badge)

[About](#about-victoryx) · [Progress](#development-progress) · [Performance](#performance) · [Roadmap](#roadmap) · [Contribute](#we-need-your-help)

---

**A community-driven effort to bring Xbox Series runtime compatibility to Windows through native x86-64 execution and Direct3D 12 translation.**

</div>

## About VictoryX

VictoryX is an experimental compatibility runtime written primarily in Rust. Rather than emulating an entire console, it executes compatible x86-64 title code in-process on Windows and translates the required console operating-system, memory and graphics behavior to the host platform.

Our goal is to build a correct, efficient and maintainable runtime that makes effective use of modern PC hardware — without hiding rendering defects or sacrificing accuracy to inflate FPS numbers.

VictoryX is under active development. It is not a general-purpose Xbox emulator, and broad title compatibility has not been established.

> **We're opening the project to the community because independent engineering experience matters.** After days of intensive development, we have a functioning runtime, a substantial regression-test suite and a clear understanding of several remaining bottlenecks. We would love to work with developers who can help solve them.

## Development progress

| Subsystem | Current state |
| :--- | :--- |
| Native x86-64 execution | 🟢 Functional in tested workloads |
| Direct3D 12 translation | 🟢 Functional |
| Xbox Series S profile | 🟢 Playable in internal testing |
| Xbox Series X profile | 🟡 Functional in earlier builds; performance work ongoing |
| Texture streaming | 🟢 Functional, further improvements planned |
| Sparkles and rainbow facial artifacts | 🟢 Largely eliminated in RC3 gameplay tests |
| GPU resource lifetime and synchronization | 🟡 Multiple validated corrections; ongoing work |
| CPU command preparation | 🟡 Major optimization target |
| Shared memory backing | 🟡 Architectural redesign in progress |
| Geometry correctness | 🔴 Intermittent stretched geometry remains |
| Shoreline rendering | 🔴 Distance-dependent corruption remains |
| Traversal frame pacing | 🟡 Improved in some workloads; streaming spikes remain |
| Native ray tracing | 🟡 Experimental; not part of current baseline |
| Cross-vendor compatibility | ⚪ Wider validation needed |

### What we have achieved

- Functional in-process execution and rendering through the host D3D12 device.
- Both Series S and Series X profiles running in internal builds.
- Substantial improvements to texture streaming, descriptor publication and resource state tracking.
- Near-elimination of the previously widespread texture sparkles and rainbow facial corruption in observed RC3 gameplay.
- Fence-aware resource ownership improvements and fixes for several reproducible GPU synchronization defects.
- Improved frame pacing through sliced texture sweeps and reduced redundant resource-retirement work.
- A growing suite of unit tests and synthetic hardware regression fixtures, with independently reviewed changes and reversible experimental switches.

## Performance

The following results come from internal Series S gameplay checkpoints on an AMD test system. They are **not universal compatibility or performance claims**.

### Reference test system

| Component | Configuration |
| :--- | :--- |
| CPU | AMD Ryzen 9 9950X3D |
| GPU | AMD Radeon RX 9070 XT · 16 GB |
| RAM | 32 GB |
| OS | Windows 11 |
| Console profile | Xbox Series S |
| Rendering | FSR Quality · 720p internal → 1080p output |
| Frame Generation / Ray Tracing / Ray Regeneration | Disabled |

### Measured frame-pacing improvements

| Metric | Post-RC3 control | Two pacing fixes enabled | Change |
| :--- | ---: | ---: | ---: |
| P99 frame time | 46.4 ms | 35.1 ms | −24.4% |
| P99.9 frame time | 54.9 ms | 39.0 ms | −29.0% |
| 1% low FPS | 20.0 | 27.0 | +35.0% |
| Texture sweep cost | 9.0 ms | 0.85 ms | −90.6% |
| Longest deferred-release burst | 19.2 ms | 1.5 ms | −92.2% |

The frame metrics represent median heavy-scene measurement windows; the operation timings are reported checkpoint measurements. The runs had similar but not identical workloads. These improvements do not imply an equivalent increase in average FPS.

### Where we stand today

- Approximately **40 FPS without Frame Generation** in representative demanding Series S scenes, with upscaling enabled.
- CPU submission remains a major bottleneck: roughly 22 ms of submitting-thread work in a representative 25.7 ms frame.
- Traversal can still produce substantial frame-time spikes.
- Series X performance and broader hardware compatibility need further validation.

### Engineering targets

| Target | Objective |
| :--- | :--- |
| Series S | 50–60 FPS without Frame Generation |
| Series X | 30–40 FPS without Frame Generation at intended profile settings |
| Frame pacing | Consistent traversal and improved 1% lows |
| Memory | Comfortable operation on 32 GB systems |
| Rendering | Eliminate remaining major graphical corruption |

These are development goals, not achieved results or release promises.

## Architecture

```mermaid
flowchart TD
    A[Compatible x86-64 title code] --> B[VictoryX Runtime]
    B --> C[OS and memory compatibility]
    B --> D[Graphics command translation]
    C --> E[Resource backing and lifetime tracking]
    D --> F[Command preparation and descriptor management]
    E --> G[Host Direct3D 12 device]
    F --> G
    G --> H[Windows PC GPU]
```

*Conceptual overview, not an exhaustive implementation diagram.*

The runtime brings together console API compatibility, virtual memory mappings, GPU resource management, command translation, texture streaming and host synchronization. The launcher manages runtime configuration and console profiles.

## Roadmap

### Phase 1 — Runtime foundations

- [x] Functional native execution in tested workloads
- [x] D3D12 graphics translation
- [x] Series S and Series X profiles in internal builds
- [x] Texture streaming and basic resource management
- [x] Automated regression-test infrastructure

### Phase 2 — Correctness and stability

- [x] Major sparkle and facial texture corruption improvements
- [x] Initial resource ownership and synchronization corrections
- [x] Validated texture-sweep and retirement pacing improvements
- [ ] Resolve remaining stretched geometry
- [ ] Resolve distance-dependent black shoreline rendering
- [ ] Eliminate remaining intermittent resource and rendering defects

### Phase 3 — Performance architecture

- [ ] Replace overlapping memory copies with safe shared backing
- [ ] Reduce serial CPU preparation and submission work
- [ ] Improve parallel command preparation
- [ ] Reduce redundant write-watch and copy processing
- [ ] Improve physical RAM and VRAM efficiency
- [ ] Resolve traversal-related frame-time spikes

### Phase 4 — Broader compatibility

- [ ] Validate across AMD, NVIDIA and Intel hardware
- [ ] Improve Series X performance
- [ ] Improve experimental ray-tracing compatibility
- [ ] Document supported configurations and reproducible benchmarks
- [ ] Establish a stable community release process

## We need your help

VictoryX is at a point where fresh perspectives could make a real difference. You do not need to understand the entire runtime to contribute.

| If you know… | You can help with… |
| :--- | :--- |
| **Rust / systems programming** | Hot-path optimization, safe concurrency, allocation and data structures |
| **Direct3D 12 / graphics programming** | Resource states, barriers, descriptors, command lists and pipeline correctness |
| **Virtual memory / GPU memory** | Shared backing, aliasing, residency and lifetime management |
| **CPU performance engineering** | Critical-path profiling, parallel preparation and eliminating redundant copies |
| **Rendering / shader systems** | Geometry corruption, depth sampling and material rendering |
| **GPU profiling** | Identifying bottlenecks, measuring synchronization costs and frame pacing |
| **Testing / CI** | Synthetic reproductions, hardware regression fixtures and build tooling |
| **Technical documentation** | Architecture explanations, contributor guides and reproducible benchmarks |

### High-impact engineering challenges

#### 01 — CPU submission architecture

The submitting thread is a major constraint. We need to eliminate unnecessary work, improve parallel preparation and reduce repeated memory processing. An internal audit found substantial duplicated page copying across overlapping windows.

#### 02 — Memory backing and resource identity

Overlapping backing allocations consume memory and require redundant refreshes. A shared page-store design is under development. Contributions that preserve addressing, submission ordering and GPU lifetime correctness while reducing duplication are particularly welcome.

#### 03 — Geometry corruption

Some objects intermittently render with stretched or expanding polygons. Candidate causes include stale draw inputs, reused command lists, indirect arguments, aliasing and memory ordering. We need reproducible evidence connecting an affected rendering path to a targeted correction.

#### 04 — Shoreline rendering

Certain shoreline surfaces appear correct at a distance and become black when approached. Depth sampling, material bindings and distance-dependent rendering paths are under investigation. A candidate depth-state correction exists but has not yet been validated in gameplay.

#### 05 — Traversal and streaming

Steady-state frame pacing has improved, but moving through new areas remains expensive. We need improvements that reduce streaming stalls without introducing visible texture delays or degrading image quality.

## Contributing

1. Open an issue or discussion describing the problem or proposed approach.
2. Coordinate substantial architectural changes before duplicating existing work.
3. Create a focused branch and keep unrelated changes separate.
4. Include a synthetic reproduction, regression test or reproducible performance measurement where applicable.
5. Submit a pull request explaining the change, its risks and how it was validated.

We welcome competing architectural ideas. Existing implementation choices are not sacred, but correctness and reproducibility are essential.

### Engineering principles

- **Correctness first:** no unsafe resource lifetime shortcuts or silently skipped rendering work.
- **Measure real improvements:** distinguish gameplay benchmarks from synthetic tests and estimates.
- **Keep experiments reversible:** use documented switches or isolated branches for risky changes.
- **Respect resource ownership:** preserve synchronization and submission semantics.
- **Keep contributions reviewable:** explain why the change works, not just what changed.

## Building and testing

Public build instructions and dependency requirements will be documented after the source publication audit. Do not assume that internal development packages or test environments are suitable for public distribution.

Synthetic tests and independently reproducible fixtures are especially valuable. Do not attach proprietary title data to reports or tests.

## Legal and project scope

VictoryX is an independent, unofficial software research project. It is not affiliated with, endorsed by or sponsored by Microsoft, Xbox, Rockstar Games or Take-Two Interactive.

The project is intended to publish independently distributable runtime source code and synthetic test materials only. Do not submit proprietary game files, console firmware, SDK materials, copyrighted shader binaries, encryption keys or other unauthorized content, including through issues, discussions and pull requests.

Users and contributors are responsible for complying with applicable laws and licensing terms. A disclaimer does not grant rights to third-party material.

Source licensing will be established after the ownership and dependency audit; consult the repository's license before redistribution.

---

<div align="center">

### Built with ambition. Improved through collaboration.

VictoryX has come a long way, but the most important work is still ahead.

**If you can help us make it faster, more accurate or more stable, we'd love to hear from you.**

⭐ Star the project · 💬 Join the discussion · 🛠️ Contribute

**VICTORYX**

</div>
