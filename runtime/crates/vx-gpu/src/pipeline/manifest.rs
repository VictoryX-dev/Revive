//! The warm manifest: for each title pipeline made in an earlier run of the
//! same build, the name of its blob on disk (`super::blobs::name`), so that a
//! start after the first passes over a pipeline made only for its blob
//! (`super::make`, `Pending::make`) without translating its shaders or
//! describing its host pipeline (`HostPipeline::new`) to learn that name.
//!
//! A blob's name is a hash of the host description, which follows from the
//! title pipeline's key only for one build of everything between them: the
//! executable (translator, root signatures, the host's description of the
//! state), the translation's settings ([`translation_settings`]), the
//! shader replacements, the driver, the static samplers' places
//! (`super::samplers`), the host's D3D12 runtime and the environment's
//! switches. The file holds a hash of all of them ([`Parts`]); a file of
//! another identity is not read, and the next save writes it anew. A name
//! with this run's own sampler places is never kept ([`note`]). A pipeline
//! passed over by the manifest still has its blob checked on disk
//! (`super::blobs::on_disk`), so a missing or deleted blob is made as before.
//!
//! The file, `warm-manifest-v1.bin` beside the blobs: [`MAGIC`], the
//! identity (32 bytes), then records of 32 bytes: the title pipeline's key
//! and its blob's name, 16 bytes each (both are 32 hex digits). A torn last
//! record is ignored; of two records of one key the later wins. It is written
//! whole, to a temporary name renamed over it, by whoever saves the list of
//! creations (`super::blobs::save_created`), when something changed.
//!
//! `REVIVE_WARM_MANIFEST` (read as `vx_core::switch::word_in` reads a word):
//! unset, empty, `1`, `on`, `true` or `yes` on; `0`, `off`, `false` or `no`
//! off; `verify` makes each pipeline the manifest would pass over anyway and
//! warns of an entry whose name differs. Any other value warns and is on. Off
//! with the blobs off (`REVIVE_PIPELINE_BLOBS=0`) or kept in process.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;

const FILE: &str = "warm-manifest-v1.bin";
const MAGIC: &[u8; 8] = b"VICMAN01";
/// The first of the identity's parts: a change of the format or of what a
/// name follows from changes it.
const VERSION: &[u8] = b"warm-manifest-v1";
const IDENTITY: usize = 32;
const HEADER: usize = MAGIC.len() + IDENTITY;
const RECORD: usize = 32;

/// Variables of these names change nothing a blob's name follows from:
/// runtime knobs, launcher/UI/input settings, logging, and this switch itself.
const RUNTIME_ONLY: &[&str] = &[
    "REVIVE_KEEP_SRV_LAYOUT",
    "REVIVE_NIGHT_WINDOW_BARRIER",
    "REVIVE_WINDOW_FENCE",
    "REVIVE_EXPOSURE_WAIT",
    "REVIVE_TEST_EXPOSURE_EMPTY",
    "REVIVE_OWN_THREADS",
    "REVIVE_REFLECTION_ORDER",
    // The CPU water pass order has no effect on a pipeline description.
    "REVIVE_WATER_DISTURBER_ORDER",
    "REVIVE_SCOPED_BARRIERS",
    "REVIVE_SCOPED_TEXTURE_SYNC",
    "REVIVE_TRANSITION_RUNS",
    "REVIVE_COALESCE_LIST_BARRIERS",
    "REVIVE_READ_ONLY_DSV",
    "REVIVE_PROMOTED_STAGE_CACHE",
    "REVIVE_ARRAY_VIEWS",
    "REVIVE_BUNDLE_RUNS",
    "REVIVE_BUNDLE_SUBRANGES",
    "REVIVE_FSR_VERSION",
    "REVIVE_UPLOAD_TAILS",
    "REVIVE_THIN_EARLY_PRIORITY",
    "REVIVE_THIN_LARGEST_FIRST",
    "REVIVE_THIN_STEAL_SMALLEST",
    "REVIVE_THIN_PREFIX_SEND",
    "REVIVE_STAGING_CARD_MAPPED",
    "REVIVE_MIP_BIAS",
    "REVIVE_PHASE_SPLIT",
    "REVIVE_P11_SPLIT",
    "REVIVE_RT_PHASE_BOOST",
    "REVIVE_PHASE_QUEUE_WAIT",
    "REVIVE_LIGHTING_FIRST",
    "REVIVE_ASYNC_LOADED_DETILE",
    "REVIVE_XMA_SIMD",
    "REVIVE_PRELOAD",
    "REVIVE_KEEP_GRAPHICS_PIPELINES",
    "REVIVE_KEEP_DRAWN_PIPELINES",
    "REVIVE_KEEP_WORLD_LOAD",
    "REVIVE_QUAD_PREWARM",
    "REVIVE_QUAD_VARIANT_WAIT",
    "REVIVE_PIPELINE_WAIT_MS",
    "REVIVE_PIPELINE_WAIT_MOST_S",
    "REVIVE_COMPILE_ROOM",
    "REVIVE_PIPELINE_HOLD_PRIORITY",
    "REVIVE_WAIT_BOOST",
    "REVIVE_PIPELINE_BLOBS_MEMORY_MB",
    "REVIVE_PIPELINE_CACHE_DIR",
    "REVIVE_WORKER_STACK_MB",
    "REVIVE_LOG",
    "REVIVE_CARD_TIMES",
    "REVIVE_CARD_TIMES_FILE",
    "REVIVE_WARM_MANIFEST",
    "REVIVE_WARM_FROM_BLOBS",
    "REVIVE_WARM_BACKGROUND",
    "REVIVE_WARM_BAD",
    "REVIVE_COMPILER_GUARD",
    "REVIVE_SKIP_PIPELINES",
    "REVIVE_LEAVE_OUT",
    "REVIVE_DEFER_CACHED_COMPUTE",
    "REVIVE_HOLD_ALL_PIPELINES",
    "REVIVE_LAZY_PIPELINES",
    "REVIVE_PIPELINE_ASK_AHEAD",
    "REVIVE_BG_PROCESSING",
    "REVIVE_D3D_BG_WATCH",
    "REVIVE_GPU_DETILE",
    "REVIVE_TEX_BLOCK_MB",
    "REVIVE_BARRIERS_TITLE_SYNC_NONE",
    "REVIVE_PIECES_COPY_UNORDERED",
    "REVIVE_PIECES_COPY_CPU_WAIT",
    "REVIVE_PACK_COPIES",
    "REVIVE_FEED_DIRECT",
    "REVIVE_JOIN_WAKE",
    "REVIVE_WAIT_SPIN_US",
    "REVIVE_WAIT_POLL_MAX_US",
    "REVIVE_PRIORITY_BOOST",
    "REVIVE_BG_TAIL_CORES",
    "REVIVE_DSTORAGE_WORKERS",
    "REVIVE_DSTORAGE_STAGING_MB",
    "REVIVE_DSTORAGE_RANDOM_ACCESS",
    "REVIVE_DSTORAGE_CHARGE_PLAIN",
    "REVIVE_DSTORAGE_BOOST",
    "REVIVE_DSTORAGE_TARGETED_WAKE",
    "REVIVE_ECOQOS",
    "REVIVE_SWAPCHAIN_BUFFERS",
    "REVIVE_TEXEVENT_THREADS",
    "REVIVE_UPLOAD_ARENA_AHEAD",
    "REVIVE_STAGING_IDLE_MS",
    "REVIVE_RELAY_PRIORITY",
    "REVIVE_RT_FAST_TRACE",
    "REVIVE_RT_TLAS_FAST_BUILD",
    "REVIVE_RT_BLAS_CACHE",
    "REVIVE_COPY_ENHANCED_BARRIER",
    "REVIVE_ALIAS_SHARE",
    "REVIVE_UMA",
    "REVIVE_FSR_PROXY",
    "REVIVE_FSR_PROXY_UI",
    "REVIVE_FSR_PATH",
    "REVIVE_FSR_FG_VERSION",
    "REVIVE_FSR_AUTO_EXPOSURE",
    "REVIVE_FSR_PRE_EXPOSURE",
    "REVIVE_MOCHI_PATH", "REVIVE_XESS_PATH", "REVIVE_XESS_JITTER", "REVIVE_XESS_FG",
    "REVIVE_FSR_VELOCITY_FACTOR", "REVIVE_FSR_REACTIVE_SCALE",
    "REVIVE_FSR_SHADING_CHANGE_SCALE", "REVIVE_FSR_ACCUMULATION_ADDED", "REVIVE_FSR_MIN_DISOCCLUSION",
    "REVIVE_DEFER_UPSCALER_RESET",
    "REVIVE_DLSS_PATH",
    "REVIVE_NATIVE_DENOISER",
    "REVIVE_FG_HUDLESS",
    "REVIVE_FG_HUDLESS_SKIP_PLANES",
    "REVIVE_FG_CADENCE_GATE",
    "REVIVE_FG_GAP_CUT",
    "REVIVE_FG_CARRY_RESET",
    "REVIVE_FSR_FG_METERS",
    // AMD frame generation's picture texture and its depth and motion made
    // anew (`fsrfg`, `fsrfg::earlier`): our own textures and pass, made
    // when the generator is, never the title's pipelines.
    "REVIVE_FSR_FG_PLAIN_PICTURE",
    "REVIVE_FSR_FG_CAR_GHOSTS",
    // The rest of a present without a world (`loading_rest`): a sleep on
    // the title's present thread.
    "REVIVE_LOADING_REST",
    "REVIVE_ANTILAG2",
    "REVIVE_EVEN_PACING",
    "REVIVE_SECONDARY_BIAS",
    "REVIVE_ANISOTROPY",
    "REVIVE_KEEP_DISPLAY_ON",
    "REVIVE_PASS_ECHO",
    "REVIVE_DROP_UNBUILT_RT",
    "REVIVE_INFLATE_CACHE_MB",
    "REVIVE_INFLATE_STATS",
    "REVIVE_COLD_SKIP",
    "REVIVE_CULL_FIRST",
    "REVIVE_SEND_AS_PREPARED",
    "REVIVE_SENDS_WITH",
    "REVIVE_SEND_AS_PREPARED_PARTS",
    "REVIVE_SEND_AS_PREPARED_MIN_WEIGHT",
    "REVIVE_SEND_AS_PREPARED_MAX_INFLIGHT",
    "REVIVE_SEND_AS_PREPARED_REFILL",
    "REVIVE_SUBMIT_AHEAD",
    "REVIVE_DEFER_LISTS",
    "REVIVE_THIN_THREADS",
    "REVIVE_THIN_PRIORITY",
    "REVIVE_THIN_BOOST",
    "REVIVE_THIN_REWRITE_BOOST",
    "REVIVE_THIN_CORES",
    "REVIVE_CACHE_DIR",
    "REVIVE_DATA_DIR",
    "REVIVE_GAME_DIR",
    "REVIVE_HOST_NAME",
    "REVIVE_FRAME_RATE",
    "REVIVE_DISPLAY_MODE",
    "REVIVE_CORES",
    "REVIVE_LANGUAGE",
    "REVIVE_NO_MODS",
    "REVIVE_LEGACY_MODS",
    "REVIVE_NO_ADVISOR",
    "REVIVE_SKIP_BINK",
    "REVIVE_SKIP_INTRO",
    "REVIVE_TITLE_WATCHDOG",
    "REVIVE_STACKS_AT_KILL",
    "REVIVE_CPU_SAMPLES",
    "REVIVE_TITLE_MEMORY",
    "REVIVE_PHYSICAL_SEC_RESERVE",
    "REVIVE_HOST_RAM_FLOOR_MB",
    "REVIVE_PLACE_LIMIT",
    "REVIVE_PLACE_AT_RESET",
    "REVIVE_VRAM_WATERMARK_PCT",
    "REVIVE_TEXTURES_FOR_SCREEN",
    "REVIVE_RAY_SCENE_REST",
    "REVIVE_MEMORY_ORPHANS",
    "REVIVE_DS_TRIGGERS",
    "REVIVE_DS_HAPTICS",
    "REVIVE_PROMPTS",
    "REVIVE_TRAINER",
    "REVIVE_PERF_OVERLAY",
    "REVIVE_HUD",
    "REVIVE_THEME",
    "REVIVE_CONTROLS_INI",
    "REVIVE_MOUSE_CAMERA",
    "REVIVE_PRESENT_QUEUE",
    "REVIVE_ONE_QUEUE",
    "REVIVE_SINGLE_QUEUE",
    "REVIVE_ASYNC_COMPUTE_QUEUE",
    "REVIVE_AUDIO_LOCK",
    "REVIVE_OWNERLESS_VIEWS",
    "REVIVE_KEPT_MIPS_MB",
    "REVIVE_TEX_KEEP_HOT",
    "REVIVE_FAST_HEAP_TABLES",
    "REVIVE_TEXHEAP_FAST_SEARCH",
    "REVIVE_OPT_COPY_BATCH",
    "REVIVE_OPT_VIEW_MIRROR",
    "REVIVE_OPT_LIST_REUSE",
    "REVIVE_OPT_RELEASE_HELD",
    "REVIVE_DESCRIPTOR_STRIPES",
    "REVIVE_DESCRIPTOR_PARK",
    "REVIVE_RESIDENCY_PRIORITY",
    "REVIVE_TEXTURE_AT_CACHE",
    "REVIVE_COPY_MEMO",
    "REVIVE_REBAR_OBJECTS",
    "REVIVE_ELIDE_REDUNDANT_QUEUE_WAITS",
    "REVIVE_TWIN_DEFER_OUT",
    "REVIVE_ADAPTIVE_HARDWARE",
    "REVIVE_TEX_UPGRADES_PER_FRAME",
    "REVIVE_RT_PACKED_INDEX_CACHE",
    "REVIVE_HLE_HTTPCLIENT",
    "REVIVE_CLAMP_INDIRECT",
    "REVIVE_D3D12_DRED",
    "REVIVE_NAME_OBJECTS",
    "REVIVE_GUARD_HOT",
    "REVIVE_WINE_NO_SPARSE",
    "REVIVE_RT_WHOLE",
    "REVIVE_PIX_MARKERS",
    "REVIVE_CAPTURE",
    "REVIVE_CAPTURE_WORLD",
    "REVIVE_CAPTURE_WORLD_EVERY",
    "REVIVE_CAPTURE_FRAMES",
    "REVIVE_DUMP_TARGETS",
    "REVIVE_GPU_TIMING",
    "REVIVE_BENCH",
    "REVIVE_BENCH_COORDS",
    // Recording a run to a different file changes instrumentation only.
    // Keep the same pipeline mappings across repeated captures.
    "REVIVE_BENCH_CSV",
    // The view-age switch (`texevents`, larpcity/larp#5655): whether a streamed
    // texture's view is made ahead and its slot held, or young ones only
    // counted. Read at record time and reaches no pipeline description, so an
    // A/B of it keeps the warm manifest.
    "REVIVE_VIEW_AGE",
    // batch B1: the lighting split's tiers and Part C's wait (`subrender`),
    // read once when the hooks go in; they decide which recording thread runs
    // a part of a phase, never what a pipeline is.
    "REVIVE_LIGHTING_SPLIT",
    "REVIVE_LIGHTING_SPLIT_3WAY",
    "REVIVE_LIGHTING_SPLIT_4WAY",
    "REVIVE_LIGHTING_3WAY_SYNC",
    "REVIVE_SPLIT_FIXES",
    // batch B5
    "REVIVE_SPARSE_COALESCE",
    "REVIVE_SPARSE_GEOM_SYNC",
    "REVIVE_PAGER_SLOT_REST",
    "REVIVE_HEAP_GROW_ONE",
    "REVIVE_HEAP_HOLD_S",
    "REVIVE_HEAP_ROOM_WAKES",
    "REVIVE_LOOSE_UNLOCKED_MAKE",
    "REVIVE_ONE_MAKER",
    "REVIVE_MIRROR_SLABS",
    // batch B6: texture streaming. Which upload memory is cut, who reads a
    // fill and when, which lock a slot's teardown takes, where a read
    // buffer's memory comes from: none reaches a pipeline description.
    "REVIVE_UPLOAD_HEAP_HOLD",
    "REVIVE_UPLOAD_HOLD_S",
    "REVIVE_TEXEVENTS_SHOWN_BIT",
    "REVIVE_STORAGE_WRITES_AHEAD",
    "REVIVE_MIPS_READ_POOL",
    "REVIVE_MIPS_SENT_BATCH",
    // batch B8
    // The launcher's start options and every switch read only by the HLE and
    // core crates (input, mouse and map, DualSense, audio and XMA, the title's
    // settings, test hooks): none reaches a pipeline description, and with one
    // missing here a change of the input mode in the launcher threw the warm
    // manifest away for one slow start. The test
    // `hle_and_core_switches_are_runtime_only` keeps this list whole.
    // Ported from skuza-oss/vodka 60e4ffd (GPL-3.0-or-later), whose list names
    // its own; the names here are ours.
    "REVIVE_ADS_SENS",
    "REVIVE_AUDIO_ASYNC",
    "REVIVE_AUDIO_LOGICAL_CAP",
    "REVIVE_AUDIO_TIMING",
    "REVIVE_CONTROLS",
    "REVIVE_DARK_TITLE",
    "REVIVE_DENORMALS",
    "REVIVE_DSTORAGE_CACHE_CHECK",
    "REVIVE_DSTORAGE_CACHE_GB",
    "REVIVE_DS_BT_SPEAKER_VOLUME",
    "REVIVE_DS_LIGHTBAR",
    "REVIVE_DS_SPEAKER",
    "REVIVE_DS_SPEAKER_GAIN_DB",
    "REVIVE_DS_TOUCHPAD",
    "REVIVE_DS_TRIGGER_RUMBLE",
    "REVIVE_DS_TRIGGER_STRENGTH",
    "REVIVE_DUALSENSE",
    "REVIVE_FLIGHT_MOUSE",
    "REVIVE_HAPTICS_GAIN_DB",
    "REVIVE_HAPTICS_LOG",
    "REVIVE_IME_DETACH",
    "REVIVE_INPUT_SCRIPT",
    "REVIVE_KEYBOARD_DRIVING",
    "REVIVE_LMB_MELEE",
    "REVIVE_MAP_DRAG_INVERT",
    "REVIVE_MAP_DRAG_SENS",
    "REVIVE_MAP_MOUSE",
    "REVIVE_MAP_WHEEL_INVERT",
    "REVIVE_MENU_PREVIEWS",
    "REVIVE_MENU_SHOT",
    "REVIVE_MOUSE_CAMERA_SENS",
    "REVIVE_MOUSE_INVERT_Y",
    "REVIVE_MOUSE_RAW_THREAD",
    "REVIVE_MOUSE_BUTTON_POLL",
    "REVIVE_MOUSE_HITCH_KEEP",
    "REVIVE_FG_HITCH_RESET",
    "REVIVE_MOUSE_SENS",
    "REVIVE_NATIVE_OUTPUT",
    "REVIVE_NATIVE_SIZE",
    "REVIVE_PAD_EFFECTS_LOG",
    "REVIVE_PAD_SECONDS",
    "REVIVE_RELAUNCHED_FROM",
    "REVIVE_RESOLUTION",
    "REVIVE_SDL_PATH",
    "REVIVE_STICK_DRAG_RANGE",
    "REVIVE_TEST",
    "REVIVE_TEST_663_UPSCALER_SCALE",
    "REVIVE_TEST_GAME_EXE",
    "REVIVE_TEST_REPLACEMENT_CHILD",
    "REVIVE_VEHICLE_AUTO_CENTER",
    "REVIVE_VOICE_LOG",
    "REVIVE_WALK_KEY",
    "REVIVE_WALK_SCALE",
    "REVIVE_WHEEL_SCROLL_INVERT",
    "REVIVE_WHEEL_SENS",
    "REVIVE_XMA_DUMP",
    "REVIVE_XMA_MMCSS",
    "REVIVE_XMA_PRIORITY",
    // Read in this crate, but on the present path only: the letterbox of
    // the shown picture (`planes::aspect_viewport`) and the frame
    // generation backend (`slfg`), which proxies the device and leaves
    // every title pipeline's description as it was.
    "REVIVE_STRETCH",
    "REVIVE_FG_BACKEND",
    // When the pipelines made in play are taken (`make::warm_backoff`).
    "REVIVE_WARM_BACKOFF_MS",
    // The order queued pipelines are taken in (`make::compile_lookahead`).
    "REVIVE_COMPILE_DEDUP",
    "REVIVE_COMPILE_LOOKAHEAD",
    // The warm order by the waits of earlier runs (`super::waited`).
    "REVIVE_WARM_BY_WAITS",
    // Whether a draw waits for its pipeline (`make::async_geometry`).
    "REVIVE_ASYNC_GEOMETRY",
    // The rest of the launcher's start options (`menu_choices` in the app's
    // `run.rs`): the HUD panel's look (`overlay::hud`, drawn by its own
    // pipeline on the shown picture), the frame generation unlocker
    // (`mfg`, a patch of the DLSS-G library's gate) and its DLL, and the
    // queue XeFG runs on (`xefg`). None reaches a title pipeline's
    // description; `launcher_start_options_are_runtime_only` keeps the
    // launcher's whole table here.
    "REVIVE_PANEL_CORNER",
    "REVIVE_PANEL_OPACITY",
    "REVIVE_PANEL_SCALE",
    "REVIVE_PANEL_COLOR",
    "REVIVE_PANEL_SMALL_DETAIL",
    "REVIVE_MFG_UNLOCKER",
    "REVIVE_MFG_UNLOCKER_DLL",
    "REVIVE_XEFG_QUEUE",
    // The indirect count buffer is selected at submission and the scene
    // scale at startup. Neither changes shader code or a pipeline descriptor.
    "REVIVE_MESH_COUNT",
    "REVIVE_NATIVE_TAA",
    // batch B3: the title's crash guards and its lock's spin, patched in the title's code
    // before it runs; none reaches a pipeline description.
    "REVIVE_RECORD_POOL",
    "REVIVE_POOL_EMPTY_SOFT",
    "REVIVE_CHILD_GUARD",
    "REVIVE_SR_DESTROY_GUARD",
    "REVIVE_JOBPOOL_SCALE",
    "REVIVE_RECSET_GUARD",
    "REVIVE_CONSTANT_HEAP_WATCH",
    "REVIVE_VEHICLE_POOL_LOCK",
    "REVIVE_GLOBAL_TABLE_RECHECK",
    "REVIVE_TTAS_SPINFIX",
    // The pool of the world's things made larger, the places where the title ends over
    // what it does not look at, and the limit for a crashed process: title code and the
    // loader alone, none reaches a pipeline description.
    "REVIVE_OBJECT_ROOM",
    "REVIVE_TITLE_ENDS",
    "REVIVE_CRASH_EXIT_S",
    // batch B4
    "REVIVE_SMART_SPLIT",
    "REVIVE_SLOT_TWO_PHASE",
    "REVIVE_ALIAS_COPY_BARRIERS",
    "REVIVE_ALIAS_DIRECT",
    "REVIVE_RT_VISIBLE_READERS",
    "REVIVE_UNMAP_AFTER_COPIES",
    // batch B7
    // Which count the buffer memos of the bind path stand under; read at
    // record time, reaches no pipeline description.
    "REVIVE_BUFFER_SEQ_ISOLATE",
    // How a mip handle's exchange is told to staged views; record time only.
    "REVIVE_MIP_VERSIONS",
    // Host copies of buffers made ahead on a worker; record time only.
    "REVIVE_BUFFER_AHEAD",
    // batch B9: HLE and CPU scheduling; none reaches a pipeline description.
    "REVIVE_CARD_WAIT_BOUND_S",
    "REVIVE_FILES_BUFFERED",
    "REVIVE_JOINWAKE_SPILL",
    "REVIVE_JOINWAKE_5DF640",
    "REVIVE_MAIN_PRIO",
    "REVIVE_TITLE_PRIO",
    "REVIVE_DSP_ASYNC",
    "REVIVE_FENCE_POLL_SLEEP",
    "REVIVE_SAVE_BACKGROUND",
    // batch B10: submission and list CPU switches (`submitcpu`), read at
    // record and submit time; no pipeline description sees them.
    "REVIVE_BUDGET_ZERO_AT_CLOSE",
    "REVIVE_CARD_CLOCK_OWN_FENCES",
    "REVIVE_THIN_EMPTY_ELIDE",
    "REVIVE_MERGE_PRELUDES",
    "REVIVE_FOLD_PRELUDES",
    "REVIVE_GROUP_MARK_REUSE",
    // A meter of the list waits of calls outside the stream (`list::thin`).
    "REVIVE_THIN_EXTERNAL_METER",
    // When the card's clock runs, and the occlusion query chunks' pool: read
    // at submit and record time; no pipeline description sees them.
    "REVIVE_CARD_CLOCK",
    "REVIVE_QUERY_CHUNK_POOL",
    // Where stdout and stderr go (the app's `pipe_relay`); read before
    // anything else, reaches no pipeline description.
    "REVIVE_PIPE_RELAY",
    // Depth twins (`crate::resource::twin_trim`, `twin_sync`, `twin_predicate`)
    // and read-only title texture placement (`REVIVE_PLACE_TITLE_TEXTURES`):
    // read at texture making, record, and submit time; no pipeline description
    // sees them.
    "REVIVE_TWIN_TRIM",
    "REVIVE_TWIN_SYNC",
    "REVIVE_TWIN_PREDICATE",
    "REVIVE_TWIN_OVERWRITE_SKIP",
    "REVIVE_PLACE_TITLE_TEXTURES",
    // WDDM kernel VRAM eviction observability (`crate::moved_out`) and
    // old-before-new alias-pool tear-down ordering (`REVIVE_POOL_GO_FIRST`):
    // read on present and frame-reset paths only; no pipeline description sees them.
    "REVIVE_MOVED_OUT",
    "REVIVE_POOL_GO_FIRST",
    // Community rollup verified runtime-only switches: sharded placed-texture
    // tables, unmap/drop eviction, depth-plane slot leasing, RT slab sizing and
    // segregation, split alias-pool heap caps and retired-heap low residency,
    // geometry tile chunk sizing, adaptive VRAM band mip dropping, shadow
    // pipeline compile waits, parallel heap pass, Intel AVX2 SIMD, and loader
    // SSE4a `insertq` thunk / decode caching. (`REVIVE_D16_BIAS` and
    // `REVIVE_CUBE_ARRAYS` intentionally stay out because they alter PSOs/DXIL.)
    "REVIVE_ALIAS_HEAP_MAX_MB",
    "REVIVE_ALIAS_OLD_HEAPS_LOW",
    "REVIVE_DEPTH_PLANE_LEASE",
    "REVIVE_GEOMETRY_CHUNK_MB",
    "REVIVE_INSN_CACHE",
    "REVIVE_INTEL_SIMD",
    "REVIVE_PARALLEL_HEAP_PASS",
    "REVIVE_PATCH_INSERTQ",
    "REVIVE_PLACED_DROP_EVICT",
    "REVIVE_PLACED_UNMAP_EVICT",
    "REVIVE_RT_COMPACT_SEGREGATE",
    "REVIVE_RT_SLAB_MB",
    "REVIVE_SHADOW_WAIT",
    "REVIVE_SHARDED_TEX_TABLES",
    "REVIVE_VRAM_ADAPTIVE",
    // Native engine hooks & PC integrations (Wave 2): upscaler camera-cut
    // temporal reset, cross-thread global descriptor table shadow cache,
    // PieceToken standing static RT BLAS reuse, Intel MONITORX/MWAITX atomic
    // patching, and DirectStorage registered IoRing buffers / 2-hit zlib
    // admission. None alters shader translation or D3D12 PSO descriptions.
    "REVIVE_CAMERA_CUT_RESET",
    "REVIVE_TEST_CAMERA_CUT_RESET_SWITCH",
    "REVIVE_GLOBAL_TABLE_SHADOW",
    "REVIVE_RT_STATIC_REUSE",
    "REVIVE_PATCH_MWAITX",
    "REVIVE_DSTORAGE_IORING_REG",
    "REVIVE_INFLATE_ADMISSION",
    // Native CPU seams & AMD AGS D3D12 device creation (Wave 4): SIMD occlusion
    // tile rasterizer, unmasked batch-list sentinel fill, and AMD AGS 6.3.1
    // library discovery/device creation. None alters DXIL or PSO descriptions.
    "REVIVE_OCCLUSION_RASTER",
    "REVIVE_BATCH_LIST_FILL",
    "REVIVE_AGS_PATH",
    "REVIVE_AMD_AGS",
    // Native ML ray denoising & engine reflection denoiser bypass (Wave 5):
    // AMD FidelityFX Ray Regeneration (`ffx::denoiser`, `native_denoiser::ffx_pass`),
    // NVIDIA DLSS 4 Transformer Ray Reconstruction preset selection (`rr::preset`),
    // and render-graph reflection spatial/temporal denoiser bypass (`draw::denoise_hook`).
    // None alters title shader translation or D3D12 PSO descriptions.
    "REVIVE_FSR_RR",
    "REVIVE_FSR_RR_VERSION",
    "REVIVE_RR_BYPASS_DENOISER",
    "REVIVE_RR_PRESET",
    "REVIVE_TEST_FSR_RR_ENV",
    // Wave 8 command-stream coalescing & native benchmark protocol switches:
    // none alters shader translation or D3D12 PSO descriptions.
    "REVIVE_COALESCE_SUBMISSION",
    "REVIVE_LOAD_DLLS",
    "REVIVE_STREAM_BUDGET",
    "REVIVE_GIT_HASH",
    "REVIVE_HEAT_MIRAGE",
];
/// Nor do those with these prefixes.
const RUNTIME_ONLY_PREFIXES: [&str; 4] = [
    "REVIVE_PRELOAD_",
    "REVIVE_LOG_",
    "REVIVE_SUBRENDER_",
    "REVIVE_LPT_",
];

/// `REVIVE_WARM_MANIFEST`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    On,
    Verify,
}

/// The words `REVIVE_WARM_MANIFEST` takes.
const WORDS: [&str; 9] = ["0", "off", "false", "no", "1", "on", "true", "yes", "verify"];

/// `REVIVE_WARM_MANIFEST`'s mode: on unless an off word or `verify`; a value
/// that is none of [`WORDS`] warns (`vx_core::switch::word_in`) and is on.
fn parse_mode(value: Option<&OsStr>) -> Mode {
    match vx_core::switch::word_in("REVIVE_WARM_MANIFEST", value, &WORDS) {
        Some("0" | "off" | "false" | "no") => Mode::Off,
        Some("verify") => Mode::Verify,
        _ => Mode::On,
    }
}

/// What `Pending::make` does with a pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Warm {
    /// Describes and makes it as without a manifest (`blobs::unless_on_disk`).
    Normal,
    /// Passes it over: its blob is on disk under the name the manifest has.
    Skip,
    /// Describes it as without a manifest and checks the name against it.
    Verify,
}

/// What `Pending::make` does with a pipeline made only for its blob
/// (`warming`), given whether the manifest has a name for it (`listed`) and
/// whether a blob of that name is on disk.
pub(crate) fn warm_decision(mode: Mode, warming: bool, listed: bool, on_disk: bool) -> Warm {
    if !warming || !listed || !on_disk {
        return Warm::Normal;
    }
    match mode {
        Mode::Off => Warm::Normal,
        Mode::On => Warm::Skip,
        Mode::Verify => Warm::Verify,
    }
}

/// Pipelines passed over by the manifest, and entries `verify` found wrong.
pub(crate) static SKIPPED: AtomicU64 = AtomicU64::new(0);
pub(crate) static MISMATCHED: AtomicU64 = AtomicU64::new(0);

type Entries = FxHashMap<[u8; 16], [u8; 16]>;

struct Loaded {
    mode: Mode,
    path: PathBuf,
    identity: [u8; IDENTITY],
    state: RwLock<State>,
}

struct State {
    entries: Entries,
    /// Changed since the file was read or written.
    dirty: bool,
}

static MANIFEST: OnceLock<Loaded> = OnceLock::new();
/// One save at a time, in the order their contents were taken.
static FLUSHING: Mutex<()> = Mutex::new(());

fn state_read(loaded: &Loaded) -> parking_lot::RwLockReadGuard<'_, State> {
    loaded.state.read()
}

fn state_write(loaded: &Loaded) -> parking_lot::RwLockWriteGuard<'_, State> {
    loaded.state.write()
}

/// Reads the manifest of this build beside the blobs, when on (`make::listed`,
/// before the listed pipelines are queued; until then every pipeline is made as
/// without one).
pub(crate) fn load() {
    if MANIFEST.get().is_some() {
        return;
    }
    let mode = parse_mode(vx_core::env::var_os("REVIVE_WARM_MANIFEST").as_deref());
    if mode == Mode::Off {
        tracing::info!("pipeline warm manifest: off (REVIVE_WARM_MANIFEST)");
        return;
    }
    let Some(dir) = super::blobs::entries_dir() else {
        tracing::debug!("pipeline warm manifest: off, the pipelines' blobs are not kept on disk");
        return;
    };
    let began = std::time::Instant::now();
    let identity = identity_now(dir);
    let path = dir.join(FILE);
    let (entries, found) = match std::fs::read(&path) {
        Ok(bytes) => match decode(&bytes, &identity) {
            Some(entries) => (entries, "this build's"),
            None => (Entries::default(), "another build's, replaced at the next save"),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => (Entries::default(), "none"),
        Err(e) => {
            tracing::warn!(error = %e, path = %path.display(), "pipeline warm manifest: not read, written anew");
            (Entries::default(), "unreadable")
        }
    };
    let count = entries.len();
    let loaded = Loaded { mode, path, identity, state: RwLock::new(State { entries, dirty: false }) };
    if MANIFEST.set(loaded).is_err() {
        return;
    }
    let ms = began.elapsed().as_millis() as u64;
    if count > 0 {
        tracing::info!(entries = count, ?mode, ms, "pipeline warm manifest: loaded, pipelines with a blob on disk are passed over undescribed");
    } else {
        tracing::debug!(file = found, ?mode, ms, "pipeline warm manifest: no entries");
    }
}

/// The mode of a loaded manifest; [`Mode::Off`] without one.
pub(crate) fn mode() -> Mode {
    MANIFEST.get().map_or(Mode::Off, |loaded| loaded.mode)
}

/// The blob's name the manifest has for the title pipeline with `key`.
pub(crate) fn expected(key: &str) -> Option<String> {
    let loaded = MANIFEST.get()?;
    let key = hex16(key)?;
    let name = *state_read(loaded).entries.get(&key)?;
    Some(to_hex(&name))
}

/// Zero-allocation binary check: returns the 16-byte blob name if `key` is in
/// the loaded manifest.
pub(crate) fn expected_bytes(key: &str) -> Option<[u8; 16]> {
    let loaded = MANIFEST.get()?;
    let key = hex16(key)?;
    state_read(loaded).entries.get(&key).copied()
}

/// The title pipeline with `key` was made, loaded or passed over under the
/// blob's name `name` (`blobs::take_last_name`). A key or name that is not
/// 32 lower-case hex digits is not kept. A name that holds this run's own
/// static sampler places (`run_own`, `super::samplers::take_run_own`) is not
/// kept either, and drops the key's entry: a later run never reads that blob,
/// and would pass the pipeline over for an older one of another name.
pub(crate) fn note(key: &str, name: Option<String>, run_own: bool) {
    let Some(loaded) = MANIFEST.get() else { return };
    let mut state = state_write(loaded);
    if described_into(&mut state.entries, key, name.as_deref(), run_own) {
        state.dirty = true;
    }
}

/// [`note`] in `entries`; whether that changed them.
fn described_into(entries: &mut Entries, key: &str, name: Option<&str>, run_own: bool) -> bool {
    if run_own {
        return hex16(key).is_some_and(|key| entries.remove(&key).is_some());
    }
    name.is_some_and(|name| note_into(entries, key, name))
}

/// Puts `key`'s `name` in `entries`; whether that changed them.
fn note_into(entries: &mut Entries, key: &str, name: &str) -> bool {
    let (Some(key), Some(name)) = (hex16(key), hex16(name)) else { return false };
    entries.insert(key, name) != Some(name)
}

/// Drops the entry of the title pipeline with `key`.
pub(crate) fn forget(key: &str) {
    let (Some(loaded), Some(key)) = (MANIFEST.get(), hex16(key)) else { return };
    let mut state = state_write(loaded);
    if state.entries.remove(&key).is_some() {
        state.dirty = true;
    }
}

/// `verify`: whether the name the pipeline with `key` was described under
/// (`actual`) is the one the manifest has; a mismatch is counted and said.
pub(crate) fn verified(key: &str, expected: &str, actual: Option<&str>) -> bool {
    if actual == Some(expected) {
        return true;
    }
    let n = MISMATCHED.fetch_add(1, Ordering::Relaxed);
    if n < 16 {
        tracing::warn!(
            pipeline = key,
            expected,
            actual = actual.unwrap_or("none"),
            "pipeline warm manifest: an entry names another blob than the pipeline's (REVIVE_WARM_MANIFEST=verify), it is replaced"
        );
    }
    false
}

/// Whether the manifest changed since it was read or written ([`flush`]).
pub(crate) fn unsaved() -> bool {
    MANIFEST.get().is_some_and(|loaded| state_read(loaded).dirty)
}

/// Writes the manifest if it changed (`blobs::save_created`): the number of
/// entries written, `None` without a manifest or a change. A failed write
/// is tried again at the next save.
pub(crate) fn flush() -> Option<io::Result<usize>> {
    let loaded = MANIFEST.get()?;
    let _one = FLUSHING.lock();
    let entries: Vec<([u8; 16], [u8; 16])> = {
        let mut state = state_write(loaded);
        if !state.dirty {
            return None;
        }
        state.dirty = false;
        state.entries.iter().map(|(k, v)| (*k, *v)).collect()
    };
    let count = entries.len();
    let bytes = encode(&loaded.identity, entries);
    match write_whole(&loaded.path, &bytes) {
        Ok(()) => {
            tracing::debug!(
                entries = count,
                skipped = SKIPPED.load(Ordering::Relaxed),
                mismatched = MISMATCHED.load(Ordering::Relaxed),
                "pipeline warm manifest: written"
            );
            Some(Ok(count))
        }
        Err(e) => {
            state_write(loaded).dirty = true;
            Some(Err(e))
        }
    }
}

/// The file's entries, if it is a manifest of `identity`.
fn decode(bytes: &[u8], identity: &[u8; IDENTITY]) -> Option<Entries> {
    if bytes.len() < HEADER || &bytes[..MAGIC.len()] != MAGIC || bytes[MAGIC.len()..HEADER] != identity[..] {
        return None;
    }
    let count = (bytes.len() - HEADER) / RECORD;
    let mut entries = Entries::with_capacity_and_hasher(count, Default::default());
    // `chunks_exact` leaves a torn last record out.
    for record in bytes[HEADER..].chunks_exact(RECORD) {
        let (key, name) = record.split_at(16);
        if let (Ok(key), Ok(name)) = (key.try_into(), name.try_into()) {
            entries.insert(key, name);
        }
    }
    Some(entries)
}

/// The file of `entries` (in sorted order, so that one content is one file).
fn encode(identity: &[u8; IDENTITY], mut entries: Vec<([u8; 16], [u8; 16])>) -> Vec<u8> {
    entries.sort_unstable();
    let mut bytes = Vec::with_capacity(HEADER + entries.len() * RECORD);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(identity);
    for (key, name) in entries {
        bytes.extend_from_slice(&key);
        bytes.extend_from_slice(&name);
    }
    bytes
}

/// Writes `bytes` to a temporary name beside `path`, renamed over it when
/// whole: the file under `path` is always a whole one. Because the manifest is
/// a derived cache that self-heals on missing or torn records, we skip
/// `FlushFileBuffers` (`sync_data`) to avoid stalling SSD I/O during warmup.
fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_file_name(format!("warm-manifest-v1.{}.tmp", std::process::id()));
    let written = File::create(&tmp)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// 32 lower-case hex digits as 16 bytes; `None` for anything else.
pub(super) fn hex16(text: &str) -> Option<[u8; 16]> {
    let digits: &[u8; 32] = text.as_bytes().try_into().ok()?;
    // Check all lanes before branching so LLVM can vectorize the conversion.
    let mut nibbles = [0u8; 32];
    let mut invalid = 0u8;
    for i in 0..32 {
        let number = digits[i].wrapping_sub(b'0');
        let letter = digits[i].wrapping_sub(b'a');
        nibbles[i] = if number < 10 { number } else { letter.wrapping_add(10) };
        invalid |= u8::from(!((number < 10) | (letter < 6)));
    }
    let mut bytes = [0u8; 16];
    for i in 0..16 {
        bytes[i] = nibbles[2 * i] << 4 | nibbles[2 * i + 1];
    }
    (invalid == 0).then_some(bytes)
}

fn to_hex(bytes: &[u8; 16]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(32), |mut text, b| {
        let _ = write!(text, "{b:02x}");
        text
    })
}

/// The `vx-gpu` source files that determine pipeline descriptions, root
/// signatures, descriptor/sampler heap limits, shader replacement/caching, and
/// blob names. Tested in `tests/pipeline_sources.rs` against `pipeline/` and
/// `descriptor/` files and transitive `crate::`/`super::` imports.
/// Ported from `larpcity/larp#5928` (GPL-3.0-or-later).
pub(crate) const PIPELINE_SOURCES: &[(&str, &str)] = &[
    ("bvh.rs", include_str!("../bvh.rs")),
    ("byteviews.rs", include_str!("../byteviews.rs")),
    ("descriptor.rs", include_str!("../descriptor.rs")),
    ("descriptor/host.rs", include_str!("../descriptor/host.rs")),
    ("descriptor/host/stripes.rs", include_str!("../descriptor/host/stripes.rs")),
    ("descriptor/stage.rs", include_str!("../descriptor/stage.rs")),
    ("draw.rs", include_str!("../draw.rs")),
    ("draw/denoise_hook.rs", include_str!("../draw/denoise_hook.rs")),
    ("draw/water.rs", include_str!("../draw/water.rs")),
    ("formatviews.rs", include_str!("../formatviews.rs")),
    ("halves.rs", include_str!("../halves.rs")),
    ("indirect.rs", include_str!("../indirect.rs")),
    ("nullviews.rs", include_str!("../nullviews.rs")),
    ("pipeline.rs", include_str!("../pipeline.rs")),
    ("pipeline/blobs.rs", include_str!("blobs.rs")),
    ("pipeline/blobs/pack.rs", include_str!("blobs/pack.rs")),
    ("pipeline/compile_room.rs", include_str!("compile_room.rs")),
    ("pipeline/created.rs", include_str!("created.rs")),
    ("pipeline/host.rs", include_str!("host.rs")),
    ("pipeline/host/links.rs", include_str!("host/links.rs")),
    ("pipeline/host/meshtrim.rs", include_str!("host/meshtrim.rs")),
    ("pipeline/make.rs", include_str!("make.rs")),
    ("pipeline/make/prepare.rs", include_str!("make/prepare.rs")),
    ("pipeline/make/work.rs", include_str!("make/work.rs")),
    ("pipeline/manifest.rs", include_str!("manifest.rs")),
    ("pipeline/samplers.rs", include_str!("samplers.rs")),
    ("pipeline/split.rs", include_str!("split.rs")),
    ("pipeline/waited.rs", include_str!("waited.rs")),
    ("primitive.rs", include_str!("../primitive.rs")),
    ("resource.rs", include_str!("../resource.rs")),
    ("root.rs", include_str!("../root.rs")),
    ("rootsize.rs", include_str!("../rootsize.rs")),
    ("rt.rs", include_str!("../rt.rs")),
    ("sampler.rs", include_str!("../sampler.rs")),
    ("shader_cache.rs", include_str!("../shader_cache.rs")),
    ("shader_replace.rs", include_str!("../shader_replace.rs")),
    ("shader_replace/dxil_fused.rs", include_str!("../shader_replace/dxil_fused.rs")),
    ("shader_replace/pack.rs", include_str!("../shader_replace/pack.rs")),
    ("signature.rs", include_str!("../signature.rs")),
];

/// The `vx-shader` per-hash rule and RT site data files that live outside
/// `vx_shader::sources()` (since individual shader cache entries key on
/// `rules_for`), included in the warm-manifest source digest so editing any
/// rule or site table invalidates stale warm manifests automatically.
/// Verified complete by `tests/pipeline_sources.rs`.
pub(crate) const SHADER_DATA_SOURCES: &[(&str, &str)] = &[
    ("emit/by_hash/alike.rs", include_str!("../../../vx-shader/src/emit/by_hash/alike.rs")),
    ("emit/by_hash/batched_lane_reads.rs", include_str!("../../../vx-shader/src/emit/by_hash/batched_lane_reads.rs")),
    ("emit/by_hash/bounded_scalar_reads.rs", include_str!("../../../vx-shader/src/emit/by_hash/bounded_scalar_reads.rs")),
    ("emit/by_hash/chosen_samplers.rs", include_str!("../../../vx-shader/src/emit/by_hash/chosen_samplers.rs")),
    ("emit/by_hash/code.rs", include_str!("../../../vx-shader/src/emit/by_hash/code.rs")),
    ("emit/by_hash/counted_views.rs", include_str!("../../../vx-shader/src/emit/by_hash/counted_views.rs")),
    ("emit/by_hash/cube_arrays.rs", include_str!("../../../vx-shader/src/emit/by_hash/cube_arrays.rs")),
    ("emit/by_hash/defrag_scan.rs", include_str!("../../../vx-shader/src/emit/by_hash/defrag_scan.rs")),
    ("emit/by_hash/exchanged_adds.rs", include_str!("../../../vx-shader/src/emit/by_hash/exchanged_adds.rs")),
    ("emit/by_hash/fog_tile_bounds.rs", include_str!("../../../vx-shader/src/emit/by_hash/fog_tile_bounds.rs")),
    ("emit/by_hash/half_wave_lds.rs", include_str!("../../../vx-shader/src/emit/by_hash/half_wave_lds.rs")),
    ("emit/by_hash/idle_lds_reads.rs", include_str!("../../../vx-shader/src/emit/by_hash/idle_lds_reads.rs")),
    ("emit/by_hash/lds_bytes.rs", include_str!("../../../vx-shader/src/emit/by_hash/lds_bytes.rs")),
    ("emit/by_hash/nvidia_profiles.rs", include_str!("../../../vx-shader/src/emit/by_hash/nvidia_profiles.rs")),
    ("emit/by_hash/ordered_views.rs", include_str!("../../../vx-shader/src/emit/by_hash/ordered_views.rs")),
    ("emit/by_hash/own_barriers.rs", include_str!("../../../vx-shader/src/emit/by_hash/own_barriers.rs")),
    ("emit/by_hash/profiles.rs", include_str!("../../../vx-shader/src/emit/by_hash/profiles.rs")),
    ("emit/by_hash/rules.rs", include_str!("../../../vx-shader/src/emit/by_hash/rules.rs")),
    ("emit/by_hash/stripped_gone.rs", include_str!("../../../vx-shader/src/emit/by_hash/stripped_gone.rs")),
    ("emit/by_hash/whole.rs", include_str!("../../../vx-shader/src/emit/by_hash/whole.rs")),
    ("emit/by_hash/wire_shadows.rs", include_str!("../../../vx-shader/src/emit/by_hash/wire_shadows.rs")),
    ("emit/sites/table.rs", include_str!("../../../vx-shader/src/emit/sites/table.rs")),
];

/// What a blob's name follows from, beyond the title pipeline's key.
#[derive(Clone)]
struct Parts {
    /// The blobs' folder (adapter, driver and PIX mode, or vkd3d-proton's host).
    dir: Vec<u8>,
    /// Digest of `vx-shader` translator/data sources, `PIPELINE_SOURCES`,
    /// `Cargo.lock`, the package version, and the `rustc` version.
    sources: [u8; 32],
    /// Build configuration (`REVIVE_BUILD_CONFIG`, from `build.rs`): active
    /// features, target/target-features, profile, opt-level, and rustflags digest.
    build_config: &'static str,
    /// The translation's settings ([`translation_settings`]); its sources
    /// and the package version are in [`Parts::sources`].
    translation: [u8; 32],
    diagnostics: bool,
    /// The shader replacements (`crate::shader_replace::identity`).
    replacements: [u8; 32],
    /// The NVIDIA driver's version and whether the GPU is a Blackwell
    /// (they choose a replacement's variant).
    driver: Option<u32>,
    blackwell: bool,
    /// Host GPU capabilities read by pipeline creation that alter PSO descriptions.
    mesh_shaders: bool,
    depth_bounds: bool,
    is_amd: bool,
    /// What the static samplers' places in a name are this run
    /// (`super::samplers::identity`): the list's, none, or this run's own.
    samplers: &'static [u8],
    /// The loaded D3D12 runtime's modules: path, size and time.
    modules: [Vec<u8>; 2],
    /// The `REVIVE_` and `VKD3D_` variables that may change a description.
    env: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Parts {
    fn identity(&self) -> [u8; IDENTITY] {
        let mut hash = blake3::Hasher::new();
        let mut part = |bytes: &[u8]| {
            hash.update(&(bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        };
        part(VERSION);
        part(&self.dir);
        part(&self.sources);
        part(self.build_config.as_bytes());
        part(&self.translation);
        part(&[u8::from(self.diagnostics)]);
        part(&self.replacements);
        let mut driver = vec![u8::from(self.driver.is_some())];
        driver.extend_from_slice(&self.driver.unwrap_or(0).to_le_bytes());
        driver.push(u8::from(self.blackwell));
        part(&driver);
        part(&[u8::from(self.mesh_shaders)]);
        part(&[u8::from(self.depth_bounds)]);
        part(&[u8::from(self.is_amd)]);
        part(self.samplers);
        for module in &self.modules {
            part(module);
        }
        part(&(self.env.len() as u64).to_le_bytes());
        for (key, value) in &self.env {
            part(key);
            part(value);
        }
        *hash.finalize().as_bytes()
    }
}

/// This run's identity.
fn identity_now(dir: &Path) -> [u8; IDENTITY] {
    let host = crate::host::host();
    let parts = Parts {
        dir: dir.as_os_str().as_encoded_bytes().to_vec(),
        sources: *source_digest(),
        build_config: env!("REVIVE_BUILD_CONFIG"),
        translation: translation_settings(),
        diagnostics: cfg!(feature = "diagnostics"),
        replacements: crate::shader_replace::identity(),
        driver: host.and_then(|h| h.nvidia_driver_version()),
        blackwell: host.is_some_and(|h| h.is_nvidia_blackwell()),
        mesh_shaders: host.is_some_and(|h| h.mesh_shaders()),
        depth_bounds: host.is_some_and(|h| h.depth_bounds()),
        is_amd: host.is_some_and(|h| h.is_amd()),
        // After the host is made: its device primes the samplers.
        samplers: super::samplers::identity(),
        modules: [module("d3d12.dll"), module("D3D12Core.dll")],
        env: blob_env(std::env::vars_os()),
    };
    parts.identity()
}

/// The settings a translation runs with, as the shader cache's identity
/// takes them in: the loop limit (`vx_shader::emit::loop_limit`), the view
/// heap's null slot (`view_heap_limit`) and the end of the title's slots
/// (`view_title_limit`), host wave/vendor/feature settings, resolved
/// translation toggles, every switch a translation reads (`vx_shader::SWITCHES`),
/// and the clean-up passes (`shader_opt`). The shader and pipeline sources plus
/// package version live in [`Parts::sources`].
fn translation_settings() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&vx_shader::emit::loop_limit().to_le_bytes());
    // The view heap's limits follow from the host's regions, known once
    // they are probed (as the shader cache's identity probes them).
    crate::descriptor::host::probe_view_limit();
    hash.update(&vx_shader::emit::view_heap_limit().to_le_bytes());
    hash.update(&vx_shader::emit::view_title_limit().to_le_bytes());
    hash.update(&[
        u8::from(vx_shader::emit::host_uses_wave32()),
        u8::from(vx_shader::emit::host_nvidia()),
        u8::from(vx_shader::emit::host_is_amd()),
        u8::from(vx_shader::emit::host_amd_rdna4()),
        u8::from(vx_shader::emit::host_is_rdna2()),
        u8::from(vx_shader::emit::bounced_light_fix()),
        u8::from(vx_shader::emit::host_amd_fast_fp()),
        u8::from(vx_shader::emit::host_point_loads()),
        u8::from(vx_shader::emit::host_uses_native_f16()),
        u8::from(vx_shader::emit::bvh_fences_enabled()),
        u8::from(vx_shader::emit::heap_first_lane_enabled()),
        u8::from(vx_shader::emit::coherent_views_enabled()),
        u8::from(vx_shader::emit::loop_exit()),
        u8::from(vx_shader::emit::join_edges()),
        u8::from(vx_shader::emit::exact_opt()),
        u8::from(vx_shader::emit::defer_pixel_discards()),
        u8::from(vx_shader::emit::mesh_wave32_asked()),
        u8::from(vx_shader::emit::pixel_wave_skip_enabled()),
        u8::from(super::host::zero_gs_rect_enabled()),
        u8::from(super::host::rs11_static_enabled()),
        u8::from(super::host::mesh_trim_enabled()),
    ]);
    let quads = vx_shader::emit::no_live_quads_key();
    feed_bytes(&mut hash, quads.as_deref().unwrap_or_default().as_bytes());
    hash.update(&vx_shader::emit::shader_opt().to_le_bytes());
    // Resolved IDxcOptimizer effective mode + loaded dxcompiler.dll fingerprint:
    // unset REVIVE_DXC_OPT defaults to `auto`, whose output depends on whether
    // dxcompiler.dll is present on the host (absent in the portable zip).
    hash.update(&vx_shader::emit::dxc_opt_cache_key());
    // The raw switch below can be a stable @path with changing contents.
    // A warm manifest can bypass all per-shader cache lookups.
    hash.update(&vx_shader::emit::profile_overrides_digest());
    hash.update(&(vx_shader::SWITCHES.len() as u64).to_le_bytes());
    for name in vx_shader::SWITCHES {
        hash.update(&(name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        match vx_core::env::var_os(name) {
            Some(value) => {
                let value = value.as_encoded_bytes();
                hash.update(&[1]);
                hash.update(&(value.len() as u64).to_le_bytes());
                hash.update(value);
            }
            None => {
                hash.update(&[0]);
            }
        }
    }
    *hash.finalize().as_bytes()
}

fn feed_bytes(hash: &mut blake3::Hasher, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

fn feed_normalized_lf(hash: &mut blake3::Hasher, bytes: &[u8]) {
    let crlf = bytes.windows(2).filter(|w| w == b"\r\n").count();
    hash.update(&((bytes.len() - crlf) as u64).to_le_bytes());
    let mut i = 0;
    let mut seg_start = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'\r' && bytes[i + 1] == b'\n' {
            if i > seg_start {
                hash.update(&bytes[seg_start..i]);
            }
            seg_start = i + 1;
        }
        i += 1;
    }
    if seg_start < bytes.len() {
        hash.update(&bytes[seg_start..]);
    }
}

fn source_digest_from(
    pkg_version: &str,
    rustc_version: &str,
    cargo_lock: &[u8],
    shader_sources: &[&str],
    shader_data_sources: &[(&str, &str)],
    pipeline_sources: &[(&str, &str)],
) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    feed_bytes(&mut hash, b"victoryx-warm-manifest-sources-v1");
    feed_bytes(&mut hash, pkg_version.as_bytes());
    feed_bytes(&mut hash, rustc_version.as_bytes());
    feed_normalized_lf(&mut hash, cargo_lock);
    hash.update(&(shader_sources.len() as u64).to_le_bytes());
    for src in shader_sources {
        feed_normalized_lf(&mut hash, src.as_bytes());
    }
    hash.update(&(shader_data_sources.len() as u64).to_le_bytes());
    for (path, text) in shader_data_sources {
        feed_bytes(&mut hash, path.as_bytes());
        feed_normalized_lf(&mut hash, text.as_bytes());
    }
    hash.update(&(pipeline_sources.len() as u64).to_le_bytes());
    for (path, text) in pipeline_sources {
        feed_bytes(&mut hash, path.as_bytes());
        feed_normalized_lf(&mut hash, text.as_bytes());
    }
    *hash.finalize().as_bytes()
}

fn source_digest() -> &'static [u8; 32] {
    static DIGEST: OnceLock<[u8; 32]> = OnceLock::new();
    DIGEST.get_or_init(|| {
        source_digest_from(
            env!("CARGO_PKG_VERSION"),
            env!("REVIVE_RUSTC_VERSION"),
            include_bytes!("../../../../Cargo.lock"),
            vx_shader::sources(),
            SHADER_DATA_SOURCES,
            PIPELINE_SOURCES,
        )
    })
}

/// The loaded module `name`: its path, size and modification time, or that
/// it is not loaded.
fn module(name: &str) -> Vec<u8> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    const ROOM: usize = 32_768;
    let mut out = name.as_bytes().to_vec();
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: a terminated name; no reference is taken.
    let handle = unsafe { GetModuleHandleW(wide.as_ptr()) };
    if handle.is_null() {
        out.extend_from_slice(b": not loaded");
        return out;
    }
    let mut path = vec![0u16; ROOM];
    // SAFETY: a module's handle and a buffer of the length given.
    let length = unsafe { GetModuleFileNameW(handle, path.as_mut_ptr(), ROOM as u32) } as usize;
    // The whole buffer: a path cut short.
    let Some(path) = path.get(..length).filter(|p| !p.is_empty() && p.len() < ROOM) else {
        out.extend_from_slice(b": no path");
        return out;
    };
    let path = PathBuf::from(OsString::from_wide(path));
    out.extend_from_slice(b": ");
    out.extend_from_slice(path.as_os_str().as_encoded_bytes());
    match std::fs::metadata(&path) {
        Ok(meta) => {
            out.extend_from_slice(&meta.len().to_le_bytes());
            let time = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            out.extend_from_slice(&time.map_or(0, |t| t.as_nanos()).to_le_bytes());
        }
        Err(e) => out.extend_from_slice(format!(" unreadable {:?}", e.kind()).as_bytes()),
    }
    out
}

/// Whether the variable `key` may change what a pipeline is described as.
fn affects_blobs(key: &OsStr) -> bool {
    let key = vx_core::env::canonical_upper(&key.to_string_lossy());
    (key.starts_with("REVIVE_") || key.starts_with("VKD3D_"))
        && !RUNTIME_ONLY.contains(&key.as_str())
        && !RUNTIME_ONLY_PREFIXES.iter().any(|prefix| key.starts_with(prefix))
}

/// Those of `vars` that [`affects_blobs`], sorted by name and value.
fn blob_env(vars: impl Iterator<Item = (OsString, OsString)>) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut env: Vec<_> = vars
        .filter(|(key, _)| affects_blobs(key))
        .map(|(key, value)| (key.as_encoded_bytes().to_vec(), value.as_encoded_bytes().to_vec()))
        .collect();
    env.sort();
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts() -> Parts {
        Parts {
            dir: b"C:/cache/pipelines/blobs-windows-v1-x".to_vec(),
            sources: [1; 32],
            build_config: "features=;target=x86_64-pc-windows-msvc;profile=release",
            translation: [2; 32],
            diagnostics: false,
            replacements: [3; 32],
            driver: Some(61664),
            blackwell: false,
            mesh_shaders: false,
            depth_bounds: false,
            is_amd: false,
            samplers: b"title places",
            modules: [b"d3d12.dll: C:/w/d3d12.dll".to_vec(), b"D3D12Core.dll: not loaded".to_vec()],
            env: vec![(b"REVIVE_X".to_vec(), b"1".to_vec())],
        }
    }

    #[test]
    fn every_part_changes_the_identity() {
        type Flip = fn(&mut Parts);
        let flips: [(&str, Flip); 19] = [
            ("dir", |p| p.dir.push(b'2')),
            ("sources", |p| p.sources[31] ^= 1),
            ("build config", |p| p.build_config = "features=diagnostics;profile=release"),
            ("translation settings", |p| p.translation[0] ^= 1),
            ("diagnostics", |p| p.diagnostics = true),
            ("replacements", |p| p.replacements[5] ^= 1),
            ("driver version", |p| p.driver = Some(61665)),
            ("driver unknown", |p| p.driver = None),
            ("blackwell", |p| p.blackwell = true),
            ("mesh shaders", |p| p.mesh_shaders = true),
            ("depth bounds", |p| p.depth_bounds = true),
            ("is amd", |p| p.is_amd = true),
            // The static samplers' places: a refused list, or no order kept.
            ("samplers refused", |p| p.samplers = b"this run's places"),
            ("samplers unordered", |p| p.samplers = b"unordered"),
            ("d3d12", |p| p.modules[0].push(b'!')),
            ("d3d12core", |p| p.modules[1] = b"D3D12Core.dll: C:/w/D3D12Core.dll".to_vec()),
            ("env value", |p| p.env[0].1 = b"2".to_vec()),
            ("env added", |p| p.env.push((b"VKD3D_CONFIG".to_vec(), b"fault".to_vec()))),
            // Length prefixes: moving a byte between parts is a change.
            ("env split", |p| p.env[0] = (b"REVIVE_X1".to_vec(), Vec::new())),
        ];
        let base = parts().identity();
        assert_eq!(base, parts().identity(), "deterministic");
        let mut seen = std::collections::HashSet::from([base]);
        for (name, flip) in flips {
            let mut p = parts();
            flip(&mut p);
            assert!(seen.insert(p.identity()), "{name} did not change the identity");
        }
    }

    #[test]
    fn the_environment_leaves_out_runtime_knobs() {
        let vars = [
            "REVIVE_BENCH", "REVIVE_BENCH_COORDS", "REVIVE_BENCH_CSV", "VICTORYX_BENCH",
            "REVIVE_WATER_DISTURBER_ORDER",
            "REVIVE_MOCHI_PATH", "REVIVE_XESS_PATH", "REVIVE_XESS_JITTER", "REVIVE_XESS_FG",
            "REVIVE_FSR_VELOCITY_FACTOR", "REVIVE_FSR_REACTIVE_SCALE",
            "REVIVE_FSR_SHADING_CHANGE_SCALE", "REVIVE_FSR_ACCUMULATION_ADDED", "REVIVE_FSR_MIN_DISOCCLUSION",
            "REVIVE_WINDOW_FENCE",
            "REVIVE_REFLECTION_ORDER",
            "REVIVE_PRELOAD", "REVIVE_PRELOAD_FLUSH_S", "REVIVE_KEEP_GRAPHICS_PIPELINES", "REVIVE_KEEP_DRAWN_PIPELINES",
            "REVIVE_KEEP_WORLD_LOAD", "REVIVE_QUAD_PREWARM", "REVIVE_QUAD_VARIANT_WAIT", "REVIVE_PIPELINE_BLOBS_MEMORY_MB",
            "REVIVE_PIPELINE_WAIT_MS", "REVIVE_PIPELINE_HOLD_PRIORITY", "REVIVE_WORKER_STACK_MB", "REVIVE_LOG",
            "REVIVE_LOG_FILE", "REVIVE_CARD_TIMES", "REVIVE_WARM_MANIFEST", "revive_log", "victoryx_log", "PATH", "REVIVEX", "VICTORYXX",
            "REVIVE_SHADER_REPLACE", "VICTORYX_SHADER_REPLACE", "VKD3D_CONFIG", "REVIVE_PRELOADX",
            "Revive_Pipeline_Blobs", "Victoryx_Pipeline_Blobs",
        ];
        let env = blob_env(vars.iter().rev().map(|k| (OsString::from(k), OsString::from("v"))));
        let names: Vec<&[u8]> = env.iter().map(|(k, _)| k.as_slice()).collect();
        assert_eq!(
            names,
            [
                &b"REVIVE_PRELOADX"[..],
                b"REVIVE_SHADER_REPLACE",
                b"Revive_Pipeline_Blobs",
                b"VICTORYX_SHADER_REPLACE",
                b"VKD3D_CONFIG",
                b"Victoryx_Pipeline_Blobs",
            ]
        );
    }

    /// No runtime knob, by name or prefix, leaves out of the identity a
    /// variable a blob's name follows from: the translator's switches, the
    /// shader replacements, or the blobs' own switch.
    #[test]
    fn runtime_knobs_never_name_a_description_input() {
        let inputs = vx_shader::SWITCHES.iter().copied().chain([
            "REVIVE_SHADER_REPLACE",
            "REVIVE_RETIRED_REPLACEMENTS",
            "REVIVE_RADEON_FUSED_REPLACE",
            // Names the shader pack or turns it off (`shader_replace::pack`): its programs
            // stand in for translations, so it is no runtime knob.
            "REVIVE_SHADER_PACK",
            "REVIVE_PIPELINE_BLOBS",
            "REVIVE_MESH_TRIM",
        ]);
        for input in inputs {
            assert!(affects_blobs(OsStr::new(input)), "{input} is left out of the identity");
            assert!(!RUNTIME_ONLY.contains(&input), "{input} is listed as runtime-only");
        }
        for knob in RUNTIME_ONLY {
            assert!(!affects_blobs(OsStr::new(knob)), "{knob}");
        }
    }

    /// The `REVIVE_` names written in the `.rs` files under `dir`.
    fn switch_names_under(dir: &Path, names: &mut std::collections::BTreeSet<String>) {
        const PREFIX: &str = "REVIVE_";
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                switch_names_under(&path, names);
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let mut rest = text.as_str();
            while let Some(at) = rest.find(PREFIX) {
                let tail = &rest[at + PREFIX.len()..];
                let len = tail
                    .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
                    .unwrap_or(tail.len());
                let name = &tail[..len];
                // A name cut short to be completed at run time (`REVIVE_DS_`)
                // is no switch of its own.
                if !name.is_empty() && !name.ends_with('_') {
                    names.insert(format!("{PREFIX}{name}"));
                }
                rest = &tail[len..];
            }
        }
    }

    /// Every switch only the HLE and core crates read is runtime-only: a
    /// switch added there and not to [`RUNTIME_ONLY`] would throw the warm
    /// manifest away whenever it is changed, though no pipeline description
    /// follows from it. One the GPU crate or the translator also names is
    /// left to [`runtime_knobs_never_name_a_description_input`] and to
    /// whoever adds it.
    #[test]
    fn hle_and_core_switches_are_runtime_only() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut theirs = std::collections::BTreeSet::new();
        for name in ["vx-hle", "vx-core"] {
            switch_names_under(&crates.join(name).join("src"), &mut theirs);
        }
        let mut ours = std::collections::BTreeSet::new();
        for name in ["vx-gpu", "vx-shader"] {
            switch_names_under(&crates.join(name).join("src"), &mut ours);
        }
        assert!(!theirs.is_empty() && !ours.is_empty(), "the sources were not found under {}", crates.display());
        let missing: Vec<_> = theirs
            .difference(&ours)
            .filter(|name| affects_blobs(OsStr::new(name.as_str())))
            .collect();
        assert!(missing.is_empty(), "add these to RUNTIME_ONLY: {missing:?}");
    }

    /// The whole switch names written right after each `marker` in `text`.
    fn names_after(text: &str, marker: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut rest = text;
        while let Some(at) = rest.find(marker) {
            let tail = &rest[at + marker.len()..];
            let len = tail
                .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
                .unwrap_or(tail.len());
            if len > 0 && tail[len..].starts_with('"') && !tail[..len].ends_with('_') {
                names.push(format!("REVIVE_{}", &tail[..len]));
            }
            rest = &tail[len..];
        }
        names
    }

    /// Every switch the launcher's start options set is runtime-only: the
    /// table in the app's `menu_choices` (`("key", "REVIVE_…", …)`), the
    /// variables it sets by name (`REVIVE_HUD`), and the start rows of the
    /// title's settings menu (`first: Some("REVIVE_…")`). Changing any of
    /// them in the launcher must keep the warm manifest. The HLE test above
    /// leaves out the names the GPU crate also reads (the HUD panel, frame
    /// generation); this one does not, so a new launcher option cannot bring
    /// the slow start back.
    #[test]
    fn launcher_start_options_are_runtime_only() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |path: &str| {
            let path = root.join(path);
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        };
        let run = read("apps/victory/src/run.rs");
        let rows = read("crates/vx-hle/src/settings/extra.rs");
        let table = names_after(&run, "\", \"REVIVE_");
        let set = names_after(&run, "set_var(\"REVIVE_");
        let start = names_after(&rows, "first: Some(\"REVIVE_");
        // The scan still finds the tables it is about.
        assert!(table.len() >= 20 && table.iter().any(|n| n == "REVIVE_PANEL_COLOR"), "{table:?}");
        assert!(set.iter().any(|n| n == "REVIVE_HUD"), "{set:?}");
        assert!(start.len() >= 20 && start.iter().any(|n| n == "REVIVE_CONTROLS"), "{start:?}");
        let mut missing: Vec<_> = table
            .iter()
            .chain(&set)
            .chain(&start)
            .filter(|name| affects_blobs(OsStr::new(name.as_str())))
            .collect();
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "add these to RUNTIME_ONLY: {missing:?}");
    }

    #[test]
    fn names_after_takes_whole_quoted_names_only() {
        let text = r#"("a", "REVIVE_A_1", x) ("b", "REVIVE_DS_" + k) ("c", "REVIVE_B")"#;
        assert_eq!(names_after(text, "\", \"REVIVE_"), ["REVIVE_A_1", "REVIVE_B"]);
    }

    fn name(n: u8) -> [u8; 16] {
        [n; 16]
    }

    #[test]
    fn the_file_round_trips_and_reads_safely() {
        let identity = [7u8; IDENTITY];
        let entries = vec![(name(1), name(2)), (name(3), name(4)), (name(5), name(6))];
        let bytes = encode(&identity, entries.clone());
        assert_eq!(bytes.len(), HEADER + 3 * RECORD);
        let expected: Entries = entries.iter().copied().collect();
        assert_eq!(decode(&bytes, &identity), Some(expected.clone()));
        // Sorted: one content is one file.
        assert_eq!(bytes, encode(&identity, entries.iter().rev().copied().collect()));

        // A torn last record is left out.
        let mut torn = bytes.clone();
        torn.extend_from_slice(&[9; RECORD - 1]);
        assert_eq!(decode(&torn, &identity), Some(expected.clone()));

        // Another build's, another format's, or no manifest at all.
        assert_eq!(decode(&bytes, &[8u8; IDENTITY]), None);
        let mut magic = bytes.clone();
        magic[0] ^= 1;
        assert_eq!(decode(&magic, &identity), None);
        assert_eq!(decode(&bytes[..HEADER - 1], &identity), None);
        assert_eq!(decode(&bytes[..HEADER], &identity), Some(Entries::default()));

        // Of two records of one key, the later wins.
        let mut twice = bytes.clone();
        twice.extend_from_slice(&name(3));
        twice.extend_from_slice(&name(9));
        assert_eq!(decode(&twice, &identity).unwrap().get(&name(3)), Some(&name(9)));

        // Written whole and read back.
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos();
        let dir = std::env::temp_dir().join(format!("vx-manifest-test-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        write_whole(&path, &bytes).unwrap();
        write_whole(&path, &twice).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), twice);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_hex_lane_rejects_noncanonical_digits() {
        let mut digits = [b'0'; 32];
        for i in 0..32 {
            for c in 0..=127 {
                digits[i] = c;
                let text = std::str::from_utf8(&digits).unwrap();
                let expected = c.is_ascii_digit() || (b'a'..=b'f').contains(&c);
                assert_eq!(hex16(text).map(|key| to_hex(&key)), expected.then(|| text.to_owned()));
            }
            digits[i] = b'0';
        }
    }

    #[test]
    fn only_32_hex_digit_keys_and_names_are_kept() {
        let key = "0123456789abcdef0123456789abcdef";
        let name = "fedcba9876543210fedcba9876543210";
        assert_eq!(hex16(key).map(|b| to_hex(&b)).as_deref(), Some(key));
        let mut entries = Entries::default();
        assert!(note_into(&mut entries, key, name));
        assert!(!note_into(&mut entries, key, name), "the same entry is no change");
        for bad in [
            "",
            "abc",
            "0123456789abcdef0123456789abcde",
            "0123456789abcdef0123456789abcdef0",
            "0123456789ABCDEF0123456789abcdef",
            "0123456789abcdef0123456789abcdeg",
            "0123456789abcdef0123456789abcdé",
        ] {
            assert_eq!(hex16(bad), None, "{bad:?}");
            assert!(!note_into(&mut entries, bad, name));
            assert!(!note_into(&mut entries, key, bad));
        }
        assert_eq!(entries.len(), 1);
        assert_eq!(entries.get(&hex16(key).unwrap()).map(to_hex).as_deref(), Some(name));
    }

    /// A name with this run's own static sampler places (`super::samplers`)
    /// is never kept: the next run would find this run's blob on disk under
    /// it and pass over a pipeline whose name by then is another.
    #[test]
    fn a_name_of_this_runs_own_is_never_kept_and_drops_the_entry() {
        let key = "0123456789abcdef0123456789abcdef";
        let name = "fedcba9876543210fedcba9876543210";
        let later = "00112233445566778899aabbccddeeff";
        let mut entries = Entries::default();
        assert!(!described_into(&mut entries, key, Some(name), true), "nothing to drop");
        assert!(entries.is_empty());
        assert!(described_into(&mut entries, key, Some(name), false));
        assert!(!described_into(&mut entries, key, None, false), "no name leaves the entry");
        assert_eq!(entries.get(&hex16(key).unwrap()).map(to_hex).as_deref(), Some(name));
        // Described again under this run's own name: the older entry goes.
        assert!(described_into(&mut entries, key, Some(later), true));
        assert!(entries.is_empty());
        assert!(!described_into(&mut entries, key, None, true));
        assert!(!described_into(&mut entries, "not a key", Some(name), true));
    }

    #[test]
    fn the_decision_passes_over_only_a_listed_blob_only_pipeline_on_disk() {
        for mode in [Mode::Off, Mode::On, Mode::Verify] {
            for warming in [false, true] {
                for listed in [false, true] {
                    for on_disk in [false, true] {
                        let expected = match (mode, warming && listed && on_disk) {
                            (Mode::On, true) => Warm::Skip,
                            (Mode::Verify, true) => Warm::Verify,
                            _ => Warm::Normal,
                        };
                        assert_eq!(
                            warm_decision(mode, warming, listed, on_disk),
                            expected,
                            "{mode:?} warming={warming} listed={listed} on_disk={on_disk}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_switch_reads_off_verify_and_on() {
        let mode = |value: Option<&str>| parse_mode(value.map(OsStr::new));
        for off in ["0", "off", "OFF", " false ", "no", "No", "0\r"] {
            assert_eq!(mode(Some(off)), Mode::Off, "{off:?}");
        }
        assert_eq!(mode(Some("verify")), Mode::Verify);
        assert_eq!(mode(Some(" Verify")), Mode::Verify);
        for on in [None, Some("1"), Some(""), Some(" "), Some("on"), Some("TRUE"), Some("yes")] {
            assert_eq!(mode(on), Mode::On, "{on:?}");
        }
        // Not one of the words: warned of, and on.
        for bogus in ["2", "disabled", "verify-all", "\"0\""] {
            assert_eq!(mode(Some(bogus)), Mode::On, "{bogus:?}");
        }
    }

    /// The view-age switch is read only where lists are recorded (`texevents`),
    /// so an A/B of it — every word it takes, in either spelling of the name,
    /// set or cleared — keeps the warm manifest and leaves the identity's bytes
    /// as they were.
    #[test]
    fn the_view_age_switch_keeps_the_warm_manifest() {
        let base = parts();
        let bytes = encode(&base.identity(), vec![(name(1), name(2))]);
        for key in ["REVIVE_VIEW_AGE", "Revive_View_Age", "VICTORYX_VIEW_AGE", "VictoryX_View_Age"] {
            assert!(!affects_blobs(OsStr::new(key)), "{key}");
            for value in ["0", "1", "off", "on", ""] {
                let mut switched = base.clone();
                switched.env.extend(blob_env([(OsString::from(key), OsString::from(value))].into_iter()));
                assert_eq!(switched.identity(), base.identity(), "{key}={value:?} changed the identity");
                let entries = decode(&bytes, &switched.identity())
                    .unwrap_or_else(|| panic!("{key}={value:?} invalidated the manifest"));
                assert_eq!(entries.get(&name(1)), Some(&name(2)));
            }
        }
    }

    #[test]
    fn changing_mesh_trim_invalidates_a_warm_manifest() {
        let identity = |value: &str| {
            let mut p = parts();
            p.env.extend(blob_env([(OsString::from("REVIVE_MESH_TRIM"), OsString::from(value))].into_iter()));
            p.identity()
        };
        let bytes = encode(&identity("1"), vec![(name(1), name(2))]);
        assert!(decode(&bytes, &identity("1")).is_some());
        assert!(decode(&bytes, &identity("0")).is_none());
    }

    #[test]
    fn launcher_and_ui_runtime_knobs_keep_the_warm_manifest() {
        for key in [
            "REVIVE_FRAME_RATE",
            "REVIVE_DISPLAY_MODE",
            "REVIVE_HUD",
            "REVIVE_PERF_OVERLAY",
            "REVIVE_CORES",
            "REVIVE_CACHE_DIR",
            "REVIVE_DATA_DIR",
            "REVIVE_NO_MODS",
            "REVIVE_LEGACY_MODS",
            "REVIVE_DSTORAGE_WORKERS",
            "REVIVE_WARM_BACKGROUND",
            "REVIVE_HOLD_ALL_PIPELINES",
            "REVIVE_LAZY_PIPELINES",
            "REVIVE_PIPELINE_ASK_AHEAD",
            "REVIVE_TRAINER",
            "REVIVE_TWIN_PREDICATE",
            "REVIVE_CLAMP_INDIRECT",
        ] {
            assert!(!affects_blobs(OsStr::new(key)), "{key} should not invalidate warm-manifest-v1.bin");
        }
        // Switches that DO change host pipeline descriptions must still invalidate it.
        for key in ["REVIVE_RT", "REVIVE_PIX", "REVIVE_D3D12_DEBUG", "REVIVE_AMD_GLASS_PREPASS"] {
            assert!(affects_blobs(OsStr::new(key)), "{key} must stay part of the manifest identity");
        }
    }

    #[test]
    fn source_digest_is_deterministic_crlf_normalized_and_sensitive_to_inputs() {
        let live = source_digest_from(
            env!("CARGO_PKG_VERSION"),
            env!("REVIVE_RUSTC_VERSION"),
            include_bytes!("../../../../Cargo.lock"),
            vx_shader::sources(),
            SHADER_DATA_SOURCES,
            PIPELINE_SOURCES,
        );
        assert_eq!(live, *source_digest());
        assert_ne!(live, [0; 32]);

        let mut h_lf = blake3::Hasher::new();
        let mut h_crlf = blake3::Hasher::new();
        feed_normalized_lf(&mut h_lf, b"fn f() {\n    let x = 1;\n}\n");
        feed_normalized_lf(&mut h_crlf, b"fn f() {\r\n    let x = 1;\r\n}\r\n");
        assert_eq!(h_lf.finalize().as_bytes(), h_crlf.finalize().as_bytes());

        let own = env!("REVIVE_BUILD_CONFIG");
        for key in ["features=", ";target=", ";profile=", ";opt-level=", ";target-features=", ";rustflags="] {
            assert!(own.contains(key), "`REVIVE_BUILD_CONFIG` lacks {key}: {own}");
        }
        assert_ne!(env!("REVIVE_RUSTC_VERSION"), "unknown");

        // Mutating any included input invalidates an encoded manifest, while
        // keeping all inputs identical (unrelated crate edits) preserves it.
        let base_digest = source_digest_from(
            "0.1.0",
            "rustc 1.90.0",
            b"version = 4\n",
            &["fn emit() {}\n"],
            &[("emit/by_hash/code.rs", "const X: u32 = 1;\n")],
            &[("pipeline/host.rs", "fn host() {}\n")],
        );
        let mut base = parts();
        base.sources = base_digest;
        let bytes = encode(&base.identity(), vec![(name(1), name(2))]);
        assert_eq!(decode(&bytes, &base.identity()).unwrap().get(&name(1)), Some(&name(2)));

        for (label, changed) in [
            ("pkg_version", source_digest_from("0.1.1", "rustc 1.90.0", b"version = 4\n", &["fn emit() {}\n"], &[("emit/by_hash/code.rs", "const X: u32 = 1;\n")], &[("pipeline/host.rs", "fn host() {}\n")])),
            ("rustc_version", source_digest_from("0.1.0", "rustc 1.91.0", b"version = 4\n", &["fn emit() {}\n"], &[("emit/by_hash/code.rs", "const X: u32 = 1;\n")], &[("pipeline/host.rs", "fn host() {}\n")])),
            ("cargo_lock", source_digest_from("0.1.0", "rustc 1.90.0", b"version = 5\n", &["fn emit() {}\n"], &[("emit/by_hash/code.rs", "const X: u32 = 1;\n")], &[("pipeline/host.rs", "fn host() {}\n")])),
            ("shader_sources", source_digest_from("0.1.0", "rustc 1.90.0", b"version = 4\n", &["fn emit() { let _ = 1; }\n"], &[("emit/by_hash/code.rs", "const X: u32 = 1;\n")], &[("pipeline/host.rs", "fn host() {}\n")])),
            ("shader_data_sources", source_digest_from("0.1.0", "rustc 1.90.0", b"version = 4\n", &["fn emit() {}\n"], &[("emit/by_hash/code.rs", "const X: u32 = 2;\n")], &[("pipeline/host.rs", "fn host() {}\n")])),
            ("pipeline_sources", source_digest_from("0.1.0", "rustc 1.90.0", b"version = 4\n", &["fn emit() {}\n"], &[("emit/by_hash/code.rs", "const X: u32 = 1;\n")], &[("pipeline/host.rs", "fn host() { let _ = 1; }\n")])),
        ] {
            let mut p = base.clone();
            p.sources = changed;
            assert!(decode(&bytes, &p.identity()).is_none(), "{label} failed to invalidate manifest");
        }
    }
}
