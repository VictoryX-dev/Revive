# VictoryX Launcher

`victoryx.exe` is a Windows desktop launcher for the VictoryX runtime in `../runtime`, which the package
ships as `victory.exe` beside it. It detects the PC's hardware, builds the environment and command line
for a run the way the reference launcher (`bin\launch.ps1`) does, edits the game's settings files, imports
saves and the pipeline cache of an existing earlier install, and starts the game with live logging.

The launcher contains no game files and nothing derived from them (see `../CONTRIBUTING.md`
and `../docs/DEVELOPMENT.md`). Every path it uses points to your own files outside this
repository. It is its own Cargo workspace and is not a member of `runtime/`'s workspace, but it
compiles one runtime source file into itself: `runtime/crates/vx-game/src/settings.rs`, the
runtime's table of game settings (it has no dependencies), so the runtime sources must be beside it.

## Build

```powershell
cd launcher
cargo build --release      # target\release\victoryx.exe
cargo test --release
```

The launcher uses Rust 2024 edition, eframe/egui 0.37 (glow renderer), `windows` 0.62 and `rfd`.

## Use

| Command | What it does |
|---|---|
| `victoryx.exe` | Opens the window. |
| `victoryx.exe --print-profile` | Prints the detected hardware, the paths and their checks, each decision, the environment and the command. |
| `victoryx.exe --launch` | Starts the game with the plan, streams its output and returns its exit code. |
| `--console auto\|series-x\|series-s`, `--cache-dir <folder>` | With the two above: that console or that `VICTORYX_CACHE_DIR` instead of the saved ones, not saved. |

Files under `%LOCALAPPDATA%\VictoryX\`:

| File | What it holds |
|---|---|
| `launcher.toml` | Your settings, saved as you change them. Paths you leave empty are discovered. Keys of the earlier VictoryX runtime's launcher are ignored. |
| `state.json` | The launch count and the runtime's `--version`, asked once per build. |
| `logs\run-*.log` | Every run's command line, environment and output, plus its exit code. |
| `game\data\` | `VICTORYX_DATA_DIR`: the game's saves, storage and settings (`7952987A\settings.ini`, `menu_style.ini`). |
| `game\cache\` | `VICTORYX_CACHE_DIR`: the runtime's shaders and pipelines. Earlier VictoryX stores (`cache\`) are left alone. |

## What a run gets

Every inherited `VICTORYX_*` is cleared, then:

| Variable | Value | When |
|---|---|---|
| `VICTORYX_CACHE_DIR`, `VICTORYX_DATA_DIR` | the folders above (or yours) | always |
| `VICTORYX_FRAME_RATE` | `60` (30, 40, 120, 240) | unless the frame-rate cap is left to the game menu |
| `VICTORYX_DLSS_PATH` | `dlss\` beside `victory.exe` | when it is there |
| `VICTORYX_FSR_PATH` | `fidelityfx\` beside `victory.exe`, else `fsr\` | when it is there |
| `VICTORYX_DS_TRIGGERS` | `1` (`0`) | unless left to the game menu |
| `VICTORYX_PROMPTS` | `auto` (`xbox`, `playstation`, `keys`) | unless left to the game menu |
| `VICTORYX_TRAINER` | `1` | on by default |
| `VICTORYX_PERF_OVERLAY`, `VICTORYX_DISPLAY_MODE` | your choice | left to the game menu by default |
| `VICTORYX_LOG` | your filter | when set |

and the command, run from `victory.exe`'s folder:

```
victory.exe run <game exe> --execute [--console series-x|series-s] [--stream-budget MB] -- -skipToIIS
```

The defaults are exactly what the reference launch.ps1 sets. `VICTORYX_SKIP_INTRO` and `VICTORYX_NO_MODS` are never
set: runs with them and without the launcher's variables froze the card after the world loaded. Your
test switches (Launch page) are added last and win.

- **Console, auto:** the console chosen in the game menu (F10) when there is one (nothing is passed and
  the runtime reads it), else Series S (`--console series-s`) on a card under 12 GB (DXGI reports 11.9 GB
  for a 12 GB card) and Series X (the runtime's default, nothing passed) on a larger one.
- **Stream budget, auto:** the game menu's start option when set, else from the card's memory where it is
  below the console's own (6236 MB as Series X, 3977 as Series S): Series X 3000 MB on a 12 GB card;
  2500 on 10 GB, 2000 on 8 GB, 1500 below.

The `SWITCHES` table in `src/profile.rs` holds one row per variable; a test fails if a name is not
quoted in `runtime/{crates,apps}/**/*.rs`.

## Pages

- **Launch:** the launch button and the state at a glance (the cache, the paths, what the profile comes
  to, warnings, the game's output); the Play card (console, stream budget, frame-rate cap, intro,
  window, performance panel, button prompts, DualSense, trainer); test switches; Paths (game exe, the
  runtime, FidelityFX, DLSS on NVIDIA cards, data and cache folders); Diagnostics (`VICTORYX_LOG`); on the
  right the system, the variables and the command.
- **Game settings:** every option of the runtime's settings file in its pages, Picture and Untested,
  with its choices, help and when it takes effect, and the menu's Start options (`menu_style.ini`).
  Both files are written the way the F10 menu writes them, keeping comments and unknown keys; changes
  are saved with Save or at the next launch, not while the game runs. A launch writes `style = new`
  (the VictoryX look of the F10 menu) when the file has no style.
- **First start:** the runtime compiles every pipeline at its first start and holds input until done (7-15
  minutes on an empty cache, again after a driver or runtime update). The page imports the cache and
  the saves and settings of an existing earlier install.
- **Hardware** and **Contact**.

On the first run, when the data folder has no saves, the launcher offers to import an earlier install's
`data\7952987A\{saves,storage,settings.ini,menu_style.ini}`, its `controls.ini` (beside `victory.exe`)
and optionally its `cache\`. VictoryX and ReVIctory folders are not offered.

## Hardware detection (`src/hw.rs`)

DXGI adapters (dedicated VRAM, vendor and device id, driver version, the high-performance rank), the
CPU's cores and caches, RAM and the primary monitor. The discrete card with the most memory is the one
the plan goes by.

## Look

The in-game settings menu's (F10, `runtime/crates/vx-hle/src/settings/look.rs`). The window's
ground is the menu's gradient (24,24,31 at the top left, 52,18,24 at the top right, 13,13,17 below);
text is white (242,242,246), what is secondary grey (150,152,164); the mark's red (226,18,36) marks
accents, what is on and the red buttons; the row under the pointer is the menu's white-to-grey
gradient (to 168,170,182) with dark letters. No blue. The title, tabs (the menu's slanted strip),
headings, buttons and the foot's key hints are Bahnschrift SemiBold Condensed, the text is Verdana:
both are read from Windows' Fonts folder at start (VictoryX ships neither), and the bundled egui
fonts stand in without them. State keeps the overlay's green, yellow, orange and red.

`victoryx.exe --screenshot <png> [--tab launch|settings|first-start|hardware|contact]
[--dialog guide|import|combo|message] [--size WxH]` (not in the usage) opens the window on that page
without the first-run dialogs, saves a picture of it and exits: for checking the look.
