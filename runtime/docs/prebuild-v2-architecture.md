# VictoryX Prebuilding Architecture Overhaul (Prebuild v2 — Post-Remediation Architecture)

> **Status:** Experimental, startup-only, reversible via `VICTORY_PREBUILD_V2=1` (off by default; `VICTORY_PREBUILD_V2=0` preserves identical legacy behavior with zero added hot-path locking). Standalone transient-zero correctness fix is independently reversible and A/B-capable via `VICTORY_NO_CACHE_ZEROS=1` (`VICTORY_AB=20,VICTORY_NO_CACHE_ZEROS` in diagnostics builds).
>
> **Verification scope:** All `victory-prebuild` unit, regression, adversarial, and CPU-only primitive microbenchmark suites ran on Linux (`x86_64-unknown-linux-gnu`). All Windows D3D12 integration code and 17 non-`#[ignore]` production-path tests in `victory-gpu` cross-compiled cleanly with `x86_64-pc-windows-gnu` (default and `--features diagnostics`, `--tests`, 0 errors, 0 new warnings). **Native Windows WARP execution, physical GPU measurements, and gameplay A/B runs have NOT yet been executed** and are gated on Windows CI + a follow-up independent adversarial review (see [prebuild-v2-remediation-ledger.md](prebuild-v2-remediation-ledger.md)).

---

## 1. Crate Boundary & 100% Active Production Utilization

Following Stage 5 remediation (`F-12`), all unintegrated standalone model code (`planner.rs`, `page_store.rs`, `template.rs`, ~2,490 LOC) was deleted. `victory-prebuild/src/` now contains **1,360 LOC across 5 focused production modules**, **every one of which is directly wired into and called by `victory-gpu`**:

| Module (`victory-prebuild/src/`) | LOC | Production Responsibility | Active `victory-gpu` Call Sites |
| :--- | :---: | :--- | :--- |
| `backing.rs` | 304 | `BackingId`, `canonical_loose_span`, unbounded `SpanOverlapIndex` with dynamic max-span tracking | `prebuild_v2.rs`, `shadow.rs` (`loose`, `served_within`, `note_landing`, `on_shadow_retired`) |
| `coherence.rs` | 597 | Submission-ordered `CoherenceTracker`, multi-queue `QueueId` sync edges, conservative `GpuShaderUav -> RequiresSync`, CPU overwrite splitting, in-flight WAR reader hazards, unconditional fence retirement | `host/draw_inputs.rs` (private per-list `Inputs::v2_tracker`), `prebuild_v2.rs`, `host.rs` (`Host::submit`, `run_deferred`, `bury`), `queue.rs`, `queue/behind.rs`, `shadow.rs::copy_stale` |
| `eviction.rs` | 195 | `AdaptiveEvictionPolicy`, reuse-aware TTL backoff (`8` -> `240` frames), soft/hard pressure tightening, victim ranking | `list.rs` (`SubmittedRecording`, `sweep_idle_recordings`, `shed_idle`), `shadow.rs::let_go_idle` |
| `transient_zero.rs` | 109 | `ranges_overlap`, `invalidate_overlapping_ranges`, `invalidate_copied_state` (invalidates both `copied.pages` and overlapping `copied.ranges`) | `shadow.rs` (`mark_pages_stale`, `copy_stale`), `host/send.rs::take` |
| `watch_plan.rs` | 113 | Reusable `WatchRangePlanner` merging strictly overlapping spans (`a < last.1`) while preserving touching Win32 `VirtualAlloc` reservations (`a == last.1`) | `prebuild_v2.rs::plan_watch_ranges`, `host.rs::Host::submit` Pass 1 |
| `lib.rs` | 42 | Crate exports and shared constants (`PAGE_SIZE`, `SEGMENT_BYTES`) | All of the above |
| **Total `src/`** | **1,360** | **5/5 modules actively wired into `victory-gpu`** | **100% module utilization** |

---

## 2. Standalone Transient-Zero Guard (`VICTORY_NO_CACHE_ZEROS=1`)

Independently testable without enabling Prebuild v2 (`VICTORY_NO_CACHE_ZEROS=1`, registered in `ab::READ` for `VICTORY_AB` in diagnostics builds, and also implied when `VICTORY_PREBUILD_V2=1`):

1. **Preserving GPU / prior bytes on unmapped guest holes (`F-06`):**
   - `host::copy_mapped_preserving_from(dst, src, fallback, len)` copies mapped guest bytes while preserving `fallback` bytes (authoritative GPU VRAM / prior shadow data) in any unmapped hole instead of overwriting with zeros, returning `true` when any hole occurred.
   - Wired across `Shadow::take`, `take_landed`, `take_diff`, `copy`, `update_free`, `ordered_put`, `promote`, `copy_stale` (`shadow.rs`) and deferred reads in `host/send.rs::take`.
2. **Exact per-worker isolation & page + range invalidation (`F-06`):**
   - `host::copy_mapped` / `copy_mapped_preserving_from` increments a thread-local `THREAD_SOURCE_ZEROS` counter on `!title_dst` unmapped holes; `Shadow::take_all` tracks per-call / per-`wide_each` worker holes via a call-local `AtomicBool` (eliminating cross-shadow false positives under `VICTORY_PREP_PIPELINE=1`).
   - On any hole under `no_cache_zeros()`, `transient_zero::invalidate_copied_state` clears **both** `copied.pages` and every overlapping cached whole-range entry in `copied.ranges` (preventing stale range freshness stamps from masking transient holes on subsequent refreshes).

---

## 3. Unified Backing Identity & Cross-Segment Overlap Coherence (`F-07`, `F-08`)

1. **Single authoritative ABA-free backing identity (`F-07`):**
   - `BackingId(shadow.id())` wraps `Shadow::id()` (strictly monotonic process-wide `u64`), eliminating pointer-keyed ABA collisions and duplicate segment tables.
   - `prebuild_v2.rs` holds only non-owning `Weak<Shadow>` in `SHADOWS` alongside `SPAN_INDEX: SpanOverlapIndex`.
   - Every retirement path (`Drop for Shadow`, `shadow::let_go_idle`, `shadow::unregister`, `shadow::in_place_let_go_marked`, and loose replacement in `shadow::loose`) calls `prebuild_v2::on_shadow_retired(shadow.id())`, immediately pruning `SHADOWS`, `SPAN_INDEX`, and `CoherenceTracker`.
2. **Canonical 4 MiB loose spans & unbounded cross-cell reuse (`F-08`):**
   - Single-cell loose asks inside cell `K` collapse onto `(K * 4 MiB, 4 MiB)`. Cross-cell views spanning cells `K..=K+m` map via `canonical_loose_span(address, end)` onto one contiguous `(K * 4 MiB, (m + 1) * 4 MiB)` span.
   - Under `VICTORY_PREBUILD_V2=1`, `shadow::served_within` scans back by `MAX_LOOSE_LEN` (removing the `.take(16)` truncation and single-cell limit), accepts `unsized_ask == true`, and gates both `within_came` deduplication and `within_counts` pruning on `within() || prebuild_v2::on()`.
   - `shadow::note_landing` and `prebuild_v2::on_guest_remap` fan out `mark_pages_stale` to all overlapping live sibling shadows via `SpanOverlapIndex::overlapping_siblings`, maintaining explicit overlap coherence across partially overlapping multi-cell windows and named buffers.

---

## 4. Submission-Ordered GPU Coherence & Same-List Draw-Input Routing (`F-01`, `F-02`, `F-03`, `F-09`)

1. **Zero recording-time mutation of global coherence (`F-03`):**
   - Because 8 `victory-list-*` translator threads record command lists concurrently and out of submission order (and closed lists may be abandoned or replayed multiple frames later), recording-time `HostList::draw_input` **never queries or mutates the global `CoherenceTracker`**.
   - Instead, each `HostList` owns a private per-list `Inputs::v2_tracker` (`host/draw_inputs.rs`) that tracks multiple disjoint same-list exact GPU copies (`Shadow::gpu_writes_exact_copy` in `host/place.rs`), splits intervals on same-list `defer_copy`, strictly enforces `can_alias_inputs(p)` via `DrawInputScope` / `invalidate_draw_inputs()`, and treats unknown shader UAV writes conservatively as `InputResolution::RequiresSync`.
2. **Explicit `InputResolution::RequiresSync` handling (`F-01`):**
   - On `RequiresSync` in `HostList::draw_input` (e.g., partial overlap or multiple same-list exact copies), `HostList::merge_draw_input_subrange` emits explicit D3D12 `CopyBufferRegion` subrange merges from each covering writer into the default backing followed by targeted/global barriers (`emit_coherence_barrier`).
   - When `draw_input` successfully aliases to a writer (`aliased == true`), `draw.rs` skips redundant `shadow.refresh` calls on the default backing.
3. **Submission-ordered global coherence, multi-queue sync, WAR hazards, and unconditional retirement (`F-02`):**
   - Global `CoherenceTracker` is published strictly in actual submission order on `victory-submit` inside `Host::submit` -> `run_deferred`: `Step::Placed` publishes `ExactGpuCopy`, `Step::GpuWrite` publishes conservative `GpuShaderUav`, and `fold::refreshes` registers in-flight readers via `register_in_flight_reader`.
   - Real queue kinds (`DIRECT`, `COMPUTE`, `COPY`) are scoped via `enter_submit_queue`; `queue.rs` and `queue/behind.rs` wire `note_queue_signal` and `note_queue_wait` into `CoherenceTracker::record_queue_sync`; `Host::wait_ahead` wires `note_copy_queue_sync`.
   - Before refreshing in `Host::submit`, `submission_has_coherence_hazard` checks for cross-backing / unsynchronized cross-queue write-to-read hazards and cross-queue write-after-read (WAR) hazards against active in-flight readers, triggering an explicit `self.settle(...)` + `watch::ask_once(...)` when needed.
   - Write-watch detected guest CPU writes in `Shadow::copy_stale` supersede GPU intervals via `record_cpu_copy`.
   - `host.rs::bury` unconditionally retires completed fences in `prebuild_v2::on_fence_landed(finished)` across all queues (`retire_through`, `retire_queue_through` for `DIRECT`/`COMPUTE`/`COPY`), prunes landed fence signals, and sweeps expired weak shadows.
4. **Hardened concurrent replay classification (`F-09`, `F-14`):**
   - `HostList::mark_gpu_uav_write()` is called at the very top of `Shadow::gpu_writes_inner` **before** `self.place.is_some()` and `self.card_keeps()` early returns, so in-place and `VICTORY_WC_NO_BACK=1` UAV writers are never misclassified as concurrent-replay-safe.
   - `HostList::close()` precomputes `concurrent_replay_safe = !self.has_mutable_replay_state()` once into an `AtomicBool` (checking `has_gpu_uav_write`, `has_draw_input_writer`, `deferred.ahead_waits`, `states`/`stencil_states`/`twins`/`prelude`, mutable `Step`s, readbacks, and diagnostics `stamps`/`fsr_color`).
   - `HostList::is_concurrent_replay_safe()` checks `prebuild_v2::on()` and loads the `AtomicBool` with **zero mutex locks** — zero hot-path overhead when `VICTORY_PREBUILD_V2=0`.

---

## 5. Guest-Safe Compact Retention, Fail-Loud Rematerialization & Adaptive Off-Lane Eviction (`F-04`, `F-05`, `F-10`)

1. **Zero COM refcount pinning (`F-04`):**
   - `CompactRecording` **never calls `AddRef` / `add_ref_alive` on guest COM objects**.
   - Instead, `CompactRecording::build` (gated on `host::retire_by_owner()` and bounds-checked across all referenced thin opcodes including `BARRIER` and `resource::is_resource`-validated `RtvRecord`/`DsvRecord` entries) registers weak watchers in `COMPACT_WATCHERS` and verifies `references > 0` in Dekker order while `UNTRANSLATED` protects the stream.
   - The instant a guest calls `Release()` and an object's refcount transitions `1 -> 0` in `object::release_with`, `thin::on_guest_object_released(address)` immediately marks watching compact recordings `invalidated = true` — preserving immediate guest `Release() == 0` unregistration from `shadow::BUFFERS` and `resource::TEXTURES`.
   - `thin::Recording::drop` calls `list::clear_back_recording`, dropping `submitted`, `compact`, `uploads`, `earlier`, and `gate` before recycling `back` into `BACKS`.
2. **Fail-loud rematerialization (`F-05`):**
   - `CompactRecording::rematerialize()` returns `Result<Materialized, RematerializeError>` (`Invalidated`, `NoHost`, `HostListAllocFailed`, `EmptyOrInvalidStream`).
   - `boxed_for_rematerialize()` initializes `host: None` (avoiding D3D12 `E_FAIL` on resetting an already-open list), translates the leading `RESET` opcode first, and verifies `temp.host.is_some()` immediately.
   - `SubmittedRecording::acquire_materialized()` performs a bounded `shed_idle_host_lists()` + single retry on `HostListAllocFailed`; unrecoverable failures in `detach()` / `detach_parts()` invoke `crate::host::fail(...)` instead of silently discarding command lists.
3. **Adaptive lazy eviction & off-lane rematerialization (`F-10`):**
   - When `VICTORY_PREBUILD_V2=0`, `SubmittedRecording` uses `RecordingBody::Pinned` (zero eviction mutex or flight tracking overhead).
   - When `VICTORY_PREBUILD_V2=1`, `SubmittedRecording::release_flight()` never evicts eagerly; it records `last_used_frame` so periodic sweeps (`list::sweep_idle_recordings`, wired into `shadow::let_go_idle()` and `list::shed_idle()`) evaluate `AdaptiveEvictionPolicy` (base idle TTL 8 frames, reused exponential backoff `16 << remat_count.min(4)` capped at 240 frames, soft pressure `/4`, hard pressure immediate, victim ranking by `root_bytes / (word_count + 1)`).
   - When an evicted closed recording is submitted again, `thin::submitted()` dispatches rematerialization onto the 8-thread `victory-list-*` worker pool (protected by `begun`/`translated`) so `victory-submit` avoids synchronous full command-list re-translation.

---

## 6. Unified Close-Time Prep & Reservation-Safe Watch Planning (`F-11`, `F-13`)

- **Single close-time summary (`F-11`):** `HostList::compile_prebuild_template()` and `HostList::template` were removed. `host/fold.rs::on()` now returns `crate::asked!("VICTORY_LIST_FOLD") || crate::prebuild_v2::on()`, so a single close-time `self.fold()` accelerates all 4 `Host::submit` passes with full `VICTORY_PREP_PIPELINE` parity.
- **Reservation-safe dynamic watch planning (`F-13`):** In `Host::submit` Pass 1 (`watch::ask_once`), `fold::refreshes` dynamically evaluates `shadow.asked_ahead()` at submission time (so `GUARDED`/`NOT_WATCHED` transitions are never frozen stale at `Close()`). Under `VICTORY_PREBUILD_V2=1`, dynamic spans feed the reusable `WatchRangePlanner` (`prebuild_v2::plan_watch_ranges`), which coalesces strictly overlapping spans (`a < last.1`) with zero per-submission `Vec` reallocations while **never** merging merely touching 64 KiB spans (`a == last.1`) across distinct Win32 `VirtualAlloc` reservations.

---

## 7. CPU-Only Primitive Microbenchmarks (NOT Windows D3D12 Runtime Performance)

> **Explicit Scope Disclaimer (`F-12`):** The numbers below were measured by `cargo run --release -p victory-prebuild --example prebuild_bench` on Linux (`x86_64-unknown-linux-gnu`). They measure **only** the pure-Rust CPU overhead of the 5 data-structure primitives in `victory-prebuild` to verify low algorithmic overhead. They do **NOT** measure Win32 `GetWriteWatch` syscall time, `copy_mapped` bandwidth, D3D12 submission latency, WDDM commit savings, or gameplay frame times.

| Primitive Benchmarked (`victory-prebuild`) | Workload | Linux CPU Median (Release) | Corresponding `victory-gpu` Call Site |
| :--- | :--- | :---: | :--- |
| `canonical_loose_span` + `SpanOverlapIndex` | 10,000 lookups over 128 backings | `750.9 us` (`75.1 ns/op`) | `shadow.rs::loose` / `served_within` / `note_landing` |
| `WatchRangePlanner` (reused scratch) | 200 submissions x 256 spans | `254.3 us` (`1.27 us/submit`) | `host.rs::Host::submit` Pass 1 (`plan_watch_ranges`) |
| `CoherenceTracker` | 1,000 writes + 1,000 resolves + fence retire | `461.4 us` | `host/draw_inputs.rs`, `host.rs::run_deferred` / `bury` |
| `AdaptiveEvictionPolicy` sweep | 500 closed recordings | `1.91 us` | `list.rs::sweep_idle_recordings` |
| `transient_zero::invalidate_copied_state` | 1,000 page + range invalidations | `12.6 us` | `shadow.rs::mark_pages_stale` / `copy_stale` |

---

## 8. Validation Roadmap (Required Before Hardware Sign-Off)

1. **Tier 3 — Native Windows CI & WARP Execution:** Run all commands in [prebuild-v2-remediation-ledger.md Section 4](prebuild-v2-remediation-ledger.md#4-exact-windows-ci--warp-verification-commands) (including all 17 non-`#[ignore]` `victory-gpu` remediation tests under default and `--features diagnostics`, plus `scripts/ci.ps1 -Step fmt`, `-Step clippy`, and `-Step test`).
2. **Independent Follow-Up Adversarial Review:** Re-audit `arch/prebuilding-overhaul` against all 17 findings (`F-01`–`F-17`) before enabling physical GPU testing.
3. **Tier 4A — Standalone `VICTORY_NO_CACHE_ZEROS=1` Hardware A/B:** Validate `VICTORY_AB=20,VICTORY_NO_CACHE_ZEROS` independently on streaming/traversal scenes, checking `transient-zero guard per frame` logs and visual geometry stability.
4. **Tier 4B — Controlled Startup-Only `VICTORY_PREBUILD_V2` Hardware A/B:** Compare `VICTORY_PREBUILD_V2=0` vs `VICTORY_PREBUILD_V2=1` (alongside validated defaults `VICTORY_THIN=1 VICTORY_ASYNC_SUBMIT=1 VICTORY_RELAY=2 VICTORY_SHARED_ALLOCATORS=1 VICTORY_RETIRE_BY_OWNER=1 VICTORY_WINDOW_HOLDS=1`, and separately with `VICTORY_PREP_PIPELINE=1 VICTORY_ASK_BETWEEN=1`), measuring submitting-thread `ms/frame`, duplicate copies, `Holder::RootSent` / `idle evicted` / `rematerialized` telemetry, WDDM commit peak, P99/0.1% lows, and rendering correctness.
