# UMA-gated port of TEQUILA (neon-agi/tequila) — design

Date: 2026-12-13
Source: https://github.com/neon-agi/tequila @ 3b383a4 (GPL-3.0-or-later, same as ReVIve; credit in CREDITS.md)

## Intent

TEQUILA is a sibling fork of the larp codebase tuned for AMD Strix Halo APUs
(RDNA 3.5, unified LPDDR5X). Its memory work assumes the GPU's memory *is*
system memory. We want that work in ReVIve, but switched on **only** on
unified-memory (UMA) machines, decided by the runtime itself, with the
launcher recognising such machines and choosing sensible defaults for them.
Discrete-GPU users (NVIDIA and AMD, Windows and Linux) must see no change.

We also take TEQUILA's non-UMA patches that are worth it, each backed by a
before/after number from a script (micro-benchmark or offline `translate`),
never an in-game run.

## Goals

- One UMA truth in the runtime: D3D12 `ARCHITECTURE1::UMA` on the adapter in
  use, cached at host creation.
- UMA memory engine from TEQUILA, gated on that truth.
- Launcher shows the machine is UMA/APU and sizes console + stream budget from
  carveout + shared memory instead of dedicated VRAM alone.
- Selected non-UMA patches, each with a scripted A/B number in its PR.
- Every new pure function covered by a GPU-free unit test.

## Non-goals

- TEQUILA's UI, overlay, F10 menu, input/KB+M, installer, branding, presets.
- TEQUILA replacement HLSL shaders (456f02b5, fd465200, 7c649c42 variant):
  they depend on its t252 packed-shift layout and `keep-translation-views`,
  which ReVIve doesn't have, and their benefit is GPU-only (in-game).
- AMD root-signature / t252 shift packing from TEQUILA v2.6.0 (huge, cache
  invalidating, game-run only).
- Runtime items only measurable in game (present pacing, ECL coalescing,
  thread-affine allocators, depth-twin barrier skips, RT fast-build flags,
  startup DXIL purge). Listed under "Later" for a future pass.

## Anti-goals (failure even if it "works")

- Any behaviour change on a non-UMA machine from the UMA work (PRs 1–4).
  The non-UMA patches (PRs 5–7) are meant for everyone and must be
  bit-exact (shader) or behaviour-identical (CPU), proven by tests.
- New crash classes on UMA: TEQUILA's zero-copy bufobj (`LARP_UMA_ZEROCOPY_BUFOBJ`)
  caused `0x887A0006` page faults; it and zero-copy fed heap are **not** ported.
- Env-var sprawl: TEQUILA has seven `LARP_UMA_*` flags; we add one.
- A mega-PR: AGENTS.md wants one focused change per PR.

## Constraints

- AGENTS.md: platform-specific work behind runtime gates; perf/shader/gpu PRs
  need measured before/after; shader changes are `Cache: FULL`, checked on
  wave32 and wave64 with `translate --jobs 8 <path>` wall time + DXIL bytes;
  regression test for each code change.
- No UMA hardware here (dev box is RX 9070 XT). UMA paths can be unit-tested,
  micro-benchmarked and forced on for logic checks, but real-hardware
  validation needs an APU tester. PR bodies say so plainly.
- Offline `translate` never sets an AMD host (`shader_replace::without_host()`),
  so AMD-gated translator changes need a CLI override to be measurable.

## Approaches considered

1. **Runtime self-detects; launcher informs and sizes (chosen).** The runtime
   gates every UMA path on its own cached `is_uma()`; the launcher detects
   UMA via DXGI for display and for console/stream-budget sizing, but passes
   no UMA flag. Works for anyone running the runtime directly, and there is
   one source of truth.
2. Launcher detects and sets env flags (TEQUILA's launcher style). Rejected:
   running `revive-runtime` without the launcher would silently lose the
   optimisations, and it multiplies env vars.
3. Per-feature env flags like TEQUILA. Rejected: env-var sprawl; one master
   switch is enough for triage.

## Decisions (user)

- Port scope: UMA engine + worthwhile non-UMA patches, benchmarked by script.
- **Alias-pool sharing on UMA follows TEQUILA**: on a UMA host, share only when
  the effective GPU memory (dedicated carveout + shared/2, at least the
  budget) is under `SHARE_UNDER` (10 GiB). A 32 GB Strix Halo therefore does
  not share (TEQUILA reports blue edge halos on RDNA 3.5 when it does).
  `VICTORYX_ALIAS_SHARE=1/0` still overrides. This replaces ReVIve's current
  "UMA ⇒ share" rule in `cardmem::share_decision`.

## Design

### Runtime gate (PR 1)

- `Host::is_uma()` — cached at device creation from the existing
  `ARCHITECTURE1` query (`host.rs` `is_uma_if_ready`), plus
  `Host::adapter_shared_memory()` (DXGI `SharedSystemMemory`) and
  `effective_gpu_memory()` = dedicated + shared/2 on UMA, dedicated otherwise.
- `uma_opt()` — `is_uma()` && the machine is in the UMA scope (see "UMA
  scope and merge bar") && not `VICTORYX_UMA=0`. The single new env var; documented
  in RUNTIME_SWITCHES.md as a triage switch to be removed once APU testers
  have soaked it. Every UMA path below checks `uma_opt()`.
- `VICTORYX_UMA=0` restores exactly today's ReVIve behaviour on a UMA machine,
  including the old "UMA ⇒ share" alias rule, so testers can A/B. There is no
  force-on value (builder's call: forcing UMA paths on a discrete card would
  be a non-UMA behaviour change; logic is covered by unit tests that take
  `uma: bool`).
- Logged once at startup: `UMA host: dedicated X MB, shared Y MB, effective Z MB`.
- Pure decision functions take `uma: bool` as a parameter (the way
  `select_block_size` and `share_decision` already do) so tests need no GPU.

### UMA defaults (PR 1, small, all behind `uma_opt()`)

- `cardmem`: TEQUILA's whole UMA figures model, not just the cap (builder's
  call: raising the budget without counting shared usage would overstate
  headroom for `may_grow`/`may_place`/kept-mips/texheap): budget =
  `uma_budget_cap` (min(own + shared/2, max(dedicated, 12 GiB) ∧
  dedicated + shared/2)), used = own + shared usage, `may_place` limit =
  `target()`, 128 MiB reserve.
- Alias-share rule as decided above.
- `pack_copies` forced on for AMD UMA (not Wine).
- `texheap::select_block_size`: 16 MiB on UMA.
- `pieces` UPLOAD and `texevents` ARENA 16 MiB, `ownedslab` 4/16 MiB on UMA.
- Upload burst spares capped at 1 on UMA; scratch `SPARE_MOST` 64 MiB on UMA.
- `hostmem::place_of`: CUSTOM WB L0 counts as card memory on UMA.
- Kept-mips default 512 MiB on UMA when `VICTORYX_KEPT_MIPS_MB` is unset.

### Launcher (PR 2)

- `hw.rs`: `GpuInfo.uma` from a real probe — create a D3D12 device on the
  chosen adapter and read `ARCHITECTURE1::UMA`, the same query as the
  runtime (builder's call: the name/VRAM guess in `looks_integrated` would
  disagree with the runtime). Apply the same scope filter as the runtime.
  Add Strix Halo (0x1586, "8060S"/"8050S") to `gpu_family`.
- `profile.rs::decide`: on in-scope UMA, effective memory = the runtime's
  `uma_budget_cap` formula. Series X only when effective ≥ the existing
  11 GiB threshold **and** the family is Strix Halo; other APUs get Series S
  whatever their RAM (builder's call: a 780M with 64 GB RAM has the memory
  for Series X but not the GPU). Stream budget from effective memory.
  Unit tests: Strix Halo 8 GB and 16 GB carveout on 32 GB; 780M 512 MB
  carveout on 32 GB; a discrete card (unchanged result).
- UI: a "Unified memory (APU)" line in the hardware summary, in English like
  every other launcher string (the launcher has no localisation;
  `locales/*.json` is the runtime's).
- No new env vars passed.

### Changed-bytes-only uploads (PR 3, AMD UMA + GPU_UPLOAD only)

- `diff_copy_wb` scalar/AVX2/AVX-512BW, next to the existing `changed_runs`
  in `shadow.rs`, with TEQUILA's exhaustive alignment/size equivalence tests.
- WB L0 direct bufobj (`object_written`, `first_sends`, `uploaded_copy`) and
  WB L0 taken rings (`owned_copy`, `taken_written`), copyheaps WB L0 /
  GPU_UPLOAD filling slabs, WriteWatch dirty-page skip for bufobj ≥ 256 KiB.
- Gate: `uma_opt() && is_amd() && gpu_upload_supported()` — TEQUILA only
  proved this on RDNA 3.5; Intel/other UMA keeps today's path.
- Benchmark (ignored test, script-run): diff-copy vs `copy_nonoverlapping`
  throughput at 0/5/50/100 % changed bytes over 64 KiB–8 MiB buffers, into
  ordinary and (where the box allows) write-combined memory, scalar/AVX2/AVX-512.

### wcheap decommit (PR 4, UMA only)

- TEQUILA's `unshared_interior_pages` / `decommit_owned` / `ensure_committed`
  in `wcdemand.rs`, `Registered::Taken{..}` changes in `wcheap.rs`/`shadow.rs`.
- Pure test for `unshared_interior_pages`; benchmark = synthetic
  commit/decommit/recommit cost script.
- `SEC_RESERVE` physical sections are **not** in this round (moved to Later;
  builder's call): TEQUILA applies them to every machine, and vx-hle
  allocates physical pages before the D3D12 host exists, so a UMA-only gate
  would need a second, early UMA probe.

### Non-UMA patches (PRs 5–7, each its own PR)

5. `finals::refresh` scoped rewrite (vendor-neutral, CPU). Benchmark: port
   TEQUILA's `benchmark_finals_refresh_scoped_vs_retain` + equivalence tests.
6. Exact finiteness folds (`legacy_mul`, `fcmp oeq x, 0`) — bit-exact
   branches only. Benchmark: `translate --jobs 8` wall time + summed
   `VICTORYX_EMIT_DUMP` DXIL bytes, wave32 and wave64, plus
   `benchmark_bitcode_opt_and_write`.
7. `coalesce_raw_loads` (dwordx4) + `retype_float_phis`. Same benchmark,
   plus count of raw buffer loads in the dump.

PRs 6–7 are vendor-neutral and ungated, as in TEQUILA (builder's call): only
the bit-exact parts are ported, so they change DXIL for every vendor without
changing results; wave32 (NVIDIA) and wave64 (AMD) numbers are both the
evidence. No AMD-only translator work is in this round, so no
`--host-vendor` flag is needed. Each shader PR is `Cache: FULL` and registers
new modules in `vx_shader::sources()`.

### Benchmark harness

`scripts/bench-tequila-port.ps1`: builds release, runs the ignored
benchmarks above N times, optionally runs `translate` on a given game path
for a base and a head build (two worktrees), and writes a markdown table
(median, p95, delta %) to paste into PR bodies.

## Later (not in this round)

Present pacing, ECL coalescing, thread-affine allocators, RT dynamic BLAS
fast-build, startup DXIL purge, CFG simplify/entry-invariant hoist, AMD-native `Frc`
(would need `translate --host-vendor`), `SEC_RESERVE` physical sections, heaps.rs
UMA slab sizes + `CardTiles` (needs a `heaps.rs` refactor: per-heap size).

## UMA scope and merge bar (user decisions)

1. **Scope: Windows AMD APUs only.** `uma_opt()` = `is_uma()` && `is_amd()`
   && `!on_wine()` && not `VICTORYX_UMA=0`. Intel iGPUs and Proton/Steam Deck
   keep today's behaviour (including today's alias-share rule). The launcher
   applies the same filter.
2. **Merge bar: land on tests + script benchmarks.** Each UMA PR carries unit
   tests and micro-benchmark numbers, and its body states plainly that it is
   untested on real APU hardware and that `VICTORYX_UMA=0` switches it off.

## Left to the builder

Exact placement/naming inside each file, how the `uploaded_copy` adaptation
fits ReVIve's `ownedslab::place` 5-tuple and `prefer_copyheaps_first`, test
names, the order of PRs 5–7.
