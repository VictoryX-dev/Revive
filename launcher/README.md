# Project ReVIve launcher

> **Which launcher ships:** release packages (the `.zip` and the `.msi`) ship the web-UI launcher, `launcher-web/` (Tauri 2 + WebView2), as `revive.exe`. It compiles this crate's logic modules (`src/*.rs`) through `#[path]`, so one logic serves both. This egui launcher stays in the source as a fallback: CI builds and tests it, packages do not ship it. Its window and the pages described below are the fallback's.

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

## Data layout (`%LOCALAPPDATA%\ReVIve\`, isolated from other forks)

| Path | Contents |
| :--- | :--- |
| `launcher.toml` | Saved launcher preferences (auto-saved on change; missing paths are auto-discovered). |
| `state.json` | Launch count and cached runtime `--version` checks. |
| `logs\run-*.log` | Per-run command line, environment, live output, and exit code. |
| `backups\` | Automatic pre-launch and manual save backups (`saves-<UTC stamp>-<why>`). |
| `mods\` | `.dll` / `.asi` mods managed by the launcher's Mods page (isolated from legacy forks unless `REVIVE_LEGACY_MODS=1`). |
| `sdk\` | Fallback install folders (`sdk\{dlss,xess,fidelityfx,ags,dxc}`) for one-click SHA-256-verified vendor SDKs and pinned DXC `1.8.2502`. |
| `data\` | `REVIVE_DATA_DIR`: saves, storage, ReVIve-stamped `settings.ini` (`; Project ReVIve settings (schema = 1)`), and `menu_style.ini`. |
| `cache\` | `REVIVE_CACHE_DIR`: compiled shaders, packed LZ4 pipeline blobs (`VICBLOB2`), and optional AOT DXC shader pack (`shader-pack.bin` / `VICPACK1`). |

On first startup, ReVIve performs a safe one-time migration from `%LOCALAPPDATA%\VictoryX`: moving any ReVIve-only `VictoryX\game\revive-cache` to `ReVIve\cache` (never touching shared `VictoryX\game\cache`), upgrading `VictoryX\launcher.toml` (`VICTORYX_*` variables upgraded to `REVIVE_*`, legacy `VictoryX` data/cache overrides cleared), copying game saves (`saves\` and `storage\`) without bringing over foreign `settings.ini` overrides, and backing up any unstamped copied `settings.ini` once to `settings.before-revive.bak` before cleaning it to console parity for the active GPU.

## Pages

Around every page: the sidebar (the six pages with their number keys 1-6, a notice while the first start is ahead, and a status panel with the runtime, the launcher and the update), the top bar (**search every setting**, Ctrl+K; Help; **Install update** when there is one), and the launch bar at the foot (what the game starts with, unsaved changes with Save, and the big **PLAY** button, F5; **CLOSE GAME** while it runs).

- **Play:** The state at a glance, the three first-run steps until they are done (find your game, **Detect settings** for this PC, play), three figures read from the run logs (time played, last played and how it ended, pipelines), **Set up for this PC** (with why: what was found and what it led to), and the launch options (console, frame-rate cap, window, **Desktop shortcut** that starts the game without the launcher).
- **Warm-up:** Whether the pipelines are built (the cache's files and size), what the warm-up does, and, folded, **Rebuild pipelines** and importing a cache from an earlier install.
- **Mods:** The built-in options (the ReVIve look of the F10 menu, controller support in mod menus, the RTX 30 frame generation unlock) and the `.dll`/`.asi` mods the runtime loads from its `mods` folders: turn each on or off (renamed to `.off`), add one (button or drop on the window; it goes to `%LOCALAPPDATA%\ReVIve\mods`).
- **Settings:** The **Quality** and **Performance** profiles (the recommended one tagged), then one category at a time (Display, Upscaling & frames, World & detail, Performance, Performance overlay with the HUD's preview, Controls, In-game menu, Launcher) with how many settings differ from the defaults; rarely used options behind **More options**. Each row says in one line what it does and costs, marks changes from the default and what applies at the next start, and offers the value recommended for this PC. **Export** / **Import** (one TOML file: the launcher's choices and the game's two settings files, not this PC's paths), **Reset all** (asks first), Revert and Save. Preserves comments and unknown keys in `settings.ini` and `menu_style.ini`.
  - In **Performance → More options**, **Skip empty mesh draws** defaults to **Auto**. On any compatible GPU, **Auto** and **All** check every eligible mesh draw. **Heap only** limits checks to the graphics heap. If performance drops, choose **Off** to restore the original behavior. This setting works independently of native TAA, upscaling and frame generation.
  - In **Upscaling & frames → More options**, **Native 1440p TAA** is optional. Select Series X, 2560×1440 and Upscaler Off, and leave temporal anti-aliasing at default or enabled. The runtime skips incompatible saved choices and logs the reason. Both controls share their saved values with F10 and take effect on restart.
- **Tools:** **Fix problems** (symptom-based fixes and expert overrides), **Crashes & logs** (the last crash with the fix that often helps and **Make a crash report**, the runs with their logs, filtered by text and level, **Zip logs for a report** with your Windows user and computer names scrubbed), **Saves** (the save files, and backups taken before every start from the launcher, the newest ten kept, with **Restore** that asks first and backs up the saves it replaces), **This PC** (hardware, the page file with a button to Windows' own settings, the Desktop shortcut, the launcher's decisions), **Advanced** (paths, test switches, diagnostics, variables and the command).
- **Help & about:** Versions and **Check for updates**, release notes, keyboard shortcuts, getting started with the walkthrough, and the community links.

## Self-updates (`src/update.rs`)

On startup, the launcher queries the GitHub Releases API for `VictoryX-dev/Revive` over Windows WinHTTP (honouring system proxy and certificates). It finds the newest published release containing a non-diagnostic **`ReVIve-AMD-…-<commit>.msi`** asset (or, from releases before the rename, **`VictoryX-AMD-…-<commit>.msi`**; ReVIve's is preferred when a release has both) and compares `<commit>` against its embedded `REVIVE_COMMIT`:

1. When a newer build exists, **UPDATE TO …** appears at the bottom of the sidebar.
2. Clicking it downloads the `.msi` into `%TEMP%\ReVIve-update\`, verifies the downloaded size, spawns a hidden detached helper (`Wait-Process` → `msiexec.exe /i "<msi>" /qb INSTALLFOLDER="<launcher_dir>"` → relaunch `revive.exe`, or `victoryx.exe` after an older Setup), and closes the launcher cleanly.
3. Settings, saves, and pipeline caches in `%LOCALAPPDATA%\ReVIve` are untouched.
4. Desktop shortcuts a VictoryX launcher made (`victoryx.exe --play`) whose `victoryx.exe` an update removed are pointed at `revive.exe` at the next start (`VictoryX Game.lnk` becomes `ReVIve Game.lnk`).

## What a run gets (`src/profile.rs`)

Every inherited `REVIVE_*` and legacy `VICTORYX_*` environment variable is cleared before applying the `SWITCHES` table (unit-tested to verify every switch name exists in `runtime/`), active Fix Problems toggles, and user extra variables (which take precedence):

| Variable | Default / behaviour |
| :--- | :--- |
| `REVIVE_CACHE_DIR`, `REVIVE_DATA_DIR` | `%LOCALAPPDATA%\ReVIve\{cache,data}` (or custom folder) |
| `REVIVE_FRAME_RATE` | `60` by default (`30`, `40`, `120`, `240`, or unset to leave to F10) |
| `REVIVE_FSR_PATH` / `REVIVE_DLSS_PATH` / `REVIVE_XESS_PATH` | `fidelityfx\` / `dlss\` / `xess\` beside `revive-runtime.exe` (or `%LOCALAPPDATA%\ReVIve\sdk\…`) when present |
| `REVIVE_DS_TRIGGERS` | `1` by default (`0` or left to F10) |
| `REVIVE_PROMPTS` | `auto` (`xbox`, `playstation`, `keys`, or left to F10) |
| `REVIVE_TRAINER` | `1` by default |
| `REVIVE_THEME` | The launcher's theme, for the in-game menus (unset with ReVIve Red) |
| `REVIVE_PERF_OVERLAY`, `REVIVE_DISPLAY_MODE`, `REVIVE_LOG` | Applied when chosen |

Command line (run with working directory set to `revive-runtime.exe`'s folder):

```text
revive-runtime.exe run <game exe> --execute [--console series-x|series-s] [--stream-budget MB] -- [-skipToIIS]
```

`REVIVE_SKIP_INTRO` and `REVIVE_NO_MODS` are intentionally never set by the launcher.

## Visual design (`src/theme.rs`)

Project ReVIve's black, red (`#FF1A27`, the emblem's red), and white aesthetic: near-black window ground (`#0B0B0C`), square dark panels (the Play page's cards with their top right corner cut), `Bahnschrift` (from Windows Fonts when available) for the word mark and its tagline, `Impact` only for PLAY, crisp `Segoe UI` / `Segoe UI Semibold` headings, body and controls, slanted accents at the emblem's angle (the chosen choice of a segmented control, badges, primary buttons), line icons drawn by the launcher itself, a picture behind the window (`assets/launcher-background.jpg`, built in) under "liquid glass" panels (its blurred copy under a dark tint, a light edge and top sheen; egui has no backdrop blur, so the blur is made once at the start; Settings > Launcher & look > Plain background turns it off), the brand banner (`assets/revive-banner.png`, built in: the emblem and `REVIVE` with its middle V and I in red, scaled with Lanczos to the exact pixels it covers) at the top of the sidebar, the text word mark only if it cannot be decoded, and the overlay's green/yellow/orange/red status palette. Narrow windows scale cleanly instead of collapsing layout.
