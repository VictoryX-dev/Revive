# VictoryX Prebuilding Architecture Overhaul (Prebuild v2 — Final Remediation Architecture)

> **Status:** Experimental, startup-only, reversible via `VICTORY_PREBUILD_V2=1` (off by default; `VICTORY_PREBUILD_V2=0` preserves identical legacy behavior with zero added hot-path locking or raw queue dereferences). Standalone transient-zero correctness fix is independently reversible and A/B-capable via `VICTORY_NO_CACHE_ZEROS=1` (`VICTORY_AB=20,VICTORY_NO_CACHE_ZEROS` in diagnostics builds).
>
> **Verification scope:** All 20 `victory-prebuild` unit, regression, adversarial, and CPU-only primitive microbenchmark suites ran and passed on Linux (`x86_64-unknown-linux-gnu`). All Windows D3D12 integration code and 21 non-`#[ignore]` production-path tests in `victory-gpu` cross-compiled cleanly with `x86_64-pc-windows-gnu` (default and `--features diagnostics`, `--tests`, `0` errors, `0` new warnings). **Native Windows CI / WARP execution, physical GPU measurements, and gameplay A/B runs have NOT yet been executed on this Linux VM** and are strictly required before Review 3 or hardware sign-off (see [prebuild-v2-remediation-ledger.md](prebuild-v2-remediation-ledger.md)).

---

## 1. Crate Boundary & Production Utilization

Following Stage 5 (`F-12`) and Round 2 (`N-01`–`N-08`), `victory-prebuild/src/` contains **1,502 LOC across 5 focused production modules**, **every one of which is directly wired into and exercised by `victory-gpu`**:

| Module (`victory-prebuild/src/`) | LOC | Production Responsibility | Active `victory-gpu` Call Sites |
| :--- | :---: | :--- | :--- |
| `backing.rs` | 304 | `BackingId`, `canonical_loose_span`, unbounded `SpanOverlapIndex` with dynamic max-span tracking | `prebuild_v2.rs` (`BackingRegistry`), `shadow.rs` (`loose`, `exact`, `served_within`, `note_landing`, `on_shadow_retired`) |
| `coherence.rs` | 637 | Submission-ordered `CoherenceTracker`, multi-queue `QueueId` sync edges, `has_unsynchronized_cross_queue_write`, multi-interval `UseDefault`, conservative `GpuShaderUav -> RequiresSync`, CPU overwrite splitting, in-flight WAR reader hazards, unconditional fence retirement | `host/draw_inputs.rs` (`Inputs::v2_tracker`), `prebuild_v2.rs`, `host.rs` (`Host::submit`, `run_deferred`, `bury`), `queue.rs`, `queue/behind.rs`, `shadow.rs::copy_stale` |
| `eviction.rs` | 247 | `AdaptiveEvictionPolicy`, reuse- and reconstruction-cost-aware (`word_count`) TTL backoff (`8` -> `240` frames), soft/hard pressure tightening, victim ranking, bounded per-sweep `sweep_budget()` | `list.rs` (`SubmittedRecording`, `sweep_idle_recordings`, `shed_idle`), `shadow.rs::let_go_idle` |
| `transient_zero.rs` | 109 | `ranges_overlap`, `invalidate_overlapping_ranges`, `invalidate_copied_state` (clears both `copied.pages` and overlapping `copied.ranges`) | `shadow.rs` (`mark_pages_stale`, `copy_stale`), `host/send.rs::take` |
| `watch_plan.rs` | 163 | Reusable `WatchRangePlanner` with Win32 `AllocationBase` region tagging (`push_in_region`), strict-overlap coalescing (`region != 0 && a < last.1`), and `copy_into` lock-free handoff | `prebuild_v2.rs::plan_watch_ranges_into`, `host.rs::Host::submit` Pass 1 |
| `lib.rs` | 42 | Crate exports and shared constants (`PAGE_SIZE`, `SEGMENT_BYTES`) | All of the above |
| **Total `src/`** | **1,502** | **5/5 modules actively wired into `victory-gpu`** | **Direct production integration** |

---

## 2. Standalone Transient-Zero Guard (`VICTORY_NO_CACHE_ZEROS=1`)

Independently testable without enabling Prebuild v2 (`VICTORY_NO_CACHE_ZEROS=1`, registered in `ab::READ` for `VICTORY_AB` in diagnostics builds, and also implied when `VICTORY_PREBUILD_V2=1`):

1. **Preserving GPU / prior bytes & avoiding VRAM zero overwrites (`F-06`):**
   - `host::copy_mapped_preserving_from(dst, src, fallback, len)` preserves `fallback` bytes (authoritative GPU VRAM / prior shadow bytes) across both `read_sparse` and `read_pieces` unmapped guest holes.
   - `host::copy_mapped_valid_runs(dst, src, fallback, len)` returns `None` on the clean whole-read fast path and `Some(coalesced_mapped_runs)` when any unmapped hole occurred so:
     - `Shadow::copy` marks `changed` / `card_changed` **only** for mapped subranges (never uploading zeroed holes to VRAM even when `!keeps_card_stores()`).
     - `host/send.rs::take` trims hole subranges out of `copies[shadow_idx].runs` before direct upload (`VICTORY_CARD_READONLY_DIRECT=1`) and calls `shadow.mark_pages_stale(from, to)` so holes never overwrite live VRAM on that submission.
2. **Exact per-worker isolation & page + range invalidation (`F-06`):**
   - Thread-local `THREAD_SOURCE_ZEROS` + call-local `AtomicBool` in `Shadow::take_all` isolate transient-zero detection across `VICTORY_PREP_PIPELINE=1` worker threads.
   - On any hole under `no_cache_zeros()`, `transient_zero::invalidate_copied_state` clears **both** `copied.pages` and every overlapping cached whole-range entry in `copied.ranges`.

---

## 3. Atomic Unified Backing Identity & Overlap Coherence (`F-07`, `F-08`, `N-07`)

1. **Single-lock atomic `BackingRegistry` (`F-07`, `N-07`):**
   - `BackingId(shadow.id())` wraps `Shadow::id()` (strictly monotonic `u64`, zero ABA).
   - `prebuild_v2.rs` stores both `shadows: HashMap<BackingId, Weak<Shadow>>` and `spans: SpanOverlapIndex` inside a **single** `RwLock<BackingRegistry>`, eliminating lock-drop TOCTOU orphans between registration and retirement.
   - All live shadow creation paths (`shadow::loose`, `shadow::find` named buffers, and `shadow::exact` unaligned buffer views) register in `BackingRegistry`, and every retirement path (`Drop for Shadow`, `let_go_idle`, `unregister`, `in_place_let_go_marked`, loose replacement) atomically removes from both maps and invalidates `CoherenceTracker`.
2. **Canonical 4 MiB loose spans & unbounded cross-cell reuse (`F-08`):**
   - Single-cell asks collapse onto `(K * 4 MiB, 4 MiB)`; cross-cell views map via `canonical_loose_span` onto `(K * 4 MiB, (m + 1) * 4 MiB)`.
   - Under `VICTORY_PREBUILD_V2=1`, `shadow::served_within` scans back by `MAX_LOOSE_LEN` without `.take(16)` truncation, accepts `unsized_ask == true`, gates `within_came`/`within_counts` on `within() || prebuild_v2::on()`, and fans out staleness to overlapping live siblings via `note_landing` and `on_guest_remap`.

---

## 4. Submission-Ordered GPU Coherence & Bounded Draw-Input Merging (`F-01`, `F-02`, `F-03`, `F-09`, `N-03`, `N-05`, `N-06`)

1. **Per-list recording isolation & preserved tracking across known copies (`F-03`, `N-03`):**
   - Recording-time `HostList::draw_input` never mutates global `CoherenceTracker`; each `HostList` owns a private `Inputs::v2_tracker` honoring `can_alias_inputs(p)` via `DrawInputScope`.
   - `Deferred::title_written_caches()` clears refresh/fill caches and legacy single-writer state while preserving `v2_tracker` / `v2_writers` across known `place_copy` (`exact`) and `defer_copy` steps (`N-03`), whereas opaque `Step::Run` / unknown writers still call full `Deferred::title_written()`.
2. **Bounded, state-safe `RequiresSync` subrange merges (`F-01`, `N-06`):**
   - `HostList::merge_draw_input_subrange` validates `[guest_addr, guest_addr + len)` strictly inside both `dst.span()` and `src.span()` and requires Enhanced Barriers (`targeted(host, &self.list)`), returning `false` (falling back to `emit_coherence_barrier()`) rather than ever issuing an out-of-bounds copy or leaking legacy `D3D12_RESOURCE_STATE_COPY_DEST`.
   - After merging subranges into `default`, `LocalResolution::MergeSubranges` marks `note_gpu_uav_write()` and updates `Inputs::v2_tracker` to point merged subranges at `default_id` without pushing redundant `Step::GpuWrite` write-backs; `CoherenceTracker::resolve_draw_input_in_context` resolves multiple visible intervals targeting `default_backing` directly to `InputResolution::UseDefault` (zero redundant merges on subsequent draws).
3. **Exact per-queue fence synchronization & `VICTORY_RELAY=2` overlap (`F-02`, `N-05`):**
   - `Host::submit` stamps per-queue `LAST_SUBMISSION_BY_QUEUE` under `self.submitted` (`note_queue_submitted`); `note_queue_signal` reads that producer queue's own last submission ID (never global `STARTED`).
   - `note_queue_wait` synchronizes per producer queue strictly to the **earliest** (`min(host_sub)`) signal with `v >= fence_val`, preventing `Wait(F, 1)` from falsely granting authority for a later `Signal(F, 2)`.
   - `queue/behind.rs::Job::take_along` splits `Job::Joined` on `Job::Wait` only when `has_cross_queue_signal` is true, applying real cross-queue waits in exact execution order inside `Job::go` without hurting same-queue batching.
   - `submission_has_coherence_hazard(..., own.as_ref())` respects `own = self.card_steps(runs)` (`VICTORY_RELAY=2`): on `own.list()` it checks only unsynchronized cross-queue writes (`submission_read_requires_cross_queue_sync`), and on `runs` it skips steps taken via `own.takes(list, i)`.
   - `Shadow::copy_stale` records CPU overwrites (`record_cpu_copy`) across all copied runs (both write-watched and unwatched/view buffers).
   - `host.rs::bury` unconditionally retires fences across `DIRECT`/`COMPUTE`/`COPY` via `on_fence_landed`.
4. **Hardened concurrent replay classification (`F-09`, `F-14`):**
   - `HostList::note_gpu_uav_write()` runs at the top of `Shadow::gpu_writes_inner` before `self.place.is_some()` and `self.card_keeps()` early returns; `HostList::is_concurrent_replay_safe()` reads an `AtomicBool` with zero mutex locks.

---

## 5. Guest-Safe, UAF-Safe Compact Lifetime & Bounded `frame::current()` Eviction (`F-04`, `F-05`, `F-10`, `N-01`, `N-02`)

1. **Zero COM pinning & concurrent-release UAF protection (`F-04`, `N-01`):**
   - `CompactRecording` holds zero guest COM references (`add_ref_alive` deleted); weak `COMPACT_WATCHERS` invalidate immediately on `refs: 1 -> 0` in `object::release_with` (using a lock-free `OnceLock::get()` fast path when V2 is off).
   - Every synchronous and asynchronous `CompactRecording::rematerialize()` acquires an RAII `RematerializeBarrier` (synthetic `UNTRANSLATED` token, `SeqCst`) **before** checking `is_invalidated()`, aborts `translate()` on mid-flight invalidation, and re-checks `is_invalidated()` post-translate and inside `SubmittedRecording::rematerialize_into()` before publishing `*guard = Some(rebuilt)`.
   - `CompactRecording::build` strips dead overwritten `RESET`/`SET_PIPELINE` PSOs and validates `TARGETS`/`CLEAR_RTV`/`CLEAR_DSV` resources through authoritative `resource::is_live_resource()` / `shadow::is_live_buffer()` registries instead of raw pointer probing.
   - `PendingSubmitLease` (RAII `pending_submits` counter on `SubmittedRecording`) is acquired in `thin::submitted()` before checking `needs_rematerialization` and carried inside `queue/behind.rs::Job::Lists` until `Job::unfold()` increments `active_flights`, preventing eviction—even under `hard_pressure`—between scheduling, prewarming, and execution.
2. **Fail-loud rematerialization (`F-05`):**
   - `RematerializeError` (`Invalidated`, `NoHost`, `HostListAllocFailed`, `EmptyOrInvalidStream`) propagates explicitly; `acquire_materialized()` retries once after bounded `shed_idle_host_lists()` on `HostListAllocFailed`; unrecoverable errors invoke `crate::host::fail(...)`.
3. **Real `frame::current()` bounded cost-aware eviction (`F-10`, `N-02`):**
   - `SubmittedRecording` uses zero-overhead `RecordingBody::Pinned` when V2=0.
   - Under V2=1, all eviction timestamps use `crate::frame::current()` (never packed `host::moment()`); `prewarm()` stamps `last_used_frame = crate::frame::current()`.
   - `AdaptiveEvictionPolicy` incorporates reconstruction cost (`word_count` scaling via `cost_scale_words`) into TTL backoff (`8` -> `240` frames) and returns a bounded per-sweep `(max_evictions, target_bytes)` `sweep_budget()` so `list::sweep_idle_recordings()` evicts highest-`victim_score()` candidates incrementally without frame-time spikes.

---

## 6. Unified Close-Time Prep & Win32 `AllocationBase` Watch Planning (`F-11`, `F-13`, `N-08`)

- **Single close-time summary (`F-11`):** `host/fold.rs::on()` includes `prebuild_v2::on()` so one close-time `Fold` accelerates all 4 `Host::submit` passes.
- **Win32 `AllocationBase`-aware non-blocking watch planning (`F-13`, `N-08`):** `Host::submit` Pass 1 calls `prebuild_v2::plan_watch_ranges_into(spans.into_values(), &mut ranges)`, which:
  1. Uses a zero-syscall fast path when sorted spans do not strictly overlap.
  2. When spans strictly overlap, splits each overlapping span along actual Win32 `VirtualQuery` (`AllocationBase` + `RegionSize` + `MEM_COMMIT`) boundaries and tags each piece with its `AllocationBase` (`region_id`) in `WatchRangePlanner::push_in_region`, ensuring a cross-reservation loose span (`S_cross`) can **never** merge with and poison a valid write-watched neighbor (`S_valid`).
  3. Copies planned ranges into the caller's stack-owned `Vec<(usize, usize)>` and drops the scratch mutex immediately before `watch::ask_once` or GPU `settle()` waits.

---

## 7. CPU-Only Primitive Microbenchmarks (NOT Windows D3D12 Runtime Performance)

> **Explicit Scope Disclaimer (`F-12`):** Measured by `cargo run --release -p victory-prebuild --example prebuild_bench` on Linux (`x86_64-unknown-linux-gnu`) after fixing `out.clear()` in Benchmark 1 (`ff8408f`). These numbers measure **only** pure-Rust CPU primitive overhead and do **NOT** represent Win32 `GetWriteWatch`, D3D12 submission latency, WDDM commit, or gameplay frame times.

| Primitive Benchmarked (`victory-prebuild`) | Workload | Linux CPU Median (Release) | Corresponding `victory-gpu` Call Site |
| :--- | :--- | :---: | :--- |
| `canonical_loose_span` + `SpanOverlapIndex` | 10,000 lookups over 128 backings (`out.clear()` fixed) | `647.6 us` (`64.8 ns/op`) | `shadow.rs::loose` / `served_within` / `note_landing` |
| `WatchRangePlanner` (reused scratch) | 200 submissions x 256 spans | `341.1 us` (`1.71 us/submit`) | `host.rs::Host::submit` Pass 1 (`plan_watch_ranges_into`) |
| `CoherenceTracker` | 1,000 writes + 1,000 resolves + fence retire | `483.0 us` | `host/draw_inputs.rs`, `host.rs::run_deferred` / `bury` |
| `AdaptiveEvictionPolicy` sweep | 500 closed recordings | `2.36 us` | `list.rs::sweep_idle_recordings` |
| `transient_zero::invalidate_copied_state` | 1,000 page + range invalidations | `12.6 us` | `shadow.rs::mark_pages_stale` / `copy_stale` |

---

## 8. Validation Roadmap (Required Before Hardware Sign-Off)

1. **Tier 3 — Full Native Windows CI & WARP Execution:** Run all commands in [prebuild-v2-remediation-ledger.md Section 5](prebuild-v2-remediation-ledger.md#5-exact-native-windows-ci--warp-verification-commands) until `Format`, `Clippy`, `Tests`, and `Tests (diagnostics)` are 100% green with zero new exemptions.
2. **Review 3 — Independent Adversarial Audit:** Re-audit `arch/prebuilding-overhaul` against `F-01`–`F-17` and `N-01`–`N-08` once Windows CI is green.
3. **Tier 4A — Standalone `VICTORY_NO_CACHE_ZEROS=1` Hardware A/B:** Validate `VICTORY_AB=20,VICTORY_NO_CACHE_ZEROS` independently on live streaming/traversal scenes.
4. **Tier 4B — Controlled Startup-Only `VICTORY_PREBUILD_V2` Hardware A/B:** Measure `VICTORY_PREBUILD_V2=0` vs `=1` on native Windows hardware (submitting-thread `ms/frame`, duplicate copies, `idle evicted` / `rematerialized`, WDDM commit peak, P99/0.1% lows, visual correctness).
