# VictoryX runtime

The runtime of VictoryX: a compatibility runtime for Xbox Series titles on
Windows. It loads a title the user supplies, runs its x86-64 code natively in
the process, serves the console's operating-system services on Windows, and
translates its Direct3D 12 work and shaders for the PC's GPU.

The runtime is a modified fork of [VIctory](https://github.com/Marvisak/VIctory)
and of several of its forks. What came from where is listed in
[CREDITS.md](../CREDITS.md) at the repository root, and in comments at the place
in the code where it is used.

**This repository contains no game files, code or assets.** You need your own
copy of a title. VictoryX is not affiliated with or endorsed by any title's
developer or publisher, nor by Microsoft.

## Layout

| Path | What it is |
|---|---|
| `apps/victory` | `victory.exe`: the command line (`run`, `shaders`, `warm`, `verify-store`, `build-info` and others) |
| `crates/victory-core` | configuration, logging, shared helpers |
| `crates/victory-pe` | PE image reading |
| `crates/victory-loader` | loading the title's image, imports, exception handling, compatibility patches |
| `crates/victory-hle` | the console's runtime services, implemented on Windows |
| `crates/victory-gpu` | the Direct3D 12 layer: devices, resources, command lists, submission, memory |
| `crates/victory-shader` | the shader recompiler (console GPU ISA to DXIL) |
| `crates/victory-formats` | texture layouts, BCPack, XMA2 and other formats |
| `crates/victory-pipeline`, `crates/victory-game` | pipeline store and title-level glue |
| `xtask` | repository checks (`cargo xtask policy`, the switch list) |
| `docs` | design notes, the switch reference and test documentation |

## Building

You need Windows 10/11 x64, a CPU with AVX2, a Direct3D 12 GPU with shader
model 6.6 and mesh shaders, Rust (the toolchain is pinned in
`rust-toolchain.toml`) and the MSVC build tools.

```powershell
copy victory.example.toml victory.toml      # then set your paths, outside this folder
cargo build --release --locked -p victory
cargo build --locked --profile diag -p victory --features diagnostics   # with diagnostics
cargo test --locked -p victory-gpu --lib
```

Build profiles, packaging and what each build costs are described in
[docs/build.md](docs/build.md).

### Windows 10: the D3D12 Agility SDK

Every host pipeline uses directly indexed descriptor heaps (shader model 6.6).
Windows 10's in-box D3D12 runtime refuses their root signature flags, so
nothing is drawn there without a newer runtime. `victory.exe` exports
`D3D12SDKVersion` (the SDK version in `apps/victory/src/agility.rs`, now 620
for Agility SDK 1.620.2) and `D3D12SDKPath` (`.\D3D12\`), and Windows then
loads `D3D12\D3D12Core.dll` beside the exe, where it is newer than its own.
`victory.exe` declares version 0 (the in-box runtime) when no
`D3D12\D3D12Core.dll` is beside it.

`scripts\package.ps1 -AgilitySdkDir <dir>` (or `VICTORYX_AGILITY_SDK`) takes
the unpacked `Microsoft.Direct3D.D3D12` NuGet package, checks that its
`D3D12Core.dll` is signed by Microsoft and is the SDK version the exe declares,
and copies it to `D3D12\` with Microsoft's licence. To run a build of your own
on Windows 10, copy that `D3D12Core.dll` to `D3D12\` beside
`target\<profile>\victory.exe`. At startup the log says which runtime loaded.

## Switches

Behaviour is chosen with `VICTORY_*` environment variables. Every switch is
described where the code reads it, and in
[docs/victoryx-switches.md](docs/victoryx-switches.md). New behaviour starts
off by default; switches marked experimental have not been measured in
gameplay.

## Assets

Nothing from any title is stored in this repository; see
[docs/asset-policy.md](docs/asset-policy.md) and `cargo xtask policy`. The
title-specific compatibility material that is kept in the code (offsets,
compared code bytes, shader identifiers) and the BCPack tables are described
in [docs/PERMISSIONS.md](../docs/PERMISSIONS.md).

## Licence

GPL-3.0-or-later, as VIctory. See [LICENSE](LICENSE), the root
[NOTICE](../NOTICE), [CREDITS.md](../CREDITS.md) and
[THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md). Files that came from
other projects keep their own notices.
