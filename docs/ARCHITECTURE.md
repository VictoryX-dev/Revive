<div align="center">

# Architecture

![Workspace](https://img.shields.io/badge/Workspace-9%20Runtime%20Crates%20%2B%20Launcher-6552FE?style=for-the-badge)
![Backend](https://img.shields.io/badge/Graphics-Direct3D%2012-6552FE?style=for-the-badge)

</div>

VictoryX is an in-process compatibility runtime written in Rust (edition 2024). Compatible x86-64 title code runs natively inside the host Windows process while VictoryX intercepts console operating-system, virtual-memory, storage, audio, input and Direct3D 12.X calls and translates them onto standard Windows APIs and host Direct3D 12.

---

## Repository and workspace layout

The repository contains two independent Cargo workspaces:

- **`runtime/`** — the compatibility runtime, CLI front end (`victory`), maintenance tool (`xtask`) and synthetic loader probe (`tests/fixtures/hle-probe`).
- **`launcher/`** — the Windows desktop launcher (`victoryx`, built with `eframe`/`egui`), which detects host hardware, builds launch plans and manages offline shader/pipeline pre-builds.

### Runtime crates (`runtime/crates/*`)

| Crate / Binary | Path | Responsibility |
| :--- | :--- | :--- |
| `victory-core` | `runtime/crates/victory-core` | Shared configuration (`victory.toml` & `VICTORY_*` paths), logging, write-ring utilities and asset-policy plumbing |
| `victory-pe` | `runtime/crates/victory-pe` | Read-only analysis of PE32+ executables and COFF import libraries |
| `victory-loader` | `runtime/crates/victory-loader` | Prepares, maps, binds and executes a title's x86-64 image in-process; handles static TLS slot redirection, console instruction patching and crash stack unwinding |
| `victory-hle` | `runtime/crates/victory-hle` | Implements console system APIs (`kernel`, `xmem`, virtual drives/`files`, `dstorage`, `audio`, `gameinput`, `xgameruntime`, `lifecycle`) and enforces the host DLL pass-through policy |
| `victory-gpu` | `runtime/crates/victory-gpu` | Translates D3D12.X objects, command streams, descriptors, textures and unified GPU memory onto host Direct3D 12 |
| `victory-shader` | `runtime/crates/victory-shader` | Translates Xbox shader containers (DXBC/DXIL + precompiled native shaders) into host DXIL shaders |
| `victory-formats` | `runtime/crates/victory-formats` | Platform texture tiling/detiling layouts, BCPack decompression and console audio codecs |
| `victory-pipeline` | `runtime/crates/victory-pipeline` | Converter traits and content-addressed offline conversion cache |
| `victory-game` | `runtime/crates/victory-game` | Title-specific container formats, build identities and hooks isolated from the platform crates |
| `victory` | `runtime/apps/victory` | CLI front end (`inspect`, `census`, `shaders`, `warm`, `verify-store`, `run`, `build-info`, `dxr-capabilities`) |
| `xtask` | `runtime/xtask` | Static asset-policy checker (`cargo xtask policy`), git hook installer and switch-doc verifier |

Everything outside `victory-game` is structured as platform-level infrastructure.

---

## High-level execution flow

```mermaid
flowchart TD
    User["User-Supplied Title Image (Outside Repo)"] --> Loader["victory-loader (Map, Import Bind, TLS, Crash Handler)"]
    Loader --> Title["Native x86-64 Title Code"]
    Title -->|"OS / Memory / IO / Input / Audio"| HLE["victory-hle"]
    HLE -->|"Allowed Host APIs"| Win["Host Windows OS"]
    HLE -->|"Virtual Memory Events (xmem)"| GPU["victory-gpu"]
    Title -->|"D3D12.X Commands"| GPU
    GPU -->|"Pipeline Creation"| Shader["victory-shader"]
    Shader <--> Cache["Content-Addressed Shader & Pipeline Cache"]
    GPU -->|"Detiling / Formats"| Formats["victory-formats"]
    GPU --> HostD3D["Host Direct3D 12 Device"]
    HostD3D --> HW["Windows PC GPU"]
```

### Import resolution and isolation

For every `dll!function` imported by a title image, `victory-loader` resolves bindings in strict order:

1. VictoryX's own HLE implementation in `victory-hle::modules` (always wins).
2. The host Windows function, if `HostPolicy` permits pass-through for that DLL.
3. An export from a DLL shipped beside the title executable (mapped like the executable).
4. A generated stub that names the missing import (`--unimplemented trap` breaks and aborts; `zero` logs once and returns 0).

Console storage drives are rewritten by `victory-hle::modules::files` onto host directories under `VICTORY_DATA_DIR`. Static TLS loads targeting slot 0 are redirected by `victory-loader::tls` to the slot assigned to the mapped image.

---

## GPU memory, windows and shadow copies

On an Xbox Series console, CPU and GPU share unified physical memory and GPU virtual addresses are direct CPU addresses. On a Windows PC, discrete GPUs cannot directly sample arbitrary process virtual memory, so `victory-gpu` bridges the gap with tracked host copies:

- **Title virtual memory (`victory-hle::modules::xmem` → `victory-gpu::watch`):** `xmem` reserves console address space (below `1 << 40`) using standard commits, write-combined ranges and placeholder views mapped over pagefile-backed sections. Every allocation, remap, split, unmap and protection change notifies `victory-gpu::watch`.
- **Shadow buffers and address windows (`shadow.rs`, `host.rs`):** When a draw or dispatch references title memory, `victory-gpu` resolves a persistent host `ID3D12Resource` copy (`Shadow`). Named title buffers get a copy matching their range; untyped/raw address accesses receive 4 MiB address windows.
- **Dirty tracking (`watch.rs`, `watch/between.rs`):** Before a submission executes, the runtime refreshes only pages the title modified since the previous copy — using Windows `MEM_WRITE_WATCH` for committed ranges and read-only page guards for physical-page section views (falling back to full copies when neither applies).
- **Shader write-back (`land.rs`, `wc.rs`):** Ranges written by host GPU shaders (UAVs, GPU copies) are tracked as in-flight (`pending` / `flights`) against pre-submission snapshots (`before`) and merged back into title memory after completion, except where write-combined optimizations (`VICTORY_WC_NO_BACK`) keep card-only data on the GPU.
- **Known duplication bottleneck:** Because address windows are keyed by requested address/length, overlapping requests can create multiple host copies covering the same title pages (~42% of refreshed stale pages and ~1,358 MB of window memory were measured as duplicated in gameplay diagnostics). A shared page-store backing architecture is under active design to eliminate this duplication while preserving submission ordering.
- **Memory visibility (`membreak.rs`, `memcensus.rs`):** `memory breakdown` and `memory split` account for title memory, shadow copies, upload staging, command allocators, shader/pipeline caches and the 1:1 private-commit charge that Windows attributes to GPU-local allocations.

---

## Submission lane, command translation and relay threads

D3D12.X allows titles to write command packets directly via inlined pointers until a put-pointer limit is reached. VictoryX keeps command-list limits at zero so every command arrives as a method call in `victory-gpu::list`.

```mermaid
sequenceDiagram
    participant T as Title Recording Threads
    participant Thin as Thin List Translators
    participant Lane as Submission Lane (queue/behind.rs)
    participant Prep as Helper Prep / Watch Threads
    participant GPU as Host D3D12 Queue
    participant Relay as Relay & Retirement Threads

    T->>Thin: Record D3D12.X commands (VICTORY_THIN=1)
    T->>Lane: ExecuteCommandLists / Signal / Wait / Present
    Note over Lane: Single ordered lane preserves cross-queue order
    Lane->>Thin: Wait for list translation if still running
    Lane->>Prep: Refresh dirty shadow pages & texture fronts
    Prep-->>Lane: Host copies & descriptors up to date
    Lane->>GPU: ExecuteCommandLists (prelude copies + translated lists)
    GPU-->>Relay: Fence completion
    Relay->>T: Land shader write-backs, bottom-of-pipe writes & fence signals
    Relay->>Relay: Fence-aware object retirement & sliced sweeps
```

Key components in this pipeline:

- **Thin command lists (`list/thin.rs`, `VICTORY_THIN=1`):** Title recording threads append lightweight command records without blocking on D3D12 state translation; worker threads translate recordings into host `ID3D12GraphicsCommandList` objects concurrently.
- **Ordered submission lane (`queue/behind.rs`, `VICTORY_ASYNC_SUBMIT=1`):** Decouples the title's render thread from heavy command preparation. Submissions, queue waits, fence signals and `Present` calls enter one ordered lane served by a dedicated submitting thread (`Lane::serve`).
- **Command preparation (`host.rs`, `host/prep_pipeline.rs`, `indirect.rs`):** For each submission (or batched group), the submitting thread queries write-watches, refreshes dirty shadow copies, synchronizes indirect draw/dispatch argument windows (`VICTORY_INDIRECT_BATCH`, `VICTORY_INDIRECT_WINDOW`), issues prelude copies and transitions resource states. Experimental `VICTORY_PREP_PIPELINE=1` and `VICTORY_ASK_BETWEEN=1` offload parts of this preparation onto helper threads.
- **Relay and retirement (`queue.rs`, `land.rs`, `object.rs`, `drops.rs`):** After host GPU fences complete, relay threads (`VICTORY_RELAY=2`) land GPU shader writes back to title memory, publish bottom-of-pipe labels/fences to the title and drive fence-aware resource retirement (`VICTORY_RETIRE_BY_OWNER`, `VICTORY_RELEASE_LEAVE_ONCE`, `VICTORY_SWEEP_WATCH`).

---

## Descriptor publication

Console titles write descriptors directly into shader-visible descriptor heaps and frequently index textures and buffers bindlessly:

- **Host mirror heaps (`descriptor.rs`, `port_descriptors.rs`, `port_journal.rs`):** Title descriptor writes are mirrored into host D3D12 descriptor heaps with revision tracking so pending and replayed command lists observe coherent bindings.
- **Deferred publication (`VICTORY_SHOW_AFTER`, `draw.rs`):** Newly written texture descriptors are queued and resolved into host textures before draws consume them, avoiding stalls on the title's recording thread while bounding worst-case pass latency.
- **Draw-input routing (`host/draw_inputs.rs`):** Tracks vertex, index and indirect argument bindings; experimental `VICTORY_DRAW_INPUT_ALIAS=1` tracks exact same-list full GPU overwrites to route consumer bindings to the writer's backing.

---

## Texture streaming and residency pools

- **Detiling and upload (`texture.rs`, `texture/ahead.rs`, `victory-formats`):** Console tiled textures are detiled on CPU/staging buffers and uploaded either inline or asynchronously via a copy queue (`VICTORY_UPLOAD_AHEAD=1`).
- **Card-written mip tracking (`texture/levels.rs`, `VICTORY_CARD_LEVELS=1`):** Tracks which textures and subresources were written by GPU copies or resolves at submission time so older CPU uploads cannot overwrite GPU-produced mip levels.
- **Sliced sweeps (`resource.rs`, `VICTORY_SWEEP_SLICES=1`):** Instead of walking 100,000+ tracked textures in one frame every second (which caused ~9 ms spikes), VictoryX inspects a slice of 1,024–8,192 textures per frame, reducing sweep cost to ~0.85 ms in gameplay checkpoints.
- **Memory residency (`residency.rs`, `pool.rs`, `tiles.rs`, `texstore.rs`):** Computes RAM, commit and VRAM budgets from host memory and DXGI `QueryVideoMemoryInfo` (`VICTORY_MEM_BUDGET`, `VICTORY_SHARED_LINE_PCT`), manages staging and snapshot pools, and supports optional working-set trimming (`VICTORY_TITLE_TRIM`).

---

## Shader translation pipeline

`victory-shader` translates console shaders on demand at pipeline creation (and offline via `victory shaders` / `victory warm` before launch):

1. **Lifting (`victory_shader::ir::build`):** Converts native console shader instructions into an SSA intermediate representation.
2. **Structurization (`victory_shader::structure`):** Eliminates explicit hardware `EXEC` lane masks into structured per-lane predicates and control flow.
3. **Resource tracing (`victory_shader::resource`):** Traces descriptor loads, scalar memory addresses and `v_readfirstlane_b32` waterfall loops back to root parameters and non-uniform descriptor-heap indices.
4. **Host DXIL emission (`victory_shader::emit`):** Lowers the structured IR into validated DXIL bytecode cached by content hash (`shader_cache.rs`, `victory-pipeline`).
