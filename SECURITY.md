<div align="center">

# Security Policy

![Disclosure](https://img.shields.io/badge/Disclosure-GitHub%20Security%20Advisories-6552FE?style=for-the-badge)
![Status](https://img.shields.io/badge/Status-Experimental%20Runtime-F59E0B?style=for-the-badge)

</div>

## Reporting a vulnerability

If you discover a security vulnerability in VictoryX, **please do not open a public GitHub issue**.

Instead, report it privately using **GitHub Security Advisories**:

- Go to the repository's **Security** tab → **Advisories** → **Report a vulnerability**:
  `https://github.com/VictoryX-dev/VictoryX/security/advisories/new`

Please include:

- A clear description of the vulnerability and its potential impact.
- Minimal, **synthetic** steps to reproduce (or a self-contained proof of concept using synthetic inputs).
- Affected component(s) and commit hash or build version (`victory build-info`).
- Suggested mitigation or patch, if you have one.

> **Do not attach proprietary title binaries, game assets, console SDK files or full memory dumps containing copyrighted third-party code.**

## Scope

VictoryX executes native x86-64 code in-process on Windows and translates system and graphics APIs. Security-relevant areas include:

- **Loader & PE/import boundary (`victory-pe`, `victory-loader`):** memory-safety bugs when parsing untrusted PE images or setting up mappings and TLS redirection.
- **Host path & virtual filesystem boundary (`victory-hle`):** path traversal or unintended host file access outside configured virtual drives or `VICTORY_DATA_DIR`.
- **Launcher (`launcher/`):** command-line injection, unsafe environment or DLL proxy handling (such as optional add-on isolation) and path validation.
- **Shader & format parsers (`victory-formats`, `victory-shader`, `victory-pipeline`):** out-of-bounds reads/writes or unbounded resource consumption when parsing malformed containers or caches.

### Out of scope

- Security vulnerabilities inside third-party user-supplied title binaries themselves (VictoryX runs title code natively with host user privileges and is **not** a security sandbox).
- Bugs in GPU drivers, Windows components or third-party redistributable DLLs (FidelityFX, D3D12 Agility SDK, Streamline).
- Non-security rendering defects or frame-pacing regressions (please report those via standard GitHub issues).

## Response expectations

VictoryX is an experimental, volunteer-maintained project. Maintainers aim to acknowledge private reports promptly, coordinate a fix before public disclosure and credit reporters who wish to be credited once an advisory is published.
