# Project ReVIve launcher

`revive.exe` is the Windows desktop launcher for the ReVIve runtime in `../runtime` (shipped beside it as `revive-runtime.exe`; a folder with the earlier `victory.exe` still works). It detects the PC's hardware, builds the run's environment and command line, edits the game's settings and menu files, imports saves and pipeline caches from earlier installs, checks GitHub Releases for `.msi` updates, and launches/stops the game with live logging.

The launcher contains no game files and nothing derived from them (see [CONTRIBUTING.md](../CONTRIBUTING.md) and [docs/DEVELOPMENT.md](../docs/DEVELOPMENT.md)). It is its own Cargo workspace (`[workspace]` in `launcher/Cargo.toml`) so its GUI dependencies (`eframe`/`egui`) stay out of `runtime/`. It compiles one runtime file into itself (`runtime/crates/vx-game/src/settings.rs`, the table of game settings), so build it from a full checkout.

## Build and test

```powershell
cd launcher
cargo build --release --locked   # target\release\revive.exe (the crate keeps its name, victoryx)
cargo test --locked
```

Built with Rust 2024 edition, `eframe`/`egui` 0.37 (glow renderer), `windows` 0.62, `rfd`, and static CRT (`+crt-static` in `.cargo/config.toml`). Its executable icon is generated at compile time by `build.rs` (through `src/mark.rs`) from the ReVIve emblem's bitmap in `../assets/raw/revive-logo-256.rgba`: a near-black rounded tile with a thin red edge and the emblem on it. The window draws the same emblem, box-filtered to the exact pixels it covers.

## CLI commands

| Command | What it does |
| :--- | :--- |
| `revive.exe` | Opens the desktop launcher window. |
| `revive.exe --play` | Launches the game directly with the saved settings (detached, no launcher window) and exits immediately. Used by Desktop shortcuts. |
| `revive.exe --print-profile` | Prints detected hardware, resolved paths, profile decisions, environment variables, and command line. |
| `revive.exe --launch` | Launches the game headless with the resolved plan, streams output, and returns its exit code. |
| `--console auto\|series-x\|series-s`, `--cache-dir <folder>` | One-shot overrides for the headless commands above (not saved). |
| `--screenshot <png> [--tab ...] [--dialog ...] [--size WxH]` | Renders a specific page/dialog off-screen and saves a PNG for visual checks. |

## Data layout (`%LOCALAPPDATA%\VictoryX\`, which keeps its earlier name so that an update finds everything)

| Path | Contents |
| :--- | :--- |
| `launcher.toml` | Saved launcher preferences (auto-saved on change; missing paths are auto-discovered). |
| `state.json` | Launch count and cached runtime `--version` checks. |
| `logs\run-*.log` | Per-run command line, environment, live output, and exit code. |
| `game\data\` | `VICTORYX_DATA_DIR`: saves, storage, `settings.ini`, and `menu_style.ini`. |
| `game\cache\` | `VICTORYX_CACHE_DIR`: compiled shaders and packed LZ4 pipeline blobs. |

## Pages

- **Play:** Opens on your game's poster (read from your local game folder) with a large **PLAY GAME** button (switches to **CLOSE GAME** while the game is running), quick-start status chips, one-click **★ Best preset**, **Recommended for my PC**, quick settings, **Create desktop shortcut** (creates a Desktop `.lnk` that starts the game directly without opening the launcher), status/diagnostics, and machine summary cards.
- **Game Settings:** Every runtime setting (Picture, Untested, F10 Start options, and the F9 Performance HUD: preset, custom widget list, position with a draggable preview, size and look) with choices, help text, apply timing, and hardware-aware filtering (hiding other GPU vendors' options and keeping upscaler/frame-generation selections consistent). Preserves comments and unknown keys in `settings.ini` and `menu_style.ini`.
- **Fix Problems:** Symptom-based toggles (driving stutters, Intel E-core stutter, cutscene crashes with frame generation, device-removed crashes), expert overrides, reset, and **Zip logs for a report** (bundles newest run logs and settings with your Windows user and computer names scrubbed).
- **First Start:** Explains the one-time pipeline warm-up, imports saves/settings/caches from earlier installs, and offers **Rebuild pipelines**.
- **Your PC:** Detected DXGI GPUs (VRAM, vendor/family, driver), CPU topology (including X3D V-Cache CCD detection), RAM, page file, and primary monitor.
- **Advanced:** Resolved environment table, raw `VICTORYX_*` extra switch editor, path overrides, and diagnostics log filter.
- **Help:** Walkthrough re-entry, update channel links, and build details.

## Self-updates (`src/update.rs`)

On startup, the launcher queries the GitHub Releases API for `VictoryX-dev/VictoryX` (the repository keeps its earlier name) over Windows WinHTTP (honouring system proxy and certificates). It finds the newest published release containing a non-diagnostic **`ReVIve-AMD-…-<commit>.msi`** asset (or, from releases before the rename, **`VictoryX-AMD-…-<commit>.msi`**; ReVIve's is preferred when a release has both) and compares `<commit>` against its embedded `VICTORYX_COMMIT`:

1. When a newer build exists, **UPDATE TO …** appears at the bottom of the sidebar.
2. Clicking it downloads the `.msi` into `%TEMP%\ReVIve-update\`, verifies the downloaded size, spawns a hidden detached helper (`Wait-Process` → `msiexec.exe /i "<msi>" /qb INSTALLFOLDER="<launcher_dir>"` → relaunch `revive.exe`, or `victoryx.exe` after an older Setup), and closes the launcher cleanly.
3. Settings, saves, and pipeline caches in `%LOCALAPPDATA%\VictoryX` are untouched.
4. Desktop shortcuts a VictoryX launcher made (`victoryx.exe --play`) whose `victoryx.exe` an update removed are pointed at `revive.exe` at the next start (`VictoryX Game.lnk` becomes `ReVIve Game.lnk`).

## What a run gets (`src/profile.rs`)

Every inherited `VICTORYX_*` environment variable is cleared before applying the `SWITCHES` table (unit-tested to verify every switch name exists in `runtime/`), active Fix Problems toggles, and user extra variables (which take precedence):

| Variable | Default / behaviour |
| :--- | :--- |
| `VICTORYX_CACHE_DIR`, `VICTORYX_DATA_DIR` | `%LOCALAPPDATA%\VictoryX\game\{cache,data}` (or custom folder) |
| `VICTORYX_WARM_FROM_BLOBS` | Always `1` (warms all pipelines at the menu so none compile in play) |
| `VICTORYX_FRAME_RATE` | `60` by default (`30`, `40`, `120`, `240`, or unset to leave to F10) |
| `VICTORYX_FSR_PATH` / `VICTORYX_DLSS_PATH` | `fidelityfx\` / `dlss\` beside `revive-runtime.exe` when present |
| `VICTORYX_DS_TRIGGERS` | `1` by default (`0` or left to F10) |
| `VICTORYX_PROMPTS` | `auto` (`xbox`, `playstation`, `keys`, or left to F10) |
| `VICTORYX_TRAINER` | `1` by default |
| `VICTORYX_PERF_OVERLAY`, `VICTORYX_DISPLAY_MODE`, `VICTORYX_LOG` | Applied when chosen |

Command line (run with working directory set to `revive-runtime.exe`'s folder):

```text
revive-runtime.exe run <game exe> --execute [--console series-x|series-s] [--stream-budget MB] -- [-skipToIIS]
```

`VICTORYX_SKIP_INTRO` and `VICTORYX_NO_MODS` are intentionally never set by the launcher.

## Visual design (`src/theme.rs`)

Project ReVIve's black, red (`#FF1A27`, the emblem's red), and white aesthetic: near-black window ground (`#0B0B0C`), solid dark panels, condensed uppercase display headings (`Impact` from Windows Fonts when available), crisp `Segoe UI` / `Segoe UI Semibold` body and controls, the ReVIve emblem with the `REVIVE` word mark (its middle V and I in red) at the top of the sidebar, diagonal slash accents matching the emblem's angle, and the overlay's green/yellow/orange/red status palette. Narrow windows scale cleanly instead of collapsing layout.
