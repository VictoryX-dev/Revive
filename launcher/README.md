# VictoryX Launcher

`victoryx.exe` is a Windows desktop launcher for the VIctory runtime in `../runtime`. It detects
the PC's hardware, builds the environment and command line for a run, runs the **native pre-build**
(every shader translated and every known pipeline compiled before the game starts), and starts the
game with live logging.

The launcher contains no game files and nothing derived from them (see
`../runtime/docs/asset-policy.md`). Every path it uses points to your own files outside this
repository. It is its own Cargo workspace and is not a member of `runtime/`'s workspace.

## Build

```powershell
cd launcher
cargo build --release      # target\release\victoryx.exe
cargo test
```

The launcher uses Rust 2024 edition, eframe/egui 0.37 (glow renderer), `windows` 0.62 and `rfd`.

## Use

| Command | What it does |
|---|---|
| `victoryx.exe` | Opens the window. When the store isn't complete for the current runtime and driver, the native pre-build starts on its own. Turn this off under Pre-build & safety, or pass `--no-auto-prebuild`. |
| `victoryx.exe --print-profile` | Prints the detected hardware, the paths and their checks, each profile decision, the environment and command, and the pre-build state. |
| `victoryx.exe --pretranslate [--rebuild]` | Runs the native pre-build headless. Exit code 0 means the store is complete, 3 means `verify-store` reports gaps. |
| `victoryx.exe --launch [--force]` | Starts the game with the plan, streams its output and returns its exit code. It refuses with exit code 4 while the store is incomplete, unless you pass `--force`. |
| `--console auto\|series-x\|series-s`, `--cache-dir <folder>` | With the three commands above: that console profile or that store instead of the saved ones, not saved. For example, `--print-profile --console series-s` shows the low-end plan on any PC, and `--cache-dir` keeps a Series S trial apart from your store. |

Files under `%LOCALAPPDATA%\VictoryX\`:

| File | What it holds |
|---|---|
| `launcher.toml` | Your settings, saved as you change them. Paths you leave empty are discovered. |
| `state.json` | Pre-build records per store key, the runtime's probed capabilities, and the last shader total. |
| `logs\prebuild-*.log`, `logs\run-*.log` | Every child's command line, environment and output, plus its exit code. |

### Pages

**Launch**, top to bottom:

- **The launch bar:** the launch button (or "Pre-build, then launch" while the store is incomplete),
  and the state at a glance: the pre-built store (click for its page), the paths (click to open
  them), what the profile comes to on this PC (console, FSR, frame generation, overlay), warnings,
  blockers, the last exit code, and the game's output with Copy.
- **Left, the everyday choices** (Play card): console profile, FSR preset, frame generation, frame
  rate, overlay, CPU placement, low-memory settings and memory budget, each with what `auto` comes to.
- **Test switches:** the extra variables (like play.ps1 `-More`, and they win), one `NAME=value`
  per line. `#` switches a line off (kept across restarts). Paste adds the clipboard's lines and
  replaces a variable already there; it also reads `set NAME=value`, `$env:NAME="value"` and
  `@{NAME='value'}`. Under the box, each line as the plan reads it, with an on/off switch, whether it
  overrides the launcher, and lines it does not understand. Copy, Clear and Undo clear.
- **Folded sections**, each with a one-line summary: Graphics & lighting, Input, Pre-build & safety
  (pre-built only, pipeline book, auto pre-build, safe mode, **"I know, launch anyway"**), Paths
  (opens by itself when one is missing; path pickers with validation: the game exe needs
  the title's archives beside it, the runtime `victory.exe` is auto-discovered with a "found..." list, the
  FidelityFX folder is checked for `amd_fidelityfx_upscaler_dx12.dll` and
  `amd_fidelityfx_framegeneration_dx12.dll`, and the cache folder), the AMD-NR add-on, and
  Diagnostics (adapter override, `VICTORY_LOG`).
- **Right:** System (the hardware summary, folded), Variables (every `VICTORY_*` set, grouped and
  folded, with a filter over name, value, group and reason, Expand / Collapse, and Copy all; hover a
  row for why; yellow values come from your test switches, orange names are switches other branches
  are still adding), and the Command with Copy.

**Native pre-build** shows the exact commands, a progress bar for each step and overall, coverage,
Start/Resume, Rebuild all, Cancel, and a log.

**Hardware** shows the full detection and every profile decision.

## Hardware detection (`src/hw.rs`)

Detection returns plain data. The interpretation is in pure functions with unit tests.

- **GPUs:** DXGI `EnumAdapters1`, which gives the index `VICTORY_D3D12_ADAPTER` matches, plus `EnumAdapterByGpuPreference(HIGH_PERFORMANCE)` for the rank. Each adapter has its name, vendor and device id, dedicated VRAM, the software flag, and the UMD driver version (`CheckInterfaceSupport`).
  - **iGPU:** recognised by generic AMD or Intel names, or by less than 2 GB of dedicated memory.
  - **Selection:** never a software adapter, a discrete card over an iGPU, then the most VRAM, then the high-performance rank.
  - **Family:** taken from vendor and device id (AMD `0x75xx` RDNA 4, `0x744x-0x74xx` RDNA 3, `0x73xx` RDNA 2; NVIDIA, Intel and Arc by name). The result is FSR 4 for RDNA 4 and FSR 3.1 otherwise.
- **CPU:** the CPUID brand string, physical cores and logical processors (`RelationProcessorCore`), and each L3 with its logical processors (`RelationCache`, level 3). An L3 at least 1.5 times bigger than another means the X3D V-Cache CCD.
- **RAM:** `GlobalMemoryStatusEx`. **Monitor:** primary mode from `EnumDisplaySettingsW`.

## Profile engine (`src/profile.rs`)

`build(hw, user) -> LaunchPlan` (pure core: `plan(hw, user, facts)`). `decide()` makes the
choices that depend on one another. The `SWITCHES` table then holds one row per runtime switch:
its name, group, a reason, and a `fn(&Ctx) -> Option<String>` that returns the value or nothing.
To add a switch, add a row. A test fails if a non-pending name isn't in `runtime/crates` or
`runtime/apps`.

Before the plan's variables are set, every inherited `VICTORY_*` is removed except the path
variables play.ps1 keeps: `VICTORY_CONFIG`, `GAME_DIR`, `CACHE_DIR`, `DATA_DIR` and
`FIDELITYFX_DIR`. The working directory is the runtime's source root
(`<root>\target\<build>\victory.exe`), where play.ps1 runs it so that `victory.toml` is found.

### Decisions

| Decision | Rule |
|---|---|
| GPU tier | An older generation (AMD before RDNA 2, NVIDIA Turing and earlier): `low`. Otherwise `high`: 15 GB of VRAM or more on RDNA 3/4, Ada or Blackwell. `mid`: 11 GB or more. Else `low`. |
| Console profile | `series-s`, the low-end profile, on a low tier (a card under 11 GB or an older generation) or under 24 GB of RAM, otherwise `series-x`. The settings' "Series S (low-end)" forces it on any PC, with the same plan; Series X asked for on a low-end PC is a warning. The notes give the picture, speed and memory to expect. |
| FSR preset (`auto`) | Set only with the upscaler DLL. Series S: quality, the console's own 2/3 scale, on any tier. Series X: a tier of mid or better, quality on high, balanced on mid. |
| FSR output | Series X: the title's own 4K (`VICTORY_FSR_OUTPUT=3840x2160`), which Windows shrinks to the monitor. An output below 4K breaks the title's levels of detail. Series S: none at all. The runtime refuses one there, and the title keeps its own Series S output. |
| Output | Never set (`VICTORY_OUTPUT`): below the title's own output its levels of detail break. |
| Low-memory tier | Under 48 GB RAM. |
| Small card | Under 11 GB of dedicated VRAM: levels on demand, no windows of title memory on the card. |
| CPU placement (launcher decides) | `auto` on a part with one V-Cache CCD out of two, and on CPUs of 8 cores or fewer (the runtime's list translators then follow the cores: 4 on 6 cores). Otherwise unset. The launcher never sets process affinity itself. |

### The table

| Variable | Value | When |
|---|---|---|
| `VICTORY_GAME_DIR` / `VICTORY_CACHE_DIR` / `VICTORY_FIDELITYFX_DIR` | paths | game dir always; cache when chosen or inherited; FidelityFX when FSR is on |
| `VICTORY_D3D12_ADAPTER` | DXGI index of the discrete card | always (or your override) |
| `VICTORY_TEXTURE_NO_WAIT` `RELAY=2` `WIDE_BACK` `CARD_REHASH_RUNS` `JOIN_COPIES` `INDIRECT_WINDOW` `RELAY_COPY` `CARD_STEPS=2` `INDIRECT_BATCH=2` `MAP_THREADS` `TITLE_PRIORITIES=0` `CARD_AWAKE` `SHOW_AFTER` | play.ps1 values | always |
| `VICTORY_CARD_BUFFERS_MIN_KB` | 64 | GPU tier mid or better, not Safe (Play-VIctory.cmd) |
| `VICTORY_THIN=1` `JOIN_PARTS=8` `UPLOAD_AHEAD=1` | | not Safe |
| `VICTORY_UNDER_WIDE=0` `LAND_ECHO=0` | | Safe mode (play.ps1 `-Safe`) |
| `VICTORY_AMBIENT` / `AMBIENT_SETTLE` / `AMBIENT_AIR` | `0.8` / `250,3` / `1.5`; off: `0` / `0` / unset | smart lighting, on by default |
| `VICTORY_BVH_BUILDER=1` | | ray tracing (experimental, off by default) |
| `VICTORY_FSR` | quality, balanced or performance | FSR decision (the runtime also takes `native`, via `-More`), Series X and Series S |
| `VICTORY_FSR_OUTPUT` | `3840x2160` | with FSR on Series X: the title's own 4K; never on Series S |
| `VICTORY_FSR_FG=1` | | frame generation, only with FSR on and the frame-generation DLL |
| `VICTORY_FSR_RR=1` | | FSR Ray Regeneration (AMD's ray denoiser on the traced indirect light): shown only with ray tracing on, off by default; needs FSR on and `amd_fidelityfx_denoiser_dx12.dll` in the FidelityFX folder |
| `VICTORY_FRAME_INTERVAL_MS` | `16.667` | "Allow above 30 fps" |
| `VICTORY_RESIDENCY=1` | | low-memory tier (auto, or forced on or off) |
| `VICTORY_LEVELS_ON_DEMAND=1` | | low-memory tier and a card under 11 GB only (larger cards keep the runtime's held levels, which grow sharper and shrink with the card's budget) |
| `VICTORY_MEM_BUDGET=auto` | | under 48 GB of RAM or a card under 13 GB (a budget of its own memory under 12 GB: the runtime's own `auto` rule) |
| `VICTORY_TITLE_TRIM=1`, `VICTORY_SNAPSHOT_POOL_MB=128` | | low-memory tier |
| `VICTORY_WINDOWS_BAR_MB` | `auto`; `0` on a card under 11 GB | low-memory tier |
| `VICTORY_CPU_PLACEMENT` **(pending)** | `vcache`, `auto` or `off` | see Decisions |
| `VICTORY_PREBUILT_ONLY=1` **(pending)** | | on by default: nothing translated or compiled while the game runs |
| `VICTORY_PIPELINE_BOOK=1` | | on by default: runs record new pipelines for the next pre-build |
| `VICTORY_PORT_CONSTANTS` `PORT_DESCRIPTORS` `PORT_CBV` `PORT_GUARD` `PORT_JOURNAL` | `1` | renderer patches (experimental, off), not Safe |
| `VICTORY_PANEL=1` | | overlay, on by default (F3 toggles it in game) |
| `VICTORY_KBM_GTA=1` `MOUSE_SENS` `MOUSE_INVERT_Y=1` | | GTA-style keyboard and mouse, sensitivity, invert |
| `VICTORY_D3D12_DRED=light` | | `target\diag\` runtime builds |
| `VICTORY_LOG` | your filter | when set |

Command: `victory.exe run <game exe> --console series-x|series-s --execute`.

Rows marked **pending** are switches other branches are adding to the runtime now. An older
runtime ignores them.

## Native pre-build (`src/prebuild.rs`)

These are the exact commands, run from the runtime's source root with the run's environment.
`VICTORY_PREBUILT_ONLY` and `VICTORY_PIPELINE_BOOK` are left out.

1. `victory.exe shaders <game dir>`: translates every shader found in the dump into the shader cache. This is what `victory shaders` does with the configured `game_dir` when no path is given.
2. `victory.exe warm --all` when `victory warm --help` lists `--all`, otherwise `victory.exe warm --used`: compiles the host pipelines into the driver's cache.
3. `victory.exe verify-store`, when `victory --help` lists it: reports coverage (shaders translated against total, pipelines prebuilt against known). The figures are parsed generically from `A of B` or `A/B` lines and `%`. Exit code 0 means complete.

Support is probed from `--help` once per runtime hash, so older runtime builds still work: they run
`--used` and skip verify.

Progress is parsed from the runtime's output:

- **Shaders:** `N shaders in the cache, S s` is printed every 1000. The total is estimated from the last run, about 26,000 at first. The final line is `N shaders in the cache, F do not translate, S s`.
- **Warm:** `K pipelines known, … ; T to make, J processes`, then `C of T, S s`, then `M made in …`.

**Gate.** Launch is blocked until the store is complete for the current store key: the runtime exe's
BLAKE3, the GPU driver version, the adapter, the cache folder, the game exe, and the
shader-affecting switches (`VICTORY_PORT_*`, `SHADER_*`, `HOST_*`, `WAVE_*`, `RDNA*`, the adapter), and the console
profile when it is Series S. Translations and pipelines do not depend on the console, but each profile's runs draw
pipelines the other's never did (the book they write down), and the pre-build runs with the chosen profile's
environment. So switching profiles is a store change ("the console profile changed (series-x -> series-s)"), and each
profile keeps its own record. Series X keys leave the field out, so records made before it keep their ids.
A change of any of these is shown as the reason, for example "the GPU driver changed (a -> b)".
"I know, launch anyway" under Pre-build & safety overrides the gate for the session, and `--force` overrides
it on the CLI.

**Resume.** Both runtime commands go on where they stopped. Steps that finished for the current key
are skipped, and "Rebuild all" runs everything again. Cancel ends the whole process tree through a
job object: `warm` starts worker processes, and the job is also killed if the launcher exits. A
launched game is not tied to the launcher.

## Add-ons (external, injected): AMD-NR (`src/addon.rs`)

**AMD-NR (OptiScaler fork, github.com/3zwr1/AMD-NR---OptiScaler)** is an optional add-on. It is
off by default.

- **Not native.** AMD-NR is injection-based: OptiScaler is loaded into the process as a proxy DLL. It is experimental and may not work under VIctory at all.
- **Your own download.** You download and extract it yourself and point the launcher at that folder. The launcher never downloads it, and none of its files are in this repository. The folder is validated for `OptiScaler.dll`, and the other files found there are listed.
- **Its own terms.** AMD-NR's name, logo and launcher belong to their authors under their own terms. The launcher only refers to it by name and shows no logo.
- **Isolated run folder.** At launch with the add-on on, the runtime's own `target` folder is never touched. The launcher assembles `%LOCALAPPDATA%\VictoryX\addon-run\`:
  - a copy of `victory.exe`, refreshed when the source exe's BLAKE3 changes;
  - the AMD-NR folder's contents, with `OptiScaler.dll` renamed to the proxy name.
  
  The launcher then starts that copy with the usual working directory and environment. Files from an earlier assembly are removed first, so changing the proxy name leaves no stale DLL.
- **Proxy name.** `dxgi.dll` by default, or `winmm.dll`, `version.dll`, `dbghelp.dll`, `winhttp.dll` or `wininet.dll`. Names listed under `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\KnownDLLs` are not offered, because a KnownDLL always loads from System32.
- **Frame generation.** While the add-on is on, `VICTORY_FSR_FG` is forced off and the reason is shown: AMD-NR brings its own frame generation, and the two would fight over the swap chain. Native FSR upscaling stays as set.
- **Turning it off** launches the normal exe again. "Clean add-on folder" deletes the run folder.

## Look

The palette is the in-game overlay's (`runtime/crates/victory-gpu/src/host/panel.rs`): background
18,20,25, label blue 108,178,252, green 138,236,72, yellow, orange and red as there. Headings are
monospace. The layout is dark and compact.

## Tests

`cargo test` covers:

- GPU family, iGPU and adapter selection.
- V-Cache detection on the 9950X3D layout.
- Profiles for the owner's PC, the owner's PC forced to Series S, and RDNA 3, Safe and toggle variations.
- Synthetic low-end PCs: RX 6600 8 GB with 16 GB of RAM and 6 cores, RTX 3060 12 GB with 16 and 32 GB, Arc A750, RTX 2080 Ti and TITAN RTX (older generation), and translator counts by cores.
- Store keys: a profile switch is a store change, and Series X key ids are unchanged.
- The `--console` and `--cache-dir` overrides.
- Every table name existing in the runtime sources.
- `--help` capability probing.
- Progress parsing for shaders, warm and verify.
- Store-key staleness.
- Child processes: env clearing, line streaming, exit code, cancel of the tree.
- The full pre-build runner against a stand-in runtime script (chaining, `state.json`, skip on resume, rebuild).
- AMD-NR add-on:
  - folder validation;
  - run-folder assembly (proxy rename, runtime refreshed on a hash change, the old proxy removed, refusals, the runtime's folder untouched, cleaning);
  - the KnownDLLs filter, both synthetic and against this PC's registry;
  - frame generation forced off and the copy launched in the profile.
