# VictoryX runtime

The runtime the VictoryX launcher starts (`victory.exe`): it runs the Xbox Series
build of the game natively on Windows, with D3D12 on the host GPU. Build it with

```
cargo build --release -p victory
```

and see `../scripts/package.ps1` for the package (`victoryx.exe`, `victory.exe`,
the compiled replacement shaders, FidelityFX, the D3D12 Agility SDK).

- `apps/victory/` – the command-line front end (`victory.exe run <game> --execute`).
- `crates/vx-*` – the loader, the system emulation (`vx-hle`), the GPU host (`vx-gpu`),
  the shader translator (`vx-shader`) and their helpers.
- `shaders/replace/` – hand-written replacements for some of the title's shaders.
- `locales/` – the in-game menu's languages.
- `docs/` – environment variables, controls, the benchmark harness.

Licence: GPL-3.0-or-later (`LICENSE`). Credits and the origin of this code: `../NOTICE`
and `../CREDITS.md`.
