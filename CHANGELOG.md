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
- **ReVIve is now Project ReVIve.** New name, logo (the ReVIve emblem) and look everywhere the user sees the product: the launcher is `revive.exe`, the runtime `revive-runtime.exe` (`--version`: `revive-runtime …`), packages are `ReVIve-AMD-….msi` / `.zip`, the installer is "Project ReVIve" with "ReVIve" shortcuts in `%LOCALAPPDATA%\Programs\ReVIve`, and the F10 menu, the F9 HUD and the pipeline progress panel carry the emblem and the REVIVE wordmark; the brand red is now `#FF1A27`. All runtime and build switches are now named `REVIVE_*` with automatic fallback from legacy `VICTORYX_*` environment variables for existing scripts and benchmark harnesses, and user data, settings, logs and the shader/pipeline cache now live in isolated `%LOCALAPPDATA%\ReVIve\data` (`REVIVE_DATA_DIR`) and `%LOCALAPPDATA%\ReVIve\cache` (`REVIVE_CACHE_DIR`) folders (migrating earlier `VictoryX` saves and `revive-cache` automatically without sharing `VictoryX\game\cache` or `settings.ini` across forks). The launcher still finds a `revive-runtime.exe` (or legacy `victory.exe`) beside it, and the `.msi` keeps its upgrade code, so installing it upgrades an installed ReVIve in place and removes the old shortcuts. The GitHub repository and the Telegram channel keep their addresses for now.
- **Isolated `%LOCALAPPDATA%\ReVIve\{cache,data}`, per-vendor launcher defaults, and copied-data `settings.ini` guard:** Moved default cache and data directories to `%LOCALAPPDATA%\ReVIve\cache` and `%LOCALAPPDATA%\ReVIve\data` with safe one-way migration of existing saves and `revive-cache` plus `Tools > Advanced > Paths` warnings when a user manually overrides `REVIVE_CACHE_DIR` or `REVIVE_DATA_DIR` to a shared legacy `VictoryX` folder. Fresh installations now seed stamped per-vendor defaults (`; Project ReVIve settings (schema = 1)` + `revive_vendor = nvidia|amd|intel`: DLSS + Reflex on NVIDIA when DLSS is installed, FSR + Anti-Lag 2 off on AMD, XeSS on Intel when XeSS is installed, quality/balanced upscaling by resolution and VRAM, frame generation and Ray Reconstruction off, and Series S medium global illumination), and completing a one-click NVIDIA DLSS 4 or Intel XeSS 3 install automatically enables DLSS or XeSS in `settings.ini`. Unstamped copied or imported `settings.ini` files with foreign keys, non-default `[untested]` overrides, invalid values, or cross-GPU settings are automatically backed up once to `settings.before-revive.bak`, cleaned to console parity while preserving saves and valid `[picture]` choices, and adapted to the active GPU.
- **Redesigned performance HUD (F9).** The small and medium performance panels are replaced by one HUD you can set up: **presets** `minimal` (FPS only), `compact` (FPS, frame time and 1% low in one row), `standard` (default: key metrics and a frame-time graph), `detailed` (everything), `benchmark` (FPS, 1%/0.1% lows, min/avg/max and the graph) and `custom` (your own list and order of 20 widgets: FPS, frame time, 1%/0.1% low and longest frame, min/avg/max, frame-time graph, hitches per minute, frame pacing, GPU load and time, CPU load and submit time, VRAM use/target/budget, VRAM by pool, RAM/commit, upscaler and mode, frame generation, render → output resolution, pipeline compiles, memory copied per frame, clock, session runtime). **F9** shows and hides it, **Shift+F9** goes to the next preset. **Placement:** nine anchors (corners, edges, centre) with an X/Y offset, 50–200% size, bar (across) or panel (down) layout. **Look:** r6’s performance panel made sharper: near-black ground with a thin border and the red slash, the ReVIve emblem and the REVIVE wordmark over a red rule, the frame rate large with a red “fps”, a bar per frame (slow frames red, hitches marked) over a faint target line, grey labels and white tabular figures in aligned columns, a stacked VRAM bar and a bar under each memory pool. Mostly monochrome: amber when a figure is near the warning, red only when it is bad. Figures are smoothed between refreshes, memory shows its change over the last minute, rows that do not apply are left out, and warnings (VRAM near budget, pipelines compiling, low 1%) appear as header badges. Opacity, corner radius, accent bar and colour (named or `#RRGGBB`) and target and warning rates are adjustable; themes ReVIve red, graphite mono, high contrast, text only, wine and brown recolour the same layout. Options are `hud_*` keys in `menu_style.ini`: the F10 menu (HUD and stats) changes them live, the launcher's Game settings → **Performance HUD** page edits all of them (with a draggable preview and the custom widget editor), and `revive-runtime run` passes them to the runtime as `REVIVE_HUD`. r6's `panel_corner` / `panel_scale` / `panel_opacity` / `panel_color` keys and `REVIVE_PANEL_*` variables are still read and carried over; `REVIVE_PERF_OVERLAY=mini` shows the compact preset and also takes a preset's name. The HUD reads only counts the layer already keeps (no GPU readbacks or queries); hidden it costs a present one atomic load, shown a lock and a store per frame, and it is painted on a thread of its own at 1–10 Hz (4 by default). Keys and defaults: `runtime/docs/environment-variables.md`, Performance HUD.
- **Standard Windows Installer (`.msi`):** Replaced the custom self-extracting `ReVIve-…-Setup.exe` with a native WiX Toolset v5 Windows Installer (`ReVIve-AMD-….msi`, `packaging/msi/`). Installs per-user into `%LOCALAPPDATA%\Programs\ReVIve` (or a chosen folder) with no administrator rights, creates Desktop and Start Menu shortcuts, integrates cleanly with Windows Apps & Features, supports standard `msiexec` CLI/silent installs and cross-channel in-place upgrades, and preserves `%LOCALAPPDATA%\ReVIve` user data. The launcher's Update button now downloads and installs `.msi` releases via `msiexec /i … /qb`.
- **Automatic GitHub development pre-releases (`#46`):** `.github/workflows/release.yml` fetches pinned DXC 1.8.2502 alongside AMD FidelityFX SDK 2.4.0, Microsoft D3D12 Agility SDK 1.620.2, and SDL3 3.4.22 (all SHA-256 verified against `packaging/third-party.txt`), compiles the replacement shaders, and publishes `dev-…` releases automatically after CI passes on `main`.
- **Bundled & one-click DXC `1.8.2502` for AOT shader packs and full launcher sync:** Release packages bundle SHA-256-verified Microsoft DirectX Shader Compiler `1.8.2502` (`dxc.exe` + `dxcompiler.dll`) beside `revive-runtime.exe`, and Warm-up offers a one-click pinned DXC `1.8.2502` download for unbundled developer setups. Synced Play, Tools, Fix problems, Help, German/Hungarian translations, and diagnostic report zips with AOT shader pack readiness (`shader-pack.bin`), one-click NVIDIA `2048 MiB` shader heap + isolated unlimited DXCache (`--isolate-dxcache`), one-click SHA-256-verified vendor SDK downloads (NVIDIA DLSS 4, Intel XeSS 3, AMD FidelityFX 2.4, Microsoft Agility SDK, SDL3), and the latest runtime performance and stability switches (`REVIVE_LOADING_REST`, `REVIVE_TEXTURES_FOR_SCREEN`, `REVIVE_REBAR_OBJECTS`, `REVIVE_SHADER_PACK`, `REVIVE_CROSS_BLOCK_REMAT`, `REVIVE_SPLIT_MAD`, `REVIVE_CLAMP_INDIRECT`, `REVIVE_ELIDE_REDUNDANT_QUEUE_WAITS`, `REVIVE_VRAM_ADAPTIVE`, `REVIVE_ALIAS_HEAP_MAX_MB`, `REVIVE_PATCH_INSERTQ`, `REVIVE_INTEL_SIMD`).
- **Native engine hooks & PC platform integrations (upscaler camera-cut reset, ultrawide unlock, `GlobalTables` shadow cache, static RT BLAS `PieceToken` reuse, Intel `MWAITX` in-place patching, and registered `IoRing` zero-copy streaming):**
  - Hooked engine camera state and view-mode transitions (`REVIVE_CAMERA_CUT_RESET`) to reset temporal history cleanly across DLSS SR, DLSS Ray Reconstruction, FSR 3.1/4, Intel XeSS, and frame generation on camera cuts; passed exact unrounded `camera.aspect` into Ray Reconstruction's `ViewToClipMatrix`; unlocked arbitrary ultrawide resolutions (`2560x1080`, `3440x1440`, `3840x1600`, `3840x1080`, `5120x1440`, `5120x2160`, `7680x2160`) with centered 16:9 HUD anchoring; and aligned NVIDIA Reflex (`SIMULATION_END` at frame-heap flip, `RENDERSUBMIT_START` post-`WaitFrameEventX`) and AMD Anti-Lag 2 idle menu transitions. *(Synthetic fixture / unit-tested, unmeasured in gameplay.)*
  - Added cross-thread / cross-list frame-half bindless `GlobalTables` shadow snapshots (`REVIVE_GLOBAL_TABLE_SHADOW`), switched Resizable BAR `GPU_UPLOAD` direct buffer uploads (`REVIVE_REBAR_OBJECTS`) to `auto` on `>= 11 GiB` discrete GPUs with an AVX2 64-byte dirty-line scanner, and added immutable `PieceToken` Window-A slice sealing (`REVIVE_RT_STATIC_REUSE`) for O(1) `ContentSeal` verification, standing in-place static RT BLAS build skipping, and `BLAS_CACHE` sharing across non-updatable static drawables. *(Synthetic fixture / unit-tested, unmeasured in gameplay.)*
  - Added atomic in-place `MONITORX`/`MWAITX` instruction patching (`REVIVE_PATCH_MWAITX`) and Core Ultra (Arrow Lake) non-SMT hybrid P+E CPU Set scheduling + per-thread Windows 11 EcoQoS opt-out, enabled pure arithmetic frame-heap 3× `DIV` elimination by default (`REVIVE_TTAS_SPINFIX=heap`), upgraded `fence::wait_polled` to a shared `RwLock`, registered per-worker 8 MiB `IoRing` buffers (`REVIVE_DSTORAGE_IORING_REG`) with a 2-hit `ZLIB` cache admission filter (`REVIVE_INFLATE_ADMISSION`) for zero-copy one-off decompression, cached `GlobalMemoryStatusEx` for 250 ms in mip staging, and auto-enabled `REVIVE_MIPS_READ_POOL` above 16 GiB RAM. *(Synthetic fixture / unit-tested, unmeasured in gameplay.)*
- **Wave 4 native FPS overhaul (promoted G-buffer/city pixel shaders, full-pipeline VS/MS AOT shader pack, native SIMD engine hooks, D3D12 list/twin coalescing, and AMD AGS 6.3.1):**
  - Promoted `43e24028d4a1faef.pixel` (`PS_DeferredTextured`), `64ea0f3428db6a24.pixel`, and `6539386abadf88c7.pixel` (`prop_foliage_gbuffer.hlsli`) out of `RETIRED` with 100%-promoted SM 6.6 root/table sidecars (`-30%` to `-35%` DXIL instructions, `-53%` to `-55%` raw buffer loads), and added console-exact SM 6.6 root-CBV replacements for the top 2 unreplaced city shadow-caster pixel shaders (`2edbd011d7110758.pixel` and `9f14b72117e2abec.pixel`, `1.208×` faster on RX 9070 XT synthetic draws). *(Synthetic fixture / unit-tested.)*
  - Extended `hlsl_aot` and `revive-runtime compile-shader-pack` (`shader-pack.bin`) to `vs_6_6` (Vertex) and `ms_6_6` (Mesh) stages with `precise SV_Position` depth invariance and paired PSO verification, and ported lossless diamond branch read hoisting (`REVIVE_HOIST_BRANCH_READS`) and wave-coalesced 1-lane counter atomics (`REVIVE_ONE_LANE_ATOMICS`) from `shadowdev002/EngineHook`. *(Synthetic fixture / unit-tested.)*
  - Enabled `WaitOnAddress` render-fence parking by default (`REVIVE_FENCE_POLL_SLEEP=1`), ported bit-exact AVX-512/AVX2 software occlusion tile rasterization (`REVIVE_OCCLUSION_RASTER=1`) and unmasked SIMD batch-list sentinel fills (`REVIVE_BATCH_LIST_FILL=1`) from `shadowdev002/EngineHook`, enabled monotonic queue-wait deduplication (`REVIVE_ELIDE_REDUNDANT_QUEUE_WAITS=1`) and hardware-verified cross-list depth-twin copy elision (`REVIVE_TWIN_PREDICATE=1`, `REVIVE_TWIN_OVERWRITE_SKIP=1`) with prelude clamp/fill folding, and added native AMD AGS 6.3.1 D3D12 device creation (`REVIVE_AMD_AGS=auto`), 1-click official `AGS_SDK-6.3.1.zip` installation, and Play-page `shader-pack.bin` build nudges. *(Synthetic fixture / unit-tested.)*
- **Wave 5 native engine-hooked AMD FSR Ray Regeneration & NVIDIA DLSS 4 Transformer Ray Reconstruction:**
  - Hooked the engine's stochastic RT reflection spatial bilateral filter (`63381c3250b287fa`, `ff6fdf23ce0b9048`) and opaque temporal resolve (`71883e40620a567a`, `0ffd3b911e35e7d0`, `6547aeeef562cc81`) in `vx-gpu/src/draw/denoise_hook.rs` to bypass console spatial/temporal pre-blur (`REVIVE_RR_BYPASS_DENOISER=1`) with instant automatic restore on fallback, while preserving water and translucent alpha reflection resolves. *(Hardware D3D12 debug-layer verified on RX 9070 XT; unmeasured in gameplay.)*
  - Upgraded NVIDIA DLSS Ray Reconstruction (`nvngx_dlssd.dll`) to **DLSS 4 Transformer Preset E** by default on `v310+` (`REVIVE_RR_PRESET`), added `%LOCALAPPDATA%\ReVIve\sdk\dlss` discovery, synthesized virtual reflected-point **`GBuffer.SpecularMvec` (`RG16_FLOAT`)** (`P_virtual = P_surf + V_inc * d_hit`), tracked specular hit distance across all 6 `CS_RaytraceVBuffer_*` reflection trace variants, and fixed cross-command-list `ACCESS_SHADER_RESOURCE` hit-distance acceptance. *(Hardware D3D12 compute verified on RX 9070 XT; NVIDIA gameplay unmeasured.)*
  - Implemented live **AMD FidelityFX Ray Regeneration** (`amd_fidelityfx_denoiser_dx12.dll` v1.2.1 / SDK 2.4.0, `SIGNAL_INDIRECT_SPECULAR`, `ray_regeneration` / `REVIVE_FSR_RR`) running in place before the lighting reflection composite and FSR 4 Super Resolution, with 4-step FidelityFX SDK folder discovery, optional denoiser DLL preload, automatic pre-RDNA 4 fallback, and full `settings.ini` / `F10` / `launcher-web` UI + cross-vendor sanitizer integration. *(Live `FSR Ray Regeneration - 1.2.1` context creation & D3D12 dispatch verified on RX 9070 XT; gameplay unmeasured.)*
- **Wave 7 native engine hooks, hardware-adaptive pairing, depth-twin writeback elision, direct denoiser guides, async SIMD DSP & HLE `libHttpClient`, and repository-wide docs refresh:**
  - Added hardware-adaptive engine & runtime pairing (`REVIVE_ADAPTIVE_HARDWARE=1`, `REVIVE_TEX_UPGRADES_PER_FRAME`, `REVIVE_TEXTURES_FOR_SCREEN=auto`) scaling job batch contexts, pager warm pool, screen-resolution streaming distance, and byte-verified `+0x2243645` per-frame texture mip-upgrade convergence (`5 → 10 / 20` on `16+ / 24+ GiB` VRAM + `32+ / 48+ GiB` RAM) while protecting `<= 12 GiB` GPUs; expanded Intel/non-Zen2 native SSE4a `insertq`/`extrq` JIT thunks (`64 → 1,024` sites across immediate and REX-register forms with zero `RFLAGS`/`YMM[255:128]` perturbation) and pre-boot `fence_poll` `MONITORX`/`MWAITX` patching; and added opt-in `REVIVE_SUBRENDER_ASYNC_COMPUTE=1` pairing `4/3/2` native async compute contexts alongside `6/7/8` recording threads within the 12-ID tracking ceiling. *(Unit-tested & retail PE byte-verified; unmeasured in gameplay.)*
  - Restored `twin_in` full-overwrite compute elision on AOT-packed (`VICPACK1` `shader-pack.bin`) programs, added deferred `twin_out` dead-writeback & `UAV -> SRV/Common -> UAV` re-entry cancellation plus per-window planar `D24S8` depth-vs-stencil skipping (`REVIVE_TWIN_DEFER_OUT=1`), resolved reflection-denoiser G-buffer normal/gloss (`920 DW`) and specular F0 (`664 DW`) guides directly from bound descriptor tables with frame-origin + TLS viewport freshness checks, and added bounded `PieceToken`-generation-aware format-`53` packed RT index caching (`REVIVE_RT_PACKED_INDEX_CACHE=1`). *(Hardware D3D12 Debug Layer + GBV verified on RX 9070 XT; unmeasured in gameplay.)*
  - Enabled asynchronous DSP convolution reverb by default (`REVIVE_DSP_ASYNC=1`) with per-stream ticket FIFO serialization and AVX2/FMA `fft1024` (`1.14×` faster FFT, `< 1e-5` max error), replaced all 38 title imports of `libHttpClient.GDK.dll` natively in `vx-hle` (`REVIVE_HLE_HTTPCLIENT=1`), filtered intentional PLM suspend/close audio muting out of the no-output warning hook, and refreshed 20 tracked documentation files across the repository. *(Release unit-tested.)*

### Fixed
- **Live AMD FSR Ray Regeneration 1.2.1 activation fixes:** Aligned hardware depth (`0xBC0`) and pass-table stencil SRV offsets (`X32_TYPELESS_G8X24_UINT`, `PlaneSlice = 1`), restored the console reflective-pixel stencil predicate so water and translucent alpha reflections are preserved alongside 1-spp specular passthrough, added planar `(resource, plane)` D3D12 barrier tracking and packed `R9G9B9E5_SHAREDEXP` reflection composite synchronization, and preserved `ray_regeneration = on` on stamped AMD `settings.ini` files — verified live in-game on RX 9070 XT at 2560×1440 FSR Quality (60 FPS). *(Confirmed in gameplay — reference AMD RX 9070 XT system.)*
- **Console power-line and cable cascade shadow width parity (`REVIVE_WIRE_SHADOWS`):** Defaulted `REVIVE_WIRE_SHADOWS` to off so near-cascade cable shadows (`MSNC_VS_Cable_Cascade`, `7eefb872d56bb1d8`) match stock console shadow width (`REVIVE_WIRE_SHADOWS=1` opts into distance-widened cable shadows). *(Synthetic fixture / unit-tested.)*
- **Console-exact shader, water, shadow, and readback fixes (cherry-picked & verified from `#325`):**
  - Scaled raster `DepthBias` `256×` (`REVIVE_D16_BIAS`) when console `D16_UNORM_S8_UINT` depth targets are hosted as `D24_UNORM_S8_UINT`, matching $2^{-16}$ console depth-bias units; recovered full-resolution RT water reflection temporal resolve indirect dispatches (`draw/water.rs`); and restored distant lamp `TextureCubeArray` light profiles (`REVIVE_CUBE_ARRAYS`) without dead promoted 2D-array table slots. *(Synthetic fixture / unit-tested.)*
  - Hoisted road parallax UV derivatives out of divergent layer branches (`#1566`), classified DXIL quad-derivative unary opcodes (`83..=86`) as lane-dependent, replaced comparison sampler reduction bits cleanly (`(filter & !0x180) | 0x80`), guarded dynamic `ResourceHeap` read-only `MUBUF` vector loads on zero stride, corrected G-buffer `rt2` specular albedo decoding (`specSq * (2.0f - specSq)`) in `f0c91b4d2578f5bf` and 9-tap `R8_UINT` shadow-mask normalization (`* 1/9`) in `b1eb5db361c10621`/`c07823591d4c66c0`, waited for shadow pipelines (`REVIVE_SHADOW_WAIT`), corrected 256-byte padded D3D12 phone-photo readback pitch, leased depth-plane view slots per recording (`REVIVE_DEPTH_PLANE_LEASE`), guarded failed D3D12 fence waits (`#258`) and foreign mod windows, clamped DualSense `Weak` `0x26` trigger vibration (`<= 2`), and reported child exit before descendant stdio pipes close (`#259`). *(Synthetic fixture / unit-tested.)*
- **VRAM stability, split alias-pool heaps, RT slab segregation, and Intel/AVX2 CPU fast paths (cherry-picked & verified from `#325`):**
  - Added `<= 512 MiB` minimum-growth split alias-pool heaps (`REVIVE_ALIAS_HEAP_MAX_MB`, preserving AMD 3-heap Tier-1 separation) and retired-heap low WDDM residency (`REVIVE_ALIAS_OLD_HEAPS_LOW`), segregated compacted vs transient RT BLAS slabs (`REVIVE_RT_COMPACT_SEGREGATE`, `REVIVE_RT_SLAB_MB`) with LIFO staging-slab evacuation and transient OOM re-queueing, segregated sparse tile/RT card heap kinds (`REVIVE_GEOMETRY_CHUNK_MB`), evicted placed textures on pager unmap and last-owner drop (`REVIVE_PLACED_UNMAP_EVICT`, `REVIVE_PLACED_DROP_EVICT`), fixed over-target mip trimming, decayed VRAM pressure bounce backoff (`REVIVE_VRAM_ADAPTIVE`), and guarded `wcdemand` commit underflows. *(Synthetic fixture / unit-tested.)*
  - Added atomic `RFLAGS`/unwind-exact SSE4a `insertq` → native SSE2 thunk patching (`REVIVE_PATCH_INSERTQ`) and decoded instruction caching (`REVIVE_INSN_CACHE`) for Intel CPUs, bit-exact AVX2 texture tiling/detiling and DSP convolution (`REVIVE_INTEL_SIMD`), 64-way cache-line-aligned sharded texture lookup tables (`REVIVE_SHARDED_TEX_TABLES`), EcoQoS-exempt golden-ratio-strided parallel descriptor heap passes (`REVIVE_PARALLEL_HEAP_PASS`), copy-queue resident-before-tiles + `texture_send` overlap, DirectStorage per-worker `inflate_cache` spare buffer reuse, and version-bump-resilient `shader_cache::build()` hashing `pipeline.rs`. *(Synthetic fixture / unit-tested.)*
- **The launcher's Update button starts the installer cleanly (`#55`).** When launched by double-click, `FreeConsole()` left stale standard handles that caused Windows to refuse spawning the downloaded installer (`os error 50`). Standard handles are now cleared and the MSI update helper starts with null stdio. From r8, update once with the release's `.msi`.
- **Frame generation is smooth now (`#50`).** Its pictures were shown on the graphics queue, behind the game's next frame, so the game's own picture reached the screen right after the generated one and then nothing for twice as long (about 20 ms and 6–9 ms in turn): motion looked as choppy as without frame generation. The swap chain now presents on a queue of its own, and every picture goes out from there at even steps from when the card made it (about 10 ms each at 2x). The game's thread no longer waits in a present either, which made every other frame of the game's long with frame generation on. Measured on an RX 9070 XT, FSR frame generation 2x, seven-scene benchmark: 1 % lows standing 20 → 28–33 FPS, driving 17 → 26–29, in the city 18 → 37–43. `REVIVE_PRESENT_QUEUE=0` keeps the old way.

### Changed
- **Fewer pipeline compiles at area changes: every listed pipeline is made at the menu (`REVIVE_HOLD_ALL_PIPELINES`, on by default).** Pipelines never drawn in an earlier run used to be left to their first draw, and each one an area change needed held that frame for its whole compile (374 to 1,216 ms each in one run, up to 1.6 s with two in a row). Now every pipeline an earlier run listed (`created-pipelines.bin`) is made while the menu is held, as VODKA does with `prepareMode` `full` (ported from skuza-oss/vodka, GPL-3.0-or-later). A pipeline the title creates for the first time in play (listed by no earlier run) is compiled by the workers as soon as it is created, but its first draw can still wait for it; the next start makes it at the menu. Expect **one long first start after each update that changes the translation** (an estimated 12 to 16 minutes on an 8-core desktop CPU). Later starts skip the pipelines whose compiled file is on disk, except that the launcher sets `REVIVE_WARM_FROM_BLOBS=1`, which creates each of them from its file at the menu (an estimated 45 s for about 100k pipelines). The "compiling pipelines" panel can now show in play too, for a batch of 10 or more such pipelines. `REVIVE_HOLD_ALL_PIPELINES=0` (or VODKA's name, `REVIVE_LAZY_PIPELINES=1`) gives the quick start back, with those compiles in play. A list's missing pipelines are also started on the workers when it binds them, at normal priority, so several compile side by side instead of one after the other (`REVIVE_PIPELINE_ASK_AHEAD`, on by default, only where the title's watchdog is fed). The picture is the same. *(Synthetic / unmeasured in gameplay.)*
- **Shader loop-invariant code motion (LICM) has its own switch.** It used to run with the read-only buffer reads pass (`REVIVE_SHADER_OPT` bit 64), so it could not be measured on its own. It is now bit 1024, still on by default (the default value is now `1791`; `767` turns LICM off and leaves everything else on, for A/B tests of register use). Its limit of 96 values moved out of each loop now holds over all four clean-up rounds; before, it restarted every round, so up to 384 could leave one loop. A `REVIVE_SHADER_OPT` value set before this change needs 1024 added to keep LICM. Translations change only for loops that went past 96; the shader cache is rebuilt once because the default value changed. Synthetic / unmeasured in gameplay.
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
- **First start 2.3× faster.** On AMD the pipeline workers are capped at 8 only in play; while the game is held at its menu they use every logical processor (up to 24, and up to 16 on a 32 GB PC). A first start from nothing (about 76,000 pipelines compiled) took **6.4 minutes instead of 14.7** on a 16-thread Ryzen with an RX 9070 XT, with one caught driver-compiler crash in each run and the same frame rate afterwards. `REVIVE_PRELOAD_THREADS` still overrides the count.

---

## [2026.12.06-r4] — New Runtime Core, Launcher and In-Game UI

### Changed (Confirmed in gameplay — Series X, reference AMD system, 4K output, FSR 4 Quality, ray tracing on, no frame generation)
- **New runtime core.** The renderer follows the title's own memory and texture events (heap feed, texture events, pager) instead of watching memory page by page, with no per-frame GPU readbacks; a set of the title's shaders is replaced by hand-written ones. The seven benchmark scenes run at **35.2 FPS on average** (driving 31, standing 37–38), against **7–19 FPS** with the previous core.
- **Every pipeline is made at the start** while input is held (`REVIVE_WARM_FROM_BLOBS`, set by the launcher): no compile stalls after loading into the world. The first start compiles them all once (about 15 minutes, with a counter); later starts are short.
- **Ray tracing** costs much less than with the previous core.
- Layout: crates `runtime/crates/vx-*`, front end `runtime/apps/victory` (`revive-runtime.exe`), environment variables `REVIVE_*` ([runtime/docs/environment-variables.md](runtime/docs/environment-variables.md)). The previous core's `VICTORY_*` switches are gone.

### Added
- In-game **F10** settings menu and **F9** performance panel in the ReVIve look.
- **Launcher:** the in-game menu's look; *Game settings* with every option and start option; *First start* page (the one-time compile, importing an earlier install's saves and cache, *Rebuild pipelines*); launching blocked with instructions when the compiled replacement shaders are missing; the game at high process priority.
- AMD FSR 4 (RX 9000) or FSR 3.1 upscaling and FSR frame generation; DualSense over USB and Bluetooth; remappable keyboard and mouse.
- Benchmark harness `REVIVE_BENCH` ([runtime/docs/benchmark-harness.md](runtime/docs/benchmark-harness.md)).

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
