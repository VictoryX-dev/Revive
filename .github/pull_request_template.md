<!--
  P R O J E C T   R E V I V E · pull request
  Keep it title-neutral: no game names, asset names, screenshots of game content,
  or anything from proprietary SDKs. See CONTRIBUTING.md and docs/DEVELOPMENT.md.
-->

## What and why

<!-- The defect or cost, with file:line where it helps, and what this change does about it. -->

## Kind of change

- [ ] 🔴 Correctness fix (rendering, synchronization, memory)
- [ ] 🟡 Performance
- [ ] 🟢 Feature or switch
- [ ] ⚪ Build, CI, documentation

## Evidence

<!--
  Label every result as one of these four, and never present an estimate as measured:
  confirmed in gameplay · synthetic fixture / unit test · experimental (switch off by default, unmeasured) · target
-->

| Claim | Kind of evidence | Result |
| :--- | :--- | :--- |
|  |  |  |

## Switches

<!-- New behaviour goes behind a REVIVE_* switch that is off by default, so the current behaviour stays the fallback. Name it, and add its row to runtime/docs/environment-variables.md. -->

## Checklist

- [ ] `scripts/ci.ps1 -Step fmt`, `-Step clippy` and `-Step test` pass locally (plus `-Step launcher` if `launcher/`, `launcher-web/` or `settings.rs` changed), and `scripts/check-restricted.ps1` passes
- [ ] Tests added or updated; GPU hardware fixtures named and run on hardware if the card matters
- [ ] No test was added to `.github/ci-exceptions.psd1` without a reason
- [ ] No game files, assets, firmware, keys, proprietary SDK content, personal paths or secrets
- [ ] Third-party code is attributed and its licence is compatible with GPL-3.0-or-later
- [ ] Documentation and the switches table are updated
