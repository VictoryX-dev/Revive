<div align="center">

# Security Policy

![Disclosure](https://img.shields.io/badge/Disclosure-GitHub%20Security%20Advisories-FF1A27?style=for-the-badge)
![Status](https://img.shields.io/badge/Status-Experimental%20Runtime-F59E0B?style=for-the-badge)

</div>

## Reporting a vulnerability

If you discover a security vulnerability in ReVIve, **please do not open a public GitHub issue**.

Instead, report it privately using **GitHub Security Advisories**:

- Go to the repository's **Security** tab → **Advisories** → **Report a vulnerability**:
  `https://github.com/VictoryX-dev/VictoryX/security/advisories/new`

Please include:

- A clear description of the vulnerability and its potential impact.
- Minimal, **synthetic** steps to reproduce (or a self-contained proof of concept using synthetic inputs).
- Affected component(s) and the build (`revive-runtime.exe build-info` output, or the commit hash).
- Suggested mitigation or patch, if you have one.

> **Do not attach proprietary title binaries, game assets, console SDK files or full memory dumps containing copyrighted third-party code.**

## Scope

ReVIve executes native x86-64 code in-process on Windows and translates system and graphics APIs. Security-relevant areas include:

- **Loader & PE/import boundary (`vx-pe`, `vx-loader`):** memory-safety bugs when parsing untrusted PE images, setting up mappings and TLS, placing hooks, or emulating CPU instructions in the exception handler.
- **Host path & virtual filesystem boundary (`vx-hle`):** path traversal or unintended host file access outside the configured drives, `VICTORYX_GAME_DIR`, `VICTORYX_DATA_DIR` or `VICTORYX_CACHE_DIR`.
- **Files the runtime loads:** the replacement-shader folder (`VICTORYX_SHADER_REPLACE`, `.dxil`, `.views`, `.interface`), cached pipeline blobs and shader-cache entries, and DLLs loaded from `mods\` or beside `revive-runtime.exe`.
- **Launcher (`launcher/`):** command-line or environment injection, path validation, and the settings files it edits.
- **Shader & format parsers (`vx-formats`, `vx-shader`, `vx-pipeline`):** out-of-bounds reads or writes, or unbounded resource use, when parsing malformed containers or caches.

### Out of scope

- Vulnerabilities inside the user-supplied title binaries themselves (ReVIve runs title code natively with the user's privileges and is **not** a security sandbox).
- Mods the user chooses to load: they run in the process like the title.
- Bugs in GPU drivers, Windows components or third-party DLLs (FidelityFX, D3D12 Agility SDK, DLSS).
- Non-security rendering defects or frame-pacing regressions (please report those as ordinary GitHub issues).

## Response expectations

ReVIve is an experimental, volunteer-maintained project. Maintainers aim to acknowledge private reports promptly, coordinate a fix before public disclosure and credit reporters who wish to be credited once an advisory is published.
