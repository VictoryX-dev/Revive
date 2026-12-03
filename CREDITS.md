# Credits

VictoryX is built on other people's work. This file names every upstream
project, fork, pull request and developer whose work is in this source tree,
what was taken, and under which licence. Nothing listed here is presented as
VictoryX's own. Where code was taken, the source file also says so, with the
upstream commit.

- Repository links are given as the source comments cite them (`owner/repository`
  on GitHub). They were not re-checked online when this file was written.
- "Licence" is the licence the source comment or the upstream project states.
  Where a fork states no licence of its own, the entry says "inherited from
  VIctory (GPL-3.0); not confirmed".
- Repository names are cited exactly, also where they contain the name of a
  title.
- Third-party licence texts and notices are in
  [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). Permissions the maintainer
  holds are recorded in [docs/PERMISSIONS.md](docs/PERMISSIONS.md).

## Upstream projects

### XCL

- **Project:** XCL, https://github.com/ivall/xcl, by ivall and XCL's developers
- **Licence:** GPL-2.0-only (XCL's published licence). It is used under a
  collaborative agreement between VictoryX and XCL's developers: VictoryX may
  incorporate XCL's code, provided XCL's work is properly credited and VictoryX
  contributes towards strengthening the community both projects are part of.
  A clarification on licence compatibility has been requested from XCL and is
  pending; see [docs/PERMISSIONS.md](docs/PERMISSIONS.md).
- **What was taken:** the emulation of console-only CPU instructions on PCs whose
  processor lacks them (CLZERO, CLWB, RDPRU, MONITORX/MWAITX, SSE4a EXTRQ/INSERTQ
  and others). This is what makes VictoryX run on Intel CPUs.
  - `runtime/crates/victory-loader/src/console_insn_decode.rs`: XCL's `insn.rs`
    (the decoder), unchanged.
  - `runtime/crates/victory-loader/src/console_insn.rs`: ported from XCL's `eh.rs`
    (`emulate_console_only`).
- A fix noted in the decoder is credited there to **Kalmarv** ("#209", as cited
  in `console_insn_decode.rs`).

### VIctory

- **Project:** VIctory, https://github.com/Marvisak/VIctory, by **Marvisak** and
  its contributors
- **Licence:** GPL-3.0 (the licence of this repository's runtime comes from it)
- **What was taken:** the runtime's foundation: the loader, the runtime services,
  the Direct3D 12 back end and the shader recompiler. VictoryX's `runtime/` is a
  modified fork of it.
- **Upstream pull requests cited in the code:**
  - #81 (**harrisotiropoulos-jpg**; the pipeline library save, through
    SeggsHaver/VictorEZ), `victory-gpu/src/pipeline/library.rs`
  - #193 (structured reads on NVIDIA), `victory-gpu/src/descriptor/host.rs`
  - #336 (descriptor heap size), `victory-gpu/src/descriptor/host.rs`
  - #384, #634, #637 (shader lowering), `victory-shader/src/emit/lower.rs`
  - #413, `victory-gpu/src/pipeline.rs`
  - #493 (root SRVs), `victory-gpu/src/pipeline/host.rs`
  - #566 (**ifBars**), `victory-shader/src/resource.rs`
  - #671 (copies of title-filled sources), `victory-gpu/src/list.rs`
  - #2009 (**PalmVIDev**, e0b70476), `victory-gpu/src/shadow.rs`
  - VIctory commits 86a5ed6 and f39c6c2 are cited in `victory-gpu/src/descriptor.rs`
    and `victory-gpu/src/shadow.rs`.

## VIctory forks

| Fork | Licence | What was taken (files or areas) |
|---|---|---|
| **fxceless/victory-fork**, https://github.com/fxceless/victory-fork, by fxceless and the contributors whose pull requests it carries | GPL-3.0-or-later (as cited) | The fork VictoryX's runtime line started from. CPU sets and fast-core placement (`victory-gpu/src/cores.rs`); the queue-behind idea, f85101b6 (`victory-gpu/src/queue/behind.rs`, `indirect.rs`); the idea in `host.rs` (39731795); the bitcode optimisation, c36971b2 (`victory-shader/src/emit/bitcode/opt.rs`, `shadow.rs`); the texture read-back, through later forks (`texback.rs`, `host.rs`, `pipeline/make.rs`); page-write tracking, e4245f3 (`watch.rs`); tests after #646 and #206 (`wave64_tests.rs`, `shadow.rs`); pull requests 1353, 1366 and 1376 (through aki-gta6/aki-runtime). |
| **Belobug/VIctory-Belobug-AMD**, https://github.com/Belobug/VIctory-Belobug-AMD, by **beloooo** (Belobug), with work by **romainhedouin** | inherited from VIctory (GPL-3.0); not confirmed | The `a-publier` branch was the baseline VictoryX imported on 2026-11-27. The ambient light stand-in (06031237, 4f45ab88, cd9f78ce; `victory-gpu/src/ambient.rs`); pipeline workers (18e57db8; `victory-gpu/src/pipeline/host.rs`); shader lowering (72e748ea; `victory-shader/src/emit/lower.rs`). |
| **avatarmanz/VIctory-7900XTX**, https://github.com/avatarmanz/VIctory-7900XTX (**mgrein** is credited for work there) | inherited from VIctory (GPL-3.0); not confirmed | Co-maintained the `a-publier` line VictoryX started from; the reaper's origin (through Grimkaaah and mandy; `victory-gpu/src/host.rs`). |
| **DexNom/VIctory**, https://github.com/DexNom/VIctory | inherited from VIctory (GPL-3.0); not confirmed | Ray tracing fixes (bc3cd4b0; `victory-shader/src/bvh.rs`, `wave64_tests.rs`, `draw.rs`); cube gradients and LOD (921d8d3b; `cube_lod_tests.rs`, `lower.rs`, `descriptor/host.rs`); sparse textures; dispatch threads (`lower.rs`); 5f4c3df4 (`victory-shader/src/emit/mod.rs`); the FidelityFX resource states (`victory-gpu/src/streamline/plan.rs`). |
| **myokex/victory-amd**, https://github.com/myokex/victory-amd, with **Spexivus**, **joroyt**, **tightfall** and **Joshua Odom** | inherited from VIctory (GPL-3.0); not confirmed | The guard over every view of a page; reads into title memory (Joshua Odom). |
| **FQY55kai/ZJOU-VICTORY**, https://github.com/FQY55kai/ZJOU-VICTORY | inherited from VIctory (GPL-3.0); not confirmed | Work credited in the runtime's history and in `runtime/docs/findings.md`. |
| **codec-d/cool_fox** | inherited from VIctory (GPL-3.0); not confirmed | Fallback heaps (641835a4), the residency guard and memory budgets (fabb872a, c64fc9b4, 08e4574d, e94d277a, ab75ac3, 18bdf79, f4b48ad; `victory-gpu/src/residency.rs`, `pool.rs`, `draw.rs`, `host.rs`); the Series S presentation (581b0cb9; `victory-gpu/src/compose.rs`); XMA refill (fabb872a; `victory-hle/src/modules/audio.rs`); DirectStorage staging (`victory-hle/src/modules/dstorage.rs`). |
| **crossducking/RAZDA4A-XEN** | GPL-3.0 / GPL-3.0-or-later (as cited) | Thread affinity (49cd123bed, 4aa59e69a3; `victory-hle/src/modules/affinity.rs`, `victory-gpu/src/title_affinity.rs`); the card-compare cadence (521ab884de; `victory-gpu/src/host/lean.rs`); the compile banner (b1f01dd028; `host/panel.rs`); the upload pool (4e6f7ed2e2, add7698bed, 6dcc320216; `host/uppool.rs`); the ambient constant (7c3d44e234; `ambient.rs`); write-watch details (77d7fd4421 and others; `watch.rs`); descriptor fixes (75333d7; `descriptor/host.rs`); buffer references (`host.rs`); the crossducking idea in `apps/victory/src/run.rs`. |
| **ProjectLeonida/mandy** | GPL-3.0 (as cited) | The reaper (c0ff3fe6; `host.rs`); scratch on the card (7b907de5; `host.rs`); join compares (f2037119; `host.rs`); pipeline panic catch, back-buffer renewal and fence check (89a08ac2; `host.rs`, `pipeline/make.rs`, `texback.rs`); written-texture tracking (8fb97487; `texture.rs`, `picked.rs`); streamed page writes (0cc6eee2; `watch.rs`); the BC7 dictionary reading (b589e0fe; `victory-formats/src/bcpack.rs`); a frame-generation idea (`LEONIDA_FG_HUDLESS`). |
| **aki-gta6/aki-runtime** | inherited from VIctory (GPL-3.0); not confirmed | Ports of fxceless/victory-fork pull requests (d9d1341; through mandy into `host.rs`, `texback.rs`, `pipeline/make.rs`); picked buffers (975f161; `picked.rs`). |
| **edsuuu/VI-BR-PORT** | inherited from VIctory (GPL-3.0); not confirmed | Join compares (2f59f1d; through mandy into `host.rs`). |
| **Grimkaaah/Victory-Grimkaaah** | inherited from VIctory (GPL-3.0); not confirmed | The reaper (f2586ef; through mandy into `host.rs`). |
| **SeggsHaver/VictorEZ** (VIctory-NVIDIA / foxhound), with **foxhound**'s fixes | GPL-3.0 (as cited) | NVIDIA DLSS through Streamline (3aa76c9; `victory-gpu/src/streamline.rs`, `streamline/abi.rs`, `streamline/plan.rs`, `victory-hle/src/modules/fidelityfx.rs`, the launcher's profile); 32-lane waves and the loops fix (`victory-shader/src/emit/mod.rs`, `lower.rs`); card steps (`host/card_steps.rs`); fences (`fence.rs`); the pipeline library save (`pipeline/library.rs`); water light (`pipeline/make.rs`); `shadow.rs`. |
| **trustno1-coder/VIctory-NVIDIA**, with **101Leafy** | GPL-3.0 (as cited) | Written-texture handling (dbba4ad7; through mandy into `texture.rs`); the BC7 dictionary fix (f9de61c5; `bcpack.rs`). |
| **luisaugustz/VIctory**, branch `belo-rx-v10`, work by **icecreammule277-dot** | inherited from VIctory (GPL-3.0); not confirmed | Write-combined read-back (ce57e9f; `victory-gpu/src/wc.rs`). |
| **MTrv0/VIctory-AMD-UM** | inherited from VIctory (GPL-3.0); not confirmed | Compared for `wc.rs` (d541332); memory sections (`victory-hle/src/modules/xmem.rs`, the switch reference). |
| **nyalone/gta6-victory-pc**, with **DTsordas** | inherited from VIctory (GPL-3.0); not confirmed | Memory section splitting (e1d66ca) and a raw-view path (561d609), as named in `runtime/docs/victoryx-switches.md`. |
| **PalmVIDev** | inherited from VIctory (GPL-3.0); not confirmed | Address-range handling (e0b70476; `victory-gpu/src/shadow.rs`). |
| **Geckomacabre** and **cxy0072019-sketch** | inherited from VIctory (GPL-3.0); not confirmed | The texture read-back ("boats float"). |

## Other projects

| Project | Licence | What was taken |
|---|---|---|
| AMD's address library (**addrlib**), as shipped in Mesa (`src/amd/addrlib`), © Advanced Micro Devices, Inc. | MIT | Texture layout algorithms and swizzle patterns of the console GPU: `runtime/crates/victory-formats/src/texture.rs` (notice in the file). |
| **FFmpeg** (`libavcodec/wmaprodec.c`, `wmaprodata.h`) | LGPL-2.1-or-later | The WMA Pro frame decoder that XMA2 uses, and its tables: `runtime/crates/victory-formats/src/xma.rs`, `xma/tables.rs`. |
| **BCPack format tables** | see [docs/PERMISSIONS.md](docs/PERMISSIONS.md) | `runtime/crates/victory-formats/src/bcpack-tables.bin`, arrived with the VIctory baseline. |
| **NVIDIA Streamline** (SDK 2.14 headers), https://github.com/NVIDIA-RTX/Streamline | MIT, as NVIDIA publishes it (not checked offline) | The part of its C ABI that `victory-gpu/src/streamline/abi.rs` calls, written down by hand from the headers. No NVIDIA file is in the repository; the library is loaded at run time from a folder of the user's. |
| **AMD FidelityFX SDK** API, https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK | MIT | The API shape `victory-hle/src/modules/fidelityfx.rs` serves; the DLLs ship only in release packages. |
| **AMD-NR** (an OptiScaler fork), https://github.com/3zwr1/AMD-NR---OptiScaler | its own | An optional external add-on the launcher can set up (`launcher/src/addon.rs`). No code of it is in this repository. |
| Rust crates | see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) | Dependencies of the runtime and the launcher. |

## AI-assisted engineering

VictoryX is developed with substantial AI assistance. AI coding assistants wrote
and changed much of the code, the tests and the documentation, under the
direction of the project's maintainer, who set the goals and the rules (no game
data in the repository, every change behind a switch, results labelled honestly)
and decided what was merged. Changes were checked by independent reviews,
by tests including hardware fixtures on real GPUs, and by gameplay sessions on the
maintainer's hardware.

## VictoryX contributors

The launcher, the scripts, the packaging and the changes to the runtime since
2026-11-27 are the work of the VictoryX contributors.
