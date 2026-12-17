# What CI gates, and the tests it does not run: the ONE file for both.
# Read by scripts/ci.ps1 (locally and in .github/workflows/ci.yml). Every entry
# is printed in the job log and the run summary, every run. Shrink these lists;
# grow them only with a reason, in review. Explained in docs/DEVELOPMENT.md.
@{
    # `cargo fmt --check` fails the build for these runtime packages; the
    # others are checked and their counts reported, without failing, until they
    # are formatted (one formatting commit per package, kept apart from other
    # changes so open branches can rebase).
    FmtGated = @('vx-pe', 'vx-pipeline')

    # `cargo clippy --all-targets -- -D warnings`, default and all features,
    # fails the build for these runtime packages (clean on the source revision).
    # The other packages and the launcher still have warnings: listed in the log, not gated, no lint is allowed
    # wholesale to make them pass.
    ClippyGated = @('vx-core', 'vx-formats', 'vx-pe', 'vx-pipeline', 'vx-tracy')

    # Tests skipped by exact name. Kind:
    #   flaky          passes and fails on the same tree (order, timing, load)
    #   environment    depends on the machine (a DLL version, a device)
    #   known-failing  fails on the tree as it is; a fix is owed
    # Suites: default (cargo test --workspace), diagnostics (--all-features).
    Quarantine = @()
}
