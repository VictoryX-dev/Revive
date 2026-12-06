<div align="center">

# Known Issues

![Honesty](https://img.shields.io/badge/Evidence-Explicitly%20Classed-6552FE?style=for-the-badge)
![Status](https://img.shields.io/badge/Defects-Active%20Investigation-F59E0B?style=for-the-badge)

</div>

Open defects and limitations of build **2026.12.06-r4** (the new runtime core). Measurements are from the reference system in [README.md](../README.md#reference-test-system) (Ryzen 9 9950X3D, RX 9070 XT 16 GB, 32 GB, Windows 11, Series X profile, 3840x2160 output, FSR 4 Quality, ray tracing on, no frame generation, no cap).

The defects and tested dead ends documented for the previous core (submission-lane CPU time, overlapping memory windows, stretched geometry, black shorelines and their `VICTORY_*` switches) concern code that is no longer in the tree; they remain in the Git history before 2026.12.06-r4.

---

## 1. The first start compiles every pipeline

- **Severity:** Medium (one-time wait)
- **Evidence class:** 🟢 Confirmed in gameplay

The runtime makes every pipeline at the menu, with input held, before play (`VICTORYX_WARM_FROM_BLOBS`, set by the launcher), so none is compiled in the world. On an empty cache this takes **about 15 minutes** on the reference system, with a counter on screen. It happens again after a graphics driver update and with a new build. Later starts only load the cached pipelines and are short. The launcher's *First start* page explains it; *Rebuild pipelines* deletes the compiled shaders and pipelines when they are suspect.

---

## 2. Traversal hitches

- **Severity:** High (frame pacing)
- **Evidence class:** 🟢 Confirmed in gameplay

Moving fast into areas that are not streamed yet gives short hitches. With the benchmark harness, the driving scenes' 1% lows are about **17–19 FPS**, against about **30** standing (see the scene table in [README.md](../README.md#build-20261206-r4-mean-of-two-runs)). Average frame rates hold up (31 driving, 37–38 standing). Fewer and shorter hitches is the first target in [ROADMAP.md](ROADMAP.md).

---

## 3. Saves from earlier builds do not load

- **Severity:** High (breaking change)
- **Evidence class:** 🟢 Confirmed

Saves made with builds before 2026.12.06-r4 do not load in the new core. Data now lives in `%LOCALAPPDATA%\VictoryX\game` when started through the launcher.

---

## 4. Frame generation does not reduce latency

- **Severity:** Low (expectation)
- **Evidence class:** 🟢 Confirmed

Frame generation inserts generated frames between the title's own: motion looks smoother, but input latency is not reduced. The benchmark numbers are measured without it.

---

## 5. NVIDIA GPUs and Intel CPUs not validated

- **Severity:** Medium
- **Evidence class:** ⚪ Wider validation needed

All measurements are from one AMD system. NVIDIA paths exist (DLSS, whose DLLs are not shipped; NVIDIA-specific workarounds in the shader replacement layer), and the title's AMD-only CPU instructions are emulated for Intel CPUs (`vx-loader/src/crash.rs`, `console_insn.rs`), but neither has been validated. Reports are welcome.

---

## 6. The release workflow cannot publish packages

- **Severity:** Medium (distribution)
- **Evidence class:** 🟢 Confirmed

`.github/workflows/release.yml` builds packages with FidelityFX and the Agility SDK, and `scripts/package.ps1` refuses such a package without the compiled replacement shaders, for which the workflow has no source yet. Test builds are published by hand. See [BUILDING.md](BUILDING.md#releases-on-github).

---

## 7. CI on `main` is red

- **Severity:** Low (by the maintainers' choice)
- **Evidence class:** 🟢 Confirmed

The private restricted-content rules, which run only on pushes, flag one line of `CREDITS.md`: a contributor's Git author name. The maintainers keep the line, so the `Restricted content` job, and with it `CI result`, fails on `main`.

---

## 8. Tooling not yet updated for the new core

- **Severity:** Low (contributors)
- **Evidence class:** 🟢 Confirmed in the tree

- The quarantine list in `.github/ci-exceptions.psd1` names eight tests of the previous core that no longer exist; it skips nothing.
- A plain `cargo build --release` leaves `victory.exe` in `target\release\`, from where the runtime does not find the build's `target\shader-replace\`; set `VICTORYX_SHADER_REPLACE` ([BUILDING.md](BUILDING.md#the-replacement-shaders)).
- `scripts/dev-build.ps1` uses a `fast` Cargo profile the runtime workspace no longer defines, and `scripts/run-regression.ps1` uses the previous core's package names and switches.
