<div align="center">

# R E V I V E

### Development and testing

![Rust](https://img.shields.io/badge/Rust-1.98.1-FF1A27?style=for-the-badge&logo=rust&logoColor=white)
![Tests](https://img.shields.io/badge/Fixtures-Synthetic%20Only-22A06B?style=for-the-badge)
![Windows](https://img.shields.io/badge/Platform-Windows%20x64-FF1A27?style=for-the-badge)

</div>

This guide covers the contributor workflow: running CI checks locally, how CI stays fast, testing, restricted-content scanning, and runtime switches. Building, replacement shaders, `.msi` packaging, and releases are in [BUILDING.md](BUILDING.md).

The repository contains three Cargo workspaces (`runtime/`, `launcher-web/` — the shipped Tauri 2 + WebView2 `revive.exe`, and `launcher/` — the shared launcher core + fallback `eframe`/`egui` front end) plus the WiX MSI project (`packaging/msi/`). The Rust toolchain is pinned in `runtime/rust-toolchain.toml`; `scripts/ci-toolchain.ps1` installs only the components each CI job needs.

---

## 1. Running CI checks locally

`.github/workflows/ci.yml` runs on `windows-latest` for pull requests and pushes to `main` and `development`. Every check invokes the exact same scripts you can run locally:

```powershell
.\scripts\ci.ps1 -Step fmt                # cargo fmt --check
.\scripts\ci.ps1 -Step clippy             # cargo clippy, failing on warnings in gated packages
.\scripts\ci.ps1 -Step test               # cargo test --workspace (CPU and WARP tests)
.\scripts\ci.ps1 -Step test-diagnostics   # cargo test --workspace --all-features (one thread)
.\scripts\ci.ps1 -Step launcher           # both launchers' builds and tests (launcher/, launcher-web/)
.\scripts\check-restricted.ps1            # restricted-content scan (section 3)
```

Or directly: `cargo test --workspace --locked` in `runtime/`, and `cargo test --locked` in `launcher/` and `launcher-web/`.

### Required CI jobs & speed optimizations

Required status checks (matching [GOVERNANCE.md](GOVERNANCE.md)): `Format`, `Clippy`, `Tests`, `Tests (diagnostics)`, `Launcher`, `Restricted content`, `Package (dry run)`, and `CI result`. Logs go to `logs\<step>.log` and are uploaded on failure.

To keep hosted Windows CI fast without sacrificing coverage:
- **Path-aware PR checks (`changes` job):** On pull requests, unrelated workspaces skip redundant builds while still reporting all required status checks as `success` (for example, docs-only PRs skip compiling Rust; launcher-only PRs skip runtime Clippy/Tests). Pushes to `main`/`development` and CI-script edits always run every job in full.
- **Multi-layer caching:** `actions/cache@v4` caches the pinned Rustup toolchain (excluding the pre-installed `stable` toolchain), compiled replacement shaders (`runtime/target/shader-replace`, keyed on `runtime/shaders/**` with refreshed timestamps so `build.rs` skips DXC when shaders are unchanged), and NuGet packages for WiX (`packaging/msi/`). `Swatinem/rust-cache@v2` caches compiled Cargo artifacts on pushes, same-repo PRs, and failed runs (`cache-on-failure: true`).
- **Fast CI linking & dry-run packaging:** CI sets `CARGO_PROFILE_DEV_DEBUG=line-tables-only` and `CARGO_PROFILE_TEST_DEBUG=line-tables-only` (keeping file:line panic backtraces with much smaller PDBs), and `Package (dry run)` builds with `opt-level=1`, `lto=false`, `codegen-units=16` to validate layout, path remapping, PE exports, `.msi` build, allowlist, and restricted scans in minutes instead of waiting on single-threaded release LTO. Real releases in `release.yml` keep full `opt-level=3` + parallel ThinLTO (`codegen-units=8`) and cache pinned third-party binaries and DXC.
- **Hosted runner Defender exclusions:** `scripts/ci-toolchain.ps1` disables real-time Windows Defender scanning on ephemeral GitHub Actions runners (`GITHUB_ACTIONS=true`) for build/cache paths.

### What is gated, and the quarantine

`.github/ci-exceptions.psd1` is the single source of truth for exceptions, printed in every job log and summary:

- **Formatting (`FmtGated`):** `cargo fmt --check` fails CI for **vx-pe** and **vx-pipeline**. Other crates and both launcher workspaces report differing file counts without failing. Format a crate in its own commit, then add it to `FmtGated`.
- **Clippy (`ClippyGated`):** Runs over `runtime/` with default and `--all-features`, failing on warnings in **vx-pe** and **vx-pipeline**. Other crates are reported, not gated.
- **Quarantined tests (`Quarantine`):** Skipped by exact name only, never via `continue-on-error`. Currently empty.

### Tests that need a GPU

Tests needing a hardware D3D12 adapter, DXC on `PATH`, or a local pipeline cache are `#[ignore]`d with an explicit reason and never run on hosted CI. Run one locally on hardware:

```powershell
cd runtime
cargo test --locked -p vx-gpu --lib -- --exact --ignored --test-threads=1 <test name>
```

Tests that render on Direct3D 12's software adapter (WARP) run in normal `cargo test`.

---

## 2. Before opening a pull request

1. `scripts\ci.ps1 -Step fmt` and `-Step clippy` pass (and touched files are `cargo fmt` clean).
2. `scripts\ci.ps1 -Step test` and `-Step test-diagnostics` pass (or `cargo test` for touched crates).
3. `scripts\ci.ps1 -Step launcher` passes if you touched `launcher/`, `launcher-web/` or `runtime/crates/vx-game/src/settings.rs`.
4. `scripts\check-restricted.ps1` passes with zero failing hits.

---

## 3. Restricted content

`scripts/check-restricted.ps1` scans tracked/untracked files, unpacked packages (`-Path`), and commit messages/identities (`-CommitRange`). It fails on committed binaries/archives/dumps, keys/certificates, secrets/tokens, user-profile paths, unexempted binaries, and restricted names. Hits print path, line, and rule family — never matched text.

- `scripts/restricted/patterns.txt`: public rules.
- `scripts/restricted/allow.txt`: path-scoped exemptions with documented reasons (such as `bcpack-tables.bin` and title-specific compatibility code, [PERMISSIONS.md](PERMISSIONS.md)).
- **Telegram links:** every Telegram URL fails except the single official channel in `scripts/restricted/telegram-official.txt`.
- **Private rules:** supplied via `RESTRICTED_PATTERNS` / `RESTRICTED_TOKEN_SHA256` secrets on pushes and release builds (never exposed to fork PRs); `-RequirePrivate` fails if missing.

At runtime, `vx-core/src/policy.rs` refuses to write game-derived data inside the source tree.

---

## 4. Runtime switches

1. Runtime variables are named `REVIVE_*` and documented in [runtime/docs/environment-variables.md](../runtime/docs/environment-variables.md). [RUNTIME_SWITCHES.md](RUNTIME_SWITCHES.md) summarizes launcher-managed and commonly used switches.
2. New experimental behaviour defaults to **off**.
3. Any variable set by the launcher gets a row in `SWITCHES` (`launcher/src/profile.rs`); a launcher unit test fails if the variable name does not appear in `runtime/`.
4. Keep names title-neutral.

---

## 5. Good first areas

- **Formatting & clippy:** clean up a crate in its own commit and add it to `FmtGated` / `ClippyGated`.
- **`unsafe` documentation:** add `// SAFETY:` comments so `undocumented_unsafe_blocks` can be re-enabled in `runtime/Cargo.toml`.
- **Clippy allowances:** tighten workspace-wide allowances in `runtime/Cargo.toml`.
- **GPU hardware fixtures:** add hardware rendering regression fixtures for the current runtime core.
- **Hardware reports:** benchmark and compatibility reports from NVIDIA GPUs and Intel CPUs ([BENCHMARKING.md](BENCHMARKING.md)).
