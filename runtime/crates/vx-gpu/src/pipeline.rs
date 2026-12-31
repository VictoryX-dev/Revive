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

use std::mem::offset_of;
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use rustc_hash::FxHashMap;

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
    /// Full 32-byte BLAKE3 digest of `container` (cached for zero-rehash lookups).
    pub(crate) full_hash: [u8; 32],
    /// Builds or consumes data in the title's culling chain (`crate::cullfirst`).
    pub(crate) cull: bool,
    container: Arc<[u8]>,
    translated: OnceLock<Option<Translated>>,
    /// A pixel program's quad mask variant ([`Shader::quad_translated`]).
    quad: OnceLock<Option<Translated>>,
    /// Its translation that reads every table constant view through the lists
    /// ([`Shader::lists_translated`]).
    lists: OnceLock<Option<Translated>>,
    /// Lazily computed static full-overwrite proof for compute shaders
    /// (`crate::twin_overwrite`, `REVIVE_TWIN_OVERWRITE_SKIP`).
    overwrite: OnceLock<(crate::twin_overwrite::ComputeOverwriteProfile, bool)>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<FxHashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);
/// Full hashes of shader containers that draw the title's shadows
/// (`crate::cullfirst::shadow_container`), kept in a side set so `struct Shader`
/// keeps its exact field layout across submodules.
static ANY_SHADOW_SHADER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SHADOW_SHADERS: parking_lot::RwLock<Option<rustc_hash::FxHashSet<[u8; 32]>>> =
    parking_lot::RwLock::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the bytes of their host code. None of them is ever let go.
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table keeps in memory: containers and their bytes,
/// translations and their bytes.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    shader_hashed(stage, bytes, blake3::hash(bytes))
}

/// `full` was computed from these bytes, not from a pipeline's short recorded name.
fn shader_hashed(stage: &'static str, bytes: &[u8], full: blake3::Hash) -> Arc<Shader> {
    let mut shaders = SHADERS.lock();
    let full_bytes = *full.as_bytes();
    shaders
        .get_or_insert_with(FxHashMap::default)
        .entry(full_bytes)
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            let hash = full.to_hex()[..16].to_owned();
            let cull = crate::cullfirst::on()
                && (crate::cullfirst::of_container(stage, bytes) || crate::cullfirst::window_draw(&hash));
            if crate::cullfirst::shadow_container(bytes) {
                SHADOW_SHADERS
                    .write()
                    .get_or_insert_with(rustc_hash::FxHashSet::default)
                    .insert(full_bytes);
                ANY_SHADOW_SHADER.store(true, std::sync::atomic::Ordering::Release);
            }
            Arc::new(Shader {
                stage,
                hash,
                full_hash: full_bytes,
                cull,
                container: Arc::from(bytes),
                translated: OnceLock::new(),
                quad: OnceLock::new(),
                lists: OnceLock::new(),
                overwrite: OnceLock::new(),
            })
        })
        .clone()
}

/// Binding policy used by the translation, including packed cache hits.
/// A replacement candidate uses Lists even when its replacement is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Bindings {
    Normal,
    Lean,
    Lists,
}

impl Bindings {
    fn for_stage(quad: bool, lists: bool, lean: bool) -> Self {
        // A lean retry can still overflow on direct constants. Lists
        // disables both those and promotions. Quad masking has no lists variant.
        if lists && !quad {
            Self::Lists
        } else if lean {
            Self::Lean
        } else {
            Self::Normal
        }
    }
}

/// A translated shader and the console resources its code reads.
pub(crate) struct Translated {
    bindings: Bindings,
    pub(crate) host: vx_shader::emit::HostShader,
    pub(crate) used: Vec<vx_shader::UsedResource>,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]);
    /// true when its code is not known.
    pub(crate) stores_by_address: bool,
    /// Whether it can store to textures through unordered access
    /// ([`stores_images`]); true when its code is not known.
    pub(crate) stores_images: bool,
    /// A compute program's thread-group size on the console (`numthreads`;
    /// a host group runs one console group, whatever its own size).
    pub(crate) threads: Option<[u32; 3]>,
    /// Whether the console depth-tests the pixel program before it runs.
    pub(crate) depth_first: bool,
    /// Its code is a replacement's (`crate::shader_replace`), not the translation's.
    pub(crate) replaced: bool,
}

impl Shader {
    /// Whether this shader draws the title's shadows (`crate::cullfirst::shadow_container`).
    pub(crate) fn is_shadow(&self) -> bool {
        if self.full_hash != [0; 32]
            && ANY_SHADOW_SHADER.load(std::sync::atomic::Ordering::Acquire)
            && SHADOW_SHADERS
                .read()
                .as_ref()
                .is_some_and(|set| set.contains(&self.full_hash))
        {
            return true;
        }
        self.full_hash == [0; 32]
            && !self.container.is_empty()
            && crate::cullfirst::shadow_container(&self.container)
    }

    /// A copy of a program that is not translated yet, whose translation goes
    /// when the copy does, for a pipeline made only for its blob
    /// (`make::Passing`). `None`: translated already, or its code is a
    /// replacement's, which the program itself keeps.
    pub(crate) fn unkept(&self) -> Option<Arc<Shader>> {
        if self.translated.get().is_some() || crate::shader_replace::has(&self.hash, self.stage) {
            return None;
        }
        Some(Arc::new(Shader {
            stage: self.stage,
            hash: self.hash.clone(),
            full_hash: self.full_hash,
            cull: self.cull,
            container: self.container.clone(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
            lists: OnceLock::new(),
            overwrite: OnceLock::new(),
        }))
    }

    /// Lazily computed static full-overwrite profile for compute shaders
    /// (`REVIVE_TWIN_OVERWRITE_SKIP`).
    /// Cache provenance with the proof. A VICPACK1 entry is compiled from
    /// the translator's HLSL. Loose files win over pack entries and can
    /// have different control flow even with identical binding sidecars.
    pub(crate) fn overwrite_profile(
        &self,
    ) -> &(crate::twin_overwrite::ComputeOverwriteProfile, bool) {
        self.overwrite.get_or_init(|| {
            let packed = self.translated().is_some_and(|t| t.replaced)
                && crate::shader_replace::is_packed(&self.hash, self.stage);
            (
                crate::twin_overwrite::analyze_container(self.stage, &self.container),
                packed,
            )
        })
    }

    /// A copy ([`Shader::unkept`]) is let go: its translation is no longer
    /// among those [`KEPT`].
    pub(crate) fn let_go(&self) {
        if let Some(Some(t)) = self.translated.get() {
            KEPT[2].fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[3].fetch_sub(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Does not translate if its `copy` ([`Shader::unkept`]) did not.
    pub(crate) fn fails_as(&self, copy: &Shader) {
        if matches!(copy.translated.get(), Some(None)) {
            let _ = self.translated.set(None);
        }
    }

    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        timed(
            &self.translated,
            || {
                let zone = vx_tracy::zone!("shader translation", "{} {}", self.stage, self.hash);
                // A program with a replacement: its views read as the replacement's code reads
                // them, through the lists (`shader_replace::has`).
                let lists = crate::shader_replace::has(&self.hash, self.stage);
                let mut done = translate(&self.container, &self.full_hash, false, lists, false);
                drop(zone);
                // A program that does not translate, with a replacement whose interface is made
                // from the console layout (`shader_replace::without_translation`).
                let mut without = false;
                if let Err(e) = &done
                    && let Some(t) = untranslated(&self.container, &self.hash, self.stage)
                {
                    tracing::debug!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: does not translate, its replacement is used without a translation"
                    );
                    done = Ok(t);
                    without = true;
                }
                // `REVIVE_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("REVIVE_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                // Our own code for the program in place of the translation's, its bindings the
                // translation's (`shader_replace`); after the save, which keeps the translator's
                // output.
                match &mut done {
                    Ok(t) => {
                        let applied = crate::shader_replace::apply(&self.hash, self.stage, &mut t.host);
                        t.replaced = applied.is_some();
                        if without && applied.is_none() {
                            done = Err("it does not translate, and its replacement was refused".to_owned());
                        }
                    }
                    Err(_) => crate::shader_replace::untranslated(&self.hash, self.stage),
                }
                if let Ok(t) = &done {
                    crate::halves::translated(&self.hash, self.stage, &t.host);
                    #[cfg(feature = "diagnostics")]
                    if let [made, left] = t.host.lds_meetings
                        && made + left > 0
                    {
                        use std::sync::atomic::Ordering::Relaxed;
                        LDS_MEETINGS[0].fetch_add(1, Relaxed);
                        LDS_MEETINGS[1].fetch_add(u64::from(made), Relaxed);
                        LDS_MEETINGS[2].fetch_add(u64::from(left), Relaxed);
                        tracing::debug!(
                            hash = %self.hash,
                            made,
                            left,
                            "console waves in two host waves: LDS meetings made, and left out where no LDS write lies \
                             since they met"
                        );
                    }
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) => tracing::trace!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader: translated"
                    ),
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: does not translate, its pipelines' draws are dropped"
                    ),
                }
                if let Some(e) = vx_shader::emit::live_quads_fell_back() {
                    tracing::debug!(
                        hash = %self.hash,
                        error = %e,
                        "killed lanes: leave at the kill in this program, which does not translate with them going on \
                         with their quad"
                    );
                }
                #[cfg(feature = "diagnostics")]
                if done.is_ok() && self.stage == "pixel" {
                    let kills = vx_shader::emit::live_quad_kills(&self.container);
                    if kills > 0 {
                        use std::sync::atomic::Ordering::Relaxed;
                        LIVE_QUADS[0].fetch_add(1, Relaxed);
                        LIVE_QUADS[1].fetch_add(kills as u64, Relaxed);
                        tracing::trace!(hash = %self.hash, kills, "killed lanes go on with their quad");
                    }
                }
                #[cfg(feature = "diagnostics")]
                if done.is_ok() {
                    use std::sync::atomic::Ordering::Relaxed;
                    for (k, n) in vx_shader::emit::lane_reads(&self.container).into_iter().enumerate() {
                        if n > 0 {
                            LANE_READS[2 * k].fetch_add(1, Relaxed);
                            LANE_READS[2 * k + 1].fetch_add(n as u64, Relaxed);
                        }
                    }
                }
                done.ok()
            },
        )
    }

    /// A pixel program's quad mask variant, made on first use: its translation
    /// from `&self.container` that begins by killing the pixels the draw's quad
    /// sample mask leaves out and is depth-tested after it runs
    /// (`vx_shader::emit::translate_quad_masked`), including for replaced pixel
    /// programs (`shader-replace` and `shader-pack.bin`), whose unmasked draws
    /// continue using their replacement ([`Shader::translated`]). None for other
    /// stages and for a program whose quad mask variant does not translate (said
    /// once: its draws with a quad sample mask are drawn whole).
    pub(crate) fn quad_translated(&self) -> Option<&Translated> {
        timed(
            &self.quad,
            || {
                if self.stage != "pixel" {
                    return None;
                }
                let zone = vx_tracy::zone!("shader translation (quad mask variant)", "{}", self.hash);
                let done = translate(&self.container, &self.full_hash, true, false, false);
                drop(zone);
                match done {
                    Ok(t) => {
                        let first = t.depth_first;
                        let stores = t.stores || t.stores_images;
                        tracing::trace!(
                            hash = %self.hash,
                            depth_tested_first_on_the_console = first,
                            stores,
                            "quad mask variant: translated"
                        );
                        #[cfg(feature = "diagnostics")]
                        crate::draw::quad_variant_translated(first, stores);
                        Some(t)
                    }
                    Err(e) => {
                        tracing::warn!(
                            hash = %self.hash,
                            error = %e,
                            "quad mask variant: does not translate, draws with a quad sample mask are drawn whole"
                        );
                        None
                    }
                }
            },
        )
    }

    /// The translation that reads every table constant view through the lists
    /// (`vx_shader::emit::translate_with_lists`), made on first use: for a
    /// pipeline whose stages' root SRVs of those views pass the root signature's
    /// 64 dwords (`host::bindings`).
    pub(crate) fn lists_translated(&self) -> Option<&Translated> {
        timed(&self.lists, || {
            translate(&self.container, &self.full_hash, false, true, false)
                .inspect_err(|e| tracing::warn!(hash = %self.hash, error = %e, "shader: no translation through the lists"))
                .ok()
        })
    }

    /// The translation with no binding promoted out of its tables
    /// (`vx_shader::emit::with_promote_cbvs_disabled`) and no replacement:
    /// the stage's smallest set of root parameters. Stored in a side table so
    /// `struct Shader` layout stays unchanged.
    pub(crate) fn unpromoted_translated(&self, quad: bool) -> Option<&Translated> {
        if self.container.is_empty() {
            return self.translated();
        }
        static UNPROMOTED: std::sync::LazyLock<
            Mutex<FxHashMap<([u8; 32], &'static str, bool), &'static OnceLock<Option<Translated>>>>,
        > = std::sync::LazyLock::new(|| Mutex::new(FxHashMap::default()));
        let slot: &'static OnceLock<Option<Translated>> = {
            let mut map = UNPROMOTED.lock();
            *map.entry((self.full_hash, self.stage, quad))
                .or_insert_with(|| Box::leak(Box::new(OnceLock::new())))
        };
        timed(slot, || {
            let zone = vx_tracy::zone!("shader translation (unpromoted fallback)", "{} {}", self.stage, self.hash);
            let done = translate(&self.container, &self.full_hash, quad, false, true);
            drop(zone);
            done.inspect_err(|e| {
                tracing::warn!(
                    stage = self.stage,
                    hash = %self.hash,
                    error = %e,
                    "shader: unpromoted fallback does not translate"
                );
            })
            .ok()
        })
    }
}

/// The time taken to have a shader's translation (or its quad mask
/// variant's), in ns since the start: by the thread that made it (with the
/// cache's read and the console program's parse; a variant's includes its
/// program's translation where that was made for it), and by threads that
/// waited for another's to be made. Read by the "host pipelines: all made" line.
pub(crate) static TRANSLATION_NS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// `cell`'s translation, made by `init` on first use, its time counted in
/// [`TRANSLATION_NS`] unless it was there already.
fn timed(cell: &OnceLock<Option<Translated>>, init: impl FnOnce() -> Option<Translated>) -> Option<&Translated> {
    if let Some(t) = cell.get() {
        return t.as_ref();
    }
    let began = std::time::Instant::now();
    let mut made_here = false;
    let t = split::time(split::Step::Translate, || {
        cell.get_or_init(|| {
            made_here = true;
            init()
        })
    });
    let ns = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
    TRANSLATION_NS[usize::from(!made_here)].fetch_add(ns, std::sync::atomic::Ordering::Relaxed);
    t.as_ref()
}

/// The pixel stage of the quad mask variant of a pipeline that has none, for
/// its first stage `first` (`vx_shader::emit::quad_mask_ps`): it reads
/// nothing of the title's and stores nothing.
pub(crate) fn quad_mask_stage(first: &Shader) -> Option<Arc<Shader>> {
    let host = match vx_shader::emit::quad_mask_ps(&first.translated()?.host.dxil) {
        Ok(host) => host,
        Err(e) => {
            tracing::warn!(first = %first.hash, error = %e, "quad mask variant: no pixel stage made");
            return None;
        }
    };
    let translated = OnceLock::new();
    let _ = translated.set(Some(Translated {
        bindings: Bindings::Normal,
        host,
        used: Vec::new(),
        stores: false,
        stores_by_address: false,
        stores_images: false,
        threads: None,
        depth_first: false,
        replaced: false,
    }));
    Some(Arc::new(Shader {
        stage: "pixel",
        // (not a program's hash: nothing is found by it)
        hash: format!("{}-quad-mask", first.hash),
        full_hash: if first.is_shadow() { first.full_hash } else { [0; 32] },
        cull: false,
        container: Arc::from([]),
        translated,
        quad: OnceLock::new(),
        lists: OnceLock::new(),
        overwrite: OnceLock::new(),
    }))
}

/// For a program that does not translate, what its replacement binds when
/// the folder has one with an interface (`shader_replace::without_translation`),
/// and the console resources its code reads, as [`translate`] gives them.
fn untranslated(container: &[u8], hash: &str, stage: &str) -> Option<Translated> {
    use vx_shader::{Container, FourCC};
    let c = Container::parse(container).ok()?;
    let programs = vx_shader::native_programs(c.part(FourCC::DXIL)?.data).ok()?;
    use vx_shader::HwStage;
    let native = programs.iter().find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs))?;
    let host = crate::shader_replace::without_translation(hash, stage, native)?;
    let meta = build_native_meta(programs);
    Some(translated_from_meta(host, meta, Bindings::Lists))
}

/// The translation of `container`, or with `quad_masked` its quad mask variant
/// (`vx_shader::emit::translate_quad_masked`), or with `lists` the one that
/// reads every table constant view through the lists
/// (`vx_shader::emit::translate_with_lists`). On packed shader cache hits,
/// skips container decompression and GFX10 ISA decoding completely.
fn translate(
    container: &[u8],
    full_hash: &[u8; 32],
    quad_masked: bool,
    lists: bool,
    unpromoted: bool,
) -> Result<Translated, String> {
    use vx_shader::{Container, FourCC};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let variant = match (quad_masked, lists, unpromoted) {
        (true, _, true) => crate::shader_cache::VARIANT_QUAD_UNPROMOTED,
        (true, _, false) => crate::shader_cache::VARIANT_QUAD_MASKED,
        (false, true, _) => crate::shader_cache::VARIANT_LISTS,
        (false, false, true) => crate::shader_cache::VARIANT_NORMAL_UNPROMOTED,
        (false, false, false) => crate::shader_cache::VARIANT_NORMAL,
    };
    let (host, meta) = crate::shader_cache::host_shader_with_meta(
        container,
        full_hash,
        variant,
        || {
            let c = Container::parse(container).map_err(|e| e.to_string())?;
            let programs = match c.part(FourCC::DXIL) {
                Some(part) => vx_shader::native_programs(part.data).map_err(|e| e.to_string())?,
                None => Vec::new(),
            };
            let host = if quad_masked && unpromoted {
                vx_shader::emit::with_promote_cbvs_disabled(|| vx_shader::emit::translate_quad_masked(container))
                    .map_err(|e| e.to_string())?
            } else if quad_masked {
                vx_shader::emit::translate_quad_masked(container).map_err(|e| e.to_string())?
            } else if lists {
                vx_shader::emit::translate_with_lists(container).map_err(|e| e.to_string())?
            } else if unpromoted {
                vx_shader::emit::with_promote_cbvs_disabled(|| vx_shader::emit::translate(container))
                    .map_err(|e| e.to_string())?
            } else {
                vx_shader::emit::translate(container).map_err(|e| e.to_string())?
            };
            let meta = build_native_meta(programs);
            Ok((host, meta))
        },
    )?;
    Ok(translated_from_meta(host, meta, Bindings::for_stage(quad_masked, lists, unpromoted)))
}

fn translated_from_meta(
    host: vx_shader::emit::HostShader,
    meta: crate::shader_cache::NativeMeta,
    bindings: Bindings,
) -> Translated {
    Translated {
        bindings,
        host,
        used: meta.used,
        stores: meta.stores,
        stores_by_address: meta.stores_by_address,
        stores_images: meta.stores_images,
        threads: meta.threads,
        depth_first: meta.depth_first,
        replaced: false,
    }
}

/// Single-pass decode of a console program's ISA to classify buffer stores,
/// raw-address stores, and image stores together (1 decode instead of 3).
fn scan_stores(program: &vx_shader::NativeProgram) -> (bool, bool, bool) {
    use vx_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return (true, true, true);
    };
    let (mut buf_store, mut addr_store, mut img_store) = (false, false, false);
    for i in &code {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf | Encoding::Mtbuf => {
                if !buf_store
                    && name.is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
                {
                    buf_store = true;
                }
            }
            Encoding::Smem | Encoding::Flat | Encoding::Global => {
                if (!buf_store || !addr_store)
                    && name.is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
                {
                    buf_store = true;
                    addr_store = true;
                }
            }
            Encoding::Mimg => {
                if !img_store && name.is_none_or(|n| n.contains("store") || n.contains("atomic")) {
                    img_store = true;
                }
            }
            Encoding::Sop1 => {
                if (!buf_store || !addr_store)
                    && name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64"))
                {
                    buf_store = true;
                    addr_store = true;
                }
            }
            _ => {}
        }
        if buf_store && addr_store && img_store {
            break;
        }
    }
    (buf_store, addr_store, img_store)
}

fn build_native_meta(programs: Vec<vx_shader::NativeProgram>) -> crate::shader_cache::NativeMeta {
    use vx_shader::{HwStage, native::StageIo};
    let (stores, stores_by_address, stores_images) = if programs.is_empty() {
        (true, true, true)
    } else {
        let mut s = (false, false, false);
        for p in &programs {
            let (b, a, im) = scan_stores(p);
            s.0 |= b;
            s.1 |= a;
            s.2 |= im;
            if s.0 && s.1 && s.2 {
                break;
            }
        }
        s
    };
    let depth_first = programs.iter().any(|p| {
        matches!((p.stage, &p.io), (HwStage::Ps, StageIo::Ps { db_shader_control, .. })
            if db_shader_control & 1 << 12 != 0 && db_shader_control & (0b111 | 1 << 8) == 0)
    });
    let threads = programs.iter().find_map(|p| match p.io {
        StageIo::Cs(cs) => Some(cs.threads),
        _ => None,
    });
    let mut meta = program_meta(programs);
    meta.stores = stores;
    meta.stores_by_address = stores_by_address;
    meta.stores_images = stores_images;
    meta.threads = threads;
    meta.depth_first = depth_first;
    meta
}

/// Preserve CODE-rule validation for both ordinary and linked stages.
/// Linked stages reuse the original stage's resource analysis and don't
/// need to decode the ISA a second time just to persist their DXIL.
fn program_meta(programs: Vec<vx_shader::NativeProgram>) -> crate::shader_cache::NativeMeta {
    use vx_shader::HwStage;
    let primary = programs
        .into_iter()
        .find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs));
    let Some(p) = primary else { return Default::default() };
    let len = p.code.len();
    let fnv = vx_shader::emit::code_key(&p.code);
    crate::shader_cache::NativeMeta {
        used: p.used,
        code_len: len as u32,
        code_fnv: fnv,
        code_rules_digest: vx_shader::emit::code_rules_digest(len, fnv),
        ..Default::default()
    }
}

/// The console's ray-tracing structure builder (`XboxBvhBuilder.dll`; its programs are the
/// ones with a spilled user-data table) never runs: its calls are answered by host structures
/// (`crate::bvh`), so its stages are dispatched only when those calls are not hooked. Its
/// pipelines are created by the DLL as any other; none gets a host pipeline, and a dispatch of
/// one is dropped (`draw.rs`).
/// Whether `shaders` are a pipeline of the structure builder.
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use vx_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    let Ok(c) = Container::parse(&shader.container) else {
        return false;
    };
    c.part(FourCC::DXIL)
        .and_then(|part| vx_shader::native_programs(part.data).ok())
        .is_some_and(|programs| programs.iter().any(vx_shader::spill::is_spilled))
}

/// Whether the title's pipeline `this` is one of the structure builder's.
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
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
    host: Arc<make::Pending>,
    /// Its quad mask variant's ([`quad_pipeline`]): the one queued at the
    /// start if the list had it (`make::listed`), else queued when a draw
    /// first asks for it.
    quad: OnceLock<Arc<make::Pending>>,
    /// One of the ray-tracing structure builder's ([`of_builder`]): never made nor run.
    builder: bool,
    /// A list has set it and [`ask_ahead`] handed it on once: it is made,
    /// or asked for at the draw's priority, so later sets skip the ask.
    ahead: std::sync::atomic::AtomicBool,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.bound.load(std::sync::atomic::Ordering::Relaxed)
        || p.bound.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::trace!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "pipeline: first bind");
    }
}

/// List method, at a list's setting of `this` (before its draws or
/// dispatches ask for it with [`host_pipeline`]): its host pipeline is asked
/// for now, without waiting (`make::ask_ahead`, `REVIVE_PIPELINE_ASK_AHEAD`),
/// so the pipelines one list misses are made at the same time on the workers
/// rather than one after another at each draw. Never waits, never skips or
/// changes a draw: the draw still waits for its pipeline as before.
///
/// Once per title pipeline: after the first ask it is made, or asked for at
/// the draw's priority and kept once made. The structure builder's and the
/// skipped ones (`REVIVE_SKIP_PIPELINES`) are never made, so never asked.
/// Only where the title's watchdog is fed (`make::ask_ahead`).
pub(crate) fn ask_ahead(this: This) {
    use std::sync::atomic::Ordering::Relaxed;
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.ahead.load(Relaxed) || p.ahead.swap(true, Relaxed) {
        return;
    }
    if p.builder || p.shaders.is_empty() || skipped_shader(&p.shaders).is_some() {
        return;
    }
    make::ask_ahead(&p.host);
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// The quad mask variant of a title pipeline's host pipeline: its pixel
/// program's variant in place of the program (`Shader::quad_translated`), or a
/// pixel stage that kills by the mask where it has none, and the sample mask
/// all enabled (the quad mask takes the pipeline's place). Queued on first use;
/// `None` while it is being made, or if it cannot be made.
pub(crate) fn quad_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    make::ready(p.quad.get_or_init(|| make::shared(make::Pending::quad_of(&p.host))))
}

/// Host pipelines queued and not made yet.
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// Whether a draw's translation may wait for a pipeline compile now
/// (`make::asked_unmade`): the prefix send stays back then.
pub(crate) fn asked_unmade() -> bool {
    make::asked_unmade()
}

/// Whether the title's world is built (`make::world_built`).
pub(crate) fn world_built() -> bool {
    make::world_built()
}

/// Host pipelines, for the performance panel: made (compiled by the
/// driver) and loaded from the library since the start; being made now (our
/// translation and the driver's compile), and queued and not made yet.
pub(crate) fn host_counts() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [blobs::MADE.load(Relaxed), blobs::LOADED.load(Relaxed), make::making_now(), make::waiting()]
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(feature = "diagnostics")]
static DROPS: Mutex<Option<FxHashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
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
                    "REVIVE_SKIP_PIPELINES: expects 16-digit shader hashes, this one is ignored"
                );
                None
            }
        })
        .collect()
}

fn skipped_shader(shaders: &[Arc<Shader>]) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("REVIVE_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if hashes.is_empty() || shaders.iter().any(|shader| shader.cull || shader.is_shadow()) {
        return None;
    }
    shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(&pipeline(this).shaders).is_some()
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(&p.shaders)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| {
                let why = make::missing(&p.host);
                if why.as_deref() == Some("being made") {
                    make::note_dropped(&p.host);
                }
                why
            })
    };
    if let Some(why) = why {
        note_why_of(this, why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_why(why: String) {
    note_why_of(std::ptr::null_mut(), why);
}

/// [`note_why`] for a draw or dispatch of `this`: its listing line names
/// the pipeline's programs (and whether they are the structure builder's).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_why_of(this: This, why: String) {
    crate::capture::op(0, || {
        let mut line = format!("DROPPED {why}");
        if !this.is_null() {
            let p = pipeline(this);
            for shader in &p.shaders {
                line.push_str(" | ");
                line.push_str(&shader.hash);
                if p.builder {
                    line.push_str(" (the structure builder's)");
                }
            }
        }
        line
    });
    let mut drops = DROPS.lock();
    *drops.get_or_insert_with(FxHashMap::default).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().take();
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
    graphics: Option<Arc<host::GraphicsState>>,
    mut record: created::Record,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline: created");
    let host = make::Pending::new(shaders.clone(), graphics);
    let builder = of_builder(&shaders);
    // The structure builder's are never made; every other is queued for
    // the workers now, and listed for the next start.
    let host = if builder || shaders.is_empty() {
        Arc::new(host)
    } else {
        for s in &shaders {
            record.shader(s);
        }
        created::note(host.key(), &record, &shaders);
        make::created(host)
    };
    let quad = OnceLock::new();
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        host,
        quad,
        builder,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
        ahead: std::sync::atomic::AtomicBool::new(false),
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
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(shaders, None, created::Record::new(false), iid, out)
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        None,
        created::Record::new(false),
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
/// type then its data, padded to 8 bytes before the next subobject.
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

/// Bytes of a subobject the reader uses, excluding its trailing alignment.
/// Blend and sample-description subobjects are padded to 8 bytes for the next
/// subobject, but the final subobject need not include that padding.
fn subobject_data_size(kind: u32, padded_size: usize) -> usize {
    let data_size = match kind {
        8 => std::mem::size_of::<windows::Win32::Graphics::Direct3D12::D3D12_BLEND_DESC>(),
        17 => std::mem::size_of::<windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC>(),
        _ => return padded_size,
    };
    4 + data_size
}

/// The exclusive end of a subobject. A missing alignment tail is allowed
/// only when the subobject's data ends exactly at the end of the stream.
fn subobject_end(at: usize, padded_size: usize, data_size: usize, total: usize) -> Option<usize> {
    let data_end = at.checked_add(data_size)?;
    let padded_end = at.checked_add(padded_size)?;
    if padded_end <= total {
        Some(padded_end)
    } else {
        (data_end == total).then_some(data_end)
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
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    let mut graphics = host::GraphicsState::default();
    let mut record = created::Record::new(true);
    let mut at = 0;
    while desc
        .size
        .checked_sub(at)
        .is_some_and(|remaining| remaining >= 8)
    {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject: of unknown size, the rest of the description is ignored"
            );
            break;
        };
        let data_size = subobject_data_size(kind, size);
        let Some(end) = subobject_end(at, size, data_size, desc.size) else {
            tracing::warn!(
                kind,
                at,
                size,
                data_size,
                total = desc.size,
                "pipeline subobject: truncated, the description is rejected"
            );
            return E_INVALIDARG;
        };
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8.
            let code = unsafe { &*desc.stream.add(at + 8).cast::<Bytecode>() };
            shaders.extend(copy(stage, code));
        }
        // SAFETY: the subobject's data bytes, `data_size`, were checked above.
        unsafe {
            if graphics.read(kind, desc.stream.add(at)) {
                record.subobject(kind, desc.stream.add(at), data_size);
            }
        }
        at = end;
    }
    hand_out(shaders, Some(Arc::new(graphics)), record, iid, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

mod blobs;
mod compile_room;
pub(crate) use blobs::{WindowsIdentity, set_windows_identity};
mod created;
pub(crate) mod host;
mod make;
pub(crate) use make::{lower_background_thread_priority, set_glass_safe};
mod manifest;
pub(crate) use manifest::{PIPELINE_SOURCES, SHADER_DATA_SOURCES};
pub(crate) mod samplers;
mod split;
mod waited;

/// The title presented a frame: the lane made in play stands back after a
/// slow one (`make::note_present`, `REVIVE_WARM_BACKOFF_MS`).
pub(crate) fn note_present() {
    make::note_present();
}

/// Has the blobs' writer append to the lists of the title's creations
/// (`blobs::save_soon`); called by the host's sweep.
pub(crate) fn save_lists_soon() {
    blobs::save_soon();
}

/// The pipelines' part of the report when the host device is removed
/// (`blobs::removal_note`).
pub(crate) fn removal_note() -> String {
    let mut note = blobs::removal_note();
    // batch B3
    for more in REMOVAL_NOTES.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        note.push_str("; ");
        note.push_str(&more());
    }
    note
}

// batch B3
/// What the runtime adds to the report of the host device's removal, in the
/// order added (`apps/victory` `constheap`: where the title's constant heap
/// stood, since a heap run dry ends in a device loss too).
static REMOVAL_NOTES: std::sync::Mutex<Vec<fn() -> String>> = std::sync::Mutex::new(Vec::new());

/// Adds `note` to what the report of the host device's removal says.
pub fn notes_at_removal(note: fn() -> String) {
    REMOVAL_NOTES.lock().unwrap_or_else(|e| e.into_inner()).push(note);
}

/// `dump` prints every thread's stack (`vx_loader::dump_stacks`); the
/// stall observer calls it once a run, at its second report of a stall
/// (`crate::stall`).
pub fn stacks_at_stall(dump: fn()) {
    crate::stall::stacks_with(dump);
}

/// `sample` says where each title thread is (`vx_loader::sample_title_threads`),
/// a line per thread; the stall observer calls it once per stall, after
/// 5 s without a frame (`crate::stall`).
pub fn title_samples_at_stall(sample: fn() -> Vec<String>) {
    crate::stall::title_samples_with(sample);
}

pub use make::configure_graphics_pipeline_residency;
pub use make::prepare_known;

/// Process totals for the single-use preparation command, once workers drain.
/// Host pipeline operations (loaded, made without a blob, passed over on disk),
/// then linked stages (packed hits, translation attempts, in-memory reuse).
/// These count operations, which need not add up to the number of jobs.
pub fn preparation_counts() -> [u64; 6] {
    use std::sync::atomic::Ordering::Relaxed;
    let (hits, misses, shared) = host::link_counts();
    [
        blobs::LOADED.load(Relaxed),
        blobs::MADE.load(Relaxed),
        blobs::PASSED_OVER.load(Relaxed),
        hits,
        misses,
        shared,
    ]
}

/// Keeps compiled host pipelines, and the list of the pipelines the title
/// creates, in `dir` (a folder of the cache) across runs.
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    blobs::use_pipeline_cache(dir);
}

/// The title's watchdog heartbeat is at `at` (`vx_loader::watchdog_heartbeat`):
/// while the title's threads wait for pipelines it is fed ([`make`]).
pub fn feed_watchdog_at(at: usize) {
    make::feed_watchdog_at(at);
}

/// Whether the title is kept at its menu while its pipelines are made
/// (`make::holding_input`).
pub fn holding_input() -> bool {
    make::holding_input()
}

/// Holds the calling title thread until every queued pipeline is made
/// (`make::wait_until_all_made`).
pub fn wait_until_all_made() {
    make::wait_until_all_made();
}

/// The detour that calls [`wait_until_all_made`] is placed
/// (`make::render_phases_hooked`).
pub fn render_phases_hooked() {
    make::render_phases_hooked();
}

/// Before the host device is made (`blobs::prepare_host`).
pub(crate) fn prepare_host() {
    blobs::prepare_host();
}

/// At the end of a run: the pipelines' blobs still queued are written
/// (`blobs::end`), and the title's creations the lists on disk lack
/// (`created::save`).
pub fn save_pipeline_cache() {
    make::end_play_lane();
    blobs::end();
    blobs::save_created();
    // What first draws waited for in this run (`REVIVE_WARM_BY_WAITS`).
    waited::save();
    // How much of the waits in play was reading blobs from disk.
    make::say_wait_reads();
}

/// The diagnostics report's line of the pipeline blobs (`blobs::report`).
#[cfg(feature = "diagnostics")]
pub(crate) fn blobs_report() {
    blobs::report();
}

/// Pixel programs translated (or taken from the cache) whose killed lanes go on with their
/// quad, and their kills (`vx_shader::emit::live_quad_kills`).
#[cfg(feature = "diagnostics")]
static LIVE_QUADS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Compute programs translated (or taken from the cache), not replaced, whose console waves run
/// as two host waves that meet around their LDS accesses, with their meetings made and left out
/// (`vx_shader::emit::HostShader::lds_meetings`).
#[cfg(feature = "diagnostics")]
static LDS_MEETINGS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The diagnostics report's line of [`LDS_MEETINGS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn lds_meetings_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "compute programs whose console waves are two host waves meeting around their LDS accesses: {} \
         translated since the start, {} meetings made in them and {} left out where no LDS write lies since \
         they met (each named in a line \"console waves in two host waves\")",
        LDS_MEETINGS[0].load(Relaxed),
        LDS_MEETINGS[1].load(Relaxed),
        LDS_MEETINGS[2].load(Relaxed)
    );
}

/// Programs translated (or taken from the cache) that read other lanes as the console's lanes, and
/// those instructions, by kind (`vx_shader::emit::lane_reads`): pixel reads within a quad,
/// compute samples with implicit derivatives, `ds_bpermute_b32` in a compute wave of 64.
#[cfg(feature = "diagnostics")]
static LANE_READS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// The diagnostics report's line of [`LANE_READS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn lane_reads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    let n = |k: usize| LANE_READS[k].load(Relaxed);
    tracing::debug!(
        "cross-lane reads as the console's, translated since the start: pixel programs reading within their \
         quads through quad operations (helper lanes included) {} ({} reads); compute programs sampling by \
         gradients from their quads {} ({} samples); compute programs permuting within each half of a wave of \
         64 {} ({} permutes)",
        n(0),
        n(1),
        n(2),
        n(3),
        n(4),
        n(5)
    );
}

/// The diagnostics report's line of [`LIVE_QUADS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn live_quads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "pixel programs whose killed lanes go on with their quad (structure::live_quad_sources): {} \
         translated since the start, {} kills in them (each named in a line \"killed lanes go on \
         with their quad\")",
        LIVE_QUADS[0].load(Relaxed),
        LIVE_QUADS[1].load(Relaxed)
    );
}

#[cfg(test)]
mod stream_tests {
    use super::{subobject_data_size, subobject_end};

    #[test]
    fn stream_subobject_bounds_allow_only_missing_final_padding() {
        // Blend (336 padded, 332 read) and sample description (16 padded,
        // 12 read) may omit their final 4-byte alignment tail.
        assert_eq!(subobject_data_size(8, 336), 332);
        assert_eq!(subobject_data_size(17, 16), 12);
        assert_eq!(subobject_end(0, 336, 332, 336), Some(336));
        assert_eq!(subobject_end(0, 336, 332, 332), Some(332));
        assert_eq!(subobject_end(0, 16, 12, 12), Some(12));

        // Rasterizer's 48 bytes are its 4-byte type plus 44-byte data, not
        // trailing padding; other subobjects have no optional tail either.
        assert_eq!(subobject_data_size(10, 48), 48);
        assert_eq!(subobject_data_size(9, 8), 8);
        assert_eq!(subobject_end(0, 48, 48, 48), Some(48));
        assert_eq!(subobject_end(0, 8, 8, 8), Some(8));
        assert_eq!(subobject_end(8, 8, 8, 16), Some(16));

        // Partial padding is not enough to start another subobject.
        assert_eq!(subobject_end(0, 336, 332, 333), None);
        assert_eq!(subobject_end(0, 336, 332, 335), None);
        assert_eq!(subobject_end(0, 336, 332, 331), None);
        assert_eq!(subobject_end(0, 16, 12, 13), None);
        assert_eq!(subobject_end(0, 16, 12, 15), None);

        // Checked arithmetic still rejects wrapped offsets and ends.
        assert_eq!(subobject_end(usize::MAX, 8, 4, usize::MAX), None);
        assert_eq!(subobject_end(usize::MAX - 3, 8, 4, usize::MAX), None);
    }
}

/// Host pipelines queued and not made yet (the per-frame recorder, `crate::framerec`).
pub(crate) fn make_waiting() -> u64 {
    make::waiting()
}

/// Microseconds title threads have stood blocked on pipelines since the start,
/// and pipelines made in play (from a blob or compiled), for `crate::framerec`.
pub(crate) fn rec_counters() -> [u64; 2] {
    let (from_blob, compiled) = blobs::in_play_counts();
    [make::blocked_us_total(), from_blob.n + compiled.n]
}

#[cfg(test)]
mod ask_ahead_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    fn unmade(builder: bool) -> Box<Pipeline> {
        Box::new(Pipeline {
            object: Object::new(&FUNCTIONS),
            packet: [0; 8],
            shaders: Vec::new(),
            bound: AtomicBool::new(false),
            host: Arc::new(make::Pending::new(Vec::new(), None)),
            quad: OnceLock::new(),
            builder,
            ahead: AtomicBool::new(false),
        })
    }

    /// A list's unsetting of its pipeline asks for nothing.
    #[test]
    fn null_is_a_no_op() {
        ask_ahead(std::ptr::null());
    }

    /// The structure builder's, and one with no shaders, are never made:
    /// asked once, they are passed over, and never handed to the workers.
    #[test]
    fn never_made_ones_are_passed_over_once() {
        for builder in [true, false] {
            let p = unmade(builder);
            let this: This = std::ptr::from_ref(&*p).cast();
            ask_ahead(this);
            assert!(p.ahead.load(Relaxed));
            ask_ahead(this);
            assert!(p.ahead.load(Relaxed));
            assert_eq!(Arc::strong_count(&p.host), 1);
        }
    }

    #[test]
    fn shadow_shaders_are_tracked_without_altering_shader_layout() {
        let shadow_vs = shader("vertex", b"g:VS_LocalShadow_deadbeef_Wrapped");
        let group_only = shader("pixel", b"ShadowReceiver:PS_DeferredTextured_0123abcd_Wrapped");
        assert!(shadow_vs.is_shadow());
        assert!(!group_only.is_shadow());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adler32(data: &[u8]) -> u32 {
        const MOD: u32 = 65_521;
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in data {
            a = (a + u32::from(byte)) % MOD;
            b = (b + a) % MOD;
        }
        (b << 16) | a
    }

    /// Wraps `data` (< 65535 bytes) in a valid stored zlib stream (RFC 1950 / 1951).
    fn stored_zlib(data: &[u8]) -> Vec<u8> {
        let len = u16::try_from(data.len()).expect("fits in one stored deflate block");
        let nlen = !len;
        let mut out = Vec::with_capacity(2 + 5 + data.len() + 4);
        out.extend_from_slice(&[0x78, 0x01, 0x01]);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&nlen.to_le_bytes());
        out.extend_from_slice(data);
        out.extend_from_slice(&adler32(data).to_be_bytes());
        out
    }

    /// Minimal console DXBC container carrying a Wave32 pixel program (`s_endpgm`,
    /// `db_shader_control = 1 << 12` early-Z) for `translate_quad_masked` tests.
    fn minimal_pixel_container() -> Vec<u8> {
        const RECORD_OFFSET: usize = 0x70;
        const RECORD_SIZE: usize = 0x54;
        const PS_STAGE_BYTES: usize = 0x14c + 8 * (4 + 10 * 10 * 4);
        const CODE_OFFSET: usize = RECORD_OFFSET + RECORD_SIZE + PS_STAGE_BYTES;
        let code = [0x00u8, 0x00, 0x81, 0xBF]; // s_endpgm
        let mut payload = vec![0u8; CODE_OFFSET + code.len()];
        payload[0..8].copy_from_slice(&6u64.to_le_bytes());
        for slot in [0x08usize, 0x10, 0x18, 0x20, 0x28, 0x48, 0x60] {
            payload[slot..slot + 8].copy_from_slice(&0xDEAD_BEEF_DEAD_BEEFu64.to_le_bytes());
        }
        payload[0x30..0x38].copy_from_slice(&(RECORD_OFFSET as u64).to_le_bytes());
        // Native record header at RECORD_OFFSET.
        payload[RECORD_OFFSET..RECORD_OFFSET + 8].copy_from_slice(&(CODE_OFFSET as u64).to_le_bytes());
        payload[RECORD_OFFSET + 8..RECORD_OFFSET + 16].copy_from_slice(&(code.len() as u64).to_le_bytes());
        payload[RECORD_OFFSET + 0x14..RECORD_OFFSET + 0x18].copy_from_slice(&(1u32 << 5).to_le_bytes());
        payload[RECORD_OFFSET + 0x50..RECORD_OFFSET + 0x54].copy_from_slice(&4u32.to_le_bytes());
        // PS stage IO at E = RECORD_OFFSET + 0x54.
        let e = RECORD_OFFSET + RECORD_SIZE;
        payload[e + 0x138..e + 0x13c].copy_from_slice(&(1u32 << 12).to_le_bytes());
        for mrt in 0..8usize {
            let at = e + 0x14c + mrt * (4 + 10 * 10 * 4);
            payload[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        }
        payload[CODE_OFFSET..].copy_from_slice(&code);

        let mut fssm = Vec::with_capacity(16 + payload.len());
        fssm.extend_from_slice(b"FSSM");
        fssm.extend_from_slice(&0x101u32.to_le_bytes());
        fssm.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        fssm.extend_from_slice(&payload);

        let z = stored_zlib(&fssm);
        let mut xbch = Vec::with_capacity(24 + z.len());
        xbch.extend_from_slice(b"XBCH");
        xbch.extend_from_slice(&3u32.to_le_bytes());
        xbch.extend_from_slice(&(z.len() as u64).to_le_bytes());
        xbch.extend_from_slice(&(fssm.len() as u64).to_le_bytes());
        xbch.extend_from_slice(&z);

        let xbch_offset = 0x18 + 12 + 12;
        let mut dxil_part = vec![0u8; 0x18];
        dxil_part.extend_from_slice(b"XDAT");
        dxil_part.extend_from_slice(&1u32.to_le_bytes());
        dxil_part.extend_from_slice(&0x24u32.to_le_bytes());
        dxil_part.extend_from_slice(&0x0du32.to_le_bytes());
        dxil_part.extend_from_slice(&(xbch_offset as u32).to_le_bytes());
        dxil_part.extend_from_slice(&(xbch.len() as u32).to_le_bytes());
        dxil_part.extend_from_slice(&xbch);

        let part_offset = 0x20 + 4;
        let total = part_offset + 8 + dxil_part.len();
        let mut dxbc = Vec::with_capacity(total);
        dxbc.extend_from_slice(b"DXBC");
        dxbc.extend_from_slice(&[0u8; 16]);
        dxbc.extend_from_slice(&1u16.to_le_bytes());
        dxbc.extend_from_slice(&0u16.to_le_bytes());
        dxbc.extend_from_slice(&(total as u32).to_le_bytes());
        dxbc.extend_from_slice(&1u32.to_le_bytes());
        dxbc.extend_from_slice(&(part_offset as u32).to_le_bytes());
        dxbc.extend_from_slice(b"DXIL");
        dxbc.extend_from_slice(&(dxil_part.len() as u32).to_le_bytes());
        dxbc.extend_from_slice(&dxil_part);
        dxbc
    }

    fn replaced_host_stub() -> vx_shader::emit::HostShader {
        vx_shader::emit::HostShader {
            stage: vx_shader::HwStage::Ps,
            dxil: b"REPLACED_SM66_STUB".to_vec(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            direct_constants: Vec::new(),
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
            promoted_table_srvs: Vec::new(),
            promoted_bundle: 0,
            promoted_samplers: Vec::new(),
            promoted_table_uavs: Vec::new(),
            raw_uav_shift_base: 0,
            packed_shifts: false,
        }
    }

    #[test]
    fn quad_translated_translates_from_container_even_when_replaced() {
        let container = minimal_pixel_container();
        let digest = blake3::hash(&container);
        let hash = digest.to_hex()[..16].to_owned();

        let translated = OnceLock::new();
        let _ = translated.set(Some(Translated {
            bindings: Bindings::Lists,
            host: replaced_host_stub(),
            used: Vec::new(),
            stores: false,
            stores_by_address: false,
            stores_images: false,
            threads: None,
            depth_first: true,
            replaced: true,
        }));
        let shader = Shader {
            stage: "pixel",
            hash,
            full_hash: *digest.as_bytes(),
            cull: false,
            container: Arc::from(container),
            translated,
            quad: OnceLock::new(),
            lists: OnceLock::new(),
            overwrite: OnceLock::new(),
        };

        // Unmasked draws keep the promoted replacement PSO.
        let base = shader.translated().expect("base replacement");
        assert!(base.replaced);
        assert_eq!(base.host.dxil, b"REPLACED_SM66_STUB");

        // Quad-sample-masked draws translate their exact quad-masked variant from `&self.container`.
        let quad = shader
            .quad_translated()
            .expect("replaced pixel program must translate quad mask variant from container");
        assert!(!quad.replaced);
        assert_eq!(quad.bindings, Bindings::Normal);
        assert!(quad.depth_first);
        assert!(quad.host.dxil.starts_with(b"DXBC"));
        assert!(
            quad.host
                .user_data
                .iter()
                .any(|u| matches!(u.root, vx_shader::RootType::Other(_))),
            "quad mask variant must bind the quad sample mask root constant"
        );
    }

    #[test]
    fn quad_translated_returns_none_for_non_pixel_stages() {
        let container = minimal_pixel_container();
        let digest = blake3::hash(&container);
        for stage in ["vertex", "compute", "mesh"] {
            let s = Shader {
                stage,
                hash: digest.to_hex()[..16].to_owned(),
                full_hash: *digest.as_bytes(),
                cull: false,
                container: Arc::from(container.clone()),
                translated: OnceLock::new(),
                quad: OnceLock::new(),
                lists: OnceLock::new(),
                overwrite: OnceLock::new(),
            };
            assert!(s.quad_translated().is_none(), "stage {stage} must have no quad variant");
        }
    }
}
