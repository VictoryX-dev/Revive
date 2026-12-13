# UMA-gated TEQUILA port — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Port TEQUILA's unified-memory optimisations into ReVIve, active only on Windows AMD APUs and detected by both runtime and launcher. Also port TEQUILA's worthwhile non-UMA patches. Every patch carries script-measured before/after numbers.

**Architecture:** The runtime caches one UMA fact on `Host` and gates every UMA path on `uma_opt()` (UMA && AMD && !Wine && `VICTORYX_UMA`≠0). The launcher runs the same D3D12 query for display and for console and stream-budget sizing, and passes no new flags. Pure decision functions take `uma: bool` so tests need no GPU. The work is delivered as seven focused PR branches.

**Tech Stack:** Rust 1.98.1 (`runtime/` workspace, `launcher/` crate, `windows` 0.62), D3D12/DXGI, PowerShell for the bench script.

**Spec:** `docs/superpowers/specs/2026-12-13-uma-tequila-port-design.md`

**Port source:** TEQUILA @ `3b383a4`, read-only clone at
`C:/Users/SzabolcsAsztali/AppData/Local/Temp/claude/s/373150246406/scratchpad/ext/tequila`
(written **T/** below; `T/gpu/` = `crates/larp-gpu/src/`, `T/shader/` = `crates/larp-shader/src/`).
ReVIve paths are relative to the repo root; `R/gpu/` = `runtime/crates/vx-gpu/src/`,
`R/shader/` = `runtime/crates/vx-shader/src/`. Where a step says "port T/x:a-b",
those lines are the reference body. Adapt the names (`LARP_`→`VICTORYX_`, `larp_`→`vx_`, `h.is_uma()`→`crate::host::uma_opt()`) and keep ReVIve's surrounding behaviour.

## Global Constraints

- UMA scope: `uma_opt()` = `is_uma()` && `is_amd()` && `!on_wine()` && not `VICTORYX_UMA=0`. Intel iGPUs and Proton/Steam Deck keep today's behaviour, including today's alias-share rule.
- `VICTORYX_UMA=0` restores exactly today's behaviour on an APU. There is no force-on value. It is the only new `VICTORYX_*` variable.
- No behaviour change on non-UMA machines from PRs 1–4. PRs 5–7 apply to everyone and must be bit-exact (shader) or behaviour-identical (CPU), proven by tests.
- Do not port `LARP_UMA_ZEROCOPY`, `LARP_UMA_ZEROCOPY_BUFOBJ`, `SEC_RESERVE` sections, replacement HLSL shaders, root-signature or t252 changes.
- AGENTS.md: one focused change per PR; regression test per code change; perf/gpu/shader PRs carry measured before/after. vx-shader PRs are `Cache: FULL`, register any new `src/` module in `vx_shader::sources()` (`R/shader/lib.rs:48`), and report wave32 and wave64.
- BENCHMARKING.md: label every number with its evidence class ("synthetic micro-benchmark" or "offline translate"), the hardware (Ryzen + RX 9070 XT dev box), the build profile (`--release`) and the run count. Never present these as gameplay numbers.
- Every UMA PR body says it has not been run on APU hardware and that `VICTORYX_UMA=0` switches it off.
- Credit TEQUILA (GPL-3.0-or-later, neon-agi) in `CREDITS.md` and in doc comments ("Ported from neon-agi/tequila `<sha>`").
- Commits end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Branches

| PR | Branch | Base |
|---|---|---|
| 1 UMA foundation + defaults | `uma/1-foundation` | `main` (carries spec + plan commits) |
| 2 Launcher | `uma/2-launcher` | `main` |
| 3 Changed-bytes uploads | `uma/3-wb-uploads` | `uma/1-foundation` |
| 4 wcheap decommit | `uma/4-decommit` | `uma/1-foundation` |
| 5 finals refresh | `perf/finals-refresh` | `main` |
| 6 finiteness folds | `shader/finite-folds` | `main` |
| 7 load coalescing + phi retype | `shader/coalesce-loads` | `shader/finite-folds` |

Task 0 builds the bench script on `uma/1-foundation`. Branches 5–7 copy it with `git checkout uma/1-foundation -- scripts/bench-tequila-port.ps1`.

## Review Focus

1. **A discrete AMD card on a UMA-sized budget (e.g. RX 9070 XT, 16 GB):** must take no UMA path. Task 1 tests `uma_scope(uma=false, amd=true, wine=false, off=false) == false`. Task 2 tests that every UMA decision function returns today's value when `uma=false`.
2. **An APU under Wine/Proton:** reports UMA but must keep today's behaviour. Task 1 test `uma_scope(true, true, true, false) == false`. Launcher Task 4 test: the Steam Deck case gets today's sizing.
3. **`VICTORYX_ALIAS_SHARE` set on a UMA host:** the override still wins over the new UMA rule. Task 2 test.
4. **A diff-copy across buffers whose length is not a multiple of 32/64, or that are unaligned:** byte-identical to `copy_nonoverlapping`. Task 5 exhaustive test over offsets 0..64 and lengths 0..300.
5. **DXGI reporting no shared memory (0) or failing `GetDesc1`:** the budget falls back to today's figures, with no division by zero and no zero budget. Task 2 test `uma_figures(.., shared_budget=0, ..)`.

---

## PR 1 — UMA foundation (`uma/1-foundation`)

### Task 0: Benchmark harness script

**Files:**
- Create: `scripts/bench-tequila-port.ps1`

**Interfaces:**
- Produces: `scripts/bench-tequila-port.ps1 -Suite <micro|translate> [-Tests <name[]>] [-Runs 5] [-GamePath <dir>] [-BaseRef main] [-Out <file.md>]`

- [ ] **Step 1:** Write the script. `-Suite micro` runs `cargo test --release -p <crate> --lib <test> -- --ignored --nocapture` once per `-Tests` entry, each `-Runs` times. Entries are given as `crate::test`. It parses lines of the form `BENCH <label> <value> <unit>` that the bench tests print and writes a markdown table of median and p95 per label. `-Suite translate` creates (or reuses) a base worktree at `$env:TEMP\revive-bench-base` on `-BaseRef`. It builds `victory` `--release` in both trees, and for `VICTORYX_HOST_MAX_WAVE` in 32 and 64 runs `revive-runtime.exe translate --jobs 8 <GamePath>` `-Runs` times. It measures wall time with `Measure-Command`, runs once more with `VICTORYX_EMIT_DUMP=<tmp>` and `--list`, and sums the dump's file bytes. It writes a table of base, head and delta % for wall-time median and DXIL bytes, per wave. A header line states the evidence class, the hardware (from `Get-CimInstance Win32_Processor/Win32_VideoController`), the profile and the run count.
- [ ] **Step 2:** Run `pwsh -NoProfile -File scripts/bench-tequila-port.ps1 -Suite micro -Tests "vx-gpu::changed_runs_avx2_vs_avx512_bench" -Runs 2`. This existing bench prints no `BENCH` lines yet. Expected: the script runs the test twice and prints "no BENCH lines" without error.
- [ ] **Step 3:** Create `uma/1-foundation` from `main`, cherry-pick the spec commit (`52eb119`) and the plan commit, then commit `scripts/bench-tequila-port.ps1`: "chore(bench): scripted micro/translate A/B harness for the tequila port".

### Task 1: `Host` UMA facts and `uma_opt()`

**Files:**
- Modify: `R/gpu/host.rs` (`is_uma_if_ready` ~2233, `impl Host` next to `adapter_memory` ~16807, `on_wine` ~14162)
- Modify: `runtime/crates/vx-gpu/src/pipeline/manifest.rs` (add `"VICTORYX_UMA"` to the runtime-only list, ~line 90)
- Modify: `docs/RUNTIME_SWITCHES.md` (one row for `VICTORYX_UMA`, in the file's existing format: "0 = turn UMA optimisations off on AMD APUs; triage switch, removed after APU soak")

**Interfaces:**
- Produces:
  - `pub(crate) fn uma_scope(uma: bool, amd: bool, wine: bool, off: bool) -> bool` (pure)
  - `pub(crate) fn uma_opt() -> bool`: false while no host exists (not cached then); cached once the host exists
  - `impl Host { pub(crate) fn is_uma(&self) -> bool; pub(crate) fn adapter_shared_memory(&self) -> u64; pub(crate) fn effective_gpu_memory(&self) -> u64 }`

- [ ] **Step 1: Failing tests** in a `#[cfg(test)] mod uma_tests` in host.rs:
  ```rust
  assert!(uma_scope(true, true, false, false));
  assert!(!uma_scope(false, true, false, false)); // discrete AMD
  assert!(!uma_scope(true, false, false, false)); // Intel iGPU
  assert!(!uma_scope(true, true, true, false));   // APU under Wine
  assert!(!uma_scope(true, true, false, true));   // VICTORYX_UMA=0
  assert_eq!(parse_uma_off(Some("0")), true); assert_eq!(parse_uma_off(Some(" off ")), true);
  assert_eq!(parse_uma_off(Some("1")), false); assert_eq!(parse_uma_off(None), false);
  ```
- [ ] **Step 2:** Run `cargo test -p vx-gpu --lib uma_tests`. Expected: compile FAIL (`uma_scope` not found).
- [ ] **Step 3:** Implement `uma_scope`, `parse_uma_off(Option<&str>) -> bool` (accepts `0`/`off`/`false`/`no`, trimmed, any case) and the three `Host` methods. `is_uma()` delegates to `is_uma_if_ready()`, which is already cached. `adapter_shared_memory` reads `GetDesc1().SharedSystemMemory`. `effective_gpu_memory` is dedicated + shared/2 when `is_uma()`, otherwise dedicated (port T/gpu/host.rs:14882). Implement `uma_opt()`: `host_if_initialized()` gives `uma_scope(h.is_uma(), h.is_amd(), on_wine(), off)`, cached in a `OnceLock` only once the host exists. On first true, log once at info level: `UMA host: dedicated {} MB, shared {} MB, effective {} MB; UMA optimisations on (VICTORYX_UMA=0 turns them off)`.
- [ ] **Step 4:** Run `cargo test -p vx-gpu --lib uma_tests`. Expected: PASS.
- [ ] **Step 5:** Commit: "feat(gpu): cached UMA scope for Windows AMD APUs (VICTORYX_UMA=0 off)".

### Task 2: UMA memory figures, reserve, placement and alias-share rule

**Files:**
- Modify: `R/gpu/cardmem.rs` (`look` ~157, `Figures::reserve` ~127, `may_place` ~254, `by_card`/`share_decision` ~303-401, `pack_copies` ~441, tests)

**Interfaces:**
- Consumes: `uma_opt()`, `Host::adapter_shared_memory`, `Host::effective_gpu_memory` (Task 1)
- Produces:
  - `pub(crate) fn uma_budget_cap(dedicated: u64, shared: u64) -> u64` (pure; ported from T/gpu/cardmem.rs:345-352)
  - `fn uma_figures(uma: bool, own_budget: u64, own_used: u64, shared_budget: u64, shared_used: u64, cap: u64) -> (u64 /*system*/, u64 /*used*/)`
  - `fn reserve_for(budget: u64, uma: bool) -> u64`
  - `fn place_limit(f: &Figures, uma: bool) -> u64`
  - `share_decision(asked, uma_opt: bool, effective: u64, budget, wine)`: new signature
  - `fn packs_on(amd: bool, budget: u64, uma: bool) -> bool`

- [ ] **Step 1: Failing tests**, porting T/gpu/cardmem.rs:461-469 verbatim for `uma_budget_cap`, plus:
  ```rust
  const MB: u64 = 1 << 20; const GB: u64 = 1 << 30;
  // not UMA: today's figures
  assert_eq!(uma_figures(false, 10*GB, 3*GB, 8*GB, 1*GB, 0), (10*GB, 3*GB));
  // UMA: own + shared/2 capped; used includes shared
  assert_eq!(uma_figures(true, 8014*MB, 2*GB, 12000*MB, 1*GB, 12288*MB), (12288*MB, 3*GB));
  // UMA with no shared figures and no cap: own budget, no zero
  assert_eq!(uma_figures(true, 8*GB, 1*GB, 0, 0, 0), (8*GB, 1*GB));
  assert_eq!(reserve_for(16*GB, true), 128*MB);
  assert_eq!(reserve_for(16*GB, false), 1*GB);
  // alias share: override wins; UMA shares only under 10 GiB effective; non-UMA unchanged
  assert_eq!(share_decision(Some(true), true, 20*GB, None, false).unwrap().share, true);
  assert_eq!(share_decision(None, true, 20*GB, None, false).unwrap().share, false);
  assert_eq!(share_decision(None, true, 8*GB, None, false).unwrap().share, true);
  assert_eq!(share_decision(None, false, 0, Some(8*GB), false).unwrap().share, true);
  assert_eq!(share_decision(None, false, 0, Some(12*GB), false).unwrap().share, false);
  assert!(packs_on(true, 20*GB, true));  assert!(!packs_on(true, 20*GB, false));
  ```
  Also update the existing `why` test at cardmem.rs:585-590 for the new signature, keeping its assertions.
- [ ] **Step 2:** Run `cargo test -p vx-gpu --lib cardmem`. Expected: compile FAIL.
- [ ] **Step 3:** Implement:
  - **`look()`:** when `uma_opt()`, unpack all four `video_memory()` values and call `uma_figures(true, …, uma_budget_cap(h.adapter_memory(), h.adapter_shared_memory()))`. Port the formula and comment from T/gpu/cardmem.rs:167-180. `uma_figures` uses `own + shared/2`, then `min(cap)` when `cap > 0`.
  - **`reserve()`:** becomes `reserve_for(self.budget, uma_opt())`.
  - **`may_place`:** uses `place_limit(&f, uma_opt())`, which is `f.target()` on UMA and `f.budget / 10 * 8` otherwise.
  - **`share_decision`:** with `uma_opt` true, the source is `Uma` and `share = effective < SHARE_UNDER`.
  - **`by_card`:** passes `uma_opt()` and `effective_gpu_memory().max(budget)` (port T/gpu/cardmem.rs:299-309). A non-AMD or Wine UMA host takes the old path with `uma=is_uma_if_ready()`. Keep today's `ShareSource::Uma ⇒ share` behaviour for that path only, so Intel and Proton are unchanged. Update both log texts.
  - **`pack_copies`:** passes `uma_opt()`.
- [ ] **Step 4:** Run `cargo test -p vx-gpu --lib cardmem`. Expected: PASS.
- [ ] **Step 5:** Commit: "feat(gpu): UMA memory figures and alias-share rule on AMD APUs (from tequila)".

### Task 3: UMA sizes for blocks, arenas, slabs, spares, accounting and kept mips

**Files:**
- Modify: `R/gpu/texheap.rs` (`select_block_size` ~317), `R/gpu/pieces.rs` (`UPLOAD` ~139), `R/gpu/texevents.rs` (`ARENA` ~110), `R/gpu/ownedslab.rs` (`HEAP`/`SLACK` ~39/45 and their uses at 68, 91, 102, 106, 168, 240, 263), `R/gpu/heaps.rs` (`UPLOAD_BURST_SPARES` ~71, uses at 154-191 and 623), `R/gpu/host.rs` (`SPARE_MOST` ~3681, use ~3792), `R/gpu/hostmem.rs` (`place_of` ~153), `R/gpu/mips.rs` (`kept_cap` ~1823)

**Interfaces:**
- Consumes: `uma_opt()`
- Produces (each pure, taking `uma: bool`):
  - `select_block_size(override_mb, figures, uma) -> u64`
  - `pieces::upload_bytes(uma) -> u64`
  - `texevents::arena_bytes(uma) -> u64`
  - `ownedslab::heap_bytes(uma) -> u64` and `slack_bytes(uma) -> u64`
  - `heaps::upload_burst_spares(uma) -> usize`
  - `host::spare_most(uma) -> u64`
  - `hostmem::place_for(heap: &D3D12_HEAP_PROPERTIES, uma: bool) -> Place`
  - `mips::effective_kept_cap(value: Option<&str>, uma: bool) -> Option<u64>`

- [ ] **Step 1: Failing tests**, one per file next to the existing tests:
  ```rust
  assert_eq!(select_block_size(None, Some(big_figures), true), 16 << 20);
  assert_eq!(select_block_size(Some("64"), Some(big_figures), true), 64 << 20); // override wins
  assert_eq!(select_block_size(None, Some(big_figures), false), BLOCK_STREAMING);
  assert_eq!(upload_bytes(true), 16 << 20); assert_eq!(upload_bytes(false), 32 << 20);
  assert_eq!(arena_bytes(true), 16 << 20); assert_eq!(arena_bytes(false), 32 << 20);
  assert_eq!((heap_bytes(true), slack_bytes(true)), (4 << 20, 16 << 20));
  assert_eq!((heap_bytes(false), slack_bytes(false)), (16 << 20, 64 << 20));
  assert_eq!(upload_burst_spares(true), 1); assert_eq!(upload_burst_spares(false), 3);
  assert_eq!(spare_most(true), 64 << 20); assert_eq!(spare_most(false), 128 << 20);
  assert_eq!(place_for(&wb_l0_custom, true), Place::Card); assert_eq!(place_for(&wb_l0_custom, false), Place::Pc);
  assert_eq!(effective_kept_cap(None, true), Some(512 << 20)); assert_eq!(effective_kept_cap(None, false), None);
  assert_eq!(effective_kept_cap(Some("none"), true), None); assert_eq!(effective_kept_cap(Some("256"), true), Some(256 << 20));
  ```
  `big_figures` = `Figures { budget: 16 GiB, system: 16 GiB, used: 2 GiB }`; `wb_l0_custom` = CUSTOM / WRITE_BACK / L0.
- [ ] **Step 2:** Run `cargo test -p vx-gpu --lib -- block_size upload_bytes arena_bytes heap_bytes burst spare_most place_for kept_cap`. Expected: compile FAIL.
- [ ] **Step 3:** Implement each function and route every former const use through it with `uma_opt()`.
  - In `ownedslab`, also check `LARGEST` (1 MiB) still fits: 4 per 4 MiB heap, as in TEQUILA. Adjust the "16 of them" doc comment.
  - Port the `none`/`off`/`unlimited` keywords from T/gpu/mips.rs:1760-1772.
  - In `mips.rs`, `kept_cap()` reads `uma_opt()` at first use. If it runs before the host exists, it must not cache a `false`: use `host_if_initialized()` and retry later.
- [ ] **Step 4:** Run the same command. Expected: PASS. Also run `cargo test -p vx-gpu --lib`. Expected: all pass, no regressions.
- [ ] **Step 5:** Run `cargo clippy -p vx-gpu --all-targets -- -D warnings` (expected: clean), then `cargo fmt --check` (expected: clean).
- [ ] **Step 6:** Commit: "feat(gpu): UMA heap/arena/slab sizes, WB L0 card accounting and 512 MiB kept-mips default (from tequila)".
- [ ] **Step 7:** Credit TEQUILA in `CREDITS.md`. Commit: "docs: credit neon-agi/tequila".

---

## PR 2 — Launcher (`uma/2-launcher`, from `main`)

### Task 4: UMA probe, Strix Halo recognition, UMA sizing, UI line

**Files:**
- Modify: `launcher/Cargo.toml` (add `"Win32_Graphics_Direct3D"` and `"Win32_Graphics_Direct3D12"` features)
- Modify: `launcher/src/hw.rs` (`GpuInfo` ~29, `gpus()` ~393, `summary` ~283, tests)
- Modify: `launcher/src/profile.rs` (`decide` ~120-215, tests ~700+)

**Interfaces:**
- Produces:
  - `GpuInfo { …, pub uma: bool }` (serde default false)
  - `pub fn is_strix_halo(vendor: u32, device: u32, name: &str) -> bool`
  - `pub fn uma_in_scope(gpu: &GpuInfo) -> bool` (= `gpu.uma && gpu.vendor_id == VENDOR_AMD`; the launcher is Windows-native, so Wine is out by construction)
  - `pub fn uma_budget_cap(dedicated: u64, shared: u64) -> u64` (same formula as runtime Task 2)
  - `pub fn sizing_memory(gpu: &GpuInfo) -> u64` (UMA in scope: cap; else `dedicated_vram`)

- [ ] **Step 1: Failing tests:**
  ```rust
  assert!(is_strix_halo(0x1002, 0x1586, "AMD Radeon(TM) 8060S Graphics"));
  assert!(is_strix_halo(0x1002, 0x0000, "AMD Radeon(TM) 8050S Graphics"));
  assert!(!is_strix_halo(0x1002, 0x15BF, "AMD Radeon(TM) 780M Graphics"));
  // sizing → (console, stream budget) through decide():
  // Strix Halo 16 GB carveout, 32 GB RAM (16384 MB ded, 8192 MB shared)  → Series X, stream budget None (16 GiB ≥ 15)
  // Strix Halo 8 GB carveout, 32 GB RAM (8014 MB ded, 12107 MB shared)  → Series X, 3000
  // 780M, 512 MB carveout, 32 GB RAM (uma, 512 MB ded, 16 GB shared)    → Series S, 2000 (8.5 GiB effective)
  // RX 9070 XT discrete (16 GB, uma=false)                                → unchanged from today
  // AMD APU with uma=false (Steam Deck-like / probe failed)               → unchanged from today
  ```
  Build each case with the existing `owner_pc`/`gpu(..)` test helpers (hw.rs ~611-629), extended with `uma` and `shared`.
- [ ] **Step 2:** Run `cargo test` in `launcher/`. Expected: compile FAIL.
- [ ] **Step 3:** Implement.
  - **`gpus()`:** for each non-software AMD adapter, call `D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_11_0)` and `CheckFeatureSupport(D3D12_FEATURE_ARCHITECTURE1)`. Store `arch.UMA`, drop the device, and on any failure use `false`.
  - **`decide`:** on `uma_in_scope`, the memory is `sizing_memory(g)`, and `small_card` = memory < `SERIES_X_VRAM_BYTES` || !`is_strix_halo(..)`. The stream budget is `stream_budget_for(memory, console)`.
  - **Notes:** say `"Console: … (auto: unified memory, {} usable of {} carveout)"`, and the GPU note appends `", unified memory (APU)"`.
  - **`summary`:** gets a row `("Memory type", "Unified memory (APU)")` when `uma`.
- [ ] **Step 4:** Run `cargo test` and `cargo clippy --all-targets -- -D warnings` in `launcher/`. Expected: PASS and clean.
- [ ] **Step 5:** Run `cargo run --release` in `launcher/` on the dev box. Expected: the hardware page shows the RX 9070 XT with no "Unified memory" row, and the console note is unchanged.
- [ ] **Step 6:** Commit: "feat(launcher): detect AMD APU unified memory and size console/stream budget from it".

---

## PR 3 — Changed-bytes-only uploads (`uma/3-wb-uploads`, from `uma/1-foundation`)

### Task 5: diff-copy and its benchmark

**Files:**
- Modify: `R/gpu/shadow.rs` (beside `changed_runs*`, ~1422-1660; tests ~5401-5560)

**Interfaces:**
- Produces: `pub(crate) unsafe fn diff_copy_wb(dst: *mut u8, src: &[u8]) -> usize`. It writes the bytes of `src` that differ from `dst[..src.len()]` and returns how many bytes it wrote. The scalar, AVX2 and AVX-512BW variants are picked at runtime with the existing `has_avx512bw()` and `is_x86_feature_detected!("avx2")`.

- [ ] **Step 1: Failing tests.** Port T/gpu/shadow.rs:5912-5960, the exhaustive equivalence of all variants against the scalar version over destination offsets 0..64 and lengths 0..300 with random diffs. After each call, `dst == src` and the returned count ≤ len.
- [ ] **Step 2:** Run `cargo test -p vx-gpu --lib diff_copy`. Expected: compile FAIL.
- [ ] **Step 3:** Port T/gpu/shadow.rs:1472-1660 (scalar 1472, avx2 1534, avx512 1579, dispatch 1629).
- [ ] **Step 4:** Run `cargo test -p vx-gpu --lib diff_copy`. Expected: PASS.
- [ ] **Step 5:** Add `#[ignore = "benchmark"] fn diff_copy_vs_copy_bench()`. It covers buffer sizes 64 KiB, 1 MiB and 8 MiB, with 0, 5, 50 and 100 % of 64-byte lines changed. It compares `copy_nonoverlapping` with each diff-copy variant, best of 20, and prints `BENCH diff_copy/<variant>/<size>/<pct> <GB/s> GB/s`.
- [ ] **Step 6:** Run `pwsh -File scripts/bench-tequila-port.ps1 -Suite micro -Tests "vx-gpu::diff_copy_vs_copy_bench" -Runs 5 -Out target/bench-diffcopy.md`. Expected: a table with 36 labels.
- [ ] **Step 7:** Commit: "perf(gpu): write-only-changed diff copy (AVX-512/AVX2) with benchmark (from tequila)".

### Task 6: WB L0 direct bufobj, taken rings, copyheaps slabs, WriteWatch skip

**Files:**
- Modify: `R/gpu/copyheaps.rs` (add WB L0 and GPU_UPLOAD filling slabs next to `FILLING` ~86 and `buffer` ~125)
- Modify: `R/gpu/host.rs` (WB L0 and GPU_UPLOAD title buffer makers next to `owned_title_buffer` ~17234 and `shared_buffer` ~16958)
- Modify: `R/gpu/shadow.rs` (`owned_copy` ~2276, `uploaded_copy` ~2520, `object_written` ~4034, `taken_written` ~4057, `first_sends` ~4237; `Shadow` fields)

**Interfaces:**
- Consumes: `diff_copy_wb` (Task 5), `uma_opt()`, `pack_copies()`, `Host::gpu_upload_supported()` (host.rs ~17026), `watch::writes` (`R/gpu/watch.rs:435`), `regions::in_committed_heap` (`R/gpu/regions.rs:850`), `regions::in_taken`
- Produces:
  - `pub(crate) fn wb_uploads() -> bool` = `uma_opt() && host().is_some_and(|h| h.gpu_upload_supported())` (`is_amd` is already in `uma_opt`)
  - `copyheaps::buffer_wb_l0(size, make)` and `copyheaps::buffer_gpu_upload(size, make)`, with the same shape as `copyheaps::buffer`
  - `Host::owned_title_wb_l0_buffer(...)` and `Host::owned_title_gpu_upload_buffer(...)`, mirroring `owned_title_buffer`'s parameters

- [ ] **Step 1: Failing tests** (pure, no GPU):
  - `fn watch_pages_to_copy(dirty: &[usize], base: usize, len: usize, page: usize) -> Vec<(usize, usize)>` merges dirty 64 KiB pages into ranges clipped to `[base, base+len)`. Test it on empty, single, adjacent-merge and clipped-at-both-ends inputs.
  - Test that `wb_uploads()` is false when no host exists.
- [ ] **Step 2:** Run `cargo test -p vx-gpu --lib watch_pages_to_copy`. Expected: compile FAIL.
- [ ] **Step 3:** Port the pieces:
  - **copyheaps:** T/gpu/copyheaps.rs:86-210.
  - **Host makers:** T/gpu/host.rs:15138 (packing), 15226, 15288 and 15506.
  - **shadow, bufobj:** `uploaded_copy` T/gpu/shadow.rs:2611-2690, but **drop the zero-copy branch 2619-2642**. Also `direct_object_upload` 4180-4250, `object_written` 4310-4340 and `first_sends` 5215-5275.
  - **shadow, taken rings:** the `owned_copy` taken branch 2348-2400, `direct_taken_upload` 4258-4300 and `taken_written` 4345-4378.
  - **WriteWatch skip:** 4166-4230, extracting `watch_pages_to_copy`.

  Every new branch is entered only when `wb_uploads()` is true. Otherwise today's code runs untouched. Adapt to ReVIve's `ownedslab::place` 5-tuple and `prefer_copyheaps_first`, keeping both for the non-UMA path.
- [ ] **Step 4:** Run `cargo test -p vx-gpu --lib`. Expected: all PASS.
- [ ] **Step 5:** Run `cargo build --release -p victory`. Then on the dev box (non-UMA) run `revive-runtime.exe` exactly as before, without launching the game: `build-info` and `translate --list <GamePath>`. Expected: both succeed, and no "UMA host" line appears in the log.
- [ ] **Step 6:** Run `cargo clippy -p vx-gpu --all-targets -- -D warnings`. Expected: clean.
- [ ] **Step 7:** Commit: "perf(gpu): WB L0 direct bufobj and taken-ring uploads with WriteWatch skip on AMD APUs (from tequila)".

---

## PR 4 — wcheap decommit (`uma/4-decommit`, from `uma/1-foundation`)

### Task 7: decommit duplicate CPU pages after first upload

**Files:**
- Modify: `R/gpu/wcdemand.rs` (`LIVE` ~47, `allocated` ~94, `freeing` ~120)
- Modify: `R/gpu/wcheap.rs` (`Registered::Taken(bool)` ~239/284, `create_ended`, `locked`)
- Modify: `R/gpu/shadow.rs` (`Registered::Taken` matches ~3890/3933/3977)

**Interfaces:**
- Consumes: `uma_opt()`
- Produces:
  - `fn unshared_interior_pages(start: usize, len: usize, neighbours: &BTreeMap<usize, usize>) -> Option<(usize, usize)>`
  - `pub(crate) fn decommit_owned(start: usize)`
  - `pub(crate) fn ensure_committed(start: usize, len: usize)`
  - `Registered::Taken { initial_data: bool, decommit_after_first: bool }`
  - `LIVE: BTreeMap<usize, (usize, bool)>`

- [ ] **Step 1: Failing tests.** Port the `unshared_interior_pages` tests from T/gpu/wcdemand.rs: a boundary page shared with a neighbour is kept, a lone allocation gives its interior pages, and an allocation under 3 pages gives none. Add `decommit_after_first == false` whenever `uma=false` via a pure `fn decommit_wanted(uma: bool, ring: bool, gpu_owned: bool) -> bool`.
- [ ] **Step 2:** Run `cargo test -p vx-gpu --lib wcdemand`. Expected: compile FAIL.
- [ ] **Step 3:** Port T/gpu/wcdemand.rs:94-205 and the wcheap `registering`/`create_ended`/`locked` changes. Gate them with `decommit_wanted(uma_opt(), …)`.
- [ ] **Step 4:** Run `cargo test -p vx-gpu --lib`. Expected: PASS.
- [ ] **Step 5:** Add `#[ignore = "benchmark"] fn decommit_recommit_bench()`. For 1000 allocations of 256 KiB in a `VirtualAlloc` reservation, time commit, decommit of the interior and recommit. Print `BENCH wcheap/<op> <us> us/op`, plus `BENCH wcheap/saved <MB> MB` for the interior bytes freed. Run it with `scripts/bench-tequila-port.ps1 -Suite micro -Tests "vx-gpu::decommit_recommit_bench"`. Expected: table.
- [ ] **Step 6:** Commit: "perf(gpu): decommit duplicate wcheap pages after first upload on AMD APUs (from tequila)".

---

## PR 5 — `finals::refresh` (`perf/finals-refresh`, from `main`)

### Task 8: scoped refresh

**Files:**
- Modify: `R/gpu/finals.rs` (`mark` ~625, `missing` ~684, `refresh` ~727-800, tests)

**Interfaces:**
- Produces: unchanged public signature of `refresh(held, from, to, path, copy) -> Option<(Vec<(usize, usize)>, usize)>`

- [ ] **Step 1: Failing/guard tests.** Port T/gpu/finals.rs:1709 and `refresh_scoped_eviction_and_batch_mark_preserve_outside_entries` (:1735). Port the bench `benchmark_finals_refresh_scoped_vs_retain` (:1806), which embeds the old implementation for A/B. Make the bench print `BENCH finals_refresh/<old|new>/<case> <ns> ns`.
- [ ] **Step 2:** Run `cargo test -p vx-gpu --lib finals`. Expected: the equivalence tests pass against the current code where they test behaviour, and the bench compiles. Note which tests fail on old code; those are the new invariants.
- [ ] **Step 3:** Port `SmallFinals`/`overlapping_small` (T 454-487), batched `mark` (661), `for_each_missing` (726) and `refresh` (777-884). Keep ReVIve's `merge_interval` and seqlock index.
- [ ] **Step 4:** Run `cargo test -p vx-gpu --lib finals`. Expected: PASS.
- [ ] **Step 5:** Run `scripts/bench-tequila-port.ps1 -Suite micro -Tests "vx-gpu::benchmark_finals_refresh_scoped_vs_retain","vx-gpu::benchmark_finals_per_class_vs_monolithic_span" -Runs 5`. Expected: new ≤ old in every case. If any case regresses, stop and report it rather than committing.
- [ ] **Step 6:** Commit: "perf(gpu): scoped finals refresh without whole-map retain (from tequila)".

---

## PR 6 — Exact finiteness folds (`shader/finite-folds`, from `main`)

### Task 9: value-range analyses and bit-exact folds

**Files:**
- Modify: `R/shader/emit/bitcode.rs` (analyses next to existing value helpers)
- Modify: `R/shader/emit/bitcode/opt.rs` (`simplify` ~1022, beside the constant `legacy_mul` fold ~1163; tests)

**Interfaces:**
- Produces:
  - `is_provably_finite_f32(v) -> bool`
  - `is_provably_nonneg_f32(v) -> bool`
  - `is_provably_nonzero_finite_f32(v) -> bool`
  - `max_abs_f32(v) -> Option<f32>`

  All four are methods on the same type as T/shader/emit/bitcode.rs:736/1138/1451/1458.

- [ ] **Step 1: Failing tests.** Port T opt.rs test :6741 and the p3c3a test, keeping only the cases whose fold is bit-exact. Add a negative test: `legacy_mul(x, y)` with `x` possibly ±0 and `y` possibly negative must **not** fold, because of sign-of-zero.
- [ ] **Step 2:** Run `cargo test -p vx-shader --lib finite`. Expected: FAIL.
- [ ] **Step 3:** Port the analyses and the folds from T opt.rs:2015-2028 and 2280-2360, **without** the `host_fast`/`host_float_bits` branches.
- [ ] **Step 4:** Run `cargo test -p vx-shader`. Expected: all PASS. Run `cargo test --release -p vx-shader --lib benchmark_bitcode_opt_and_write -- --ignored --nocapture`. Expected: runs. The digest changes, which is expected; record it.
- [ ] **Step 5:** Run `scripts/bench-tequila-port.ps1 -Suite translate -GamePath <game dir> -Runs 3 -Out target/bench-finite.md`. Expected: a wave32/wave64 table. Fewer DXIL bytes or equal is the expected direction. Translate wall-time change should be within noise or better.
- [ ] **Step 6:** Commit: "perf(shader): bit-exact finiteness folds for legacy_mul and fcmp oeq 0 (from tequila) [Cache: FULL]".

---

## PR 7 — Load coalescing and phi retype (`shader/coalesce-loads`, from `shader/finite-folds`)

### Task 10: `retype_float_phis`

**Files:**
- Modify: `R/shader/emit/bitcode/opt.rs` (port T opt.rs:4173-4390 plus its 8 tests; wire it in the pass order like T opt.rs:520-603)

- [ ] **Step 1:** Port the 8 tests. Run `cargo test -p vx-shader --lib retype_float_phis`. Expected: FAIL.
- [ ] **Step 2:** Port the pass. Run `cargo test -p vx-shader`. Expected: PASS.
- [ ] **Step 3:** Commit: "perf(shader): retype float phis to drop loop-edge bitcasts (from tequila) [Cache: FULL]".

### Task 11: `coalesce_raw_loads`

**Files:**
- Modify: `R/shader/emit/bitcode.rs` (`known_align` port of T bitcode.rs:664; reuse ReVIve's `max_u32` where T uses `known_u32_max` :458)
- Modify: `R/shader/emit/bitcode/opt.rs` (`coalesce_handle_kind` T:3049, `decompose_raw_offset` T:3133, `coalesce_raw_loads` T:3181; wire it like T:536/583)
- Modify: `R/shader/emit/mod.rs` (heap-view slot helper next to the slot constants ~137)

- [ ] **Step 1: Failing tests.**
  - Four adjacent dword raw loads at `base+0/4/8/12` with `known_align(base) ≥ 16` become one 4-dword load.
  - Misaligned base: unchanged.
  - Different handles: unchanged.
  - An intervening store to the same resource: unchanged.
- [ ] **Step 2:** Run `cargo test -p vx-shader --lib coalesce_raw_loads`. Expected: FAIL.
- [ ] **Step 3:** Port. Run `cargo test -p vx-shader`. Expected: PASS.
- [ ] **Step 4:** Run `scripts/bench-tequila-port.ps1 -Suite translate -GamePath <game dir> -BaseRef shader/finite-folds -Runs 3 -Out target/bench-coalesce.md`, plus a count of `rawBufferLoad` calls in the dump (add `-CountOps rawBufferLoad` to the script). Expected: fewer raw loads; DXIL bytes equal or lower.
- [ ] **Step 5:** Commit: "perf(shader): coalesce adjacent raw buffer loads into dwordx4 (from tequila) [Cache: FULL]".

---

## Finish

- [ ] Run `cargo test --workspace` in `runtime/` and `cargo test` in `launcher/` on each branch. Expected: green.
- [ ] Run `scripts/ci.ps1`, if it runs locally, on each branch. Expected: green.
- [ ] Each PR body includes:
  - the goal label (`goal:amd-linux-parity` for 1–4, `goal:frame-pacing-perf` for 5, `goal:shader-compile-speed` for 6–7)
  - net lines, the new `VICTORYX_UMA` flag (PR 1 only) and any hot-path work
  - the bench table with evidence class
  - for UMA PRs, the "untested on APU hardware" line
