# Ray tracing in this fork: what the title does and what has been built

Status, 2026-11-25, midday: **with `VICTORY_BVH_BUILDER=1` rooms get their
indirect light** (runs light-10, light-11, n19), for some 40 ms more of the
card's time a frame (the dorm: 75 of 90 ms busy against 34 of 64). Off by
default. **`VICTORY_AMBIENT=1`** puts an estimate of that light in its place
for next to nothing (below).

## What the title does

The title's indirect light (probes, bounce, reflections) and the
shadows of its lamps and sun are ray traced. Without them, anything the sun
does not hit directly is black: interiors, the shadowed side of a face, rooms
lit only by lamps.

The title does not use a ray-tracing API:

- Traversal is ordinary compute-shader code: a per-thread stack in shared
  memory, and loads through raw 40-bit addresses of title memory.
- The static world's acceleration structures ship pre-built in the title's
  data, in the console GPU's native node format (64-byte nodes: box nodes with
  four children and 16-bit float bounds, 128-byte box nodes with 32-bit float
  bounds, triangle nodes, instance nodes). They are unpacked on the GPU.
- A set of builder programs (from the title's `XboxBvhBuilder.dll`, 52 compute
  programs) builds and refits the dynamic structures on the GPU every frame.
- Only the per-node test is hardware: the instructions
  `image_bvh64_intersect_ray` and `image_bvh_intersect_ray`. One call tests a
  ray against a box node's four children (returning the hit children, nearest
  first) or against a triangle node (returning the intersection's numerator,
  denominator and barycentric numerators).

So mapping this onto the host's own ray tracing (DXR) is not practical: the
layer would have to know the geometry behind structures the title never
describes to it, and the traversal loops live in 64 of the title's own
programs. This fork runs the title's builder and traversal as translated
shaders and emulates the one instruction.

## What this fork adds

1. **The builder programs translate** (all 52, with host pipelines on the RX
   7900 XTX; the title creates 53 such pipelines). They pass buffer addresses in a spilled parameter table
   rather than in descriptors. Added: the spilled user-data table, root
   unordered-access views (translator and host binding), byte and 16-bit buffer
   accesses, and several control-flow shapes.
2. **Title memory by raw address from shaders.** A directory with one entry per
   64 KiB of title address space leads a shader to the layer's host copy of
   that memory; loads, stores, atomic add/sub and float min/max go through it.
   Before a dispatch the host makes ready the memory its root views and root
   constants name.
3. **The ray test, emulated in DXIL.** Four slab tests and a sorting network
   for box nodes; a watertight ray/triangle test for triangle nodes; both forms
   of the instruction. A plain Rust reference lives in
   `crates/victory-shader/src/bvh.rs`; tests run the emitted DXIL on the GPU
   over 311 ray/node cases and compare with the reference bit for bit.
4. **The trace and shading programs translate** (59 of 64 trace programs, and
   the irradiance-cache shading program). This needed lane masks treated as
   plain numbers on some paths, and exact forms for programs written for
   64-lane waves running on a GPU with 32-lane waves.
5. **A safety rule on the host side.** The builder's stages run only while
   every builder pipeline the title has created has a host pipeline; otherwise
   none run (`VICTORY_BVH_BUILDER=1` asks for it; `VICTORY_BVH_QUARANTINE=1`
   also keeps the builder's stores out of title memory, for a first test). A
   partly working builder wrote garbage bounds into title memory and crashed
   the title.

   With `VICTORY_PREBUILT_ONLY=1` (the launcher's default) its pipelines are
   the workers' to make. Until 2026-11-27 the first builder dispatch did not
   wait for them: it found 16 of 53 "being made" (loaded from the library a
   millisecond later), logged "the ray-tracing structure builder stays off",
   and never looked again, so with ray tracing on in the launcher nothing
   was built, every stage was dropped as "resting", the stand-in stayed on
   and Ray Regeneration was never called (runs 15:25 to 17:28 of that day).
   The first dispatch now waits for them (`VICTORY_BVH_WAIT_MS`, 10 s), and
   one still missing is looked at again once a frame.

## The structures (from dumps of the arenas, `VICTORY_MEMORY_DUMP`)

- Header, 64 bytes: dword 0 the version 6 in the low half and marks in the high
  (0x8000 bottom level, 0x4 compacted, 0x2 rehydrated, 0x100 still packed),
  dword 1 the size in 64-byte nodes, 3 the number of elements, 4-9 the bounds,
  10 the offset of the box nodes, 12 the root's node pointer, 13 the offset of
  the elements, 14 the offset of the parent table (from the header; the static
  ones' index counts the leaves too, so it is negative).
- An instance is 128 bytes at the top level's offset 13: a 3x4 matrix in dwords
  0-11, id and mask, flags, the root pointer (bit 30 set for static ones), the
  bottom level's address in 256-byte units.
- The static world's structures are shipped **packed ("dehydrated")** and
  unpacked in place, once, by DecompressHeader, Box32/Box16Rehydration and
  LeafRehydration when they have been streamed in (3,000 in the opening).
- Dynamic ones are built, their compacted size read back by the title from a
  small buffer, and copied to a place of that size.

## How title memory by address is held (`memory.rs`)

Pages of 64 KiB in arenas on the card, whole title buffers in their own copies,
pages with small title buffers as windows of title memory. The module's
comment has the rules. In short: what the builder stores stays on the card
(only small title buffers it was given to write come back); a packed structure
goes up whole when the builder comes to it; title buffers take its stores only
after it was given them as an unordered access view.

| variable | does |
|---|---|
| `VICTORY_BVH_BUILDER=1` | the builder's stages run |
| `VICTORY_BVH_WAIT_MS` | with `VICTORY_PREBUILT_ONLY`, how long its first dispatch waits for its pipelines (10000; 0: not, looked at again once a frame) |
| `VICTORY_BVH_FENCES=0` | no fences around the builder's buffer atomics (beloooo's 72e748ea has them too) |
| `VICTORY_BVH_SIZES_WAIT=1` | submissions that ask for structures' sizes are waited for (off: no help, slow) |
| `VICTORY_BVH_BOUNDS=0` | the builder's accesses are not bounded |
| `VICTORY_BVH_TRACE=1` | logs what sizes are asked, the submission that sent each and when it landed, when the slot changed, and judges each copy (diagnostics; the 10 s line `bvh sizes`, see [rt-overhaul.md](rt-overhaul.md#bvh-sizes)) |
| `VICTORY_ARENA_ONE_SIDE=1` | an arena keeps one CPU copy instead of two (off until measured; [rt-overhaul.md](rt-overhaul.md#arenas)) |
| `VICTORY_BVH_QUARANTINE=1` | nothing it stores comes back to title memory |
| `VICTORY_MEMORY_CARD_MB` | the most of it on the card (4096) |
| `VICTORY_MEMORY_DUMP=<folder>` | a file `go` there writes the arenas out (diagnostics) |
| `VICTORY_UPLOAD_LOW=0`, `VICTORY_LENT_HEAP=0` | lists' upload memory above 2^40, no view heap for lists without one, as before |

Every ten seconds the log has a line "title memory by address: ..." with pages,
dispatches, faults and what came, and (since the overhaul, [rt-overhaul.md](rt-overhaul.md))
the numbers in use of 4,095, copies of released title buffers taken back, places
cooling and used again, and pages let go because the title released their memory.

## Known gaps

- Dynamic structures overlap each other (8 of 65 good in run light-10, 48 of
  275 in light-15). Part of the cause, run light-11's trace (`VICTORY_BVH_TRACE=1`): the title asks for a new
  structure's compacted size, reads it one or two frames later without looking
  whether it is there, takes memory of that size and has the structure copied
  into it. Our submissions land up to two frames late; the title read what the
  slot held before, another structure's size, and the copy wrote over the
  neighbours. Waiting for a submission that asks (`VICTORY_BVH_SIZES_WAIT=1`)
  did not mend it and costs some 20 ms a frame (light-15): the title asks in
  every frame, and what it read was as old as before. Open; `VICTORY_BVH_TRACE=1`
  now says, per copy, whether the ask was not yet sent, in the air or landed
  when the copy was recorded ([rt-overhaul.md](rt-overhaul.md#bvh-sizes)), and
  `victory bvh-check` counts overlapping structures in a dump.
- What a structure that was written over says of its size sent the builder's
  copy of it through gigabytes of other structures; bounded now
  (`VICTORY_BVH_BOUNDS`). Pages touched that are not there: 2,500 a frame
  before, 90 after (the dorm).
- The card's time in the dorm with the builder (timing run light-13, title's
  commands 84 ms): `CopyForBVHUpdate` 13.3 ms in 63 dispatches (before the
  bound), traces 24 ms (`RaytraceVBuffer` 7.9, screen probes 6.4, irradiance
  cache 3.5, primary probes 2.3, shadows 1.6).
- Captures made on 2026-11-25 (builder on or off) hang the card in a replay
  (cause unknown; do not try).
- Five shadow-mask trace programs do not translate (a structure's address out
  of a descriptor picked from the heap by a computed index: the host would have
  to give a table of addresses by slot). The title did not create them in any
  run so far.
- An access to a page that is not there is lost (a read gives zero, a store is
  dropped).
- Not publicly documented, and assumed: the instruction's rounding, the order
  of two boxes entered at the same distance, and the result for a ray exactly
  through an edge.

## Without rays: the stand-in (`crates/victory-gpu/src/ambient.rs`)

Without structures every ray misses. The title's program that resolves the
diffuse light of its screen probes (the temporal resolve pass of its screen probes, list
184 of a frame) then leaves the sky's light outdoors, nothing indoors, and in
blocks of tiles what the probes' memory held. `VICTORY_AMBIENT=<share>` raises
it to an estimate right after that program: the title keeps, for its own screen
traces, the light visible surfaces send out (its screen-space radiance cache pass,
1280x720, the frame before); its mean in 64x36 cells is gathered at 160x90
points, each cell weighted by the share of the surroundings it covers, as a
directional value; each pixel takes it between the points by depth, with its
normal and a shade in creases. So level and tint follow the hour, the room and
its lamps. What the program left counts up to four times the estimate.

Where it can be put, and the crease shade, are beloooo's (VIctory-Belobug-AMD
06031237, 4f45ab88, cd9f78ce); `VICTORY_AMBIENT=constant:<level>` is that
fork's constant.

| variable | does |
|---|---|
| `VICTORY_AMBIENT=<share>` | the estimate, 1 all of it (unset: the title's own) |
| `VICTORY_AMBIENT=constant:<level>` | the same light everywhere |
| `VICTORY_AMBIENT_SHADE=<strength>,<metres>` | the creases (1,0.6) |
| `VICTORY_AMBIENT_AIR=<multiple>` | what the air scatters is bounded by a multiple of the light around (off: the brown veil in the day room stays with it, light-14) |
| `VICTORY_AMBIENT_WITH_RAYS=1` | the stand-in stays on while the builder runs (A/B against the title's traced light) |

It steps aside while the builder runs (every program of it has a host
pipeline). The log says so ("the stand-in for the indirect light steps
aside"), and every 10 s how many of the title's resolves of its indirect
light ran with the structures built.

## The log lines that show ray tracing runs

1. `the ray-tracing structure builder runs: all of its programs have host
   pipelines pipelines=53 waited_ms=...` (a "waits" warning instead names the
   programs still missing and why).
2. `title memory by address: ...; per frame N dispatches that read, M that
   build, ...` every 10 s: M above 0 is the builder building, N the traces.
3. `the stand-in for the indirect light steps aside`.
4. `the title resolved its ray-traced indirect light on built structures`,
   then `the title's resolve of its indirect light in the last 10 s:
   with_structures=... without=...`.
5. With `VICTORY_FSR_RR=1`: `FidelityFX Ray Regeneration: first denoise of
   the title's indirect light`, then `... indirect light denoised frames=...`
   every 10 s.
6. "draws and dispatches dropped per frame": "ray-tracing structure builder
   resting" near 0 (it was 30 to 600 a frame).

## Ray Regeneration on the traced light (`crates/victory-gpu/src/raygen.rs`)

`VICTORY_FSR_RR=1` (with the builder and `VICTORY_FSR` or `VICTORY_FSR_4K`) denoises the
diffuse indirect light with AMD's PC FidelityFX Ray Regeneration
(`amd_fidelityfx_denoiser_dx12.dll` from `VICTORY_FIDELITYFX_DIR`, called
through the ffx API, nothing injected). It runs at the same place the
stand-in uses, right after that temporal resolve pass, on the same
list:

1. A pass of ours reads the resolved light (R9G9B9E5 at root parameter 1,
   176) and the depth (0, 464) through the title's views. It writes the
   denoiser's inputs: the light as half floats with a hit distance of 3 m,
   signed linear depth in a right-handed view, and octahedral normals from
   the depth with roughness 1. Magenta blocks of unwritten probe memory are
   taken as black, as the stand-in takes them.
2. They are copied into textures of ours. With the title's motion vectors
   from its last FSR upscaling, moved to a shader-read state on the list,
   `ffxDispatch` denoises the indirect-diffuse signal. The view is the
   identity, albedo 1, and the projection is built from the upscaler's
   camera.
3. The result is copied back and packed into the title's image, and
   everything after the resolve reads that.

The title's own temporal resolve is not replaced; this is a second pass over
its output. `victory fsr-rr-probe` checks the DLL, the context and the
passes without the title. What has not been seen in the title yet:
whether the white patches and dark smears get better, the card time, and
whether the motion vectors of the previous upscaling are this frame's at
the resolve. See the README, section Ray Regeneration.

| variable | does |
|---|---|
| `VICTORY_FSR_RR=1` | the denoiser on the resolved diffuse light (off by default) |

## Where to look

- `crates/victory-shader/src/bvh.rs`: the reference for the node test.
- `crates/victory-shader/src/emit/lower.rs`: the lowering of the two
  instructions and of memory by address (`Lower::memory`).
- `crates/victory-shader/src/resource.rs`: address tracking for descriptors
  and raw addresses.
- `crates/victory-gpu/src/pipeline.rs`, `draw.rs`: the builder rule and the
  host side of root views and title memory.
