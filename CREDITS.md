# Credits

ReVIve is built on other people's work. This file names the upstream projects
and developers whose work is in this source tree, what was taken, and under
which licence. Nothing listed here is presented as ReVIve's own.

- Third-party licence texts and notices are in
  [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- The runtime's own credits, as larp's README stated them, are in the table
  "Projects larp builds on" below.

## The runtime: larp

- **Project:** larp, community fork, maintained as **LarpCity** at
  https://github.com/larpcity/larp (before that https://github.com/gamingwithhomie/larp,
  **gamingwithhomie**; mirror https://codeberg.org/gamingwithhomie/larp).
  Its baseline is the larp source published by **CNF**
  (commit 1c2a608, kept as the fork's `stock-original` branch).
- **Licence:** GPL-3.0-or-later.
- **What was taken:** the whole runtime, `runtime/`, at tag
  v1.2.4-amd (commit 15c6efc), with the fixes from larp-amd below, plus
  cherry-picked shader/runtime fixes from LarpCity `main` (PRs #6313 cascade
  shadow tile list `RWBuffer<uint>`, #6131 one-wave lane pairs for group
  barriers in per-lane-exit loops, #6391 NVIDIA+Wine point-sample texel loads,
  #6324 zero-buffer fallback for unset root views & heap tables and VB/IB view
  clamping, #6307 native NVIDIA dual-CCD X3D preload worker affinity, #5655
  NVIDIA+Wine scratch-preview view-age gating against too-young texture views,
  #2259 multi-subresource `copy_into_block` layout resolution & fail-closed
  copy bracketing)
  and `lysergia25/larp` (`test-main-f1c798505a0d`: hardened `VICTORYX_LOOP_EXIT`
  per-lane stuck flag and LICM mutable private-global protection):
  the loader, the runtime services, the Direct3D 12
  back end with its event-driven memory model, the shader recompiler and its
  replacement shaders, the settings menu, input, FSR/DLSS and frame generation.
- **Contributors to the fork between the stock import and v1.2.4-amd** (git
  authors): 00jackwild00, 0nezer0, ABDULKADİR ATEŞ, Alejandro Vega, Allerek,
  Altroo, amazedturnip, ambrosia-works, Antoan Peychev, AntoanBG3, aptenstudio,
  Arno, az1111mb, BeegSchmooze, Berkay Muvaffak, biega-dev, BrandonCasa, Bruno
  Maeda, Bruno Magalhães, Bud-Open, c4k3ss, Callimann8, Christopher Helmbold,
  claude, compl3xity1337, dana, DanteP, Diego Spoleto Couto, Dr.Jumbled,
  DriifterSelf, egemego, ending3729, ExzoTikStyle, eyyun, feng, gabrielcorreabsb,
  gamingwithhomie, Gauss999, George, greedtv92, gunvalk, H-Bole, hederbrian,
  Helkio, HolyRoses, IndianStalker, Iván, iws322112, j, John Doe, JW.H., Kadir
  Ates, Kal0s-design, Kassadd, KelboLive, Kirk Sweeney, ktaylor9200,
  laranjeirajulianoo, larp-amd-fix, LarperLarpLarpson, local, Logan, Logard0,
  Lynat1k, Magn-coder, Maia, MariaHomeless, Mathi5, Mert Bak, mihalij, mikakod,
  Mike, Molier, MoonYueya, morphberry, nathan, Nicolas Ferreira, niiniiniintje,
  notaxeltv, nvdw1, Oliwier Kulczycki, oloStar1337, owsware, Oztürk Yunus,
  P2xe1, Pavan Rikhi, Pooldead, Pop993, PrincessStellar, r32601366, RedactedMule,
  Reece, Renega91, Robbie Groenewoudt, rtho782, RussianSanta12, Sahil A Singh,
  Sanjeev Kumar, Sans0001010, sh3nw4ld, skid, smacket, smacket-dev, SnakeD,
  SophieTheDoe, Ssionn, SteamEngineAmur, sulcov, susu, talfour, Thiago Diogo,
  turnip, UlisesVoxer, unluckiestly, vanya890, viceframe, victor,
  weidana678-star, xinxin, XueRuoMi, Yoshi-233, Yve, yyc160, zackorenberg, Zeref,
  ZerefDragnee1l, ZOT.

## Fixes from larp-amd

- **Project:** larp-amd, an AMD-focused fork of larp, https://github.com/iceboerg00/larp-amd,
  maintained by **iceboerg00**; releases `amd-4.6` (commit d9a350d) through `amd-4.7.3` (commit 3b762b79).
- **Licence:** GPL-3.0-or-later.
- **What was taken** (cherry-picked onto the runtime above): black in-game phone photos (8116a80, from laranjeirajulianoo's pull request 393);
  render targets of a frame reset let go after a respawn or an upscaler change (88c323f,
  5c926aa); RX 6000 crash after the loading screen (2d92bfd, from MrEikka/jaxe); the 4 GiB
  view guard and null views (f5642cc, ending3729's pull request 189); card waits in 1 s
  slices (ec87aa3, from Sasha's card-wait patch); small streaming categories keep their
  budget (part of 730235c, after oloStar1337's analysis); HDR luminance from the HDR display
  (877c2b3, sahilas-gif's pull request 235); PlayStation rumble slots (673008f, Yoshi-233);
  button prompts' automatic choice (d9a350d); two shader decoder fixes (4385d73, 5f4426e);
  from `amd-4.7`–`4.7.3`: AMD first-lane & non-uniform heap handle guards, inverted-branch
  simplification, secondary sampler LOD bias & anisotropy floor (after SousaTrashBin/larp),
  keep-display-on controller thread, AMD PCI generation detection & RX 6000/7000 glass prepass
  (after vodka-rdna), pipeline hold stall watchdog, buffer-view heap pass echo suppression
  (after larp-amd-refined), bucketed watch index and cached span snapshots, lock-free descriptor
  slot ready key (after skuza-oss/vodka), RT unbuilt-structure dispatch drop and compaction
  preservation across updates, decoded zlib RAM working-set cache, transient Windows
  DirectStorage read retries, per-2 MiB chunk cold-skip in shadow copy refreshes,
  culling-chain pipeline wait/non-skip protection (after DILIH `cullwatch`), exact per-meshlet
  output counts in `setMeshOutputCounts` (`meshexact` / `meshcounts`), `v_interp_p2_f16`
  high-half destination / clamp / output-modifier lowering (`interphigh`), dependency-closed
  submission splitting (`sendprep`), opt-in dedicated-thread submit-ahead offload
  (`submitahead` and `FenceRef` lifetime guard, after LarpCity PR #5706 / #3033), and opt-in
  parallel deferred command-list translation with adaptive A/B controller (`list/thin` and
  `list/thin/adapt`, after ReVictory, VODKA Wave 8, and tequila).
- **Authors of the commits taken** (git authors and co-authors): larp-amd-fix,
  laranjeirajulianoo, oloStar1337, Yoshi-233 and the contributors named in each commit.

## Optimisations from tequila

- **Project:** tequila, a larp fork, https://github.com/neon-agi/tequila, by **neon-agi**;
  commit 3b383a4.
- **Licence:** GPL-3.0-or-later.
- **What was taken** (each ported function says so in its doc comment):
  - On AMD APUs only, switched off with `VICTORYX_UMA=0`: the unified-memory figures of the
    card's memory in `vx-gpu` (the budget cap from the carveout and the shared memory, the
    budget as the card's own with half the shared one and the use as both), a fixed 128 MiB
    reserve, the target as the limit for placing copies in the card's memory, the alias
    pool's sharing only under a 10 GiB effective budget, host-copy packing on any UMA
    budget, the unified-memory sizes of texture heap blocks, upload buffers and arenas,
    host-copy heaps and their slack, warm upload spare heaps and spare scratch chunks,
    write-back L0 heaps counted as card memory, and a 512 MiB ceiling on the kept mip levels
    (the target-based limit is already at most 512 MiB, so it is an explicit safety cap);
    the SIMD copy that writes only the changed bytes (`diff_copy_wb`), the direct uploads of
    buffer objects' and taken rings' copies in write-back L0 or `GPU_UPLOAD` memory, the
    packing of those copies in copy heaps, and the write watch's skip of pages not written
    since a direct copy's last update; and the give-back of the pages only a taken buffer
    created without initial data holds, at its creation, committed again before anything
    writes there.
  - In the launcher, AMD APUs on native Windows only: the budget formula of unified memory
    (`uma_budget_cap`, as the runtime's), from which the console profile and the stream
    budget are sized on such a PC instead of from the BIOS carveout, and Strix Halo's device
    id and names.
  - On every machine, behaviour unchanged: the scoped refresh of a host copy's final ranges
    in `vx-gpu` (`finals::refresh`): only the entries inside the asked range are checked for
    ranges no longer final, the one-range case allocates nothing, missing parts are found
    without allocating, and the copied parts are marked under one lock.
  - In shader translation, output bit-identical for every input: the f32 value-range
    analyses of the bitcode optimiser in `vx-shader` (whether a value is finite,
    non-negative or never zero, and a bound on its size) and the folds they allow:
    `fcmp oeq x, 0` where `x` is never zero, and the zero tests of `legacy_mul` where they
    cannot change its value. Only the cases exact under every denormal mode were taken;
    tequila's `host_fast` cases were left out. Also the retyping of `i32` joins that only
    carry float bits as `f32` joins, which drops the bitcasts on a loop's edges
    (`retype_float_phis`; a join that takes a signalling-NaN constant or is read as an
    integer stays `i32`).

## Community rollup fixes (VODKA, vodka-rdna, tequila, larp-more-better, crsn-nightlight-fix, Sauce, Bogdy)

The following GPL-3.0-or-later community forks contributed targeted fixes and
optimisations cherry-picked onto this tree (each ported file retains its
attribution comment):

- **VODKA (`skuza-oss/vodka`, v0.9.0-rc.4):** adaptive blocking-flip frame
  pacing (`framepace.rs`, `VICTORYX_FRAME_PACING`), sun-tile unpromoted compute
  guard across all GPU vendors (#2571), night-window barrier (#4360), moiré
  secondary bias default-off (#3853), road headlight speckles (#1566), mirror
  filter weight preservation across split lighting passes (`7fc1ea0`), `Past46`
  lighting split sync default, shadow-pipeline wait (`shadow_container`),
  water transmission replacement (`6f225b641c5b0708`), hybrid-CPU worker
  topology (#4905), VRAM pressure backoff decay & `wcdemand` commit guards,
  DirectStorage `inflate_cache` reuse, `PRECISE_WAKE` FG spin tail, DXIL
  derivative lane-dependency fixes, and diagnostics-only `texevents::left`
  elision.
- **vodka-rdna (`VGLALALA/vodka-rdna`):** Tier-2 AMD alias-pool packing, 512 MiB
  heap split cap (#442), retired-heap low residency, segregated fullest-first
  2 MiB RT slabs, `VICTORYX_GEOMETRY_CHUNK_MB`, placed-texture eviction on
  pager unmap / last-owner drop, hair sun-tile shadow enablement, comparison
  sampler reduction bit replacement, far-lamp cube arrays, and foreign mod
  window filtering.
- **tequila (`recompdev/tequila`):** parallel 32-slot descriptor heap pass off
  EcoQoS (`VICTORYX_PARALLEL_HEAP_PASS`), `VICTORYX_COPY_MEMO` default-on,
  SSE4a `insertq` -> SSE2 thunk patching on Intel CPUs
  (`VICTORYX_PATCH_INSERTQ`), phone photo readback pitch fix, and PS5 Pro preset
  baseline.
- **larp-more-better (`larp-more-better/larp-more-better`):** temporal water
  reflection resolve (`draw/water.rs`) and `D16_S8` -> `D24_UNORM_S8_UINT`
  `256×` `DepthBias` scaling (`VICTORYX_D16_BIAS`).
- **crsn-nightlight-fix (`crsN/crsn-nightlight-fix`):** retail `1.0.2.1`
  night-window occupancy hook (`nightlight.rs`), near-range globe model fix
  (`globes.rs`), and `window_rooms.rs` shader lowering
  (`VICTORYX_NIGHT_LIGHTING`).
- **Sauce:** 64-way cache-line-aligned sharded texture tables
  (`VICTORYX_SHARDED_TEX_TABLES`), copy-queue / `texture_send` overlap,
  resident-before-tiles copy ordering, coalesced `mips_send` / `texture_drain`,
  per-recording depth-plane view slot leasing (`VICTORYX_DEPTH_PLANE_LEASE`),
  enhanced `SYNC_BUILD_RTAS` barriers, and RDNA 4 hit-guarded ray-query
  triangle getters.
- **Bogdy (v3.1.0 picks):** post-TDR recent-blob & `pack-v1.bin` purge
  (`VICTORYX_CACHE_PURGE_AFTER_TDR`), `CARGO_PKG_VERSION` removal from
  `shader_cache::build()`, and DualSense `Weak` `0x26` trigger vibration clamp.

## Projects larp builds on (as larp credits them)

| Project | Licence | What |
|---|---|---|
| **VIctory**, https://github.com/Marvisak/VIctory, by **Marvisak** and contributors | GPL-3.0-or-later | larp's foundation. |
| **Darner**, https://github.com/tyr0nsur/Darner, and contributors | GPL-3.0-or-later | DualSense HID, button prompts, `nv-profile`, HDR10, exposure, AMD `amdxc64` fixes, Z-ROX controller hold. |
| **XCL**, https://github.com/ivall/xcl, by ivall and contributors | GPL-2.0-only | Used by larp as a behavioural reference; no XCL code is in this tree. |

## Other projects

| Project | Licence | What was taken |
|---|---|---|
| **D3D12 Memory Allocator**, © Advanced Micro Devices, Inc. | MIT | `runtime/crates/vx-gpu/d3d12ma` (licence and notices in the folder). |
| **fast-bcpack**, https://github.com/SergeAx/fast-bcpack, by **Sergey Aksenov** (`@SergeAx`, `skuza-oss/vodka#470`) | MIT OR Apache-2.0 | AVX2/scalar BCPack BC1–BC7 texture decompression (`runtime/crates/vx-formats/src/bcpack.rs`). |
| **NVIDIA Image Scaling (NIS)** | MIT | `runtime/crates/vx-gpu/src/nis` (licence in the folder). |
| **AMD FidelityFX SDK**, https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK | MIT (API); AMD's licence (DLLs) | The API larp calls; the signed DLLs ship only in release packages. |
| Rust crates | see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) | Dependencies of the runtime and the launcher. |

## AI-assisted engineering

ReVIve is developed with substantial AI assistance. AI coding assistants wrote
and changed much of the launcher, the scripts and the documentation, and the
ReVIve changes to the runtime, under the direction of the project's
maintainer, who set the goals and decided what was merged.

## Project ReVIve contributors

The launcher, the scripts, the packaging and the ReVIve changes to the runtime
after its import on 2026-12-06 are the work of the Project ReVIve contributors.
