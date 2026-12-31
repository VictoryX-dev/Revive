<div align="center">

# Contributing to R E V I V E

![Contributions](https://img.shields.io/badge/Contributions-Welcome-22A06B?style=for-the-badge)
![Correctness First](https://img.shields.io/badge/Principle-Correctness%20First-FF1A27?style=for-the-badge)
![Clean Room](https://img.shields.io/badge/Asset%20Policy-Enforced-F59E0B?style=for-the-badge)

</div>

Thank you for your interest in contributing to ReVIve! Whether you are fixing a clippy warning, writing a synthetic test, profiling traversal hitches or validating the runtime on new hardware, you are welcome here.

All contributors are expected to follow our [Code of Conduct](CODE_OF_CONDUCT.md).

---

## Hard policy: no proprietary materials

ReVIve publishes **independently authored runtime source code and synthetic test fixtures only**. Before opening any issue, discussion or pull request, make sure your contribution contains **none** of the following:

- Game or title executables, archives, textures, meshes, audio or save files.
- Console firmware, encryption keys or proprietary console SDK headers, libraries or documentation text.
- Precompiled shader or pipeline caches, or binary dumps derived from proprietary titles.
- Third-party binaries (FidelityFX, D3D12 Agility SDK, Visual C++ runtime, SDL3, DirectXShaderCompiler `dxc.exe` / `dxcompiler.dll` / `dxil.dll`, DLSS, XeSS, AMD AGS): never tracked in Git. Release packages carry the first five with their notices, and the launcher downloads optional vendor SDKs on explicit user click with SHA-256 verification.
- Personal machine paths, credentials or tokens.

`scripts/check-restricted.ps1` enforces this on every pull request (committed binaries and archives, keys and secrets, user-profile paths, restricted names); run it before you push. At runtime, `vx-core` refuses to write game-derived data inside the source tree.

---

## Engineering principles

1. **Correctness first.** Never skip rendering work, silence a barrier or lifetime bug or relax synchronization just to raise FPS numbers.
2. **Honest measurement.** Label evidence with the four classes in [README.md](README.md#how-we-label-claims):
   - *Confirmed in gameplay*
   - *Synthetic fixtures*
   - *Experimental*
   - *Engineering targets*
   Never present an estimate or synthetic probe as a gameplay result.
3. **Keep risky changes reversible.** Put behavioural experiments behind a `REVIVE_*` environment variable that defaults to **off**, documented in [runtime/docs/environment-variables.md](runtime/docs/environment-variables.md).
4. **Preserve ownership and submission semantics.** Keep D3D12 resource lifetimes, fence waits, descriptor visibility and the order of the title's events intact.
5. **Focused, reviewable pull requests.** Keep unrelated cleanups and behavioural changes apart, and explain *why* the change is sound, not just *what* changed.

---

## Where to start

- **New to the codebase?** Self-contained tasks: making a crate `cargo fmt` or clippy clean, documenting `unsafe` blocks (`// SAFETY:`), adding unit tests ([docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) §5).
- **Graphics or systems contributor?** Read [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [docs/KNOWN_ISSUES.md](docs/KNOWN_ISSUES.md) first.
- **Have an NVIDIA GPU or an Intel CPU?** Reports following [docs/BENCHMARKING.md](docs/BENCHMARKING.md) are very welcome.
- **Large architectural change?** Open an issue or discussion describing the design, invariants and rollback plan before writing large patches.

---

## Development workflow

1. Fork the repository and create a topic branch (`fix/short-description` or `feat/short-description`).
2. Set up the toolchain and dxc as in [docs/BUILDING.md](docs/BUILDING.md) (Rust 1.98.1, pinned by `runtime/rust-toolchain.toml`).
3. Make your changes and add unit tests or synthetic fixtures where applicable.
4. Run the checks described in [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md):
   - `scripts\ci.ps1 -Step fmt` and `scripts\ci.ps1 -Step clippy`
   - `scripts\ci.ps1 -Step test` and `scripts\ci.ps1 -Step test-diagnostics` (or `cargo test` in `runtime/`)
   - `scripts\ci.ps1 -Step launcher` (or `cargo test --locked` in `launcher/` and `launcher-web/`) if you touched either launcher or `runtime/crates/vx-game/src/settings.rs`
   - `scripts\check-restricted.ps1`
5. If you add or rename a `REVIVE_*` variable, document it in [runtime/docs/environment-variables.md](runtime/docs/environment-variables.md); if the launcher sets it, add it to `SWITCHES` in `launcher/src/profile.rs` and to [docs/RUNTIME_SWITCHES.md](docs/RUNTIME_SWITCHES.md).
6. If your change claims a performance improvement, follow [docs/BENCHMARKING.md](docs/BENCHMARKING.md) and report hardware, build, settings, workload and the harness's `BENCH_FRAMES` lines.

---

## Pull request checklist

Before marking a pull request ready for review, verify:

- [ ] No proprietary files, title or asset names, SDK text or personal paths in code, comments, tests or commit messages.
- [ ] `scripts\check-restricted.ps1` passes.
- [ ] `scripts\ci.ps1` steps `fmt`, `clippy`, `test` and `test-diagnostics` pass (and `launcher`, if relevant).
- [ ] New experimental behaviour is behind an off-by-default `REVIVE_*` variable and documented.
- [ ] Every performance or correctness claim states its evidence class and hardware context.
- [ ] Risks, invariants and rollback path are explained in the PR description.

---

## Licensing

ReVIve is licensed under **GPL-3.0-or-later** ([LICENSE](LICENSE), [NOTICE](NOTICE)). Contributions are accepted under GPL-3.0-or-later. By submitting a pull request, you confirm that your contribution is your own work (or carries compatible attribution and notices) and contains no proprietary or unauthorized third-party code or data.
