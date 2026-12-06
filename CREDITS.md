# Credits

VictoryX is built on other people's work. This file names the upstream projects
and developers whose work is in this source tree, what was taken, and under
which licence. Nothing listed here is presented as VictoryX's own.

- Third-party licence texts and notices are in
  [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- The runtime's own credits, as larp's README stated them, are in the table
  "Projects larp builds on" below.

## The runtime: larp

- **Project:** larp, community enhanced fork, https://github.com/gamingwithhomie/larp
  (mirror https://codeberg.org/gamingwithhomie/larp), maintained by
  **gamingwithhomie**. Its baseline is the larp source published by **CNF**
  (commit 1c2a608, kept as the fork's `stock-original` branch).
- **Licence:** GPL-3.0-or-later.
- **What was taken:** the whole runtime, `runtime/`, unchanged at tag
  v1.1.12-amd.2 (commit 470523c): the loader, the runtime services, the Direct3D 12
  back end with its event-driven memory model, the shader recompiler and its
  replacement shaders, the settings menu, input, FSR/DLSS and frame generation.
- **Contributors to the fork between the stock import and v1.1.12-amd.2** (git
  authors): ABDULKADİR ATEŞ, ambrosia-works, Arno, az1111mb, BrandonCasa,
  Bruno Magalhães, Bud-Open, c4k3ss, Callimann8, Christopher Helmbold, claude,
  compl3xity1337, dana, DriifterSelf, eyyun, feng, gabrielcorreabsb,
  gamingwithhomie, greedtv92, gunvalk, H-Bole, Helkio, HolyRoses, IndianStalker,
  Iván, iws322112, j, John Doe, Kadir Ates, Kal0s-design, Kassadd, Kirk Sweeney,
  ktaylor9200, local, Logan, Logard0, Lynat1k, Magn-coder, Maia, Mathi5, mikakod,
  Molier, morphberry, nathan, niiniiniintje, notaxeltv, nvdw1, Oliwier Kulczycki,
  owsware, Pavan Rikhi, Pooldead, PrincessStellar, r32601366, Reece, Robbie
  Groenewoudt, rtho782, Sanjeev Kumar, Sans0001010, sh3nw4ld, skid, smacket,
  smacket-dev, SnakeD, SophieTheDoe, Ssionn, SteamEngineAmur, sulcov, susu,
  talfour, unluckiestly, vanya890, viceframe, XueRuoMi, Yve, yyc160, Zeref,
  ZerefDragnee1l, ZOT.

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
| **NVIDIA Image Scaling (NIS)** | MIT | `runtime/crates/vx-gpu/src/nis` (licence in the folder). |
| **AMD FidelityFX SDK**, https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK | MIT (API); AMD's licence (DLLs) | The API larp calls; the signed DLLs ship only in release packages. |
| Rust crates | see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) | Dependencies of the runtime and the launcher. |

## AI-assisted engineering

VictoryX is developed with substantial AI assistance. AI coding assistants wrote
and changed much of the launcher, the scripts and the documentation, and the
VictoryX changes to the runtime, under the direction of the project's
maintainer, who set the goals and decided what was merged.

## VictoryX contributors

The launcher, the scripts, the packaging and the VictoryX changes to the runtime
after its import on 2026-12-06 are the work of the VictoryX contributors.
