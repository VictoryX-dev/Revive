# VictoryX Prebuilding Architecture v2 (`VICTORY_PREBUILD_V2`)

## 1. End-to-End Map of the Legacy Prebuilding Pipeline

In the existing `main` baseline, command recording, resource backing, preparation, submission, execution, and retirement are tightly coupled around eagerly baked `ID3D12GraphicsCommandList` objects and per-view `(start, len)` `Shadow` allocations:

```
Title Recording Thread
  └─ list/thin.rs (Front::put → CHUNK=1024 words → victory-list-* workers)
        └─ draw.rs (prepare_draw / bind / root_srv_table)
              ├─ shadow::find / shadow::find_any → LOOSE BTreeMap<(start, len), Arc<Shadow>>
              ├─ Bakes concrete host GPU VAs directly into ID3D12GraphicsCommandList
              ├─ Pins Arc<Shadow> in RootSlots (draw.rs) & Deferred::copies (host.rs)
              └─ host/place.rs → single Option<ExactWrite> in Deferred::draw_inputs
  └─ list::close → HostList::close() (optional fold::Fold, off by default)
  └─ ExecuteCommandLists → list::submitted_recording()
        └─ Pins HostList + RecordingMemory { _uploads, _state: RootSlots } on List.submitted
           until title explicitly calls Reset() or Release()
  └─ queue/behind.rs (Lane::serve) → Host::execute_parts()
        ├─ replay::execute_repeated() splits batch on repeated closed lists
        ├─ replay::prepare() stalls submitting lane waiting for landed_through() >= previous
        └─ Host::submit() (single submitting thread, ~22.2 ms in a 25.7 ms frame)
              ├─ Walk 1: fold::refreshes → ByCopy hash map → watch::ask_once()
              ├─ Walk 2: stale_under_flights() (if under_in_ask off)
              ├─ Walk 3: Batch::refresh_front() → ByCopy hash map → per-Shadow copy_stale()
              │          (overlapping windows independently copy the same 64 KiB pages!)
              │          (copy_mapped zero-fallback still stamps copied.pages[i] = now!)
              ├─ Walk 4: HostList::run_deferred() → iterates every raw Step in deferred.copies
              └─ Walk 5: declared_writes / card_before / descriptor_fence::bound_heaps
  └─ GPU execution → relay landing → Host::bury() → Detached::release_tables()
        └─ Closed list's RecordingMemory & HostList stay pinned until Reset()/Release()
```

### Root Causes Verified in Source

| Engineering Problem | Root Cause in Existing Implementation |
| :--- | :--- |
| **~22.2 ms submitting-thread CPU overhead** | `Host::submit` (`host.rs:9469-9670`) performs 4–5 separate walks over ~28,000 raw `Step`s/frame, repeatedly building `ByCopy` hash tables keyed by `Arc<Shadow>` pointer. `VICTORY_LIST_FOLD` is off by default, and even when on, folds remain keyed per overlapping `Shadow` instance rather than canonical guest pages. |
| **~42% duplicated page copies & ~1,358 MiB overlapping windows** | `shadow::loose` (`shadow.rs:8772-8900`) keys loose allocations by `(start, len)`. Sized grid windows (`VICTORY_WINDOW_KB`) and staggered root-view tails (`TAIL_STEP = 256 KiB`) allocate overlapping committed buffers over the same 4 MiB guest cells, each with its own `Copied::pages` table and independent `copy_mapped` calls. |
| **Excessive resource retention by recorded lists** | `list::submitted_recording` (`list.rs:632-684`) permanently retains `HostList` + `RecordingMemory` (`RootSlots` + `_uploads`) on `List.submitted` until `Reset()`/`Release()`, because the closed D3D12 command list baked concrete GPU virtual addresses. |
| **Repeated command-list execution stalls** | `HostList` bundles immutable translated commands with mutable per-submission state (`prelude`, `scratch`, `budget`, `backs`, `last_late`). `replay::execute_repeated` splits batches and `replay::prepare` stalls the submitting lane (`relay_wait`/`settle`) until prior executions land. |
| **Stretched geometry & stale draw inputs** | Four interacting causes: (1) `host/draw_inputs.rs` tracks only a single `latest: Option<ExactWrite>` per list (same-list `place_copy` only), missing multiple copies and all cross-list/cross-submission GPU producers; (2) overlapping windows diverge in page freshness; (3) `shadow::copy_stale` stamps `copied.pages[i] = now` before `take_all`, permanently caching zeros when `copy_mapped` hits a transient remap/unmapped hole; (4) async-submit CPU ring overwrites (`submit_take.rs`). |
| **Traversal frame-time spikes** | Bursts of overlapping loose window allocations, duplicate copies, remap-induced zero reads, and coarse `LOOSE` write-lock stalls. |

---

## 2. Redesigned Architecture (`victory-prebuild` + `victory-gpu/src/prebuild_v2.rs`)

The new architecture separates **persistent translated command templates** from **dynamic submission-specific state** across four coordinated modules in `runtime/crates/victory-prebuild`:

1. **Canonical Non-Overlapping Page Store (`page_store.rs`)**
   - Maps loose guest memory onto canonical 4 MiB aligned segments (`SegmentKey`, `canonical_loose_span`) with per-64 KiB `CanonicalPageState` and 16-bit 4 KiB subpage validity masks (`u16`).
   - Uses ABA-free monotonic `BackingId`s + `backing_gen` + `mapping_gen` instead of raw `Arc::as_ptr` identities.
   - Enforces **zero overlapping loose allocations** and **at-most-once page refresh** per submission.
   - Introduces `PageValidity::TransientZero`: any guest read that encounters an unmapped/remapped hole substitutes zeros for the current draw only and is **never** stamped fresh, guaranteeing automatic recovery on the next submission without waiting for a new write-watch event.
   - Uses fence-scoped `ExecutionLease` handles (`active_leases` atomic counter); idle unleased segments are immediately reclaimable via `reclaim_idle()`.

2. **Unified Interval-Partitioned Coherence Tracker (`coherence.rs`)**
   - Replaces the single-slot `Option<ExactWrite>` with a non-overlapping `BTreeMap<u64, AuthoritativeWrite>` interval table tracking exact GPU copies (`ExactGpuCopy`) and shader UAV writes (`GpuShaderUav`) across within-list, cross-list, and cross-submission boundaries.
   - Cleanly splits intervals on partial overwrites, supersedes GPU intervals on CPU copies (`record_cpu_overwrite`), invalidates on guest remaps (`invalidate_remap`), and retires landed writes on GPU fence completion (`retire_through`).
   - Distinguishes `InputResolution::UseDefault`, `InputResolution::AliasToWriter`, and `InputResolution::RequiresSync` (preventing silent stale reads on partial overlaps).

3. **Persistent Compiled Command Templates (`template.rs`)**
   - `TemplateBuilder` runs at `Close()` **off the submitting thread** (on recording or `victory-list-*` translator workers).
   - Collapses raw refresh/copy/write steps into hazard-ordered `PrepPhase`s and a pre-sorted, coalesced `all_read_pages: Box<[CanonicalPageRange]>`.
   - Stores dynamic bindings with non-owning `BackingHint`s (**zero** strong `Arc` backing pins while idle).
   - Classifies `ReplayCapability::ConcurrentSafe` vs `SerializedSharedTarget`.

4. **Single-Pass Submission Planner & Ephemeral Replay Pool (`planner.rs`)**
   - `SubmissionPlanner::plan` performs **one linear pass** over pre-compiled template summaries using reusable `PlannerScratch` buffers, generating minimal coalesced write-watch query ranges and deduplicated `PageRefreshJob`s.
   - `EphemeralSlotPool` allocates independent per-execution prelude/scratch/budget handles so repeated executions of a `ConcurrentSafe` template run concurrently with **zero pipeline stalls**.
   - `SubmitSnapshot` isolates post-submit CPU ring overwrites per `submission_id` without poisoning canonical `PageStore` pages.
   - `LeaseManager` binds all strong `ExecutionLease`s and ephemeral slots to the submission's GPU fence and releases them immediately in `retire_through(completed_fence)`.

### Reversible Integration into `victory-gpu` (`VICTORY_PREBUILD_V2`)

`VICTORY_PREBUILD_V2` defaults to **off (`0`)**, preserving the existing public implementation as an exact rollback baseline. When enabled (`VICTORY_PREBUILD_V2=1`):
- `shadow.rs`: routes `loose()` onto canonical 4 MiB keys (`canonical_loose_key`), propagates guest remaps (`in_place_let_go` → `on_guest_remap`), and guards `copy_stale` against permanently caching `TransientZero` pages.
- `host.rs`: compiles `CompiledCommandTemplate` at `HostList::close()`, uses single-pass `merge_watch_ranges` in `Host::submit()`, enables `source_retry` automatically, tracks `SOURCE_ZEROS`, notifies `CoherenceTracker` on `Step::Copy` and `Step::GpuWrite`, and retires leases/writes in `bury()`.
- `host/place.rs` & `host/draw_inputs.rs`: publishes exact GPU copies into `CoherenceTracker` (storing only `Weak<Shadow>`) and routes draw inputs across multiple in-list and cross-list GPU writers.
- `host/replay.rs`: bypasses the `replay::prepare` pipeline stall for immutable `ConcurrentSafe` recordings that have no mutable prelude/readback/budget state.

---

## 3. Measured Synthetic Results (Linux CPU Release Build)

> **Evidence class:** 🔵 Synthetic CPU benchmarks executed in `--release` mode on Linux (`x86_64-unknown-linux-gnu`) via `cargo run --release -p victory-prebuild --example prebuild_bench`. These are **not** Windows or GPU hardware gameplay measurements.

| Benchmark (calibrated to VictoryX diagnostics) | Legacy Model | Prebuild V2 | Measured Change |
| :--- | ---: | ---: | :--- |
| **1. Heavy-Scene Frame Prep** (200 lists, 28,000 steps, 1,105 dirty 64 KiB pages) — submitting-thread median | `10.134 ms` | `4.160 ms` | **`2.44×` faster** (`5.640 ms` close-time work offloaded; `0.705 ms`/worker across 8 workers) |
| **1. Page Copies Executed / Frame** | `2,568` | `1,105` | **`57.0%` duplicate copies eliminated** (`0%` duplication) |
| **1. Write-Watch Query Ranges / Frame** | `512` | `64` | **`87.5%` fewer query spans** |
| **2. Overlapping Loose Window Memory** (658 4 MiB guest cells) | `5,390 MiB` (`2,429` windows, `2,905 MiB` / `53.9%` overlap) | `2,632 MiB` (`658` segments, `0 MiB` / `0.0%` overlap) | **`51.2%` less allocated backing memory** (`0%` overlap) |
| **2. Idle Retention** (200 closed lists never reset, after fence + idle) | `1,644 MiB` (`744` pinned windows) | `0 MiB` live segments (`106.5 KiB` template metadata) | **`100%` of idle backing windows reclaimable** |
| **3. Repeated Execution** (100 executions of 20 closed lists) | `4` batch splits + `4` serialized stalls | `0` splits, `80` concurrent stall-free replays (`45.4 µs` plan) | **Eliminates stalls on concurrent-safe replays** |
| **4. Traversal Burst & Cross-List Aliasing** (64 areas + remaps) | `128 / 128` cross-list GPU draw inputs missed | `128 / 128` resolved cleanly (`0.562 ms` total burst) | **100% cross-list draw-input coherence** |

---

## 4. Remaining Windows & GPU Hardware Validation Requirements

Because this environment is Linux without a Windows D3D12 GPU driver, the following validations **must be executed on Windows D3D12 hardware** before enabling `VICTORY_PREBUILD_V2=1` by default:

1. **Windows Native Build & Test Suite**:
   - Run `cargo test --workspace` on `x86_64-pc-windows-msvc` (note: cross-compilation `cargo check -p victory-gpu --target x86_64-pc-windows-gnu` passed for both default and `--features diagnostics`).
   - Run existing D3D12 hardware / WARP fixtures (`draw::geometry_alias_tests`, `host::prep_pipeline::tests::hardware_refresh_wave_orders_title_writes_and_rereads_replayed_lists`, `shadow_tail_tests`, `host::refresh_tests`) with both `VICTORY_PREBUILD_V2=0` and `VICTORY_PREBUILD_V2=1`.
2. **D3D12 Debug Layer & GBV Validation**:
   - Execute with `VICTORY_D3D12_DEBUG=1` and `VICTORY_PREBUILD_V2=1` to confirm zero resource-state, lifetime, or command-list replay validation errors.
3. **Controlled Gameplay A/B Telemetry (`VICTORY_AB`)**:
   - Measure submitting-lane frame time (`VICTORY_XFER=2`), P50/P99/1%-low frame cadence (`VICTORY_FRAME_METRICS=1`), duplicate stale-page copy counters, private commit vs working set (`VICTORY_MEM_LINE_S=10`), and stretched-geometry incidence (`VICTORY_STALE_DRAWS=1`, `VICTORY_GEOMETRY_TRACE=2`) on AMD RDNA 3/4, NVIDIA, and Intel GPUs.
4. **Phase 2 Hardware Follow-Up — Full Idle D3D12 Command-List Re-materialization**:
   - In the current Windows adapter, `list.rs::RecordingMemory` conservatively preserves `ID3D12Resource` lifetimes while a baked `ID3D12GraphicsCommandList` exists so re-execution can never dereference a freed D3D12 descriptor/VA.
   - To unlock the full zero-retention idle eviction already proven in `victory-prebuild` for closed Windows D3D12 lists as well, retain the compact `thin::Recording` word stream on `SubmittedRecording` so an evicted idle list's host `ID3D12GraphicsCommandList` can be surgically re-materialized on re-execution after its dynamic `BackingHint`s are rebound.
