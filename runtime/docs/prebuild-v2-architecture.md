# VictoryX Prebuilding Architecture Overhaul (Prebuild v2 — Phase 1 & Phase 2)

> **Status:** Experimental, reversible via `VICTORY_PREBUILD_V2=1` (off by default; `VICTORY_PREBUILD_V2=0` preserves identical legacy behavior). Standalone transient-zero correctness fix also independently reversible via `VICTORY_NO_CACHE_ZEROS=1` (off by default; A/B-capable in diagnostics builds).
>
> **Verification scope:** All `victory-prebuild` unit, regression, adversarial, and synthetic release benchmark suites ran on Linux (`x86_64-unknown-linux-gnu`). All Windows D3D12 integration code in `victory-gpu` was cross-checked with `x86_64-pc-windows-gnu` (both default and `--features diagnostics`, with `--tests`). Native Windows D3D12 / GPU hardware execution and idle-memory A/B measurements remain to be executed on Windows hardware (see Section 9).

---

## 1. Strong-Reference Audit of Closed Idle Command Lists

Before Phase 2, a closed command list kept alive by the title (`List.submitted: Mutex<Option<Arc<SubmittedRecording>>>`) pinned every host D3D12 object and backing window until `List::reset()` or `List::drop()`, because baked D3D12 command lists hard-coded host GPU VAs and could not be re-recorded.

Every strong reference audited across `list.rs`, `host.rs`, `draw.rs`, `upload.rs`, `host/cmdalloc.rs`, and `descriptor/host.rs`:

| Owner | Field | Concrete Type | What It Pins | Required While In-Flight? | Released On Idle Eviction (Phase 2)? |
|---|---|---|---|---|---|
| `SubmittedRecording` | `materialized` (`parts`) | `Vec<Arc<SubmittedPart>>` | One per cut part (`HostList`) | Yes (until GPU fence lands) | **Yes** (`guard.take()` once `active_flights == 0`) |
| `SubmittedPart` | `host` | `Option<HostList>` | `ID3D12GraphicsCommandList`, `allocator`, `using`/`prelude_using` (`cmdalloc::Use`), `prelude` | Yes | **Yes** (`SubmittedPart::drop` calls `list.reset()` and returns `HostList` to `IDLE` pool; releases `cmdalloc::Use`!) |
| `HostList` | `deferred.copies` | `Vec<Step>` (`Refresh(Arc<Shadow>,..)`, `GpuWrite(Arc<Shadow>,..)`, `Placed`, `Texture`) | Strong `Arc<Shadow>` for every loose window & buffer touched + texture staging | Yes | **Yes** (dropped in `HostList::reset`) |
| `HostList` | `deferred.fold` | `Option<Fold>` (`all: Vec<(Arc<Shadow>, ..)>`) | Duplicate strong `Arc<Shadow>` per copy refreshed | During `Host::submit` | **Yes** (dropped in `HostList::reset`) |
| `HostList` | `deferred.uploads` | `Vec<uppool::Held>` | Upload heap `ID3D12Resource`s | Yes | **Yes** (returned to `uppool` on `HostList::reset`) |
| `HostList` | `deferred.kept` / `held` | `Vec<IUnknown>` / `Vec<Arc<dyn Any>>` | Pipelines, root sigs, heaps, barrier targets | Yes | **Yes** (dropped in `HostList::reset`) |
| `HostList` | `deferred.backs` / `texture_backs` / `card_after_ahead` | `Vec<(ID3D12Resource, ..)>` / `Vec<Back>` / `Vec<Arc<HostTexture>>` | Readback buffers & texture targets | Until landing reads them back | **Yes** (returned to readback pool on `HostList::reset`) |
| `HostList` | `title_heaps`, `states`, `stencil_states`, `twins` | `Arc<HostHeap>`, `Arc<HostTexture>`, `Arc<Twin>` | Bound descriptor heaps & tracked texture states | Yes | **Yes** (cleared in `HostList::reset`) |
| `HostList` | `scratch` | `Mutex<Scratch>` | Upload scratch chunks (expanded vertices) | Yes | **Yes** (returned to `scratch_pool` on `HostList::reset`) |
| `HostList` | `budget`, `card_budget`, `indirect_args`, `batch_args` | D3D12 `ID3D12Resource`s | Indirect clamping buffers (64 KiB+ each) | Yes | **Yes** (recycled with `HostList` / `batch_args` pool) |
| `SubmittedRecording` | `_uploads` | `Arc<Vec<Upload>>` | Guest `allocate_upload` low-address arena blocks (`[4 GiB, 2^37)`) | **Always until `List::reset()` / `Drop`** (guest CPU wrote arbitrary bytes directly into those raw addresses) | **No — intentionally persistent** outside `Materialized`; holds zero `Arc<Shadow>`, `HostList`, or `HostHeap` refs |
| `RecordingMemory` | `_state.descriptors` | `RecordingDescriptors` (`Vec<Arc<HostHeap>>` + `(heap, first, count)`) | Dynamic descriptor heap slots (`HostHeap::dynamic`) | Yes | **Yes** (`RecordingDescriptors::drop` calls `HostHeap::release(first, count)` immediately on eviction!) |
| `RecordingMemory` | `_state.root_srv_slots`, `_state.root_uav_slots` | `RootSlots` (`HashMap<(usize, u64), (u32, Option<Arc<Shadow>>)>`) | **Primary idle window leak (`SENT_KEEPS` / `Holder::RootSent`)**: pins loose `Arc<Shadow>` windows | Yes | **Yes** (`RootSlots::drop` immediately decrements `Shadow::root_holds` and releases every `Arc<Shadow>`!) |
| `RecordingMemory` | `_state.window`, `_state.batch`, `_state.fresh_tables` | Indirect clamping / dynamic table caches | Cached per-list draw state | Yes | **Yes** (dropped with `RecordingMemory`) |

---

## 2. Compact Persistent Recording Retention, Idle Eviction & Safe Rematerialization

Implemented in `runtime/crates/victory-gpu/src/list/thin.rs` and `runtime/crates/victory-gpu/src/list.rs` behind `VICTORY_PREBUILD_V2=1`:

1. **Compact Capture (`thin::CompactRecording::build`)**:
   - In `thin::Recording::run()`, when a thin stream reaches `CLOSE` under `VICTORY_PREBUILD_V2=1` (and was neither abandoned nor touched by `thin::for_external()`), `CompactRecording::build()` flattens the chunked `Vec<u64>` stream into an immutable `Arc<[u64]>`, stripping `UPLOAD` opcodes (because `SubmittedRecording::_uploads` owns guest `Upload` arenas persistently and must never re-run `Box::from_raw`).
   - **COM Object Lifetime Safety (Zero Use-After-Free):** `CompactRecording::build()` executes **before** `thin::translated(self.number)` releases `UNTRANSLATED` protection and **before** `self.done` publishes the recording. It walks all 13 thin opcodes that can contain title COM `This` pointers (`RESET`, `SET_PIPELINE`, `HEAPS`, `BARRIER` transition/aliasing/UAV, `TARGETS` RTV+DSV `RtvRecord`s, `CLEAR_RTV`, `CLEAR_DSV`, `COPY_BUFFER`, `COPY_RESOURCE`, `COPY_RESOURCE_X`, `COPY_TEXTURE`, `RESOLVE`, `RESOLVE_QUERIES`, `EXECUTE_INDIRECT`) and pins each distinct non-null object via `crate::object::add_ref_alive()`.
   - If **any** referenced COM object has already dropped to refcount `0` (waiting in `object::DEFERRED`), capture rolls back all taken refs, increments `pinned_released_object`, and leaves `compact = None` so the recording stays safely pinned with its materialized host state.
   - If `thin::for_external()` recorded external host API commands (FSR/DLSS/Streamline) directly onto the back list, `external_touched` is set and the recording stays pinned (`pinned_external`), guaranteeing no external rendering command is ever dropped.
   - Importantly, loose guest memory windows (`Shadow`, the source of 1.0–1.6 GB of `Holder::RootSent` retention) are addressed purely by raw 64-bit guest addresses (`u64`), NOT title COM objects — so `CompactRecording` retains **zero** `Arc<Shadow>`, **zero** `HostList`, **zero** `cmdalloc::Use`, and **zero** `RecordingDescriptors` slots.

2. **Idle Host Eviction (`SubmittedRecording::release_flight`)**:
   - `SubmittedRecording` separates persistent state (`_uploads`, `compact`, `is_cut`) from evictable host state (`materialized: Mutex<Option<Arc<Materialized>>>`), coordinated with an atomic `active_flights` counter.
   - Both `Detached::release_tables()` (after GPU fence completion) and `Drop for Detached` (for synchronous or canceled queued uses) drop `Detached::memory` first and call `SubmittedRecording::release_flight()`.
   - When `active_flights` transitions `1 -> 0` under `VICTORY_PREBUILD_V2=1` and `compact.is_some()`, `release_flight()` acquires `materialized.lock()`, re-verifies `active_flights == 0` (eliminating eviction-vs-replay races!), takes `evicted = guard.take()`, records telemetry (`note_idle_evicted(windows, bytes)`), and drops `evicted` outside the lock:
     - `RecordingMemory` drops immediately (releasing every `RootSlots` `Arc<Shadow>` and returning every dynamic descriptor slot to `HostHeap::release`).
     - `SubmittedRecording` drops its strong refs to `SubmittedPart`, so moments later when `list::recycle()` marks `part.ran = true` and drops `Detached`, `SubmittedPart::drop` calls `HostList::reset()` (dropping `Deferred::copies` `Arc<Shadow>`s, `Fold`, `states`, `twins`, `scratch`, `cmdalloc::Use`) and returns the `HostList` to `IDLE`.

3. **Safe On-Demand Rematerialization (`SubmittedRecording::acquire_materialized` -> `CompactRecording::rematerialize`)**:
   - If the title submits an evicted closed list again, `acquire_materialized()` sees `guard.is_none()` while holding `materialized.lock()`, calls `compact.rematerialize()` onto a temporary `List` lazily backed by `fresh_list()` from `IDLE`, replays `translate()` (re-binding every vertex/index/indirect/root/descriptor reference against the **current** canonical `PageStore` and `CoherenceTracker`, re-running `fold()` and `compile_prebuild_template()` at `CLOSE`), installs the new `Materialized`, atomically increments `active_flights`, and hands out `Detached` leases.

> **Honesty note on idle memory claims:** Code inspection and Windows-target unit tests confirm that `Materialized` (holding `HostList`, `RootSlots`, `RecordingDescriptors`, and `Deferred` shadows) is actually dropped when `active_flights == 0` under `VICTORY_PREBUILD_V2=1` for eligible thin recordings. Actual Windows D3D12 commit/VRAM reduction under gameplay workloads has **not** yet been measured on Windows hardware and must be verified via controlled `VICTORY_WINDOW_HOLDS=1` A/B runs.

---

## 3. Cross-Segment Canonical Backing

Single-cell loose requests (`[address, end)` inside one 4 MiB cell) collapse to one canonical 4 MiB `SegmentKind::CanonicalLoose` segment, eliminating sized-vs-tail overlap.

For views crossing a 4 MiB boundary (vertex, index, indirect, or root buffers spanning cells `K` and `K+1`, which require one contiguous D3D12 `D3D12_GPU_VIRTUAL_ADDRESS` range):
- `canonical_loose_span(address, end)` produces the contiguous 4 MiB-aligned multi-cell span `(cell_K, k * 4 MiB)`.
- `PageStore::get_or_create_loose_span()` stores cross-cell spans in `cross_segments` (`SegmentKind::CanonicalCrossSpan`), reuses an already-live covering cross-span for subsequent single-cell asks (matching `shadow.rs::loose()` enabling `served_within` under `VICTORY_PREBUILD_V2=1`), invalidates both single-cell and cross-cell spans on `on_guest_remap()`, and reclaims both on `reclaim_idle()`.
- `SubmissionPlanner::execute_refreshes()` reads each dirty 64 KiB guest page **at most once** and fans out the committed bytes/validity to any live sibling segment (`sibling_segments_for_page`), guaranteeing zero duplicate guest reads and zero byte divergence between single-cell and cross-cell views.
- `PageStore::validate_hint_range()` checks `mapping_gen` across **every** 64 KiB page spanned by a binding, catching remaps affecting only the tail 4 MiB cell of a cross-segment view.

---

## 4. Multi-Queue & Cross-Submission Coherence

In `victory-gpu`, guest `DIRECT`, `COMPUTE`, and `COPY` queues serialize through `queue/behind.rs::Lane` (honoring `Job::Wait`, `Job::Signal`, and cut `Job::Value` memory waits) onto `Host::submit`, while texture uploads run on the async copy queue (`texture/ahead.rs`, synchronized via `ahead_waits`).

In `victory-prebuild::CoherenceTracker`:
- Every `AuthoritativeWrite` is tagged with `producer_queue: QueueId` (`DIRECT`, `COMPUTE`, `COPY`).
- `resolve_draw_input_on_queue(addr, len, default, consumer_queue)` permits aliasing a cross-queue GPU writer **only** after an explicit `record_queue_sync(producer_queue, fence, consumer_queue)` or after `retire_queue_through(producer_queue, fence)` completes; unsynchronized cross-queue writes return `InputResolution::RequiresSync`.
- `register_in_flight_reader()` and `overlapping_in_flight_readers()` detect concurrent writer hazards against active in-flight GPU readers on other queues or from the CPU.
- `retire_queue_through()` supports independent out-of-order per-queue fence retirement.

---

## 5. Concurrent Replay Safety Verification

Every resource touched during repeated command-list execution was audited:

| Resource | Hazard if Replayed Concurrently | Protection Enforced |
|---|---|---|
| `ID3D12CommandAllocator` (`cmdalloc::Use`) | Resetting allocator while prior flight runs | `SubmittedPart` stays alive via `Arc` in every in-flight `Detached`; `HostList::reset()` (dropping `using`/`prelude_using`) only runs in `SubmittedPart::drop` after all flights complete |
| `RecordingDescriptors` (`HostHeap` dynamic slots) | Releasing dynamic slots while second flight runs | `Detached::memory` holds `Arc<RecordingMemory>` for every active flight; `SubmittedRecording` only evicts when `active_flights == 0` |
| `HostList::prelude` / `states` / `stencil_states` / `twins` | Re-recording prelude transitions on the same `ListPrelude` while prior flight executes | `HostList::has_mutable_replay_state()` returns `true` whenever `prelude`, `states`, `stencil_states`, or `twins` is non-empty -> strictly serialized! |
| `HostList::budget` / `card_budget` / `Step::Budget` | CPU zeroing mapped budget word while prior indirect clamp reads/writes it | Both `TemplateBuilder::finish()` (`uses_indirect_budget`) and `HostList::has_mutable_replay_state()` mark as serialized! |
| `HostList::scratch` / `Step::Fill` | Re-filling scratch upload chunks while prior flight reads them | `TemplateBuilder::finish()` (`has_mutable_ops`) and `HostList::has_mutable_replay_state()` mark `Step::Fill` as serialized! |
| GPU write-back (`Step::GpuWrite`, `Shadow::before`, `backs`, `texture_backs`) | Overlapping write-back snapshots or fixed readback buffers | Both `TemplateBuilder::finish()` (`writes_guest_memory || has_fixed_readback`) and `HostList::has_mutable_replay_state()` mark `Step::GpuWrite`, `Step::Copy`, `Step::Placed`, `Step::Texture`, `Step::Run`, `Step::Host`, `backs`, `texture_backs`, `writes` as serialized! |

Only strictly immutable, read-only lists (`ReplayCapability::ConcurrentSafe && !has_mutable_replay_state()`) skip `replay::prepare` stalls and `list::execution_ends` batch splits.

---

## 6. Compatibility with `VICTORY_PREP_PIPELINE` and Existing Validated Optimizations

- **`VICTORY_PREP_PIPELINE=1` & `VICTORY_LIST_FOLD=1`**: `HostList::close()` executes `self.fold()` (producing `Fold` + `Compact` commit plan) followed by `self.compile_prebuild_template()`. `HostList::template` stores `(deferred.copies.len(), Arc<CompiledCommandTemplate>)` and validates step-count equality in `compiled_template()` — 100% parity with `Fold::of_these()`. On rematerialization, `close_list()` re-runs both `self.fold()` and `self.compile_prebuild_template()`.
- **`VICTORY_ASK_BETWEEN=1`**: `Host::submit` passes `v2_ranges` directly into `watch::ask_once(&ranges)`, cooperating cleanly with between-submission watch resets.
- **`VICTORY_THIN=1` & `VICTORY_ASYNC_SUBMIT=1`**: `CompactRecording` hooks directly into `thin::Recording::run()` off title threads and hands off before `self.done` wakes `queue/behind.rs`.
- **`VICTORY_RELAY=2` & `VICTORY_SHARED_ALLOCATORS=1`**: Idle eviction in `release_tables()` + `recycle()` releases `cmdalloc::Use` as soon as flights land instead of pinning shared allocators until `List::reset()`.
- **`VICTORY_RETIRE_BY_OWNER=1` & `VICTORY_RELEASE_LEAVE_ONCE=1`**: `CompactRecording::build()` uses `object::add_ref_alive()` prior to `thin::translated()` and never resurrects refcount-0 deferred objects.
- **`VICTORY_INDIRECT_BATCH=2` & `VICTORY_INDIRECT_WINDOW=1`**: Any list with `budget`/`card_budget`/`Step::Budget` is strictly serialized and its `batch_args` recycle via `HostList::reset()`.
- **`VICTORY_PREBUILD_V2=0`**: Every v2 hook short-circuits immediately; `compact` is `None`, `Materialized` is never evicted early, `shadow::loose` uses legacy keying, `replay` splits/stalls identically, and `VICTORY_NO_CACHE_ZEROS=0` leaves `copy_stale` untouched.

---

## 7. Independent Validation of the `TransientZero` Fix (`VICTORY_NO_CACHE_ZEROS=1`)

The `TransientZero` fix (preventing failed guest reads during concurrent virtual-memory remaps from stamping zeroed pages as fresh) is completely orthogonal to the rest of Prebuild v2 and is exposed as a narrowly scoped, standalone switch:

- **Switch:** `VICTORY_NO_CACHE_ZEROS=1` (off by default; A/B-capable via `VICTORY_AB=20,VICTORY_NO_CACHE_ZEROS` in diagnostics builds; also implied whenever `VICTORY_PREBUILD_V2=1`).
- **Exact per-worker isolation:** `host::copy_mapped` increments a thread-local `THREAD_SOURCE_ZEROS` counter on `!title_dst` sparse fallbacks. `Shadow::take_all` checks `thread_source_zero_count()` per sequential loop or per `wide_each` worker chunk via a per-call `AtomicBool` — eliminating cross-shadow false positives when `VICTORY_PREP_PIPELINE=1` refreshes multiple shadows in parallel.
- **Recommended standalone hardware A/B test:**
  ```powershell
  VICTORY_NO_CACHE_ZEROS=1 VICTORY_PREBUILD_V2=0
  ```
  (or `VICTORY_AB=20,VICTORY_NO_CACHE_ZEROS` during rapid area streaming/traversal where stretched/missing geometry spikes occur, monitoring `transient-zero pages kept stale` in logs).

---

## 8. Benchmark-to-Windows-Code-Path Mapping

Every synthetic benchmark in `runtime/crates/victory-prebuild/examples/prebuild_bench.rs` maps directly to a concrete Windows `victory-gpu` runtime code path, while clearly separating what is measured synthetically vs. what still requires Windows D3D12 hardware profiling:

| Benchmark | Measured Synthetic Result (Linux CPU, release) | Exact Windows `victory-gpu` Code Path Implementing It | Hardware-Dependent Factors Not Measured on Linux |
|---|---|---|---|
| **Bench 1:** Heavy-Scene Frame Prep (200 lists, 28k steps, 1,105 dirty pages) | Submitting median `9.841 ms -> 4.245 ms` (`2.32x`), duplicate page copies `2,568 -> 1,105` (`-57.0%`), watch spans `512 -> 64`, close-time `5.121 ms` (`0.640 ms`/8 workers) | `host.rs::HostList::close` -> `compile_prebuild_template` (off submitting thread); `host.rs::Host::submit` -> `prebuild_v2::merge_watch_ranges` -> `watch::ask_once`; `shadow.rs::loose` -> `prebuild_v2::canonical_loose_key` eliminating duplicate overlapping shadow copies | Win32 `GetWriteWatch` syscall cost, `ReadProcessMemory` / `copy_mapped` memory bandwidth, `VICTORY_PREP_PIPELINE` helper wakeup overhead, PCIe staging upload throughput |
| **Bench 2:** Window Overlap & Idle Retention (658 cells = 2,632 MiB union, 200 idle lists) | Overlap `53.9% (2,905 MiB) -> 0.0% (0 MiB)`; idle retention `1,644 MiB -> 0 MiB` (`106.5 KiB` metadata) | `shadow.rs::loose` canonical 4 MiB key + `served_within` cross-span reuse; `list/thin.rs::CompactRecording` + `list.rs::SubmittedRecording::release_flight` dropping `Materialized` (`HostList`, `RootSlots` `Arc<Shadow>`, `RecordingDescriptors`, `Deferred` shadows) when `active_flights == 0` | Real D3D12 `CreateCommittedResource` / WDDM commit charges, `shadow::let_go_idle` sweep latency, heap pass (`Holder::PassShown*`) holds outside `RootSlots`, actual gameplay ratio of compact-retained vs pinned lists |
| **Bench 3:** Repeated Execution (100 runs of 20 closed lists) | `4` splits + `4` stalls -> `0` splits + `80` concurrent replays (`43.4 us` planning) | `list.rs::execution_ends` + `host/replay.rs::prepare` checking `HostList::is_concurrent_replay_safe()` (`CompiledCommandTemplate::replay_capability == ConcurrentSafe && !has_mutable_replay_state()`) | Actual percentage of repeated gameplay lists that are pure read-only vs mutable (`states`/`GpuWrite`/`Budget`), GPU queue stall latency when `replay::prepare` waits on `landed_through()` |
| **Bench 4:** Traversal Streaming Burst (64 areas + remaps + cross-list aliasing) | `128/128` cross-list GPU draw inputs resolved (vs `0/128` legacy single-slot misses); `0.753 ms` CPU burst planning | `host/place.rs` (`record_exact_gpu_copy`), `host.rs` (`record_shader_uav_write`, `record_cpu_copy`, `assign_submission_fence`, `bury`), `host/draw_inputs.rs` (`resolve_draw_input_alias`), `shadow.rs` (`on_guest_remap`, `no_cache_zeros`) | Real game streaming patterns, GPU-to-GPU barrier timing, visual inspection for stretched geometry / corruption during rapid traversal |

---

## 9. Windows Native Build & Controlled Hardware A/B Checklist

1. **Native Windows build & unit tests:**
   ```powershell
   cargo test -p victory-prebuild -- --nocapture
   cargo test -p victory-gpu --lib prebuild_v2::tests
   VICTORY_WINDOW_HOLDS=1 cargo test -p victory-gpu --lib list::tests::a_sent_recording_keeps_its_root_views_and_is_counted_when_its_last_submission_landed -- --exact --ignored --nocapture --test-threads=1
   VICTORY_PREBUILD_V2=1 VICTORY_WINDOW_HOLDS=1 cargo test -p victory-gpu --lib list::tests::prebuild_v2_idle_eviction_releases_host_holds_and_rematerializes_on_replay -- --exact --ignored --nocapture --test-threads=1
   ```
2. **Narrowly scoped `TransientZero` A/B run (independent of Prebuild v2):**
   - `VICTORY_AB=20,VICTORY_NO_CACHE_ZEROS` (or `VICTORY_NO_CACHE_ZEROS=1` vs `0`) during rapid area streaming.
3. **Full Prebuild v2 controlled A/B run alongside validated defaults:**
   - Baseline: `VICTORY_THIN=1 VICTORY_ASYNC_SUBMIT=1 VICTORY_RELAY=2 VICTORY_INDIRECT_BATCH=2 VICTORY_INDIRECT_WINDOW=1 VICTORY_SHARED_ALLOCATORS=1 VICTORY_RETIRE_BY_OWNER=1 VICTORY_WINDOW_HOLDS=1 VICTORY_PREBUILD_V2=0`
   - Candidate: same flags + `VICTORY_PREBUILD_V2=1` (and separately with `+ VICTORY_PREP_PIPELINE=1 VICTORY_ASK_BETWEEN=1`).
   - Compare: submitting-thread `ms/frame`, duplicate page copies, `Holder::RootSent` / `SENT_KEEPS` / `idle evicted` / `rematerialized` counts, WDDM commit peak, traversal 99th-percentile frame-time spikes, and visual rendering correctness.
