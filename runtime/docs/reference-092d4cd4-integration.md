# Reference preview 092d4cd4: what was integrated and why

The source is the friend's archive
`VictoryX-AMD-Reference-Preview-Source-092d4cd4.zip`. Only its source was read.
It was unpacked outside the repository.

## Three-way base

The reference's `source/runtime` is our own **7ad9011** plus its own patch:
41 files, about 5,600 added lines. 7ad9011 is 609b06b plus our stale-draw
detector from `backup/main-8050725`. Against 609b06b the diff is 8,588
lines; against 7ad9011 it is 6,867, the smallest of the bases tried.

Our branch is 7bfe399 plus the overhaul commits (64dc0e8 through 95ead73).
7bfe399 is 609b06b plus `VICTORY_FG_HUDLESS`, `VICTORY_FG_BARS` and the frame
recorder fix.

How it was done:
- The stale-draw detector (0ad70f5) was cherry-picked first.
- The reference patch was split per file.
- Each file was reviewed and applied with `git apply --3way`, or filtered by
  hunk.
- Every reference file patch applied three-way. The only conflicts were in
  this branch's own `memory.rs` and `main.rs`, and were resolved by hand.

Not taken: the deletion of `crates/victory-formats/src/bcpack-tables.bin`.
The reference ships without that table.

## By group

Classification: **fix** = new correctness fix; **perf** = performance or
memory; **diag** = diagnostics; **exp** = experimental; **conflict** = an
architectural alternative to something we have; **reject** = not taken.

### 1. Textures and resources (3370510)

| change | where | class | taken | note |
|---|---|---|---|---|
| `copyable_footprints`: layout from 0, then `BaseOffset` added | `resource.rs` | fix | yes | The base rounded the absolute offset to 512. With an unaligned `BaseOffset`, the title wrote texels elsewhere than our copy read them. Also: overflow-checked sizes; an invalid range clears every output; multisampled resources need one explicit mip. Has tests. |
| `Held::from_live_table` | `resource.rs` | fix (small) | yes | |
| Copy-ahead outcomes `Uploaded` / `RetryOnList` / `Unavailable` | `texture/ahead.rs` | fix | yes | Before, a failed recording marked a texture uploaded. Now completion is confirmed on the fence (a removed device reads as `u64::MAX`), and a list no longer records over an upload still on its way after the 1 s wait. In 12 owner runs the failure path never fired, so this is hardening. |
| Slot flip only on `Uploaded`; `RetryOnList` requeues | `descriptor/host.rs` | fix | yes | |
| Texture queue: one snapshot under the lock | `descriptor/host.rs` | perf | yes | |
| Shared immutable zero-fill upload (`VICTORY_TEXTURE_ZERO_REUSE`, on) | `texture.rs` | perf | yes | |

### 2. Packed BVH streaming (50a1c90)

| change | class | taken | note |
|---|---|---|---|
| BLAKE3 payload fingerprint of each staged packed structure | fix | yes | A payload with the same header, streamed into the same address within 8 frames, was skipped. The fast path is a clean write watch since the last check (no read). A piece that cannot be read never gets a valid fingerprint, and a mapping change voids the hash. |
| `SweepMap` in place of the order vectors | fix/perf | yes | Removal is O(1). Without it, a page removed and taken again was swept twice. This branch's release sweep stays in it. |
| `upload::reserve_pending` (RAII rollback) | fix | yes | Replaces this branch's `unreserve`; it also covers the directory. |
| Fault buffer scratch reused; unique fault pages counted | perf/diag | yes | |

### 3. Synchronization, readback, memory (commit after 50a1c90)

| change | where | class | taken | note |
|---|---|---|---|---|
| Relay fetch: copy and signal submitted under one queue-order hold | `host.rs` | fix | yes | Before, a send could slip between the fetch and its signal. |
| Relay fetch wait checks completion and device removal | `host.rs` | fix | yes | It now fails loudly instead of reading an unfinished mapping. |
| Readback copy coalescing (`VICTORY_RELAY_COALESCE`; on for the direct queue) | `host/readback.rs`, `host.rs` | perf | yes | Keeps per-region granularity on the copy queue. |
| `landable` without building the whole fence list under the lock | `host.rs` | perf | yes | |
| Upload/shared buffer: one retry after reclaiming completed sends on `E_OUTOFMEMORY` | `host.rs`, `host/send.rs` | fix (commit pressure) | yes | Relevant to the 1450 crashes on this PC. |
| Spare sends capped at 256 MiB under limited-RAM pressure; trimmed outside the lock | `host/send.rs` | perf | yes | |
| Texture readback scratch reused per thread | `texback.rs` | perf | yes | |
| `shadow.rs`, `watch.rs`, `watch/alone.rs` | | perf/fix | yes | Merged three-way; see the files' diffs. |
| `membreak.rs`, `spikes.rs` (`VICTORY_SPIKE_MS`), `xmem.rs`, `pipeline*.rs`, `queue.rs`, `console.rs`, `panel.rs` | | diag/perf | yes | |
| `VICTORY_DETAIL_LOG` (per-object info lines off by default) | `logging.rs`, `pipeline/host.rs` | perf | yes | |
| List cut: fail hard when no host list is left for the part after a wait | `list.rs` | conflict | yes, as merged | The refactor is behaviour-neutral. Where no list can be made, the reference stops the run and the base moved the wait earlier. Kept as the reference has it: a wait moved earlier can stall on its own producer. |

### 4. Diagnostics

| switch | taken | note |
|---|---|---|
| `VICTORY_STALE_DRAWS` (ours, 0ad70f5) | yes | Cherry-picked from the backup branch. |
| `VICTORY_GUARD_TRACE` | yes | `watch/guard_trace.rs` |
| `VICTORY_FRAME_METRICS`, `VICTORY_FRAME_SAMPLES` | yes | `frame_metrics.rs`: native Present intervals, 1 % and 0.1 % lows. |
| `VICTORY_RR_TRACE`, `VICTORY_RR_TRACE_SHADERS` | yes | `rr_observe.rs`, diagnostics builds. |
| `VICTORY_TEXTURE_RECHECK_METRICS` | yes | `draw.rs` |
| `VICTORY_BVH_CALL_CAPTURE` | yes | `victory-hle/src/bvh_capture.rs`, bound in `run.rs` |
| `VICTORY_SPIKE_MS` | yes | |
| `victory dxr-capabilities` | yes | A probe only, for the native DXR work. |

### 5. Ray Regeneration

The reference's finding, from its resource trace: the view at (0, 464)
that our RR reads as depth is the stencil plane; (0, 688) is device depth;
the R9G9B9E5 output is one side of a temporal history.

What we did:
- We could not confirm this from our logs: our RR logged the size, not the
  view format.
- The reference removed the RR hook and kept only the probe. We kept our
  implementation, gated:
  - `VICTORY_FSR_RR=1` now keeps the title's denoiser and says why;
  - `VICTORY_FSR_RR=unverified` runs ours on the inputs as they are, only
    to check them;
  - `VICTORY_RR_TRACE=1` (diagnostics) traces the real bindings, to settle
    the claim.
- The reference's `raygen.rs` rewrite and the HLE RR removal were not taken.
- The stand-in (`VICTORY_AMBIENT`) reads the same (0, 464) view for its depth
  weighting. The reference left it as it was, and so did we until the trace
  confirms.

### 6. Presentation

| change | class | taken | note |
|---|---|---|---|
| `VICTORY_HUD_FIX` (on in the reference): a host snapshot of the scene plane as HUD-less colour; F4 highlights the UI plane | conflict | no | We have `VICTORY_FG_HUDLESS` (on, seen working in owner runs: "80 of 80 presents ... without the interface"). Both on at once would feed frame generation twice. |
| `VICTORY_VSYNC`, `VICTORY_VRR` (tearing flag on a windowed flip chain) | feature | yes, ported by hand | off by default; our presenter keeps `VICTORY_FG_HUDLESS` |
| Wait for queued frame-generation presents before `ResizeBuffers` | fix | yes, ported by hand | `framegen::wait_for_presents` |
| `display.rs` (borderless fullscreen and window messages) | feature | no (for now) | Not needed for the fixes above. |

### 7. Native DXR companion (`native-runtime/`): analysis, not merged

**What it is.** A separate fork, upstream "VIctory-Fast", not built on our
tree. In it, `crates/victory-gpu/src/dxr.rs` is 10,250 lines and
`crates/victory-shader/src/emit/rayquery_lift.rs` 12,595.

**How it gets geometry.** It does not decode console nodes. HLE of the
title's `XboxBvhBuilder.dll` (`victory-hle/src/modules/bvh_builder.rs`)
intercepts the builder's seven C++ exports:
- the constructor and destructor;
- `BuildRaytracingAccelerationStructureBatched2X` (D3D12-style build
  descriptions with geometry and post-build info);
- `CopyRaytracingAccelerationStructure` (with a copy mode, compaction
  included);
- `GetRaytracingAccelerationStructurePrebuildInfo`;
- `RehydrateRaytracingAccelerationStructureBatched2X`;
- `Set64BitMortonCodes`.

The calls are "dual-fed". The real builder still runs for software-RT
shaders, unless `VICTORY_NATIVE_RT_SUPPRESS_BUILDER=1`. Native D3D12 BLASes
are built from the geometry descriptions: dynamic ones directly, static
ones extracted on the GPU from rehydrated BVH4 buffers. TLASes are built by
patching the guest instance descriptors' BLAS addresses through a GPU hash
table.

**Traversal.** Shaders' `image_bvh*_intersect_ray` loops are pattern-matched:
- opaque, front/back-track and alpha-tested any-hit loops are lifted to SM
  6.6 inline `RayQuery`;
- any-hit loops stay on the emulated path on RDNA 4 by default;
- what does not match keeps the software traversal.

**Synchronization and lifetime.** All DXR work is queued as owned `DxrOp`
records on the guest list. It is replayed on the submission thread after
`card_before` uploads the dirty guest buffers and arenas. Retention is
deferred by fence, with BLAS liveness tracked by a GPU epoch sweep, and
acceleration structures are reclaimed from slabs.

**Duplication.**
- With the builder kept (the default), translated and native structures
  both exist: the arenas plus BLAS/TLAS. That is the price of the software
  fallback for shaders the lifter does not match.
- Suppressing the builder removes the duplicate, but only if every trace
  program is lifted.

**Relation to our native-DXR slice (`native-dxr`).** Our slice decodes
static bottom levels from the console nodes (read back) and answers root
box tests with RayQuery. The reference gets geometry from the builder calls
instead, which is more robust: no node-format assumptions and no root-pointer
question. It also covers dynamic structures.

**Plan.** On a new branch after this integration is validated in game:
1. Port the builder HLE first, observe-only. `VICTORY_BVH_CALL_CAPTURE`,
   integrated here, is already that observer. Each compaction copy can then
   be tied to the post-build info it used, which is the shared-slot
   question in [rt-overhaul.md](rt-overhaul.md).
2. Port the DXR manager and the RayQuery lifter.
3. Keep the translated builder as the fallback.

The companion's claimed figures (Series X with native DXR at 39-40 fps)
are its own measurements on its fork, not ours.

## Owner runs on the integrated build (6eee955, Series S, ray tracing on)

Logs: run-20261130-133147 (diagnostics, 4 min) and run-20261130-133637
(release, 3 min). Both ended normally, with no device loss and no allocation
failure.

- **Native frame rate** (`VICTORY_FRAME_METRICS`, batches of 1,200 presents):
  in the world, 26-32 fps; 1 % lows 7-19 fps; 0.1 % lows 2-15 fps. The
  first batches (57/42 fps) are menus and loading.
- **No regression shown.** The scenes had 5,000-6,800 draws a frame against
  about 4,000 in the 70b9a8e reruns. The settle causes are the same, and the
  card is 77-92 % busy in both builds: GPU-bound with ray tracing on. Not a
  same-scene comparison.
- **One CPU side for arenas:** `arena_backing_mib=0`, `arena_cpu_side_mib`
  1088-1152. The backing that would otherwise exist is the same 1.1 GB.
  Private memory was 21.7-22.9 GB.
- **Packed fingerprints:** `packed_replaced=0`, `packed_probed=0` in the
  windows seen. No same-header replacement happened there.
- **Stale draws:** about 1,400 draws sampled every 5 s. 398 of 399 reports
  were reads past mapped title pages with 0 bytes differing; one had
  2 bytes in an in-place buffer. No stale geometry was shown.
- **RR binding (`VICTORY_RR_TRACE`):** confirmed. (0, 464) is the stencil
  plane (format 22), (0, 688) the depth plane (format 21). Fixed in
  29f499a.
- **BVH builder calls:** batched builds of 16 structures; compaction copies
  in mode 1 (compact). Per-call detail comes with 29f499a
  (`VICTORY_BVH_CALL_CAPTURE=2`).
