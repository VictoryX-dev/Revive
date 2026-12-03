<div align="center">

# Known Issues & Tested Dead Ends

![Honesty](https://img.shields.io/badge/Evidence-Explicitly%20Classed-6552FE?style=for-the-badge)
![Status](https://img.shields.io/badge/Defects-Active%20Investigation-F59E0B?style=for-the-badge)

</div>

This document tracks VictoryX's open rendering defects, performance bottlenecks and memory issues — together with **approaches that were already tested and did not work**, so contributors can build on verified evidence instead of repeating dead ends.

---

## 1. CPU submission and command preparation bottleneck

- **Severity:** High (primary throughput limiter)
- **Evidence class:** 🟢 Confirmed in gameplay (Series S, AMD Ryzen 9 9950X3D + RX 9070 XT)

### Observed behavior
In a representative 25.7 ms demanding scene frame (~40 FPS without Frame Generation), the dedicated submitting lane (`queue/behind.rs`) is busy for **~22.2 ms**:

| Submitting-lane stage | Time (ms) | Notes |
| :--- | ---: | :--- |
| Preparation — front setup | ~6.4 | Includes ~4.7 ms waiting on helper threads |
| Preparation — per-step refresh walks | ~4.5 | Walking refresh steps across submitted lists |
| Preparation — write-watch queries | ~3.7 | Kernel `GetWriteWatch` / page-guard resets |
| Preparation — card copies | ~2.2 | Prelude upload / GPU copy scheduling |
| Preparation — late work | ~1.4 | Final pre-execute synchronization |
| Preparation — descriptor heaps | ~1.4 | Heap updates & descriptor staging |
| Preparation — tail | ~0.3 | Finalization |
| Present | ~1.3 | Host swap-chain presentation |
| Send / execute | ~0.6 | `ExecuteCommandLists` submission |

### Experimental work in tree (🟡 off by default, unmeasured in gameplay)
- **`VICTORY_PREP_PIPELINE=1`** (`host/prep_pipeline.rs`): parallelizes large refresh fronts (textures + buffers) across helper threads and folds compact close-time plans. 🔵 Synthetic real-mix probe improved from `7.40 ms` to `5.56 ms`.
- **`VICTORY_ASK_BETWEEN=1`** (`watch/between.rs`): moves write-watch reset queries onto a helper thread between submissions. 🔵 Synthetic cost test improved from `5.8–6.0 ms` to `4.0–4.1 ms`.

### Approaches already tested that did NOT help
- **`VICTORY_LIST_FOLD=1` (kept off):** Folded per-copy refresh steps at list close, but standalone gameplay A/B showed essentially identical frame time (`24.8 ms` vs `25.0 ms`, no net frame-time gain on its own). Note that `VICTORY_PREP_PIPELINE=1` reuses the fold summary internally as part of parallel front preparation.
- **`VICTORY_TAKE_ONCE=1` (kept off):** Attempted to skip re-reading stale pages already taken after a submission's submit timestamp. Diagnostic audit found only ~2% spare pages, and ~5% of those spare pages actually differed in content, making the shortcut unsafe and low-value.

---

## 2. Overlapping memory windows and page-copy duplication

- **Severity:** High (impacts both CPU submission time and host RAM/VRAM usage)
- **Evidence class:** 🟢 Confirmed in gameplay diagnostics

### Observed behavior
- **Duplicate stale-page copies:** ~42% of stale pages refreshed per frame (`468` of `1,105`) are copied a second time by an overlapping address window.
- **Duplicate window memory:** ~1,358 MB out of ~3,431 MB held in buffer windows is duplicated across overlapping allocations.
- **Re-executed lists:** In a post-RC3 diagnostic session, `21,133` of `1,588,022` recorded command lists were re-executed without reset, extending the lifetime of root views and held windows.
- **Process private bytes vs physical RAM:** Heavy scenes report ~22.6–23.8 GB of Windows process private bytes (~17–21 GB working set, ~10–13.9 GB dedicated VRAM). Hardware probing (`memcensus.rs`) confirmed that **~10 GB of that private commit is GPU-local memory charged 1:1 to Windows private bytes**, while host RAM-side private memory is ~9.8–11.5 GB (of which windows' cells account for ~3.6–4.9 GB).

### Experimental & planned work
- **`VICTORY_WINDOW_WITHIN=1`** (🟡 off by default): reuses a longer live window in the same 4 MiB cell. Saved ~0.6–1.1 GB of private bytes in an earlier combined run with `VICTORY_WINDOWS_ORDERED=1`, but has not yet been validated standalone.
- **Shared page-store backing (⚪ planned / active redesign):** Replacing independent overlapping 4 MiB windows with a shared page-backed store so each title page is copied once and shared safely across views with preserved GPU lifetime and submission ordering.

### Approaches already tested that did NOT help
- **`VICTORY_WINDOW_KB=256` (kept off):** Shrinking windows from 4 MiB to 256 KiB multiplied the window count by ~2.5× while saving only ~250–330 MB, and worsened frame pacing (7.1% of frames > 33.3 ms).
- **`VICTORY_CARD_ALL=1` (kept off):** Redundant with `VICTORY_CARD_BUFFERS_MIN_KB=64` (already configured by the launcher on mid/high GPUs).

---

## 3. Intermittent stretched geometry and corrupted draw inputs

- **Severity:** High (visible rendering defect)
- **Evidence class:** 🟢 Defect confirmed in gameplay; candidate mitigations are 🔵 synthetic / 🟡 experimental only

### Observed behavior
Some world/character geometry intermittently renders with stretched or expanding polygons.

### Candidate root causes under investigation
1. **Stale / aliased draw inputs (`host/draw_inputs.rs`):** Indirect draw/dispatch arguments, count buffers, vertex buffers or index buffers written by a GPU copy/compute pass in one backing while the consumer reads a stale default shadow backing.
2. **Post-submit CPU ring overwrites (`submit_take.rs`):** With `VICTORY_ASYNC_SUBMIT=1`, title memory is read when the submitting lane prepares the submission rather than at the moment the title called `ExecuteCommandLists`. If a title reuses a vertex/index ring buffer after submit without waiting for a fence, the prepared submission can observe newer bytes.
3. **Reused command lists or inter-submission aliasing** across overlapping shadow windows.

### Experimental work in tree (🟡 off by default, unmeasured in gameplay)
- **`VICTORY_DRAW_INPUT_ALIAS=1`:** Routes indirect draw/dispatch inputs to the GPU writer's backing when the same command list made an exact full GPU copy over those bytes before the consumer. 🔵 Synthetic RX 9070 XT fixture passes; reach is currently limited to in-list card copies.
- **`VICTORY_SUBMIT_TAKE=2` (audit-only):** Diagnostic counter reporting `GEOMETRY PAGES WRITTEN AFTER THEIR SUBMIT` so gameplay logs can prove or rule out post-submit CPU overwrites. *(Rule mode `1` is unreviewed and unsafe — do not enable.)*

### Approaches already tested that did NOT fix this defect
- **`VICTORY_WINDOWS_ORDERED=1` (kept off):** Forced one-sided windows rewritten while a reader was in flight to switch to per-submission ordered copies. While the mechanism worked as intended (~42 rewrites/frame ordered), **stretched geometry still occurred**, while P99 worsened by ~2.5 ms and private bytes increased by ~0.5 GB.

---

## 4. Distance-dependent black shoreline rendering

- **Severity:** High (visible rendering defect)
- **Evidence class:** 🟢 Defect confirmed in gameplay; candidate fix is 🔵 synthetic / 🟡 experimental only

### Observed behavior
Certain shoreline surfaces render correctly from a distance and turn black when the camera approaches closely.

### Candidate root causes & experimental work (🟡 off by default, unmeasured in gameplay)
- **`VICTORY_DEPTH_READ_SAMPLED=1`** (`draw.rs`, `draw/depth_read_state_tests.rs`): On AMD RDNA hardware, sampling a read-only depth plane without transitioning through `D3D12_RESOURCE_STATE_DEPTH_READ | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE` (or `NON_PIXEL_SHADER_RESOURCE`) can leave HTILE compressed, causing depth-based water/shoreline shaders to read corrupted depth values. 🔵 On the RX 9070 XT synthetic fixture, enabling `VICTORY_DEPTH_READ_SAMPLED=1` restored the expected depth sample (`z = 0.875` vs `0.373` without it), and all 22 depth state fixtures pass off and on.
- **`VICTORY_CARD_LEVELS=3` (diagnostics builds only):** Investigates textures grown on the GPU (small mips copied on-card, higher mips streamed into title memory and exposed via a widened SRV) as a secondary texture-mip hypothesis.

---

## 5. Traversal frame-time spikes

- **Severity:** High (frame-pacing defect)
- **Evidence class:** 🟢 Confirmed in gameplay

### Observed behavior
While steady heavy-scene pacing improved substantially (`P99 35.1 ms`, `1% low 27.0 FPS`), moving rapidly through new areas still produces large frame-time spikes:
- Traversal windows measured **P99 55.5–86 ms** (worst windows 64–86 ms), **1% low 15.3 FPS** and **13–22% of frames exceeding 33.3 ms**.
- Heavy frames (> 1.8× window median) spend substantially more time in the index-picked texture/view pass (~19.9 ms vs ~5.8 ms in normal frames).

### Experimental work in tree (🟡 off by default, unmeasured in gameplay)
- **`VICTORY_TEXTURE_HOST_WRITTEN_UNQUEUED=1`:** Avoids queueing host-written textures (RTV/DSV/UAV) into the index-picked title-texture queue. 🔵 Synthetic stand-mix fixture saves ~0.12 µs per look and ~0.08 µs per write.

### Approaches already tested that did NOT help
- **`VICTORY_TEXTURE_PASS_MS=10` (kept off):** Time-slicing the index-picked texture pass to 10 ms/frame did not improve P99 (`35.1 → 35.2 ms`) and caused visible texture delays up to 435 ms.

---

## 6. Cross-vendor GPU compatibility and Series X performance

- **Severity:** Medium
- **Evidence class:** ⚪ Broader validation needed

### Observed behavior
- Primary testing has occurred on an AMD Ryzen 9 9950X3D + AMD Radeon RX 9070 XT (RDNA 4, 16 GB VRAM) running the Series S profile.
- **Series X profile:** Functional in earlier internal builds (requires 4K FSR output `3840x2160` to preserve title LOD behavior), but performance optimization and current-baseline validation are ongoing.
- **NVIDIA and Intel GPUs:** Support paths exist (including optional Streamline/DLSS switches `VICTORY_DLSS` / `VICTORY_FRAMEGEN` and launcher GPU detection), but cross-vendor rendering accuracy, barrier/HTILE differences and performance have not been systematically validated.

---

## 7. Experimental native ray tracing and Ray Regeneration

- **Severity:** Low (opt-in experimental feature, off by default)
- **Evidence class:** 🟡 Experimental

### Observed behavior
- Native ray tracing (`VICTORY_BVH_BUILDER=1`) is experimental and excluded from the current performance baseline.
- `VICTORY_ARENA_ONE_SIDE=1` removes duplicate CPU backing for 64 MiB ray-tracing arenas (enabled by the launcher when ray tracing is toggled on).
- `VICTORY_SIZE_COPY_LATE=1` defers CPU copies out of BVH compacted-size slots until GPU completion, preventing early reads and undersized compaction copies (`9,646` early reads and `148` undersized copies reduced to `0` in an internal RT diagnostic run), but stays off by default until reflection quality is verified.
- `VICTORY_FSR_RR` (AMD FidelityFX Ray Regeneration) remains gated (`unverified` mode only) while denoiser depth/input bindings are verified.

---

## 8. Other tested approaches kept off

- **`VICTORY_PIPELINE_METHODS=stub`:** Stubbing unsupported pipeline metadata methods altered title control flow and stalled startup; do not use as a workaround.
- **`VICTORY_GUARD_DIFF=1`:** Diffing guarded 64 KiB view-memory blocks per 4 KiB page cost 3–4× more CPU time per guarded MB than full copies; reverted to default `0`.
- **`VICTORY_MEM_CENSUS_S` (default `0`):** Periodic full address-space `QueryWorkingSetEx` walks stalled the title for 450–600 ms per walk; disabled by default in favor of the lightweight live counters in `memory split` (`memcensus.rs`).
