<div align="center">

# Contributing to V I C T O R Y X

![Contributions](https://img.shields.io/badge/Contributions-Welcome-22A06B?style=for-the-badge)
![Correctness First](https://img.shields.io/badge/Principle-Correctness%20First-6552FE?style=for-the-badge)
![Clean Room](https://img.shields.io/badge/Asset%20Policy-Enforced-F59E0B?style=for-the-badge)

</div>

Thank you for your interest in contributing to VictoryX! Whether you are fixing a compiler warning, writing a synthetic Direct3D 12 regression test, profiling CPU command preparation or rethinking GPU memory backing, you are welcome here.

All contributors are expected to follow our [Code of Conduct](CODE_OF_CONDUCT.md).

---

## Hard policy: no proprietary materials

VictoryX publishes **independently authored runtime source code and synthetic test fixtures only**. Before opening any issue, discussion or pull request, make sure your contribution contains **none** of the following:

- Game or title executables, archives, textures, meshes, audio or save files.
- Console firmware, encryption keys or proprietary console SDK headers, libraries or documentation text.
- Precompiled shader or pipeline caches, or binary dumps derived from proprietary titles.
- Third-party redistributable DLLs (FidelityFX, D3D12 Agility SDK, Streamline, etc.) — these are supplied locally by the user at build/run time and are never tracked in Git.
- Personal machine paths, credentials or tokens.

The repository enforces an allowlist-based asset policy statically via `cargo xtask policy` (run from `runtime/`). Install the pre-commit hook before making commits:

```powershell
cd runtime
cargo xtask install-hooks
```

---

## Engineering principles

1. **Correctness first.** Never skip rendering work, silence a barrier/lifetime bug or relax synchronization just to raise FPS numbers.
2. **Honest measurement.** Always label evidence using the four classes defined in [README.md](README.md#how-we-label-claims):
   - *Confirmed in gameplay*
   - *Synthetic fixtures*
   - *Experimental (off by default, unmeasured in gameplay)*
   - *Engineering targets*
   Never present an estimate or synthetic probe as a gameplay result.
3. **Keep risky changes reversible.** Place behavioral experiments and performance hypotheses behind a documented `VICTORY_*` environment switch that defaults to **off**, and wire it into `runtime/crates/victory-gpu/src/ab.rs` (`VICTORY_AB`) when live A/B toggling is sound.
4. **Preserve ownership and submission semantics.** Keep D3D12 resource lifetimes, fence waits, descriptor visibility and command-list replay semantics intact.
5. **Focused, reviewable pull requests.** Keep unrelated cleanups and behavioral changes in separate commits or pull requests, and explain *why* the change is sound, not just *what* lines changed.

---

## Where to start

- **New to the codebase?** Look for issues labelled `good first issue` — they cover self-contained tasks such as documenting `unsafe` blocks (`// SAFETY:`), resolving dead-code or clippy lints, adding unit tests and improving documentation.
- **Graphics or systems contributor?** Read [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/KNOWN_ISSUES.md](docs/KNOWN_ISSUES.md) and [docs/RUNTIME_SWITCHES.md](docs/RUNTIME_SWITCHES.md) first — `KNOWN_ISSUES.md` also lists approaches that were already tested and did not work so you do not have to repeat dead ends.
- **Large architectural change?** Open an issue or discussion describing the design, invariants and rollback plan before writing large patches.

---

## Development workflow

1. Fork the repository and create a topic branch from the default branch (`git checkout -b fix/short-description` or `feat/short-description`).
2. Follow [docs/BUILDING.md](docs/BUILDING.md) to set up Rust 1.88+ (edition 2024) on Windows.
3. Make your changes and add unit tests or synthetic D3D12 fixtures where applicable.
4. Run the local verification checks described in [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md):
   - `cargo xtask policy` (from `runtime/`)
   - `cargo clippy --workspace --all-targets --locked -- -D warnings` (default and `--all-features`)
   - `cargo test --workspace --locked`
   - `cargo test --workspace --all-features --locked -- --test-threads=1`
   - `cargo test` in `launcher/` if you touched the launcher
5. If you add or rename a `VICTORY_*` environment switch:
   - Document it in [docs/RUNTIME_SWITCHES.md](docs/RUNTIME_SWITCHES.md) (and in `runtime/docs/victoryx-switches.md` if appropriate; note `xtask` verifies every `VICTORY_*` name in `runtime/` Markdown files is actually read in Rust code).
   - Keep new experimental switches **off by default**.
6. If your change claims a performance improvement, follow [docs/BENCHMARKING.md](docs/BENCHMARKING.md) and report your hardware configuration, build profile (`release` for definitive numbers), workload type and exact log metrics.

---

## Pull request checklist

Before marking a pull request ready for review, verify:

- [ ] No proprietary files, title/asset names, SDK text or personal paths appear in code, comments, tests or commit messages.
- [ ] `cargo xtask policy` passes cleanly.
- [ ] `cargo clippy` (default and `--all-features`) passes with `-D warnings`.
- [ ] Unit tests and relevant synthetic fixtures pass (`docs/DEVELOPMENT.md`).
- [ ] Any new experimental behavior is gated behind an off-by-default `VICTORY_*` switch and documented.
- [ ] Every performance or correctness claim states its evidence class (confirmed in gameplay / synthetic fixture / experimental / target) and hardware context.
- [ ] Risks, invariants and rollback path are explained in the PR description.

---

## Licensing

VictoryX is licensed under **GPL-3.0-or-later** ([LICENSE](LICENSE), [NOTICE](NOTICE)). Contributions are accepted under GPL-3.0-or-later. By submitting a pull request, you confirm that your contribution is your own work (or carries compatible attribution and notices) and contains no proprietary or unauthorized third-party code or data.
