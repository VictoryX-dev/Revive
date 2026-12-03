//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex plus pixel pipelines from streams and compute
//! pipelines get host pipelines; mesh, tessellation and geometry stages,
//! and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    container: Vec<u8>,
    /// Its part in the stand-in for the indirect light.
    #[cfg(windows)]
    pub(crate) ambient: Option<crate::ambient::Role>,
    /// Its part in the light probe (`crate::lightprobe`).
    #[cfg(windows)]
    pub(crate) probe: Option<crate::lightprobe::Role>,
    #[cfg(windows)]
    translated: OnceLock<Option<Translated>>,
    /// The fallback translation this one is made with (`crate::fallback`):
    /// a twin of the title's container with a translation of its own.
    #[cfg(windows)]
    variant: Option<crate::fallback::Variant>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)?;
        #[cfg(windows)]
        if let Some(v) = self.variant {
            write!(f, " ({})", v.tag())?;
        }
        Ok(())
    }
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the bytes of their host code. None of them is ever let go.
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table and the pipeline library keep in memory:
/// containers and their bytes, translations and their bytes, the bytes of
/// the library's file (kept whole while the library lives) and what its
/// last save wrote.
#[cfg(windows)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 7] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
        library::BLOB.load(Relaxed),
        library::SAVED.load(Relaxed),
        library::TRIMMED_BYTES.load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let full = blake3::hash(bytes);
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                container: bytes.to_vec(),
                #[cfg(windows)]
                ambient: (stage == "compute").then(|| crate::ambient::role(bytes)).flatten(),
                #[cfg(windows)]
                probe: crate::lightprobe::on().then(|| crate::lightprobe::role(bytes)).flatten(),
                #[cfg(windows)]
                translated: OnceLock::new(),
                #[cfg(windows)]
                variant: None,
            })
        })
        .clone()
}

/// `shaders`' twins for `variant` ([`variant_of`]), in their order.
#[cfg(windows)]
pub(crate) fn variants(shaders: &[Arc<Shader>], variant: crate::fallback::Variant) -> Vec<Arc<Shader>> {
    shaders.iter().map(|s| variant_of(s, variant)).collect()
}

/// The twin of `shader` translated as `variant` says (`crate::fallback`),
/// shared by every pipeline made from that variant; the shader's own
/// translation, which the other pipelines share, is left as it is.
#[cfg(windows)]
pub(crate) fn variant_of(shader: &Arc<Shader>, variant: crate::fallback::Variant) -> Arc<Shader> {
    static TWINS: Mutex<Option<HashMap<([u8; 32], crate::fallback::Variant), Arc<Shader>>>> = Mutex::new(None);
    let full = *blake3::hash(&shader.container).as_bytes();
    let mut twins = TWINS.lock().unwrap_or_else(|e| e.into_inner());
    twins
        .get_or_insert_with(HashMap::new)
        .entry((full, variant))
        .or_insert_with(|| {
            Arc::new(Shader {
                stage: shader.stage,
                hash: shader.hash.clone(),
                container: shader.container.clone(),
                ambient: shader.ambient,
                probe: shader.probe,
                translated: OnceLock::new(),
                variant: Some(variant),
            })
        })
        .clone()
}

/// A translated shader and the console resources its code reads.
#[cfg(windows)]
pub(crate) struct Translated {
    pub(crate) host: victory_shader::emit::HostShader,
    /// A compute program's threads in a group.
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) used: Vec<victory_shader::UsedResource>,
    pub(crate) tables: crate::draw::TablePlan,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]).
    pub(crate) stores_by_address: bool,
    /// Whether it stores through a view it picks from the heap by an index,
    /// once asked (`crate::picked`).
    pub(crate) picks: std::sync::atomic::AtomicU8,
    /// Whether its code can read a view: the view heap among its root
    /// parameters (SM 6.6 picks by an index), an SRV range it reads, or a
    /// root-indexed view; true when its code is not known. A stage that
    /// cannot does not read a depth plane through a view the layer does not
    /// see (`VICTORY_DEPTH_READ_SAMPLED`, `draw::view_read_bits`).
    pub(crate) reads_views: bool,
}

#[cfg(windows)]
impl Shader {
    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        self.translated
            .get_or_init(|| {
                let done = {
                    let _translation = crate::timeline::span("pipeline: translate a shader");
                    translate(&self.container, self.variant)
                };
                // `VICTORY_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("VICTORY_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                if let Ok(t) = &done {
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) if victory_core::logging::detail_events() => tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader translated"
                    ),
                    Ok(_) => {},
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader does not translate; its pipelines' draws are dropped"
                    ),
                }
                done.ok()
            })
            .as_ref()
    }
}

#[cfg(windows)]
impl Shader {
    /// The console programs of the container; `None` if they are not known.
    pub(crate) fn programs(&self) -> Option<Vec<victory_shader::NativeProgram>> {
        use victory_shader::{Container, FourCC};
        let c = Container::parse(&self.container).ok()?;
        let part = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC))?;
        victory_shader::native_programs(part.data).ok()
    }
}

/// Shaders translated so far: compute ones, of them those that can store
/// through raw addresses ([`stores_by_address`]), and shaders of any stage
/// whose programs are not known (taken as storing so). A dispatch of such a
/// pipeline makes every record read from an indirect batch kept open over
/// it a possibly old one (`crate::draw`), and
/// `VICTORY_INDIRECT_BATCH_SAFE=1` ends the batch for it.
static BY_ADDRESS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`BY_ADDRESS`], for the frame line.
pub(crate) fn by_address_counts() -> [u64; 3] {
    std::array::from_fn(|i| BY_ADDRESS[i].load(std::sync::atomic::Ordering::Relaxed))
}

#[cfg(windows)]
fn translate(container: &[u8], variant: Option<crate::fallback::Variant>) -> Result<Translated, String> {
    use victory_shader::{Container, FourCC, HwStage};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) {
        Some(part) => victory_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = crate::shader_cache::host_shader(container, variant)?;
    let stores = programs.is_empty() || programs.iter().any(stores);
    let threads = programs.iter().find_map(|p| match &p.io {
        victory_shader::native::StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => Some(cs.threads),
        _ => None,
    });
    let stores_by_address = programs.is_empty() || programs.iter().any(stores_by_address);
    // Counted for the frame line: of compute shaders, how many can.
    if programs.is_empty() {
        BY_ADDRESS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    } else if programs.iter().any(|p| matches!(p.io, victory_shader::native::StageIo::Cs(_))) {
        BY_ADDRESS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        BY_ADDRESS[1].fetch_add(u64::from(stores_by_address), std::sync::atomic::Ordering::Relaxed);
    }
    let program = programs.into_iter().find(|p| {
        matches!(
            p.stage,
            HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
        )
    });
    let reads_views = program.as_ref().is_none_or(|p| {
        use victory_shader::native::RootType;
        p.layout.iter().any(|r| r.root == RootType::ResourceHeap)
            || p.used.iter().any(|u| u.kind == victory_shader::ResourceType::Srv)
    }) || !host.root_indexed_views.is_empty();
    let used = program.map(|p| p.used).unwrap_or_default();
    let tables = crate::draw::TablePlan::new(&used, &host.root_indexed_views);
    Ok(Translated {
        host,
        threads,
        used,
        tables,
        stores,
        stores_by_address,
        picks: Default::default(),
        reads_views,
    })
}

/// The compute pipelines of the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`; its programs are the ones with a spilled
/// user-data table) run **all or none**. Its stages feed each other
/// through memory: a stage that runs on what a dropped stage never wrote
/// computes its store offsets from garbage. The structures lie in plain
/// title memory, between the title's own objects, and a root view has no
/// size, so those stores land on the neighbours (run 98, with 14 of 35
/// stages translated: the title died within a second of the first builder
/// submission, on pointers that had become bounding-box bit patterns).
///
/// So a builder dispatch runs only while every builder pipeline the title
/// has created has a host pipeline; the first builder dispatch makes them
/// all on the spot instead of over the next frames (a stage "still being
/// made" would be a dropped stage). With `VICTORY_PREBUILT_ONLY` they are
/// the workers' to make, so that dispatch waits for them (up to
/// [`builder_wait`]); before, it found 16 of 53 "being made" (all loaded
/// from the library a millisecond later) and turned the builder off for the
/// rest of the run: every stage dropped as "resting", no structure built,
/// the stand-in on and Ray Regeneration never called (runs of 2026-11-27,
/// 15:25 to 17:28). One still missing after that is looked at again once
/// a frame, and when the builder becomes whole after dropping stages it
/// starts with the frame after next (no stage on what a dropped one should
/// have written). A stage that could not be bound stops the stages after it
/// for the rest of that frame and the next ([`builder_rests`]).
///
/// shortcut: and only with `VICTORY_BVH_BUILDER=1`, until a run has shown
/// the whole builder and the host side of title memory by address
/// (`memory.rs`) working on a card; nothing reads the structures before
/// the programs that walk them translate.
#[cfg(windows)]
struct Builder {
    pipelines: Vec<Arc<make::Pending>>,
    /// Every one of `pipelines` has a host pipeline.
    whole: bool,
    /// How many of `pipelines` there were at the last wait for them (a new
    /// one is waited for again).
    waited: usize,
    /// The frame last looked at (without a wait: once a frame).
    looked: u64,
    /// A stage was dropped since the builder was last whole.
    dropped: bool,
    /// No stage runs before this frame.
    rests: u64,
}

#[cfg(windows)]
static BUILDER: Mutex<Builder> = Mutex::new(Builder::new());

/// Earliest frame eligible to record builder stages, or `u64::MAX`
/// while its pipelines are still unverified. Only the builder mutex
/// holder publishes eligibility or invalidates it.
#[cfg(windows)]
static BUILDER_READY_FROM: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// What a look at the builder found ([`Builder::look`]).
#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Look {
    /// Its stages run.
    Runs,
    /// Whole now, after stages were dropped: it runs from that frame on.
    WholeFrom(u64),
    /// Not whole: looked at again in the next frame (`true`: after a wait).
    Missing(bool),
    /// Resting, or looked at already in this frame.
    Rests,
}

#[cfg(windows)]
impl Builder {
    const fn new() -> Builder {
        Builder {
            pipelines: Vec::new(),
            whole: false,
            waited: 0,
            looked: u64::MAX,
            dropped: false,
            rests: 0,
        }
    }

    fn ready_from(&self) -> u64 {
        if self.whole { self.rests } else { u64::MAX }
    }

    /// At a dispatch of a stage in frame `now`: whether it runs. `made`
    /// makes the pipelines (waiting for them when told to) and says whether
    /// all have host pipelines.
    fn look(&mut self, now: u64, made: impl FnOnce(&[Arc<make::Pending>], bool) -> bool) -> Look {
        if self.pipelines.is_empty() || now < self.rests {
            return Look::Rests;
        }
        if self.whole {
            return Look::Runs;
        }
        let wait = self.waited != self.pipelines.len();
        if !wait && self.looked == now {
            self.dropped = true;
            return Look::Rests;
        }
        self.waited = self.pipelines.len();
        self.looked = now;
        if !made(&self.pipelines, wait) {
            self.dropped = true;
            return Look::Missing(wait);
        }
        self.whole = true;
        if std::mem::take(&mut self.dropped) {
            self.rests = now.saturating_add(2);
            return Look::WholeFrom(self.rests);
        }
        Look::Runs
    }
}

/// How long the first dispatch of the structure builder waits for its
/// programs' host pipelines with `VICTORY_PREBUILT_ONLY`
/// (`VICTORY_BVH_WAIT_MS`, 10 s, below the title's 30 s watchdog; 0: no
/// wait, as before, but looked at again once a frame; the stages until
/// then are dropped).
#[cfg(windows)]
fn builder_wait() -> std::time::Duration {
    static WAIT: OnceLock<std::time::Duration> = OnceLock::new();
    *WAIT.get_or_init(|| {
        let ms = std::env::var("VICTORY_BVH_WAIT_MS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(10_000);
        std::time::Duration::from_millis(ms)
    })
}

/// Whether `shaders` are a pipeline of the structure builder.
#[cfg(windows)]
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use victory_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    let Ok(c) = Container::parse(&shader.container) else {
        return false;
    };
    c.part(FourCC::DXIL)
        .and_then(|part| victory_shader::native_programs(part.data).ok())
        .is_some_and(|programs| programs.iter().any(victory_shader::spill::is_spilled))
}

/// `VICTORY_BVH_QUARANTINE=1`: what the structure builder's stages store
/// stays in the host's copies and is not copied back into title memory. A
/// check for a first run of the whole builder: a stage that stores where
/// it should not can then not reach the title's own objects (run 98), and
/// the programs that walk the structures read the host's copies anyway.
/// shortcut: not a way to run: the title also reads results back (sizes,
/// counters) and gets none, and a copy's pages are overwritten from title
/// memory when the title writes them.
#[cfg(windows)]
pub(crate) fn builder_quarantined(this: This) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    is_builder(this) && *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_QUARANTINE").is_some_and(|v| v == "1"))
}

/// Whether the title's pipeline `this` is one of the structure builder's.
#[cfg(windows)]
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// A stage of the builder was dropped after all: none runs for the rest of
/// this frame and the next (what it fed is not there).
#[cfg(windows)]
pub(crate) fn builder_rests(why: &'static str) {
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    b.rests = crate::frame::current().saturating_add(2);
    BUILDER_READY_FROM.store(b.ready_from(), std::sync::atomic::Ordering::Release);
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
        tracing::warn!(why, "the ray-tracing structure builder rests for this frame and the next: its stages run all or none");
    }
}

/// Whether the builder is asked for (`VICTORY_BVH_BUILDER=1`): without it,
/// every stage of it is dropped (counted as such, `crate::drops`).
#[cfg(windows)]
pub(crate) fn builder_asked() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1"))
}

/// At a dispatch of a builder pipeline: whether the builder runs (see
/// [`Builder`]). A look that waits holds the lock: the title's other
/// recording threads wait with it rather than drop the stages of that frame
/// (the static structures are unpacked once, when streamed in).
#[cfg(windows)]
pub(crate) fn builder_runs() -> bool {
    use std::sync::atomic::{AtomicU32, Ordering::{Acquire, Relaxed, Release}};
    if !builder_asked() {
        return false;
    }
    let now = crate::frame::current();
    let ready_from = BUILDER_READY_FROM.load(Acquire);
    if ready_from != u64::MAX {
        return now >= ready_from;
    }
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    let began = std::time::Instant::now();
    let look = b.look(now, |pipelines, wait| {
        let limit = if wait && crate::prebuilt::on() { builder_wait() } else { std::time::Duration::ZERO };
        make::all_within(pipelines, limit)
    });
    let previous = BUILDER_READY_FROM.swap(b.ready_from(), Release);
    match look {
        Look::Runs | Look::WholeFrom(_) if previous == u64::MAX => {
            let from = if let Look::WholeFrom(frame) = look { frame } else { now };
            tracing::info!(
                pipelines = b.pipelines.len(),
                waited_ms = began.elapsed().as_millis() as u64,
                frame = now,
                from,
                "translated ray-tracing builder pipelines are ready; stage recording starts at the reported frame"
            );
        }
        Look::Missing(waited) => {
            static SAID: AtomicU32 = AtomicU32::new(0);
            // The first looks, then one in 600 (some 10 s at 60 frames).
            let said = SAID.fetch_add(1, Relaxed);
            if said < 4 || said.is_multiple_of(600) {
                let missing: Vec<String> = b
                    .pipelines
                    .iter()
                    .filter(|p| make::state(p) != "made")
                    .map(|p| format!("{} {}", make::hashes(p), make::state(p)))
                    .collect();
                tracing::warn!(
                    missing = missing.len(),
                    of = b.pipelines.len(),
                    which = ?missing,
                    waited_ms = if waited { began.elapsed().as_millis() as u64 } else { 0 },
                    looks = said + 1,
                    "the ray-tracing structure builder waits: not all of its programs have a host pipeline, and its stages run all or none (looked at again once a frame)"
                );
            }
        }
        _ => {}
    }
    matches!(look, Look::Runs)
}

/// Whether all builder pipelines have been verified and the builder is
/// outside its recovery interval. This is CPU recording eligibility.
#[cfg(windows)]
pub(crate) fn builder_whole() -> bool {
    if !builder_asked() {
        return false;
    }
    let ready_from = BUILDER_READY_FROM.load(std::sync::atomic::Ordering::Acquire);
    ready_from != u64::MAX && crate::frame::current() >= ready_from
}

/// Whether a console program can store to buffer memory: it has a buffer,
/// typed-buffer, scalar-memory, flat or global store or atomic, or code
/// that is not all known (an instruction of those kinds outside our table,
/// an indirect jump, code that does not decode). Stores to textures
/// (image instructions) and to the program's own scratch memory do not
/// count: neither reaches a buffer's host copy. After upstream #413,
/// which leaves scalar-memory stores out and counts image stores.
#[cfg(windows)]
fn stores(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Smem
            | Encoding::Flat
            | Encoding::Global => name.is_none_or(|n| {
                (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
            }),
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

/// Whether a console program can store to memory through raw addresses
/// (`crate::memory`): a flat or global store or atomic, or code that does
/// not decode. The programs that only walk ray-tracing structures do not,
/// whatever they store through views.
#[cfg(windows)]
fn stores_by_address(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        matches!(i.encoding, Encoding::Flat | Encoding::Global)
            && i.name()
                .is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
    })
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    #[cfg(windows)]
    host: Arc<make::Pending>,
    /// One of the ray-tracing structure builder's ([`Builder`]).
    #[cfg(windows)]
    builder: bool,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// Records the shaders on the first bind when detailed logging is enabled.
pub(crate) fn bound(this: This) {
    if this.is_null() || !victory_core::logging::detail_events() || !tracing::enabled!(tracing::Level::INFO) {
        return;
    }
    let p = pipeline(this);
    use std::sync::atomic::Ordering::Relaxed;
    if p.bound.load(Relaxed) || p.bound.swap(true, Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::info!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "first bind");
    }
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
#[cfg(windows)]
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// Tests: synthetic `Shader` with a pre-built `Translated` payload.
#[cfg(all(test, windows))]
pub(crate) fn test_shader_with_translated(
    stage: &'static str,
    hash: &str,
    translated: Translated,
) -> Arc<Shader> {
    let cell = OnceLock::new();
    let _ = cell.set(Some(translated));
    Arc::new(Shader {
        stage,
        hash: hash.to_owned(),
        container: Vec::new(),
        ambient: None,
        probe: None,
        translated: cell,
        variant: None,
    })
}

/// Tests: real title `Pipeline` COM object backed by a pre-built `HostPipeline`.
#[cfg(all(test, windows))]
pub(crate) fn test_pipeline_with_host(
    shaders: Vec<Arc<Shader>>,
    host: host::HostPipeline,
) -> This {
    let pending = Arc::new(make::Pending::from_ready(shaders.clone(), host));
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        host: pending,
        builder: false,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    let mut out: This = std::ptr::null();
    let hr = object::hand_out(PIPELINE, pipeline, &PIPELINE_IIDS[0], &PIPELINE_IIDS, &mut out);
    assert_eq!(hr, crate::object::S_OK);
    out
}

/// Host pipelines queued and not made yet.
#[cfg(windows)]
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
#[cfg(all(windows, feature = "diagnostics"))]
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "VICTORY_SKIP_PIPELINES expects 16-digit shader hashes"
                );
                None
            }
        })
        .collect()
}

#[cfg(all(windows, feature = "diagnostics"))]
fn skipped_shader(p: &Pipeline) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("VICTORY_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if hashes.is_empty() {
        return None;
    }
    p.shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(pipeline(this)).is_some()
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(p)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| make::missing(&p.host))
    };
    if let Some(why) = why {
        note_why(why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_why(why: String) {
    crate::capture::op(0, || format!("DROPPED {why}"));
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    #[cfg(windows)] graphics: Option<Box<host::GraphicsState>>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline state");
    #[cfg(windows)]
    let host = Arc::new(make::Pending::new(shaders.clone(), graphics));
    #[cfg(windows)]
    known::note(host.key(), &shaders, host.graphics.as_deref());
    #[cfg(windows)]
    make::early(&host);
    #[cfg(windows)]
    let builder = of_builder(&shaders);
    #[cfg(windows)]
    if builder {
        // Another stage: the group is looked at again at its next dispatch.
        let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
        BUILDER_READY_FROM.store(u64::MAX, std::sync::atomic::Ordering::Release);
        b.pipelines.push(host.clone());
        b.whole = false;
    }
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        #[cfg(windows)]
        host,
        #[cfg(windows)]
        builder,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let _creating = crate::spikes::timer(crate::spikes::k::PIPE_CREATE);
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(
        shaders,
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let _creating = crate::spikes::timer(crate::spikes::k::PIPE_CREATE);
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let _creating = crate::spikes::timer(crate::spikes::k::PIPE_CREATE);
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    #[cfg(windows)]
    let mut graphics = host::GraphicsState::default();
    let mut at = 0;
    while at + 8 <= desc.size {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject of unknown size; the rest is ignored"
            );
            break;
        };
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8.
            let code = unsafe { &*desc.stream.add(at + 8).cast::<Bytecode>() };
            shaders.extend(copy(stage, code));
        }
        #[cfg(windows)]
        // SAFETY: a whole subobject of this kind lies at `at`.
        unsafe {
            graphics.read(kind, desc.stream.add(at))
        };
        at += size;
    }
    hand_out(
        shaders,
        #[cfg(windows)]
        Some(Box::new(graphics)),
        iid,
        out,
    )
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_recorded::<Pipeline>(this, object::no_bytes)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(windows)]
pub(crate) mod host;
#[cfg(windows)]
pub mod known;
#[cfg(windows)]
mod library;
#[cfg(windows)]
mod make;
#[cfg(windows)]
mod unwritten;

/// The shader container with the full hash `full`, as the logs name it, if
/// the title has passed one to a creation method (for `unwritten`).
#[cfg(windows)]
fn known_container(full: &[u8; 32]) -> Option<String> {
    let shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders.as_ref()?.get(full).map(|s| format!("{s:?}"))
}

/// A creation through device method 0x1c8 or 0x218 (`slot`), which are not
/// written (`unwritten`): `None`, for the caller to refuse it as before,
/// unless `VICTORY_PIPELINE_METHODS=stub` asks for a pipeline without
/// shaders, whose draws and dispatches are counted by description and
/// dropped. The description is looked at only if that, the trace or the
/// saving of its pieces is asked for.
#[cfg(windows)]
pub(crate) fn unwritten_created(slot: usize, desc: *const u8, iid: *const Iid, out: *mut This) -> Option<HRESULT> {
    if !unwritten::watched() {
        return None;
    }
    unwritten_created_as(unwritten::mode(), slot, desc, iid, out)
}

#[cfg(windows)]
fn unwritten_created_as(
    mode: unwritten::Mode,
    slot: usize,
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> Option<HRESULT> {
    let seen = unwritten::look(slot, desc as usize);
    if mode != unwritten::Mode::Stub {
        return None;
    }
    // Not through `hand_out`: a stub is not noted for the next run
    // (`known`), started early or looked up in the library.
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        host: Arc::new(make::Pending::of_unwritten(seen)),
        builder: false,
        shaders: Vec::new(),
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    let hr = object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out);
    if hr == object::S_OK {
        unwritten::stub_handed(slot);
    }
    Some(hr)
}

/// Whether the title's pipeline `this` is a stub of a creation method that
/// is not written; if so, a draw or dispatch recorded with it is counted
/// for its description, the first one logged with `bound` (what it draws
/// into). Asked once for each draw that found no host pipeline, nowhere
/// else.
#[cfg(windows)]
pub(crate) fn unwritten_drew(this: This, bound: impl FnOnce() -> String) -> bool {
    !this.is_null()
        && pipeline(this).host.unwritten().is_some_and(|seen| {
            seen.drew(bound);
            true
        })
}

/// The kinds [`unwritten_drew_as`] counts a stub's dropped call by.
#[cfg(windows)]
pub(crate) use unwritten::kind as unwritten_kind;

/// [`unwritten_drew`], and if `this` is a stub the call is counted by its
/// `kind` too ([`unwritten_kind`]), since the start, for the line. Asked
/// where [`unwritten_drew`] is, so only for a call that found no host
/// pipeline.
#[cfg(windows)]
pub(crate) fn unwritten_drew_as(this: This, kind: usize, bound: impl FnOnce() -> String) -> bool {
    let stub = unwritten_drew(this, bound);
    if stub {
        unwritten::dropped_as(kind);
    }
    stub
}

/// The line of the creation methods that are not written
/// (`unwritten::line`), over `frames` frames.
#[cfg(windows)]
pub(crate) fn unwritten_line(frames: f64) -> Option<String> {
    unwritten::line(frames)
}

/// Lets the pipeline library's mapped file go from memory when no pipeline
/// has loaded for a while (`library::trim`); called by the host's sweep.
#[cfg(windows)]
pub(crate) fn trim_library() {
    library::trim();
}

/// The pipeline library's part of the report when the host device is
/// removed (`library::removal_note`).
#[cfg(windows)]
pub(crate) fn library_removal_note() -> String {
    library::removal_note()
}

/// Keeps compiled host pipelines, and the list of title pipelines to start
/// early, in `dir` (a folder of the cache) across runs.
#[cfg(windows)]
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    crate::own::use_folder(dir.with_file_name("own"));
    library::use_pipeline_cache(dir);
}

/// Saves the pipeline cache now if anything was added (at the end of a run).
#[cfg(windows)]
pub fn save_pipeline_cache() {
    library::save(true);
    known::flush();
    let (own_stored, own_compiled) = crate::own::counts();
    let (hits, translated) = crate::shader_cache::counts();
    let misses = crate::prebuilt::misses();
    tracing::info!(
        shaders_from_store = hits,
        shaders_translated = translated,
        shaders_known_failing = crate::shader_cache::known_failing(),
        pipelines_loaded = library::LOADED.load(std::sync::atomic::Ordering::Relaxed),
        pipelines_compiled = library::MADE.load(std::sync::atomic::Ordering::Relaxed),
        own_from_store = own_stored,
        own_compiled,
        prebuilt_misses = misses.total(),
        prebuilt_distinct = misses.distinct,
        "work of the run: from the stores, and done in the run"
    );
}

/// Tests elsewhere: a stub of the creation method at `slot`, made as
/// `VICTORY_PIPELINE_METHODS=stub` makes one, of a description that `hash`
/// tells from every other (to be released).
#[cfg(all(test, windows))]
pub(crate) fn test_unwritten_stub(slot: usize, hash: u64) -> This {
    let root_iid = guid(0xc54a6b66, 0x72df, 0x4ee8, [0x8b, 0xe5, 0xa9, 0x46, 0xa1, 0x42, 0x92, 0x14]);
    let blob = [7u8; 64];
    let mut root: This = std::ptr::null();
    assert_eq!(crate::root::create(std::ptr::null(), 0, blob.as_ptr(), blob.len(), &root_iid, &mut root), object::S_OK);
    let pieces = [vec![0x11u8; 0x1c], vec![0x22; 0x14], hash.to_le_bytes().repeat(0x30), vec![0x44; 0x118]];
    let mut words = vec![root as u64];
    for piece in &pieces {
        words.extend([piece.as_ptr() as u64, piece.len() as u64]);
    }
    words.extend([0, 0, hash]);
    words.resize(unwritten::WORDS, 0);
    let mut out: This = std::ptr::null();
    let hr = unwritten_created_as(unwritten::Mode::Stub, slot, words.as_ptr().cast(), &PIPELINE_IIDS[0], &mut out);
    assert_eq!(hr, Some(object::S_OK));
    crate::object::slot::<extern "system" fn(This) -> u32>(root, 0x10)(root);
    out
}

/// Tests elsewhere: the label of stub `this`'s description (`#id of
/// 0x1c8`) and the draws and dispatches counted for it and not yet taken by
/// the line.
#[cfg(all(test, windows))]
pub(crate) fn test_unwritten_drawn(this: This) -> (String, u64) {
    let seen = pipeline(this).host.unwritten().expect("a stub");
    (seen.label(), seen.counted().2)
}

#[cfg(test)]
mod tests {
    /// A description as the two methods' are seen, in test memory: a root
    /// signature of ours, four pieces, two words and `hash`. Its words (room
    /// for all a look reads), the signature, and the pieces they point at.
    #[cfg(windows)]
    fn unwritten_description(hash: u64) -> (Vec<u64>, crate::object::This, [Vec<u8>; 4]) {
        use crate::object::{S_OK, This};
        let root_iid = super::guid(0xc54a6b66, 0x72df, 0x4ee8, [0x8b, 0xe5, 0xa9, 0x46, 0xa1, 0x42, 0x92, 0x14]);
        let blob = [7u8; 64];
        let mut root: This = std::ptr::null();
        assert_eq!(crate::root::create(std::ptr::null(), 0, blob.as_ptr(), blob.len(), &root_iid, &mut root), S_OK);
        let pieces = [vec![0x11u8; 0x1c], vec![0x22; 0x14], hash.to_le_bytes().repeat(0x30), vec![0x44; 0x118]];
        let mut words = vec![root as u64];
        for piece in &pieces {
            words.extend([piece.as_ptr() as u64, piece.len() as u64]);
        }
        words.extend([0, 0, hash]);
        words.resize(super::unwritten::WORDS, 0);
        (words, root, pieces)
    }

    #[cfg(windows)]
    fn release(this: crate::object::This) {
        crate::object::slot::<extern "system" fn(crate::object::This) -> u32>(this, 0x10)(this);
    }

    /// A creation through a method that is not written (`super::unwritten`):
    /// refused, it is only looked at; as a stub it is a pipeline of ours
    /// without a host pipeline, whose draws are counted for its description
    /// and which queues nothing for the workers.
    #[cfg(windows)]
    #[test]
    fn a_stub_of_an_unwritten_method_counts_its_draws() {
        use super::{PIPELINE_IIDS, host_pipeline, pipeline, unwritten, unwritten_created_as, unwritten_drew};
        use crate::object::{S_OK, This};
        let (words, root, _pieces) = unwritten_description(0x5eed_0218_0000_0001);
        let desc = words.as_ptr().cast::<u8>();

        let mut out: This = std::ptr::null();
        assert_eq!(unwritten_created_as(unwritten::Mode::Refuse, 0x218, desc, &PIPELINE_IIDS[0], &mut out), None);
        assert!(out.is_null());
        assert_eq!(unwritten_created_as(unwritten::Mode::Stub, 0x218, desc, &PIPELINE_IIDS[0], &mut out), Some(S_OK));
        assert!(!out.is_null());
        let seen = pipeline(out).host.unwritten().expect("a stub").clone();
        let (what, calls, drawn) = seen.counted();
        assert!(what.starts_with("root signature ") && what.contains("(64 bytes); block-a: 0x1c bytes"), "{what}");
        assert!(what.contains("; stage0-code: 0x180 bytes") && what.contains("; stage0-data: 0x118 bytes"), "{what}");
        assert!(what.ends_with("; then [0, 0, 5eed021800000001]"), "{what}");
        assert_eq!((calls, drawn), (2, 0));

        // Its draws find no host pipeline, at once, and are counted.
        assert!(host_pipeline(out).is_none());
        assert_eq!(super::make::state(&pipeline(out).host), "no host pipeline");
        assert!(unwritten_drew(out, || "targets []".to_owned()));
        assert!(unwritten_drew(out, || unreachable!("only the first draw is described")));
        assert!(!unwritten_drew(std::ptr::null(), String::new));
        assert_eq!(seen.counted().2, 2);

        release(out);
        release(root);
    }

    /// An indirect execution that is not run while a stub is bound is
    /// counted for the stub's method and description, and as a drop for
    /// that reason, whatever its kind and whether its signature could be
    /// read; with any other pipeline bound, or none, it is not.
    #[cfg(windows)]
    #[test]
    fn an_indirect_execution_with_a_stub_is_counted() {
        use super::{PIPELINE_IIDS, pipeline, unwritten, unwritten_created_as};
        use crate::drops::{Dropped, counted};
        use crate::object::{S_OK, This};
        let stub = |slot: usize, hash: u64| {
            let (words, root, pieces) = unwritten_description(hash);
            let mut out: This = std::ptr::null();
            let hr = unwritten_created_as(unwritten::Mode::Stub, slot, words.as_ptr().cast(), &PIPELINE_IIDS[0], &mut out);
            assert_eq!(hr, Some(S_OK));
            (out, root, pieces)
        };
        let (graphics, root_a, _a) = stub(0x1c8, 0x5eed_01c8_0000_0002);
        let (compute, root_b, _b) = stub(0x218, 0x5eed_0218_0000_0003);
        let of = |this: This| pipeline(this).host.unwritten().expect("a stub").clone();
        let (drawn, dispatched) = (of(graphics), of(compute));
        assert!(drawn.label().ends_with(" of 0x1c8") && dispatched.label().ends_with(" of 0x218"));
        assert_ne!(drawn.label(), dispatched.label());

        let before = counted(Dropped::Unwritten);
        let mut state = crate::draw::State::default();
        // No pipeline bound: nothing of ours to count.
        state.indirect_dropped(Some(0));
        // Draw, indexed draw, mesh dispatch, and a signature that was not
        // read, with the graphics stub.
        state.set_pipeline(graphics);
        for kind in [Some(0), Some(1), Some(10), None] {
            state.indirect_dropped(kind);
        }
        // Dispatch and the console's single-pass dispatch with the other.
        state.set_pipeline(compute);
        for kind in [Some(2), Some(105)] {
            state.indirect_dropped(kind);
        }
        assert_eq!((drawn.counted().2, dispatched.counted().2), (4, 2));
        // (At least: other tests count drops of this reason too.)
        assert!(counted(Dropped::Unwritten) >= before + 6);

        for this in [graphics, compute, root_a, root_b] {
            release(this);
        }
    }
    /// The look at the structure builder (`super::Builder`): a first look
    /// that finds its programs still being made no longer turns it off for
    /// the run (runs of 2026-11-27, `VICTORY_PREBUILT_ONLY=1`).
    #[cfg(windows)]
    #[test]
    fn the_builder_is_looked_at_again_until_whole() {
        use super::{Builder, Look, make::Pending};
        use std::sync::Arc;
        let mut b = Builder::new();
        // Nothing created yet.
        assert_eq!(b.look(1, |_, _| unreachable!()), Look::Rests);
        b.pipelines.extend((0..3).map(|_| Arc::new(Pending::new(Vec::new(), None))));
        // The first look waits; still missing.
        assert_eq!(b.look(10, |_, wait| { assert!(wait); false }), Look::Missing(true));
        assert_eq!(b.ready_from(), u64::MAX);
        // Once a frame after that, without a wait.
        assert_eq!(b.look(10, |_, _| unreachable!()), Look::Rests);
        assert_eq!(b.look(11, |_, wait| { assert!(!wait); false }), Look::Missing(false));
        // Whole after stages were dropped: from the frame after next.
        assert_eq!(b.look(12, |_, _| true), Look::WholeFrom(14));
        assert_eq!(b.ready_from(), 14);
        assert_eq!(b.look(13, |_, _| unreachable!()), Look::Rests);
        assert_eq!(b.look(14, |_, _| unreachable!()), Look::Runs);
        // Another program: waited for again, and nothing was dropped.
        b.pipelines.push(Arc::new(Pending::new(Vec::new(), None)));
        b.whole = false;
        assert_eq!(b.ready_from(), u64::MAX);
        assert_eq!(b.look(15, |_, wait| { assert!(wait); true }), Look::Runs);
        assert!(b.ready_from() <= 15);
    }

    /// Whole at the first look (all made within the wait): runs at once,
    /// as the a-publier runs did.
    #[cfg(windows)]
    #[test]
    fn a_builder_whole_at_the_first_look_runs_at_once() {
        use super::{Builder, Look, make::Pending};
        use std::sync::Arc;
        let mut b = Builder::new();
        b.pipelines.push(Arc::new(Pending::new(Vec::new(), None)));
        assert_eq!(b.look(5, |_, _| true), Look::Runs);
        assert_eq!(b.look(5, |_, _| unreachable!()), Look::Runs);
    }

    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn skip_hashes_accepts_full_hashes_only() {
        assert!(super::parse_skip_hashes(" , ").is_empty());
        assert_eq!(
            super::parse_skip_hashes(" 0123456789ABCDEF, 0123456789abcde, xyz, 0011223344556677,"),
            ["0123456789abcdef", "0011223344556677"]
        );
    }

    use super::*;
    use crate::object::{S_OK, slot};

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container.clone()))
            .collect()
    }

    #[test]
    fn pipelines_keep_their_shaders() {
        let (vs, ps) = ([1u8, 2, 3], [4u8; 5]);
        let none = || Bytecode {
            code: std::ptr::null(),
            size: 0,
        };
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                Bytecode {
                    code: vs.as_ptr(),
                    size: vs.len(),
                },
                Bytecode {
                    code: ps.as_ptr(),
                    size: ps.len(),
                },
                none(),
                none(),
                none(),
            ],
        };
        let mut p = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        assert_eq!(
            shaders(p),
            [("vertex", vs.to_vec()), ("pixel", ps.to_vec())]
        );
        // A second pipeline with the same pixel shader shares its container.
        let mut q = std::ptr::null();
        create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut q);
        assert!(Arc::ptr_eq(
            &pipeline(p).shaders[1],
            &pipeline(q).shaders[1]
        ));
        assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);
    }

    /// The stream layout the title builds (title+0x86f090): root
    /// signature, five shader slots (the first a mesh shader), blend, sample
    /// mask, rasterizer, depth-stencil 1, sample description, input layout,
    /// topology, render target and depth formats: 0x2b0 bytes.
    #[test]
    fn streams_yield_their_shaders() {
        let (ms, ps) = ([9u8; 7], [4u8; 5]);
        let mut stream = vec![0u8; 0x2b0];
        let mut put = |at: usize, v: u64| stream[at..at + 8].copy_from_slice(&v.to_le_bytes());
        for (at, kind) in [
            (0x10, 24),
            (0x28, 2),
            (0x40, 3),
            (0x58, 4),
            (0x70, 5),
            (0x88, 8),
            (0x1d8, 9),
            (0x1e0, 10),
            (0x210, 21),
            (0x250, 17),
            (0x260, 12),
            (0x278, 14),
            (0x280, 15),
            (0x2a8, 16),
        ] {
            put(at, kind);
        }
        put(0x18, ms.as_ptr() as u64);
        put(0x20, ms.len() as u64);
        put(0x30, ps.as_ptr() as u64);
        put(0x38, ps.len() as u64);
        // Topology type 3 (triangles), one render target of format 28.
        put(0x278, 14 | 3 << 32);
        put(0x280, 15 | 28 << 32);
        put(0x2a0, 1 << 32);
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p);
        assert_eq!(hr, S_OK);
        assert_eq!(shaders(p), [("mesh", ms.to_vec()), ("pixel", ps.to_vec())]);
        #[cfg(windows)]
        {
            let g = pipeline(p).host.graphics.as_deref().unwrap();
            assert_eq!(g.topology.0, 3);
            assert_eq!(
                (g.targets.NumRenderTargets, g.targets.RTFormats[0].0),
                (1, 28)
            );
        }
    }
}
