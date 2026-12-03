# Raster regression baseline

The preserved build is `40f0f0faa8090d7e96b62dad9f0b8329bd77fe3a`, built with the
`diag` profile and `diagnostics` feature. Its executable SHA-256 is recorded in
`%LOCALAPPDATA%/VictoryX/baselines/render-40f0f0f/manifest.json`. The
baseline directory contains a verified copy of the executable, symbols and
SDK DLLs. The manifest points to the isolated cache and the original run
manifests. Captures, logs, saves and SDKs stay outside the checkout.

The material and geometry defects remain open. Interactive reproduction is
paused while synthetic tests and the independent experimental DXR branch
are developed. Use the launcher profile from the relevant run manifest when
reproduction resumes.

## What reproduced

| Scene | Observation | Remaining question |
|---|---|---|
| Series S, outdoor police and indoor cutscenes | Rainbow blocks on the officer and on the older glasses-wearer adjacent to the person holding the child. The office close-up of the person with pink glasses also showed rainbow corruption. Several fresh runs with the same Quality profile showed clean faces. | The original rainbow frames lack a matching intermediate readback. |
| Series S, pink-shirt cutscene | A matched GPU readback showed a gray pattern across the pink-shirt character's face in both the 1280×720 FSR input and its 1920×1080 output. | The first producer of the bad colour is unidentified. Its relationship to the rainbow pattern is unverified. |
| Series S, Gone Fishing side angle | A screenshot shows long vertical strips from bird-like shapes above the water behind the boat on the right. FG, RR and RT were off. A later view lacked the strips. | The affected draw and its vertex data or shader-generated positions have yet to be captured. The same run's F9 readback came from the earlier indoor shot. |
| Historical pool and roof reports | Owner reported coloured skin or surfaces. | Those materials still need a matched reproduction and resource trace. |

The approved isolated save reaches the police, indoor and boat cutscenes
without manually advancing the Player prompt. The side-angle boat cue is
the person in the white shirt holding a bottle with water visible to the
right. CPU Present sample timestamps can bracket image acquisition. They
cannot identify the exact displayed frame.

## Experiments and limits

- The `ec13f02` global refresh counted candidates before upload recording,
  left 15,743 queued and ran with FG and texture no-wait enabled. It did
  not establish that the affected resource refreshed. The replacement
  selected-resource audit verified copy, fence and CPU descriptor
  publication for a startup test SRV. It did not identify a sampled
  SRV from a corrupt draw.
- Disabling the PC FidelityFX provider changed the title's rendering path.
  The translated title FSR path still ran. Skin corruption of a different
  pattern persisted, and separate Quality runs also produced clean target
  shots. The comparison did not identify an upscaler fault.
- Ordered mapping and disabling direct card reads did not conclusively
  resolve the geometry reports. Prior index warnings used inferred vertex
  limits and have not been attributed to an affected draw.
- The owner reported a renderer-patches before/after on `7a4eb9a` and a
  clean run of a friend's `811ec42` release package. The package source
  matches the local commit byte for byte. It contains no separate patch
  or effective launch profile.
- Offline profile verification showed that disabling the five renderer
  ports also changes the shader cache key. The isolated all-off cache
  lacked 26,069 shader variants and 93,812 pipelines. Setting only
  `VICTORY_PORT_CONSTANTS=0` preserved coverage of all 93,816 prebuilt
  pipelines. This profile was prepared without a visual run.

## Open hypotheses

- Material corruption could originate in untold memory writes, stale
  generations, a reused descriptor, decode or layout, or a later material
  or lighting pass. The readback constrains the gray-face case to the
  raster path before the PC upscaler.
- Geometry corruption could involve in-place vertex reads, GPU-written
  vertex data, indices, their mapping lifetimes, or shader interpretation.
  Commit `8b719f9` on a separate local history records an in-place CPU/GPU
  race on another reproduction. It has not been linked to the draw in
  the Gone Fishing screenshot.
- RT is unnecessary for the observed raster symptoms. The validated
  late-copy ordering, mapping checks, two-phase creation, memory limits
  and resource retirement remain part of the baseline.

For a future targeted check, use a fresh process with the verified
port-1-only profile or capture the actual failing draw first. Use F9 or
the external marker for a bounded colour readback, and select the source
geometry and binding probe using the producing draw's identity.
