<div align="center">

# Known Issues

![Honesty](https://img.shields.io/badge/Evidence-Explicitly%20Classed-FF1A27?style=for-the-badge)
![Status](https://img.shields.io/badge/Defects-Active%20Investigation-F59E0B?style=for-the-badge)

</div>

Open defects and limitations of current ReVIve builds (`2026.12.08-r8` / `main` development builds). Measurements are from the reference system in [README.md](../README.md#reference-test-system) (Ryzen 7 7800X3D, RX 9070 XT 16 GB, 32 GB RAM, Windows 11, Series X profile, 3840×2160 output, FSR 4 Quality, ray tracing on).

Defects and tested dead ends from the pre-r4 legacy core remain in Git history before `2026.12.06-r4`.

---

## 1. First-start pipeline compilation

- **Severity:** Medium (one-time wait)
- **Evidence class:** 🟢 Confirmed in gameplay

The runtime warms every pipeline at the menu with input held (`VICTORYX_WARM_FROM_BLOBS=1`, always set by the launcher) so no shader compilation stalls happen in gameplay. From an empty cache this takes **about 6.4 minutes** on the 16-thread reference system (longer on fewer threads), with an on-screen counter. It repeats once after a GPU driver update or shader-translator change. Subsequent starts load the packed LZ4 blob cache in seconds. The launcher's *First Start* page explains the flow and provides *Rebuild pipelines* if a cache becomes suspect.

---

## 2. Traversal streaming hitches

- **Severity:** High (frame pacing)
- **Evidence class:** 🟢 Confirmed in gameplay

Moving rapidly into unloaded areas can still cause short hitches. Although r6 and subsequent streaming-pacing improvements cut worst-case driving/flying frame times substantially (mostly 40–90 ms vs 100–275 ms in r5), 1% lows while driving/flying without frame generation remain below standing scenes (see [README.md](../README.md#performance)). Further traversal pacing optimization is the primary performance target in [ROADMAP.md](ROADMAP.md).

---

## 3. Saves from builds before 2026.12.06-r4 do not load

- **Severity:** High (breaking change)
- **Evidence class:** 🟢 Confirmed

Saves created on builds earlier than `2026.12.06-r4` are incompatible with the current runtime core. Saves and settings live under `%LOCALAPPDATA%\VictoryX\game\data` when launched through `revive.exe`.

---

## 4. Frame generation does not reduce base input latency

- **Severity:** Low (expectation)
- **Evidence class:** 🟢 Confirmed

Frame generation presents generated and native frames evenly from a dedicated swap-chain queue (`VICTORYX_PRESENT_QUEUE`), making motion smooth, but it does not lower underlying input latency. Base benchmark numbers are measured without frame generation.

---

## 5. NVIDIA GPUs and Intel CPUs need wider validation

- **Severity:** Medium
- **Evidence class:** ⚪ Wider validation needed

Reference gameplay benchmarks are from a single AMD system. NVIDIA paths (DLSS with user-supplied DLLs, `nvidia-od/` replacement shader variants, `revive-runtime.exe nv-profile`) and Intel CPU emulation of console AMD-only instructions (`vx-loader/src/crash.rs`, `console_insn.rs`) are implemented, but broader validation across NVIDIA GPUs and Intel CPUs is still needed.

---

## 6. Unsigned binaries trigger Windows SmartScreen

- **Severity:** Low (distribution)
- **Evidence class:** 🟢 Confirmed

Neither the `.msi` installer nor `revive.exe` / `revive-runtime.exe` is EV code-signed, so Windows SmartScreen may warn on fresh downloads (*More info → Run anyway*). All official release artifacts include SHA-256 checksums (`SHA256SUMS.txt`).

---

## 7. Remaining contributor tooling gaps

- **Severity:** Low (contributors)
- **Evidence class:** 🟢 Confirmed in the tree

- Automated real-GPU rendering regression fixtures have not yet been rebuilt for the current runtime core.
- `.github/ci-exceptions.psd1` gates `FmtGated` on `vx-pe` and `vx-pipeline`, and `ClippyGated` on `vx-core`, `vx-formats`, `vx-pe`, `vx-pipeline` and `vx-tracy`; other crates are checked and reported without failing CI.
