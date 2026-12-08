<div align="center">

# Roadmap

![Status](https://img.shields.io/badge/Phase-Active%20Optimization-E21224?style=for-the-badge)
![Evidence](https://img.shields.io/badge/Policy-Measured%20vs%20Targets-F59E0B?style=for-the-badge)

</div>

This roadmap separates **achieved milestones** from **engineering targets**. Targets are development goals, not release promises.

---

## Claim classes

- 🟢 **Confirmed in gameplay:** measured on the reference system (Ryzen 7 7800X3D, RX 9070 XT 16 GB, 32 GB RAM, Windows 11, Series X profile, 3840×2160 output, FSR 4 Quality, ray tracing on).
- 🔵 **Synthetic fixtures:** verified by unit tests or isolated fixtures only.
- 🟡 **Experimental:** behind an opt-in `VICTORYX_*` switch, or not validated beyond the reference system.
- ⚪ **Engineering target:** a goal not yet achieved.

---

## Done

### Foundations
- [x] 🟢 Native in-process x86-64 execution: image preparation, import binding, TLS, hooks, crash handler (`vx-loader`, `vx-hle`).
- [x] 🟢 Direct3D 12.X translation onto host Direct3D 12 with hardware ray tracing (`vx-gpu`).
- [x] 🟢 Console shader translation to host DXIL with content-addressed caching (`vx-shader`, `vx-pipeline`).
- [x] 🟢 Xbox Series X and Series S profiles with VRAM-based auto-selection and stream budgeting.

### Event-driven runtime core & performance
- [x] 🟢 Event-driven graphics heap (`heapfeed.rs`), placed texture events (`texevents.rs`), custom pager (`pager.rs`), and alias-pool heap (`poolheap.rs`).
- [x] 🟢 Hand-written replacement shaders (`runtime/shaders/replace/`) compiled with pinned DXC 1.8.2502.
- [x] 🟢 Start-up pipeline warm-up (`VICTORYX_WARM_FROM_BLOBS`) with parallel compilation (~6.4 min cold start on 16 threads, zero in-world compile stalls) and packed LZ4 blob cache (`VICBLOB2`, `blobs/pack.rs`).
- [x] 🟢 Smooth frame generation via a dedicated high-priority swap-chain present queue (`VICTORYX_PRESENT_QUEUE`): 1% lows raised from ~20 FPS to 28–43 FPS on reference RX 9070 XT (FSR FG 2×).
- [x] 🟢 3-level 64 KiB page-indexed metadata tables (`watch`/`titleviews`), `WaitOnAddress` atomic waits, `SmallVec` hot paths, `x86-64-v3` / AVX-512BW fast paths, `FxHashMap`, `XXH3-128`, Windows 11 `IoRing` DirectStorage, `libdeflate`, and texture-streaming pacing improvements.
- [x] 🟢 Seven-scene 4K RT benchmark improved from 7–19 FPS (legacy core) to 35.2 FPS (r4) and **38.4 FPS** (r6) with halved worst-case driving/flying frame times.
- [x] 🟡 Emulation of console AMD-only CPU instructions for Intel CPUs (`console_insn.rs`, `crash.rs`; wider validation needed).

### Launcher, input, packaging & CI
- [x] 🟢 Redesigned black/red/white desktop launcher (`victoryx.exe`): game poster, PLAY / CLOSE GAME, ★ Best preset, Recommended for my PC, Fix Problems, anonymized report zip, full F10/F9 parity.
- [x] 🟢 DualSense/DualShock 4 native HID (adaptive triggers, light bar, haptics) coexisting with `SDL3.dll` (Switch Pro, 8BitDo, generic pads).
- [x] 🟢 Standard Windows Installer (`.msi`, WiX Toolset v5) with per-user install, shortcuts, Apps integration, `msiexec` CLI support, and in-launcher GitHub self-updates.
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
