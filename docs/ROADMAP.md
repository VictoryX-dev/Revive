<div align="center">

# Roadmap

![Status](https://img.shields.io/badge/Phase-New%20Core%20Shipped-6552FE?style=for-the-badge)
![Evidence](https://img.shields.io/badge/Policy-Measured%20vs%20Targets-F59E0B?style=for-the-badge)

</div>

This roadmap separates **achieved milestones** from **engineering targets**. Targets are development goals, not release promises.

---

## Claim classes used in this roadmap

- 🟢 **Confirmed in gameplay:** measured on the reference system (Ryzen 9 9950X3D, RX 9070 XT 16 GB, 32 GB RAM, Windows 11, Series X profile, 3840x2160 output, FSR 4 Quality, ray tracing on, no frame generation, no cap).
- 🔵 **Synthetic fixtures:** verified by unit tests or isolated fixtures only.
- 🟡 **Experimental:** behind an opt-in `VICTORYX_*` switch, or not validated beyond the reference system.
- ⚪ **Engineering target:** a goal not yet achieved.

---

## Done

### Foundations
- [x] 🟢 Native in-process x86-64 execution: image preparation, import binding, TLS, hooks and crash handling (`vx-loader`, `vx-hle`).
- [x] 🟢 Direct3D 12.X translation onto host Direct3D 12, ray tracing included (`vx-gpu`).
- [x] 🟢 Console shader translation to host DXIL with a content-addressed shader cache (`vx-shader`, `vx-pipeline`).
- [x] 🟢 Series X and Series S profiles; the launcher picks one by video memory.

### New runtime core (2026.12.06-r4)
- [x] 🟢 Memory and texture events: the graphics heap fed from the title's own write statements, placed textures made at the title's events, the layer's own pager and alias-pool heap.
- [x] 🟢 Pipeline blob cache and start-up warm-up: every pipeline made at the menu (`VICTORYX_WARM_FROM_BLOBS`), no compile stalls in the world.
- [x] 🟢 Hand-written replacement shaders for programs whose translation is the wrong shape (`runtime/shaders/replace/`).
- [x] 🟢 Seven benchmark scenes at **35.2 FPS on average** with ray tracing on, against 7–19 FPS with the previous core.
- [x] 🟢 FSR 4 / FSR 3.1 upscaling and FSR frame generation; DualSense over USB and Bluetooth; remappable keyboard and mouse.
- [x] 🟢 In-game F10 settings menu and F9 performance panel; launcher with every game setting, the *First start* page and *Rebuild pipelines*.
- [x] 🟢 Automated benchmark harness (`VICTORYX_BENCH`).
- [x] 🟡 Emulation of the title's AMD-only CPU instructions for Intel CPUs (not validated).

---

## In progress and next

### Performance
- [ ] ⚪ **Traversal pacing:** fewer and shorter hitches when streaming new areas; raise the driving and flying 1% lows (about 17–19 FPS today, against about 30 standing).

### Compatibility
- [ ] ⚪ **Hardware validation:** NVIDIA GPUs and Intel CPUs.

### Releases and tooling
- [ ] ⚪ **Automated pre-releases again:** give the release workflow a source for the compiled replacement shaders, so it can publish.
- [ ] ⚪ **CI hygiene:** prune the stale quarantine list, gate more packages on `cargo fmt` and clippy (today `vx-pe` and `vx-pipeline`), and update `scripts/dev-build.ps1` and `scripts/run-regression.ps1` for the new core.
- [ ] ⚪ **Reproducible benchmark reports** from more systems ([BENCHMARKING.md](BENCHMARKING.md)).

Stable releases stay under manual maintainer approval; third-party binaries are shipped only with their licences and notices ([THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md)).
