<div align="center">

# Building VictoryX

![Rust](https://img.shields.io/badge/Rust-1.88%2B%20(Edition%202024)-6552FE?style=for-the-badge&logo=rust&logoColor=white)
![Platform](https://img.shields.io/badge/Platform-Windows%20x64-6552FE?style=for-the-badge)

</div>

This guide documents how to build the VictoryX runtime (`runtime/`) and launcher (`launcher/`) from source on Windows using the manifests, Cargo profiles and scripts tracked in this repository.

---

## Prerequisites

- **OS:** Windows 10 or Windows 11 (64-bit x86-64).
- **Rust toolchain:** the toolchain pinned in `runtime/rust-toolchain.toml` (Rust 1.98.1, with its components and the MSVC target `x86_64-pc-windows-msvc`); `rustup` installs it on the first `cargo` call in `runtime/`. The manifests declare `rust-version = "1.88"` and the 2024 edition; CI and release packages use the pinned toolchain for both workspaces (`scripts/ci-toolchain.ps1`).
- **Linker & Windows SDK:** Visual Studio Build Tools with the C++ desktop workload (`link.exe` and Windows SDK).
- **Git** and **PowerShell** (Windows PowerShell 5.1 works for `dev-build.ps1` and `package.ps1`; PowerShell 7 / `pwsh` is required for `scripts/run-regression.ps1`).

### Optional local runtime DLLs (never tracked in Git)

The repository does **not** include Microsoft or AMD binary DLLs. Release packages carry them with their notices (below). To run or package the full runtime locally, provide them via environment variables or script parameters:

| Dependency | Environment variable / Flag | Purpose |
| :--- | :--- | :--- |
| **Microsoft D3D12 Agility SDK** (unpacked `Microsoft.Direct3D.D3D12` NuGet package) | `VICTORYX_AGILITY_SDK` or `-AgilitySdkDir` | Places `D3D12Core.dll` under `D3D12\`. Required on Windows 10 (whose in-box D3D12 refuses translated pipelines) and checked against `SDK_VERSION` declared in `runtime/apps/victory/src/agility.rs`. |
| **AMD FidelityFX SDK** (signed DX12 DLLs + `LICENSE-AMD-FidelityFX.md`) | `VICTORYX_FIDELITYFX_DIR` or `-FidelityFxDir` | Places `amd_fidelityfx_{loader,upscaler,framegeneration,denoiser}_dx12.dll` under `fidelityfx\` for FSR upscaling, Frame Generation and experimental Ray Regeneration. |

---

## Cargo profiles (`runtime/Cargo.toml` & `launcher/Cargo.toml`)

### Runtime workspace (`runtime/Cargo.toml`)

| Profile | Key settings | Intended use |
| :--- | :--- | :--- |
| `dev` | Unoptimized workspace crates, dependencies at `opt-level = 2` | Fast `cargo check` and unit tests |
| `fast` | `opt-level = 3`, `lto = false` (thin-local LTO per crate), `codegen-units = 64`, `incremental = true`, `debug = "line-tables-only"` | Day-to-day runtime iteration via `scripts/dev-build.ps1` |
| `diag` | Inherits `fast` (separate target directory) | Development builds with `--features diagnostics` |
| `balanced` | Inherits `release`, `codegen-units = 16` | Faster near-release builds for internal comparison |
| `release` | `opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `debug = "line-tables-only"` | Shareable packages and definitive benchmarks |

> **Why `fast` uses `lto = false` instead of `lto = "off"`:** In Cargo, `lto = false` retains thin-local LTO within each crate, keeping hot SIMD code (such as BCPack AVX2 decoding) within ~2–3% of `release`, whereas `lto = "off"` disables intra-crate LTO completely and drops BCPack throughput by ~3×.

### Launcher workspace (`launcher/Cargo.toml`)

The launcher is intentionally its own Cargo workspace (`[workspace]` in `launcher/Cargo.toml`) so GUI dependencies (`eframe`/`egui` 0.37) stay separate from the runtime:

- `release` profile: `opt-level = 3`, `lto = "thin"`, `codegen-units = 4`, `strip = true`.

---

## Common build commands

### 1. Compile the runtime directly with Cargo

```powershell
cd runtime

# Fast incremental runtime build
cargo build --locked --profile fast -p victory

# Diagnostics build (enables VICTORY_AB, replay, capture, extra instrumentation)
cargo build --locked --profile diag -p victory --features diagnostics

# Full release build
cargo build --locked --release -p victory
```

### 2. Compile the desktop launcher

```powershell
cd launcher
cargo build --release --locked
```

Output: `launcher\target\release\victoryx.exe`.

### 3. Local development folder (`scripts/dev-build.ps1`)

Builds `victory.exe` (`fast` or `diag`) and `victoryx.exe`, validates `victory build-info` and `D3D12SDKVersion`, and copies only changed binaries into a reusable folder (`dist\dev` or `dist\dev-diag`):

```powershell
# Standard development build -> dist\dev
.\scripts\dev-build.ps1 -FidelityFxDir "<path-to-ffx>" -AgilitySdkDir "<path-to-agility>"

# Diagnostics build (--features diagnostics) -> dist\dev-diag
.\scripts\dev-build.ps1 -Diag
```

If a build fails, `dev-build.ps1` renames any prior `victory.exe` to `victory.exe.stale` and writes `FAILED` into `BUILD.txt` so stale binaries cannot be launched by mistake.

### 4. Verify what binary you built

```powershell
.\dist\dev\victory.exe build-info
```

Prints `version`, `commit`, `profile`, `features` and `rustc` baked into `apps/victory`.

### 5. A shareable package (`scripts/package.ps1`)

`scripts/package.ps1` is the one packaging procedure. It requires a clean Git working tree under `launcher/`, `runtime/`, `packaging/` and `scripts/`, builds the `release` profile (with `-Diagnostic`, `--features diagnostics`), checks what `victory build-info` reports, and writes `<OutDir>\<Name>\` and `<OutDir>\<Name>.zip` (default `dist\`):

```powershell
.\scripts\package.ps1 -Version 1.0                                   # no third-party binaries
.\scripts\package.ps1 -Version 1.0 -WithFidelityFx -FidelityFxDir "<path-to-ffx>" `
                      -WithAgilitySdk -AgilitySdkDir "<path-to-agility>"
.\scripts\package.ps1 -Version 1.0 -Diagnostic                       # --features diagnostics
```

A package holds:
- `victory.exe` and `victoryx.exe`;
- `READ-ME-FIRST.txt`;
- `LICENSE.txt` (GPL-3.0-or-later), `NOTICE`, `CREDITS.md` and `THIRD_PARTY_NOTICES.md`;
- the exact source as `source-<commit>.zip`, which the GPL requires to go with a shared build;
- `THIRD-PARTY-BINARIES.txt`, which says which third-party binaries are included;
- with the switches, `fidelityfx\` and `D3D12\` with their DLLs and licences;
- `MANIFEST.txt`, with the SHA-256 of every file.

**Paths are remapped, always:** the builds pass `--remap-path-prefix` for the user's home, the checkout, cargo's and rustup's homes and the target folder, and the linker writes only the PDB's file name. The executables embed no machine paths. The runtime's `target-cpu` from `runtime/.cargo/config.toml` is carried over, since the encoded flags replace it.

**Third-party binaries come in only with the switches.** The script checks the DLLs' Authenticode signatures (AMD, Microsoft) and that `D3D12Core.dll` matches the Agility SDK version `victory.exe` declares.

### 6. Release packages (`scripts/build-release.ps1`)

```powershell
.\scripts\build-release.ps1 -Configuration Both -OutDir out\release `
    -WithFidelityFx -FidelityFxDir "<AMD FidelityFX SDK folder>" `
    -WithAgilitySdk -AgilitySdkDir "<unpacked Microsoft.Direct3D.D3D12 package>"
```

- **Configurations:** `Release`, `Diagnostic` or `Both`, each built through `package.ps1`.
- **Version:** `dev-YYYY.MM.DD-<run>-<short commit>`. The date is the commit's (UTC); `-RunNumber` is CI's run number, 0 locally. `-Version` overrides it. The runtime embeds the version and commit, and `victory build-info` prints them.
- **Outputs:** `VictoryX-AMD-<version>.zip` and `VictoryX-AMD-diagnostic-<version>.zip`, a `.sha256` for each, `SHA256SUMS.txt` and `build-summary.txt`.
- **Validation:**
  - the repository passes the restricted-content check ([DEVELOPMENT.md](DEVELOPMENT.md) §3);
  - each ZIP holds only what `packaging/allowlist.txt` allows, every file is listed in its `MANIFEST.txt`, and the checksums match;
  - the third-party binaries are there exactly when their switches were given, with their licences;
  - the unpacked content, the executables' strings included, passes the restricted-content check.

  Any failure stops the build with exit code 1. `-RequireNotices` (releases) also requires `NOTICE`, `CREDITS.md` and `THIRD_PARTY_NOTICES.md`; `-RequirePrivateRules` requires the private rules.
- **Re-checking a ZIP:** `.\scripts\build-release.ps1 -Validate <zip>`.

### 7. Third-party runtime binaries in releases

The release packages carry AMD's FidelityFX DLLs (FSR upscaling and frame generation) and Microsoft's D3D12 Agility SDK runtime (`D3D12Core.dll`; Windows 10 needs it), with their licences beside them and in [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md). They never enter the repository.

- **Releases:** `scripts/fetch-third-party.ps1` downloads them from their publishers: AMD's GPUOpen GitHub releases (repository variable `FIDELITYFX_SDK_URL`) and nuget.org (`Microsoft.Direct3D.D3D12`). Every file must match the SHA-256 pinned in `packaging/third-party.txt`.
- **Locally:** pass your own SDK folders.
- **Without the switches:** the package is built without them, and `THIRD-PARTY-BINARIES.txt` says so. The runtime still starts: FSR modes report that the FidelityFX DLLs are missing, and without `D3D12\D3D12Core.dll` the in-box D3D12 runtime is used, which a current Windows 11 may provide and Windows 10 does not.

### 8. Releases on GitHub

`.github/workflows/release.yml`:

- **Development pre-releases** are automatic. After `CI` passes for a push to `main`, the workflow builds both packages from that exact commit. It publishes a pre-release tagged `dev-YYYY.MM.DD-<run>-<short sha>`, with the merged pull requests since the previous pre-release. A re-run reuses its tag only if it points at the same commit, and otherwise fails. It never runs for pull requests or forks.
- **Stable releases** are manual: `workflow_dispatch` with a version `vX.Y.Z` (built from `main`), or a pushed tag `vX.Y.Z`. The commit must be on `main` with CI passed. Publishing waits for a maintainer's approval in the `stable-release` environment.
- **Release notes** come from `.github/release-notes-template.md`: build revision, changes, known issues ([KNOWN_ISSUES.md](KNOWN_ISSUES.md)), supported hardware, hardware validation (`docs/hardware-validation/<version>.md`) and checksums.

The repository settings these workflows rely on (branch protection, the environment, secrets and variables) are in [GOVERNANCE.md](GOVERNANCE.md).

---

## Offline shader and pipeline pre-build

Before launching a title, the runtime and launcher pre-translate shaders and pre-compile known D3D12 pipelines into `VICTORY_CACHE_DIR` (default `%LOCALAPPDATA%\VictoryX\cache`):

```powershell
victory.exe shaders <title-dir>
victory.exe warm --all
victory.exe verify-store
```

The shader translator fingerprint does not depend on the Cargo profile, so `fast`, `diag` and `release` builds share the pre-built shader store.
