# Ray tracing, memory and Series X: the overhaul (2026-11-30)

Branch `rt-overhaul`, cut from main (0affb2a + 7bfe399). What was
checked, what changed, what is measured and what is still open. Measurements
named here come from the owner's run logs in `%LOCALAPPDATA%\VictoryX\logs`;
anything else is labelled as from the code or as not measured.

## Baseline (measured, before this branch)

Runs with the structure builder on (`structure builder runs` in the log):

| run | console | arenas after ~3 min | copies numbered | RAM (private / working set) | card | fps |
|---|---|---|---|---|---|---|
| run-20261127-175818 | Series X | 30,855 pages, 1,928 MB in 32 arenas | 188 | 30.7 GB / 18.0 GB (peak 32.2) | 11,980 MB of an 11,623 MB budget (103 %) | 10-19 |
| run-20261128-181038 | Series S | 19,804 pages, 1,237 MB in 22 arenas | 88 | 27.2 GB / 17.5 GB (peak 30.6) | 11,414 of 13,146 MB | ~28 (RR: 28 denoised a second) |

From run-20261128-181038's `memory breakdown`: "ray-tracing arenas' backing
(ours, at console addresses) 1472 MB" and "ray-tracing structures 1425 MB" (the
arenas' CPU sides), the same bytes twice, plus the arenas' card copies, which
the line also charges to commit ("the card's memory in use charged again").

Series X arena growth in run-20261127-175818, every 10 s: 16,533 → 24,815 →
... → 30,855 pages; copies 125 → 188 (about 24 a minute, of them about 14 a
minute title buffer copies); "faults in all" hit its cap of 2,048.

Series X against Series S without ray tracing (runs of 2026-11-28 and 11-30):
private 24.7-27.6 GB against 19.8-22.7 GB, card 11.9-13.3 GB against 9.4-10.5
GB. By part (run-20261128-142429 X, run-20261130-032858 S): the title's
committed memory 4,613 against 2,928 MB, its physical sections 7,090 against
4,560 MB, the card charged again 11,937 against 9,652 MB. Our own host copies
are not larger on X (2,822 against 3,444 MB). So Series X's extra memory is
the title's own larger footprint (13.8 against 7.6 GB of title memory) and its
larger GPU resources, mirrored once more on the PC; with ray tracing on, X adds
about 2 GB of arenas, held three times (see below).

## The suspected findings, checked

| claim | verdict | where |
|---|---|---|
| `Memory::number()` keeps strong `Arc<Shadow>`s, no reclamation | **true** (code). Also: the directory kept naming a copy after the title released its buffer (stale mapping). Fixed | `memory.rs` `copies`, `take_back`, `tend` |
| pages not tied to packed structures stay allocated all session | **true** (code: only `gone()` freed pages). Partly fixed: pages whose title memory was released are given back now; pages the builder wrote while the title's memory stays committed are still kept (they are the only place the structure is whole) | `look_again` |
| arena allocations charged more than once against commit | **true** (log above and `shadow::by_address`'s comment: CPU backing, CPU side, card copy). Switch `VICTORY_ARENA_ONE_SIDE` | `another`, `bring`, `take` |
| the 49,152-page limit (3 GiB) is not the whole RT footprint | **true** (code): it counts arena pages only. Outside it: windows (up to 512 × 64 KiB, each held three times), title buffer copies numbered (their own size), the directory (16 MiB, three times), and per view heap a run of 4,096 descriptors | `MOST`, `WINDOWS` |
| the 4,095 numbers could run out | **plausible, not reached**: 188 in 3 min on X; at the measured rate the title buffer copies alone would take hours. Numbers are recycled now | `numbering` |
| `another()` has no rollback when `upload::reserve` succeeds and the copy fails | **true** (code): 64 MiB of reserve leaked per failure. Fixed (`upload::unreserve`) | `another` |
| CPU shadows, staging and GPU resources duplicate data | **true for arenas** (above). Directory and windows: same pattern, small | |
| a view heap's run is found by the heap's address | **found here**: a heap made where a freed one was got the dead heap's slot run. Fixed (`HostHeap::id`) | `ready` |

## What changed

### Lifecycle (on by default: bug fixes, with tests)

- A numbered title buffer copy that the tables no longer hold
  (`shadow::still_held`) is taken back once a frame: its directory entries are
  emptied (the next access maps the buffer's current copy), the copy goes
  through `host::retire` (dropped after the submissions that may read it), and
  the number is given out again only when a `Cooling` marker retired the same
  way has been dropped. A reused number's heap slot is rewritten (per-number
  generation, per-heap generation written).
- Arena pages given back (packed structure gone, or the title released the
  memory) cool the same way before reuse. Before, a freed page went straight
  back to the free list while lists in the air could still read it.
- `another()` gives back its reserve if the copy or number fails.
- The view heap run is keyed by a unique heap id.
- The 10 s line `title memory by address: ...` now ends with: numbers in use of
  4,095, spare, cooling, given again; copies taken back; free and cooling
  places, used again; pages let go because the title released them; arenas not
  made; one CPU side.

Tests: `memory::tests` (7), the victory-gpu lib suite (674 pass).

### Arenas with one CPU side (`VICTORY_ARENA_ONE_SIDE=1`, off) {#arenas}

The merge of title memory writes the copy's CPU side directly and names
exactly the dwords that changed (`merge_runs`) for the next send; arenas are
not refreshed (they have no title memory of their own). Runs are never joined
across an unchanged dword: the card's side may hold a builder store there that
the CPU's side does not have, and sending the CPU's bytes over it would undo
it. Expected effect (from the baseline, not yet measured with the switch):
the "ray-tracing arenas' backing" part of the memory line goes to about 0, so
about 1.4 GB (S) to 1.9 GB (X) less private memory and commit after a few
minutes of ray tracing. Card memory is unchanged.

### BVH sizes: the tracer (`VICTORY_BVH_TRACE=1`, diagnostics) {#bvh-sizes}

The open question from `fork-ray-tracing.md` (Known gaps): the title reads a
new structure's compacted size from a small buffer one or two frames after
asking and copies the structure into a place of that size; a stale size makes
the copy run over its neighbours. Waiting for the asking submission
(`VICTORY_BVH_SIZES_WAIT=1`) did not mend it (upstream run light-15: 33 of 154
copies still stale, all recorded one frame after the ask).

What the code shows: the size is copied back through the ordinary path (the
builder's dispatch names the small buffer as written; the flight's landing puts
the GPU's bytes into title memory before the title is told of the flight's
fences). Nothing in that path is wrong on reading. What was never known is
where the ask is when the title reads: not yet sent (held behind a wait in its
queue, which `SIZES_WAIT` cannot reach: it acts only when the submission is
sent), sent and in the air, or landed.

The tracer answers that. Every ask carries a key in its list; the flight that
sends it, the frame, and its landing are noted; each copy is judged when the
slot's value is known. The 10 s line:

```
bvh sizes (VICTORY_BVH_TRACE) in the last 10 s: A asks, C copies judged: G good, S stale (U asked and not sent yet, I sent and not landed, L landed already), N of the stale ones with too small a size (K KB written past their place), ...; frames from ask to send 0/1/2/3+ [...] (never sent X), to landing [...], to the slot's change [...], to the copy [...]
```

How to read it: mostly `asked and not sent yet` means the asking list is held
in its queue past the point where the title reads (the fix is in the queue's
ordering of that list, not a global wait); mostly `sent and not landed` means
our flights land later than the title's frame pacing assumes (the fix is a
targeted settle of the asking flight before the title's next frame begins);
`landed already` means the title read the slot before the copy's frame from
somewhere else (then the read point must be found). Nothing is changed by
default until a run shows which.

### BVH sizes: the room the title made (run of 2026-11-30 15:58) {#bvh-room}

The published-size trace of that run (E2, Series S, ray tracing on) counted
4,214 copies, 1,217 with the slot reused by the copy, and 934 whose extent (by
the published size) overlapped another copy of the last four frames. That
window says nothing about lifetimes, so it was replaced by a test that does
not need one.

**The title places one list's compaction copies one after another.** The
distance from a copy's destination to the next destination of the same list
in the same frame is the room the title made for it. Both copies are placed by
one list in one frame, so both structures are live: room smaller than the
structure's size is a genuine overrun of the next one. Measured over the run's
log (`bvh trace` and `bvh call` lines; the script is not in the repository):

| room equals (rounded up to 256 bytes) | adjacent pairs |
|---|---|
| the slot's value **before** our size landed (the ring's earlier value) | 45 |
| the published size | 0 |
| neither (one case: room 0x6c00, published 0x13380, earlier 0x4800) | 1 |

At the title's own `CopyRaytracingAccelerationStructure` call the slot already
held the published size (`bvh call` lines: "holding" = published in every
case looked at). **So the title reads the slot before our result is in title
memory, and allocates by the value that was there before.** When that value
is smaller than the structure, the copy overruns the next structure
(52 of 70 in one 10 s window). Ring reuse is not the cause: the slot was its
own when the title read it.

**What reads it early: not yet known.** Fence signals are queued behind the
flights in order (`late_signal`), and bottom-of-pipe writes land after their
flight, so a fence wait does not explain it. One path does: a copy the
title records out of the slot (`CopyBufferRegion` or `CopyMemoryToMemoryX`,
for instance into a read-back buffer) whose destination has no host copy is
not done on the card (`place_copy` declines) but by the CPU **at
submission**. That is before the GPU ran the size program in the same
submission, or before an earlier flight that runs it has landed. The trace
now catches exactly that ("SLOT READ EARLY").

What changed (all diagnostics except the switch):

- The trace judges each copy by its room (`by the published size`, `by the
  slot's value before the size landed`, other) and logs only the short ones
  ("ROOM", with the call capture's history of the source). Copies of a
  source the builder wrote again after its ask are not judged by that ask
  (the generation check). Reaching into another batch's copy is counted
  apart and not called corruption (the earlier place may have been given
  back). `VICTORY_BVH_TRACE=2` logs everything as before.
- The title's copies out of a slot whose ask has not landed are followed to
  their submission: on the card, by the CPU before the size landed ("SLOT
  READ EARLY", with the value it read), after, or once their list ran.
- Asks, landings and copies are marked in a timeline (`VICTORY_TIMELINE`):
  if the slot copies above are not the path, the timeline shows what the
  title thread waited on before the copy.
- The call capture (`VICTORY_BVH_CALL_CAPTURE=2`) no longer logs every build
  (it reached its 20,000 lines early in gameplay): it keeps each
  structure's history (builds, slot changes, copies) and logs the anomalies
  with it: ROOM from the title's calls alone, TAKEN, a slot reused within
  one batch. `=3` logs everything.
- **`VICTORY_SIZE_COPY_LATE=1`** (off, A/B-able): a copy out of a buffer the
  builder stores results in that is not done on the card is done once its
  list has run (a bottom-of-pipe `Written::Copy`, in order with the list's
  other end-of-list writes and before its fences are set). That is the
  GPU's queue order. If the next run shows "SLOT READ EARLY", this switch is
  the fix to confirm: with it on, rooms "by the earlier value" should go to
  zero.

The window check this replaces assumed the published size is the copy's
write extent. That is still assumed: the copy program reads the same header
the size program sizes (`packed_len`), but its write extent was not
measured. A memory dump (`VICTORY_MEMORY_DUMP`) with `victory bvh-check`
gives the structures' real extents in the card's memory.

### Command allocators: the spares (`VICTORY_ALLOCATOR_SPARES`) {#allocator-spares}

E2: 31,796 allocators made, 31,507 let go; 28,788 of those because the 24
spares were full, 2,719 trimmed for memory. Retirements and new lists come in
bursts, so a fixed 24 throws allocators away that the next burst makes again.

- `VICTORY_ALLOCATOR_SPARES=<n>` (default 24, up to 1024), or `auto`: +8 per
  10 s window in which allocators were both made for want of a spare and let
  go for want of room, -8 per window with none let go and at least 8 spares
  never taken, within 24..128, back to 24 when the PC is short of memory.
  Named in `VICTORY_AB`, it switches between 24 and the number.
- Every 10 s: `command allocator pool in the last 10 s`: made for want of a
  spare, spares taken, let go for want of room, fewest and most spares, the
  most now and next, and the calls the spares' last cycles recorded. That
  last is a proxy for what they hold on to: D3D12 does not tell an
  allocator's bytes.
- Fixed: two retirements at once could both see one free place (checked,
  then pushed under a second lock); the check is repeated under the lock
  it pushes under. A non-retired allocator whose `Reset` failed stayed in
  the line of open ones and took the next list; it is now retired, passed
  by and let go (its lists have all run). Reset failures are counted apart
  from full spares.
- Not changed: retirement after 16 lists or about 24,576 calls
  (`VICTORY_ALLOCATOR_LISTS`, `VICTORY_ALLOCATOR_CALLS`), and the fence
  lifetime (an allocator is reset only when every list recorded on it has
  run).

### Changes of mapping: our part, by step {#mapping-ours}

Run of 2026-11-30 16:11 (fast, diagnostics, ray tracing off), frame 5923,
208 ms: changes of title memory's mappings held the mapping 145.7 ms in
1,010 changes. 135.4 ms of that was our own part ("guards, copies and views
told"), the guards' lock waits were 18.6 ms, and new card memory mappings
were waited for 17.1 ms. The PC had 1.3 GB free and the process took 173,077
page faults in that frame, so memory pressure is part of it. In the 5 s
lines around it, ours was 240-500 ms per 5 s and the kernel calls
(UnmapViewOfFile2, MapViewOfFile3, VirtualFree) 100-330 ms.

Our part was one timer. It is now split into texture read-backs told,
placed textures' descriptors told, views forgotten, what was in place let
go, and the guards' blocks looked through and opened, with a count of the
read-back tickets looked at. Each change walks every texture read-back ticket
under one lock (`texback::invalidate`, a `Vec` of weak references): with
30,000-45,000 changes per 5 s that is the first suspect, but it is not yet
measured. The next run says which step it is before anything is batched,
deferred or indexed.

### Runs of 2026-11-30 16:57-17:20: what they established {#runs-1657}

| run | build | what | result |
|---|---|---|---|
| J 16:57 | dev 50084eb-diag, RT on | `VICTORY_AB=60,VICTORY_SIZE_COPY_LATE`, trace, call capture | off minutes: 2,997 / 4,800 / 1,849 `SLOT READ EARLY`, 23 / 114 / 11 `ROOM`; on minutes: 0 / 2 (both 7 ms after the switch, copies recorded before it) and 0 / 0 |
| K 17:03 | dev 50084eb-diag, RT off | `VICTORY_AB=60,VICTORY_ALLOCATOR_SPARES`, 96 | made for want of a spare 1,500-2,700 → 250-590 per 10 s; let go for room 1,400-2,600 → 0-210; private 21.0-21.6 → 21.4-21.8 GB (noise); frame times not comparable (draws 3,600 against 5,400) |
| L 17:09 | dev 50084eb-diag, RT off | census 60 s, heap breakdown | a 520-710 ms frame at every 10 s line: `HeapSummary` under the heap lock (fixed: at most once a minute). Heap 2.8 GB committed. The line's "OURS 0 MB" was a diagnostics-build bug (fixed). |
| M 17:15 | release 1.0 50084eb (cgu 1), RT off | frame metrics | 43.7 fps, p50 21.6 ms, p99 38.7 ms, p99.9 47.9 ms, 1 % low 22.9 fps, 0.1 % low 20.4 fps |

**The early read is the copy at submission**: with the late copy on, no
slot was read early and no copy was given too little room. What remains
before it is on by default: a run with it on throughout, and the
reflections looked at. It was hardened first ([below](#late-copy)).

**Our part of a change of mapping was waiting**, not working: "what was in
place let go" was 132.7 ms of a 161 ms frame (326 changes, the changing
thread on the CPU 6.4 ms). `in_place_let_go` took the windows' and the
buffers' write locks on every change; a window is made under the windows'
write lock (with a card buffer created under it), and the buffers' write
lock made every thread look its buffers up again. Both are now looked
through under the read locks and written only when something in place is
there. The physical release was already deferred behind the fences
(`host::retire`). The new timers split read look and write take per lock.

### The late copy, hardened {#late-copy}

- **Narrow**: only a copy whose source touches a slot a program of a size
  stored into in the last six frames (`RECENT`, pruned each frame, at most
  16 K), whose destination has no host copy, and that is not done on the
  card. No registry kept for ever; a copy out of an old slot of the same
  buffer is done at submission as before.
- **Chained copies**: a late copy's destination is a recent result too, so
  a copy out of it is late as well, after it (the line's order).
- **Order**: `Late::Write` runs in the relay's telling loop after its
  flight's title memory is merged and its read-backs are done, in recording
  order with the list's other bottom-of-pipe writes, and before the fence
  signals behind the flight. The settle path does the same.
- **Addresses**: done with `copy_mapped`: a source page not mapped reads as
  zeros, and a destination not all mapped is left alone, as at submission.
  The title remapping either between submission and landing would change
  what a GPU copy saw on the console too.
- **Not done**: the copy program's write extent is still not measured
  (a `VICTORY_MEMORY_DUMP` with `bvh-check` would).

### Allocators: auto, and what they cost {#allocator-auto}

`auto` now stays at 24 while residency says the PC is short of memory and
for 30 s after a trim for it; does not grow while the spares' last cycles
hold 64 full cycles of calls (1.57 M) or more; and a lower most lets the
spares past it go at once. The pool line has the time and count of
`CreateCommandAllocator`, `Reset` and allocator destruction (last
release), so their cost can be weighed against the spares' memory.

### Runs of 2026-11-30 17:44-18:03, and what followed {#runs-1744}

- **N1** (dev 02cebd3-diag, RT on, `VICTORY_SIZE_COPY_LATE=1` throughout):
  0 `SLOT READ EARLY`, 0 `ROOM`; of 4,459 copies, the room was the
  published size in 558, the slot's earlier value in 0. With the copy late,
  the title allocates by the real size: the diagnosis holds.
- **N2** (release 02cebd3): a 611 ms frame with 430.5 ms of changes of
  mapping, 402.4 ms of it looking under the windows' **read** lock: the
  read-first look of 7f957ac still waited, for writers that made windows.
- **N3** (release 02cebd3, spares `auto`): pressure in 24 of 27 windows, so
  `auto` stayed at 24 throughout (as designed). Making, resetting and
  destroying allocators took 47-53 ms per 10 s in all.
- **M2** (release cgu16 50084eb): 43.28 against 43.45 fps (M), lows weaker
  in that one run: kept as profile `balanced`, `release` unchanged
  ([build.md](build.md)).

**Copies made outside the maps' locks** (fef21b4). A window (in place,
mapped, or a buffer in the PC's memory with another on the card) and a title
buffer's copy were made with the windows' or the buffers' write lock held,
so every reader waited for the driver. Now: looked up under the lock; the
range taken in `MAKING` (looked at and taken in one step under its own
lock; a copy being made over it is waited for alone); the lock let go; the
copy made; under the write lock, published, unless a change of mapping
marked it while it was made in place, or the buffer went (then let go and
looked up again). A panic while making gives the place up and wakes the
waiters. The write locks are timed while held, with where they were taken,
so the next long frame names its holder.

**Late copies, by submission** (6aa4bc0). A result (a slot, or a late
copy's destination) notes the list that writes it; `Host::submit` gives it
the submission's number, and it counts until that submission has landed
(`host::landed_through`). No frame expiry (six frames was a guess), no
clearing at a size (16 K cleared everything), and the look starts the
longest result's length below the range (eight candidates could miss a long
one). A list never sent lets its results go after 600 frames. Done late, a
copy tells the write journal and the card's sides of a host copy made of
its destination since. Not tested: a change of mapping between submission
and landing (the copy then reads and writes what is mapped at landing, as a
GPU copy on the console would at its time).

**Presentation backpressure** ("the title's presents that waited for ours
to send the one before", 501.3 ms in N2's frame) is the present waiting for
the frame before it to be sent; what delayed that frame is in the same
frame's other lines (the changes of mapping). Not separated further yet.

### Runs of 2026-11-30 18:29-18:55 (811ec42) {#runs-1829}

**Series X RT arenas (18:41, release).** 466,809 "arenas not made" were all in
the 140 s after loading, while the system's commit stood at 73.3 of 73.9 GB
(664 MB left; other processes held about 48 GB). `commit::critical()`
refused each new arena (rightly), and the memory tried again at every
builder dispatch. After that spell arenas went from 17 to 22 with no
refusal. During it 33-53 pages a frame had no copy (3-5 after): those builds
read 0 and lost stores, so the structures they built may be incomplete until
the title builds them again. Changed (726bb33): one try a frame while
refused; each spell said when it begins and ends, with its frames, the
builds that ran in it and the pages without a copy. No limit changed. A
clean-system Series X run tells how much of this is other programs' commit.

**Surface corruption: a lead, not a finding.** Every release run had 150-157
"a texture picked by index changed after its upload with nothing to tell of
it" (all at level 0; 85-133 of them with pages shown at other addresses).
Each was stale for 47 frames at the median and up to 444 before a look found
it. Looks stop after the first few unless `VICTORY_RECHECK_ALIASED` keeps
them on; a texture changed after that stays stale. Stale or half-updated BC
blocks would look like speckles, but nothing ties them to the skin yet.
`VICTORY_RECHECK_ALIASED` is now A/B-able for that test.

**Boats: no evidence in the logs.** No warning class is specific to it.
The candidates already in the code (`VICTORY_PAGE_MAP_ORDER`,
`VICTORY_SOURCE_RETRY`, untested) and `VICTORY_STALE_DRAWS` (diagnostics)
are the next run's tests.

**Late-copy results** (ee6256a): every write kept (keyed by start and
order), so a shorter write of the same place no longer hides a longer one's
tail; unsent results go when their list is reset (it ran or never will); the
frame backstop is a minute and says when it acts.

### Runs of 2026-11-30 19:12-19:32 (7a4eb9a) {#runs-1912}

**Confirmed**:
- Index-picked textures changed after upload with nothing told, per run:
  - Series S: 220 (baseline), 90 (`PAGE_MAP_ORDER`), 188 (`SOURCE_RETRY`), 214 (RT on).
  - Series X: 143 (RT off), 364 (RT on).
  - None of the runs kept looks on for aliased pages (`aliased_kept=0`).
- The skin corruption shows with RT, Ray Regeneration and frame generation off (owner's captures), so it does not need ray tracing.
- Series X RT (19:32): three spells without arenas, of 382, 58 and 368 frames. About 290,000 builds ran in them with 369,000 page accesses without a copy. Other processes held 41.4 GB of the system's 75.4 GB commit.

**Not established**: which texture the skin reads; whether its bytes are
stale, decoded wrong or shaded wrong; what stretches the Series S boats;
what makes the sailboat's hull black.

**The sweep** (bee6944, `VICTORY_TEXTURE_SWEEP_MB`, off). The looks that find
changed textures read three 16 KiB samples of a texture over 48 KiB, and
stop after the first few. The sweep reads uploaded index-picked textures
whole, round robin, within a byte budget a frame. One whose whole print
changed with none of its slots queued in between (nothing told) is uploaded
again and counted, with whether the samples saw the change. With it named in
`VICTORY_AB`, a run shows whether the speckles go in the minutes it is on: if
they do, stale texture bytes are the cause, and the count says how many the
samples could not have found.

### Runs of 2026-11-30 20:07-20:21 (61f4dd9) {#runs-2007}

**Confirmed**:
- Sweep with 32 MiB a frame, half the minutes on (A/B):
  - Series X: 4,852 textures changed with nothing told, 1,445 of them missed by the 16 KiB samples.
  - Series S: 2,882 and 1,023.
- So the sampled looks miss about a third of the untold changes, and the looks stop anyway.
- The face corruption shows with ray tracing off, so the BVH builder is not needed for it (owner's captures).
- The boats stay stretched with ray tracing off.

**Not established**: that the corrupt face is among those textures; that a
CPU print matching title memory means the card shows the right texels.

**Stale draws (20:21, Series S)**:
- Frame 7486: one buffer read through renderer port 1's view of the section had 175 differing bytes ("in place: nothing takes it"). It was compared behind the submission, so the title may have written it since; not tied to the boat.
- One index buffer had indices past its vertex views. It was only counted, not named. Now named (pipeline, frame, address) even when the bytes are title memory's.

**Texture capture** (`VICTORY_CAPTURE_DIR`, 3700eb7). A file `go` in the
folder makes the next texture pass:
- write `textures-<frame>.csv`: every slot with a placed view, its memory, bytes mapped, whole and sampled prints, whether queued, and the view's description words. Metadata only, no texture bytes;
- upload all those textures anew from title memory.

How to read it, if done while the face is corrupt:
- **Clears at once**: the uploaded copy was stale (an upload/aliasing fault).
- **Stays**: the fault is earlier (title memory's bytes, BCPack decoding, detiling) or later (the material shader).

The sweep's prints are now keyed by start and end, and forgotten after a
minute without renewal.

### Runs of 2026-11-30 20:3x-21:0x (21d2cf0) {#runs-21d2cf0}

**The capture's refresh did not prove anything.** It made every placed slot
due, but `texture::unchanged()` skipped each texture whose title bytes
matched the digest its host copy was filled from. A host copy that no longer
holds those bytes (overwritten on the card) was never refilled. Now
(ee4316c), for 120 frames after a capture:
- `unchanged()` says no, so every due texture is uploaded anew;
- the pass counts what it uploaded and what it did not (read through tables), and what still waits when the frames are over;
- a line says when the submissions begun by then have landed: from there, the card holds the uploads.

Still not covered:
- slots that are not placed views (not in `placed.by_slot`);
- a mapping generation check at the upload.

**The recurring index warnings were the check's own assumption.** One
168-index buffer (indices up to 62) was drawn by four pipelines. "Past the 8
(9) elements" counted against the fewest elements of any typed view the
draw read, and title memory's own indices were the same. Now: no inference
when the draw also reads raw or structured views, else the most of its
typed views.

**Inventory comparison (from the review)**: of 14,166 matching slots in two
captures of one run, 1,477 changed whole prints, 530 of them with unchanged
sampled prints (the two prints read different ranges: the sampled one only
three 16 KiB windows).

### Selected texture refresh

The global `ee4316c` experiment counted candidates before a copy was
recorded and used a submission high-water mark to announce completion. It
did not establish upload coverage or identify either rendering defect.

On a diagnostics build, point `VICTORY_CAPTURE_DIR` at a new absolute
directory outside the repository. An empty `go` writes the inventory only.
Once a candidate for the affected draw is known, write one decimal
`heap:slot` pair to `go`. Heap IDs and slot assignments are local to the
running process. Set `VICTORY_UPLOAD_AHEAD=0` and
`VICTORY_TEXTURE_NO_WAIT=0` before launch. The selected placed SRV is queued
with the normal texture budget. If the upload allocates staging, its first
scheduled refresh reads up to 32 MiB of fully mapped source under the
mapping guard and checks that detiling succeeded. Already-staged textures
continue through their normal upload path without a forced read.

The log records the selected descriptor key, host copy serial, destination
subresource range, successful queue signal, GPU fence completion, and a
subsequent CPU descriptor snapshot. Reserved textures also report held
levels and whether tiles are waiting. A matching CPU snapshot records what
that slot names at observation time. Determining the affected draw's actual
sample requires draw or shader evidence. Overlapping map and unmap
notifications identify changes reported for the selected source span. The
global epoch separately flags other or unclassified mapping activity.
A completed fence cannot establish texel values or rule out a later write.

### `victory bvh-check <folder>`

Reads a `VICTORY_MEMORY_DUMP` folder and reports structures that are not
right (see the command's help and `apps/victory/src/bvh_check.rs`): overlaps by
header size, pointers outside, nodes twice, boxes not finite or inside out,
wrong leaf kinds, instance matrices not finite or singular, instances naming a
missing or wrong bottom level, pages missing from the dump. Assumes node
pointers relative to the header (as the native-dxr branch does); says so if no
structure walks.

## Ray Regeneration: its inputs audited {#ray-regeneration}

From `raygen.rs`, `draw.rs` (`Inputs`), `victory-hle` `fidelityfx.rs`, and
AMD's `ffx_denoiser.h` and DX12 sample (FidelityFX-SDK on GitHub, read with
`gh api`).

| input | state | note |
|---|---|---|
| signal (resolved indirect light) | genuine | the title's resolve output, R9G9B9E5 unpacked; magenta never-written probe blocks zeroed |
| depth | genuine | the resolve's own depth view; converted to signed linear view depth with the upscaler's near/far (reversed) |
| motion vectors | genuine, likely current | the texture the title gives FSR; scale 1.0 (render pixels, title +0x5fc6ed8) over render size gives UV, "PreviousUV - CurrentUV" as the header asks. Whether it is written for this frame before the resolve is not proven (single texture) |
| normals | approximated | from depth (cross product of neighbours); the title's G-buffer normals are not known to the layer |
| roughness, material | approximated | 1 and 0; does not matter for diffuse |
| hit distance | approximated | constant 3 m: the probes keep none per pixel. It drives the denoiser's spatial radius; wrong near contact |
| diffuse albedo | approximated | 1 (denoised as irradiance) |
| specular albedo, specular hit distance | missing | only the diffuse signal is denoised |
| view matrices, camera delta | approximated (identity, 0) | **the weakest input**: with the camera moving, history reconstructed with an identity previous view does not land where the current pixel is, so disocclusion tests reject or keep the wrong history. The title's view matrices are not known to the layer |
| projection | genuine | built from the upscaler's camera (fov, near, far, aspect), unjittered, reversed |
| jitter | 0 | the title's jitter is its R2 sequence (known, `fidelityfx.rs`), but AMD's own sample passes `(-2jx/W, 2jy/H)` (NDC-sized, about 0 in pixels) where the header says pixels; not changed without evidence |
| reset | one frame late | the flag of the previous upscaling |
| exposure | not passed | the denoiser description has none |

Memory: inputs are written to buffers and copied into textures (about 3 ×
width × height × 8 bytes, ~22 MB at 1280×720); writing the textures directly
would save that and the copies. Not done: small next to the arenas.

## Not done, and why

- **The BVH size race itself**: the run of 15:58 established that the title
  allocates by the slot's value from before our landing ([room](#bvh-room));
  the path it reads by, and `VICTORY_SIZE_COPY_LATE` as its fix, need the
  next run.
- **Memory not attributed** (about 3.9 GB "beyond" in E2, with 40 GB of
  the system's commit held by other processes): the address-space census
  (`VICTORY_MEM_CENSUS_S`) and the heap book (`VICTORY_HEAP_BREAKDOWN`) say
  more, but were off in those runs. A run on a clean system with them on
  comes before any new counter.
- **Arena pages the builder wrote, kept while the title's memory stays
  committed**: they are the only place a built structure is whole; giving them
  back needs to know the structure is dead (the title freed or rewrote it).
- **Empty arenas given back**: arenas rarely empty (pages are not grouped by
  life); would need per-arena free lists and moving pages.
- **RT reflection correctness (brief item 3)**: no reflection-specific defect
  was found in the code read; the overlapping structures above are a known
  cause of wrong hits. The checker and the tracer come first.
- **Series X frame rate**: the extra cost is the title's own (higher
  resolution, more memory, see Baseline); nothing X-specific in the layer was
  found to fix.
- **GPU Upload Heaps, placed resources, DirectStorage**: not measured to be a
  bottleneck here.

## The run to make

See the final message of the session (env lines, A/B and what to do). The
lines to send back: `title memory by address`, `memory breakdown`, `bvh sizes`,
`bvh trace` (first lines), and the `bvh-check` output if a dump was taken.
