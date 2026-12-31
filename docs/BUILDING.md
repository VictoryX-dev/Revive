<div align="center">

# Building ReVIve

![Rust](https://img.shields.io/badge/Rust-1.98.1%20(Edition%202024)-FF1A27?style=for-the-badge&logo=rust&logoColor=white)
![Platform](https://img.shields.io/badge/Platform-Windows%20x64-FF1A27?style=for-the-badge)

</div>

This guide covers building the runtime (`runtime/`, `revive-runtime.exe`), the desktop launcher (`launcher-web/`, `revive.exe`; the egui launcher in `launcher/` is kept as a fallback and not shipped), the compiled replacement shaders, and release packages (`.msi` installer and `.zip` archives) on Windows.

---

## Prerequisites

- **OS:** Windows 10 or 11, x64.
- **Rust:** Toolchain pinned in `runtime/rust-toolchain.toml` (`1.98.1`, `rustfmt`, `clippy`, target `x86_64-pc-windows-msvc`). `rustup` installs it automatically on the first `cargo` call in `runtime/`. Manifests declare edition 2024 and `rust-version = "1.89"`. CI and release workflows install it via `scripts/ci-toolchain.ps1`.
- **Visual Studio 2022 Build Tools** (Desktop development with C++): MSVC linker, Windows SDK, and C/C++ compilers used by `vx-gpu/build.rs` (D3D12 Memory Allocator), `libdeflate-sys`, and `mimalloc`.
- **DXC:** `runtime/apps/victory/build.rs` compiles the replacement shaders using `DXC` if set, else the newest Windows Kits `dxc.exe`, else `dxc` on `PATH`. Shipped release packages pin Microsoft DirectXShaderCompiler **1.8.2502**.
- **.NET SDK (8/9/10):** Required to build the standard Windows Installer (`.msi`) via `packaging/msi/ReVIve.wixproj` (`WixToolset.Sdk` 5.0.2, restored automatically from NuGet). Not needed if building only binaries or passing `-NoMsi` to `package.ps1`.
- **Git** and **PowerShell** (Windows PowerShell 5.1 or PowerShell 7+).

---

## Cargo profiles

| Workspace | Profile | Settings | Use |
| :--- | :--- | :--- | :--- |
| `runtime/` | `release` | `lto = "fat"`, `codegen-units = 1`, `debug = "line-tables-only"` | Release packages and benchmarks (the release workflow sets `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=8`) |
| `runtime/` | `fast` | `lto = false`, `codegen-units = 64`, `incremental = true` | Fast local iteration (`scripts\dev-build.ps1`) — never for benchmarks or shipping |
| `runtime/` | `diag` | inherits `release`, separate target dir | With `--features diagnostics` (debug logs and debugging switches) |
| `runtime/` | `tracy` | inherits `release`, separate target dir | With `--features tracy` (Tracy profiler client, `vx-tracy`) |
| `launcher-web/` | `release` | `opt-level = 3`, `lto = "thin"`, `codegen-units = 4`, `strip = true`, `+crt-static` | The shipped desktop launcher (`revive.exe`: Tauri 2 + WebView2) |
| `launcher/` | `release` | `opt-level = 3`, `lto = "thin"`, `codegen-units = 4`, `strip = true`, `+crt-static` | The egui launcher (`revive.exe` too): a fallback, built and tested by CI, not shipped |

`launcher/` and `launcher-web/` are their own Cargo workspaces (`[workspace]` in their `Cargo.toml`) so GUI dependencies stay out of `runtime/`. `launcher-web/` compiles `launcher/`'s logic modules through `#[path]` (one logic for both), and both compile `runtime/crates/vx-game/src/settings.rs`: build from a complete checkout. Packages ship `launcher-web/`'s `revive.exe`; it needs Microsoft's Edge WebView2 Runtime (part of Windows 11; on a Windows 10 PC without it, `revive.exe` says so and offers Microsoft's download page).

---

## Build commands

```powershell
cd runtime
cargo build --release --locked -p victory                              # target\release\revive-runtime.exe
cargo build --profile diag --locked -p victory --features diagnostics  # target\diag\revive-runtime.exe
cargo build --profile tracy --locked -p victory --features tracy       # target\tracy\revive-runtime.exe

cd ..\launcher-web
cargo build --release --locked                                         # target\release\revive.exe (shipped)

cd ..\launcher
cargo build --release --locked                                         # target\release\revive.exe (egui fallback)
```

Verify your build:
- `revive-runtime.exe build-info` prints `version`, `commit`, `profile`, `features`, and `rustc`.
- `revive-runtime.exe --version` prints `revive-runtime …` (checked by the launcher before starting).

For fast local gameplay testing: `scripts\dev-build.ps1` builds with `--profile fast` into `dist\dev` alongside the launcher and replacement shaders (`-ShaderReplaceDir` can reuse a release package's shader folder).

---

## Replacement shaders

The runtime requires its compiled replacement shaders (`runtime/shaders/replace/*.hlsl`; see that folder's `README.md` for the binding contract):

- **In a build tree:** `cargo build` invokes `apps/victory/build.rs`, compiling each shader into `runtime\target\shader-replace\<hash>.<stage>.dxil` (validated, reflection and debug info stripped), plus `heap-2097152\` variants for shaders including `view_heap_layout.hlsli` and `nvidia-od\` variants where required, and copies `.views`, `.interface`, and promoted SM 6.6 binding sidecars (`.cbvs`, `.srvs`, `.tsrvs`, `.tuavs`) beside them. `revive-runtime.exe` automatically checks `shader-replace\` beside itself and up to two parent folders (finding `target\shader-replace`).
- **In a package:** `shader-replace\` sits beside `revive-runtime.exe` (or override with `REVIVE_SHADER_REPLACE=<folder>`).
- **Build kind (`rt-counts.txt`):** a few replacements count their ray-tracing position reads only in the diagnostics build (`REVIVE_RT_COUNTS`), so `build.rs` writes `diagnostics` or `release` into `shader-replace\rt-counts.txt`. `package.ps1` warns when it does not match the package; a diagnostics runtime given a `release` folder says in its report that those reads are not counted. `build-release.ps1 -DiagnosticShaderReplaceDir` (or `REVIVE_SHADER_REPLACE_DIAGNOSTIC`) gives the Diagnostic package a folder of its own kind.
- **Pinned release DXC:** Official packages compile replacement shaders with pinned **DXC 1.8.2502** (fetched and SHA-256-verified by `scripts/fetch-third-party.ps1`), because other DXC versions previously emitted containers that caused GPU hangs.
- The build records the DXC path, compiler and validator version, component timestamps and build recipe in `runtime/target/shader-replace-dxc.txt`. A toolchain or recipe change rebuilds the shader variants. Keep this local stamp outside packaged files. Build one profile at a time because diagnostics and release builds share the replacement folder.

---

## Packaging (`scripts/package.ps1`)

`scripts/package.ps1` is the single packaging procedure. It requires a clean Git tree under `launcher/`, `launcher-web/`, `runtime/`, `packaging/`, and `scripts/`, builds `revive-runtime.exe` and `revive.exe` (from `launcher-web/`) with remapped source/toolchain paths (`--remap-path-prefix` + `/PDBALTPATH:%_PDB%`), verifies `victory build-info`, stages `<OutDir>\<Name>\`, writes `<Name>.zip`, and builds the standard Windows Installer `<Name>.msi` via `dotnet build packaging\msi\ReVIve.wixproj` (skip with `-NoMsi`).

```powershell
# Check package (no shaders or third-party binaries)
.\scripts\package.ps1 -Version 1.0

# Full shippable package (ZIP + MSI)
.\scripts\package.ps1 -Version 1.0 `
    -ShaderReplaceDir "<shader-replace folder>" `
    -WithFidelityFx -FidelityFxDir "<FidelityFX SDK DLLs>" `
    -WithAgilitySdk -AgilitySdkDir "<unpacked Microsoft.Direct3D.D3D12>" `
    -WithSdl -SdlDir "<unpacked SDL3 win32-x64>" `
    -WithDxc -DxcDir "<pinned DXC 1.8.2502>" `
    -WithMsvcRuntime
```

| Parameter | What it adds |
| :--- | :--- |
| `-ShaderReplaceDir` (or `REVIVE_SHADER_REPLACE`) | `shader-replace\` (verified: one `.dxil` per source in both heap layouts, plus sidecars and `rt-counts.txt`) |
| `-WithFidelityFx -FidelityFxDir` | `fidelityfx\`: AMD's four signed DX12 DLLs (`loader`, `upscaler`, `framegeneration`, `denoiser`) and `LICENSE-AMD-FidelityFX.md` |
| `-WithAgilitySdk -AgilitySdkDir` | `D3D12\D3D12Core.dll` and Microsoft's licence; exported `D3D12SDKVersion` must match `apps/victory/src/agility.rs` |
| `-WithSdl -SdlDir` | `SDL3.dll` and `LICENSE-SDL3.txt` (zlib licence) |
| `-WithDxc -DxcDir` | `dxc.exe`, `dxcompiler.dll`, `dxil.dll`, and `LICENSE-DXC.txt` (SHA-256 and Microsoft Authenticode verified against `packaging/third-party.txt` for pinned DXC `1.8.2502`) |
| `-WithMsvcRuntime [-MsvcRuntimeDir]` | `msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll` from Visual Studio's redistributable folder |
| `-NoMsi` | Skip building `<Name>.msi` (used for Diagnostic packages) |
| `-SkipLauncherBuild` | Reuse an already-built `revive.exe` (used on the Diagnostic pass of `-Configuration Both`) |

Every package includes `revive-runtime.exe`, `revive.exe`, `READ-ME-FIRST.txt`, `LICENSE.txt`, `NOTICE`, `CREDITS.md`, `THIRD_PARTY_NOTICES.md`, `THIRD-PARTY-BINARIES.txt`, `source-<commit>.zip` (exact GPL source archive), and `MANIFEST.txt` (SHA-256 of every file). Authenticode signatures are verified on AMD and Microsoft DLLs; a package with any third-party binaries refuses to build without `-ShaderReplaceDir`.

---

## Release packages & GitHub Releases (`scripts/build-release.ps1`)

`scripts/build-release.ps1` wraps `package.ps1` for CI and releases (`-Configuration Release|Diagnostic|Both`):
- Produces `ReVIve-AMD-<version>.msi` (Release only), `ReVIve-AMD-<version>.zip`, `ReVIve-AMD-diagnostic-<version>.zip`, individual `.sha256` files, `SHA256SUMS.txt`, and `build-summary.txt`.
- Validates every ZIP against `packaging/allowlist.txt`, verifies every `MANIFEST.txt` checksum, and runs `scripts/check-restricted.ps1` on both the repository and the unpacked package contents.

`scripts/fetch-third-party.ps1` downloads and SHA-256-verifies (against `packaging/third-party.txt`):
- **AMD FidelityFX SDK 2.4.0** (`FIDELITYFX_SDK_URL`)
- **Microsoft D3D12 Agility SDK 1.620.2** (`AGILITY_SDK_VERSION`)
- **SDL3 3.4.22** (`SDL3_VERSION`)
- **Microsoft DirectXShaderCompiler 1.8.2502** (`DXC_URL`)

### Automated GitHub releases

`.github/workflows/release.yml` runs automatically on every successful `CI` run for a push to `main`:
1. Restores or fetches the pinned third-party binaries and DXC 1.8.2502.
2. Restores or compiles the replacement shaders with DXC 1.8.2502.
3. Builds and validates Release (`.msi` + `.zip`) and Diagnostic (`.zip`) packages.
4. Publishes a `dev-YYYY.MM.DD-<run>-<sha>` pre-release on GitHub Releases (which the launcher's Update button picks up automatically).

Stable releases (`vMAJOR.MINOR.PATCH`) are triggered manually via `workflow_dispatch` or a `v*.*.*` tag and require maintainer approval in the `stable-release` environment ([GOVERNANCE.md](GOVERNANCE.md)).

---

## First start & offline warm-up

A new build, empty cache folder, or graphics driver update compiles every listed pipeline once at the menu while input is held (~6.4 minutes on the 16-thread reference system; longer on fewer cores), or can be warmed ahead of starting the game via **Warm-up → Prepare now** (`revive-runtime.exe prepare-pipelines <game-exe>`). After playing once to record `created-shaders.bin`, **Warm-up → AOT DXC Shader Pack** (`revive-runtime.exe compile-shader-pack`) can also compile the costliest shaders ahead of time into `shader-pack.bin` (`VICPACK1`) using the bundled `dxc.exe` `1.8.2502`. Subsequent starts take seconds. Isolated caches live under `%LOCALAPPDATA%\ReVIve\cache` (`REVIVE_CACHE_DIR`), and user saves/settings live under `%LOCALAPPDATA%\ReVIve\data` (`REVIVE_DATA_DIR`).
