<div align="center">

# Runtime Switches

![Prefix](https://img.shields.io/badge/Prefix-REVIVE__*-FF1A27?style=for-the-badge)
![Reference](https://img.shields.io/badge/Reference-runtime%2Fdocs%2Fenvironment--variables.md-F59E0B?style=for-the-badge)

</div>

The runtime (`revive-runtime.exe`) is configured through environment variables prefixed `REVIVE_` (with automatic fallback from legacy `VICTORYX_*` and `VICTORY_*` environment variables, in `REVIVE_*` → `VICTORYX_*` → `VICTORY_*` precedence order, when the matching `REVIVE_*` variable is unset).

**The complete reference is [runtime/docs/environment-variables.md](../runtime/docs/environment-variables.md)** (with the CLI subcommands). Controls and input are in [runtime/docs/controls-and-input.md](../runtime/docs/controls-and-input.md), the benchmark harness in [runtime/docs/benchmark-harness.md](../runtime/docs/benchmark-harness.md). This page lists only what the launcher sets and a few variables that are often useful.

---

## What the launcher sets

`revive.exe` clears every inherited `REVIVE_*` and legacy `VICTORYX_*` variable, then walks the `SWITCHES` table in `launcher/src/profile.rs` (one row per variable; a launcher test fails if a name is not quoted in the runtime's sources), applies any active symptom/expert fixes from **Tools → Fix problems** (`launcher/src/problems.rs`), and applies user variables from **Tools → Advanced** (test switches) last so they win.

| Variable | Value | Why (from `SWITCHES`) |
| :--- | :--- | :--- |
| `REVIVE_CACHE_DIR` | `%LOCALAPPDATA%\ReVIve\cache` (or your folder) | The runtime's shaders and pipelines (ReVIve's own isolated folder) |
| `REVIVE_DATA_DIR` | `%LOCALAPPDATA%\ReVIve\data` (or your folder) | The game's saves, ReVIve-stamped `settings.ini`, `menu_style.ini` and storage |
| `REVIVE_FRAME_RATE` | `60` by default (`30`, `40`, `120`, `240`); unset when left to the game menu | The frame-rate cap (wins over the game menu's) |
| `REVIVE_DLSS_PATH` | `dlss\` beside `revive-runtime.exe` (or `%LOCALAPPDATA%\ReVIve\sdk\dlss`), when present | NVIDIA DLSS's DLLs (`nvngx_dlss.dll`, `nvngx_dlssg.dll`, `nvngx_dlssd.dll`) |
| `REVIVE_FSR_PATH` | `fidelityfx\` beside `revive-runtime.exe` (or `%LOCALAPPDATA%\ReVIve\sdk\fidelityfx`), when present | AMD FidelityFX's DLLs (upscaler, frame generation, loader, Ray Regeneration denoiser) |
| `REVIVE_XESS_PATH` | `xess\` beside `revive-runtime.exe` (or `%LOCALAPPDATA%\ReVIve\sdk\xess`), when present | Intel XeSS's DLLs (`libxess.dll`, `libxess_fg.dll`, `libxell.dll`) |
| `REVIVE_DS_TRIGGERS` | `1` by default (`0`); unset when left to the game menu | DualSense adaptive triggers |
| `REVIVE_PROMPTS` | `auto` by default (`xbox`, `playstation`, `keys`); unset when left to the game menu | The button pictures the game shows |
| `REVIVE_TRAINER` | `1` (on by default) | Mod menus' shared controller page |
| `REVIVE_PERF_OVERLAY` | your choice; left to the game menu by default | The performance HUD at the start (F9 in game, Shift+F9 next preset) |
| `REVIVE_THEME` | the launcher's theme (Settings → Launcher & look); unset with ReVIve Red | The colours of the performance HUD, the F10 menu, the ReVIve badge over the pause menu and map, and the pipelines' progress panel |
| `REVIVE_DISPLAY_MODE` | your choice; left to the game menu by default | The window at the start |
| `REVIVE_LOG` | your filter, when set | Log filter |

**Warm-up → Prepare now** runs `revive-runtime.exe prepare-pipelines <game-exe>`
without starting the title. This mode forces `REVIVE_PRELOAD=1` and
`REVIVE_WARM_FROM_BLOBS=1` to populate the current driver cache even when
compiled blobs already exist. **Warm-up → AOT DXC Shader Pack** runs
`revive-runtime.exe compile-shader-pack` (using bundled or one-click pinned DXC
`1.8.2502`) to compile the costliest recorded `cs_6_6`/`ps_6_6`/`vs_6_6`/`ms_6_6`
programs into `<cache>\shader-pack.bin` (`VICPACK1`, loaded automatically via
`REVIVE_SHADER_PACK`). Ordinary Play uses the runtime defaults unless you set an
override. See [offline preparation](performance-preview.md#prepare-before-playing)
for first-use requirements and limitations.

The launcher never sets `REVIVE_SKIP_INTRO` or `REVIVE_NO_MODS` (see `launcher/README.md`).

---

## Commonly useful variables

All of these are documented in [runtime/docs/environment-variables.md](../runtime/docs/environment-variables.md); see it for every value.

| Variable | What it does |
| :--- | :--- |
| `REVIVE_GAME_DIR` | The user's dump of the title (outside the repository) |
| `REVIVE_PIPELINE_CACHE_DIR` | Puts the compiled pipeline cache in its own folder, e.g. on another drive |
| `REVIVE_SHADER_REPLACE` | Folder of compiled replacement shaders; `0` runs every shader as translated (for bisecting) |
| `REVIVE_SHADER_PACK` | `auto` (default on): loads ahead-of-time DXC `-O3` compiled shaders from `shader-pack.bin` (`VICPACK1`, built by `revive-runtime.exe compile-shader-pack`); `0` disables pack loading |
| `REVIVE_FSR_RR` | `0` (default; also `ray_regeneration` in `settings.ini` / `F10`): `1` enables native AMD FidelityFX Ray Regeneration 1.2.1 (`amd_fidelityfx_denoiser_dx12.dll` on RDNA 4 RX 9000) before FSR upscaling |
| `REVIVE_RR`, `REVIVE_RR_PRESET`, `REVIVE_RR_BYPASS_DENOISER` | NVIDIA DLSS 4 Transformer Ray Reconstruction (`nvngx_dlssd.dll`, defaulting to Preset D on `v310+`) and 1-spp console reflection denoiser bypass (`REVIVE_RR_BYPASS_DENOISER=1`, off by default: it left speckled and blocky reflections on an RTX 3080 Ti; FSR Ray Regeneration does not read it) |
| `REVIVE_CAMERA_CUT_RESET` | On by default (`0` disables): forwards engine-hooked camera cuts and view-mode transitions to reset temporal history across DLSS SR/RR, FSR 3.1/4, XeSS, and frame generation |
| `REVIVE_WIRE_SHADOWS` | Off by default (`0` / unset) to preserve stock console power-line and cable cascade shadow widths (`MSNC_VS_Cable_Cascade`, `7eefb872d56bb1d8`); `1` (`on`, `true`, `yes`) opts into distance-widened near-cascade cable shadows |
| `REVIVE_MOCHI_PATH` | Optional [Mochi pass](performance-preview.md#experimental-mochi-pass) after FSR or XeSS on Windows RDNA 3/4. Use an absolute folder in Test switches. Leave unset for normal upscaling. |
| `REVIVE_RETIRED_REPLACEMENTS` | On by default: the retired unpromoted replacements (`shader_replace.rs` `RETIRED`; `43e24028d4a1faef.pixel`, `64ea0f3428db6a24.pixel`, and `6539386abadf88c7.pixel` now ship promoted SM 6.6 sidecars in `PROMOTIONS`) are left out even when their files are in the folder; `0` reads them, and with it `REVIVE_ZERO_GS_RECT` is on again |
| `REVIVE_EXACT_OPT` | On by default: the shader translator's exact rewrites (the same bits as without them for every input; fewer non-uniform descriptor indices, shorter clamps and raw view guards); `0` (or `off`, `false`, `no`) gives the earlier translation byte for byte, for bisecting |
| `REVIVE_EXEC_CLEANUP` | On by default: compute programs only, a wave vote the branch into its block already answers becomes that answer, and a select nested on its own condition folds (the same values); `0` (or `off`, `false`, `no`) as before |
| `REVIVE_BOUNDED_LOOPS` | On by default: loops that walk a mask's bits (proven to end within 33 or 65 passes) get no iteration limit (the limit never stopped one); `0` (or `off`, `false`, `no`) keeps it |
| `REVIVE_RT_TLAS_FAST_BUILD` | `trace` (default) builds the per-frame ray-tracing top level for fast tracing; `1` the fast build as before, `0` the title's flags |
| `REVIVE_PRIORITY_BOOST` | `keep` (default) keeps Windows' dynamic priority boost though the title turns it off; `0` passes the title's call on |
| `REVIVE_BG_TAIL_CORES` | `1` steers background workers onto the last 1-2 cores of a uniform 6-9 core CPU, as before; off by default (they run on every core) |
| `REVIVE_PRELOAD_THREADS` | Worker threads for pipeline compilation (`low`, `medium`, `high`, `max` or a number) |
| `REVIVE_HOLD_ALL_PIPELINES` | On by default: every listed and created pipeline is made at the start, none left to its first draw (one long first start after an update that changes translation). `0` (or `REVIVE_LAZY_PIPELINES=1`) leaves those no earlier run drew to their first draw: a quick start, compile hitches in play |
| `REVIVE_PIPELINE_ASK_AHEAD` | On by default: a pipeline not made yet is asked for when the title binds it, ahead of its draw; `0` asks at the draw only |
| `REVIVE_FRAME_RATE` | Frame-rate cap, `<1..1000>`; `1000` for uncapped measurements |
| `REVIVE_PERF_OVERLAY` | `1` shows the F9 performance HUD from the start (`benchmark` with the benchmark preset) |
| `REVIVE_WATER_DISTURBER_ORDER` | Graphics test build only. Orders foam and ripple updates on the verified 1.0.2.1 image. `0` disables the change, `probe` records counters only |
| `REVIVE_NO_LIVE_QUADS` | In this build `all` restores early pixel discard on native RDNA 4 if the foliage change causes problems |
| `REVIVE_MIP_BIAS` | In this build `off` restores the original texture detail bias at 1:1 FSR on RDNA 4 |
| `REVIVE_RT` | `0` turns host ray tracing off |
| `REVIVE_REFLECTION_ORDER` | With split lighting fixes enabled, wait for the reflection inputs before lighting the glass even when the mirror pass is skipped. Set `0` to skip this wait alone. |
| `REVIVE_WINDOW_FENCE` | Wait before drawing distant window lights from the visibility list. Set `0` to skip this wait independently of the earlier culling barrier. |
| `REVIVE_PRESENT_QUEUE` | `0` puts swap-chain presents back on the graphics queue instead of the dedicated high-priority present queue (on by default) |
| `REVIVE_NIGHT_WINDOW_BARRIER` | On by default: one barrier after each dispatch of the window visibility culling program, so the lit windows' visibility list is written before it is read (against building windows and lights flickering at night; ordering only, exact); `0` leaves it out. After victory-bogdy V2.7.0 |
| `REVIVE_TEX_KEEP_HOT` | Off by default: `1` makes the trims of kept mip textures drop the ones never taken back before the ones taken back (bytes kept and the picture unchanged; fewer textures read again). After victory-bogdy V2.7.0 |
| `REVIVE_FG_CADENCE_GATE`, `REVIVE_FG_GAP_CUT`, `REVIVE_FG_CARRY_RESET`, `REVIVE_FSR_FG_METERS`, `REVIVE_FG_HUDLESS_SKIP_PLANES` | Frame generation after skuza-oss/vodka: off-rhythm frames and frames after a gap over 100 ms or out of focus are shown as they are, a missed upscale resets the next generation, FSR gets 0 for the meters factor (`title` for the title's), and the interface-free capture is skipped while planes make it unused. All on by default; `0` restores the old behaviour for A/B (for the meters factor, `title` does) |
| `REVIVE_DEFER_UPSCALER_RESET` | `auto` (default) makes F10 upscaler and upscaler-mode changes take effect at the next start on AMD GPUs (hang guard against `0x887A0006` at the frame reset), `1` on every GPU; `0` takes them live, at the title's frame reset, as before |
| `REVIVE_SEND_AS_PREPARED_MAX_INFLIGHT` | On (`2`) by default: a large submission is sent whole instead of in early groups while two or more submissions are still on the card; `0` splits at any queue depth, as before |
| `REVIVE_SEND_AS_PREPARED_REFILL` | Off by default (`1` on, for an A/B; another number sets the lists): for eight frames after a host queue ran dry, a large submission is also sent in early groups when that queue holds two or more submissions but at most 24 command lists. The cuts, their checks and the order of the sends stay the same. Compare `refilled_calls`, `whole_calls_drained` and `ms_gained_per_frame` on the "send as prepared" line, and the frame CSV's `card_idle_ms` |
| `REVIVE_THIN_STEAL_SMALLEST` | On by default: a submission waiting for its lists' translation leaves them to idle translating threads and translates the smallest itself; `0` takes the largest first, as before |
| `REVIVE_THIN_PREFIX_SEND` | Off by default (`1` on, for an A/B): a submission's lists ahead of its first memory wait go to the card once translated, before the rest; same order of sends and signals. It goes only while no global table rewrite is under way, no pipeline asked for is being made and the title queue is free at once, and a rewrite waits for such a submission's rest to be translated before it locks a table, so it cannot hang. While on, the title queue's signals, waits and presents take its order and a rewrite may wait at the gate: compare the frame line's gate waits and the frame waits' signal, wait and present times with it on and off |
| `REVIVE_FOLD_PRELUDES`, `REVIVE_GROUP_MARK_REUSE` | On by default: fewer host lists and fence signals per submission in a few cases (the waits recorded again and card fills of title lists not sent share one list of ours with the next one sent; a title list holding only title barriers runs them in that list instead; a fence group end with no list since the last takes its value); the same barriers, copies and waits in the same order, and the same number of `ExecuteCommandLists` calls. `0` as before |
| `REVIVE_THIN_EMPTY_ELIDE`, `REVIVE_MERGE_PRELUDES` | On by default: fewer host lists per submission (a deferred title list that only sets state sends none; a resubmitted list's recorded-again waits and its card fills share one list); `0` sends them as before |
| `REVIVE_CARD_CLOCK`, `REVIVE_CARD_CLOCK_OWN_FENCES` | The card's clock (busy share): `auto` (default) runs it only while the HUD shows, in diagnostics builds, with `REVIVE_CARD_TIMES` or `REVIVE_BENCH_CSV`, `1` always (busy share in every log); title submissions are watched by the host's own fence signal unless `REVIVE_CARD_CLOCK_OWN_FENCES=1` |
| `REVIVE_QUERY_CHUNK_POOL` | On by default: host occlusion query heaps and read-back buffers are pooled across host lists instead of made anew; `0` as before |
| `REVIVE_TWIN_TRIM`, `REVIVE_TWIN_SYNC`, `REVIVE_TWIN_PREDICATE`, `REVIVE_TWIN_OVERWRITE_SKIP`, `REVIVE_TWIN_DEFER_OUT` | On by default (`0` disables each): lazy depth-plane twins, same-list redundant copy skipping, cross-list D3D12 `SetPredication` elision, undefined/full-overwrite compute elision (including AOT `shader-pack.bin`), and deferred `twin_out` dead-writeback / per-plane `D24S8` elision |
| `REVIVE_BOUNCED_LIGHT` | NVIDIA only: `1` keeps an instruction the shader clean-up would take away, which ends dark or blue-tinted walls, dark flickering shadows and ghosting on an RTX 3080 Ti. By default on for the cards known to need it (so far that one), off for all others; `0` or `1` decides. Also *Bounced light fix* in the launcher and F10 |
| `REVIVE_REBAR_OBJECTS`, `REVIVE_CVV` | `REVIVE_REBAR_OBJECTS=auto` (default on discrete `GPU_UPLOAD` GPUs with `>= 11 GiB` VRAM; `1` forces, `0` disables) maps `<= 512 KiB` CPU-written buffer objects directly over Resizable BAR with AVX2 64-byte dirty-line diffing; `REVIVE_CVV=1` opts into NVIDIA NVAPI CPU-Visible VRAM where D3D12 `GPU_UPLOAD` is unavailable |
| `REVIVE_ELIDE_REDUNDANT_QUEUE_WAITS` | On by default (`0` disables): skips already-completed monotonic internal host queue fence waits, coalesces bounded held-list runs across satisfied waits, and elides GPU-empty writes-only lists |
| `REVIVE_PHASE_SPLIT`, `REVIVE_SUBRENDER_WORKERS` | Auto on `>= 8` physical cores (`REVIVE_SUBRENDER_WORKERS=6..8`): expands subrender recording threads (`5 → 6..8`), runs the Dynamic LPT render-phase scheduler, and splits Phase 1 Lighting 4 ways and Phase 11 2 ways |
| `REVIVE_ADAPTIVE_HARDWARE`, `REVIVE_TEX_UPGRADES_PER_FRAME`, `REVIVE_RT_PACKED_INDEX_CACHE` | Default on (`0` disables): pairs job batch pool scale, pager warm pool, `REVIVE_TEXTURES_FOR_SCREEN=auto`, and per-frame texture mip-upgrade caps (`5 → 10 / 20` on `16+ / 24+ GiB` VRAM) to host hardware, and caches immutable format-`53` packed RT index slices |
| `REVIVE_DSP_ASYNC`, `REVIVE_HLE_HTTPCLIENT` | Default on (`0` disables): offloads AVX2/FMA 2048-point FFT convolution reverb to dedicated `vx-dsp-N` workers with per-stream ticket ordering, and serves all 38 `libHttpClient.GDK.dll` imports natively offline in Rust |
| `REVIVE_OCCLUSION_RASTER`, `REVIVE_BATCH_LIST_FILL`, `REVIVE_FENCE_POLL_SLEEP` | On by default (`0` disables each): bit-exact AVX-512/AVX2 software occlusion tile rasterizer, unmasked SIMD batch-list sentinel fill, and `WaitOnAddress` render-fence parking |
| `REVIVE_NATIVE_CLEARING`, `REVIVE_PATCH_INSERTQ`, `REVIVE_PATCH_MWAITX`, `REVIVE_INTEL_SIMD` | Intel / non-Zen CPU fast paths: native large-object clearing on CPUs without hardware `CLZERO` (`auto`), atomic SSE4a `insertq` native SSE2 thunks (`1`), atomic in-place `MONITORX`/`MWAITX` patching (`1`), and AVX2 texture tiling/DSP convolution (`1`) |
| `REVIVE_CROSS_BLOCK_REMAT`, `REVIVE_SPLIT_MAD`, `REVIVE_CLAMP_INDIRECT` | Cross-block VGPR rematerialization (`1`), split rounded multiply-adds (`1` on NVIDIA for depth/colour parity), and non-destructive `ExecuteIndirect` sentinel sanitization (`auto`, on for NVIDIA) |
| `REVIVE_AMD_AGS`, `REVIVE_AGS_PATH` | `REVIVE_AMD_AGS=auto` (default on Windows AMD GPUs; `0` disables) creates the host D3D12 device through AMD GPU Services 6.3.1 when `amd_ags_x64.dll` is present |
| `REVIVE_ALIAS_HEAP_MAX_MB`, `REVIVE_VRAM_ADAPTIVE` | Caps placed alias-pool D3D12 heaps at `512` MiB (`128` on NVIDIA cards of up to 12 GB) on Windows to prevent WDDM system-RAM spill, and adaptively drops distant streamed mip bands first under VRAM pressure |
| `REVIVE_BUDGET_ZERO_AT_CLOSE`, `REVIVE_SMART_SPLIT` | On by default (`0` disables): zeroes a command list's indirect budget at list close to save two transitions per reuse, and sizes split indirect dispatches to the render resolution instead of always running 4 clamped parts |
| `REVIVE_PLACE_TITLE_TEXTURES` | On by default: eligible read-only single-plane title textures are placed in persistent D3D12MA heaps via `CreatePlacedResource2` with explicit initial upload or zero fill before publication; `0` uses committed creation |
| `REVIVE_MESH_WAVE32`, `REVIVE_CS_WAVE32` | `REVIVE_MESH_WAVE32` is on by default on native Windows RDNA 4 (`0` disables); `REVIVE_CS_WAVE32` automatically declares `WaveSize(32)` on native Windows AMD for `<= 32`-thread single-wave workgroups (`=1` forces all eligible AMD compute programs, `=0` disables) |
| `REVIVE_MESH_OUTPUTS_ONCE` | On by default on AMD cards (`0`, `off`, `false`, `no` disable; `here` turns it on for any card): a mesh shader writes each of its outputs (vertex and primitive attributes, indices) in one place, at the lane's own index, so AMD's compiler exports them from registers instead of staging them in group memory; every output, index and count stays bit-identical, and a shader with a write at any other index is left untouched |
| `REVIVE_EXPOSURE_WAIT`, `REVIVE_AMD_LAMP_PREPASS` | Auto-exposure clear-before-sum UAV ordering against RDNA 4 / Intel Arc white-out spikes (`1` forces wide flush, `0` disables), and opt-in `REVIVE_AMD_LAMP_PREPASS=0` car-lamp depth-prepass skip (`3f1c61d954b46f31`) against headlamp/taillamp sparkling (`1` / unset keeps full console draw parity) |
| `REVIVE_OWN_THREADS` | On by default (`0` falls back to `CreateToolhelp32Snapshot`): enumerates this process's threads via `NtGetNextThread` with zero page faults |
| `REVIVE_PIXEL_WAVE_SKIP` | On by default (`0` disables): gates pure derivative-free, wave-uniform material/lighting dependency cones in pixel shaders without dynamic wave votes |
| `REVIVE_DXC_OPT` | `auto` by default (`0` disables, `1`/`all` forces every shader, `selective` limits to `>= 24`-block `< 88`-VGPR shaders): lock-free `IDxcOptimizer` pass over translated DXIL bitcode when `dxcompiler.dll` is present (bundled beside `revive-runtime.exe` in release packages via `-WithDxc`; degrades silently when absent in unbundled builds, with resolved availability hashed into shader and pipeline cache keys) |
| `REVIVE_MOUSE_RAW_THREAD` | On by default: the mouse's raw input on a thread of its own, so the direct camera's counts no longer wait for the title's once-a-frame message pump; `0` puts it back on the title's window |
| `REVIVE_MOUSE_BUTTON_POLL` | On by default: the 8 ms input poll reads the mouse buttons itself, so shoot and aim no longer wait for the title's once-a-frame message pump; `0` uses the window's button messages alone |
| `REVIVE_MOUSE_HITCH_KEEP` | On by default: the direct mouse camera keeps the turn made during a hitch of up to 250 ms while the mouse moves; `0` drops it after 100 ms (or gives it to the emulated stick), as before |
| `REVIVE_FG_HITCH_RESET` | On by default: a hitch over 100 ms stays out of frame generation's frame time, so the title's own picture is not held back for frames after it; `0` averages it in, as before With `REVIVE_FG_GAP_CUT` on (the default) such a step is already a gap; this matters only with it off. |
| `REVIVE_BENCH`, `REVIVE_BENCH_COORDS` | The automated benchmark harness and its bookmark recorder ([BENCHMARKING.md](BENCHMARKING.md)) |
| `REVIVE_LOG` | Tracing filter for the log (capped at info in release builds) |
| `REVIVE_PIPE_RELAY` | On by default: stdout and stderr that are pipes (the launcher's) go through a pipe of the runtime's own, so the game keeps running when the launcher is closed; `0` writes to the launcher's pipes directly |
| `REVIVE_D3D12_DEBUG`, `REVIVE_D3D12_DRED` | The D3D12 debug layer; device-removed data in the log |
| `REVIVE_AGILITY` | `0` uses Windows' own D3D12 runtime instead of `D3D12\D3D12Core.dll` |
| `REVIVE_UMA` | `0` turns UMA optimisations off on AMD APUs; triage switch, removed after APU soak |

### Build-time variables

Read by `runtime/apps/victory/build.rs`, not by the running game: `DXC` (the dxc that compiles the replacement shaders), `REVIVE_DXC_JOBS` (its parallel jobs), `REVIVE_VERSION` and `REVIVE_COMMIT` (set by `scripts/package.ps1`, printed by `revive-runtime.exe build-info`).

---

## Adding a variable

1. Name it `REVIVE_*`, title-neutral, and read it in the runtime's sources.
2. New experimental behaviour defaults to **off**. Exception: `REVIVE_NIGHT_WINDOW_BARRIER` is on by default. It only adds ordering (one global barrier after one compute program), so it cannot change the picture against the console, and it is meant to remove a visible difference from it (building windows and lights flickering at night); victory-bogdy ships its counterpart on by default too. Its diagnosis is not proven by a capture: if a night test shows no change, or that program's dispatches being dropped (`dispatch: dropped, no host pipeline` in the log, its pipeline not made yet) explain the flicker instead, turn it off by default.
3. Document it in [runtime/docs/environment-variables.md](../runtime/docs/environment-variables.md). If the launcher should set it, add a row with its reason to `SWITCHES` in `launcher/src/profile.rs` and to the table above.
