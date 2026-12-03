<div align="center">

# V I C T O R Y X

### Development and testing

![Rust](https://img.shields.io/badge/Rust-1.98.1-6552FE?style=for-the-badge&logo=rust&logoColor=white)
![Tests](https://img.shields.io/badge/Fixtures-Synthetic%20Only-22A06B?style=for-the-badge)
![Windows](https://img.shields.io/badge/Platform-Windows%20x64-6552FE?style=for-the-badge)

</div>

This guide covers the contributor workflow: static checks, the CI checks run locally, unit tests, GPU and shader fixtures, the hardware regression runner and runtime switches. Building, packaging and releases are in [BUILDING.md](BUILDING.md).

The repository holds two Cargo workspaces: `runtime/` (the runtime, `victory.exe`) and `launcher/` (`victoryx.exe`). The toolchain is pinned in `runtime/rust-toolchain.toml` (channel, components, target); `rustup` installs it on the first `cargo` call in `runtime/`. `scripts/ci-toolchain.ps1` does the same for CI and for the launcher, which has no toolchain file of its own.

---

## 1. Initial repository setup

Install the asset-policy pre-commit hook before committing changes inside `runtime/`:

```powershell
cd runtime
cargo xtask install-hooks
```

You can run the static asset-policy checker manually at any time:

```powershell
cd runtime
cargo xtask policy
```

`xtask` enforces an extension allowlist, a 640 KiB per-file limit, forbidden binary magic signatures (`MZ`, `DXBC`, `DDS`, `RIFF`, `PK`, etc.) and embedded hex/base64 run limits so proprietary data cannot accidentally enter Git.

---

## 2. The CI checks, locally

`.github/workflows/ci.yml` runs on `windows-latest` for every pull request and every push to `main` and `development`. Every CI job runs a script that also runs on a workstation, exactly as CI runs it:

```powershell
scripts\ci.ps1 -Step fmt                # cargo fmt --check
scripts\ci.ps1 -Step clippy             # cargo clippy, failing on warnings in gated packages
scripts\ci.ps1 -Step test               # cargo test --workspace: CPU and WARP tests
scripts\ci.ps1 -Step test-diagnostics   # the same with --all-features, one test thread
scripts\ci.ps1 -Step launcher           # the launcher: build and tests
scripts\check-restricted.ps1            # restricted content (section 3)
```

The CI jobs are `Format`, `Clippy`, `Tests`, `Tests (diagnostics)`, `Launcher`, `Restricted content`, `Package (dry run)` (a release package built without third-party binaries, then validated) and `CI result`, which passes only when all of them pass. Logs go to `logs\<step>.log`; CI uploads them when a job fails. Pull requests run with a read-only token and no secrets.

### What is gated, and the quarantine

`.github/ci-exceptions.psd1` is the one file that says what CI does not hold against a change. Every CI run prints it in the log and the run summary.

- **Formatting** (`FmtGated`): `cargo fmt --check` fails the build for the packages that are formatted today: victory-pe, victory-pipeline, victory-game and xtask. The other runtime packages and the launcher are checked, and the number of files that differ is reported, but they don't fail the build. Format a package in a commit of its own, then add it to the list.
- **Clippy** (`ClippyGated`): clippy runs once over the workspace, with default and with all features, and the step fails on any warning in the files of the packages that are clean today: victory-pe, victory-loader, victory-formats, victory-pipeline, victory-game, victory and xtask. victory-core, victory-shader, victory-gpu, victory-hle and the launcher still have warnings. They are reported, not gated, and no lint is allowed wholesale to make them pass.
- **Quarantined tests** (`Quarantine`): skipped by exact name, never by a `continue-on-error` on a step. Fix a test, then remove its entry.

| Test | Suites | Kind | Why |
| :--- | :--- | :--- | :--- |
| `watch::mapping_tests::a_long_read_holds_up_the_reads_behind_a_waiting_change` | default, diagnostics | flaky | Timing-dependent (a reader held off behind a waiting change). It fails most runs on the development machine, with and without unrelated changes. |
| `host::stamps::tests::a_submissions_times_are_the_pcs` | diagnostics | known-failing | Fails on the development machine on the source revision and on its base. Cause not established. |
| `timeline::report::tests::real_waits_are_recorded_with_who_ended_them` | diagnostics | flaky | Order-dependent: it fails in a full run of the victory-gpu tests and passes alone. |
| `emit::barycentric_tests::first_half_values_render_on_hardware_and_warp` | default, diagnostics | environment | The DXIL validator rejects the module ("Pipeline State Validation does not match") on the development machine. It depends on the validator found. |
| `emit::rect::tests::the_rectangle_stage_is_a_geometry_shader` | default, diagnostics | environment | As above. |
| `emit::rect::tests::rectangles_are_drawn_whole` | default, diagnostics | environment | As above. |
| `policy::tests::repository_passes_policy` | default, diagnostics | known-failing | The asset policy limits a source file to 640 KiB, and `victory-gpu/src/host.rs` is larger. Split the file, or change the limit in `xtask/src/policy.rs`. |
| `switches::documented_switches_are_read` | default, diagnostics | known-failing | Documents name switches that no source reads any more. Update `runtime/docs/victoryx-switches.md` and the documents it lists. |

### The software-renderer (WARP) tests

Tests that draw on Direct3D 12's software adapter (WARP) run in the ordinary `cargo test`. They take turns through one lock, because WARP compiles shaders on worker threads of its own. If a machine has no WARP adapter, these tests **return early and pass without checking anything**. Hosted Windows runners do have WARP, but whether these tests are reliable there has not been shown yet. If one proves flaky on the runners, add it to the quarantine with the reason.

### GPU hardware fixtures (a separate, manual stage)

Tests that need a real GPU are `#[ignore]`d in the source. The reason string says so, for example "requires an isolated hardware process on the expected adapter", "GPU fixture: a process of its own" or "on the card". CI never runs them, and **hosted runners never report them as passed**. Release notes say "Hardware validation: not available" unless a maintainer's results exist for the build.

A maintainer runs them on a machine with a supported GPU:

1. Build the test executable: `cargo test --no-run --profile fast -p victory-gpu --features diagnostics --lib` (in `runtime/`).
2. Run each fixture in a process of its own, by exact name, with the switches its `#[ignore]` reason asks for: `<test exe> --exact --ignored --test-threads=1 <name>`.
3. Record the results (GPU, driver, build, pass/fail per fixture) in `docs/hardware-validation/<version>.md`. The release notes include that file for the matching version.

---

## 3. Restricted content

`scripts/check-restricted.ps1` scans the tracked and untracked files (or a package folder, with `-Path`). It fails on:
- committed executables, archives, dumps and captures;
- key and certificate files;
- secrets and tokens;
- user-profile paths;
- binaries not on its allow list;
- internal process reports.

It prints the path and line of each hit, never the matched text.

- `scripts/restricted/patterns.txt`: the public rules.
- `scripts/restricted/allow.txt`: exemptions by path, each with a reason.
- **Telegram links:** every `t.me` / Telegram link fails, in text and in the strings of built binaries (the launcher in a package included). The one exception is the official community channel, given on the single line of `scripts/restricted/telegram-official.txt`.
- **Private rules:** the names that must never appear in prose are not written into the repository. They come from the `RESTRICTED_PATTERNS` and `RESTRICTED_TOKEN_SHA256` secrets, on pushes and releases ([GOVERNANCE.md](GOVERNANCE.md) §6). Locally: `-PrivatePatternsFile <file>`.

Pull requests run the public rules, and also check their commit messages.

---

## 4. Targeted GPU and shader fixtures

Most subsystem work does not require running the full workspace suite on every edit. Useful targeted commands from `runtime/`:

```powershell
# Descriptor publication & host descriptor tests
cargo test --locked --profile fast -p victory-gpu --features diagnostics --lib descriptor::host::tests:: -- --test-threads=1 --nocapture

# Texture upload & card-written mip level tracking
cargo test --locked --profile fast -p victory-gpu --features diagnostics --lib texture:: -- --test-threads=1 --nocapture

# Memory visibility & refresh tests
cargo test --locked --profile fast -p victory-gpu --features diagnostics --lib host::refresh_tests:: -- --test-threads=1 --nocapture

# Depth read-state fixtures (VICTORY_DEPTH_READ_SAMPLED)
cargo test --locked --profile fast -p victory-gpu --features diagnostics --lib draw::depth_read_state_tests:: -- --test-threads=1 --nocapture

# Aliasing and geometry replay fixtures
cargo test --locked --profile fast -p victory-gpu --features diagnostics --test replay -- --test-threads=1 --nocapture

# Shader vertex-fetch and mesh edge-flag fixtures
cargo test --locked --profile fast -p victory-shader --features host --lib vertex_fetch_tests:: -- --test-threads=1 --nocapture
```

Several GPU integration tests are marked `#[ignore]` because they require specific environment-variable combinations or a physical Direct3D 12 adapter; pass `-- --ignored --test-threads=1` when running them directly.

---

## 5. Automated hardware regression runner (`scripts/run-regression.ps1`)

Requires **PowerShell 7 (`pwsh`)**. Runs **only generated synthetic fixtures and no-title runtime commands** — no proprietary game files are read or required:

```powershell
pwsh -NoProfile -File .\scripts\run-regression.ps1
```

Optional flags:
- `-Adapter <index-or-name>` — select a specific DXGI adapter (`VICTORY_D3D12_ADAPTER`).
- `-NativeDxr` — also run `victory dxr-smoke` and `victory dxr-smoke --compact`.
- `-Benchmark` — also run synthetic `bench_indirect_draw_barriers` and `guarded_alias_stress_cost` micro-benchmarks.
- `-PcDxc <path>` / `-ConsoleDxc <path>` — enable optional mesh-translation compiler comparison fixtures.
- `-TimeoutSeconds <60..3600>` — per-stage timeout (default `600`).

The script writes a structured JSON manifest and per-stage logs outside all Git worktrees (so dirty files are never created inside the repo) and captures a synthetic compositor PNG for visual sanity checking.

---

## 6. Adding or modifying runtime switches

1. Use `crate::switch::on`, `toggled!` (default-on) or `asked!` (default-off) in `runtime/crates/victory-gpu/src/switch.rs` so `0` reliably disables a switch.
2. New experimental optimizations or behavioral hypotheses MUST default to **off**.
3. If the switch can safely toggle mid-run, register its name alphabetically in `READ` inside `runtime/crates/victory-gpu/src/ab.rs` so `VICTORY_AB` can measure it without scene drift.
4. Document the switch in [docs/RUNTIME_SWITCHES.md](RUNTIME_SWITCHES.md). Note that `runtime/xtask/src/switches.rs` checks that every `VICTORY_*` name mentioned in Markdown files under `runtime/` is actually quoted in Rust source code.
5. Keep switch names strictly title-neutral (never embed game or studio names).

---

## 7. Code hygiene and beginner-friendly areas

If you are looking for small, self-contained improvements to get familiar with the codebase:

- **Formatting and clippy:** each package formatted, or made clippy-clean, in a commit of its own can join `FmtGated` or `ClippyGated` (section 2).
- **Quarantined tests:** each test in the table of section 2 is a self-contained fix.
- **Documenting `unsafe` blocks:** `runtime/Cargo.toml` currently sets `undocumented_unsafe_blocks = "allow"` with a note that a small number of unsafe blocks in GPU code still lack `// SAFETY:` comments. Auditing and documenting those blocks will allow re-enabling the lint workspace-wide.
- **Dead-code and clippy cleanups:** `runtime/Cargo.toml` temporarily allows several clippy style lints (`type_complexity`, `needless_range_loop`, `chunks_exact_to_as_chunks`, `sliced_string_as_bytes`, `collapsible_match`, `manual_clamp`, `implicit_saturating_sub`, `min_max`) and a few internal GPU modules carry dead-code warnings.
- **Unit tests & synthetic fixtures:** Pure-logic modules (`switch.rs`, `ab.rs`, `frame_metrics.rs`, `launcher/src/hw.rs`, `launcher/src/profile.rs`) are fast to test without needing any title data.
- **Documentation:** Expanding architectural diagrams, log-field explanations and cross-vendor GPU test reports helps every contributor onboard faster.
