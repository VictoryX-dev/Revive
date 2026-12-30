//! Our own compiled shaders in place of the translator's output, chosen by
//! the title program's hash (the binding contract: `shaders/replace/README.md`).
//!
//! The folder ([`folder`]) is `REVIVE_SHADER_REPLACE=<folder>` when that is
//! set, else the first that exists of `shader-replace` in the executable's
//! folder (a distribution's layout), then the build tree's
//! `target\shader-replace`, where the build compiles the replacements
//! ([`candidates`] lists them).
//! `revive-runtime run` and `translate` stop at their start, with the folders
//! they looked for, when none is found or it cannot be read ([`open`]):
//! the programs the layer runs are those with their replacements.
//!
//! The folder holds `<hash>.<stage>.dxil`: the 16 hex digits the layer
//! prints for a program, and `vertex`, `pixel`, `compute` or `mesh`. Only
//! the code is replaced: the translation still runs (or comes from the
//! shader cache, which therefore never holds a replacement) and its
//! [`HostShader`] is kept, its `dxil` swapped for the file's bytes. So a
//! replacement binds a subset of what the translation binds; that is
//! checked against the container's `PSV0` at the program's first use.
//!
//! The folder is read once per process, at [`open`]; every file is checked
//! then and a file that is not a usable container is refused with one
//! line. A refused file, or a replacement whose bindings the host does not
//! declare, leaves the translation in place.
//!
//! Beside a container, `<hash>.<stage>.views` declares the structure views
//! the replacement traces with ray queries ([`View`]): what the translation
//! of a program in `sites::TABLE` declares when its walk is substituted, for
//! a program whose walk is not. [`apply`] adds them to the translation's
//! interface. A view declared with `positions` also has its top level's
//! instance array and the pool of the triangles' positions (`crate::rt`) and
//! the counters (`u252`) bound, for the replacement's position reads. A
//! `heap` line says the replacement also traces structures it picks from the
//! view heap by index, which the layer shows in their slots (`crate::rt`
//! "heap slots").
//!
//! A program that does not translate has no interface to take. Its
//! replacement comes with `<hash>.<stage>.interface` ([`Interface`]): the
//! interface is made from the console's layout and that file
//! ([`without_translation`]).
//!
//! A program the folder has no file for may have a build in the shader pack
//! ([`pack`], `shader-pack.bin`, `REVIVE_SHADER_PACK`): its translation
//! compiled ahead of time, taken as a file of the folder is. A file of the
//! folder always wins over the pack's.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use vx_shader::emit::sites::{RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, USER_RTAS, is_rtas_slot};
use vx_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, StaticSampler, USER_DATA_SPACE,
    USER_GROUP_BASE, UserData,
};
use vx_shader::{Container, DxilProgram, FourCC, HwStage, NativeProgram, ResourceType, RootType, ShaderKind};

mod dxil_fused;
pub mod pack;

/// Environment switch controlling the in-memory `!dx.precise` metadata strip
/// for compute and pixel replacement shaders on AMD Radeon GPUs.
const RADEON_FUSED_SWITCH: &str = "REVIVE_RADEON_FUSED_REPLACE";

/// Replacement stages eligible for `!dx.precise` stripping.
///
/// Vertex and mesh shaders are intentionally excluded: replacements such as
/// `ped_mesh_common.hlsli` rely on unfused `precise` transforms for
/// `SV_Position` bit-exact depth invariance against translated `DepthFunc = EQUAL`
/// prepasses. Compute and pixel replacements never emit rasterizer `SV_Position`.
fn radeon_fused_stage(stage: &str) -> bool {
    matches!(stage, "compute" | "pixel")
}

/// Parses `REVIVE_RADEON_FUSED_REPLACE`: `1`/`on`/`true`/`yes` forces on,
/// `0`/`off`/`false`/`no` forces off, and unset/empty/`auto` follows `is_amd`.
fn parse_radeon_fused_override(value: Option<&str>) -> Option<bool> {
    let raw = value?.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("auto") {
        return None;
    }
    match raw.to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => {
            tracing::warn!(
                value = raw,
                "{RADEON_FUSED_SWITCH}: unknown value (expected 0|1|auto), using host default"
            );
            None
        }
    }
}

fn radeon_fused_override() -> Option<bool> {
    static OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        parse_radeon_fused_override(std::env::var(RADEON_FUSED_SWITCH).ok().as_deref())
    })
}

/// Whether `!dx.precise` metadata is stripped in memory from compute and pixel
/// replacement shaders to restore single-instruction fused FMA (`v_fma_f32` /
/// `v_fmac_f32`) on AMD Radeon while keeping LLVM fast-math flags off.
///
/// Reads `REVIVE_RADEON_FUSED_REPLACE` once and resolves `host_is_amd()`
/// dynamically so startup ordering (`open()` before host device init, or
/// `REVIVE_TRANSLATE_AS=rdna4`) always sees the active host vendor.
pub(crate) fn radeon_fused_enabled() -> bool {
    radeon_fused_override().unwrap_or_else(vx_shader::emit::host_is_amd)
}

/// The stages a replacement can be for, as the layer names them.
const STAGES: [(&str, ShaderKind); 4] = [
    ("vertex", ShaderKind::Vertex),
    ("pixel", ShaderKind::Pixel),
    ("compute", ShaderKind::Compute),
    ("mesh", ShaderKind::Mesh),
];

/// The layer's name of a translated program's stage.
pub fn stage_name(stage: HwStage) -> Option<&'static str> {
    match stage {
        HwStage::Vs => Some("vertex"),
        HwStage::Ps => Some("pixel"),
        HwStage::Cs => Some("compute"),
        HwStage::Ms => Some("mesh"),
        _ => None,
    }
}

/// A resource bound by register, as `PSV0` lists it.
#[derive(Debug, Clone, Copy)]
struct Binding {
    /// PSV resource type: 1 sampler, 2 CBV, 3 to 5 SRV (typed, raw,
    /// structured), 6 to 9 UAV (the same, and structured with a counter).
    kind: u32,
    space: u32,
    lower: u32,
    upper: u32,
    /// DXIL resource kind (dimension), present in PSV0 version 1 and later.
    resource_kind: Option<u32>,
}

/// DXIL's resource kind of a `RaytracingAccelerationStructure`.
const KIND_STRUCTURE: u32 = 16;

impl Binding {
    fn structure(&self) -> bool {
        self.resource_kind == Some(KIND_STRUCTURE)
    }

    /// The low seven bits of a sidecar shape use DXIL ResourceKind values.
    /// PSV0 does not encode the unsigned-view flag. Older records without a
    /// dimension can only establish the raw/typed distinction.
    fn matches_shape(&self, shape: u8) -> bool {
        let dimension = shape & 0x7f;
        (self.kind == 4) == (dimension == 11)
            && self.resource_kind.is_none_or(|k| k == u32::from(dimension))
    }
}

/// A structure view a replacement declares: the host top level bound at
/// `t<SLOT_RTAS + k> space1` is the one the title's view names that begins
/// at dword `dword` of the descriptor table at root parameter `slot`, as the
/// translation of a substituted walk declares it (`emit::sites`: root SRV
/// `SLOT_RTAS + k` and a user-data dword of kind `USER_RTAS + k` naming the
/// table and dword, which the shader does not read).
///
/// With `positions` (the word after the dword): also the root UAVs
/// `u<SLOT_INSTANCES + k> space1`, the instance array of that top level,
/// `u<SLOT_POOL> space1`, the pool of the bottom levels' copies of their
/// triangles' positions, and `u<SLOT_RT_COUNTS> space1`, the counters the
/// replacement adds to (`crate::rt::POSITION_COUNTS_AT`), all read only but
/// the counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    k: u8,
    slot: u8,
    dword: u32,
    positions: bool,
}

impl std::fmt::Display for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (class, what) = match self.kind {
            4 if self.structure() => ('t', "ray-tracing structure"),
            1 => ('s', "sampler"),
            2 => ('b', "constant buffer"),
            3 => ('t', "typed SRV"),
            4 => ('t', "raw SRV"),
            5 => ('t', "structured SRV"),
            6 => ('u', "typed UAV"),
            7 => ('u', "raw UAV"),
            8 => ('u', "structured UAV"),
            9 => ('u', "structured UAV with a counter"),
            _ => ('?', "resource of unknown type"),
        };
        write!(f, "{what} {class}{}", self.lower)?;
        if self.upper != self.lower {
            write!(f, "..{}", self.upper)?;
        }
        write!(f, " space{}", self.space)
    }
}

/// A compact key for the replacement filename's 16 hexadecimal digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ReplacementHash(u64);

impl ReplacementHash {
    fn parse(hash: &str) -> Option<Self> {
        if hash.len() != 16 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        u64::from_str_radix(hash, 16).ok().map(Self)
    }
}

// PSV0 identifies the host registers but cannot tell us which guest entry
// belongs in each one. These are source inputs, available even when building
// vx-gpu alone, before the application's DXC pass. Compare parsed values
// so line endings and comments do not affect runtime selection.
macro_rules! promotion_contract {
    ($stem:literal) => {
        promotion_contract!($stem, include_str!(concat!("../../../shaders/replace/", $stem, ".tuavs")))
    };
    ($stem:literal, $uavs:expr) => {
        (
            $stem,
            [
                include_str!(concat!("../../../shaders/replace/", $stem, ".cbvs")),
                include_str!(concat!("../../../shaders/replace/", $stem, ".srvs")),
                include_str!(concat!("../../../shaders/replace/", $stem, ".tsrvs")),
                $uavs,
            ],
        )
    };
    ($stem:literal, $cbvs:expr, $srvs:expr, $tsrvs:expr, $uavs:expr) => {
        ($stem, [$cbvs, $srvs, $tsrvs, $uavs])
    };
}

const PROMOTIONS: &[(&str, [&str; 4])] = &[
    promotion_contract!("19acd330dacc8f32.pixel", ""),
    promotion_contract!("2dc364df5d3278b8.compute"),
    promotion_contract!(
        "2edbd011d7110758.pixel",
        include_str!("../../../shaders/replace/2edbd011d7110758.pixel.cbvs"),
        "",
        "",
        ""
    ),
    promotion_contract!("34fb51b8a0312e82.compute"),
    promotion_contract!("43e24028d4a1faef.pixel", ""),
    promotion_contract!("59b1ba494f18c894.pixel", ""),
    promotion_contract!("5d31643ffcd84085.compute"),
    promotion_contract!("60aa3af524b8e3d4.pixel", ""),
    promotion_contract!("64ea0f3428db6a24.pixel", ""),
    promotion_contract!("6539386abadf88c7.pixel", ""),
    promotion_contract!("659fe9cae59dbd88.pixel", ""),
    promotion_contract!("8cb27ccf2d50c606.compute"),
    promotion_contract!("940c2635dc1312f4.compute"),
    promotion_contract!(
        "9f14b72117e2abec.pixel",
        include_str!("../../../shaders/replace/9f14b72117e2abec.pixel.cbvs"),
        "",
        "",
        ""
    ),
    promotion_contract!("f0c91b4d2578f5bf.compute"),
];

/// A usable file of the folder.
struct File {
    path: PathBuf,
    /// The container, its digest set if the file's did not match.
    bytes: Vec<u8>,
    /// Whether the file's digest was wrong (zero: compiled without
    /// validation) and was set.
    digest_set: bool,
    bindings: Vec<Binding>,
    /// The structure views its `.views` file declares (none without one).
    views: Vec<View>,
    /// Its `.views` file has a `heap` line: it picks structures from the view heap.
    heap: bool,
    /// Native root CBVs declared by `<hash>.<stage>.cbvs`: `(b_reg, table_slot, entry)`.
    cbvs: Vec<(u8, u8, u32)>,
    /// Native root SRVs declared by `<hash>.<stage>.srvs`: `(t_reg, table_slot, entry, max_bytes)`.
    srvs: Vec<(u8, u8, u32, u32)>,
    /// User-data dword index for `USER_PROMOTED_SRV_SHIFTS` declared by `.srvs` or `.tsrvs`.
    srv_shift_dword: Option<u32>,
    /// Tier-3 1-DWORD descriptor-table SRVs declared by `<hash>.<stage>.tsrvs`:
    /// `(t_reg, table_slot, entry, encoded_shape)` in `PROMOTED_TABLE_SRV_SPACE`.
    tsrvs: Vec<(u8, u8, u32, u8)>,
    /// Optional `shift <dword>` declared by `.tsrvs` when `.srvs` is absent.
    tsrv_shift_dword: Option<u32>,
    /// 1-DWORD descriptor-table typed UAVs declared by `<hash>.<stage>.tuavs`:
    /// `(u_reg, table_slot, entry, encoded_shape)` in `PROMOTED_TABLE_SRV_SPACE`.
    tuavs: Vec<(u8, u8, u32, u8)>,
    /// Its `.interface` file, for a program that does not translate.
    interface: Option<Interface>,
    /// Same program and interface compiled for the 2M-slot descriptor heap.
    wide: Option<Box<File>>,
    /// Sidecar `-Od` build for drivers whose compiler OOMs on the `-O3` binary.
    od: Option<Box<File>>,
    /// Container bytes with `!dx.precise` metadata stripped for Radeon fused FMA,
    /// computed once on demand when [`radeon_fused_enabled`] is active for compute
    /// and pixel stages. `None` when no marks were present or stripping fell back.
    fused: OnceLock<Option<(Vec<u8>, usize)>>,
}

impl File {
    /// Checks each register before selecting a replacement or hashing it into the manifest
    /// so an incomplete sidecar set never leaves undeclared promoted bindings.
    fn missing_promotion(&self) -> Option<&Binding> {
        use vx_shader::emit::{PROMOTED_CBV_BASE, PROMOTED_SRV_BASE, PROMOTED_TABLE_SRV_SPACE};

        fn covered(first: u32, last: u32, has: impl Fn(u8) -> bool) -> bool {
            (first..=last).all(|r| u8::try_from(r).is_ok_and(&has))
        }

        self.bindings.iter().find(|b| match (b.space, b.kind) {
            (ROOT_CBV_SPACE, 2) => {
                !covered(b.lower.max(PROMOTED_CBV_BASE.into()), b.upper, |r| {
                    self.cbvs.iter().any(|v| v.0 == r)
                })
            }
            // Higher slots are reserved for structures and the host's own tables.
            (ROOT_CBV_SPACE, 4) if !b.structure() => {
                let first = b.lower.max(PROMOTED_SRV_BASE.into());
                let last = b.upper.min(u32::from(SLOT_RTAS) - 1);
                !covered(first, last, |r| self.srvs.iter().any(|v| v.0 == r))
            }
            (PROMOTED_TABLE_SRV_SPACE, 3 | 4) => !covered(b.lower, b.upper, |r| {
                self.tsrvs.iter().any(|&(t, _, _, shape)| t == r && b.matches_shape(shape))
            }),
            (PROMOTED_TABLE_SRV_SPACE, 6) => !covered(b.lower, b.upper, |r| {
                self.tuavs.iter().any(|&(u, _, _, shape)| u == r && b.matches_shape(shape))
            }),
            (PROMOTED_TABLE_SRV_SPACE, 5 | 7..=9) => true,
            _ => false,
        })
    }

    /// Both sets of raw biases share one user-data dword. The root fields
    /// grow from bit 0 and the table fields from bit 30, indexed by register
    /// even if some registers are unused (`pipeline::host` and `draw`).
    fn validate_shifts(&self) -> Result<(), String> {
        use vx_shader::emit::PROMOTED_SRV_BASE;
        if let (Some(root), Some(table)) = (self.srv_shift_dword, self.tsrv_shift_dword)
            && root != table
        {
            return Err(format!(".srvs and .tsrvs disagree on shift dword ({root} vs {table})"));
        }
        for &(t, _, _, shape) in &self.tsrvs {
            if shape != 11 {
                continue;
            }
            if self.srv_shift_dword.or(self.tsrv_shift_dword).is_none() {
                return Err("raw table SRV without a shift dword".to_owned());
            }
            let root = PROMOTED_SRV_BASE + (15 - t);
            if self.srvs.iter().any(|s| s.0 == root) {
                return Err(format!("t{root} space1 and raw t{t} space2 use the same shift bits"));
            }
        }
        Ok(())
    }

    fn validate_contract(&self) -> Result<(), String> {
        let stem = self.path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        let Some((_, [cbvs, srvs, tsrvs, tuavs])) = PROMOTIONS.iter().find(|(name, _)| *name == stem) else {
            return Ok(());
        };
        let expected_cbvs = if cbvs.is_empty() { Vec::new() } else { cbvs_of(cbvs)? };
        let (shift, roots) = if srvs.is_empty() {
            (None, Vec::new())
        } else {
            let (s, r) = srvs_of(srvs)?;
            (Some(s), r)
        };
        let (table_shift, tables) = if tsrvs.is_empty() {
            (None, Vec::new())
        } else {
            tsrvs_of(tsrvs)?
        };
        let uavs = if tuavs.is_empty() { Vec::new() } else { tuavs_of(tuavs)? };
        if self.cbvs != expected_cbvs
            || self.srvs != roots
            || self.srv_shift_dword != shift
            || self.tsrvs != tables
            || self.tsrv_shift_dword != table_shift
            || self.tuavs != uavs
        {
            return Err("promotion declarations differ from the bundled shader".to_owned());
        }
        Ok(())
    }

    fn validate_sidecars(&self, bundled: bool) -> Result<(), String> {
        use vx_shader::emit::PROMOTED_TABLE_SRV_SPACE;
        if let Some(binding) = self.missing_promotion() {
            return Err(format!("missing or incompatible binding sidecar for {binding}"));
        }
        self.validate_shifts()?;
        if !bundled {
            return Ok(());
        }
        self.validate_contract()?;
        // Also check the reverse direction: an older DXIL with new sidecars
        // must not acquire bindings it never used.
        let bound = |space, kind, reg: u8| {
            self.bindings.iter().any(|b| {
                b.space == space && b.kind == kind && (b.lower..=b.upper).contains(&u32::from(reg))
            })
        };
        if self.cbvs.iter().any(|b| !bound(ROOT_CBV_SPACE, 2, b.0))
            || self.srvs.iter().any(|t| !bound(ROOT_CBV_SPACE, 4, t.0))
            || self.tsrvs.iter().any(|t| !bound(PROMOTED_TABLE_SRV_SPACE, if t.3 == 11 { 4 } else { 3 }, t.0))
            || self.tuavs.iter().any(|u| !bound(PROMOTED_TABLE_SRV_SPACE, 6, u.0))
        {
            return Err("binding sidecar declares a register absent from the DXIL".to_owned());
        }
        for k in 0..RTAS_VIEWS {
            let slot = u32::from(SLOT_RTAS + k);
            let required = self.bindings.iter().any(|b| {
                b.space == ROOT_CBV_SPACE && b.structure() && (b.lower..=b.upper).contains(&slot)
            });
            if required != self.views.iter().any(|v| v.k == k) {
                return Err(format!("missing or incompatible .views declaration for t{slot}"));
            }
        }
        Ok(())
    }

    fn uses_promoted_bindings(&self) -> bool {
        !self.cbvs.is_empty()
            || !self.srvs.is_empty()
            || !self.tsrvs.is_empty()
            || !self.tuavs.is_empty()
    }

    /// Container bytes with `!dx.precise` stripped for Radeon fused FMA, computed
    /// at most once per file. Falls back to the unmodified container if no marks
    /// exist or if bitcode stripping returns an error.
    fn fused_bytes(&self) -> (&[u8], usize) {
        let cached = self.fused.get_or_init(|| match dxil_fused::without_precise(&self.bytes) {
            Ok((bytes, stripped)) if stripped > 0 => {
                FUSED_FILES.fetch_add(1, Relaxed);
                FUSED_MARKS.fetch_add(stripped as u64, Relaxed);
                Some((bytes, stripped))
            }
            Ok(_) => None,
            Err(why) => {
                tracing::warn!(
                    file = %self.path.display(),
                    "shader replacement: keeping !dx.precise metadata ({why})"
                );
                None
            }
        });
        match cached {
            Some((bytes, stripped)) => (bytes.as_slice(), *stripped),
            None => (self.bytes.as_slice(), 0),
        }
    }
}

/// The usable files of the folder, or why the folder was not read.
static FOLDER: OnceLock<Result<HashMap<(ReplacementHash, &'static str), File>, String>> =
    OnceLock::new();

/// Programs replaced; files refused (when the folder was read, or at a
/// program's first use); files whose program does not translate.
static REPLACED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static UNTRANSLATED: AtomicU64 = AtomicU64::new(0);
/// Programs replaced without a translation (an interface from the layout and the file).
static WITHOUT: AtomicU64 = AtomicU64::new(0);
/// Replacement files and `!dx.precise` attachments stripped in memory for Radeon fused FMA.
static FUSED_FILES: AtomicU64 = AtomicU64::new(0);
static FUSED_MARKS: AtomicU64 = AtomicU64::new(0);

/// The file `apps/victory/build.rs` writes into the folder with the kind of build its
/// counting replacements were made for: `diagnostics` (their ray-tracing counters,
/// `REVIVE_RT_COUNTS`, compiled in) or `release` (compiled out). A folder made before
/// the counters could be compiled out has none, and counts.
const COUNTS_MARKER: &str = "rt-counts.txt";

/// Whether the folder read says its replacements' ray-tracing counters are compiled out
/// ([`COUNTS_MARKER`]): the diagnostics report then says they are not counted, rather than
/// printing zeros as if no lane read a position.
static COUNTERS_OUT: AtomicBool = AtomicBool::new(false);

/// See [`COUNTERS_OUT`] (read by the diagnostics report only).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn counters_compiled_out() -> bool {
    COUNTERS_OUT.load(Relaxed)
}

/// Whether a [`COUNTS_MARKER`]'s text (`None`: unreadable) says the counters are compiled
/// out. Only `release` does; anything else keeps the report as it was.
fn compiled_out(marker: Option<&str>) -> bool {
    marker.is_some_and(|text| text.trim() == "release")
}

/// What the folder [`open`] read holds, taken just before [`read`]: its path
/// and every file of it and of its variant folders, by name and bytes
/// ([`folder_identity`]).
static READ_IDENTITY: OnceLock<[u8; 32]> = OnceLock::new();

/// What identifies the replacements this run uses, for the pipelines' warm
/// manifest (`pipeline::manifest`): whether they are switched off, whether
/// and why the folder was not read, and what it holds ([`READ_IDENTITY`]).
pub(crate) fn identity() -> [u8; 32] {
    identity_with(&pack::identity())
}

/// [`identity`] with `pack` as the shader pack's part of it (`pack::identity`).
fn identity_with(pack: &[u8; 32]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&[u8::from(switched_off())]);
    // The shader pack in use, or that none is: its programs stand in for translations.
    hash.update(pack);
    // Whether `read` leaves the retired replacements out ([`RETIRED`]).
    hash.update(&[u8::from(retired_left_out())]);
    // Whether `!dx.precise` metadata is stripped in memory for compute/pixel replacements
    // on AMD Radeon (`REVIVE_RADEON_FUSED_REPLACE`).
    hash.update(&[u8::from(radeon_fused_enabled())]);
    // The hashes `read` leaves to the translated game shaders.
    let native = std::env::var("REVIVE_NATIVE_SHADERS").unwrap_or_default();
    let mut native: Vec<&str> = native.split_ascii_whitespace().collect();
    native.sort_unstable();
    native.dedup();
    for hash_name in native {
        hash.update(hash_name.as_bytes());
        hash.update(&[0]);
    }
    match FOLDER.get() {
        None => {
            hash.update(b"unopened");
        }
        Some(Err(why)) => {
            hash.update(b"unread");
            hash.update(why.as_bytes());
        }
        Some(Ok(_)) => {
            hash.update(b"read");
            hash.update(READ_IDENTITY.get().map_or(&[0u8; 32][..], |id| &id[..]));
        }
    }
    *hash.finalize().as_bytes()
}

/// The folder's path and its files and those of its variant folders
/// ([`attach_variants`]), each by its path in the folder and its bytes, in
/// sorted order; a file that does not read counts by its error's kind.
fn folder_identity(dir: &Path) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    let mut part = |bytes: &[u8]| {
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    part(dir.as_os_str().as_encoded_bytes());
    for sub in ["", "heap-2097152", "nvidia-od", "nvidia-od/heap-2097152"] {
        let at = if sub.is_empty() { dir.to_path_buf() } else { dir.join(sub) };
        let Ok(entries) = std::fs::read_dir(&at) else {
            part(format!("{sub}: none").as_bytes());
            continue;
        };
        let mut names: Vec<_> =
            entries.flatten().filter(|e| e.path().is_file()).map(|e| e.file_name()).collect();
        // A shader pack kept in the folder is no file of it: `pack::identity` takes its content.
        names.retain(|name| !pack::is_pack_name(name));
        names.sort();
        part(format!("{sub}: {}", names.len()).as_bytes());
        for name in names {
            part(name.as_encoded_bytes());
            match std::fs::read(at.join(&name)) {
                Ok(bytes) => part(&bytes),
                Err(e) => part(format!("unreadable: {:?}", e.kind()).as_bytes()),
            }
        }
    }
    *hash.finalize().as_bytes()
}

/// The programs whose replacement in use picks structures from the view heap, by hash.
static HEAP: std::sync::Mutex<Vec<ReplacementHash>> = std::sync::Mutex::new(Vec::new());

/// What `<hash>.<stage>.interface` declares, one per line (`#` begins a comment):
/// - `user <index> group-base`: user-data dword `index` is the number of the first thread
///   group in x (`USER_GROUP_BASE`), which a dispatch in parts sets;
/// - `strides`: the root SRV `t<SLOT_STRIDES> space1`, the stride table of the view heap's
///   buffer views, which also has those views made ready for the dispatch;
/// - `sampler <n> <w0> <w1> <w2> <w3> [compare]`: the immediate sampler `s<n> space0`, the
///   console's four sampler words in hex (a comparison sampler with `compare`), `n` from 0
///   without gaps.
///
/// The rest of the interface is the console layout's (see [`without_translation`]).
#[derive(Debug, Clone, Default)]
struct Interface {
    group_base: Option<u32>,
    strides: bool,
    samplers: Vec<([u32; 4], bool)>,
}

/// These portable lighting replacements embed the 1M-slot heap's null
/// and shared-CBV slots. Use the translation on a wider heap unless a
/// replacement compiled for that layout is available.
fn needs_wide_lighting_variant(hash: &str) -> bool {
    matches!(
        hash,
        "0873f80dd84a3c5c"
            | "32ed072b9f845048"
            | "3592426e3e9142d8"
            | "36f04a4ed0ad1d9b"
            | "b58eb3ca6ee46427"
            | "f22a76fcb967ee59"
            | "f607780aa8e502d0"
    )
}

/// The pixel replacements whose killed lanes matter to a host, and whether theirs leave at the
/// kill (`true`) or go on to the export (`false`).
const KILLS: [(ReplacementHash, bool); 2] =
    [(ReplacementHash(0x59b1_ba49_4f18_c894), true), (ReplacementHash(0x659f_e9ca_e59d_bd88), false)];

/// Whether the replacement for pixel program `hash` ends its killed lanes the way the translation
/// does on this host (`leaves`: [`vx_shader::emit::kills_leave_at_kill`]). Where it does not, the
/// translation is used: an AMD driver loses the device over the wrong one for some programs, and
/// elsewhere the live lanes of a partly killed quad would lose their gradients.
fn kills_match(hash: ReplacementHash, leaves: impl Fn(u64) -> bool) -> bool {
    KILLS.iter().find(|k| k.0 == hash).is_none_or(|k| k.1 == leaves(hash.0))
}

fn entry(hash: &str, stage: &str) -> Option<&'static File> {
    let stage = STAGES.iter().find(|s| s.0 == stage)?.0;
    let hash = ReplacementHash::parse(hash)?;
    // The folder's file, else the shader pack's build of the program.
    let base = pack::pick(files().get(&(hash, stage)), || pack::file(hash, stage))?;
    if base.uses_promoted_bindings() && !vx_shader::emit::promote_bindings_enabled() {
        return None;
    }
    if stage == "pixel" && !kills_match(hash, vx_shader::emit::kills_leave_at_kill) {
        return None;
    }
    Some(base)
}

/// Whether the active replacement for `(hash, stage)` comes from `shader-pack.bin`
/// rather than a loose `.dxil` file in `shader-replace/`.
pub(crate) fn is_packed(hash: &str, stage: &str) -> bool {
    let Some(stage) = STAGES.iter().find(|s| s.0 == stage).map(|s| s.0) else {
        return false;
    };
    let Some(hash) = ReplacementHash::parse(hash) else {
        return false;
    };
    files().get(&(hash, stage)).is_none() && pack::file(hash, stage).is_some()
}

/// The build of a replacement for the host's view heap. Every 1M-slot build
/// has the portable heap's null, title-end and heap-view slots built in, so on
/// the wide heap (`REVIVE_VIEW_HEAP=uncapped`) only a `heap-2097152` build is
/// usable: without one the program is the translation's, as on `main`.
fn pick_heap_variant<'a>(hash: &str, stage: &str, file: &'a File) -> Option<&'a File> {
    if vx_shader::emit::view_heap_limit() == (1 << 21) - 1 {
        if file.wide.is_none() {
            let lighting = needs_wide_lighting_variant(hash);
            tracing::debug!(hash, stage, lighting, "shader replacement: no wide-heap build, the translation is used");
        }
        return file.wide.as_deref();
    }
    Some(file)
}

/// Whether the folder has a replacement for program `hash` of `stage`, which
/// [`apply`] may put in place of its translation: its code reads the
/// translation's table constant views through the lists
/// (`vx_shader::emit::translate_with_lists`).
pub(crate) fn has(hash: &str, stage: &str) -> bool {
    entry(hash, stage).is_some()
}

/// The usable file for program `hash` of `stage`.
fn file(hash: &str, stage: &str) -> Option<&'static File> {
    entry(hash, stage).and_then(|f| pick_heap_variant(hash, stage, f))
}

/// The full lighting pass needs one range and packed list words, as in the
/// translation. Separate tables would cost 77 DWORDs for the pixel stage alone.
fn lighting_layout(host: &mut HostShader, tables: &[(u8, u8, u32, u8)]) {
    if tables.len() != 42 || !tables.iter().enumerate().all(|(i, t)| usize::from(t.0) == i) {
        return;
    }
    host.promoted_bundle = 42;
    host.packed_shifts = true;
    // NVIDIA graphics translations put their zero at dword 15. The replacement
    // uses 15 for SRV biases and reads the otherwise zero-filled dword 0 instead.
    if !host.user_data.iter().any(|u| u.index == 0)
        && let Some(zero) = host.user_data.iter_mut().find(|u| {
            u.index == 15 && u.root == RootType::Other(vx_shader::emit::USER_ZERO)
        })
    {
        zero.index = 0;
    }
}

/// Put contiguous replacement table SRVs in one range when individual tables
/// would exceed the pixel budget. List packing and the shift dword are independent.
fn fit_pixel_sidecar_tables(host: &mut HostShader) {
    let tables = &host.promoted_table_srvs;
    if host.stage == HwStage::Ps
        && let Ok(count @ 2..=u8::MAX) = u8::try_from(tables.len())
        && host.root_dwords() > vx_shader::emit::stage_root_cap(HwStage::Ps)
        && tables.windows(2).all(|pair| pair[0].0.checked_add(1) == Some(pair[1].0))
    {
        host.promoted_bundle = count;
    }
}

/// The layered G-buffer replacement must fit the pixel stage budget.
fn layered_gbuffer(hash: &str, stage: &str) -> bool {
    stage == "pixel" && hash == "19acd330dacc8f32"
}

/// Reads the folder, once. Called at the start of `revive-runtime run` and
/// `translate`, before any program is translated; each stops on the error,
/// which names the folders looked for.
pub fn open() -> Result<(), String> {
    FOLDER
        .get_or_init(|| {
            if switched_off() {
                tracing::info!(
                    "shader replacements: off (REVIVE_SHADER_REPLACE=0), every shader is the translation's"
                );
                pack::open(None);
                return Ok(HashMap::new());
            }
            folder().and_then(|dir| {
                // Before the files load: an edit while reading changes this, so it fails closed.
                let _ = READ_IDENTITY.set(folder_identity(&dir));
                // The shader pack, for the programs the folder has no file for.
                pack::open(Some(&dir));
                read(&dir, bundled_dir(&dir)).map(compact)
            })
        })
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

/// `REVIVE_SHADER_REPLACE=0` (or `off`): no replacement is read and every
/// shader is the translation's, to tell a fault that goes with a
/// replacement from one that does not without moving the folder.
fn switched_off() -> bool {
    std::env::var("REVIVE_SHADER_REPLACE").is_ok_and(|v| off_value(&v))
}

/// Whether a `REVIVE_SHADER_REPLACE` value is an off value: `0`, `off` or
/// `none`, in any case, the spaces around it left out. (`OFF` was taken
/// for a folder of that name, and `revive-runtime run` stopped at the start.)
fn off_value(value: &str) -> bool {
    let value = value.trim();
    ["0", "off", "none"].iter().any(|off| value.eq_ignore_ascii_case(off))
}

/// The folder a `REVIVE_SHADER_REPLACE` value names, the spaces around it
/// left out: a cmd line's `set X=<folder> && ...` keeps the one before
/// `&&`, no Windows name ends in a space, and the folder with it could not
/// be read, which stopped `revive-runtime run` at the start. Spaces alone name none
/// (the default folders are looked for, as when it is unset).
fn named_folder(value: &std::ffi::OsStr) -> Option<PathBuf> {
    match value.to_str() {
        Some(text) => Some(text.trim()).filter(|t| !t.is_empty()).map(PathBuf::from),
        None => Some(PathBuf::from(value)),
    }
}

/// The usable files, read by [`open`] at the start.
fn files() -> &'static HashMap<(ReplacementHash, &'static str), File> {
    FOLDER.get().and_then(|f| f.as_ref().ok()).expect("shader_replace::open succeeded at the start")
}

/// The replacements' folder: `REVIVE_SHADER_REPLACE` when set (and not
/// [`switched_off`]), else the
/// first that exists of [`candidates`].
fn folder() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("REVIVE_SHADER_REPLACE").as_deref().and_then(named_folder) {
        return Ok(dir);
    }
    let exe = std::env::current_exe()
        .map_err(|e| format!("no replacement shaders: the executable's folder is not known ({e})"))?;
    let at = exe.parent().unwrap_or(Path::new("."));
    let looked = candidates(at);
    first_folder(&looked).ok_or_else(|| {
        let looked: Vec<String> = looked.iter().map(|d| d.display().to_string()).collect();
        format!(
            "no replacement shaders: none of these folders exists: {} (REVIVE_SHADER_REPLACE=<folder> names another)",
            looked.join(", ")
        )
    })
}

/// Where the replacements' folder is looked for, in order, from the
/// executable's folder `at`: beside the executable (a distribution's
/// layout), then the build tree's `target\shader-replace`, which `build.rs`
/// writes: one level up from `target\<profile>\` (a plain `cargo build`,
/// as the README builds) and two levels up from `target\<target>\<profile>\`
/// (a build with `--target`). `build.rs` writes only `target\shader-replace`,
/// so the folder one level up is tried only when it is `target`: under
/// `--target` it is `target\<target>`, and a stale `shader-replace` left
/// there must not win over the real one.
fn candidates(at: &Path) -> Vec<PathBuf> {
    let up = at.parent().filter(|d| d.file_name().is_some_and(|n| n.eq_ignore_ascii_case("target")));
    [Some(at), up, at.parent().and_then(Path::parent)]
        .into_iter()
        .flatten()
        .map(|d| d.join("shader-replace"))
        .collect()
}

/// The first of `looked` that is a folder.
fn first_folder(looked: &[PathBuf]) -> Option<PathBuf> {
    looked.iter().find(|d| d.is_dir()).cloned()
}

/// Compare resolved paths so relative paths and junctions behave identically.
fn bundled_dir(dir: &Path) -> bool {
    if std::env::var_os("REVIVE_SHADER_REPLACE").is_none() {
        return true;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    let Ok(default) = exe.with_file_name("shader-replace").canonicalize() else { return false };
    dir.canonicalize().is_ok_and(|path| path == default)
}

/// Retired replacements, `<hash>.<stage>`: with
/// `REVIVE_RETIRED_REPLACEMENTS` on (the default) [`read`] leaves out every
/// file of the folder named after one (the container, its declarations and its
/// variants with it), so the program runs as the console's code translated, even
/// when an older build's file is still in `shader-replace`. Each was written for
/// speed, not as a fix on this tree. (The translation of `43fc2af1f70920f1` is on the
/// AMD device-removal list, `vx_shader::emit::amd_unsafe_kills_go_on`, which keeps it
/// safe there, as in VODKA.) VODKA took the original set out for wrong pictures, and LMB measured
/// the rectangle vertex and mesh ones slower. Take a name out when a fixed replacement
/// comes back.
/// Ported from skuza-oss/vodka (GPL-3.0-or-later), `crates/larp-gpu/src/retired_shaders.rs`.
const RETIRED: &[&str] = &[
    // VODKA issue #16: vertex explosions on palms, plants and ground cover. Not shipped here.
    "adc5c689b0552cc2.mesh",
    "89a622617919c92a.mesh",
    "a6a6702e5c2a8ba9.mesh",
    "b7a81f5b96f4ca93.mesh",
    // VODKA issues #109, #123, #31, #63, #80: unpromoted graphics replacements whose
    // user-data constant reads went wrong on another vendor. (`43e24028d4a1faef.pixel`,
    // `64ea0f3428db6a24.pixel`, and `6539386abadf88c7.pixel` now ship promoted SM 6.6
    // bindings in `PROMOTIONS`.)
    "43fc2af1f70920f1.pixel",
    "456f02b52910aabc.pixel",
    "2d0cace65bc05bb2.pixel",
    // The five rectangle vertex programs of the zero-GS path (`pipeline::host` `RectMode`).
    "e732a8b4bea4c0dd.vertex",
    "1d7b30217b395cd8.vertex",
    "23f70fe3863757dc.vertex",
    "25ebc92075b62822.vertex",
    "72c739b61097456d.vertex",
    "f841ad74ec6e7367.mesh",
    "5bd95fdec765c0d6.mesh",
    // VODKA #663, #675: the local light march leaves bright blocks in nightclub fog.
    "6697dff15287e544.compute",
    // ReVIve: use the translation for the 24-stride variant too. It shares the
    // entire volumetric_froxel_march.hlsli implementation with the 16-stride
    // variant above. Only the offset into the classified tile list changes.
    "e71c92f2a86c8760.compute",
];

/// Whether `name` (`<hash>.<stage>.<extension>`, or a deeper extension) belongs to a
/// [`RETIRED`] replacement: the whole `<hash>.<stage>` and then a dot.
fn retired(name: &str) -> bool {
    RETIRED.iter().any(|r| name.strip_prefix(r).is_some_and(|rest| rest.starts_with('.')))
}

/// Whether `REVIVE_RETIRED_REPLACEMENTS` leaves the [`RETIRED`] replacements out:
/// on when unset, `0`/`off`/`false`/`no` reads them as before. Read once.
pub(crate) fn retired_left_out() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_retired_left_out(std::env::var("REVIVE_RETIRED_REPLACEMENTS").ok().as_deref()))
}

fn parse_retired_left_out(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn read(dir: &Path, bundled: bool) -> Result<HashMap<(String, &'static str), File>, String> {
    let mut files = HashMap::new();
    let mut refused = 0u64;
    // Profiles can keep the translated game shaders for replacements that
    // are incompatible with their host descriptor layout.
    let native = std::env::var("REVIVE_NATIVE_SHADERS").unwrap_or_default();
    let native: std::collections::HashSet<_> = native.split_ascii_whitespace().collect();
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("the replacement shaders' folder {} cannot be read: {e}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    paths.retain(|path| {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        !name.split_once('.').is_some_and(|(hash, _)| native.contains(hash))
    });
    // A shader pack kept in the folder is read by `pack::open`, not as a replacement.
    paths.retain(|path| !path.file_name().is_some_and(pack::is_pack_name));
    // The retired replacements and their declarations, unless `REVIVE_RETIRED_REPLACEMENTS=0`.
    if retired_left_out() {
        let before = paths.len();
        paths.retain(|path| !path.file_name().and_then(|n| n.to_str()).is_some_and(retired));
        let left_out = before - paths.len();
        if left_out > 0 {
            tracing::info!(
                files = left_out,
                "shader replacements: the retired ones are left out, their programs run as translated \
                 (REVIVE_RETIRED_REPLACEMENTS=0 reads them)"
            );
        }
    }
    // The build kind's marker is not a replacement: read it, and keep it out of the files.
    let marker = paths.iter().position(|p| p.file_name().is_some_and(|n| n == COUNTS_MARKER));
    if let Some(at) = marker {
        let text = std::fs::read_to_string(paths.remove(at)).ok();
        let out = compiled_out(text.as_deref());
        COUNTERS_OUT.store(out, Relaxed);
        #[cfg(feature = "diagnostics")]
        if out {
            tracing::warn!(
                folder = %dir.display(),
                "shader replacements: compiled without their ray-tracing counters ({COUNTS_MARKER} says \
                 release), so the report does not count the replacements' position reads; use the \
                 diagnostics build's folder for them"
            );
        }
    }
    paths.sort();
    // The names as this pass saw them, for the warning below (no second listing).
    let names = file_names(&paths);
    let (declarations, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "views"));
    let (cbv_decls, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "cbvs"));
    let (srv_decls, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "srvs"));
    let (tsrv_decls, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "tsrvs"));
    let (tuav_decls, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "tuavs"));
    let (interfaces, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "interface"));
    for path in paths {
        match load(&path) {
            Ok((key, file)) => {
                files.insert(key, file);
            }
            Err(why) => {
                refused += 1;
                tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
            }
        }
    }
    for path in declarations {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".views").ok_or_else(|| {
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.views".to_owned()
        });
        let declared = declared.and_then(|(hash, stage, _)| {
            let key = (hash, stage);
            if !files.contains_key(&key) {
                return Err(format!(
                    "a declaration of structure views with no usable {}.{}.dxil beside it",
                    key.0, key.1
                ));
            }
            let views = views(&path);
            match views {
                Ok((views, heap)) => {
                    let file = files.get_mut(&key).expect("checked above");
                    file.views = views;
                    file.heap = heap;
                    Ok(())
                }
                Err(why) => {
                    // The container was written to trace these views: without them it is not used.
                    let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                    Err(format!("{why}; the replacement {name} beside it is not used"))
                }
            }
        });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for path in cbv_decls {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".cbvs")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.cbvs".to_owned())
            .and_then(|(hash, stage, _)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("a .cbvs declaration with no usable {}.{}.dxil beside it", key.0, key.1));
                }
                match read_cbvs(&path) {
                    Ok(cbvs) => {
                        files.get_mut(&key).expect("checked above").cbvs = cbvs;
                        Ok(())
                    }
                    Err(why) => {
                        let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                        Err(format!("{why}; the replacement {name} beside it is not used"))
                    }
                }
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for path in srv_decls {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".srvs")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.srvs".to_owned())
            .and_then(|(hash, stage, _)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("a .srvs declaration with no usable {}.{}.dxil beside it", key.0, key.1));
                }
                match read_srvs(&path) {
                    Ok((shift_dword, srvs)) => {
                        let f = files.get_mut(&key).expect("checked above");
                        f.srv_shift_dword = Some(shift_dword);
                        f.srvs = srvs;
                        Ok(())
                    }
                    Err(why) => {
                        let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                        Err(format!("{why}; the replacement {name} beside it is not used"))
                    }
                }
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for path in tsrv_decls {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".tsrvs")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.tsrvs".to_owned())
            .and_then(|(hash, stage, _)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("a .tsrvs declaration with no usable {}.{}.dxil beside it", key.0, key.1));
                }
                match read_tsrvs(&path) {
                    Ok((shift_dword, tsrvs)) => {
                        let f = files.get_mut(&key).expect("checked above");
                        f.tsrv_shift_dword = shift_dword;
                        f.tsrvs = tsrvs;
                        Ok(())
                    }
                    Err(why) => {
                        let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                        Err(format!("{why}; the replacement {name} beside it is not used"))
                    }
                }
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for path in tuav_decls {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".tuavs")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.tuavs".to_owned())
            .and_then(|(hash, stage, kind)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("a .tuavs declaration with no usable {}.{}.dxil beside it", key.0, key.1));
                }
                let read = if matches!(kind, ShaderKind::Compute | ShaderKind::Pixel) {
                    read_tuavs(&path)
                } else {
                    Err("table UAVs are for compute and pixel programs".to_owned())
                };
                match read {
                    Ok(tuavs) => {
                        files.get_mut(&key).expect("checked above").tuavs = tuavs;
                        Ok(())
                    }
                    Err(why) => {
                        let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                        Err(format!("{why}; the replacement {name} beside it is not used"))
                    }
                }
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for path in interfaces {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".interface")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.interface".to_owned())
            .and_then(|(hash, stage, _)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("an interface with no usable {}.{}.dxil beside it", key.0, key.1));
                }
                let interface = read_interface(&path).inspect_err(|_| {
                    if bundled {
                        files.remove(&key);
                    }
                })?;
                files.get_mut(&key).expect("checked above").interface = Some(interface);
                Ok(())
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement interface refused: {why}");
        }
    }
    files.retain(|_, file| {
        let Err(why) = file.validate_sidecars(bundled) else {
            return true;
        };
        refused += 1;
        tracing::warn!(
            file = %file.path.display(),
            "shader replacement refused: {why}; using the translation (restore shader-replace from the matching build)"
        );
        false
    });
    attach_variants(dir, &mut files, &mut refused);
    REFUSED.fetch_add(refused, Relaxed);
    tracing::info!(
        folder = %dir.display(),
        usable = files.len(),
        with_structure_views = files.values().filter(|f| !f.views.is_empty()).count(),
        with_interface = files.values().filter(|f| f.interface.is_some()).count(),
        refused,
        "shader replacements: folder read"
    );
    if let Some(why) = nothing_usable(files.len(), &names) {
        tracing::warn!(folder = %dir.display(), "shader replacements: {why}");
    }
    Ok(files)
}

fn load_variant(path: &Path, base: &File, label: &str, refused: &mut u64) -> Option<File> {
    if !path.is_file() {
        return None;
    }
    match load(path) {
        Ok((_, mut variant)) => {
            variant.views.clone_from(&base.views);
            variant.interface.clone_from(&base.interface);
            variant.heap = base.heap;
            variant.cbvs.clone_from(&base.cbvs);
            variant.srvs.clone_from(&base.srvs);
            variant.srv_shift_dword = base.srv_shift_dword;
            variant.tsrvs.clone_from(&base.tsrvs);
            variant.tsrv_shift_dword = base.tsrv_shift_dword;
            variant.tuavs.clone_from(&base.tuavs);
            Some(variant)
        }
        Err(why) => {
            *refused += 1;
            tracing::warn!(file = %path.display(), "{label} shader replacement refused: {why}");
            None
        }
    }
}

fn compact(
    files: HashMap<(String, &'static str), File>,
) -> HashMap<(ReplacementHash, &'static str), File> {
    files
        .into_iter()
        .map(|((hash, stage), file)| {
            let hash =
                ReplacementHash::parse(&hash).expect("key() validated the replacement hash");
            ((hash, stage), file)
        })
        .collect()
}

/// A variant inherits the portable file's interface and structure views.
/// Only installed replacements qualify, so removing one also removes its variant.
fn attach_variants(dir: &Path, files: &mut HashMap<(String, &'static str), File>, refused: &mut u64) {
    for file in files.values_mut() {
        let fname = file
            .path
            .file_name()
            .expect("loaded from the folder")
            .to_owned();
        file.wide = load_variant(&dir.join("heap-2097152").join(&fname), file, "wide", refused).map(Box::new);
        if let Some(mut od) = load_variant(&dir.join("nvidia-od").join(&fname), file, "-Od", refused) {
            od.wide = load_variant(
                &dir.join("nvidia-od").join("heap-2097152").join(&fname),
                file,
                "-Od wide",
                refused,
            )
            .map(Box::new);
            file.od = Some(Box::new(od));
        }
    }
}

/// The file names of `paths` (those that are not valid Unicode left out).
fn file_names(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().filter_map(|p| p.file_name()?.to_str().map(str::to_owned)).collect()
}

/// Whether `name` is an HLSL source, by its extension in any case.
fn is_hlsl(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case("hlsl"))
}

/// Why a folder that gave no usable replacement deserves a warning: every
/// program then runs as translated, and the ray tracing programs among them
/// (the distant shadow traces, the shadow rays, the VBuffer trace) walk the
/// console's own structures, which nothing builds under host ray tracing, so
/// their effects silently miss (`rt::walks_unbuilt`). The usual cause is
/// naming the HLSL sources (`shaders\replace`) in place of the compiled
/// folder the build writes (`target\shader-replace`). `None` when something
/// is usable.
fn nothing_usable(usable: usize, names: &[String]) -> Option<String> {
    if usable > 0 {
        return None;
    }
    let sources = names.iter().filter(|n| is_hlsl(n)).count();
    Some(if sources > 0 {
        format!(
            "no usable replacement: the folder holds {sources} HLSL sources (.hlsl), not compiled .dxil files; \
             name the compiled folder the build writes (target\\shader-replace, or bin\\shader-replace in the \
             package). Without them ray traced shadows and reflections are missing"
        )
    } else {
        "no usable replacement in the folder: every program runs as translated, and ray traced shadows and \
         reflections are missing (REVIVE_SHADER_REPLACE=0 is the way to run without them on purpose)"
            .to_owned()
    })
}

#[cfg(test)]
#[test]
fn a_folder_of_sources_or_of_nothing_is_warned_about_and_a_usable_one_is_not() {
    let names = |list: &[&str]| list.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    let sources = names(&["002e93a6cc2aa355.compute.hlsl", "002e93a6cc2aa355.compute.views"]);
    assert!(nothing_usable(0, &sources).is_some_and(|w| w.contains("1 HLSL sources") && w.contains("target\\shader-replace")));
    assert!(nothing_usable(0, &names(&[])).is_some_and(|w| w.contains("no usable replacement in the folder")));
    assert_eq!(nothing_usable(85, &sources), None);
    // Any case of the extension.
    assert!(nothing_usable(0, &names(&["002E93A6CC2AA355.COMPUTE.HLSL"])).is_some_and(|w| w.contains("1 HLSL sources")));
}

#[cfg(test)]
#[test]
fn a_folder_of_hlsl_sources_reads_as_nothing_usable_and_its_names_give_the_hint() {
    let dir = std::env::temp_dir().join(format!("vx-shader-replace-sources-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["002e93a6cc2aa355.compute.hlsl", "02737aba304c298a.compute.HLSL", "002e93a6cc2aa355.compute.views"] {
        std::fs::write(dir.join(name), b"// source, not a container").unwrap();
    }
    let files = read(&dir, false).expect("a readable folder");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
    paths.sort();
    let warning = nothing_usable(files.len(), &file_names(&paths));
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(files.is_empty());
    assert!(warning.is_some_and(|w| w.contains("2 HLSL sources") && w.contains("target\\shader-replace")));
}

#[cfg(test)]
#[test]
fn the_build_kind_marker_is_read_and_is_not_taken_for_a_replacement() {
    assert!(compiled_out(Some("release")));
    assert!(compiled_out(Some("release\r\n")), "as a Windows editor may leave it");
    assert!(!compiled_out(Some("diagnostics")));
    assert!(!compiled_out(Some("")));
    assert!(!compiled_out(None), "no marker: a folder from before, whose replacements count");

    let dir = std::env::temp_dir().join(format!("vx-shader-replace-marker-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(COUNTS_MARKER), b"release").unwrap();
    let files = read(&dir, false).expect("a readable folder");
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(files.is_empty());
    assert!(counters_compiled_out(), "the diagnostics report says the counters are missing");
}

/// The (hash, stage name, stage) a file of the folder is for, by its name:
/// `<16 lower-case hex digits>.<stage><suffix>`.
fn key(name: &str, suffix: &str) -> Option<(String, &'static str, ShaderKind)> {
    name.strip_suffix(suffix)
        .and_then(|stem| stem.split_once('.'))
        .filter(|(hash, _)| ReplacementHash::parse(hash).is_some())
        .and_then(|(hash, stage)| STAGES.iter().find(|s| s.0 == stage).map(|s| (hash.to_owned(), s.0, s.1)))
}

/// The structure views a `.views` file declares: one per line, `<k> <root
/// parameter> <dword>` (decimal; `#` begins a comment), `k` below
/// `RTAS_VIEWS` and each at most once, the dword a multiple of 8 (a view
/// descriptor is 32 bytes), optionally followed by the word `positions`
/// ([`View`]); and a line `heap` for a replacement that also picks
/// structures from the view heap. Whether it has that line.
fn views(path: &Path) -> Result<(Vec<View>, bool), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut views: Vec<View> = Vec::new();
    let mut heap = false;
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line == "heap" {
            heap = true;
            continue;
        }
        let bad =
            |what: &str| format!("line {}: {what} (a line is `<k> <root parameter> <dword>` [positions])", n + 1);
        let mut words: Vec<&str> = line.split_whitespace().collect();
        let positions = words.len() == 4 && words[3] == "positions";
        if positions {
            words.pop();
        }
        let words: Vec<u32> = words
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| bad("not three decimal numbers"))?;
        let &[k, slot, dword] = words.as_slice() else {
            return Err(bad("not three numbers"));
        };
        if k >= u32::from(RTAS_VIEWS) {
            return Err(bad(&format!("structure view {k}: there are {RTAS_VIEWS} (t{SLOT_RTAS}..)")));
        }
        let slot = u8::try_from(slot).map_err(|_| bad(&format!("root parameter {slot}")))?;
        if dword % 8 != 0 {
            return Err(bad(&format!("dword {dword} is not the start of a descriptor (a multiple of 8)")));
        }
        if views.iter().any(|v| u32::from(v.k) == k) {
            return Err(bad(&format!("structure view {k} declared twice")));
        }
        views.push(View { k: k as u8, slot, dword, positions });
    }
    if views.is_empty() {
        return Err("it declares no structure view".to_owned());
    }
    Ok((views, heap))
}

/// Native root CBVs a `.cbvs` sidecar declares: one per line,
/// `<b_reg> <table_root_slot> <entry_index>` (decimal; `#` begins a comment),
/// `b_reg >= PROMOTED_CBV_BASE` and each at most once.
fn read_cbvs(path: &Path) -> Result<Vec<(u8, u8, u32)>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    cbvs_of(&text)
}

fn cbvs_of(text: &str) -> Result<Vec<(u8, u8, u32)>, String> {
    let mut out: Vec<(u8, u8, u32)> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what} (expected `<b_reg> <table_slot> <entry>`)", n + 1);
        let words: Vec<u32> = line
            .split_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| bad("not three decimal numbers"))?;
        let &[b_reg, slot, entry] = words.as_slice() else {
            return Err(bad("not three numbers"));
        };
        let b_reg = u8::try_from(b_reg)
            .ok()
            .filter(|&r| r >= vx_shader::emit::PROMOTED_CBV_BASE)
            .ok_or_else(|| bad("b_reg out of promoted CBV range"))?;
        let slot = u8::try_from(slot).map_err(|_| bad("root parameter slot out of range"))?;
        if out.iter().any(|&(r, _, _)| r == b_reg) {
            return Err(bad(&format!("root CBV b{b_reg} declared twice")));
        }
        out.push((b_reg, slot, entry));
    }
    if out.is_empty() {
        return Err("it declares no root CBV".to_owned());
    }
    Ok(out)
}

/// Native root SRVs a `.srvs` sidecar declares:
/// - `shift <user_data_dword>` (required once; holds packed 2-bit 4-byte biases);
/// - `<t_reg> <table_root_slot> <entry_index> <max_bytes>` (decimal; `#` begins a comment),
///   `t_reg` in `PROMOTED_SRV_BASE..PROMOTED_SRV_BASE + 16`, `max_bytes` in `16..=65536`.
fn read_srvs(path: &Path) -> Result<(u32, Vec<(u8, u8, u32, u32)>), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    srvs_of(&text)
}

fn srvs_of(text: &str) -> Result<(u32, Vec<(u8, u8, u32, u32)>), String> {
    let mut shift_dword: Option<u32> = None;
    let mut out: Vec<(u8, u8, u32, u32)> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| {
            format!(
                "line {}: {what} (expected `shift <dword>` or `<t_reg> <table_slot> <entry> <max_bytes>`)",
                n + 1
            )
        };
        let parts: Vec<&str> = line.split_whitespace().collect();
        if let ["shift", dw] = parts.as_slice() {
            let dw: u32 = dw.parse().map_err(|_| bad("shift dword not a decimal number"))?;
            if dw >= 32 {
                return Err(bad("shift dword out of range (< 32)"));
            }
            if shift_dword.replace(dw).is_some() {
                return Err(bad("shift dword declared twice"));
            }
            continue;
        }
        let words: Vec<u32> = parts
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| bad("not four decimal numbers"))?;
        let &[t_reg, slot, entry, max_bytes] = words.as_slice() else {
            return Err(bad("not four numbers"));
        };
        let t_reg = u8::try_from(t_reg)
            .ok()
            .filter(|&r| {
                (vx_shader::emit::PROMOTED_SRV_BASE..vx_shader::emit::PROMOTED_SRV_BASE + 16).contains(&r)
                    && r < vx_shader::emit::sites::SLOT_RTAS
            })
            .ok_or_else(|| bad("t_reg out of promoted SRV range"))?;
        let slot = u8::try_from(slot).map_err(|_| bad("root parameter slot out of range"))?;
        if !(16..=0x1_0000).contains(&max_bytes) {
            return Err(bad("max_bytes out of range (16..=65536)"));
        }
        if out.iter().any(|&(r, _, _, _)| r == t_reg) {
            return Err(bad(&format!("root SRV t{t_reg} declared twice")));
        }
        out.push((t_reg, slot, entry, max_bytes));
    }
    if out.is_empty() {
        return Err("it declares no root SRV".to_owned());
    }
    let Some(shift) = shift_dword else {
        return Err("missing `shift <dword>` line".to_owned());
    };
    Ok((shift, out))
}

/// Tier-3 1-DWORD descriptor-table SRVs a `.tsrvs` sidecar declares (`space2`).
fn read_tsrvs(path: &Path) -> Result<(Option<u32>, Vec<(u8, u8, u32, u8)>), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    tsrvs_of(&text)
}

fn tsrvs_of(text: &str) -> Result<(Option<u32>, Vec<(u8, u8, u32, u8)>), String> {
    let mut shift_dword: Option<u32> = None;
    let mut out: Vec<(u8, u8, u32, u8)> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| {
            format!(
                "line {}: {what} (expected `shift <dword>` or `<t_reg> <table_slot> <entry> <shape>`)",
                n + 1
            )
        };
        let parts: Vec<&str> = line.split_whitespace().collect();
        if let ["shift", dw] = parts.as_slice() {
            let dw: u32 = dw.parse().map_err(|_| bad("shift dword not a decimal number"))?;
            if dw >= 32 {
                return Err(bad("shift dword out of range (< 32)"));
            }
            if shift_dword.replace(dw).is_some() {
                return Err(bad("shift dword declared twice"));
            }
            continue;
        }
        let &[t_s, slot_s, entry_s, shape_s] = parts.as_slice() else {
            return Err(bad("expected four tokens"));
        };
        let t_reg: u8 = t_s.parse().map_err(|_| bad("t_reg out of range"))?;
        let slot: u8 = slot_s.parse().map_err(|_| bad("root parameter slot out of range"))?;
        let entry: u32 = entry_s.parse().map_err(|_| bad("entry index out of range"))?;
        let shape: u8 = match shape_s {
            "raw" => 11,
            "buf" => 10,
            "bufu" => 10 | 0x80,
            "tex1d" => 1,
            "tex1du" => 1 | 0x80,
            "tex2d" => 2,
            "tex2du" => 2 | 0x80,
            "tex3d" => 4,
            "tex3du" => 4 | 0x80,
            "texcube" => 5,
            "tex1darray" => 6,
            "tex2darray" => 7,
            "tex2darrayu" => 7 | 0x80,
            _ => return Err(bad("unknown SRV shape")),
        };
        if shape == 11 && t_reg >= 16 {
            return Err(bad("raw table SRV t_reg must be < 16"));
        }
        if out.iter().any(|&(r, _, _, _)| r == t_reg) {
            return Err(bad(&format!("table SRV t{t_reg} space2 declared twice")));
        }
        out.push((t_reg, slot, entry, shape));
    }
    if out.is_empty() {
        return Err("it declares no table SRV".to_owned());
    }
    Ok((shift_dword, out))
}

const MOST_TABLE_UAVS: usize = 16;

/// 1-DWORD descriptor-table typed UAVs a `.tuavs` sidecar declares (`space2`).
fn read_tuavs(path: &Path) -> Result<Vec<(u8, u8, u32, u8)>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    tuavs_of(&text)
}

fn tuavs_of(text: &str) -> Result<Vec<(u8, u8, u32, u8)>, String> {
    let mut out: Vec<(u8, u8, u32, u8)> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what} (expected `<u_reg> <table_slot> <entry> <shape>`)", n + 1);
        let parts: Vec<&str> = line.split_whitespace().collect();
        let &[u_s, slot_s, entry_s, shape_s] = parts.as_slice() else {
            return Err(bad("expected four tokens"));
        };
        let u_reg: u8 = u_s.parse().map_err(|_| bad("u_reg out of range"))?;
        let slot: u8 = slot_s.parse().map_err(|_| bad("root parameter slot out of range"))?;
        let entry: u32 = entry_s.parse().map_err(|_| bad("entry index out of range"))?;
        let shape: u8 = match shape_s {
            "buf" => 10,
            "tex1d" => 1,
            "tex1du" => 1 | 0x80,
            "tex2d" => 2,
            "tex2du" => 2 | 0x80,
            "tex3d" => 4,
            "tex3du" => 4 | 0x80,
            "tex1darray" => 6,
            "tex2darray" => 7,
            "tex2darrayu" => 7 | 0x80,
            _ => return Err(bad("unknown UAV shape")),
        };
        if out.iter().any(|&(r, _, _, _)| r == u_reg) {
            return Err(bad(&format!("table UAV u{u_reg} space2 declared twice")));
        }
        out.push((u_reg, slot, entry, shape));
    }
    if out.is_empty() {
        return Err("it declares no table UAV".to_owned());
    }
    if out.len() > MOST_TABLE_UAVS {
        return Err(format!("it declares {} table UAVs, more than {MOST_TABLE_UAVS}", out.len()));
    }
    Ok(out)
}

/// What an `.interface` file declares ([`Interface`]).
fn read_interface(path: &Path) -> Result<Interface, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut f = Interface::default();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what}", n + 1);
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["user", index, "group-base"] => {
                let index = index.parse().map_err(|_| bad("not a decimal user-data dword"))?;
                if f.group_base.replace(index).is_some() {
                    return Err(bad("the group base declared twice"));
                }
            }
            ["strides"] => f.strides = true,
            ["sampler", at, w @ ..] if (4..=5).contains(&w.len()) => {
                let at: usize = at.parse().map_err(|_| bad("not a decimal sampler number"))?;
                if at != f.samplers.len() {
                    return Err(bad(&format!("sampler {at} where s{} comes next", f.samplers.len())));
                }
                let compare = match w.get(4) {
                    None => false,
                    Some(&"compare") => true,
                    Some(_) => return Err(bad("the word after the sampler's four is not `compare`")),
                };
                let mut words = [0u32; 4];
                for (k, word) in w[..4].iter().enumerate() {
                    words[k] = u32::from_str_radix(word.trim_start_matches("0x"), 16)
                        .map_err(|_| bad("a sampler word that is not hex"))?;
                }
                f.samplers.push((words, compare));
            }
            _ => {
                return Err(bad(
                    "not `user <index> group-base`, `strides` or `sampler <n> <four hex words> [compare]`",
                ));
            }
        }
    }
    Ok(f)
}

/// A file of the folder: its key (hash, stage) and contents, or why it is
/// refused.
fn load(path: &Path) -> Result<((String, &'static str), File), String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let Some((hash, stage, kind)) = key(name, ".dxil") else {
        return Err(
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.dxil (or .views, a declaration)".to_owned()
        );
    };
    let bytes = std::fs::read(path).map_err(|e| format!("unreadable: {e}"))?;
    Ok(((hash, stage), from_bytes(path.to_owned(), bytes, stage, kind)?))
}

/// The container `bytes` of a program of `stage` as a usable file under the
/// name `path`, or why it is refused: what [`load`] makes of a file of the
/// folder, and `pack` of an entry of the shader pack.
fn from_bytes(path: PathBuf, mut bytes: Vec<u8>, stage: &str, kind: ShaderKind) -> Result<File, String> {
    let c = Container::parse(&bytes).map_err(|e| format!("its container does not parse ({e})"))?;
    if c.size != bytes.len() {
        return Err(format!("{} bytes, its container {}", bytes.len(), c.size));
    }
    let part = c.part(FourCC::DXIL).ok_or("a container without a DXIL part")?;
    let program = DxilProgram::parse(part.data).map_err(|e| format!("its DXIL part does not parse: {e}"))?;
    if program.kind != kind {
        return Err(format!("a {:?} program, named {stage}", program.kind));
    }
    if c.part(FourCC::RTS0).is_some() {
        return Err("it has a root signature of its own (RTS0); the host's is made from the translation".to_owned());
    }
    let bindings = bindings(&c)?;
    let digest = vx_shader::emit::container_digest(&bytes);
    let digest_set = bytes[4..20] != digest;
    if digest_set {
        bytes[4..20].copy_from_slice(&digest);
    }
    Ok(File {
        path,
        bytes,
        digest_set,
        bindings,
        views: Vec::new(),
        heap: false,
        cbvs: Vec::new(),
        srvs: Vec::new(),
        srv_shift_dword: None,
        tsrvs: Vec::new(),
        tsrv_shift_dword: None,
        tuavs: Vec::new(),
        interface: None,
        wide: None,
        od: None,
        fused: OnceLock::new(),
    })
}

/// The resources a container binds by register (`PSV0`: the runtime
/// info's size and the info, the resource count, the record size, the
/// records, each starting type, space, lower and upper register, from
/// version 1 (24-byte records) then the resource kind and flags).
fn bindings(c: &Container) -> Result<Vec<Binding>, String> {
    let psv = c.part(FourCC::PSV0).ok_or("no PSV0 part: its bindings cannot be checked")?.data;
    let word = |at: usize| {
        psv.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
            .ok_or_else(|| "a PSV0 part cut short".to_owned())
    };
    let info = word(0)? as usize;
    let count = word(4 + info)? as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let stride = word(8 + info)? as usize;
    if stride < 16 {
        return Err(format!("PSV0 resource records of {stride} bytes"));
    }
    (0..count)
        .map(|i| {
            let at = 12 + info + i * stride;
            Ok(Binding {
                kind: word(at)?,
                space: word(at + 4)?,
                lower: word(at + 8)?,
                upper: word(at + 12)?,
                resource_kind: if stride >= 24 { Some(word(at + 16)?) } else { None },
            })
        })
        .collect()
}

/// Whether the host's root signature declares register `register` of
/// binding `b`'s kind for a stage translated as `host`
/// (`pipeline::host::HostPipeline::new`): user data as root constants at
/// `b0 space0`, root views at `b/t/u<root parameter> space1` (SRVs and UAVs
/// are raw views or, the layer's own, root descriptors), immediate samplers
/// at `s<n> space0`. A structure binds only at a host structure's slot
/// (`t<SLOT_RTAS + k>`), and nothing else does.
fn declared(host: &HostShader, b: &Binding, register: u32) -> bool {
    let root = |slots: &[u8]| b.space == ROOT_CBV_SPACE && u8::try_from(register).is_ok_and(|r| slots.contains(&r));
    let table = |entries: &[(u8, u8, u32, u8)]| {
        b.space == vx_shader::emit::PROMOTED_TABLE_SRV_SPACE
            && u8::try_from(register).is_ok_and(|r| {
                entries.iter().any(|&(tr, _, _, sh)| tr == r && b.matches_shape(sh))
            })
    };
    match b.kind {
        2 => {
            (b.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0) || root(&host.root_cbvs)
        }
        3 => table(&host.promoted_table_srvs),
        4 => {
            (root(&host.root_srvs) && u8::try_from(register).is_ok_and(is_rtas_slot) == b.structure())
                || table(&host.promoted_table_srvs)
        }
        // A typed UAV: a promoted table UAV (`.tuavs`), at its register.
        6 => table(&host.promoted_table_uavs),
        7 => root(&host.root_uavs),
        1 => b.space == SAMPLER_SPACE && (register as usize) < host.static_samplers.len(),
        _ => false,
    }
}

/// What the host declares for a stage translated as `host`, for the log.
fn interface(host: &HostShader) -> String {
    let slots = |s: &[u8]| s.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let user = host
        .user_data
        .iter()
        .map(|u| format!("{}:{}/{:?}/{}", u.index, u.slot, u.root, u.dword))
        .collect::<Vec<_>>()
        .join(" ");
    let (structures, raw): (Vec<u8>, Vec<u8>) = host.root_srvs.iter().partition(|&&s| is_rtas_slot(s));
    format!(
        "user data b0 space0 {} dwords [dword:root parameter/type/dword {user}]; root CBVs b space1 [{}]; raw SRVs t \
         space1 [{}]; structures t space1 [{}]; raw UAVs u space1 [{}]; immediate samplers s0..s{} space0",
        host.user_data_dwords(),
        slots(&host.root_cbvs),
        slots(&raw),
        slots(&structures),
        slots(&host.root_uavs),
        host.static_samplers.len() as i64 - 1,
    )
}

/// The declared structure views, for the log: `t<slot>=<root parameter>/<dword>`, and
/// `+positions` for one declared with them.
fn views_text(views: &[View]) -> String {
    if views.is_empty() {
        return "none declared".to_owned();
    }
    let positions = |v: &View| {
        if v.positions {
            format!("+positions(u{},u{})", crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL)
        } else {
            String::new()
        }
    };
    views
        .iter()
        .map(|v| format!("t{}={}/{}{}", SLOT_RTAS + v.k, v.slot, v.dword, positions(v)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a container binds the positions' pool (`u<SLOT_POOL> space1`).
fn reads_positions(file: &File) -> bool {
    file.bindings.iter().any(|b| {
        b.kind == 7 && b.space == ROOT_CBV_SPACE && (b.lower..=b.upper).contains(&u32::from(crate::rt::SLOT_POOL))
    })
}

/// vkd3d-proton's hash of a shader (`vkd3d_shader_hash`, FNV-1 over the
/// bytes): the name of its dumps (`VKD3D_SHADER_DUMP_PATH`).
fn fnv1(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| h.wrapping_mul(0x0000_0100_0000_01b3) ^ u64::from(b))
}

/// `host` with the structure views `views` declared as the translation of a
/// substituted walk declares them (`emit::sites`): root SRV `SLOT_RTAS + k`,
/// and a user-data dword of kind `USER_RTAS + k` naming the view's table and
/// dword, at the first dword after the translation's last (so the root
/// constants, `user_data_dwords`, cover it). A view the translation already
/// declares must be declared at the same place; why not otherwise.
fn with_views(host: &HostShader, views: &[View]) -> Result<HostShader, String> {
    let mut with = host.clone();
    for v in views {
        let root = RootType::Other(USER_RTAS + u32::from(v.k));
        if let Some(u) = host.user_data.iter().find(|u| u.root == root) {
            if (u.slot, u.dword) != (v.slot, v.dword) {
                return Err(format!(
                    "it declares structure view {} at root parameter {} dword {}, the translation at root parameter {} \
                     dword {}",
                    v.k, v.slot, v.dword, u.slot, u.dword
                ));
            }
        } else {
            let index = with.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0);
            with.user_data.push(UserData { index, slot: v.slot, root, dword: v.dword });
        }
        let slot = SLOT_RTAS + v.k;
        if !with.root_srvs.contains(&slot) {
            with.root_srvs.push(slot);
        }
        if v.positions {
            for slot in [crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL, SLOT_RT_COUNTS] {
                if !with.root_uavs.contains(&slot) {
                    with.root_uavs.push(slot);
                }
            }
        }
    }
    Ok(with)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NvidiaShadowPolicy {
    UseO3,
    UseOd,
    SkipByOverride,
    SkipMissingOd,
}

/// DXIL byte-size ceiling below which the refactored structured `-O3`
/// replacement for `191ecaed66eea3b1` (`CS_ShadowRenderTiledCascades`) avoids
/// NVIDIA Blackwell 616-620 `ptxas` OOM (LarpCity #5603). The legacy flat `-O3`
/// DXIL is ~173 KB (~5,182 PHIs) and triggers `ptxas` OOM, whereas the
/// structured `-O3` DXIL is ~41 KB (~269 PHIs) and compiles cleanly in ~244 ms
/// / ~96 MB RAM. Any replacement larger than this ceiling keeps the `-Od` /
/// skip safety fallback.
const STRUCTURED_O3_MAX_BYTES: usize = 80_000;

/// Selects how `191ecaed66eea3b1` (`CS_ShadowRenderTiledCascades`) is loaded:
/// - Only NVIDIA Blackwell (`RTX 50xx`) on `616.00..621.00` triggers `ptxas` OOM
///   (#249/#230/#520/#750) on large flat `-O3` packs (`o3_bytes > STRUCTURED_O3_MAX_BYTES`);
///   those automatically select the `-Od` sidecar (falling back to `SkipMissingOd`
///   if `nvidia-od/` is absent).
/// - Compact structured `-O3` replacements (`o3_bytes <= STRUCTURED_O3_MAX_BYTES`)
///   compile cleanly on Blackwell 616-620 without OOM and are used directly (`UseO3`).
/// - Ada/Ampere/Turing (`#1201`) keep the `-O3` replacement so blocky shadows do not regress.
/// - `REVIVE_NVIDIA_SHADOW_REPLACE` overrides: `1`/`o3`/`on`, `od`, or `0`/`off`/`skip`.
fn nvidia_shadow_policy(
    hash: &str,
    stage: &str,
    env_override: Option<&str>,
    driver_version: Option<u32>,
    is_blackwell: bool,
    has_od: bool,
    o3_bytes: usize,
) -> NvidiaShadowPolicy {
    if stage != "compute" || hash != "191ecaed66eea3b1" {
        return NvidiaShadowPolicy::UseO3;
    }
    match env_override.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "o3" | "on") => return NvidiaShadowPolicy::UseO3,
        Some("od") => {
            return if has_od {
                NvidiaShadowPolicy::UseOd
            } else {
                NvidiaShadowPolicy::UseO3
            };
        }
        Some("0" | "off" | "skip") => return NvidiaShadowPolicy::SkipByOverride,
        _ => {}
    }
    if is_blackwell && driver_version.is_some_and(|v| (61600..62100).contains(&v)) {
        if o3_bytes <= STRUCTURED_O3_MAX_BYTES {
            return NvidiaShadowPolicy::UseO3;
        }
        return if has_od {
            NvidiaShadowPolicy::UseOd
        } else {
            NvidiaShadowPolicy::SkipMissingOd
        };
    }
    NvidiaShadowPolicy::UseO3
}

/// The program whose replacement [`apply`] picks by the host's GPU and driver
/// ([`nvidia_shadow_policy`]), asking for the host device to read them.
const SHADOW: (&str, &str) = ("191ecaed66eea3b1", "compute");

/// Set by [`without_host`].
static NO_HOST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Has [`apply`] pick [`SHADOW`]'s variant as for a host it knows nothing of
/// (the `-O3` one, or what `REVIVE_NVIDIA_SHADOW_REPLACE` asks for) instead of
/// making the host device to read its GPU and driver: for `translate`, before
/// its first program. Making the device tells the translator the host's vendor
/// and widest wave (`vx_shader::emit::set_host_amd`, `set_host_max_wave`), so a
/// batch that made it there translated the programs its workers took before
/// that one for no host and the rest for this one, a split that moved with
/// their timing (`--jobs 8` emitted other bytes from run to run). The layer has
/// its device before any translation and never calls this.
pub fn without_host() {
    NO_HOST.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The host whose GPU and driver [`SHADOW`]'s policy reads: `make`'s, unless
/// [`without_host`] said there is none to make.
fn policy_host<T>(no_host: bool, make: impl FnOnce() -> Option<T>) -> Option<T> {
    if no_host { None } else { make() }
}

/// Puts the replacement for program `hash` of `stage`, if the folder has a
/// usable one, in place of `host`'s code, with the structure views it
/// declares added to the interface. The file's path when it did.
pub fn apply(hash: &str, stage: &str, host: &mut HostShader) -> Option<&'static Path> {
    let base = entry(hash, stage)?;
    let o3_variant = pick_heap_variant(hash, stage, base);
    let od_variant = base.od.as_deref().and_then(|f| pick_heap_variant(hash, stage, f));
    let env = std::env::var("REVIVE_NVIDIA_SHADOW_REPLACE").ok();
    let file = if (hash, stage) == SHADOW {
        let host_info = policy_host(NO_HOST.load(std::sync::atomic::Ordering::Relaxed), crate::host::host);
        let ver = host_info.and_then(|h| h.nvidia_driver_version());
        let blackwell = host_info.is_some_and(|h| h.is_nvidia_blackwell());
        let o3_bytes = o3_variant.map_or(usize::MAX, |f| f.bytes.len());
        match nvidia_shadow_policy(
            hash,
            stage,
            env.as_deref(),
            ver,
            blackwell,
            od_variant.is_some(),
            o3_bytes,
        ) {
            NvidiaShadowPolicy::SkipByOverride => {
                tracing::warn!(hash, "shader replacement skipped by REVIVE_NVIDIA_SHADOW_REPLACE override");
                return None;
            }
            NvidiaShadowPolicy::SkipMissingOd => {
                if let Some(version) = ver {
                    tracing::warn!(
                        hash,
                        driver = format_args!("{}.{:02}", version / 100, version % 100),
                        "shader replacement skipped on NVIDIA Blackwell 616-620 driver (nvidia-od sidecar missing; set REVIVE_NVIDIA_SHADOW_REPLACE=1 to force)"
                    );
                } else {
                    tracing::warn!(hash, "shader replacement skipped (nvidia-od sidecar missing)");
                }
                return None;
            }
            NvidiaShadowPolicy::UseOd => {
                let driver = ver.map_or_else(|| "override".to_owned(), |v| format!("{}.{:02}", v / 100, v % 100));
                tracing::info!(
                    hash,
                    driver = %driver,
                    "shader replacement using -Od variant for 191ecaed66eea3b1 on NVIDIA Blackwell 616-620 driver to avoid compiler OOM (#249) while keeping shadow fixes (#1201/#1215)"
                );
                od_variant?
            }
            NvidiaShadowPolicy::UseO3 => {
                if env
                    .as_deref()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("od"))
                    && od_variant.is_none()
                {
                    tracing::warn!(
                        hash,
                        stage,
                        "REVIVE_NVIDIA_SHADOW_REPLACE=od requested, but nvidia-od variant is missing; falling back to default replacement"
                    );
                } else if blackwell
                    && ver.is_some_and(|v| (61600..62100).contains(&v))
                    && o3_bytes <= STRUCTURED_O3_MAX_BYTES
                {
                    let driver = ver.map_or_else(
                        || "unknown".to_owned(),
                        |v| format!("{}.{:02}", v / 100, v % 100),
                    );
                    tracing::info!(
                        hash,
                        driver = %driver,
                        o3_bytes,
                        max_bytes = STRUCTURED_O3_MAX_BYTES,
                        "shader replacement using compact structured -O3 variant directly on NVIDIA Blackwell 616-620 driver"
                    );
                }
                o3_variant?
            }
        }
    } else {
        o3_variant?
    };
    install(hash, stage, file, host)
}

/// Puts `file`, the build [`apply`] picked for program `hash` of `stage`, in
/// place of `host`'s code, if the host declares everything it binds: the
/// file's path when it did, and one line when it did not. Also what
/// `pack::check` asks before a program's builds go into a shader pack.
fn install<'f>(hash: &str, stage: &str, file: &'f File, host: &mut HostShader) -> Option<&'f Path> {
    let mut with = match with_views(host, &file.views) {
        Ok(with) => with,
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            tracing::warn!(
                hash,
                stage,
                file = %file.path.display(),
                "shader replacement refused: {why}; the translation is used"
            );
            return None;
        }
    };
    // Strip the cached translation's promotions before installing the replacement's
    // own sidecars. Replacements without promotions keep the list-based interface.
    let had_abi_opt = !with.promoted_cbvs.is_empty()
        || !with.promoted_srvs.is_empty()
        || !with.promoted_table_srvs.is_empty()
        || with.packed_shifts;
    if !with.promoted_cbvs.is_empty() {
        with.root_cbvs.retain(|&s| s < vx_shader::emit::PROMOTED_CBV_BASE);
        if !with.root_srvs.contains(&vx_shader::emit::SLOT_TABLES) {
            with.root_srvs.push(vx_shader::emit::SLOT_TABLES);
        }
        with.promoted_cbvs.clear();
    }
    if !with.promoted_srvs.is_empty() || !with.promoted_table_srvs.is_empty() {
        with.root_srvs.retain(|&s| {
            !(vx_shader::emit::PROMOTED_SRV_BASE..vx_shader::emit::sites::SLOT_RTAS).contains(&s)
        });
        with.user_data
            .retain(|u| u.root != RootType::Other(vx_shader::emit::USER_PROMOTED_SRV_SHIFTS));
        if !with.root_srvs.contains(&vx_shader::emit::SLOT_TABLES) {
            with.root_srvs.push(vx_shader::emit::SLOT_TABLES);
        }
        with.promoted_srvs.clear();
        with.promoted_table_srvs.clear();
    }
    with.promoted_bundle = 0;
    with.promoted_samplers.clear();
    with.promoted_table_uavs.clear();
    if had_abi_opt {
        with.packed_shifts = false;
        if with.root_srvs.contains(&vx_shader::emit::SLOT_TABLES)
            && !with.root_srvs.contains(&vx_shader::emit::SLOT_SHIFTS)
        {
            with.root_srvs.push(vx_shader::emit::SLOT_SHIFTS);
        }
    }
    let binds_shifts = file.bindings.iter().any(|b| {
        b.kind == 4
            && b.space == ROOT_CBV_SPACE
            && (b.lower..=b.upper).contains(&u32::from(vx_shader::emit::SLOT_SHIFTS))
    });
    if !binds_shifts {
        with.root_srvs.retain(|&s| s != vx_shader::emit::SLOT_SHIFTS);
    }
    let binds_tables = file.bindings.iter().any(|b| {
        b.kind == 4
            && b.space == ROOT_CBV_SPACE
            && (b.lower..=b.upper).contains(&u32::from(vx_shader::emit::SLOT_TABLES))
    });
    if !binds_tables {
        with.root_srvs.retain(|&s| s != vx_shader::emit::SLOT_TABLES);
    }
    for &(b_reg, table_slot, entry) in &file.cbvs {
        if !with.root_cbvs.contains(&b_reg) {
            with.root_cbvs.push(b_reg);
        }
        with.promoted_cbvs.push((b_reg, table_slot, entry));
    }
    if (hash, stage) == ("60aa3af524b8e3d4", "pixel") && !binds_shifts {
        lighting_layout(&mut with, &file.tsrvs);
    }
    let needs_raw_shift = !file.srvs.is_empty() || file.tsrvs.iter().any(|&(_, _, _, sh)| sh == 11);
    if needs_raw_shift {
        let Some(shift_dw) = file.srv_shift_dword.or(file.tsrv_shift_dword) else {
            REFUSED.fetch_add(1, Relaxed);
            return None;
        };
        if with.user_data.iter().any(|u| u.index == shift_dw) {
            REFUSED.fetch_add(1, Relaxed);
            tracing::warn!(
                hash,
                stage,
                file = %file.path.display(),
                shift_dw,
                "shader replacement refused: .srvs/.tsrvs shift dword {shift_dw} collides with existing user_data; the translation is used"
            );
            return None;
        }
        with.user_data.push(UserData {
            index: shift_dw,
            slot: 0,
            root: RootType::Other(vx_shader::emit::USER_PROMOTED_SRV_SHIFTS),
            dword: 0,
        });
    }
    for &(t_reg, table_slot, entry, max_bytes) in &file.srvs {
        if !with.root_srvs.contains(&t_reg) {
            with.root_srvs.push(t_reg);
        }
        with.promoted_srvs.push((t_reg, table_slot, entry, max_bytes));
    }
    for &(t_reg, table_slot, entry, shape) in &file.tsrvs {
        with.promoted_table_srvs.push((t_reg, table_slot, entry, shape));
    }
    with.promoted_table_uavs.extend_from_slice(&file.tuavs);
    if !binds_tables && !binds_shifts {
        fit_pixel_sidecar_tables(&mut with);
    }
    if layered_gbuffer(hash, stage) && with.root_dwords() > vx_shader::emit::stage_root_cap(with.stage) {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(hash, stage, "shader replacement refused: pixel bindings exceed the stage root budget");
        return None;
    }
    let undeclared = file.bindings.iter().find(|b| {
        let unbounded = b.upper < b.lower || b.upper - b.lower >= 256;
        unbounded || (b.lower..=b.upper).any(|r| !declared(&with, b, r))
    });
    if let Some(b) = undeclared {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement refused: it binds {b}, which the host does not declare for this program (it \
             declares: {}); the translation is used",
            interface(&with)
        );
        return None;
    }
    let (dxil_bytes, precise_stripped) = if radeon_fused_stage(stage) && radeon_fused_enabled() {
        static FUSED_SAID: std::sync::Once = std::sync::Once::new();
        FUSED_SAID.call_once(|| {
            tracing::info!(
                override_env = ?radeon_fused_override(),
                host_is_amd = vx_shader::emit::host_is_amd(),
                "shader replacements: stripping !dx.precise metadata from compute/pixel replacements \
                 for Radeon fused FMA ({RADEON_FUSED_SWITCH}=0 disables)"
            );
        });
        file.fused_bytes()
    } else {
        (file.bytes.as_slice(), 0)
    };
    *host = with;
    host.dxil = dxil_bytes.to_vec();
    // The replacement's own code says how it reads its views: no place is
    // shown an unsigned twin for it (`crate::halves`).
    host.half_views.clear();
    host.half_accesses = 0;
    // And it takes every entry of its tables as a view's slot alone: none
    // is named by its bytes' place for it
    // (`vx_shader::emit::BYTES_IN_HEAP`).
    host.slot_views = host
        .user_data
        .iter()
        .filter(|u| u.root == RootType::Table)
        .map(|u| (u.slot, vx_shader::emit::EVERY_ENTRY))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    // (nor are the translation's meetings its)
    host.lds_meetings = [0; 2];
    REPLACED.fetch_add(1, Relaxed);
    if file.heap {
        let mut heap = HEAP.lock().unwrap_or_else(|e| e.into_inner());
        let hash = ReplacementHash::parse(hash).expect("entry validated the replacement hash");
        if !heap.contains(&hash) {
            heap.push(hash);
        }
    }
    tracing::info!(
        hash,
        stage,
        file = %file.path.display(),
        size = dxil_bytes.len(),
        blake3 = %&blake3::hash(dxil_bytes).to_hex()[..16],
        vkd3d_hash = format_args!("{:016x}", fnv1(dxil_bytes)),
        digest = if file.digest_set { "set (the file's did not match)" } else { "kept" },
        precise_stripped,
        structure_views = %views_text(&file.views),
        heap_structures = file.heap,
        positions = if reads_positions(file) { "read" } else { "not read" },
        interface = %interface(host),
        "shader replaced"
    );
    Some(&file.path)
}

/// Program `hash` of `stage` does not translate: said if the folder has a
/// replacement for it, which then is not used.
pub fn untranslated(hash: &str, stage: &str) {
    let Some(file) = file(hash, stage) else {
        return;
    };
    if file.interface.is_some() {
        // Its interface from the layout was refused: said there.
        return;
    }
    UNTRANSLATED.fetch_add(1, Relaxed);
    tracing::warn!(
        hash,
        stage,
        file = %file.path.display(),
        "shader replacement not used: the program does not translate, and its binding interface comes from the \
         translation"
    );
}

/// For program `hash` of `stage`, which does not translate, the interface
/// its replacement's `.interface` file asks for, if the folder has both: what
/// [`apply`] then puts the replacement in. Made from the console layout
/// `native`, as the translation binds the same parameters:
/// - user data for each `Constants` and `Table` parameter: dword `d` of the
///   parameter at index `user_data + d` (a parameter's ranges share it);
/// - the table lists `t<SLOT_TABLES>` when a table holds views;
/// - root descriptors (`Descriptor` parameters) as root views `b`, `t` or
///   `u<root parameter> space1` by the kind the used-resource list gives (a
///   root UAV gets no bias dword: the replacement reads it from its start);
/// - what the file adds ([`Interface`]).
///
/// A program with a spilled user-data table is refused (its parameters'
/// dwords are not where the layout says), as is a layout parameter of another
/// kind.
pub fn without_translation(hash: &str, stage: &str, native: &NativeProgram) -> Option<HostShader> {
    let file = file(hash, stage)?;
    let f = file.interface.as_ref()?;
    let refuse = |why: String| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(hash, stage, file = %file.path.display(), "shader replacement refused: {why}");
        None
    };
    if vx_shader::spill::is_spilled(native) {
        return refuse("the program does not translate and has a spilled user-data table".to_owned());
    }
    let mut host = HostShader {
        stage: native.stage,
        dxil: Vec::new(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0; 2],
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
    };
    for p in &native.layout {
        match p.root {
            RootType::Constants | RootType::Table => {
                for dword in 0..p.sgprs.max(1) {
                    let index = u32::from(p.user_data) + dword;
                    if !host.user_data.iter().any(|u| u.index == index) {
                        host.user_data.push(UserData { index, slot: p.slot, root: p.root, dword });
                    }
                }
            }
            RootType::Descriptor => {
                let kinds: Vec<ResourceType> =
                    native.used.iter().filter(|u| u.slot == p.slot && u.root == p.root).map(|u| u.kind).collect();
                let list = match kinds.first() {
                    Some(ResourceType::Cbv) => &mut host.root_cbvs,
                    Some(ResourceType::Srv) => &mut host.root_srvs,
                    Some(ResourceType::Uav) => &mut host.root_uavs,
                    _ => return refuse(format!("root descriptor parameter {} is read as {kinds:?}", p.slot)),
                };
                if !list.contains(&p.slot) {
                    list.push(p.slot);
                }
            }
            RootType::ImmediateSampler | RootType::ResourceHeap | RootType::SamplerHeap => {}
            RootType::Other(n) => return refuse(format!("a layout parameter of kind {n}")),
        }
    }
    let views_in_tables =
        native.used.iter().any(|u| u.root == RootType::Table && !matches!(u.kind, ResourceType::Sampler));
    if views_in_tables {
        host.root_srvs.push(SLOT_TABLES);
    }
    if f.strides {
        host.root_srvs.push(SLOT_STRIDES);
    }
    // The bytes each raw buffer view of the heap begins early by, as the
    // translation binds them for a program that reads views from tables or
    // the heap.
    if views_in_tables || f.strides {
        host.root_srvs.push(SLOT_SHIFTS);
    }
    if let Some(index) = f.group_base {
        if host.user_data.iter().any(|u| u.index == index) {
            return refuse(format!("user-data dword {index} is the layout's and the group base's"));
        }
        host.user_data.push(UserData { index, slot: 0, root: RootType::Other(USER_GROUP_BASE), dword: 0 });
    }
    for &(words, compare) in &f.samplers {
        let s = StaticSampler::from_words_for(words, compare);
        host.samplers.push(words);
        host.static_samplers.push(s);
    }
    host.user_data.sort_by_key(|u| u.index);
    WITHOUT.fetch_add(1, Relaxed);
    tracing::debug!(
        hash,
        stage,
        file = %file.path.display(),
        interface = %interface(&host),
        "shader replacement: the program does not translate, the replacement's interface is made from the console \
         layout and its .interface file"
    );
    Some(host)
}

/// Whether the replacement in use for program `hash` picks structures from
/// the view heap (its `.views` file's `heap` line).
pub fn heap_structures(hash: &str) -> bool {
    ReplacementHash::parse(hash).is_some_and(|hash| {
        HEAP.lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&hash)
    })
}

/// Programs replaced, files refused and files for programs that do not
/// translate (and have no interface of their own), since the start.
pub fn counts() -> [u64; 3] {
    [REPLACED.load(Relaxed), REFUSED.load(Relaxed), UNTRANSLATED.load(Relaxed)]
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let [replaced, refused, untranslated] = counts();
    let without_translation = WITHOUT.load(Relaxed);
    let fused_files = FUSED_FILES.load(Relaxed);
    let fused_marks = FUSED_MARKS.load(Relaxed);
    tracing::debug!(
        replaced,
        without_translation,
        refused,
        untranslated,
        fused_files,
        fused_marks,
        "shader replacements since the start: programs replaced, of which without a translation (an interface \
         from the layout), files refused (when the folder was read or at the program's first use), files for \
         programs that do not translate"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_folder_is_looked_for_beside_the_exe_then_in_both_build_tree_layouts() {
        use std::path::Path;
        let repo = Path::new("repo");
        let target = repo.join("target");
        // `cargo build --release -p victory`: target\release\revive-runtime.exe, and build.rs
        // writes target\shader-replace, one level up.
        let plain = target.join("release");
        assert_eq!(
            super::candidates(&plain),
            vec![
                plain.join("shader-replace"),
                target.join("shader-replace"),
                repo.join("shader-replace"),
            ]
        );
        // `--target x86_64-pc-windows-msvc`: target\<target>\release\revive-runtime.exe,
        // two levels up, as before, and not target\<target>\shader-replace,
        // which the build never writes.
        let explicit = target.join("x86_64-pc-windows-msvc").join("release");
        assert_eq!(super::candidates(&explicit), vec![explicit.join("shader-replace"), target.join("shader-replace")]);
    }

    #[test]
    fn a_stale_target_triple_shader_replace_does_not_win_over_the_build_output() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let repo = std::env::temp_dir().join(format!("vx-shader-replace-order-{}-{unique}", std::process::id()));
        let triple = repo.join("target").join("x86_64-pc-windows-msvc");
        let built = repo.join("target").join("shader-replace");
        std::fs::create_dir_all(triple.join("shader-replace")).unwrap();
        std::fs::create_dir_all(triple.join("release")).unwrap();
        std::fs::create_dir_all(&built).unwrap();
        let found = super::first_folder(&super::candidates(&triple.join("release")));
        std::fs::remove_dir_all(&repo).unwrap();
        assert_eq!(found, Some(built));
    }

    #[test]
    fn replacement_hash_uses_inline_u64_and_preserves_filename_format() {
        assert_eq!(
            std::mem::size_of::<super::ReplacementHash>(),
            std::mem::size_of::<u64>()
        );
        let hash = super::ReplacementHash::parse("191ecaed66eea3b1").unwrap();
        assert_eq!(hash.0, 0x191ecaed66eea3b1);

        assert!(super::ReplacementHash::parse("191ECAED66EEA3B1").is_none());
        assert!(super::ReplacementHash::parse("191ecaed66eea3").is_none());
        assert!(super::ReplacementHash::parse("191ecaed66eea3bZ").is_none());
        let (parsed, stage, _) = super::key("191ecaed66eea3b1.compute.dxil", ".dxil").unwrap();
        assert_eq!(super::ReplacementHash::parse(&parsed), Some(hash));
        assert_eq!(stage, "compute");
        assert!(super::key("191ECAED66EEA3B1.compute.dxil", ".dxil").is_none());
    }

    /// `translate` (`without_host`) never makes the host device for the shadow policy: making
    /// it mid-batch changed the translator's vendor and wave for the programs after it. The
    /// policy is then the one for a host it knows nothing of; the layer's is unchanged.
    #[test]
    fn without_a_host_the_shadow_policy_makes_no_device_and_keeps_o3() {
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some((61664u32, true))
        };
        assert_eq!(super::policy_host(true, make), None);
        assert_eq!(made.get(), 0, "no device is made without a host");
        assert_eq!(super::policy_host(false, make), Some((61664, true)));
        assert_eq!(made.get(), 1, "the layer's device is made as before");
        let (hash, stage) = super::SHADOW;
        const LEGACY_O3: usize = 173_496;
        assert_eq!(nvidia_shadow_policy(hash, stage, None, None, false, true, LEGACY_O3), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(hash, stage, None, Some(61664), true, true, LEGACY_O3), NvidiaShadowPolicy::UseOd);
    }

    #[test]
    fn nvidia_shadow_policy_scopes_oom_workaround_to_blackwell_and_selects_od() {
        const H: &str = "191ecaed66eea3b1";
        const LEGACY_O3: usize = 173_496;
        const COMPACT_O3: usize = 40_712;
        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(61742), false, true, LEGACY_O3), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(61692), false, false, LEGACY_O3), NvidiaShadowPolicy::UseO3);

        for drv in [61656, 61664, 61692, 61714] {
            assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(drv), true, true, LEGACY_O3), NvidiaShadowPolicy::UseOd);
            assert_eq!(
                nvidia_shadow_policy(H, "compute", None, Some(drv), true, false, LEGACY_O3),
                NvidiaShadowPolicy::SkipMissingOd
            );
            // Compact structured -O3 avoids ptxas OOM and runs directly on Blackwell 616-620.
            assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(drv), true, true, COMPACT_O3), NvidiaShadowPolicy::UseO3);
            assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(drv), true, false, COMPACT_O3), NvidiaShadowPolicy::UseO3);
        }

        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(62147), true, true, LEGACY_O3), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", None, None, true, true, LEGACY_O3), NvidiaShadowPolicy::UseO3);

        assert_eq!(nvidia_shadow_policy(H, "compute", Some("1"), Some(61664), true, true, LEGACY_O3), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("o3"), Some(61664), true, true, LEGACY_O3), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("od"), Some(61742), false, true, COMPACT_O3), NvidiaShadowPolicy::UseOd);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("od"), Some(61742), false, false, COMPACT_O3), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("0"), Some(61742), false, true, COMPACT_O3), NvidiaShadowPolicy::SkipByOverride);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("off"), Some(62147), true, true, COMPACT_O3), NvidiaShadowPolicy::SkipByOverride);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("0"), Some(62147), true, true, COMPACT_O3), NvidiaShadowPolicy::SkipByOverride);
        assert_eq!(nvidia_shadow_policy("07c93bfb77fecebb", "compute", Some("0"), Some(61664), true, true, LEGACY_O3), NvidiaShadowPolicy::UseO3);
    }

    #[test]
    fn promoted_sidecars_and_contracts_validate() {
        let make_file = |name: &str| File {
            path: PathBuf::from(name),
            bytes: vec![1],
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            cbvs: Vec::new(),
            srvs: Vec::new(),
            srv_shift_dword: None,
            tsrvs: Vec::new(),
            tsrv_shift_dword: None,
            tuavs: Vec::new(),
            interface: None,
            wide: None,
            od: None,
            fused: OnceLock::new(),
        };
        // Each bundled contract must match its source sidecars, including an absent UAV declaration.
        for &(stem, [cbvs, srvs, tsrvs, tuavs]) in PROMOTIONS {
            let mut file = make_file(&format!("{stem}.dxil"));
            assert!(file.validate_contract().is_err());
            if !cbvs.is_empty() {
                file.cbvs = cbvs_of(cbvs).unwrap();
            }
            if !srvs.is_empty() {
                let (shift, roots) = srvs_of(srvs).unwrap();
                file.srv_shift_dword = Some(shift);
                file.srvs = roots;
            }
            if !tsrvs.is_empty() {
                (file.tsrv_shift_dword, file.tsrvs) = tsrvs_of(tsrvs).unwrap();
            }
            if !tuavs.is_empty() {
                file.tuavs = tuavs_of(tuavs).unwrap();
            }
            assert!(file.validate_contract().is_ok());
            assert!(file.uses_promoted_bindings());
            if !file.tsrvs.is_empty() {
                file.tsrvs[0].2 += 1;
            } else {
                file.cbvs[0].2 += 1;
            }
            assert!(file.validate_contract().is_err());
            assert!(file.validate_sidecars(false).is_ok());
        }
        // A typed buffer UAV must not match a texture at the same register.
        let uav = Binding { kind: 6, space: 2, lower: 0, upper: 0, resource_kind: Some(10) };
        assert!(uav.matches_shape(tuavs_of("0 1 10 buf").unwrap()[0].3));
        assert!(!uav.matches_shape(tuavs_of("0 1 10 tex2d").unwrap()[0].3));
        assert!(tuavs_of("").is_err());
        // Shift overlap detection.
        let mut f = make_file("2dc364df5d3278b8.compute.dxil");
        f.srvs.push((128, 0, 0, 16));
        f.srv_shift_dword = Some(7);
        f.tsrvs.push((15, 0, 1, 11));
        assert!(f.validate_shifts().unwrap_err().contains("same shift bits"));
        f.tsrvs[0].0 = 14;
        assert!(f.validate_shifts().is_ok());
        // PSV0 dimension check on promoted tables.
        let mut g = make_file("test.compute.dxil");
        g.bindings = vec![
            Binding { kind: 3, space: vx_shader::emit::PROMOTED_TABLE_SRV_SPACE, lower: 0, upper: 0, resource_kind: Some(10) },
            Binding { kind: 6, space: vx_shader::emit::PROMOTED_TABLE_SRV_SPACE, lower: 0, upper: 0, resource_kind: Some(2) },
        ];
        g.tsrvs.push((0, 0, 0, 2));
        g.tuavs.push((0, 0, 0, 0x82));
        assert_eq!(g.missing_promotion().unwrap().kind, 3);
        g.tsrvs[0].3 = 0x8a;
        assert!(g.missing_promotion().is_none());
    }

    #[test]
    fn compact_structured_o3_bypasses_blackwell_od_fallback_at_ceiling() {
        const H: &str = "191ecaed66eea3b1";
        let at_ceiling = super::STRUCTURED_O3_MAX_BYTES;
        let above_ceiling = at_ceiling + 1;

        for drv in [61600, 61664, 61714, 62099] {
            assert_eq!(
                nvidia_shadow_policy(H, "compute", None, Some(drv), true, true, at_ceiling),
                NvidiaShadowPolicy::UseO3
            );
            assert_eq!(
                nvidia_shadow_policy(H, "compute", None, Some(drv), true, false, at_ceiling),
                NvidiaShadowPolicy::UseO3
            );
            assert_eq!(
                nvidia_shadow_policy(H, "compute", None, Some(drv), true, true, above_ceiling),
                NvidiaShadowPolicy::UseOd
            );
            assert_eq!(
                nvidia_shadow_policy(H, "compute", None, Some(drv), true, false, above_ceiling),
                NvidiaShadowPolicy::SkipMissingOd
            );
            assert_eq!(
                nvidia_shadow_policy(H, "compute", Some("od"), Some(drv), true, true, at_ceiling),
                NvidiaShadowPolicy::UseOd
            );
            assert_eq!(
                nvidia_shadow_policy(H, "compute", Some("0"), Some(drv), true, true, at_ceiling),
                NvidiaShadowPolicy::SkipByOverride
            );
        }
    }

    #[test]
    fn a_replacement_that_ends_its_killed_lanes_unlike_the_translation_is_left_out() {
        let [leaves, goes_on] = KILLS.map(|k| k.0);
        assert!(kills_match(leaves, |_| true) && !kills_match(leaves, |_| false));
        assert!(kills_match(goes_on, |_| false) && !kills_match(goes_on, |_| true));
        // Every other replacement is used on every host.
        let other = ReplacementHash::parse("60aa3af524b8e3d4").unwrap();
        assert!(kills_match(other, |_| true) && kills_match(other, |_| false));
        // The device-loss list is the translation's: the one on it has to leave.
        assert!(vx_shader::emit::amd_unsafe_kills_go_on(leaves.0));
        assert!(!vx_shader::emit::amd_unsafe_kills_go_on(goes_on.0));
    }

    #[test]
    fn lighting_bundle_keeps_the_nvidia_zero_out_of_the_shift_word() {
        let (_, tables) = tsrvs_of(include_str!("../../../shaders/replace/60aa3af524b8e3d4.pixel.tsrvs")).unwrap();
        let mut host = bare_host();
        host.stage = HwStage::Ps;
        let zero = RootType::Other(vx_shader::emit::USER_ZERO);
        host.user_data.push(UserData { index: 15, slot: 0, root: zero, dword: 0 });
        lighting_layout(&mut host, &tables);
        host.user_data.push(UserData {
            index: 15,
            slot: 0,
            root: RootType::Other(vx_shader::emit::USER_PROMOTED_SRV_SHIFTS),
            dword: 0,
        });
        host.promoted_table_srvs = tables;
        host.root_cbvs = vec![128, 129, 130, 131];
        host.root_srvs = vec![128, 129, 130, 131, 132, SLOT_TABLES];
        assert_eq!(host.user_data[0].index, 0);
        assert!(host.packed_shifts);
        assert_eq!(host.bundle_range(), Some((0, 42)));
        assert_eq!(host.root_dwords(), vx_shader::emit::stage_root_cap(HwStage::Ps));
    }

    #[test]
    fn material_bundles_fit_with_the_nvidia_zero_and_bias_word() {
        for (cbvs, srvs, tsrvs) in [(
            include_str!("../../../shaders/replace/19acd330dacc8f32.pixel.cbvs"),
            include_str!("../../../shaders/replace/19acd330dacc8f32.pixel.srvs"),
            include_str!("../../../shaders/replace/19acd330dacc8f32.pixel.tsrvs"),
        )] {
            let mut host = bare_host();
            host.stage = HwStage::Ps;
            let (shift, roots) = super::srvs_of(srvs).unwrap();
            let zero = RootType::Other(vx_shader::emit::USER_ZERO);
            host.user_data.push(UserData { index: 17, slot: 0, root: zero, dword: 0 });
            host.user_data.push(UserData {
                index: shift,
                slot: 0,
                root: RootType::Other(vx_shader::emit::USER_PROMOTED_SRV_SHIFTS),
                dword: 0,
            });
            host.root_cbvs = super::cbvs_of(cbvs).unwrap().iter().map(|b| b.0).collect();
            host.root_srvs = roots.iter().map(|t| t.0).collect();
            let (_, tables) = tsrvs_of(tsrvs).unwrap();
            let count = u8::try_from(tables.len()).unwrap();
            host.promoted_table_srvs = tables;
            assert!(host.root_dwords() > vx_shader::emit::stage_root_cap(HwStage::Ps));
            super::fit_pixel_sidecar_tables(&mut host);
            assert_eq!(host.bundle_range(), Some((0, count)));
            assert_eq!(host.root_dwords(), 35);
            assert_eq!(host.user_data[0].index, 17);
            assert!(!host.packed_shifts);
        }
    }

    #[test]
    fn atlas_blend_sidecars_fit_with_nvidia_zero_and_shift_10() {
        for (cbvs, srvs, tsrvs) in [
            (
                include_str!("../../../shaders/replace/59b1ba494f18c894.pixel.cbvs"),
                include_str!("../../../shaders/replace/59b1ba494f18c894.pixel.srvs"),
                include_str!("../../../shaders/replace/59b1ba494f18c894.pixel.tsrvs"),
            ),
            (
                include_str!("../../../shaders/replace/659fe9cae59dbd88.pixel.cbvs"),
                include_str!("../../../shaders/replace/659fe9cae59dbd88.pixel.srvs"),
                include_str!("../../../shaders/replace/659fe9cae59dbd88.pixel.tsrvs"),
            ),
        ] {
            let mut host = bare_host();
            host.stage = HwStage::Ps;
            let (shift, roots) = super::srvs_of(srvs).unwrap();
            assert_eq!(shift, 10);
            let zero = RootType::Other(vx_shader::emit::USER_ZERO);
            host.user_data.push(UserData { index: 0, slot: 0, root: zero, dword: 0 });
            host.user_data.push(UserData { index: 8, slot: 0, root: RootType::Table, dword: 0 });
            host.user_data.push(UserData { index: 9, slot: 1, root: RootType::Table, dword: 0 });
            assert!(!host.user_data.iter().any(|u| u.index == shift));
            host.user_data.push(UserData {
                index: shift,
                slot: 0,
                root: RootType::Other(vx_shader::emit::USER_PROMOTED_SRV_SHIFTS),
                dword: 0,
            });
            host.root_cbvs = super::cbvs_of(cbvs).unwrap().iter().map(|b| b.0).collect();
            host.root_srvs = roots.iter().map(|t| t.0).collect();
            let (_, tables) = tsrvs_of(tsrvs).unwrap();
            host.promoted_table_srvs = tables;
            super::fit_pixel_sidecar_tables(&mut host);
            assert!(host.root_dwords() <= vx_shader::emit::stage_root_cap(HwStage::Ps));
            assert_eq!(host.user_data[0].index, 0);
        }
    }

    /// A host that declares nothing, for [`with_views`] to add to.
    fn bare_host() -> HostShader {
        HostShader {
            stage: vx_shader::HwStage::Cs,
            dxil: Vec::new(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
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

    /// Release builds compile the replacements' ray-tracing counters out (`rt_count` under
    /// `REVIVE_RT_COUNTS`, apps/victory/build.rs), so a replacement whose view reads
    /// positions binds the structure, its instance array and the pool but no `u252`. The
    /// host still declares the counters for it; what the container binds only has to be
    /// among what the host declares.
    #[test]
    fn a_positions_view_needs_no_counters_binding() {
        let views = [View { k: 0, slot: 1, dword: 8, positions: true }];
        let with = with_views(&bare_host(), &views).unwrap();
        assert!(with.root_uavs.contains(&SLOT_RT_COUNTS));
        let at = |kind, slot: u8, resource_kind| Binding {
            kind,
            space: ROOT_CBV_SPACE,
            lower: u32::from(slot),
            upper: u32::from(slot),
            resource_kind: Some(resource_kind),
        };
        let without_counters = [
            at(4, SLOT_RTAS, KIND_STRUCTURE),
            at(7, crate::rt::SLOT_INSTANCES, 11),
            at(7, crate::rt::SLOT_POOL, 11),
        ];
        for b in &without_counters {
            assert!(declared(&with, b, b.lower), "{b}");
        }
        // and the diagnostics build's, with the counters, as before
        let counters = at(7, SLOT_RT_COUNTS, 11);
        assert!(declared(&with, &counters, counters.lower));
    }

    #[test]
    fn radeon_fused_switch_defaults_to_amd_and_honors_overrides() {
        let resolve = |value: Option<&str>, is_amd: bool| {
            parse_radeon_fused_override(value).unwrap_or(is_amd)
        };
        for auto in [None, Some(""), Some("  "), Some("auto"), Some("AUTO"), Some("unknown")] {
            assert!(!resolve(auto, false), "{auto:?} on non-AMD");
            assert!(resolve(auto, true), "{auto:?} on AMD");
        }
        for on in ["1", "on", "ON", "true", " yes "] {
            assert!(resolve(Some(on), false), "{on:?} forces on");
            assert!(resolve(Some(on), true), "{on:?} stays on");
        }
        for off in ["0", "off", "OFF", "false", " no "] {
            assert!(!resolve(Some(off), false), "{off:?} stays off");
            assert!(!resolve(Some(off), true), "{off:?} forces off");
        }
    }

    #[test]
    fn radeon_fused_excludes_vertex_and_mesh_stages_for_depth_invariance() {
        assert!(radeon_fused_stage("compute"));
        assert!(radeon_fused_stage("pixel"));
        assert!(!radeon_fused_stage("vertex"));
        assert!(!radeon_fused_stage("mesh"));
    }

    #[test]
    fn file_fused_bytes_strips_once_and_caches_in_memory() {
        let orig = dxil_fused::synthetic_precise_container_for_test();
        let file = File {
            path: PathBuf::from("0123456789abcdef.compute.dxil"),
            bytes: orig.clone(),
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            cbvs: Vec::new(),
            srvs: Vec::new(),
            srv_shift_dword: None,
            tsrvs: Vec::new(),
            tsrv_shift_dword: None,
            tuavs: Vec::new(),
            interface: None,
            wide: None,
            od: None,
            fused: OnceLock::new(),
        };
        let (first, marks) = file.fused_bytes();
        assert_eq!(marks, 3);
        assert!(first.len() < orig.len());
        let (second, marks2) = file.fused_bytes();
        assert_eq!(marks2, 3);
        assert!(std::ptr::eq(first.as_ptr(), second.as_ptr()), "cached in OnceLock");
    }
}

#[cfg(test)]
mod env_tests {
    use super::{RETIRED, STAGES, named_folder, off_value, parse_retired_left_out, retired};
    use std::ffi::OsStr;
    use std::path::PathBuf;

    #[test]
    fn retired_replacements_are_left_out_unless_switched_off() {
        for v in [None, Some(""), Some("1"), Some("on"), Some(" yes ")] {
            assert!(parse_retired_left_out(v), "{v:?}");
        }
        for v in ["0", " off ", "FALSE", "no"] {
            assert!(!parse_retired_left_out(Some(v)), "{v:?}");
        }
    }

    #[test]
    fn retired_replacements_match_whole_names_and_every_file_of_one() {
        assert!(retired("adc5c689b0552cc2.mesh.dxil"));
        assert!(retired("25ebc92075b62822.vertex.dxil"));
        for hash in ["6697dff15287e544", "e71c92f2a86c8760"] {
            assert!(retired(&format!("{hash}.compute.dxil")));
            assert!(retired(&format!("{hash}.compute.views")));
            assert!(!retired(&format!("{hash}.pixel.dxil")));
        }
        // Its declarations and sidecars go with it.
        assert!(retired("43fc2af1f70920f1.pixel.cbvs"));
        assert!(!retired("43e24028d4a1faef.pixel.cbvs"));
        assert!(retired("b7a81f5b96f4ca93.mesh.views"));
        // Another stage of the hash, a longer stage name, or another program are kept.
        assert!(!retired("adc5c689b0552cc2.meshx.dxil"));
        assert!(!retired("6871d6e4b3ac9a10.compute.dxil")); // Water transmission.
        assert!(!retired("191ecaed66eea3b1.compute.dxil"));
        assert!(!retired("6697dff15287e544.compute"));
    }

    /// Each name is `<16 lower-case hex digits>.<stage>` and, except VODKA's four mesh
    /// programs never shipped here, has its source in `shaders/replace` (no typo).
    #[test]
    fn retired_names_are_well_formed_and_name_shipped_sources() {
        const NOT_SHIPPED: [&str; 4] = [
            "adc5c689b0552cc2.mesh",
            "89a622617919c92a.mesh",
            "a6a6702e5c2a8ba9.mesh",
            "b7a81f5b96f4ca93.mesh",
        ];
        let sources = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        for name in RETIRED {
            let (hash, stage) = name.split_once('.').expect(name);
            assert!(hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')), "{name}");
            assert!(STAGES.iter().any(|s| s.0 == stage), "{name}");
            let source = sources.join(format!("{name}.hlsl"));
            assert_eq!(source.is_file(), !NOT_SHIPPED.contains(name), "{}", source.display());
        }
        let mut sorted = RETIRED.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), RETIRED.len(), "a name is listed twice");
    }

    #[test]
    fn the_off_values_are_read_whatever_their_case_and_spaces() {
        for v in ["0", "off", "none", "OFF", "Off", " None ", "0 "] {
            assert!(off_value(v), "{v:?} turns the replacements off");
        }
        for v in ["1", r"D:\shaders", "offline"] {
            assert!(!off_value(v), "{v:?} is not an off value");
        }
    }

    #[test]
    fn a_named_folder_is_taken_without_the_spaces_around_it() {
        // `set REVIVE_SHADER_REPLACE=D:\x && revive-runtime ...` in cmd keeps the space
        // before `&&`; Windows names never end in a space.
        assert_eq!(named_folder(OsStr::new(r"D:\ReVIve\shader-replace ")), Some(PathBuf::from(r"D:\ReVIve\shader-replace")));
        assert_eq!(named_folder(OsStr::new(r"D:\ReVIve\shader-replace")), Some(PathBuf::from(r"D:\ReVIve\shader-replace")));
        // Only spaces: as if unset, the default folders are looked for.
        assert_eq!(named_folder(OsStr::new("  ")), None);
    }

    /// Real-GPU regression test verifying that the compiled shadow replacement
    /// DXIL shaders create D3D12 compute pipelines cleanly on the host driver
    /// (catches `amdxc64` compiler errors such as `[noinline]` pointer-passing
    /// crashes on AMD RDNA drivers).
    #[test]
    #[ignore = "requires a D3D12 device"]
    fn shadow_replacements_create_compute_pipelines_on_host_device() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;

        let dir = std::env::var_os("REVIVE_TEST_SHADER_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/shader-replace"));

        // SAFETY: standard D3D12 device, root signature, and compute PSO creation.
        unsafe {
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("D3D12 device");
            let device = device.expect("D3D12 device");

            let make_root = |dwords: u32, srvs: &[u32], uavs: &[u32], samplers: u32| -> ID3D12RootSignature {
                let mut params: Vec<D3D12_ROOT_PARAMETER1> = Vec::new();
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            ShaderRegister: 0,
                            RegisterSpace: 0,
                            Num32BitValues: dwords,
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                });
                for &r in srvs {
                    params.push(D3D12_ROOT_PARAMETER1 {
                        ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                ShaderRegister: r,
                                RegisterSpace: 1,
                                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                            },
                        },
                        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                    });
                }
                for &r in uavs {
                    params.push(D3D12_ROOT_PARAMETER1 {
                        ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                ShaderRegister: r,
                                RegisterSpace: 1,
                                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                            },
                        },
                        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                    });
                }
                let static_samplers: Vec<D3D12_STATIC_SAMPLER_DESC> = (0..samplers)
                    .map(|s| D3D12_STATIC_SAMPLER_DESC {
                        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
                        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        ShaderRegister: s,
                        RegisterSpace: 0,
                        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                        ..Default::default()
                    })
                    .collect();
                let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
                    Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
                    Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                        Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                            NumParameters: params.len() as u32,
                            pParameters: params.as_ptr(),
                            NumStaticSamplers: static_samplers.len() as u32,
                            pStaticSamplers: static_samplers.as_ptr(),
                            Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                                | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
                        },
                    },
                };
                let mut blob = None;
                let mut err = None;
                D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut err))
                    .expect("serialize root signature");
                let blob = blob.expect("root signature blob");
                let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
                device.CreateRootSignature(0, bytes).expect("CreateRootSignature")
            };

            let cases: &[(&str, u32, &[u32], &[u32], u32)] = &[
                ("191ecaed66eea3b1.compute.dxil", 8, &[252, 253], &[], 5),
                ("1250dc0656b3c091.compute.dxil", 16, &[248, 249, 252, 253, 254, 255], &[253], 4),
                ("fb515ca95d694c18.compute.dxil", 16, &[248, 249, 252, 253, 254, 255], &[253], 4),
                ("ffd9788ba9fec033.compute.dxil", 16, &[248, 249, 252, 253, 254, 255], &[253], 4),
            ];
            for &(file, dwords, srvs, uavs, samplers) in cases {
                let path = dir.join(file);
                let dxil = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                let root = make_root(dwords, srvs, uavs, samplers);
                let pso: ID3D12PipelineState = device
                    .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE {
                            pShaderBytecode: dxil.as_ptr().cast(),
                            BytecodeLength: dxil.len(),
                        },
                        ..Default::default()
                    })
                    .unwrap_or_else(|e| panic!("CreateComputePipelineState failed for {file}: {e}"));
                drop(pso);
                device
                    .GetDeviceRemovedReason()
                    .unwrap_or_else(|e| panic!("device removed after compiling {file}: {e}"));
            }
        }
    }
}
