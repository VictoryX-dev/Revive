# Credits

ReVIve is built on other people's work. This file names the upstream projects
and developers whose work is in this source tree, what was taken, and under
which licence. Nothing listed here is presented as ReVIve's own.

- Third-party licence texts and notices are in
  [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- The runtime's own credits, as larp's README stated them, are in the table
  "Projects larp builds on" below.

## ReVIve 130 community patches

**ReVIve Integration** contributed the ReVIve 130 patch series under
GPL-3.0-or-later. The [integration notes](docs/performance-preview.md#revive-130-integration)
identify the controller, renderer and launcher work adapted here.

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
  and `lysergia25/larp` (`test-main-f1c798505a0d`: hardened `REVIVE_LOOP_EXIT`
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
  - On AMD APUs only, switched off with `REVIVE_UMA=0`: the unified-memory figures of the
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
- **From Tequila v1.1.0** (commit 156812b6; GPL-3.0-or-later; parts of it from VODKA v0.9.0 and
  larp-more-better, as its own credits say), all on NVIDIA cards only and with no switch back:
  uploads in a list ahead of the frame's own instead of on the copy queue
  (`host.rs` `uploads_ahead`); ray tracing builds side by side on scratch of their own, with
  waits between them that name what they wait for (`rt_nvidia.rs`); the driver's command memory
  taken before the title starts (`allocators.rs` `take_memory_ahead`) and its background shader
  compiles ended then; what Streamline's frame generation is given and when it starts afresh
  (`slfg/handover.rs`); and per-program shader profiles
  (`vx-shader/src/emit/by_hash/nvidia_profiles.rs`).

## Fixes from jaxe

- **Project:** jaxe, a fork of this runtime, https://git.gtahub.st/MrEikka/jaxe, by
  **MrEikka**; commit 22318a8.
- **Licence:** GPL-3.0-or-later.
- **What was taken** (each port says so in a comment):
  - "All remaining" mips or slices after a non-zero start clamped to the texture in depth
    twin copies (735b23a), and the same clamp in our layout tracking.
  - The vertex range check of CPU-expanded rectangle lists summed in 64 bits (82b5623).
  - An unordered access barrier on a depth texture holds its colour twin until the list is
    reset (c3a9cd2).
  - 16-bit rectangle corners rounded to nearest even, NaN kept (735b23a).
  - In the loader, address space held next to the game image for our hook pages (c3a9cd2).
  - Copies of title memory reserved in card memory in one atomic step, and the share of the
    budget they may fill as a switch (`REVIVE_PLACE_LIMIT`).
  - Copies placed by the use before a mid-game frame reset for 20 s after it
    (`REVIVE_PLACE_AT_RESET`).
  - Mesh shaders of console 32-lane waves declaring `WaveSize(32)` on RDNA 4
    (`REVIVE_MESH_WAVE32`).
  - The pause between title wait polls held as low as jaxe's flat 1 µs cadence, as a switch
    (`REVIVE_WAIT_POLL_MAX_US`).
  - A DirectStorage submit waking only as many file workers as it brought reads (0d0dc76),
    as a switch (`REVIVE_DSTORAGE_TARGETED_WAKE`).
  - Texture upload arenas made by one thread while the others wait, and the next made ahead in
    the background, as a switch (`REVIVE_UPLOAD_ARENA_AHEAD`); jaxe took this from iPixzl's
    VODKA 0.6.1 streaming work (iPixzl/larp, GPL-3.0-or-later).
  - The priority of a pipeline worker a draw waits on, as a switch (`REVIVE_WAIT_BOOST`);
    jaxe's take on victory-bogdy V2.4's boost of the threads the title waits for.
  - Windows' dynamic priority boost kept though the title turns it off (c3a9cd2), as a switch
    (`REVIVE_PRIORITY_BOOST=keep`, now the default).

## Mesh outputs written once, from Xiaohu

- **Project:** Xiaohu, a related runtime, https://github.com/larpxiaohu/xiaohu-launcher;
  release 4.1.0, commit 3e0a7d7.
- **Licence:** GPL-3.0-or-later.
- **What was taken** (the port says so in its module notes): the pass that leaves a mesh
  program with one write of each of its outputs, with its tests
  (`crates/xiaohu-shader/src/emit/bitcode/mesh_once.rs`; here
  `runtime/crates/vx-shader/src/emit/bitcode/mesh_once.rs`), as a switch
  (`REVIVE_MESH_OUTPUTS_ONCE`). Changed here: a lane writes at the end exactly the outputs
  it wrote before, with no value made up for an output nothing wrote and no use of the
  counts, and the pass runs behind the clean-up.
- **Whose work it is**, as Xiaohu credits it (GPL-3.0-or-later):
  - **cokko22** (Heatwave): that a mesh program which writes each output once needs far less
    group memory on a Radeon.
  - **gamingwithhomie** (larp pull request 1447): the pass that does it, with its tests.

## Fixes from VODKA

- **Project:** VODKA, a larp fork, https://github.com/skuza-oss/vodka, by **skuza-oss**;
  commit da4549a.
- **Licence:** GPL-3.0-or-later.
- **What was taken** (each port says so in a comment):
  - 1024 stripes for the layer's descriptor record writes instead of 64, with the record's
    block mixed into the stripe (bc10254, which uses 4096).
  - A reader of a descriptor record parked until the writer wakes it, instead of sleeping
    1 ms, as a switch (`REVIVE_DESCRIPTOR_PARK`) (bc10254).
  - Plain DirectStorage file reads into a mip handle's transient buffer read straight there,
    not beside it and copied (7971c01).
  - Level 0 of a CPU-readable streamed texture detiled once per slice, for the title's CPU
    image and the upload alike (3377e4e); VODKA adapted it from EmanuelErnesto's
    larp-more-better/larp-more-better#219 (9e8c02b, GPL-3.0-or-later).
  - The lighting split's Part C waits until Part A has passed marker 0x46 unless told
    otherwise, and a request for no wait turns the 3-way and 4-way splits off (6fe66ca,
    VODKA's port of #2784, co-authored by lixonik).
  - The split lighting's Part A2 resuming with Part A1's own `dil` predicate, a worker starting
    the producer part before a part that waits for it, and a part's wait left out of its
    scheduling weight (6fe66ca, VODKA's port of #2784, co-authored by lixonik; f202b48), as
    `REVIVE_SPLIT_FIXES`.
  - The phase 11 split's Part A ending its render targets and running the title's cleanup
    call, and Part B repeating the scene colour UAV request (6fe66ca, VODKA's port of #2784,
    co-authored by lixonik; f202b48, where VODKA credits the latter to iPixzl's #3186), under
    the same switch.
  - Each split lighting part's own copy of the phase's viewport (f202b48; VODKA credits it to
    uttogg's #3051), under the same switch.
  - The mirror temporal filter weights Part A/A2 uploads, carried to Part B's context where the
    mirror is resolved (7fc1ea0, VODKA's port of skuza-oss/vodka#3543 by CHampppppppp), under
    the same switch.
  - The recording threads' fast pop kept off by default: its segment stamp that wraps instead
    of switching the bound off, no bound while a split producer must go first, and no wave
    reorder without hoist room (f202b48, e3ff0e0), for `REVIVE_SUBRENDER_FAST_POP=1`.
  - Translated ray queries read a committed hit's triangle and instance getters only behind
    the committed-triangle test, as a switch (`REVIVE_RQ_GUARD`, on) (6a18028).
  - The same guard in 13 replacement shaders that read those getters in every traced lane
    (d6710c4).
  - Branches on plain conditions in every program on AMD cards, not only the shadow
    classifier, with the walk over negations capped and run once more after the late merges,
    as a switch (`REVIVE_AMD_PLAIN_BRANCHES`, `all`) (6c80430, b58628c; silverspell03's
    #3969).
  - The ray-tracing counters (u252) of 6 replacement shaders compiled in only for the
    diagnostics build (d582f18).
  - Wave votes the branch into their block already answers, and selects nested on their own
    condition, folded in compute programs, as a switch (`REVIVE_EXEC_CLEANUP`, on)
    (`fold_exec_masks`, 60e4ffd).
  - GPU-detile scratch arenas: a mip goes into the fullest arena it fits in, not the first
    (25f7ef9).
  - Neighbouring tile mappings of a reserved buffer sent to `UpdateTileMappings` as one region
    (468eb24), with a switch to send one a chunk (`REVIVE_SPARSE_COALESCE=0`).
  - The write-watch staleness check stops at the first stale page and builds no list, and a
    refresh fills a list its thread keeps (ec760fe).
  - Slots of a shared small page of the streaming allocator kept out of reuse while a storage
    read still writes them (c21b51c), with a switch to free them at once
    (`REVIVE_PAGER_SLOT_REST=0`).
  - One maker a kind for the layer's placed-buffer heaps, a retry a second after a heap refused for
    want of memory, and an upload heap made ahead on a thread of its own as a switch
    (`REVIVE_HEAP_GROW_ONE`), from its `heaps.rs` (`needs_room`, growth lock, `Growth::RetryAfter`).
  - Windows of title memory outside buffers made with no lock on their table, asks that find
    theirs sharing it, as a switch (`REVIVE_LOOSE_UNLOCKED_MAKE`) (0585b40).
  - The texture readers chosen by a SplitMix64 hash of the page, so the 64 KiB-aligned textures
    of one 16 MiB window spread over them (f95c0ab).
  - The DirectStorage zlib cache freeing what it evicts after the shard's lock, a refused
    output allocation failing the request after the cache gives its blocks back instead of
    aborting, and clears of title memory no view meets returning at once (d494eb0).
  - The mip handles a drain sends marked under one lock, batched where VODKA defers them
    (c4a948a), with a switch to turn it off (`REVIVE_MIPS_SENT_BATCH=0`).
  - Mip read buffers kept by power-of-two size class for reuse, as a switch
    (`REVIVE_MIPS_READ_POOL`).
  - A count per bucket of the descriptor slots the texture registry knows, so that a slot it
    cannot know is torn down without the registry's lock (be442fa), as a switch
    (`REVIVE_TEXEVENTS_SHOWN_BIT`).
  - Its idea of naming every runtime-only switch, so that a launcher setting does not throw
    the warm pipeline manifest away (60e4ffd): our own names, with a test that keeps the
    switches only the HLE and core crates read on the list (`vx-gpu` `pipeline/manifest.rs`).
  - A pipeline worker passing over queued pipelines whose new shaders another worker is
    compiling, within a lookahead, as a switch (`REVIVE_COMPILE_DEDUP`) (e29d946).
  - Draws of world geometry left out while their pipeline is made, as an opt-in switch that
    lowers the picture (`REVIVE_ASYNC_GEOMETRY`, off by default) (6ac2444).
  - More room in the title's draw-record pool, inside the region it already commits, and
    scratch records once it is spent instead of an access violation (15449c1), as
    `REVIVE_RECORD_POOL`.
  - A first bind of a global table that waited for the writer looking at the written byte
    again before it drains, as `REVIVE_GLOBAL_TABLE_RECHECK`.
  - Batch B4, GPU correctness: the title's queued barriers flushed before an indirect clamp
    (0ed001f); the trail map and in-scattering dispatches run in parts (0f303afc7d91c03a,
    1a90e86251be0059, 731a39171b568298); a read unlock of the title's write-combined memory
    leaves the write locks' open counts as they are (79a6612, #5466); freed view slots retired
    in two phases, stamped only by a submission with itself, 4 frames
    (`REVIVE_SLOT_TWO_PHASE`) (8df4d24, after recompdev/tequila 49973e7); both operands of a
    legacy aliasing or UAV barrier held until the list has run (0baee1c, which took it from
    mynzjerko's larp f93a07e9 via ByBogdy); texture barriers around a placed view's alias
    copies (`REVIVE_ALIAS_COPY_BARRIERS`) (613d1d9) and, as a switch, one direct copy for
    textures alike but for formats of one copy family (`REVIVE_ALIAS_DIRECT`) (fb9c548);
    thin 3D layouts' mips report their own padded depth (25f7ef9); the relay stops landing
    flights once the device is removed (d0ac26f); reads of the card-owned frame heaps before
    the first flip take the card's copy, and a range past the address space counts as
    touching them (60e4ffd); ray-query bindings to the build their list can see, as a switch
    (`REVIVE_RT_VISIBLE_READERS`) (07bf934, #3295); one global UAV barrier past 32 scoped
    ones (da49dd6); the sun-tile guard's unpromoted bindings on every vendor
    (`REVIVE_SUN_TILE_GUARD`) (1280548, #2571); the constant-view counters counted only
    when a line reads them (45c0aaf); tile unmaps behind the copy queue's uploads, as a
    switch (`REVIVE_UNMAP_AFTER_COPIES`) (ad61e45).
  - A count of buffer copy changes apart from texture events, which the bind path's buffer
    memos stand under, as a switch (`REVIVE_BUFFER_SEQ_ISOLATE`) (8df4d24; VODKA adapted
    it from recompdev/tequila 49973e7 and larp-more-better v0.6.1).
  - Per-handle versions for mip handle exchanges, checked by a making under way, as a switch
    (`REVIVE_MIP_VERSIONS`) (bc10254).
  - A list's promoted table view that could not be made now (a null in its place) kept out of
    the list's slot cache and stage cache, so the next bind tries again (b3fd722); such a
    placeholder bound again from a per-list map of its own until it is worth making again,
    one slot a list rather than one a bind (3f1f5ef).
  - An XAsync completion routine read, and its queue held, before the call's status is
    published, so a waiter freeing the block cannot pull them away (79a6612).
  - A bound on a wait for the card that never ends, said in the stall report before the
    runtime gives up, as a switch (`REVIVE_CARD_WAIT_BOUND_S`) (`host/cardwait.rs`).
  - The audio DSP's convolutions on their own workers, two commands of a stream in flight,
    as a switch (`REVIVE_DSP_ASYNC`) (6afd6b4, with f57e5a4's priority).
  - Game-save updates applied off the title's thread in submission order, as a switch
    (`REVIVE_SAVE_BACKGROUND`) (ad61e45 `xgamesave/order.rs`).
  - Which commands of a deferred list only set state (b96831a `is_pure_state_op`), checked against
    our translation of each, for a count of such recordings on the frame line (`list/thin.rs`).
  - A title list's draw state and the idle host lists boxed, so a submission and the idle pool
    hand over a pointer, and the reset of a list whose state came cleared from the pool binding
    only its pipeline (823ce57).
  - A tag of the hash in each place of the placed views' shape index, so a search passes over
    other shapes without reading them, and two shapes per set in a thread's own list of
    shape numbers (8d16ed3).
  - The card's clock watching the fence a submission signals behind its lists instead of a
    signal of its own per send, as a switch (`REVIVE_CARD_CLOCK_OWN_FENCES=0`) (294efd7
    `ClockMark`).
  - A deferred recording of state commands only done at its close with no list of ours, as a
    switch (`REVIVE_THIN_EMPTY_ELIDE`), and frame generation's inputs of a recording the
    title gave up let go when its list of ours is (b96831a).
  - A title list's waits recorded again and its fills on the card in one list of ours ahead of
    it, as a switch (`REVIVE_MERGE_PRELUDES`) (94e8ede `record_prelude`, its standalone part;
    not its appending to title lists or its barrier folding).
  - The card's clock run only while something reads it, as a switch (`REVIVE_CARD_CLOCK`)
    (`card_clock_enabled`).
  - Host occlusion query heaps and read-back buffers pooled across host lists, given back at a
    list's reset and made ahead, as a switch (`REVIVE_QUERY_CHUNK_POOL`) (`ChunkPool`).
  - A submission sent whole instead of in early groups while two are still on the card, and a
    send-as-prepared weight of 512 up to 16 frame threads, as a switch
    (`REVIVE_SEND_AS_PREPARED_MAX_INFLIGHT`) (`should_split`).
  - A deferred submission's lists ahead of its first memory wait sent once translated, as a
    switch, off (`REVIVE_THIN_PREFIX_SEND`), with a gate of ours between it and global table
    rewrites so that it cannot hang, and the submitting thread translating the smallest of its
    lists while idle workers take the rest (`REVIVE_THIN_STEAL_SMALLEST`).
  - The prelude work of title lists not sent shared in one list of ours ahead of the next one
    sent, and the barriers of title lists holding nothing else folded into it, as a switch
    (`REVIVE_FOLD_PRELUDES`) (`PreludeWork`, `queue_prelude`, `queue_barriers`,
    `can_fold_here`, `note_barriers`, `record_batches`; its default path, nothing appended to
    a title list), and fence group ends with no list between them sharing one value, as a
    switch (`REVIVE_GROUP_MARK_REUSE`) (`plan_group_actions`).
  - A pixel program's difference of two quad reads that is a fine derivative lowered as that
    derivative, the fine patterns only, as a switch (`REVIVE_QUAD_DERIVS`) (250f2de,
    `fold_quad_derivatives`).
  - Its list of retired replacement shaders (`crates/larp-gpu/src/retired_shaders.rs`): those
    programs run as translated even when a file of one is in `shader-replace`, as a switch
    (`REVIVE_RETIRED_REPLACEMENTS`, on), with the zero-GS rectangle path that needs five of
    them following it (`REVIVE_ZERO_GS_RECT`).
  - Its defaults of the per-frame ray-tracing top level built for fast tracing
    (`REVIVE_RT_TLAS_FAST_BUILD=trace`, its `rt.rs`), of Windows' priority boost kept
    (`REVIVE_PRIORITY_BOOST`, also jaxe's), and of background workers not confined to a few
    cores of a CPU whose cores are all alike (`REVIVE_BG_TAIL_CORES=1` confines them as
    before) (its `placement.rs`).
  - Full pipeline preparation by default (v0.8.1, da4549a; its launcher's `prepareMode`
    `full` with `lazyPipelines` off): every listed pipeline and every one the title creates
    is made before the input is let go, not only those drawn in earlier runs, with lazy
    preparation an opt-out. Its `larp-gpu` `pipeline/make.rs` `lazy_pipelines` and
    `preload_on_creation` became `vx-gpu` `pipeline/make.rs` `hold_all_asked`, as a switch
    on by default (`REVIVE_HOLD_ALL_PIPELINES`, `0` to opt out), with its
    `LARP_LAZY_PIPELINES` as `REVIVE_LAZY_PIPELINES`.
  - The depth-plane twin of a depth texture with a stencil plane made when a shader view of
    the plane first asks for it, not with the texture (its lazy plane twin), as a switch on
    by default (`REVIVE_TWIN_TRIM`); its looser twin versioning is not ported.

## Fixes from larp-more-better

- **Project:** larp-more-better, a larp fork, https://github.com/larp-more-better/larp-more-better;
  commit 2f3d9c9.
- **Licence:** GPL-3.0-or-later.
- **What was taken** (each port says so in a comment):
  - The families of mask bit-walk loops its `bounded_loops` proves to end on their own
    (lowest-bit clears, `m & (m - 1)`, constant shifts), recognised on the console's scalar
    code so such loops get no iteration limit, as a switch (`REVIVE_BOUNDED_LOOPS`, on).
  - Where the vehicles' two-layer buffer pool's allocate and free lie in the title, from
    `vehfree.rs`'s account of a title job spinning 22 s in the free-list walk: named in the
    stall observer's title-thread samples and in crash reports (`vx-loader` `title_sample`).
  - `WaveSize(32)` for AMD compute programs that need no particular wave size, as a switch
    (`REVIVE_CS_WAVE32`, off) (309fb14, its R10 `fd58300`).
  - One thread at a time makes the host copy of a title buffer, the others waiting for it, as a
    switch (`REVIVE_ONE_MAKER`), from its `LARP_ONE_MAKER`.
  - Small host copies of title buffers placed in shared CPU write-back heaps instead of a
    committed buffer each, as a switch (`REVIVE_MIRROR_SLABS`), from its `copyslab.rs`, with
    ReVIve's rule that a range is never placed twice in place of its reuse of zeroed ranges.
  - DirectStorage fills of texture memory read by the texture thread as they land, with its
    `own_write` rule for which reader may read them, as a switch
    (`REVIVE_STORAGE_WRITES_AHEAD`).
  - An element pool's take that finds it spent returning empty instead of trapping
    (`poolfull.rs`), as `REVIVE_POOL_EMPTY_SOFT`.
  - A composite entity's child with a null vtable skipped instead of called (`crashguard.rs`),
    as `REVIVE_CHILD_GUARD`.
  - The stochastic reflections' destroy freeing an object both tile lists name once, the
    destroy guard alone of `rtultra.rs`, as `REVIVE_SR_DESTROY_GUARD`.
  - The task graph's batch-context pool made four times the title's count (`jobpool.rs`), as
    `REVIVE_JOBPOOL_SCALE`.
  - A watch on the record sets' 16-bit capacity overflow, and the option to drop a set's
    oldest records before it (`recguard.rs`), as `REVIVE_RECSET_GUARD`.
  - Its spin fixes for the title's recursive lock, job-queue pop and frame heaps' allocator
    (`hooks.rs`), as `REVIVE_TTAS_SPINFIX`.
  - Batch B4: a split indirect dispatch run in only as many parts as the largest render size
    seen needs, as a switch (`REVIVE_SMART_SPLIT`), from its own split by the size of the
    screen.
  - Host copies of buffers made ahead of the draws that bind them, on a worker, from the
    title's writes of buffer views, with its limits and counts (`bufahead.rs`), as a switch
    (`REVIVE_BUFFER_AHEAD`).
  - A count of the title's unbuffered file opens, and its read-only ones opened buffered,
    as a switch (`REVIVE_FILES_BUFFERED`) (`files/opens.rs`).
  - The join wake's spill to the linked pool and its descriptor-wait wake, and the main
    thread's priority, as switches (`REVIVE_JOINWAKE_SPILL`, `REVIVE_JOINWAKE_5DF640`,
    `REVIVE_MAIN_PRIO`) (`joinwake.rs`).
  - The title's own thread priorities retuned by thread entry, as a switch
    (`REVIVE_TITLE_PRIO`) (`placement.rs`).
  - The card's copy of a list's indirect budget zeroed at the end of the list's run, after its
    notes are copied out, and a recording that starts on such a copy doing no zero of its own,
    as a switch (`REVIVE_BUDGET_ZERO_AT_CLOSE`); with its tests, written for our lists. Our
    zero there is a copy from zeros (its `WriteBufferImmediate` path ran ahead of the copy
    out on an RDNA card in our test).

## Pipeline workers from VIctory Bogdy

- **Project:** VIctory Bogdy, a related runtime, https://github.com/ByBogdy/victory-bogdy,
  by **ByBogdy**; release `v2.4.0`.
- **Licence:** GPL-3.0 (version 3 only, per its NOTICE.md).
- **What was taken:** the share of the processors that compile pipelines in play, a sixth of
  the logical ones from 1 to 3 (`in_world_worker_cap`, there after MiniXS #501), for
  `REVIVE_WARM_BACKGROUND=auto` in `vx-gpu` (`pipeline/make.rs`, `play_workers_for`). The
  number only; the code is ReVIve's.

## Measurement and diagnostics from PengVIn

- **Project:** PengVIn, a Linux runtime for the same game, rad:z2K8fticzSEZb5PF9YDFk2GHY3V3b
  (Radicle); commit bd66bed.
- **Licence:** GPL-3.0-or-later.
- **What was taken** (each port says so in a comment):
  - Its benchmark summary's hitch rule, a frame time over `max(2 × median, median + 8 ms)`,
    as the `hitches` and `worst_hitch_ms` fields of `BENCH_FRAMES` (`vx-gpu` `bench_frames`).
  - Where the vehicle pool's per-object update and the title lock's acquire lie in the title
    (`vehicle_pool.rs`), named in title-thread samples and crash reports.
  - Its staging pool's memory of the most blocks in use over 300 s (7ae3cb1), for the texture
    upload arenas (`REVIVE_UPLOAD_HOLD_S`).
  - Its warm-up pacing: background pipeline work stands back 750 ms after an urgent compile
    or a frame over 1.5 times the usual plus 2 ms, as a switch for the pipelines made in play
    (`REVIVE_WARM_BACKOFF_MS`, `vx-gpu` `pipeline/make.rs`; 9293224).
  - Its wait history: the worst first-draw wait of a pipeline, decayed by 1/8 a run, times
    the runs that drew it, as the warm order of the next start, as a switch
    (`REVIVE_WARM_BY_WAITS`, `vx-gpu` `pipeline/waited.rs`; 9293224).
  - The once-a-minute count of the draw-record pool's fill (`at_pool.rs`), warned from 90 %.
  - The watch on the title's constant heap's free units (`constant_heap.rs`, its watch alone), as
    `REVIVE_CONSTANT_HEAP_WATCH`.
  - The vehicle pool's per-object update under its nodes lock for its whole length
    (`vehicle_pool.rs`, its lock alone), as `REVIVE_VEHICLE_POOL_LOCK`.
  - The render thread's fence poll asleep on the fence instead of spinning `Sleep(0)`: its
    places, registers and hash, as a switch (`REVIVE_FENCE_POLL_SLEEP`) (`fence_polls.rs`,
    `d3d12x/fence.rs`).

## Title guards and the crash exit from Xiaohu

- **Project:** Xiaohu, a related runtime, https://github.com/larpxiaohu/xiaohu-launcher;
  release 4.1.0, commit 3e0a7d7.
- **Licence:** GPL-3.0-or-later.
- **What was taken** (each port says so in a comment; every place was read again in the retail
  build and compared byte for byte before it was written down here):
  - More room in the title's pool of the things of the world that are there in full, 3,000
    for 1,500, as `REVIVE_OBJECT_ROOM` (`apps/xiaohu/src/object_room.rs`; here
    `runtime/apps/victory/src/object_room.rs`).
  - Its table of guards for places where the title ends or stands still, and six of the
    guards, as `REVIVE_TITLE_ENDS`: `lookup`, `model`, `interior`, `requests`, `uploads`
    and `saves` (`apps/xiaohu/src/title_ends.rs` with `late_lists.rs`, `lost_entity.rs` and
    `missing_parts.rs`; here `runtime/apps/victory/src/title_ends.rs` and its folder).
  - The limit for a crashed process whose own handler does not come back, as
    `REVIVE_CRASH_EXIT_S` (`crates/xiaohu-loader/src/crash_exit.rs`; here
    `runtime/crates/vx-loader/src/crash_exit.rs`), and the longer stub two of the guards
    are placed with (`call_stub_sized`, `crates/xiaohu-loader/src/detour.rs`).
- **Whose finds they are**, as Xiaohu credits them (all GPL-3.0-or-later):
  - **Darner**, https://github.com/tyr0nsur/Darner: that the pool of the things of the world
    that are there in full can run empty, and which one it is; that a request can be emptied
    while the game works on it; and that a list of loading work goes on behind its end.
  - **Larp More Better** (larp-more-better): that a save's patience is counted in frames.
  - **PengVIn**: that a search for a thing that is gone never ends.
  - **Kelvaroq-Resurrectum**: that the game asks whether no model is loaded.
  - **mythical-larp** and **VIne-xmem**, by way of PengVIn and **Suspect** (DKSus17/Suspect):
    that the game reads the bounds of interiors that are not made yet.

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
| **MFG Unlocker**, https://github.com/dashdogy/MFG-Unlocker, by **dashdogy** | MIT | Nothing in the source. The external mod that lets DLSS frame generation run on RTX 20 and RTX 30 cards; the launcher can download its v1.8.2 release, with NVIDIA Streamline v2.14.16 (MIT). Neither is bundled. |
| Rust crates | see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) | Dependencies of the runtime and the launcher. |

## Ideas from victory-bogdy

- **Project:** VIctory Bogdy, https://github.com/ByBogdy/victory-bogdy, V2.4.0,
  GPL-3.0 (version 3 only, per its NOTICE.md).
- **Taken:** the narrower last search of a texture heap
  (`runtime/crates/vx-gpu/d3d12ma/D3D12MemAlloc.cpp`) and the optional priority
  switches of the list translators (`runtime/crates/vx-gpu/src/list/thin.rs`).

## Ports from Xiaohu

The following were adapted from Xiaohu (GPL-3.0-or-later) for this runtime.

- **Darner** (TrustNo1/Darner, tyr0nsur/Darner; GPL-3.0-or-later), by way of Xiaohu: that AMD's frame
  generation wants each place's depth as the camera before saw it, and the shadow under a car the car's
  motion, or it draws both once more on the road. The way to tell and the limits in
  `runtime/crates/vx-gpu/src/fsrfg/earlier.hlsl` are Darner's (`REVIVE_FSR_FG_CAR_GHOSTS`, off by
  default until it was seen in the game).
- **Mandy** (GPL-3.0-or-later), by way of Xiaohu: the find, made with AMD's own library, that its frame
  generation makes a worse frame from a picture in a texture that shaders may write (`plain_picture` in
  `runtime/crates/vx-gpu/src/fsrfg.rs`, `REVIVE_FSR_FG_PLAIN_PICTURE`, on by default).
- Xiaohu's rest for pictures without a world (`XIAOHU_NO_WORLD_FPS`) as `REVIVE_LOADING_REST` in
  `runtime/crates/vx-gpu/src/loading_rest.rs`, with its timing and tests adapted. Not taken: its watch of
  the title's loading-screen byte, which this runtime has no counterpart of. Here a benchmark always runs
  at full speed.

## Ports from VIctory Bogdy V2.7.0

- **Project:** VIctory Bogdy, https://github.com/ByBogdy/victory-bogdy, by **ByBogdy**;
  release V2.7.0 (its published source, one commit, 2318db0).
- **Licence:** GPL-3.0-only (its `Cargo.toml` and NOTICE.md: "GPL-3.0-only as a whole"). The
  ported code is used under version 3 of the GPL.
- **What was taken** (each port says so in a comment):
  - The barrier after the window visibility culling dispatch (`BOGDY_AMD_NIGHT_BARRIER`, V2.6.0)
    as `REVIVE_NIGHT_WINDOW_BARRIER`: `runtime/crates/vx-gpu/src/barriers.rs`
    (`Wait::WindowVisibility`, `Wait::after_compute`) and `draw.rs` (`order_compute_output`),
    with its tests. victory-bogdy made it after the community's PR #72 to victory-bogdy (its
    issues #49, #50, #51, #62, #135: building windows and lights flickering at night); its
    NOTICE.md names no author for that PR. Here on every vendor, not AMD only.
  - The order in which kept mip textures are dropped (`BOGDY_TEX_KEEP_HOT`, V2.6.0) as
    `REVIVE_TEX_KEEP_HOT`, off by default: `victim`, the hot side of the keys and the marking
    of taken-back textures in `runtime/crates/vx-gpu/src/mips.rs`, with tests adapted from its
    own. Not taken: its steps of the VRAM guard and its byte hold (`BOGDY_TEX_KEEP_RECENT`),
    which this runtime has no counterpart of; its 10 s recent window is used for the order only.
  - Not taken: `BOGDY_COPY_SLAB_REUSE` (tied to an unexplained GPU hang there) and the changes
    that alter the picture (anisotropy, night shadow levels).
  - From later VIctory Bogdy V3.1.0 (`ByBogdy/victory-bogdy`, GPL-3.0-only, used under GPLv3):
    the DualSense `Weak` (`0x26`) trigger vibration amplitude clamp (`<= 2`) in
    `runtime/crates/vx-hle/src/modules/gameinput/ps5_trigger.rs`, and dropping
    `CARGO_PKG_VERSION` from `shader_cache::build()` (extended here to hash `pipeline.rs`
    directly so `NativeMeta` edits still invalidate stale caches). Not taken:
    `BOGDY_CACHE_PURGE_AFTER_TDR`, which targets a loose-file layout rather than ReVIve's
    append-only `pack.data`/`pack.index`.

## Upload and streamed-buffer allocation ideas from Xiaohu (GPL-3.0-or-later)

- **Xiaohu** and **Clancy** for the upload and small-copy heap standby work.
- **Beddie**, **vodka** and **vodka-continued** for waking upload heap waiters
  when a released range fits.
- **VCRR** (sh4rron/vcrr) for memoizing the longest free-unit run in streamed
  buffers.

## Graphics test build, 2026-12-22

The following work was adapted for this build under GPL-3.0-or-later.

- The tiled local-light water pass follows [Elijah-J’s contribution](https://github.com/skuza-oss/vodka/pull/2585)
  as integrated in [VODKA b487da3](https://github.com/skuza-oss/vodka/commit/b487da39f130d5f50d24be1eafbdd304084c4671).
  ReVIve retains its 32-lane waves and both descriptor heap sizes.
- Water pass ordering and loader support come from
  [HombaGay420’s VODKA port](https://github.com/skuza-oss/vodka/pull/2671)
  of [aptenstudio’s change](https://github.com/larpcity/larp/pull/6825),
  following [PixelFoundry2932’s investigation](https://github.com/larpcity/larp/issues/6799).
  This test build enables the change for the verified image by default.
- The volume texture layout follows [oVolkra’s VODKA port](https://github.com/skuza-oss/vodka/pull/991)
  of [LARP #4123](https://github.com/larpcity/larp/pull/4123).
  The BC5 and RGBA8 address regressions draw on
  [Exxxy’s tests](https://github.com/skuza-oss/vodka/pull/1628).
- The RDNA 4 foliage translation and offline comparison test follow
  [lalatarkas’s work](https://github.com/VGLALALA/vodka-rdna/pull/11),
  [LARP #3535](https://github.com/larpcity/larp/pull/3535) and
  [the five exclusions in vodka-rdna](https://github.com/VGLALALA/vodka-rdna/pull/63).
  The texture view tracking revises the earlier vodka-rdna copy check (`098203d`).
- The reflection lighting order follows
  [VODKA 7de8424](https://github.com/skuza-oss/vodka/commit/7de8424a4d108dd868cf8b025f5b03a2d759c763)
  after [Baboi2’s investigation](https://github.com/skuza-oss/vodka/pull/5123)
  and larp-ultimate v0.7 (GPL-3.0-or-later).
- The barrier before distant window draws follows BUZZARDGTA and Obuk0’s
  [VODKA #4360](https://github.com/skuza-oss/vodka/pull/4360), integrated in
  [ae22008](https://github.com/skuza-oss/vodka/commit/ae220087fe4f3a239ae85b5e062467bb7e8b3201)
  (GPL-3.0-or-later).

## Community VRAM, shader, water, and CPU picks, 2026-12-30

The following verified contributions were adapted under GPL-3.0-or-later (each ported file
retains its attribution comment):

- **VODKA** (`https://github.com/skuza-oss/vodka`, GPL-3.0-or-later): road parallax UV
  derivative hoisting (`#1566`, `9bd9f87`), DXIL quad-derivative unary opcode lane-dependency
  classification and replacement shader specular/shadow-mask arithmetic fixes (`1b022a5`,
  `951bb66`, `02b49c4`), `fold_uniform_wave_reads` live-block walk, shadow-pipeline compile
  waits (`REVIVE_SHADOW_WAIT`), comparison-sampler mip-bias `reduction == 1` filter check
  (`#4160`), contiguous bundle tail preservation (`#4007`), hybrid-CPU stream worker topology
  (`#4905`), VRAM pressure bounce decay + `wcdemand` commit underflow guards (`ccc1da2`,
  `4bda76b`), per-worker DirectStorage `inflate_cache` spare buffer reuse (`eaee8e6`), and
  rectangle/foreign-window presentation guards (`de38e0d`).
- **vodka-rdna** (`https://github.com/VGLALALA/vodka-rdna`, GPL-3.0-or-later): `<= 512 MiB`
  split alias-pool heaps (`#442`, `REVIVE_ALIAS_HEAP_MAX_MB`, adapted with minimum-growth
  placement while keeping AMD 3-heap Tier-1 separation), retired-heap low WDDM residency
  (`REVIVE_ALIAS_OLD_HEAPS_LOW`), segregated fullest-first 2 MiB RT slabs and staging-slab
  LIFO evacuation (`REVIVE_RT_COMPACT_SEGREGATE`, `REVIVE_RT_SLAB_MB`), segregated sparse
  tile/RT card heap kinds and `REVIVE_GEOMETRY_CHUNK_MB`, placed-texture unmap/drop eviction
  (`02b78ae`, `REVIVE_PLACED_UNMAP_EVICT`, `REVIVE_PLACED_DROP_EVICT`), comparison sampler
  reduction-bit replacement (`b2dfd4a`), far-lamp cube-array lowering (`dcc44c2`,
  `REVIVE_CUBE_ARRAYS`), and foreign mod window filtering (`bfdcf45`).
- **tequila** (`https://github.com/recompdev/tequila`, GPL-3.0-or-later): SSE4a `insertq` to
  native SSE2 thunk patching and decoded instruction cache on Intel CPUs
  (`REVIVE_PATCH_INSERTQ`, `REVIVE_INSN_CACHE`), parallel EcoQoS-exempt descriptor heap pass
  (`9837a4c`, `REVIVE_PARALLEL_HEAP_PASS`, adapted with normal thread priority and
  golden-ratio chunk striding), 256-byte padded D3D12 phone-photo readback row-pitch
  correction (`5caa26f`), and the idea of depth and motion vector copies that take turns for
  Streamline's frame generation (`35e9f0df`; written anew).
- **larp-more-better** (`https://github.com/larp-more-better/larp-more-better`,
  GPL-3.0-or-later): full-resolution RT water reflection temporal resolve indirect record
  recovery (`draw/water.rs`) and `256×` `DepthBias` scaling for `D16_UNORM_S8_UINT` hosted as
  `D24_UNORM_S8_UINT` (`REVIVE_D16_BIAS`).
- **Sauce** (`GPL-3.0-or-later`, community fork of `larpcity/larp`): 64-way cache-line-aligned
  sharded placed-texture lookup tables (`ffcf29b`, `REVIVE_SHARDED_TEX_TABLES`), per-recording
  depth-plane view slot leasing with fence-retired overflow heap spill (`af3b826`,
  `REVIVE_DEPTH_PLANE_LEASE`), and copy-queue resident-before-tiles + `texture_send` overlap
  (`5fd1990`, `b34bfb9`).
- **EngineHook** (`https://codefloe.com/shadowdev002/EngineHook`, by **shadowdev002**,
  `GPL-3.0-or-later`): bit-exact AVX-512 / AVX2 software occlusion tile depth rasterizer
  (`runtime/apps/victory/src/occlusion_raster.rs`, `REVIVE_OCCLUSION_RASTER`), unmasked SIMD
  batch-list sentinel fill hook (`runtime/apps/victory/src/batch_list_fill.rs`,
  `REVIVE_BATCH_LIST_FILL`), process-lifetime AMD AGS 6.3.1 `agsDriverExtensionsDX12_CreateDevice`
  integration (`runtime/crates/vx-gpu/src/ags.rs`, `REVIVE_AMD_AGS`, with C ABI layouts from
  AMD GPU Services SDK v6.3.1, `https://github.com/GPUOpen-LibrariesAndSDKs/AGS_SDK/tree/v6.3.1`,
  MIT License, Copyright (c) 2025 Advanced Micro Devices, Inc.), and two lossless DXIL bitcode
  passes in `vx-shader` (`REVIVE_HOIST_BRANCH_READS` single-predecessor diamond pure read-only
  load hoisting and `REVIVE_ONE_LANE_ATOMICS` wave-coalesced 1-increment UAV counter atomics).
  Its v3.2.0 mission script fixes are ported to `runtime/apps/victory/src/script_fixes.rs` and
  `script_fixes/` (`REVIVE_FIX_*`, off by default).
- **AMD FidelityFX SDK v2.4.0 (`ffx_denoiser.h` v1.2.1)**
  (`https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK`, MIT License, Copyright (c)
  2024–2025 Advanced Micro Devices, Inc.): C ABI descriptor layouts, surface format codes, and
  octahedral normal encoding (`EncodeOctahedronUNorm`) for FSR Ray Regeneration
  (`runtime/crates/vx-gpu/src/ffx/denoiser.rs` and
  `runtime/crates/vx-gpu/src/native_denoiser/ffx_pass.rs`).

This combined runtime is distributed under GPL version 3, including the
GPL-3.0-only contributions listed above. ReVIve’s own contributions remain
GPL-3.0-or-later. Bundled libraries retain their respective terms.

## AI-assisted engineering

ReVIve is developed with substantial AI assistance. AI coding assistants wrote
and changed much of the launcher, the scripts and the documentation, and the
ReVIve changes to the runtime, under the direction of the project's
maintainer, who set the goals and decided what was merged.

## Project ReVIve contributors

The launcher, the scripts, the packaging and the ReVIve changes to the runtime
after its import on 2026-12-06 are the work of the Project ReVIve contributors.
