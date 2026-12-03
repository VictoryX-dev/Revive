<div align="center">

# Roadmap

![Status](https://img.shields.io/badge/Phase-2%20%26%203%20Active-6552FE?style=for-the-badge)
![Evidence](https://img.shields.io/badge/Policy-Measured%20vs%20Targets-F59E0B?style=for-the-badge)

</div>

This roadmap separates **achieved milestones**, **experimental work merged behind opt-in switches** and **future engineering targets**. Targets are development goals, not release promises.

---

## Claim classes used in this roadmap

- 🟢 **Confirmed in gameplay:** validated on the AMD reference test system (Ryzen 9 9950X3D, Radeon RX 9070 XT 16 GB, 32 GB RAM, Windows 11, Series S profile, FSR Quality 720p→1080p, FG/RT/RR off).
- 🔵 **Synthetic fixtures:** verified on standalone D3D12 hardware fixtures or micro-benchmarks only.
- 🟡 **Experimental (unmeasured in gameplay):** merged in this tree behind an off-by-default `VICTORY_*` switch.
- ⚪ **Engineering target:** planned goal not yet achieved.

---

## Phase 1 — Runtime foundations (Complete)

- [x] 🟢 Native in-process x86-64 title loading, import binding, TLS redirection and crash unwinding (`victory-loader`, `victory-hle`).
- [x] 🟢 Direct3D 12 command-stream translation, shadow buffer management and descriptor mirroring (`victory-gpu`).
- [x] 🟢 Native shader IR lifter, structurizer, DXIL emitter and offline pre-build store (`victory-shader`, `victory-pipeline`).
- [x] 🟢 Series S and Series X console profiles running in internal builds.
- [x] 🟢 Windows desktop launcher with hardware detection, profile engine and pre-build gating (`launcher/`).
- [x] 🔵 Static asset-policy enforcement (`xtask`) and automated synthetic regression suite (`scripts/run-regression.ps1`).

---

## Phase 2 — Correctness and stability (In progress)

### Achieved (Confirmed in gameplay)
- [x] 🟢 Near-elimination of widespread texture sparkles and rainbow facial artifacts in RC3 gameplay checkpoints.
- [x] 🟢 Zero GPU device removals across RC3 checkpoint launches.
- [x] 🟢 Fence-aware resource ownership (`VICTORY_RETIRE_BY_OWNER`) and submission-ordered card texture level tracking (`VICTORY_CARD_LEVELS=1`).
- [x] 🟢 Validated frame-pacing corrections (`VICTORY_SWEEP_SLICES=1`, `VICTORY_RELEASE_LEAVE_ONCE=1`) promoted to default-on: P99 `46.4 → 35.1 ms` (−24.4%), P99.9 `54.9 → 39.0 ms` (−29.0%), 1% low `20.0 → 27.0 FPS` (+35.0%).

### Experimental candidates in tree (Off by default, unmeasured in gameplay)
- [ ] 🟡 Validate **`VICTORY_DEPTH_READ_SAMPLED=1`** in gameplay against distance-dependent black shoreline rendering (🔵 RX 9070 XT depth fixture reads `z = 0.875` vs `0.373`; 22 depth fixtures pass).
- [ ] 🟡 Validate **`VICTORY_DRAW_INPUT_ALIAS=1`** and **`VICTORY_SUBMIT_TAKE=2`** (audit-only) in gameplay to narrow and eliminate intermittent stretched geometry (🔵 synthetic RX 9070 XT alias fixture passes).

### Open targets
- [ ] ⚪ Eliminate remaining intermittent stretched geometry across all draw/dispatch paths.
- [ ] ⚪ Eliminate remaining distance-dependent shoreline corruption.
- [ ] ⚪ Audit and harden remaining resource-lifetime edge cases (`VICTORY_HOLD_NAMED`, `VICTORY_TILES_BY_RESOURCE`, `VICTORY_INPLACE_HEAP_HELD`, `VICTORY_NUMBERS_WAIT_LISTS`).

---

## Phase 3 — Performance and memory architecture (In progress)

### Achieved (Confirmed in gameplay)
- [x] 🟢 Steady heavy-scene Series S throughput of ~40 FPS without Frame Generation (~39.4–40.1 FPS, FSR Quality).
- [x] 🟢 Indirect draw batching and window clamping (`VICTORY_INDIRECT_BATCH=2`, `VICTORY_INDIRECT_WINDOW=1`) reducing heavy-scene frame mean from `65–73 ms` to `25.4–25.7 ms` with zero proven stale reads.
- [x] 🟢 Accurate memory split accounting (`memory split` in `memcensus.rs`) separating GPU-local private commit (~10 GB) from host RAM-side allocations (~9.8–11.5 GB).

### Experimental candidates in tree (Off by default, unmeasured in gameplay)
- [ ] 🟡 Validate **`VICTORY_PREP_PIPELINE=1`** in gameplay (🔵 synthetic real-mix probe `7.40 ms → 5.56 ms`).
- [ ] 🟡 Validate **`VICTORY_ASK_BETWEEN=1`** in gameplay (🔵 synthetic write-watch cost test `5.8–6.0 ms → 4.0–4.1 ms`).
- [ ] 🟡 Validate **`VICTORY_TEXTURE_HOST_WRITTEN_UNQUEUED=1`** in gameplay (🔵 synthetic stand-mix savings ~0.12 µs/look, ~0.08 µs/write).
- [ ] 🟡 Validate **`VICTORY_WINDOW_WITHIN=1`** standalone without `VICTORY_WINDOWS_ORDERED`.

### Active architectural work & targets
- [ ] ⚪ **Shared page-store memory backing:** replace overlapping 4 MiB shadow windows (~42% duplicated stale-page refreshes, ~1,358 MB duplicated window memory) with a unified, fence-safe shared page-store design.
- [ ] ⚪ **Submitting-lane reduction:** cut serial submitting-thread work well below the current ~22.2 ms per 25.7 ms frame.
- [ ] ⚪ **Traversal frame pacing:** eliminate streaming spikes during area traversal (currently P99 55.5–86 ms, 1% low 15.3 FPS) without introducing visible texture pop-in delays.
- [ ] ⚪ **32 GB system comfort:** reduce redundant RAM/VRAM footprint while preserving stability under memory pressure.
- [ ] ⚪ **Series S performance target:** 50–60 FPS without Frame Generation in representative demanding scenes.

---

## Phase 4 — Broader compatibility and community releases (Planned)

- [ ] ⚪ **Cross-vendor validation:** systematically test and fix vendor-specific D3D12 / shader / barrier behavior across AMD (RDNA 2/3/4), NVIDIA (Turing/Ampere/Ada/Blackwell) and Intel Arc GPUs.
- [ ] ⚪ **Series X performance target:** 30–40 FPS without Frame Generation at intended Series X profile settings.
- [ ] ⚪ **Experimental native ray tracing:** stabilize BVH builder scheduling, compacted-size readbacks (`VICTORY_SIZE_COPY_LATE`), one-sided arena memory (`VICTORY_ARENA_ONE_SIDE`) and Ray Regeneration input verification (`VICTORY_FSR_RR`).
- [ ] ⚪ **Public benchmarking and CI:** establish reproducible hardware benchmark reports and expanded public CI coverage across `runtime/` and `launcher/`.
- [ ] ⚪ **Release pipeline:** automate **development pre-releases** after every successful merge into `main`, keep **stable releases** under manual maintainer approval, and include third-party SDK redistributables only where their exact licence explicitly permits redistribution with required notices.
