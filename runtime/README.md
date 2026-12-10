# Project ReVIve runtime

The runtime the ReVIve launcher starts (`revive-runtime.exe`, called `victory.exe`
before the rename): it runs the Xbox Series build of the game natively on Windows,
with D3D12 on the host GPU. Build it with

```
cargo build --release -p victory
```

(the package keeps its name; the binary it builds is `revive-runtime.exe`) and see
`../scripts/package.ps1` for the package (the launcher, `revive-runtime.exe`,
the compiled replacement shaders, FidelityFX, the D3D12 Agility SDK).

- `apps/victory/` – the command-line front end (`revive-runtime.exe run <game> --execute`).
- `crates/vx-*` – the loader, the system emulation (`vx-hle`), the GPU host (`vx-gpu`),
  the shader translator (`vx-shader`) and their helpers.
- `shaders/replace/` – hand-written replacements for some of the title's shaders.
- `locales/` – the in-game menu's languages.
- `docs/` – environment variables, controls, the benchmark harness.

The environment variables keep their `VICTORYX_*` names and the data and cache folder
stays `%LOCALAPPDATA%\VictoryX`, so existing setups keep working.

Licence: GPL-3.0-or-later (`LICENSE`). Credits and the origin of this code: `../NOTICE`
and `../CREDITS.md`.
