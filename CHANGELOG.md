<div align="center">

# Changelog

![Format](https://img.shields.io/badge/Format-Keep%20a%20Changelog-FF1A27?style=for-the-badge)
![Status](https://img.shields.io/badge/Status-Experimental-F59E0B?style=for-the-badge)

</div>

All notable milestones in Project ReVIve (formerly VictoryX) are documented in this file.

This changelog follows the spirit of [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and groups development history by engineering milestone. Every measurement is explicitly labelled as **confirmed in gameplay** or **synthetic fixture / experimental (unmeasured in gameplay)**.

---

## [Unreleased]

### Added
- **Community runtime & launcher rollup (GPL-3.0-or-later ports, credited in `CREDITS.md`):**
  - **Adaptive blocking-flip frame pacing (`framepace.rs`, `VICTORYX_FRAME_PACING`):** Ported from VODKA v0.9.0 with a `1500 µs` `PRECISE_WAKE` spin tail (releasing `PRESENTING` lock during spin) for smoother 1% lows and frame pacing.
  - **Night-window lighting & globe model hook (`nightlight.rs`, `globes.rs`, `window_rooms.rs`, `VICTORYX_NIGHT_LIGHTING`, `VICTORYX_WINDOW_FENCE`):** Ported from `crsN/crsn-nightlight-fix` and VODKA #4360 for retail `1.0.2.1` night-window occupancy updates, depth-pyramid culling protection, and stable near-range globe distance.
  - **PS5 Pro preset (`launcher/src/recommend.rs`, `launcher-web`):** Vendor-aware high visual preset on the Series X 6,236 MiB texture pool (AMD FSR Quality / Anti-Lag 2 off; NVIDIA DLSS Quality / Reflex on; `0.2` sharpening; `rt_directional_shadows = default`).
  - **Intel/x86-64-v3 CPU & scheduling wins:** SSE4a `insertq` -> SSE2 thunk patching (`VICTORYX_PATCH_INSERTQ`), parallel 32-slot descriptor heap pass off EcoQoS (`VICTORYX_PARALLEL_HEAP_PASS`), hybrid-CPU worker topology (`#4905`), AVX2 texture detiling / DSP convolution (`VICTORYX_INTEL_SIMD`), decoded instruction caching (`VICTORYX_INSN_CACHE`), and 64-way cache-line-aligned sharded texture tables (`VICTORYX_SHARDED_TEX_TABLES`).
  - **TDR cache hygiene (`VICTORYX_CACHE_PURGE_AFTER_TDR`):** Purges recently written (<= 180 s) pipeline blobs and `pack-v1.bin` after a GPU device removal so corrupt driver blobs are not reloaded.
- **ReVIve is now Project ReVIve.** New name, logo (the ReVIve emblem) and look everywhere the user sees the product: the launcher is `revive.exe`, the runtime `revive-runtime.exe` (`--version`: `revive-runtime …`), packages are `ReVIve-AMD-….msi` / `.zip`, the installer is "Project ReVIve" with "ReVIve" shortcuts in `%LOCALAPPDATA%\Programs\ReVIve`, and the F10 menu, the F9 HUD and the pipeline progress panel carry the emblem and the REVIVE wordmark; the brand red is now `#FF1A27`. Kept for compatibility: saves, settings and the shader cache stay in `%LOCALAPPDATA%\VictoryX`, every `VICTORYX_*` switch keeps its name, the launcher still finds a `revive-runtime.exe` beside it, and the `.msi` keeps its upgrade code, so installing it upgrades an installed ReVIve in place and removes the old shortcuts. The GitHub repository and the Telegram channel keep their addresses for now.
- **Redesigned performance HUD (F9).** The small and medium performance panels are replaced by one HUD you can set up: **presets** `minimal` (FPS only), `compact` (FPS, frame time and 1% low in one row), `standard` (default: key metrics and a frame-time graph), `detailed` (everything), `benchmark` (FPS, 1%/0.1% lows, min/avg/max and the graph) and `custom` (your own list and order of 19 widgets: FPS, frame time, 1%/0.1% low and longest frame, min/avg/max, frame-time graph, hitches per minute, frame pacing, GPU load and time, CPU load and submit time, VRAM use/target/budget, VRAM by pool, RAM/commit, upscaler and mode, frame generation, render → output resolution, pipeline compiles, memory copied per frame, clock). **F9** shows and hides it, **Shift+F9** goes to the next preset. **Placement:** nine anchors (corners, edges, centre) with an X/Y offset, 50–200% size, bar (across) or panel (down) layout. **Look:** r6’s performance panel made sharper: near-black ground with a thin border and the red slash, the ReVIve emblem and the REVIVE wordmark over a red rule, the frame rate large with a red “fps”, a bar per frame (slow frames red, hitches marked) over a faint target line, grey labels and white tabular figures in aligned columns, a stacked VRAM bar and a bar under each memory pool. Mostly monochrome: amber when a figure is near the warning, red only when it is bad. Figures are smoothed between refreshes, memory shows its change over the last minute, rows that do not apply are left out, and warnings (VRAM near budget, pipelines compiling, low 1%) appear as header badges. Opacity, corner radius, accent bar and colour (named or `#RRGGBB`) and target and warning rates are adjustable; themes ReVIve red, graphite mono, high contrast, text only, wine and brown recolour the same layout. Options are `hud_*` keys in `menu_style.ini`: the F10 menu (HUD and stats) changes them live, the launcher's Game settings → **Performance HUD** page edits all of them (with a draggable preview and the custom widget editor), and `revive-runtime run` passes them to the runtime as `VICTORYX_HUD`. r6's `panel_corner` / `panel_scale` / `panel_opacity` / `panel_color` keys and `VICTORYX_PANEL_*` variables are still read and carried over; `VICTORYX_PERF_OVERLAY=mini` shows the compact preset and also takes a preset's name. The HUD reads only counts the layer already keeps (no GPU readbacks or queries); hidden it costs a present one atomic load, shown a lock and a store per frame, and it is painted on a thread of its own at 1–10 Hz (4 by default). Keys and defaults: `runtime/docs/environment-variables.md`, Performance HUD.
- **Standard Windows Installer (`.msi`):** Replaced the custom self-extracting `ReVIve-…-Setup.exe` with a native WiX Toolset v5 Windows Installer (`ReVIve-AMD-….msi`, `packaging/msi/`). Installs per-user into `%LOCALAPPDATA%\Programs\ReVIve` (or a chosen folder) with no administrator rights, creates Desktop and Start Menu shortcuts, integrates cleanly with Windows Apps & Features, supports standard `msiexec` CLI/silent installs and cross-channel in-place upgrades, and preserves `%LOCALAPPDATA%\VictoryX` user data. The launcher's Update button now downloads and installs `.msi` releases via `msiexec /i … /qb`.
- **Automatic GitHub development pre-releases (`#46`):** `.github/workflows/release.yml` fetches pinned DXC 1.8.2502 alongside AMD FidelityFX SDK 2.4.0, Microsoft D3D12 Agility SDK 1.620.2, and SDL3 3.4.22 (all SHA-256 verified against `packaging/third-party.txt`), compiles the replacement shaders, and publishes `dev-…` releases automatically after CI passes on `main`.

### Fixed
- **Sun-tile unpromoted compute guard across all GPU vendors (VODKA #2571):** Removed the `host_nvidia` gate on `sun_tile_lean_compute_guard` (`2f03a2df10503cef`, `9991e29feaa26e3e`) in `vx-gpu/src/pipeline/host.rs` so AMD and Intel build both 16×16 sun-tile compute shaders with unpromoted bindings too. Unit-tested (`sun_tile_compute_guard_and_retry_lean_rules`); gameplay validation pending next launch.
- **Lighting split sync & shadow pipeline waits:** Defaulted `VICTORYX_LIGHTING_3WAY_SYNC` to `past46` in `subrender.rs` (matching VODKA/Bandaid), preserved mirror filter weights across split lighting passes, and added `VICTORYX_SHADOW_WAIT` (`shadow_container`) so shadow draws wait for their pipeline instead of being skipped while compiling.
- **VRAM stability, alias-pool splitting, and RT slab segregation:** Enabled Tier-2 AMD alias-pool packing with 512 MiB heap splitting (`VICTORYX_ALIAS_HEAP_MAX_MB`, `vodka-rdna` #442) and retired-heap low residency (`VICTORYX_ALIAS_OLD_HEAPS_LOW`), segregated compacted vs transient RT BLAS slabs into fullest-first 2 MiB slabs under 17 GiB (`VICTORYX_RT_COMPACT_SEGREGATE`, `VICTORYX_RT_SLAB_MB`), fixed rehydrate staging-slab backlog under fast streaming, evicted placed textures on pager unmap and last-owner drop (`VICTORYX_PLACED_UNMAP_EVICT`, `VICTORYX_PLACED_DROP_EVICT`), fixed over-target mip eviction, decayed VRAM pressure bounce backoff, and guarded `wcdemand` commit accounting. **Confirmed in gameplay** on RX 9070 XT 16 GB + i9-14900KF + 64 GB DDR4 at 3840×2160 FSR Quality 2× FG (~10.8–11.0 GB VRAM of 12.5 GB budget, 2.5 GB alias pool, ~539 MB RT, 0 crashes, 0 dropped pipelines).
- **Water, shadow, shader & RDNA 4 correctness:** Ported temporal water reflection resolve (`draw/water.rs`) and `6f225b641c5b0708` / `water_transmission.hlsli` from VODKA v0.9.0-rc.4, `VICTORYX_D16_BIAS` (`256×` `DepthBias` scaling for `D16_S8` -> `D24_UNORM_S8_UINT`), guarded committed ray-query triangle getters on hit for RDNA 4, fixed moiré/shimmer (`VICTORYX_SECONDARY_BIAS` off by default, VODKA #3853) and road headlight speckles (#1566), restored far-lamp cube arrays (`VICTORYX_CUBE_ARRAYS`), treated DXIL derivative unary opcodes as lane-dependent, preserved `R32` comparison sampler reduction bits, fixed hair sun-tile shadows regardless of `rt_local_shadows`, corrected phone photo readback pitch, leased depth-plane view slots per recording (`VICTORYX_DEPTH_PLANE_LEASE`), clamped `Weak` `0x26` DualSense trigger vibration amplitude `<= 2`, and guarded rectangle vertex overflow / foreign mod windows.
- **Upstream PR merges & deps:** Merged `#258` (end run on failed card wait), `#259` (report child exit before readers finish, plus `launcher-web` `OutputDone` fix), `#124` (launcher deps), and `#159` (runtime deps: `blake3 1.8.9`, `zlib-rs 0.6.10`, `libdeflate 1.27.1`).
- **The launcher's Update button starts the installer cleanly (`#55`).** When launched by double-click, `FreeConsole()` left stale standard handles that caused Windows to refuse spawning the downloaded installer (`os error 50`). Standard handles are now cleared and the MSI update helper starts with null stdio. From r8, update once with the release's `.msi`.
- **Frame generation is smooth now (`#50`).** Its pictures were shown on the graphics queue, behind the game's next frame, so the game's own picture reached the screen right after the generated one and then nothing for twice as long (about 20 ms and 6–9 ms in turn): motion looked as choppy as without frame generation. The swap chain now presents on a queue of its own, and every picture goes out from there at even steps from when the card made it (about 10 ms each at 2x). The game's thread no longer waits in a present either, which made every other frame of the game's long with frame generation on. Measured on an RX 9070 XT, FSR frame generation 2x, seven-scene benchmark: 1 % lows standing 20 → 28–33 FPS, driving 17 → 26–29, in the city 18 → 37–43. `VICTORYX_PRESENT_QUEUE=0` keeps the old way.

### Changed
- **Performance & cache hygiene:** Defaulted `VICTORYX_COPY_MEMO` on, overlapped copy-queue uploads with `texture_send`, submitted resident copies before `copies_behind_tiles`, coalesced `mips_send` / `texture_drain` executes, skipped registry lock on untracked descriptor teardowns, reused evicted `inflate_cache` buffers for DirectStorage zlib outputs, dropped `CARGO_PKG_VERSION` from `shader_cache::build()` so unrelated version bumps preserve warm caches, and skipped diagnostics-only `texevents::left` lookups in release builds. Synthetic / combined gameplay run above.
- **Shader loop-invariant code motion (LICM) has its own switch.** It used to run with the read-only buffer reads pass (`VICTORYX_SHADER_OPT` bit 64), so it could not be measured on its own. It is now bit 1024, still on by default (the default value is now `1791`; `767` turns LICM off and leaves everything else on, for A/B tests of register use). Its limit of 96 values moved out of each loop now holds over all four clean-up rounds; before, it restarted every round, so up to 384 could leave one loop. A `VICTORYX_SHADER_OPT` value set before this change needs 1024 added to keep LICM. Translations change only for loops that went past 96; the shader cache is rebuilt once because the default value changed. Synthetic / unmeasured in gameplay.
- **Anti-Lag 2 off in the launcher's presets:** **★ Best preset** and **Recommended for my PC** now set Anti-Lag 2 off on AMD cards instead of on (applying either turns it off if an earlier preset turned it on). On the RX 9070 XT it lowered the frame rate and made streaming hitches bigger. It is still available on the Game settings page.
- **GPU hot-path & memory optimizations (`#54`, `#56`, `#57`):** Padded hot atomics, batched draw counters, isolated shared journal reads, borrowed `Memo::find` `Arc`s / deduplicated COM keeps on hot draw/mirror paths, and cached `GetResourceAllocationInfo` by descriptor while removing a redundant `texevents` query.
- **Packed LZ4 pipeline blob cache (`#45`, `#53`):** Cached PSO blobs now use backward-compatible `VICBLOB2` LZ4 compression packed into an append-only data/index container (`vx-gpu/src/pipeline/blobs/pack.rs`), cutting cache disk footprint and warm-up I/O.
- **3-level 64 KiB page-indexed metadata tables (`#49`):** Replaced slower address lookup structures for `watch` and `titleviews` in `vx-gpu` with 3-level 64 KiB page-indexed tables.
- **Windows 11 `IoRing` DirectStorage I/O (`#47`):** Concurrent archive reads in `vx-hle` now use Windows 11 `IoRing` with an `OVERLAPPED` fallback on older Windows builds.
- **Hot-path latency & codegen optimizations (`#36`, `#43`, `#48`):** Enabled `x86-64-v3` (AVX2/FMA/BMI2) baseline and AVX-512BW fast paths, `FxHashMap`, SIMD `XXH3-128` transient checksums, `WaitOnAddress` atomic waits, stack-allocated `SmallVec` range/barrier lists, and texture-streaming burst pacing across `vx-gpu` and `vx-hle`.
- **Faster CI & release pipelines:** Added path-aware PR checks, compiled replacement-shader caching, Rustup toolchain caching, NuGet WiX SDK caching, pinned third-party binary caching, line-table debuginfo for CI test builds, fast dry-run packaging, parallel ThinLTO for releases, and Windows Defender exclusions on ephemeral hosted runners.
- **Red visual identity & documentation overhaul:** Switched repository SVG banner/mark, release-notes template, issue templates, and all documentation badges from purple to ReVIve red (`#E21224`), and refreshed `README.md` and `docs/` to match the current codebase.

---

## [2026.12.08-r8] — Installer and Updates from the Launcher

### Added
- **Installer:** `ReVIve-…-Setup.exe` installs ReVIve for your Windows user into `%LOCALAPPDATA%\Programs\ReVIve` (no administrator rights), with a ReVIve shortcut on the desktop and in the Start menu. Run it again to update in place. ReVIve appears in Windows' Apps list, where Uninstall removes it; your saves, settings and shader cache stay unless you tick them.
- **ReVIve icon** on the launcher, the installer and their shortcuts.
- **Update button:** the launcher asks GitHub for the newest release when it opens. When there is a newer build, **UPDATE TO r…** appears at the foot of the sidebar: one click downloads its installer, ReVIve closes, updates itself in its folder and opens again (settings, saves and cache stay; only the shortcuts you have are refreshed).

---

## [2026.12.08-r7] — Close Game and DualSense Effects with SDL3

### Fixed
- **DualSense adaptive triggers, light bar and haptics** work again in a package that carries `SDL3.dll`. In r6, SDL took over PlayStation pads and ReVIve's own HID reader, which sends those effects, did not start, so the game's trigger effects went nowhere. SDL is now told to leave PlayStation pads to the HID reader; other pads (Switch Pro, 8BitDo, generic gamepads) are still read through SDL.

### Added
- **Close game** in the launcher: while the game runs, PLAY GAME turns into CLOSE GAME. The game is asked to quit as its window's close button does, and ended if it is still running 8 seconds later; a second press ends it at once.

### Changed
- **Faster decompression:** libdeflate for DirectStorage, SGD5, captures and CRC-32 (#34).

---

## [2026.12.08-r6] — Runtime Update, New Launcher and Best Preset

### Changed
- **Runtime updated** with 47 community fixes (loader bounds checks, audio, file paths, DirectStorage, settings files that are not UTF-8, more than one key per direction, an Italian translation, and more); a full shader rebuild once on the first start.
- **Fixes from a community AMD fork:** black in-game phone photos; the game slow for the rest of the session after a respawn or an upscaler change (old render targets kept on the card); RX 6000 crash after the loading screen; the map or interface starved with a lowered stream budget; GPU waits that end the game with the reason at once instead of the 30 s watchdog; HDR brightness read from the HDR display; PlayStation rumble after a pad reconnects.
- **Launcher:** the new start options (DualSense trigger strength, light bar, haptics; the performance panel's size, corner, background and colour).
- **New launcher design** in ReVIve's black, red and white: a sidebar with the pages, and a Play page that opens on a poster of your game (its own splash picture and name, read from your game folder) with a large PLAY GAME, the start at a glance as chips, and three cards: quick settings, status and diagnostics, this machine. A window narrower than the layout zooms out instead of rearranging it.
- **Best preset** (one click on Play): FSR Ultra Quality (DLSS on NVIDIA), sharpening 0.3, no frame generation, Anti-Lag 2 or Reflex. Measured on an RX 9070 XT at 2560×1440 as the best picture and frame rate together: 48.3 fps / 1 % low 31.6 against Quality's 49.8 / 33.2 and Native's 41.3 / 26.3; frame generation lowered the 1 % lows to 19.
- **Recommended for my PC**: upscaler, mode, texture detail and Anti-Lag 2 or Reflex for your card, the console and stream budget on auto; Series S gets medium global illumination (low flickers).
- **Fix problems page:** one fix per symptom (short stutters while driving, stutter on Intel E-cores, a cutscene crash with frame generation, "device removed" crashes), an expert part (heap first lane, wave size, FSR frame generation version), reset, and **Zip logs for a report** (newest run logs and settings, your user and computer names taken out).
- **Warnings** for a page file too small for the game and for cards without mesh shaders; Game settings hides other makers' options (DLSS, Reflex, Anti-Lag 2) and keeps the upscaler and frame generation agreeing. RX 5000 cards are no longer taken for RDNA 2.
- **In-game menu (F10) and performance panels** restyled to match: a flat dark ground, the tab shown over a red bar, the row picked a little lighter; the small FPS panel in grey and red, and the panel colours limited to black, graphite, wine and brown.
- **DualSense and DualShock 4 as controllers:** the package now carries SDL3.dll (3.4.22, zlib licence), which the runtime reads pads through. (In r6 this kept the adaptive triggers and light bar from working; fixed in r7.)
- **Buttons and choices** in Segoe UI Semibold (clearer than the display face at small sizes); **Recommended for my PC** and **Best preset** sink and turn red when pressed, then light up green and say how many settings they changed.

### Changed (Confirmed in benchmarks — reference AMD system)
- **Against 2026.12.07-r5**, same scenes, 3840×2160 FSR Quality, two alternating runs each: **38.4 fps mean against 36.1**, and in driving and flying **1 % lows of 13–25 fps against 8–17** with the longest frames mostly 40–90 ms instead of 100–275 ms. No errors in the logs (r5: one), half the warnings.

### Changed (Confirmed in gameplay — reference AMD system)
- **First start 2.3× faster.** On AMD the pipeline workers are capped at 8 only in play; while the game is held at its menu they use every logical processor (up to 24, and up to 16 on a 32 GB PC). A first start from nothing (about 76,000 pipelines compiled) took **6.4 minutes instead of 14.7** on a 16-thread Ryzen with an RX 9070 XT, with one caught driver-compiler crash in each run and the same frame rate afterwards. `VICTORYX_PRELOAD_THREADS` still overrides the count.

---

## [2026.12.06-r4] — New Runtime Core, Launcher and In-Game UI

### Changed (Confirmed in gameplay — Series X, reference AMD system, 4K output, FSR 4 Quality, ray tracing on, no frame generation)
- **New runtime core.** The renderer follows the title's own memory and texture events (heap feed, texture events, pager) instead of watching memory page by page, with no per-frame GPU readbacks; a set of the title's shaders is replaced by hand-written ones. The seven benchmark scenes run at **35.2 FPS on average** (driving 31, standing 37–38), against **7–19 FPS** with the previous core.
- **Every pipeline is made at the start** while input is held (`VICTORYX_WARM_FROM_BLOBS`, set by the launcher): no compile stalls after loading into the world. The first start compiles them all once (about 15 minutes, with a counter); later starts are short.
- **Ray tracing** costs much less than with the previous core.
- Layout: crates `runtime/crates/vx-*`, front end `runtime/apps/victory` (`revive-runtime.exe`), environment variables `VICTORYX_*` ([runtime/docs/environment-variables.md](runtime/docs/environment-variables.md)). The previous core's `VICTORY_*` switches are gone.

### Added
- In-game **F10** settings menu and **F9** performance panel in the ReVIve look.
- **Launcher:** the in-game menu's look; *Game settings* with every option and start option; *First start* page (the one-time compile, importing an earlier install's saves and cache, *Rebuild pipelines*); launching blocked with instructions when the compiled replacement shaders are missing; the game at high process priority.
- AMD FSR 4 (RX 9000) or FSR 3.1 upscaling and FSR frame generation; DualSense over USB and Bluetooth; remappable keyboard and mouse.
- Benchmark harness `VICTORYX_BENCH` ([runtime/docs/benchmark-harness.md](runtime/docs/benchmark-harness.md)).

### Packaging and CI
- Packages carry the compiled replacement shaders, FidelityFX, the D3D12 Agility SDK and the Visual C++ runtime, and no builder paths; a package to ship cannot be made without the shaders.
- CI gates `cargo fmt` and `clippy` on `vx-pe` and `vx-pipeline`; the other crates are reported.

### Breaking
- **Saves from earlier builds do not load.**
- Data lives in `%LOCALAPPDATA%\VictoryX\game`.

---

## [dev-2026.12.03] — Experimental Architecture & Diagnostics (previous runtime core)

### Added (Experimental — off by default, unmeasured in gameplay)
- **`VICTORY_DEPTH_READ_SAMPLED`:** transitions read-only depth planes sampled by shaders to `DEPTH_READ | SHADER_RESOURCE` so HTILE decompresses cleanly. *Synthetic RX 9070 XT fixture: reads `z = 0.875` vs `0.373` without it; 22 depth fixtures pass off and on.*
- **`VICTORY_DRAW_INPUT_ALIAS`:** routes indirect draw/dispatch inputs to the GPU writer's backing when the same recording performed an exact full GPU overwrite earlier in the list. *Synthetic RX 9070 XT fixture passes.*
- **`VICTORY_SUBMIT_TAKE=2` (audit-only):** diagnostic counter tracking vertex and index pages written by the title after submission. *Synthetic fixture passes; rule mode `1` is unreviewed and unsafe.*
- **`VICTORY_PREP_PIPELINE`:** parallelizes large submission refresh fronts (textures and buffer refreshes) on helper threads and folds compact command-list refresh plans at close. *Synthetic real-mix probe: `7.40 ms → 5.56 ms`.*
- **`VICTORY_ASK_BETWEEN`:** moves write-watch query resets onto a helper thread between submissions. *Synthetic cost test: `5.8–6.0 ms → 4.0–4.1 ms`.*
- **`VICTORY_TEXTURE_HOST_WRITTEN_UNQUEUED`:** skips queueing host-written textures (RTV/DSV/UAV) into the index-picked title-texture pass. *Synthetic stand-mix fixture: saves ~0.12 µs per look and ~0.08 µs per write.*

### Added (Diagnostics & Documentation)
- **Memory split census (`memory split`):** unconditionally splits process private bytes into GPU/card-side commit charge versus host RAM-side components alongside `memory breakdown`, clarifying why ~23 GB private commit contains ~10 GB of card-charged pages.
- **Submission-lane stage timers and texture look-end counters:** fine-grained breakdown of submitting-thread phases and index-picked texture pass outcomes.
- **Public contributor documentation:** project `README.md`, `CONTRIBUTING.md`, `CODE_OF_CONDUCT.md`, `SECURITY.md`, `docs/` guides and SVG visual identity under `assets/`.

---

## Post-RC3 (Iteration 2) — Pacing Defaults, Overlap & CPU Submission Profiling

### Changed (Confirmed in gameplay — Series S reference AMD system)
- Promoted **`VICTORY_SWEEP_SLICES`** (sliced per-frame texture sweeps) and **`VICTORY_RELEASE_LEAVE_ONCE`** (single table-leave on deferred resource retirement) to **default-on**, delivering the measured frame-pacing improvements below.
- Verified steady heavy-scene Series S performance around **~40 FPS without Frame Generation** (~39.4–40.1 FPS at ~5,080–5,670 draws/frame, FSR Quality 720p→1080p).

### Added (Experimental / Diagnostic)
- **`VICTORY_WINDOW_WITHIN`:** reuses a longer live buffer window inside the same 4 MiB cell (kept off by default; saved ~0.6–1.1 GB private bytes when combined with ordered windows, unmeasured standalone).
- **`VICTORY_WINDOW_HOLDS`:** diagnostic accounting of idle buffer windows, root-view holds and lists re-executed without reset.
- **`VICTORY_WINDOWS_ORDERED`, `VICTORY_LIST_FOLD`, `VICTORY_TAKE_ONCE`, `VICTORY_TEXTURE_PASS_MS`:** evaluated in gameplay A/B checkpoints and kept **off by default** after showing no net improvement or unacceptable trade-offs (documented in [docs/KNOWN_ISSUES.md](docs/KNOWN_ISSUES.md)).

### Measured Diagnostics (Confirmed in gameplay)
- Profiled a representative 25.7 ms frame showing ~22.2 ms of submitting-lane CPU work (~19.9 ms command preparation).
- Measured ~42% duplicated stale-page refreshes per frame (468 of 1,105) and ~1,358 MB of ~3,431 MB duplicated across overlapping buffer windows, motivating the shared page-store redesign.
- Measured traversal streaming spikes (P99 55.5–86 ms, 1% low 15.3 FPS) as an open optimization target.

---

## Post-RC3 (Iteration 1) — Frame-Pacing & Resource-Ownership Hardening

### Added & Improved (Confirmed in gameplay — Series S reference AMD system)
- **Sliced texture sweeps (`VICTORY_SWEEP_SLICES`)** and **single-leave deferred retirement (`VICTORY_RELEASE_LEAVE_ONCE`)**:
  - P99 frame time: `46.4 ms → 35.1 ms` (−24.4%)
  - P99.9 frame time: `54.9 ms → 39.0 ms` (−29.0%)
  - 1% low FPS: `20.0 → 27.0` (+35.0%)
  - Texture sweep cost: `9.0 ms → 0.85 ms` (−90.6%)
  - Longest deferred-release burst: `19.2 ms → 1.5 ms` (−92.2%)
  - Card-memory-tight warnings: `17 → 5`
- **Ownership-based retirement (`VICTORY_RETIRE_BY_OWNER`, default-on)** and opt-in hardening switches (`VICTORY_HOLD_NAMED`, `VICTORY_TILES_BY_RESOURCE`, `VICTORY_INPLACE_HEAP_HELD`, `VICTORY_NUMBERS_WAIT_LISTS`, `VICTORY_RETIRE_AUDIT`).
- **Indirect batching and window clamping (`VICTORY_INDIRECT_BATCH=2`, `VICTORY_INDIRECT_WINDOW=1`):** reduced heavy-scene frame mean from `65–73 ms` to `25.4–25.7 ms` and P99 from `95–105 ms` to `46–50 ms` in A/B diagnostics with zero proven stale reads.

---

## RC3 — Rendering Correctness, Memory Stability & Launcher

### Fixed & Improved (Confirmed in gameplay)
- Near-elimination of widespread texture sparkles and rainbow facial artifacts in observed RC3 gameplay checkpoints.
- Zero GPU device removals across RC3 checkpoint launches.
- Submission-ordered card texture level tracking (`VICTORY_CARD_LEVELS=1`, default-on), quiet-pause sweeps (`VICTORY_SWEEP_WATCH`, default-on), shared-memory pressure line (`VICTORY_SHARED_LINE_PCT=90`) and idle window reuse (`VICTORY_WINDOW_REUSE_MB`).
- Dedicated desktop launcher (`revive`) with hardware detection, profile selection, native shader/pipeline pre-build gating and live logging.

---

## RC2 — Runtime Foundations

### Added
- Native in-process x86-64 title loading (`victory-loader`), TLS redirection, crash unwinding and console OS HLE (`victory-hle`).
- Direct3D 12 command-stream translation (`victory-gpu`), shadow-buffer management, write-watch tracking, asynchronous submission lane (`VICTORY_ASYNC_SUBMIT`), thin command lists (`VICTORY_THIN`) and relay readbacks.
- Native console shader IR lifter, structurizer and host DXIL emitter (`victory-shader`) with content-addressed pipeline and shader caches (`victory-pipeline`).
- Automated asset-policy checker (`xtask`), synthetic unit tests and hardware D3D12 regression fixtures (`scripts/run-regression.ps1`).
