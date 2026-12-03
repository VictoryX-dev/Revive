# Building: development builds, packages, and what they cost

Measured on 2026-11-30 on the owner's PC: Ryzen 9 9950X3D (16 cores, 32
threads), 32 GB RAM, rustc 1.98.1. Times are cargo's own "Finished" lines,
or wall time to the second from `scratchpad\bench.ps1`. CPU is the mean
system-wide use, sampled each second. Peak is the summed working set of
`rustc` and the linker. Every row is a real run; "real edit" means a
constant used by live code was changed (and changed back: both timed).
Touching only a file's time does not count, since incremental compilation
then finds nothing to do.

## Commands

| what | command | where it goes |
|---|---|---|
| Try a change in the game | `scripts\dev-build.ps1` | `dist\dev` |
| The same with the `diagnostics` feature | `scripts\dev-build.ps1 -Diag` | `dist\dev-diag` |
| A package to share, and definitive benchmarks | `scripts\package.ps1 -FidelityFxDir ... -AgilitySdkDir ...` | `dist\VictoryX-AMD-<version>-<hash>[.zip]` |
| Only compile | `cargo build --profile fast -p victory` (`--profile diag --features diagnostics`) | `runtime\target\fast`, `runtime\target\diag` |

`dev-build.ps1`:
- builds the runtime with the `fast` profile (`diag` with `-Diag`, in its own
  folder) and the launcher (a no-op when unchanged);
- copies into the reused folder only what changed. The FidelityFX and
  Agility SDK DLLs are copied once: pass `-FidelityFxDir` and
  `-AgilitySdkDir` the first time, or set `VICTORYX_FIDELITYFX_DIR` and
  `VICTORYX_AGILITY_SDK`;
- checks that `victory.exe` exports the `D3D12SDKVersion` of the shipped
  `D3D12Core.dll`;
- makes no source archive and no ZIP, and leaves the shader and pipeline
  caches under `%LOCALAPPDATA%\VictoryX\cache` alone. The translator's
  fingerprint does not depend on the profile, so release and development
  builds share the pre-built store.

It also guards against running the wrong binary:
- **Build label:** it names the build after its source: `Vdev <hash>` or
  `Vdev <hash>-dirty` (uncommitted changes under `runtime\` or
  `launcher\`), plus `-diag`.
- **Where the label shows:** in `BUILD.txt`, in the overlay, and as the
  first line of every `victory run` log (`victory build build="Vdev
  062e86f-dirty" exe=...`). Other subcommands keep their output as it was;
  tests compare it.
- **Failed builds:** the folder's `victory.exe` is renamed
  `victory.exe.stale`, and `BUILD.txt` says `FAILED`.

## Profiles (`runtime/Cargo.toml`)

| profile | settings | use |
|---|---|---|
| `release` | thin LTO, 1 codegen unit, not incremental | packages, definitive benchmarks |
| `fast` | `lto = false` (thin-local), 64 codegen units, incremental, `opt-level = 3`, line tables | development |
| `diag` | `fast` | development with `--features diagnostics` |

`lto = "off"` and `lto = false` are not the same:
- **`"off"`:** no LTO at all.
- **`false`:** thin LTO across the codegen units of one crate.

With `"off"`, BCPack's AVX2 decoding ran at 104-121 MB/s against
362-365 MB/s for `release`. The inner loop was as fast; what was lost is
inlining around it. With `false` it ran at 353-357 MB/s.

## Measured

### Rebuild times

| change | release | fast (chosen) |
|---|---|---|
| clean (all crates and dependencies) | 132 s | 36.9-39.5 s |
| nothing | 1 s | 1 s |
| commit hash only (before the decoupling below) | 116 s | — |
| commit hash only (after) | 58.7 s | 2.0 s |
| `victory-gpu` (real edit) | 110.7-114.8 s | 7.9-8.4 s |
| `victory-shader` | 129 s (touch) | 12.4 s |
| `victory-hle` | 70 s (touch) | 2.6 s |
| `apps/victory` (real edit; almost all linking) | — | 1.2-1.4 s |
| launcher (touch) | 9.4 s | 9.4 s |
| `scripts\package.ps1`, all of it (release build after a source change, launcher, checks, archive, ZIP) | 130.8 s | — |

`diag`, measured with the earlier settings (16 codegen units, no LTO):
clean 47.8 s, `victory-gpu` edit 9.0 s, `victory-hle` edit 2.2 s.

The whole `dev-build.ps1` (build, check, copy):
- first run: 12.9 s;
- unchanged: 0.8 s;
- after a `victory-gpu` edit: 9.6 s;
- first `-Diag` run: 63.7 s (a one-time rebuild for the profile change).

### Profile variants tried (real edits)

| variant | `victory-gpu` edit | `victory-shader` edit | clean | AVX2 BCPack MB/s |
|---|---|---|---|---|
| `lto = "off"`, 16 units | 6.6-6.8 s | 8.2-8.3 s | 35.6 s | 104-119 |
| `lto = "off"`, 32 units | 4.5 s | 7.7-7.9 s | 32.7 s | 111-121 |
| `lto = "off"`, 64 units | 3.9-4.0 s | 7.5-7.6 s | 35.8 s | 108-113 |
| `lto = "off"`, `opt-level = 2` | 6.6 s | 8.1-8.2 s | 35.6 s | not run |
| `lto = false`, 16 units | 10.7 s | 12.4-12.6 s | 37.3 s | 353-355 |
| **`lto = false`, 64 units** | **7.9-8.4 s** | **12.4 s** | **36.9 s** | **354-357** |
| `release` | 110.7-114.8 s | — | 132 s | 362-365 |

`opt-level = 2` saved no compile time, so it was dropped.

### Release with more codegen units (thin LTO kept): measured, not adopted yet

| release variant | clean | `victory-gpu` edit | AVX2 BCPack MB/s |
|---|---|---|---|
| current: 1 codegen unit | 132 s | 110.7-114.8 s | 362-365 |
| 8 units | 48.0 s | 34.7-36.8 s | 360-362 |
| 16 units | 47.9 s | 33.6-33.7 s | 359-362 |
| 32 units | 52.1 s | 38.7 s | 354-356 |

16 units would rebuild a package about 3.3 times faster, with the CPU
benchmark within about 1 %. `release` stays at 1 unit until a gameplay
comparison in the same scene (submission preparation, native frame
rate, frame-time percentiles) shows no loss.

Gameplay, same revision 50084eb, ray tracing off, one run each (2026-11-30
17:15 and 18:03): 43.45 against 43.28 application fps over the last ten
reporting windows, the lows weaker with 16 units in that one run. So 16 units
is the profile `balanced` (`scripts\dev-build.ps1 -Profile balanced -Out
dist\balanced`), and `release` (1 unit) stays the one packages ship and the
most optimised, until controlled runs say whether the lows differ.

### Runtime speed of the chosen profile

Two CPU benchmarks, three and two runs:
- **BCPack decoding** (`victory-formats` `bcpack_paths_bench`), AVX2 path:
  354-357 MB/s for `fast` against 362-365 for `release`, so `fast` is
  about 2-3 % slower. Scalar: 120-121 against 122-125. Reference: about the
  same.
- **Copy and compare over D3D12 heaps** (`victory-gpu`
  `memprobe::copy_and_diff_by_memory_kind`), the submit thread's kind of
  work. Cached heap: copy 24.8-25.2 against 25.0-26.6 GB/s, compare
  15.6-17.3 against 15.3-17.3 GB/s. Write-back L0 and readback heaps: the
  same within noise.

Not measured: frame times in the game with a `fast` build. Compare a dev
build's "preparing" milliseconds with a package's in the same scene before
using a dev build for performance work.

### CPU and memory while compiling

| build | mean system CPU | compiler peak |
|---|---|---|
| `release` | 9-15 % (one codegen unit and the LTO link are serial) | 1.8-2.4 GB |
| `fast`, clean | 30-39 % | 2.2-2.3 GB |
| `fast`, incremental | 6-29 % | 0.3-1.6 GB |

There is no memory pressure on 32 GB, and nothing to gain from changing
`-j`. The clean build's critical path (`--timings`) is `victory-shader`
(12.7 s) → `victory-gpu` (24.2 s) → `victory-hle` (5.5 s) → `victory`
(3.3 s). Dependencies build in parallel in the first 12 s.

## Decisions

- **Build metadata out of `victory-gpu`.** `VICTORYX_VERSION` and
  `VICTORYX_COMMIT` were read by `victory-gpu` (`runinfo.rs`,
  `option_env!`), and its `build.rs` re-ran on them, so every new commit
  recompiled the GPU crate and everything above it. Now only
  `apps/victory` reads them and passes them to `runinfo::set_build` at
  start. The overlay and the log line show the same text. The translator
  fingerprint (`VICTORY_TRANSLATOR`, the shader cache's key) is unchanged.
- **LLD (`rust-lld.exe` from the toolchain): not adopted.**
  - It works: the `D3D12SDKVersion` (620) and `D3D12SDKPath` exports are
    there, `d3d12.dll` stays delay-loaded, a PDB is written, and the binary
    runs.
  - But a link-dominated rebuild took 1.28-1.31 s against 1.41-1.43 s with
    `link.exe`: 0.12 s saved, which does not pay for a second linker
    configuration.
- **One target folder for all worktrees: not adopted.**
  - Incremental state is keyed by source paths, which differ between
    worktrees, so only registry dependencies would be shared. They take
    about the first 12 s of a 37-40 s clean `fast` build.
  - Cargo locks a target folder, so two sessions building at once would
    wait for each other.
  - Each worktree keeps its own `runtime\target`. A new worktree's first
    `fast` build takes about 40 s.
- **sccache: not evaluated.** It is not installed, and installing it is a
  download, which needs the owner's OK. It would only cache
  non-incremental compilations (dependencies, release builds); with the
  numbers above, the gain would be at most the first ~12 s of a clean
  `fast` build, plus the dependency part of release builds.
- **Splitting `victory-gpu`: not done.** An edit there rebuilds in about
  8 s; splitting the crate could only take a few seconds off that, which
  does not justify the refactor.
- **Package and dev builds identify themselves.** `victory build-info`
  prints the version, commit label, cargo profile (from `OUT_DIR`),
  features and compiler the exe was built with.
  - `package.ps1`:
    - refuses an exe whose `build-info` does not say this version, this
      commit, `profile=release` and `features=none` (so `-NoBuild` cannot
      ship a binary of another revision);
    - writes `MANIFEST.txt` (source revision, version, profile, features,
      compiler, SDK versions, and the SHA-256 of every file);
    - finds the artifacts through `cargo metadata` (`CARGO_TARGET_DIR`
      honoured).
  - `dev-build.ps1`:
    - fails when a binary is missing or the runtime's `build-info` is not
      this build's label, profile and features;
    - fails with a clear reason when it cannot replace a file in use (the
      launcher or game open from that folder);
    - never reports a success it did not copy.
- **Release packaging is unchanged:** same profile, same checks, the source
  archive and the ZIP. It now gets `Get-PeExportU32` from
  `scripts\pe-exports.ps1`, shared with `dev-build.ps1`.
