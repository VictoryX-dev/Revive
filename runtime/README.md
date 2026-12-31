# Project ReVIve runtime

The runtime the ReVIve launcher starts (`revive-runtime.exe`, called `victory.exe`
before the rename): it runs the Xbox Series build of the game natively on Windows,
with D3D12 on the host GPU. Build it with

```
cargo build --release -p victory
```

(the Cargo package keeps its internal name `victory`; the binary it builds is `revive-runtime.exe`) and see
`../scripts/package.ps1` for the release package (`revive.exe` from `../launcher-web`, `revive-runtime.exe`,
the compiled replacement shaders and sidecars, AMD FidelityFX SDK 2.4.0, Microsoft D3D12 Agility SDK 1.620.2,
SDL3 3.4.22, pinned DirectXShaderCompiler 1.8.2502, and the Visual C++ runtime).

- `apps/victory/` – the command-line front end (`run`, `prepare-pipelines`, `compile-shader-pack`, `nv-profile`,
  `config`, `zip-logs`, `translate`, `shader-info`, `inspect`, `census`, `lib-exports`, `build-info`), plus
  byte-verified native engine hooks (Subrender Dynamic LPT scheduler with `6..8` workers, 4-way Lighting & 2-way
  Phase 11 splits, AVX-512/AVX2 occlusion rasterizer, SIMD batch-list fill, `CLZERO` clearing, camera/ultrawide hooks).
- `crates/vx-*` – the loader (`vx-loader`, including SSE4a `insertq` native SSE2 thunks and `MWAITX` patching),
  console system emulation (`vx-hle`, registered Windows 11 `IoRing` DirectStorage, native DualSense HID + SDL3,
  Opus/AVX2 DSP audio, F10 menu, benchmark harness), D3D12.X GPU host (`vx-gpu`, AMD AGS 6.3.1, ReBAR `GPU_UPLOAD` +
  NVAPI CVV, `VICBLOB2` LZ4 pipeline blobs, `VICPACK1` AOT shader pack loader, DXR 1.1 ray tracing, AMD FSR Ray
  Regeneration 1.2.1, NVIDIA DLSS 4 Transformer Ray Reconstruction, FSR 4/3.1, DLSS, XeSS 3/XeFG/XeLL, DittoSR,
  MVFG, dedicated present queue, F9 HUD), shader translator & SM 6.6 HLSL AOT transpiler (`vx-shader`), and helpers.
- `shaders/replace/` – hand-written HLSL replacements and `.views`, `.interface`, and promoted SM 6.6 binding
  sidecars (`.cbvs`, `.srvs`, `.tsrvs`, `.tuavs`).
- `locales/` – the in-game menu's languages.
- `docs/` – CLI & `REVIVE_*` environment variables, controls and input, the benchmark harness.

All runtime and build switches use `REVIVE_*` names (with automatic fallback from legacy `VICTORYX_*` variables),
and user data, mods, vendor SDKs, and the shader/pipeline cache default to isolated `%LOCALAPPDATA%\ReVIve\data`
(`REVIVE_DATA_DIR`), `%LOCALAPPDATA%\ReVIve\cache` (`REVIVE_CACHE_DIR`), `%LOCALAPPDATA%\ReVIve\mods`, and
`%LOCALAPPDATA%\ReVIve\sdk\{dlss,xess,fidelityfx,ags,dxc}` folders (migrating any earlier ReVIve-only
`VictoryX\game\revive-cache` automatically without sharing cache or `settings.ini` across forks).

Licence: GPL-3.0-or-later (`LICENSE`). Credits and the origin of this code: `../NOTICE`
and `../CREDITS.md`.
