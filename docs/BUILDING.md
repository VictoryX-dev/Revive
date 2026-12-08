<div align="center">

# Building VictoryX

![Rust](https://img.shields.io/badge/Rust-1.98.1%20(Edition%202024)-6552FE?style=for-the-badge&logo=rust&logoColor=white)
![Platform](https://img.shields.io/badge/Platform-Windows%20x64-6552FE?style=for-the-badge)

</div>

This guide covers building the runtime (`runtime/`, `victory.exe`) and the launcher (`launcher/`, `victoryx.exe`) from source on Windows, the compiled replacement shaders, and packaging.

---

## Prerequisites

- **OS:** Windows 10 or 11, x64.
- **Rust:** the toolchain pinned in `runtime/rust-toolchain.toml` (1.98.1, `rustfmt`, `clippy`, target `x86_64-pc-windows-msvc`); `rustup` installs it on the first `cargo` call in `runtime/`. The manifests declare edition 2024 and `rust-version = "1.88"`. CI and packages use the pinned toolchain for both workspaces (`scripts/ci-toolchain.ps1`).
- **Visual Studio Build Tools** with the C++ desktop workload: the linker, the Windows SDK, and the C++ compiler `vx-gpu/build.rs` uses for D3D12 Memory Allocator.
- **dxc:** `apps/victory/build.rs` compiles the replacement shaders and fails the build if one fails. It uses the dxc named by `DXC`, else the newest in the Windows Kits, else `dxc` on `PATH`.
- **Git** and **PowerShell** (Windows PowerShell 5.1 is enough for `package.ps1` and `ci.ps1`).

---

## Cargo profiles

| Workspace | Profile | Settings | Use |
| :--- | :--- | :--- | :--- |
| `runtime/` | `release` | `lto = "thin"`, `debug = "line-tables-only"` | Packages and benchmarks |
| `runtime/` | `diag` | inherits `release`, own folder | With `--features diagnostics` (debug logs, debugging switches) |
| `runtime/` | `tracy` | inherits `release`, own folder | With `--features tracy` (a Tracy profiler client, `vx-tracy`) |
| `launcher/` | `release` | `opt-level = 3`, `lto = "thin"`, `codegen-units = 4`, `strip = true` | The launcher |

The launcher is its own workspace (`[workspace]` in `launcher/Cargo.toml`), so its GUI dependencies (`eframe`/`egui` 0.37) stay out of the runtime's. It compiles `runtime/crates/vx-game/src/settings.rs` into itself, so build it from a full checkout.

---

## Build commands

```powershell
cd runtime
cargo build --release --locked -p victory                              # target\release\victory.exe
cargo build --profile diag --locked -p victory --features diagnostics  # target\diag\victory.exe
cargo build --profile tracy --locked -p victory --features tracy       # target\tracy\victory.exe

cd ..\launcher
cargo build --release --locked                                         # target\release\victoryx.exe
```

Check what you built: `victory.exe build-info` prints `version`, `commit`, `profile`, `features` and `rustc`; `victory.exe --version` prints `victoryx-runtime …`, which the launcher checks before it starts a run.

For trying a change in the game: `scripts\dev-build.ps1` builds with the `fast` profile (no cross-crate LTO, incremental) into `dist\dev`, with the launcher and the build's compiled replacement shaders (`-ShaderReplaceDir` takes a release package's instead). Not for benchmarks or sharing.

---

## The replacement shaders

The runtime does not start without its compiled replacement shaders (`runtime/shaders/replace/*.hlsl`, 87 programs; the contract is in that folder's `README.md`).

- **In a build tree:** `cargo build` compiles each source to `runtime\target\shader-replace\<hash>.<stage>.dxil` (validated, reflection stripped), and those that include `view_heap_layout.hlsli` a second time into `heap-2097152\` for the wide descriptor heap; it copies the `.views` and `.interface` files beside them. The runtime looks for `shader-replace\` beside `victory.exe`, one folder above it and two folders above it, so `target\release\victory.exe` (and `target\x86_64-pc-windows-msvc\release\victory.exe`) finds the build's `target\shader-replace`.
- **In a package:** `shader-replace\` beside `victory.exe`. `VICTORYX_SHADER_REPLACE=<folder>` names another.
- **For packages, use the release's folder.** The shipped containers were compiled with dxc 1.8.2502; `package.ps1` notes that a build with another dxc gave containers the card hung on, and dxc 1.9 output has not been validated. Every release package carries a ready `shader-replace\` folder (87 programs in both heap layouts) that can be passed to `-ShaderReplaceDir`.

---

## A package (`scripts/package.ps1`)

`package.ps1` is the one packaging procedure. It requires a clean Git tree under `launcher/`, `runtime/`, `packaging/` and `scripts/`, runs `cargo build --release -p victory` (`--features diagnostics` with `-Diagnostic`) in `runtime/` and `cargo build --release` in `launcher/`, checks `victory build-info` against the version, commit, profile and features asked for, and writes `<OutDir>\<Name>\`, `<Name>.zip` and `<Name>-Setup.exe` (default `dist\`). The Setup is the launcher crate's `victoryx-setup.exe` with the ZIP appended (`launcher/src/setup/`): it installs the package for the user into `%LOCALAPPDATA%\Programs\VictoryX`, with desktop and Start menu shortcuts and an uninstaller in Windows' Apps list.

```powershell
.\scripts\package.ps1 -Version 1.0                                    # a check package (no shaders, no third-party parts)
.\scripts\package.ps1 -Version 1.0 -ShaderReplaceDir "<shader-replace folder>" `
    -WithFidelityFx -FidelityFxDir "<FidelityFX SDK DLLs>" `
    -WithAgilitySdk -AgilitySdkDir "<unpacked Microsoft.Direct3D.D3D12>" `
    -WithMsvcRuntime
```

| Parameter | What it adds |
| :--- | :--- |
| `-ShaderReplaceDir` (or `VICTORYX_SHADER_REPLACE`) | `shader-replace\`; the script checks one `.dxil` per source in both heap layouts |
| `-WithFidelityFx -FidelityFxDir` | `fidelityfx\`: AMD's four signed DX12 DLLs and AMD's licence |
| `-WithAgilitySdk -AgilitySdkDir` | `D3D12\D3D12Core.dll` and Microsoft's licence; its SDK version must match `apps/victory/src/agility.rs` |
| `-WithMsvcRuntime [-MsvcRuntimeDir]` | `msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll` from Visual Studio's redistributable folder |

- **A package with any third-party part refuses to build without the shaders.** Without shaders and third-party parts it builds a check package only (CI's dry run); its `THIRD-PARTY-BINARIES.txt` says the runtime needs the shaders.
- The DLLs' Authenticode signatures are checked (AMD, Microsoft).
- **Paths are remapped:** `--remap-path-prefix` for the user's home, the checkout, cargo's and rustup's homes and the target folder, and `/PDBALTPATH:%_PDB%`, so the executables embed no builder paths.
- A package holds `victory.exe`, `victoryx.exe`, the parts above, `READ-ME-FIRST.txt`, `LICENSE.txt`, `NOTICE`, `CREDITS.md`, `THIRD_PARTY_NOTICES.md`, the exact source as `source-<commit>.zip` (the GPL requires it), `THIRD-PARTY-BINARIES.txt` and `MANIFEST.txt` (SHA-256 of every file).

---

## Release packages (`scripts/build-release.ps1`)

`build-release.ps1` wraps `package.ps1` for CI and releases: `-Configuration Release|Diagnostic|Both`, version `dev-YYYY.MM.DD-<run>-<short commit>` by default, outputs `VictoryX-AMD-<version>.zip` (and `-diagnostic-`), a `.sha256` each, `SHA256SUMS.txt` and `build-summary.txt`. It passes `-ShaderReplaceDir` through and validates every ZIP: only what `packaging/allowlist.txt` allows, `MANIFEST.txt` checksums, and the restricted-content scan of the repository and of the unpacked content. `-Validate <zip>` re-checks existing ZIPs.

`scripts/fetch-third-party.ps1` downloads the FidelityFX DLLs (AMD's GPUOpen releases, repository variable `FIDELITYFX_SDK_URL`) and the Agility SDK (nuget.org), each checked against the SHA-256 in `packaging/third-party.txt`. They never enter the repository.

### Releases on GitHub

`.github/workflows/release.yml` builds packages with FidelityFX and the Agility SDK but has no source for the compiled replacement shaders, so `package.ps1` stops it: **the release workflow cannot publish packages at present.** Test builds are published by hand on the Releases page. Stable releases stay under manual maintainer approval ([GOVERNANCE.md](GOVERNANCE.md)).

---

## First start

A new build, a new cache folder or a graphics driver update makes the runtime compile every pipeline once at the menu, with input held (about 6.5 minutes on the reference system, 16 threads; longer with fewer cores). The launcher's *First start* page explains it and offers *Rebuild pipelines*. Caches live under `%LOCALAPPDATA%\VictoryX\game\cache` when started through the launcher.
