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

The runtime warms every listed pipeline at the menu with input held (`REVIVE_HOLD_ALL_PIPELINES=1`) so no shader compilation stalls happen in gameplay. From an empty cache this takes **about 6.4 minutes** on the 16-thread reference system (longer on fewer threads), with an on-screen counter, or can be run ahead of launching the game via **Warm-up → Prepare now** (`revive-runtime.exe prepare-pipelines`). It repeats once after a GPU driver update, shader-translator change, or newly built **AOT DXC Shader Pack** (`shader-pack.bin`). Subsequent starts use `warm-manifest-v1.bin` and the packed LZ4 blob cache (`%LOCALAPPDATA%\ReVIve\cache`) in seconds. The launcher's **Warm-up** page provides offline pipeline preparation, AOT DXC shader pack compilation, cache import, and *Rebuild pipelines* if a cache becomes suspect.

---

## 2. Traversal streaming hitches

- **Severity:** High (frame pacing)
- **Evidence class:** 🟢 Confirmed in gameplay

Moving rapidly into unloaded areas can still cause short hitches. Although r6 and subsequent streaming-pacing improvements cut worst-case driving/flying frame times substantially (mostly 40–90 ms vs 100–275 ms in r5), 1% lows while driving/flying without frame generation remain below standing scenes (see [README.md](../README.md#performance)). Further traversal pacing optimization is the primary performance target in [ROADMAP.md](ROADMAP.md).

---

## 3. Saves from builds before 2026.12.06-r4 do not load

- **Severity:** High (breaking change)
- **Evidence class:** 🟢 Confirmed

Saves created on builds earlier than `2026.12.06-r4` are incompatible with the current runtime core. Saves and settings live under isolated `%LOCALAPPDATA%\ReVIve\data` (`REVIVE_DATA_DIR`) when launched through `revive.exe` (compatible post-r4 saves in `%LOCALAPPDATA%\VictoryX\game\data` are migrated automatically on first launch, and unstamped foreign/copied `settings.ini` files are backed up once to `settings.before-revive.bak` and sanitized for the active GPU).

---

## 4. Frame generation does not reduce base input latency

- **Severity:** Low (expectation)
- **Evidence class:** 🟢 Confirmed

Frame generation presents generated and native frames evenly from a dedicated swap-chain queue (`REVIVE_PRESENT_QUEUE`), making motion smooth, but it does not lower underlying input latency. Base benchmark numbers are measured without frame generation.

---

## 5. NVIDIA GPUs and Intel CPUs need wider validation

- **Severity:** Medium
- **Evidence class:** ⚪ Wider validation needed

Reference gameplay benchmarks are from a single AMD system. NVIDIA GPU paths (DLSS SR/FG, **DLSS 4 Transformer Ray Reconstruction** Preset E, `nvidia-od/` replacement shader variants, `REVIVE_SPLIT_MAD`, `REVIVE_BOUNCED_LIGHT` (seen to be needed on an RTX 3080 Ti, untested on others), `REVIVE_CLAMP_INDIRECT`, opt-in NVAPI CVV `REVIVE_CVV`, and `revive-runtime.exe nv-profile --mb 2048 --isolate-dxcache`), Intel GPU upscaling (**XeSS 3 + XeFG + XeLL**), and Intel CPU fast paths (`REVIVE_NATIVE_CLEARING`, atomic SSE4a `insertq` native SSE2 thunks `REVIVE_PATCH_INSERTQ`, in-place `MWAITX` patching `REVIVE_PATCH_MWAITX`, AVX2 tiling/DSP `REVIVE_INTEL_SIMD`, Arrow Lake hybrid P+E scheduling, plus VEH fallback in `vx-loader/src/crash.rs` and `console_insn.rs`) are implemented, but broader gameplay validation across NVIDIA/Intel GPUs and Intel CPUs is still needed.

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
- Only `vx-pe` and `vx-pipeline` are currently gated in `.github/ci-exceptions.psd1` (`FmtGated` / `ClippyGated`); other crates are checked and reported without failing CI.
