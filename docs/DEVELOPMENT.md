<div align="center">

# V I C T O R Y X

### Development and testing

![Rust](https://img.shields.io/badge/Rust-1.98.1-6552FE?style=for-the-badge&logo=rust&logoColor=white)
![Tests](https://img.shields.io/badge/Fixtures-Synthetic%20Only-22A06B?style=for-the-badge)
![Windows](https://img.shields.io/badge/Platform-Windows%20x64-6552FE?style=for-the-badge)

</div>

This guide covers the contributor workflow: the CI checks run locally, tests, restricted content and runtime switches. Building, the replacement shaders, packaging and releases are in [BUILDING.md](BUILDING.md).

The repository holds two Cargo workspaces: `runtime/` (`victory.exe`) and `launcher/` (`victoryx.exe`). The toolchain is pinned in `runtime/rust-toolchain.toml`; `scripts/ci-toolchain.ps1` installs it for CI and for the launcher, which has no toolchain file of its own.

---

## 1. The CI checks, locally

`.github/workflows/ci.yml` runs on `windows-latest` for every pull request and every push to `main` and `development`. Each job runs a script that runs the same way on a workstation:

```powershell
scripts\ci.ps1 -Step fmt                # cargo fmt --check
scripts\ci.ps1 -Step clippy             # cargo clippy, failing on warnings in gated packages
scripts\ci.ps1 -Step test               # cargo test --workspace (CPU and WARP tests)
scripts\ci.ps1 -Step test-diagnostics   # the same with --all-features, one test thread
scripts\ci.ps1 -Step launcher           # the launcher: build and tests
scripts\check-restricted.ps1            # restricted content (section 3)
```

Or directly: `cargo test --workspace --locked` in `runtime/`, and `cargo test --locked` in `launcher/`.

The CI jobs are `Format`, `Clippy`, `Tests`, `Tests (diagnostics)`, `Launcher`, `Restricted content`, `Package (dry run)` (`scripts/build-release.ps1 -Configuration Release`: a check package without shaders or third-party binaries, then validated) and `CI result`, which passes only when all of them pass. Logs go to `logs\<step>.log`; CI uploads them when a job fails. Pull requests run with a read-only token and no secrets.

### What is gated, and the quarantine

`.github/ci-exceptions.psd1` is the one file that says what CI does not hold against a change. Every run prints it in the log and the run summary.

- **Formatting** (`FmtGated`): `cargo fmt --check` fails the build for **vx-pe** and **vx-pipeline**. The other runtime packages and the launcher are checked and the number of differing files is reported, without failing. Format a package in a commit of its own, then add it to the list.
- **Clippy** (`ClippyGated`): clippy runs over the workspace with default and with all features, and fails on any warning in the files of **vx-pe** and **vx-pipeline**. The other packages and the launcher are reported, not gated; no lint is allowed wholesale to make them pass.
- **Quarantined tests** (`Quarantine`): skipped by exact name, never by `continue-on-error`. The list still names eight tests of the previous runtime core (for example `watch::mapping_tests::…`, `policy::tests::repository_passes_policy`); none of them exists in the r4 tree, so the list currently skips nothing. Prune it, and add an entry only with a reason.

### Tests that need a GPU

Tests that need a D3D12 device, a hardware adapter, dxc on `PATH` or a private pipeline cache are `#[ignore]`d with the reason in the attribute (for example "requires a D3D12 device with Shader Model 6.6"). CI never runs them. Run one by exact name on a suitable machine:

```powershell
cd runtime
cargo test --locked -p vx-gpu --lib -- --exact --ignored --test-threads=1 <test name>
```

Tests that draw on Direct3D 12's software adapter (WARP) run in the ordinary `cargo test`.

`scripts/run-regression.ps1` still targets the previous core (`victory-*` packages, `VICTORY_*` switches) and does not work with this tree yet.

---

## 2. Before a pull request

1. `scripts\ci.ps1 -Step fmt` and `-Step clippy` pass (and, ideally, the packages you touched are `cargo fmt` clean).
2. `scripts\ci.ps1 -Step test` and `-Step test-diagnostics` pass, or `cargo test` in `runtime/` for the crates you changed.
3. `scripts\ci.ps1 -Step launcher` (or `cargo test` in `launcher/`) if you touched the launcher or `vx-game/src/settings.rs`, which the launcher compiles in.
4. `scripts\check-restricted.ps1` passes.

---

## 3. Restricted content

`scripts/check-restricted.ps1` scans the tracked and untracked files (or a package folder, with `-Path`; commit messages and identities with `-CommitRange`). It fails on committed executables, archives, dumps and captures; key and certificate files; secrets and tokens; user-profile paths; binaries not on its allow list; and restricted names. It prints the path, line and rule family of each hit, never the matched text.

- `scripts/restricted/patterns.txt`: the public rules.
- `scripts/restricted/allow.txt`: exemptions by family and path, each with a reason (for example `bcpack-tables.bin`, and the files holding title-specific code, [PERMISSIONS.md](PERMISSIONS.md)).
- **Telegram links:** every `t.me` / Telegram link fails, except the official channel on the single line of `scripts/restricted/telegram-official.txt`.
- **Private rules:** names that must never appear are not written into the repository. They come from the `RESTRICTED_PATTERNS` and `RESTRICTED_TOKEN_SHA256` secrets, which only pushes receive (never pull requests); `-RequirePrivate` fails when they are missing. Locally: `-PrivatePatternsFile <file>`.

Pull requests run the public rules on the tree and on their commit messages. At runtime, `vx-core/src/policy.rs` refuses to write game-derived data (caches, converted assets, dumps) inside the source tree.

---

## 4. Runtime switches

1. Runtime variables are named `VICTORYX_*` and documented in [runtime/docs/environment-variables.md](../runtime/docs/environment-variables.md), the complete reference. [RUNTIME_SWITCHES.md](RUNTIME_SWITCHES.md) lists what the launcher sets.
2. New experimental behaviour defaults to **off**.
3. A variable the launcher sets gets a row in `SWITCHES` (`launcher/src/profile.rs`); a launcher test fails if its name is not quoted in the runtime's sources.
4. Keep names title-neutral.

---

## 5. Good first areas

- **Formatting and clippy:** each package made `cargo fmt` or clippy clean in a commit of its own can join `FmtGated` or `ClippyGated`.
- **The quarantine list:** remove the stale entries of section 1.
- **`unsafe` documentation:** `runtime/Cargo.toml` sets `undocumented_unsafe_blocks = "allow"`; adding `// SAFETY:` comments lets the lint come back.
- **Clippy allowances:** `runtime/Cargo.toml` allows `type_complexity`, `needless_range_loop`, `chunks_exact_to_as_chunks`, `sliced_string_as_bytes`, `collapsible_match`, `manual_clamp`, `implicit_saturating_sub` and `min_max` workspace-wide.
- **Scripts:** `scripts/dev-build.ps1` and `scripts/run-regression.ps1` still target the previous core.
- **Hardware reports:** results from NVIDIA GPUs and Intel CPUs ([BENCHMARKING.md](BENCHMARKING.md)).
