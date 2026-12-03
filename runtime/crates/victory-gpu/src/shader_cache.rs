//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator's
//! version ([`victory_shader::TRANSLATOR_VERSION`]) and by its settings.
//! A rebuild that leaves the version keeps every translation: the store
//! grows by the shaders a change made translate, not by a whole new set
//! each build (16 GB of sets of earlier builds had piled up when the key
//! was the translator's source). Entries go through `victory-pipeline`'s
//! content-addressed cache, which writes them atomically; an entry that
//! does not read back is translated again.
//!
//! Each entry also names the build of the translator that made it (the
//! BLAKE3 of its sources, `build.rs`). One of an earlier build is served
//! as it is, and counted; `victory shaders` ([`precompile`]) translates it
//! again, keeps the new one and says how many came out different (then
//! the version should have been bumped). `VICTORY_SHADER_FRESH=1` does the
//! same in a run; `VICTORY_SHADER_KEY=source` keys by the translator's
//! source as before (a separate set for each build).
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too, and [`FORMAT`] bumped.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The encoding of entries ([`encode`]), part of the key.
const FORMAT: u32 = 2;

use victory_pipeline::{Cache, Converter};
use victory_shader::emit::{HostShader, StaticSampler, UserData};
use victory_shader::resource::RootIndexedView;
use victory_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
/// Hits on entries an earlier build of the translator made (served as they
/// are, or when refreshing translated again); of those translated again,
/// how many came out different.
static STALE: AtomicU64 = AtomicU64::new(0);
static REFRESHED: AtomicU64 = AtomicU64::new(0);
static CHANGED: AtomicU64 = AtomicU64::new(0);

/// The build of the translator (the BLAKE3 of its sources, `build.rs`).
const SOURCE: &str = env!("VICTORY_TRANSLATOR");

/// How cached translations are keyed (`VICTORY_SHADER_KEY`).
fn keyed_by_source() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_SHADER_KEY").is_ok_and(|v| v == "source"))
}

/// Whether a run translates entries of an earlier build again
/// (`VICTORY_SHADER_FRESH=1`; [`precompile`] always does).
fn refresh_in_runs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHADER_FRESH").is_some_and(|v| v == "1"))
}

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(&dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
            let _ = DIR.set(dir);
        }
        Err(e) => tracing::warn!(error = %e, "no shader cache"),
    }
}

/// The store's folder (beside the cache's own entries: the indexes and the
/// list of containers the archives hold).
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// What the store's index says of one container under one set of
/// translation settings: stored under this entry key (hex), or known not to
/// translate, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Stored(String),
    Fails(String),
}

/// The index of the translations made under `build` (one file a set of
/// settings: `index-<first 8 bytes of the build, hex>.txt`). Only ever
/// appended to; a later line of a container overrides an earlier one.
/// Lines: `<container BLAKE3, hex> ok <entry key>` or `<container> fail
/// <why>`. With it, `victory verify-store` counts what is stored without
/// translating anything, and a run does not translate again, each run, a
/// container that never translates (`VICTORY_SHADER_FRESH=1` does).
struct Index {
    entries: Mutex<HashMap<[u8; 32], Entry>>,
    file: Mutex<Option<std::fs::File>>,
}

/// The index file's name for `build`.
pub fn index_name(build: &[u8; 32]) -> String {
    let hex: String = build[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("index-{hex}.txt")
}

/// One line of an index.
pub fn format_entry(container: &[u8; 32], entry: &Entry) -> String {
    let hex = blake3::Hash::from_bytes(*container).to_hex();
    match entry {
        Entry::Stored(key) => format!("{hex} ok {key}"),
        Entry::Fails(why) => format!("{hex} fail {}", why.replace(['\r', '\n'], " ")),
    }
}

/// An index's entries (the last line of a container wins).
pub fn parse_index(text: &str) -> HashMap<[u8; 32], Entry> {
    let mut entries = HashMap::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, ' ');
        let (Some(hash), Some(kind)) = (parts.next(), parts.next()) else { continue };
        let Ok(hash) = blake3::Hash::from_hex(hash) else { continue };
        let rest = parts.next().unwrap_or("").trim().to_owned();
        let entry = match kind {
            "ok" if !rest.is_empty() => Entry::Stored(rest),
            "fail" => Entry::Fails(rest),
            _ => continue,
        };
        entries.insert(*hash.as_bytes(), entry);
    }
    entries
}

fn index(build: &[u8; 32]) -> Option<std::sync::Arc<Index>> {
    static INDEXES: Mutex<Option<HashMap<[u8; 32], std::sync::Arc<Index>>>> = Mutex::new(None);
    let dir = DIR.get()?;
    let mut all = INDEXES.lock().unwrap_or_else(|e| e.into_inner());
    let index = all.get_or_insert_with(HashMap::new).entry(*build).or_insert_with(|| {
        let text = std::fs::read_to_string(dir.join(index_name(build))).unwrap_or_default();
        std::sync::Arc::new(Index { entries: Mutex::new(parse_index(&text)), file: Mutex::new(None) })
    });
    Some(index.clone())
}

/// Notes what came of `container` under `build` in the index, if it is new.
fn index_note(build: &[u8; 32], container: &[u8; 32], entry: Entry) {
    let (Some(index), Some(dir)) = (index(build), DIR.get()) else { return };
    {
        let mut entries = index.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.get(container) == Some(&entry) {
            return;
        }
        entries.insert(*container, entry.clone());
    }
    use std::io::Write;
    let mut file = index.file.lock().unwrap_or_else(|e| e.into_inner());
    if file.is_none() {
        *file = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(index_name(build))).ok();
    }
    if let Some(f) = file.as_mut() {
        let _ = writeln!(f, "{}", format_entry(container, &entry));
    }
}

/// The index of the translations under the current settings (the host is
/// opened first, as a run does), and the store's folder.
pub fn current_index() -> Option<(HashMap<[u8; 32], Entry>, PathBuf, String)> {
    let _ = crate::host::host();
    let build = build();
    let index = index(&build)?;
    let entries = index.entries.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Some((entries, DIR.get()?.clone(), index_name(&build)))
}

/// Whether the store holds the entry with key `key` (hex, as an index has it).
pub fn entry_exists(dir: &std::path::Path, key: &str) -> bool {
    key.len() > 2 && key.is_ascii() && dir.join(&key[..2]).join(&key[2..]).is_file()
}

/// The containers the archives hold, as the last whole `victory shaders`
/// found them (`found.txt` in the store's folder, BLAKE3 hex a line).
pub const FOUND_FILE: &str = "found.txt";

/// Writes the containers `victory shaders` found.
pub fn record_found(found: &[[u8; 32]]) -> std::io::Result<()> {
    let Some(dir) = DIR.get() else { return Ok(()) };
    let mut text = String::with_capacity(found.len() * 65);
    for hash in found {
        text.push_str(&blake3::Hash::from_bytes(*hash).to_hex());
        text.push('\n');
    }
    let tmp = dir.join(format!("{FOUND_FILE}.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, dir.join(FOUND_FILE))
}

/// The containers of [`FOUND_FILE`]; `None` before a whole `victory shaders`.
pub fn found() -> Option<Vec<[u8; 32]>> {
    let text = std::fs::read_to_string(DIR.get()?.join(FOUND_FILE)).ok()?;
    Some(text.lines().filter_map(|l| blake3::Hash::from_hex(l.trim()).ok()).map(|h| *h.as_bytes()).collect())
}

/// Translations the index knew do not translate, not tried again (a run).
static KNOWN_FAILING: AtomicU64 = AtomicU64::new(0);

/// Whether the store holds a translation of `container` under `build`,
/// without translating it.
fn stored(cache: &Cache, build: &[u8; 32], container: &[u8]) -> bool {
    let converter = Translate {
        translate: |_: &[u8]| Err::<HostShader, String>(String::new()),
        source: SOURCE,
        ran: AtomicBool::new(false),
    };
    let input = [&build[..], container].concat();
    cache.path_for(&victory_pipeline::CacheKey::new(&converter, &input)).is_file()
}

/// The entry key of a store path (`<2 hex>/<62 hex>`).
fn key_of(path: &std::path::Path) -> Option<String> {
    let file = path.file_name()?.to_str()?;
    let dir = path.parent()?.file_name()?.to_str()?;
    Some(format!("{dir}{file}"))
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// Since the start: entries of an earlier build of the translator met,
/// those of them translated again, and those that came out different.
pub fn stale_counts() -> (u64, u64, u64) {
    (STALE.load(Ordering::Relaxed), REFRESHED.load(Ordering::Relaxed), CHANGED.load(Ordering::Relaxed))
}

/// What identifies a translation beside its container: the translator's
/// version (or with `VICTORY_SHADER_KEY=source` its sources), the form of
/// entries, the settings it runs with, and what it was told of the host.
/// Not our executable: a rebuild of anything else used to translate every
/// shader again.
fn build() -> [u8; 32] {
    // The view heap's null slot differs by host GPU: a translation cached
    // without the clamp must not be served (`host_settings` below).
    crate::descriptor::host::probe_view_limit();
    static FIXED: OnceLock<Vec<u8>> = OnceLock::new();
    let fixed = FIXED.get_or_init(|| {
        let limit = victory_shader::emit::loop_limit();
        if limit != victory_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::warn!(
                limit,
                "VICTORY_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut bytes = if keyed_by_source() {
            SOURCE.as_bytes().to_vec()
        } else {
            format!("version {}", victory_shader::TRANSLATOR_VERSION).into_bytes()
        };
        bytes.extend_from_slice(&FORMAT.to_le_bytes());
        bytes.extend_from_slice(&limit.to_le_bytes());
        // Which group barriers wait is part of the translation too.
        bytes.push(victory_shader::emit::group_sync());
        // So are the switches that pick the form of a wave64 program:
        // without them here a run with `VICTORY_WAVE_WIDE=0` was
        // served the translations an earlier run of the same
        // executable had cached with the switch unset.
        for name in [
            "VICTORY_WAVE_WIDE",
            "VICTORY_WAVE_DEEP_SKIPS",
            "VICTORY_WAVE_OWN_BITS",
            "VICTORY_WAVE_LOCAL",
            "VICTORY_LDS_FLAGS",
            "VICTORY_F16_NEAREST",
            "VICTORY_HELPER_OWN",
            "VICTORY_FIRSTLANE_OWN",
            "VICTORY_FIRST_HALF",
            "VICTORY_STRICT_JOINS",
            "VICTORY_MESH_OUTPUT_STRICT",
            "VICTORY_BVH_FENCES",
            "VICTORY_BVH_BOUNDS",
        ] {
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(b'=');
            if let Some(value) = std::env::var_os(name) {
                bytes.extend_from_slice(value.as_encoded_bytes());
            }
            bytes.push(0);
        }
        // And which clean-up passes ran over the translated code.
        bytes.extend_from_slice(&victory_shader::emit::shader_opt().to_le_bytes());
        // Renderer port 5 (`VICTORY_PORT_CBV=1`): constant buffers read as raw
        // bytes. Only when on, so the translations cached without it keep
        // their key.
        if victory_shader::emit::constants_raw() {
            bytes.extend_from_slice(b"VICTORY_PORT_CBV=1");
        }
        // `VICTORY_LOOPS_WAVE` (loops of wave64 programs taken by each host
        // wave together): likewise only when set, so the translations
        // cached without it keep their key.
        if let Some(value) = std::env::var_os("VICTORY_LOOPS_WAVE").filter(|v| !v.is_empty() && v != "0") {
            bytes.extend_from_slice(b"VICTORY_LOOPS_WAVE=");
            bytes.extend_from_slice(value.as_encoded_bytes());
        }
        // `VICTORY_WAVE_SIZE`: likewise only when set.
        if let Some(n) = victory_shader::emit::pinned_wave() {
            bytes.extend_from_slice(format!("VICTORY_WAVE_SIZE={n}").as_bytes());
        }
        bytes
    });
    let mut hash = blake3::Hasher::new();
    hash.update(fixed);
    for value in victory_shader::emit::host_settings() {
        hash.update(&value.to_le_bytes());
    }
    *hash.finalize().as_bytes()
}

/// The build of a fallback variant's translations (`crate::fallback`): the
/// current one with the variant on top, so that they never stand in for
/// the shaders' ordinary translations.
fn build_of(variant: Option<crate::fallback::Variant>) -> [u8; 32] {
    let base = build();
    let Some(variant) = variant else { return base };
    let mut hash = blake3::Hasher::new();
    hash.update(&base);
    hash.update(&variant.key_bytes());
    *hash.finalize().as_bytes()
}

/// What tells one set of translations from another ([`build`]).
pub(crate) fn translation() -> [u8; 32] {
    build()
}

/// Puts the translation of `container` into the cache before any title asks
/// for it (`victory shaders`): whether it was there already, or why it does
/// not translate. The host is opened first, as a run does: what the card
/// can do decides the form of some programs.
pub fn precompile(container: &[u8]) -> Result<bool, String> {
    let _ = crate::host::host();
    let misses = MISSES.load(Ordering::Relaxed);
    let translate = |c: &[u8]| victory_shader::emit::translate(c).map_err(|e| e.to_string());
    match CACHE.get() {
        Some(cache) => {
            let build = build();
            indexed(&build, container, cached_at(cache, &build, SOURCE, container, translate, true))?;
        }
        None => {
            translate(container)?;
        }
    };
    // (Counts other threads' misses too: the caller only adds them up.)
    Ok(MISSES.load(Ordering::Relaxed) == misses)
}

/// Notes what came of `container` in the index; the shader or why not.
fn indexed(build: &[u8; 32], container: &[u8], came: Result<(HostShader, PathBuf), (String, bool)>) -> Result<HostShader, String> {
    let hash = *blake3::hash(container).as_bytes();
    match came {
        Ok((shader, path)) => {
            if let Some(key) = key_of(&path) {
                index_note(build, &hash, Entry::Stored(key));
            }
            Ok(shader)
        }
        Err((why, translation_failed)) => {
            if translation_failed {
                index_note(build, &hash, Entry::Fails(why.clone()));
            }
            Err(why)
        }
    }
}

/// The translation of a console shader container, from the cache when
/// there is one.
///
/// A container the index knows does not translate under these settings is
/// not translated again by the offline commands and with
/// `VICTORY_PREBUILT_ONLY=strict` (`VICTORY_SHADER_FRESH=1`: it is); a run
/// otherwise tries it once, as before the index (the shader table keeps the
/// answer for the run; a translation that works now replaces the index's
/// `fail` line: `crate::prebuilt::retry_failing_shader`). With
/// `VICTORY_PREBUILT_ONLY` (`crate::prebuilt`) a container the store does not
/// hold is a miss: counted and recorded, then translated here (this runs on
/// the pipeline workers, not the title's threads), or with `=strict` not
/// translated at all.
///
/// With `variant` (`crate::fallback`), the variant's translation, under a
/// key of its own.
pub(crate) fn host_shader(container: &[u8], variant: Option<crate::fallback::Variant>) -> Result<HostShader, String> {
    let translate = move |c: &[u8]| {
        let plain = || victory_shader::emit::translate(c).map_err(|e| e.to_string());
        match variant {
            Some(v) => v.translate(plain),
            None => plain(),
        }
    };
    let Some(cache) = CACHE.get() else {
        return translate(container);
    };
    let build = build_of(variant);
    let refresh = refresh_in_runs();
    if !refresh
        && !crate::prebuilt::retry_failing_shader(crate::prebuilt::mode(), crate::prebuilt::suspended())
        && let Some(index) = index(&build)
        && let Some(Entry::Fails(why)) = index.entries.lock().unwrap_or_else(|e| e.into_inner()).get(blake3::hash(container).as_bytes())
    {
        KNOWN_FAILING.fetch_add(1, Ordering::Relaxed);
        return Err(format!("{why} (known from the store's index)"));
    }
    if crate::prebuilt::on() && !stored(cache, &build, container) {
        let hash = blake3::hash(container).to_hex()[..16].to_owned();
        crate::prebuilt::miss(crate::prebuilt::Kind::Shader, &hash, || "not in the shader store under the current settings".into());
        if crate::prebuilt::strict() {
            return Err("not in the shader store (VICTORY_PREBUILT_ONLY=strict: not translated)".into());
        }
    }
    indexed(&build, container, cached_at(cache, &build, SOURCE, container, translate, refresh))
}

/// Containers not translated again in this run because the store's index
/// knows they do not translate.
pub fn known_failing() -> u64 {
    KNOWN_FAILING.load(Ordering::Relaxed)
}

/// The cache entry's converter: the build and the container in, the
/// encoded translation out. `ran` tells a miss from a hit.
struct Translate<'a, F> {
    translate: F,
    /// The build of the translator, written into the entry.
    source: &'a str,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<'_, F> {
    fn id(&self) -> &'static str {
        "shader.dxil"
    }
    fn version(&self) -> u32 {
        // The build fingerprint in the input does the versioning.
        1
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[32..]).map_err(anyhow::Error::msg)?;
        Ok(encode(&shader, self.source))
    }
}

/// `refresh`: an entry an earlier build of the translator made is
/// translated again (and replaced) rather than served.
#[cfg(test)]
fn cached(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
    refresh: bool,
) -> Result<HostShader, String> {
    cached_by(cache, build, SOURCE, container, translate, refresh)
}

/// [`cached`] with the build of the translator given (`source`).
#[cfg(test)]
fn cached_by(
    cache: &Cache,
    build: &[u8; 32],
    source: &str,
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
    refresh: bool,
) -> Result<HostShader, String> {
    cached_at(cache, build, source, container, translate, refresh).map(|(shader, _)| shader).map_err(|(why, _)| why)
}

/// [`cached_by`], with where the entry is; an error says whether it was the
/// translation that failed (and not the store).
fn cached_at(
    cache: &Cache,
    build: &[u8; 32],
    source: &str,
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
    refresh: bool,
) -> Result<(HostShader, PathBuf), (String, bool)> {
    let input = [&build[..], container].concat();
    let converter = Translate {
        translate,
        source,
        ran: AtomicBool::new(false),
    };
    let mut old: Option<HostShader> = None;
    for _ in 0..3 {
        let path = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| (format!("{e:#}"), converter.ran.load(Ordering::Relaxed)))?;
        if let Some((shader, made_by)) = std::fs::read(&path).ok().and_then(|b| decode(&b)) {
            let ran = converter.ran.load(Ordering::Relaxed);
            if !ran && made_by != source.as_bytes() {
                STALE.fetch_add(1, Ordering::Relaxed);
                if refresh && old.is_none() {
                    // Translated again in its place; what came out before
                    // is what the new one is compared with.
                    tracing::debug!(path = %path.display(), "shader cache entry of an earlier translator; translating again");
                    old = Some(shader);
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    tracing::info!("shader translations of an earlier build of the translator (same version) are served; `victory shaders` translates them again");
                }
            }
            if let Some(old) = old.take() {
                REFRESHED.fetch_add(1, Ordering::Relaxed);
                if old != shader {
                    CHANGED.fetch_add(1, Ordering::Relaxed);
                }
            }
            let (counter, what) = if ran {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(path = %path.display(), "shader {what}");
            return Ok((shader, path));
        }
        tracing::debug!(path = %path.display(), "unreadable shader cache entry; translating again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    // Not stored (the store cannot keep it): no entry key to index.
    (converter.translate)(container).map(|s| (s, PathBuf::new())).map_err(|why| (why, true))
}

const MAGIC: &[u8; 4] = b"VSH2";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists, after the build of the
/// translator that made the entry (`source`, length-prefixed).
fn encode(s: &HostShader, source: &str) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    word(&mut out, source.len() as u32);
    out.extend(source.as_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    out
}

/// The shader and the build of the translator that made it.
fn decode(bytes: &[u8]) -> Option<(HostShader, Vec<u8>)> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let made_by = r.list()?;
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    r.0.is_empty().then_some((
        HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        },
        made_by,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shader() -> HostShader {
        HostShader {
            stage: HwStage::Ps,
            dxil: b"DXBC and the rest".to_vec(),
            user_data: vec![UserData {
                index: 8,
                slot: 1,
                root: RootType::Table,
                dword: 0,
            }],
            samplers: vec![[0x400, 0xc0_0000, 0x18f0_0000, 0]],
            static_samplers: vec![StaticSampler::from_words([
                0x400,
                0xc0_0000,
                0x18f0_0000,
                0,
            ])],
            root_cbvs: vec![2],
            root_srvs: vec![0, 3],
            root_uavs: vec![1],
            root_indexed_views: vec![RootIndexedView {
                table_slot: 1,
                constant_slot: 2,
                constant_dword: 3,
                byte_offset: 32,
                shift: 5,
            }],
        }
    }

    #[test]
    fn translations_come_back_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [7u8; 32];
        let container = b"a console container".as_slice();
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        assert_eq!(cached(&cache, &build, container, translate, false), Ok(shader()));
        assert_eq!(cached(&cache, &build, container, translate, false), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 1, "the second came from disk");

        // Another build translates again.
        assert_eq!(cached(&cache, &[8; 32], container, translate, false), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 2);

        // A damaged entry is a miss, translated and stored again.
        for e in walk(dir.path()) {
            std::fs::write(e, b"VSH2 broken").unwrap();
        }
        assert_eq!(cached(&cache, &build, container, translate, false), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);
        assert_eq!(cached(&cache, &build, container, translate, false), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);

        // Failures are not stored.
        let fail = |_: &[u8]| Err::<HostShader, _>("unsupported".to_owned());
        assert!(cached(&cache, &build, b"other", fail, false).is_err());
    }

    fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                files.extend(walk(&e.path()));
            } else {
                files.push(e.path());
            }
        }
        files
    }

    #[test]
    fn index_lines_round_trip_and_the_last_one_wins() {
        let (a, b) = (*blake3::hash(b"a").as_bytes(), *blake3::hash(b"b").as_bytes());
        let lines = [
            format_entry(&a, &Entry::Fails("emit: something\nelse".into())),
            format_entry(&b, &Entry::Stored("ab".repeat(32))),
            "not a line".into(),
            format!("{} ok", blake3::hash(b"c").to_hex()),
            format_entry(&a, &Entry::Stored("cd".repeat(32))),
        ];
        assert!(!lines[0].contains('\n'));
        let entries = parse_index(&lines.join("\n"));
        assert_eq!(entries.len(), 2, "an ok without a key is no entry");
        assert_eq!(entries[&a], Entry::Stored("cd".repeat(32)));
        assert_eq!(entries[&b], Entry::Stored("ab".repeat(32)));
        assert_eq!(
            parse_index(&format_entry(&a, &Entry::Fails("why".into())))[&a],
            Entry::Fails("why".into())
        );
        assert_eq!(index_name(&[0xab; 32]), "index-abababababababab.txt");
    }

    /// A translation that fails is told from a store that does not work; a
    /// stored one names its entry, which the index records and finds again.
    #[test]
    fn stored_entries_are_found_without_translating() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [3u8; 32];
        let container = b"an indexed container".as_slice();
        assert!(!stored(&cache, &build, container));
        let (_, path) = cached_at(&cache, &build, SOURCE, container, |_| Ok(shader()), false).unwrap();
        assert!(stored(&cache, &build, container));
        let key = key_of(&path).unwrap();
        assert_eq!(key.len(), 64);
        assert!(entry_exists(dir.path(), &key));
        assert!(!entry_exists(dir.path(), "zz"));
        let failed = cached_at(&cache, &build, SOURCE, b"other", |_| Err("unsupported".into()), false);
        assert!(matches!(failed, Err((_, true))));
    }

    #[test]
    fn entries_round_trip_and_reject_damage() {
        let bytes = encode(&shader(), "made by");
        assert_eq!(decode(&bytes), Some((shader(), b"made by".to_vec())));
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(decode(&[bytes.as_slice(), &[0]].concat()), None);
        assert_eq!(decode(b"VSH0"), None);
        // Entries of the encoding before the translator's build was in them.
        let mut v1 = bytes.clone();
        v1[3] = b'1';
        assert_eq!(decode(&v1), None);
    }

    /// An entry an earlier build of the translator made, under the same
    /// version: served as it is; when refreshing translated again in its
    /// place, and a different result counted.
    #[test]
    fn entries_of_an_earlier_translator_are_served_or_refreshed() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [9u8; 32];
        let container = b"a container of an earlier build".as_slice();
        let runs = AtomicU64::new(0);
        let old = || {
            let mut s = shader();
            s.dxil = b"the old translation".to_vec();
            s
        };
        let first = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(old())
        };
        assert_eq!(cached_by(&cache, &build, "build a", container, first, false), Ok(old()));
        let now = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        let (stale, refreshed, changed) = stale_counts();
        // The next build, same version: the old translation, not translated.
        assert_eq!(cached_by(&cache, &build, "build b", container, now, false), Ok(old()));
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        // Refreshing: translated again and kept.
        assert_eq!(cached_by(&cache, &build, "build b", container, now, true), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 2);
        // Now the entry is this build's: served when refreshing too.
        assert_eq!(cached_by(&cache, &build, "build b", container, now, true), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 2);
        // (Other tests count too; these at least.)
        let (s, r, c) = stale_counts();
        assert!(s >= stale + 2 && r > refreshed && c > changed, "{s} {r} {c}");
    }
}
