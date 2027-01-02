//! Rules for single programs, keyed by hash: what the general forms cannot give a program, and
//! what in its console code justifies the exception. The title is never updated, so a program's
//! code never changes and a rule here is for good. A rule belongs here when only that program
//! needs it; what many programs need is a rule of the translation itself.
//!
//! Three kinds of rule, each with the key available where it is consulted:
//!
//! - Replaced code ([`CODE`]): a stretch of the program's GFX10 code is swapped for other
//!   GFX10 code before the program is decoded (a program may have several such stretches),
//!   on a host of 32-lane waves or on every host as the rule says ([`replace_code`],
//!   consulted from [`crate::native::NativeProgram::patched_code`], which every translation
//!   path builds its IR from). What follows – IR, structurisation, lowering – then treats the
//!   program like any other. The key is the length and FNV-1a of the code, the only bytes
//!   that path holds. Code replaced to keep more in LDS than the title's build of the program
//!   allocates gets its LDS by the same key ([`LDS_BYTES`]).
//! - Lowering rules ([`Rules`], [`TABLE`]): what the lowering does differently for the
//!   program ([`rules`], entered in `emit` for every form tried). The key is the first 8
//!   bytes of the BLAKE3 hash of the container's `DXIL` part (the console code and its stage
//!   data): the 16 hex digits whose first 8 the `translate` tool prints as `~code` beside a
//!   container's `#hash`.
//!
//! - Rules by the program's own hash ([`Rule`], [`WHOLE`], [`IDLE_LDS_READS`], and the
//!   lowering lists [`ALIKE`], [`HALF_WAVE_LDS`], [`BATCHED_LANE_READS`], [`COUNTED_VIEWS`],
//!   [`CHOSEN_SAMPLERS`], [`OWN_BARRIERS`], [`ORDERED_VIEWS`], [`EXCHANGED_ADDS`],
//!   [`BOUNDED_SCALAR_READS`], [`STRIPPED_GONE`]): a
//!   form chosen for the program in `emit`, or a lowering detail ([`rule`], [`idle_lds_reads`],
//!   [`lowering`], [`stripped_gone`]: the lists' analyses are general, the lists say for which
//!   programs they are on). The key is the hash a program is known by ([`hash`]): the first 16 hex digits of the BLAKE3 of
//!   its container, which the saved shaders, the logs and the crash reports name it with.
//!
//! Containers that differ only around the code share either of the first two keys, so such a
//! rule holds for each of them; a rule of the third kind is for the one container.

use crate::dxbc::{Container, FourCC};
use crate::ir::Reg;

/// A stretch of one program's code replaced by other code.
pub(crate) struct Code {
    /// The key: the length in bytes and the FNV-1a (64-bit) of the program's GFX10 code as
    /// stored, which is what is replaced. (Containers that differ only around the code share a
    /// rule.)
    pub len: usize,
    pub fnv: u64,
    /// The bytes replaced, `from..to`: `words`, then `s_nop` up to `to`.
    pub from: usize,
    pub to: usize,
    pub words: &'static [u32],
    /// Whether the rule holds on every host, or only on one of 32-lane waves (code that has
    /// no form there; a host with the console's waves runs the title's code as it is).
    pub every_host: bool,
}

/// The table.
pub(crate) const CODE: &[Code] = include!("by_hash/code.rs");

/// The replacement of CS_DefragHeap_ComputeRelocations' scan (0xcc..0x5dc), for the two builds
/// of the program in [`CODE`]: see the comment of the first.
const DEFRAG_SCAN: &[u32] = include!("by_hash/defrag_scan.rs");

// Opt-in sun-tile nibble packing for 2f03a2df10503cef (`REVIVE_SUN_TILE_PACK=1`).
// Adapted from `skuza-oss/vodka` (GPL-3.0-or-later).
const SUN_TILE_PACK: &[Code] = &[
    Code {
        len: 7424,
        fnv: 0x7c6d_ae8c_1b0c_607b,
        from: 0x1330,
        to: 0x1334,
        words: &[0x8709_8F14], // s_and_b32 s9, s20, 15
        every_host: true,
    },
    Code {
        len: 7424,
        fnv: 0x7c6d_ae8c_1b0c_607b,
        from: 0x1354,
        to: 0x1358,
        words: &[0x98AE_0809], // s_lshl4_add_u32 s46, s9, s8
        every_host: true,
    },
];

fn sun_tile_pack() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| sun_tile_requested(std::env::var("REVIVE_SUN_TILE_PACK").ok().as_deref()))
}

fn sun_tile_requested(value: Option<&str>) -> bool {
    value == Some("1")
}

// Opt-in A/B for CS_TemporalResolve2_Water (`REVIVE_WATER_TAPS=1`): reuse s96
// (half = 1, full = 0) to skip unused projected taps while preserving s74 and
// the loop back-edge. Adapted from `skuza-oss/vodka` (GPL-3.0-or-later).
const WATER_TAPS: &[Code] = &[
    Code {
        len: 78528,
        fnv: 0x50dd_1599_dd20_8467,
        from: 0x114,
        to: 0x118,
        every_host: true,
        words: &[0x8F59_8160], // s_lshl_b32 s89, s96, 1
    },
    Code {
        len: 78528,
        fnv: 0x50dd_1599_dd20_8467,
        from: 0x1d8,
        to: 0x1dc,
        every_host: true,
        words: &[0x9302_594A], // s_mul_i32 s2, s74, s89
    },
];

fn water_taps_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("REVIVE_WATER_TAPS").ok().as_deref() == Some("1"))
}

fn water_tap_rules(
    len: usize,
    fnv: u64,
    enabled: impl Fn() -> bool,
) -> impl Iterator<Item = &'static Code> {
    WATER_TAPS
        .iter()
        .filter(move |r| r.len == len && r.fnv == fnv && enabled())
}

/// The shadows of wires in the sun's maps (`MSNC_VS_Cable_Cascade`, `7eefb872d56bb1d8`),
/// turned to the sun and at least a point wide on near cascades (< 50 m): see the file.
/// Ported from Xiaohu `3.10.1` (`fce8959`, GPL-3.0-or-later).
const WIRE_SHADOWS: &[Code] = include!("by_hash/wire_shadows.rs");

/// Whether [`WIRE_SHADOWS`] is applied: off by default to preserve console shadow
/// thickness; opt-in via `REVIVE_WIRE_SHADOWS=1` (`1`, `on`, `true`, `yes`).
fn wire_shadows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| opt_in("REVIVE_WIRE_SHADOWS"))
}

fn opt_in(name: &str) -> bool {
    opt_in_value(std::env::var_os(name).as_deref())
}

fn opt_in_value(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.to_string_lossy().trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

fn wire_shadow_rules(
    len: usize,
    fnv: u64,
    enabled: impl Fn() -> bool,
) -> impl Iterator<Item = &'static Code> {
    WIRE_SHADOWS.iter().filter(move |r| {
        r.len == len && r.fnv == fnv && enabled() && (r.every_host || super::host_uses_wave32())
    })
}

/// Shared memory required by replacement code on every host, keyed by the same
/// `(length, FNV-1a)` as [`CODE`]. The last field is the allocation in bytes.
/// Ported from `skuza-oss/vodka` / `LarpCity #5225` (GPL-3.0-or-later).
const LDS_BYTES: &[(usize, u64, u32)] = include!("by_hash/lds_bytes.rs");

fn lds_rule(len: usize, fnv: u64) -> Option<u32> {
    LDS_BYTES
        .iter()
        .find(|e| e.0 == len && e.1 == fnv)
        .map(|e| e.2)
}

/// Shared memory allocation in bytes for a compute program, applying [`LDS_BYTES`]
/// when the program's code has a matching rule. Only hashes candidates whose
/// byte length appears in [`LDS_BYTES`].
pub(super) fn lds_bytes(code: &[u8], cs: &crate::native::ComputeIo) -> u32 {
    if !LDS_BYTES.iter().any(|e| e.0 == code.len()) {
        return cs.lds_bytes();
    }
    lds_rule(code.len(), code_key(code)).unwrap_or_else(|| cs.lds_bytes())
}

const S_NOP: u32 = 0xBF80_0000;

/// The rules of [`CODE`], [`SUN_TILE_PACK`], [`WATER_TAPS`], and [`WIRE_SHADOWS`] for a
/// program's GFX10 code as stored, on this host, in table order: a program may have several,
/// each a stretch of its own.
fn code_rules(code: &[u8]) -> impl Iterator<Item = &'static Code> {
    code_rules_for(code.len(), code_key(code))
}

fn code_rules_for(len: usize, fnv: u64) -> impl Iterator<Item = &'static Code> {
    code_rules_with(len, fnv, sun_tile_pack)
        .chain(water_tap_rules(len, fnv, water_taps_enabled))
        .chain(wire_shadow_rules(len, fnv, wire_shadows))
}

fn code_rules_with(
    len: usize,
    fnv: u64,
    sun_pack: impl Fn() -> bool,
) -> impl Iterator<Item = &'static Code> {
    let matches = move |r: &&Code| r.len == len && r.fnv == fnv;
    let sun = SUN_TILE_PACK
        .iter()
        .filter(move |r| matches(r) && sun_pack());
    CODE.iter()
        .filter(matches)
        .chain(sun)
        .filter(|r| r.every_host || super::host_uses_wave32())
}

/// `code` (a program's GFX10 code as stored) with what active rules replace in that program on
/// this host.
pub(crate) fn replace_code(code: &mut [u8]) {
    let rules: Vec<&Code> = code_rules(code).collect();
    apply_code_rules(code, rules);
}

fn apply_code_rules(code: &mut [u8], rules: impl IntoIterator<Item = &'static Code>) {
    for rule in rules {
        let words = rule.words.iter().copied().chain(std::iter::repeat(S_NOP));
        for (at, word) in (rule.from..rule.to).step_by(4).zip(words) {
            code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
}

/// The FNV-1a (64-bit) of a program's code as stored: with the code's length, the key of a
/// [`Code`] rule.
pub fn code_key(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// What is overridden for one program. The default overrides nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Rules {
    /// `ds_swizzle_b32` gives 0 for a source lane outside EXEC, as the ISA has it (the
    /// instruction reads `thread_valid[j] ? data[j] : 0`), where every lane of the wave walks
    /// the code and EXEC is each lane's guard. Without the rule a swizzle reads whatever the
    /// source lane's register holds.
    pub swizzle_exec: bool,
    /// Registers whose values coming into a join over one of its edges the console never
    /// reads ([`Unread`]): the lowering takes those edges for dead (`Lower::live_edges`), so a
    /// value without a host form there stops nothing. The entry's comment says why no lane
    /// that comes that way reads them.
    pub unread: &'static [Unread],
}

/// Registers no lane carries to a read over one edge into a join: the join's and the
/// predecessor's block, each by the offset of its first instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unread {
    pub join: usize,
    pub from: usize,
    pub regs: &'static [Reg],
}

/// (code hash, the saved container and the program's name, what is overridden).
const TABLE: &[(u64, &str, Rules)] = include!("by_hash/rules.rs");

/// The key of the program in `c`: see the module notes. None without a `DXIL` part.
fn key(c: &Container) -> Option<u64> {
    let code = c.part(FourCC::DXIL)?.data;
    let hash = blake3::hash(code);
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash.as_bytes()[..8]);
    Some(u64::from_be_bytes(first))
}

/// The rules of the program in `c`.
pub(super) fn rules(c: &Container) -> Rules {
    let Some(key) = key(c) else {
        return Rules::default();
    };
    let Some(row) = TABLE.iter().find(|row| row.0 == key) else {
        return Rules::default();
    };
    row.2
}

thread_local! {
    /// The rules of the program being emitted on this thread ([`enter`]).
    static CURRENT: std::cell::Cell<Rules> =
        const { std::cell::Cell::new(Rules { swizzle_exec: false, unread: &[] }) };
}

/// Restores the rules that held before [`enter`] when dropped.
pub(super) struct Entered(Rules);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.0);
    }
}

/// Makes `rules` the current ones on this thread until the result is dropped: the lowering
/// reads them ([`current`]) for every form of the program it tries.
pub(super) fn enter(rules: Rules) -> Entered {
    Entered(CURRENT.replace(rules))
}

/// The rules of the program being emitted on this thread; none outside [`enter`].
pub(super) fn current() -> Rules {
    CURRENT.get()
}

thread_local! {
    /// The hash of the program being emitted on this thread ([`enter_hash`]).
    static HASH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Restores the hash that held before [`enter_hash`] when dropped.
pub(super) struct EnteredHash(u64);

impl Drop for EnteredHash {
    fn drop(&mut self) {
        HASH.set(self.0);
    }
}

/// Makes `hash` ([`hash`]) the current program's on this thread until the result is dropped.
pub(super) fn enter_hash(hash: u64) -> EnteredHash {
    EnteredHash(HASH.replace(hash))
}

/// The hash of the program being emitted on this thread; 0 outside [`enter_hash`].
pub(super) fn current_hash() -> u64 {
    HASH.get()
}

/// What is done differently for a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form. For a program whose wave is its unit of work (a tile, a probe):
    /// each half-wave on its own would compute half-tile results.
    WaveWide,
    /// A console wave64 compute program on a host of 32-lane waves: before any other form
    /// for such a host, the program as the console runs it with every thread carrying two
    /// console lanes (`lane_pairs` in the parent module). A host wave then is a whole console
    /// wave and gives the wave-wide values itself: no group barrier between host waves, and
    /// no group memory but the dword the host waves count themselves with, or in a group of
    /// one console wave the program's own. The entry's comment names the wave-wide
    /// values and why each half-wave's own would be wrong.
    LanePairs,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: before any approximate form, the program as the console runs it. The
    /// per-lane branches around its wave-wide values are taken by the whole console wave
    /// (`widen` in the parent module, on the program with every skip left in), and the two
    /// host waves exchange those values through group memory. The entry's comment names the
    /// wave-wide values and why each half-wave's own would be wrong.
    ///
    /// Unlike [`Rule::WaveWide`] it is tried after the exact forms, with the resources
    /// (waterfall proofs) tracked on the per-lane form of the program and with the lowering's
    /// rules for console branches (`lower::with_console_branches`: lane loops kept whole in
    /// their regions, values made of scalars read without an exchange).
    ConsoleBranches,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form – and its first-lane reads of values made of scalars alone
    /// given as what each thread's scalars make (`lower::with_made`, `made`), with no
    /// exchange. For a program whose wave is its unit of work: each half-wave on its own would
    /// compute half-wave results.
    ///
    /// Not `emit`'s own wave-wide form, which starts from the program with its skips left
    /// out: there a wave with no lane in EXEC walks into loops the console never enters with
    /// EXEC empty, and a loop left by a VCC test (`s_cbranch_vccz` back while no lane's compare
    /// holds) never ends, since no lane's compare can hold. It runs to the iteration limit
    /// with every group barrier inside it, which is what stood on the card in four runs
    /// (`ptfx_CS_lightAtlas_Sprite`, 0x3898..0x612c, entered with the skip at 0x377c gone).
    WaveWideMade,
    /// A console wave64 compute program on a host of 32-lane waves whose only wave-wide values
    /// are the allocation idiom's (`lower::wave_local` proves it, or the rule does nothing):
    /// before any other form, each host wave as a wave of its own (`lower::with_local_waves`).
    /// Each host wave counts its own lanes and reserves its own slots with its own atomic add:
    /// no group barrier and no group memory but the dword the host waves count themselves with.
    /// For a program whose first form translates, with the two host waves exchanging lane masks
    /// and the reservation's base through group memory, and loses one host wave's slots on a
    /// host: the entry's comment says what was seen.
    LocalWaves,
}

const WHOLE: &[(u64, Rule)] = include!("by_hash/whole.rs");

/// Optimization profile selected for a single program by hash (`PROFILES` or
/// `REVIVE_SHADER_PROFILES`), trading cross-block CSE, hoisting, and
/// rematerialization against Wave32/Wave64 register pressure and occupancy.
/// Ported from `skuza-oss/vodka` (`60e4ffd`, GPL-3.0-or-later, adapted from
/// nerofrizzy/Whiskey v0.1.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(crate) enum OptProfile {
    /// Default pressure-aware heuristic (`Balanced` / `WideLoads` / `Standard`).
    #[default]
    Auto,
    /// Pure baseline: full cross-block CSE, `FIXED`, LICM.
    Standard,
    /// Pressure-aware relief: local handles/host-table/fixed/const-int, capped LICM.
    Balanced,
    /// Full pressure relief: all CSE block-local, no `FIXED`, no LICM.
    Aggressive,
    /// Baseline minus cross-block `FIXED`; keeps full cross-block pure `REUSE` and LICM.
    NoFixed,
    /// Baseline minus LICM; keeps full cross-block pure `REUSE` and `FIXED`.
    NoHoist,
    /// Baseline + rematerialization hint.
    RematOnly,
    /// `Balanced` + rematerialization hint.
    BalancedRemat,
    /// `Balanced` + sinking/rematerialization hint.
    BalancedSinkRemat,
    /// `Aggressive` + rematerialization hint.
    AggressiveRemat,
    /// `Aggressive` + sinking/rematerialization hint.
    AggressiveSinkRemat,
    /// `NoHoist` + rematerialization hint.
    NoHoistRemat,
    /// `NoFixed` + rematerialization hint.
    NoFixedRemat,
    /// `Standard` + wide raw-buffer vectorization hint.
    WideLoads,
    /// `Balanced` + wide raw-buffer vectorization hint.
    BalancedWide,
    /// `BalancedRemat` + wide raw-buffer vectorization hint.
    BalancedRematWide,
    /// `BalancedSinkRemat` + wide raw-buffer vectorization hint.
    BalancedSinkRematWide,
    /// `NoHoist` + wide raw-buffer vectorization hint.
    NoHoistWide,
    /// `AggressiveSinkRemat` + wide raw-buffer vectorization hint.
    AggressiveSinkRematWide,
    /// `Standard` CSE/LICM with loop-only descriptor hoisting hint.
    LoopOnlyDesc,
    /// `LoopOnlyDesc` + wide raw-buffer vectorization hint.
    LoopOnlyDescWide,
}

impl OptProfile {
    fn tag(self) -> u64 {
        match self {
            Self::Auto => 0,
            Self::Standard => 1,
            Self::Balanced => 2,
            Self::Aggressive => 3,
            Self::NoFixed => 4,
            Self::NoHoist => 5,
            Self::RematOnly => 6,
            Self::BalancedRemat => 7,
            Self::BalancedSinkRemat => 8,
            Self::AggressiveRemat => 9,
            Self::AggressiveSinkRemat => 10,
            Self::NoHoistRemat => 11,
            Self::NoFixedRemat => 12,
            Self::WideLoads => 13,
            Self::BalancedWide => 14,
            Self::BalancedRematWide => 15,
            Self::BalancedSinkRematWide => 16,
            Self::NoHoistWide => 17,
            Self::AggressiveSinkRematWide => 18,
            Self::LoopOnlyDesc => 19,
            Self::LoopOnlyDescWide => 20,
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "default" => Some(Self::Auto),
            "standard" | "std" | "baseline" => Some(Self::Standard),
            "balanced" | "bal" | "exp9b" => Some(Self::Balanced),
            "aggressive" | "agg" | "exp9" => Some(Self::Aggressive),
            "nofixed" | "no_fixed" => Some(Self::NoFixed),
            "nohoist" | "no_hoist" => Some(Self::NoHoist),
            "rematonly" | "remat_only" | "remat" => Some(Self::RematOnly),
            "balancedremat" | "balanced_remat" | "balremat" => Some(Self::BalancedRemat),
            "balancedsinkremat" | "balanced_sink_remat" | "balsink" | "exp10" => {
                Some(Self::BalancedSinkRemat)
            }
            "aggressiveremat" | "aggressive_remat" | "aggremat" => Some(Self::AggressiveRemat),
            "aggressivesinkremat" | "aggressive_sink_remat" | "aggsink" => {
                Some(Self::AggressiveSinkRemat)
            }
            "nohoistremat" | "nohoist_remat" | "no_hoist_remat" => Some(Self::NoHoistRemat),
            "nofixedremat" | "nofixed_remat" | "no_fixed_remat" => Some(Self::NoFixedRemat),
            "wideloads" | "wide_loads" | "load4" => Some(Self::WideLoads),
            "balancedwide" | "balanced_wide" => Some(Self::BalancedWide),
            "balancedrematwide" | "balanced_remat_wide" => Some(Self::BalancedRematWide),
            "balancedsinkrematwide" | "balanced_sink_remat_wide" => {
                Some(Self::BalancedSinkRematWide)
            }
            "nohoistwide" | "no_hoist_wide" => Some(Self::NoHoistWide),
            "aggressivesinkrematwide" | "aggressive_sink_remat_wide" => {
                Some(Self::AggressiveSinkRematWide)
            }
            "looponlydesc" | "loop_only_desc" => Some(Self::LoopOnlyDesc),
            "looponlydescwide" | "loop_only_desc_wide" => Some(Self::LoopOnlyDescWide),
            _ => None,
        }
    }
}

const PROFILES: &[(u64, OptProfile)] = include!("by_hash/profiles.rs");

/// What takes the place of [`PROFILES`] on NVIDIA cards with 32-lane waves.
const NVIDIA_PROFILES: &[(u64, OptProfile)] = include!("by_hash/nvidia_profiles.rs");

/// The built-in profile of program `h`, on an NVIDIA card with 32-lane waves (`nvidia`) or not.
fn builtin_profile(h: u64, nvidia: bool) -> OptProfile {
    let of = |table: &[(u64, OptProfile)]| table.iter().find(|e| e.0 == h).map(|e| e.1);
    nvidia
        .then(|| of(NVIDIA_PROFILES))
        .flatten()
        .or_else(|| of(PROFILES))
        .unwrap_or_default()
}

/// Whether `hash` has an explicit per-shader `OptProfile` pin in
/// `by_hash/profiles.rs` (including `NoHoist*`, `*Remat*`, and `Standard`
/// hot-loop register-pressure guards).
pub(crate) fn is_no_hoist_pinned(hash: u64) -> bool {
    PROFILES.iter().any(|&(h, _)| h == hash)
}

struct EnvProfiles {
    map: std::collections::HashMap<u64, OptProfile>,
    wildcard: Option<OptProfile>,
}

impl EnvProfiles {
    fn resolve(&self, h: u64) -> OptProfile {
        if let Some(profile) = self.map.get(&h).copied().or(self.wildcard) {
            return profile;
        }
        builtin_profile(h, super::host_nvidia() && super::host_uses_wave32())
    }

    fn digest(&self) -> [u8; 32] {
        let mut f = Feed(blake3::Hasher::new());
        // An explicit Auto can override a built-in pin, even as a wildcard.
        f.bool(self.wildcard.is_some());
        if let Some(profile) = self.wildcard {
            f.u64(profile.tag());
        }
        let mut entries: Vec<_> = self.map.iter().map(|(&h, &p)| (h, p.tag())).collect();
        entries.sort_unstable();
        f.list(&entries, |f, &(h, tag)| {
            f.u64(h);
            f.u64(tag);
        });
        *f.0.finalize().as_bytes()
    }
}

/// All parsed overrides for whole-pipeline manifests. Use the translator's
/// snapshot so an `@file` edit is seen without reading the file a second time.
/// Individual translations already include their profile in `static_rules_for`.
pub fn profile_overrides_digest() -> [u8; 32] {
    env_profiles().digest()
}

fn parse_profile_spec(spec: &str) -> EnvProfiles {
    let mut map = std::collections::HashMap::new();
    let mut wildcard = None;
    for raw_line in spec.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        for token in line.split([',', ';']) {
            let token = token.trim();
            if token.is_empty() {
                continue;
            }
            let Some((lhs, rhs)) = token.split_once('=') else {
                continue;
            };
            let Some(prof) = OptProfile::parse(rhs) else {
                continue;
            };
            let key = lhs.trim();
            if key == "*" {
                wildcard = Some(prof);
            } else {
                let hex = key
                    .strip_prefix("0x")
                    .or_else(|| key.strip_prefix("0X"))
                    .unwrap_or(key);
                if let Ok(h) = u64::from_str_radix(hex, 16) {
                    map.insert(h, prof);
                }
            }
        }
    }
    EnvProfiles { map, wildcard }
}

fn env_profiles() -> &'static EnvProfiles {
    static ENV: std::sync::OnceLock<EnvProfiles> = std::sync::OnceLock::new();
    ENV.get_or_init(|| {
        let Some(val) = std::env::var("REVIVE_SHADER_PROFILES").ok() else {
            return EnvProfiles {
                map: std::collections::HashMap::new(),
                wildcard: None,
            };
        };
        let trimmed = val.trim();
        let text = if let Some(path) = trimmed.strip_prefix('@') {
            std::fs::read_to_string(path).unwrap_or_default()
        } else {
            trimmed.to_owned()
        };
        parse_profile_spec(&text)
    })
}

thread_local! {
    static PROFILE_OVERRIDE: std::cell::Cell<Option<OptProfile>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with the given optimization profile for nonzero program hashes on this thread.
/// Wrap one translation to compare profiles without changing `REVIVE_SHADER_PROFILES`.
/// The same profile names and aliases are accepted, including `auto` to bypass a pin.
/// An unknown name returns `None` without calling `f`. Nested calls and unwinding restore
/// the previous choice.
pub fn with_profile_override<R>(profile: &str, f: impl FnOnce() -> R) -> Option<R> {
    let profile = OptProfile::parse(profile)?;
    Some(crate::with_translation_setting(
        &PROFILE_OVERRIDE,
        Some(profile),
        f,
    ))
}

/// The resolved optimization profile for program hash `h`.
/// Returns `OptProfile::Auto` for `h == 0` (synthetic modules outside `enter_hash`).
pub(crate) fn opt_profile_of(h: u64) -> OptProfile {
    if h == 0 {
        return OptProfile::Auto;
    }
    PROFILE_OVERRIDE
        .get()
        .unwrap_or_else(|| env_profiles().resolve(h))
}

/// The resolved optimization profile of the program currently being emitted on this thread.
pub(crate) fn current_opt_profile() -> OptProfile {
    opt_profile_of(current_hash())
}

/// Programs whose LDS reads stay inside the group's memory in the lanes outside EXEC
/// (`lower::with_idle_lds_reads`). Each of them runs on a host of 32-lane waves in a form that
/// leaves skips or early-outs out, so that every lane walks to the group barriers its LDS
/// accesses need; the lanes the console keeps out of a region then stand at its `ds_read`s
/// with whatever their address registers last held (the places of each program with its
/// entries).
// The same holds for every program that reads LDS under a guard; the rule is by hash only so
// that the other programs' translations stay as they are.
const IDLE_LDS_READS: &[u64] = include!("by_hash/idle_lds_reads.rs");

/// Whether the program in `c` is one of [`IDLE_LDS_READS`].
pub(super) fn idle_lds_reads(c: &Container) -> bool {
    idle_lds_reads_of(hash(c))
}

fn idle_lds_reads_of(h: u64) -> bool {
    IDLE_LDS_READS.contains(&h)
}

/// Programs that are one console wave per group and keep wave-uniform data in VGPRs: the
/// lowering asks [`super::alike`] what every lane of the console wave holds alike and which
/// blocks the wave reaches together, instead of the plainer `lower::lane_uniform` and
/// `lower::all_lane_blocks`. A first-lane read of a value alike in every lane is then the
/// lane's own value (no exchange), and a branch on such values is one the wave takes
/// together (the two host waves can meet behind it).
const ALIKE: &[u64] = include!("by_hash/alike.rs");

/// Programs whose LDS is read and written in one lane-branch region that only lanes of one
/// half of the console wave enter (`lower::lds_meetings` with the lane's number): one host wave
/// holds all of them, and the halves meet before and after the region.
const HALF_WAVE_LDS: &[u64] = include!("by_hash/half_wave_lds.rs");

/// Programs whose lane reads (`v_readlane_b32` at a lane of the other host wave, in a block
/// every lane runs) that stand together in one block share their two group barriers, one LDS
/// dword each (`Lower::lane_reads`).
const BATCHED_LANE_READS: &[u64] = include!("by_hash/batched_lane_reads.rs");

/// Programs that load a 4-dword buffer view from their table only to read its record count
/// (dword 2) as a number, and use the view for nothing else (`Lower::descriptor_data`): the
/// count is the host view's size over the stride of the program's used-resource entry, as for
/// a view an instruction uses.
const COUNTED_VIEWS: &[u64] = include!("by_hash/counted_views.rs");

/// Programs whose immediate sampler is one of two constants by the branch the wave took
/// (`Lower::chosen_samplers`): each constant gets a static sampler of its own, the sample is made
/// with each at the same place and coordinates, and each channel is taken from the sample of the
/// edge the wave came into the join by. The host has no sampler handle that control flow picks
/// (neither a phi nor a select of handles), so the program does not translate otherwise. What
/// the console code does, and the places of each program: with the entries.
const CHOSEN_SAMPLERS: &[u64] = include!("by_hash/chosen_samplers.rs");

/// Programs of several console waves per group, on a host of 32-lane waves, whose LDS needs no
/// barrier beyond the console's own when each host wave runs as a wave of its own (local waves,
/// `lower::with_local_waves`): between two of the console's `s_barrier`s, every LDS dword that
/// one lane writes and another lane reads is touched only by atomics, or by one lane alone. The
/// two host waves of a console wave then keep every order the program relies on without the
/// group barriers a console wave split in two otherwise gets before its LDS accesses
/// (`lower::lds_meetings`), and the wave-wide values are the allocation idiom's, whose
/// reservation may be an atomic add on a counter in LDS (`lower::wave_local`), shared by the
/// whole group as a buffer counter is by every group. These programs' local waves reserve no
/// exchange dwords. (The host waves' own count, `wave_base`, keeps its barrier in the prologue.)
///
/// The number is the LDS the program's own arrays take, in dwords (the console allocates in
/// 512-byte steps): the dword the host waves count themselves with (`wave_base`) goes after it,
/// inside the 32 KiB a host group may have. Every form of the program gets its LDS cut to that
/// number, so the program must not reach past it: say in the entry what bounds its addresses.
const OWN_BARRIERS: &[(u64, u32)] = include!("by_hash/own_barriers.rs");

/// Pixel programs whose unordered views are all rasterizer ordered on the console (its
/// primitive-ordered section, which waits for the earlier overlapping waves before it reads
/// and writes them): every UAV handle of the program is declared rasterizer ordered
/// (`Shader::heap_handle`). What in the console code shows which views the section orders:
/// with the entries.
const ORDERED_VIEWS: &[u64] = include!("by_hash/ordered_views.rs");

/// Compute programs whose LDS atomic adds (`ds_add_u32`, `ds_add_rtn_u32`) are emitted as a
/// compare-exchange loop on the dword (`lower::Lower::lds_exchanged_add`) instead of an
/// `atomicrmw add`: the same value stored, the same old value returned, for a host driver that
/// refuses the pipeline of the program with the atomic add. What the program adds and what
/// the driver refuses: with the entries.
const EXCHANGED_ADDS: &[u64] = include!("by_hash/exchanged_adds.rs");

/// Programs whose scalar buffer reads (`s_buffer_load_dword*`) of a table's SRV at an offset
/// the code computes must stop at the title's view (`Lower::smem`): each such entry is taken
/// as a slot alone (`HostShader::slot_views`), so the host binds a raw view with the title's
/// bounds and D3D12 gives zero past it, as the console's range check does. Elsewhere the
/// entry may be served from the whole-heap view (`BYTES_IN_HEAP`), which keeps the view's
/// start but not its end. Ported from MrEikka/jaxe (`735b23a2`, GPL-3.0-or-later).
const BOUNDED_SCALAR_READS: &[u64] = include!("by_hash/bounded_scalar_reads.rs");

/// Programs whose samples of the console's 2D array dimension read a cube array: the code works
/// out a face (`v_cubeid`) and adds 8 times the slice, and the title binds a cube array view
/// (`lower`, `array_kind`). As a 2D array such a read gets nothing: the host gives a program
/// an empty view where the bound one has another shape, and far streetlamps lose their light
/// (from upstream vodka; PandaChanMan#1221). What each reads: with the entries. On unless
/// `REVIVE_CUBE_ARRAYS=0`.
const CUBE_ARRAYS: &[(u64, usize)] = include!("by_hash/cube_arrays.rs");

fn cube_arrays_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("REVIVE_CUBE_ARRAYS")
            .ok()
            .as_deref()
            .map(str::trim)
            != Some("0")
    })
}

/// The lowering details switched on for one program. The default switches nothing on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Lowering {
    /// [`ALIKE`].
    pub alike: bool,
    /// [`HALF_WAVE_LDS`].
    pub halves: bool,
    /// [`BATCHED_LANE_READS`].
    pub batch: bool,
    /// [`COUNTED_VIEWS`].
    pub counted: bool,
    /// [`CHOSEN_SAMPLERS`].
    pub chosen_samplers: bool,
    /// [`OWN_BARRIERS`]: the dwords of LDS the program's own arrays take.
    pub own_barriers: Option<u32>,
    /// [`ORDERED_VIEWS`].
    pub ordered_views: bool,
    /// [`EXCHANGED_ADDS`].
    pub exchanged_adds: bool,
    /// [`BOUNDED_SCALAR_READS`].
    pub bounded_scalar_reads: bool,
    /// [`CUBE_ARRAYS`]: the byte offset of the program's cube array sample.
    pub cube_array_sample: Option<usize>,
    /// Table view containing a scalar unsigned UAV: user-data index and table dword.
    pub uint_buffer: Option<(u8, u32)>,
}

/// The lowering details of the program in `c`.
pub(super) fn lowering(c: &Container) -> Lowering {
    lowering_of(hash(c))
}

/// `REVIVE_CLASSIFIER_UINT`: emit the shadow and raster classifiers' packed tile-flag UAV
/// (`user_data 4, dword 480`) as scalar `R32_UINT` instead of the default `float4` view.
/// Defaults to `true` on AMD hosts (where tiled shadows and shaded regions require it) and
/// `false` on NVIDIA / other hosts (where `R32_UINT` breaks tiled shadows and produces coarse
/// dark shadow blocks on RTX cards; ported from `skuza-oss/vodka` #1159 / `MiniXS` #691,
/// GPL-3.0-or-later). Set `1`/`on` or `0`/`off` to override; covered by [`crate::SWITCHES`].
pub fn classifier_uint() -> bool {
    match std::env::var("REVIVE_CLASSIFIER_UINT")
        .ok()
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("1" | "on" | "true") => true,
        Some("0" | "off" | "false") => false,
        _ => super::lower::host_is_amd(),
    }
}

fn lowering_of(h: u64) -> Lowering {
    lowering_of_with_uint(h, classifier_uint())
}

fn lowering_of_with_uint(h: u64, uint_enabled: bool) -> Lowering {
    Lowering {
        alike: ALIKE.contains(&h),
        halves: HALF_WAVE_LDS.contains(&h),
        batch: BATCHED_LANE_READS.contains(&h),
        counted: COUNTED_VIEWS.contains(&h),
        chosen_samplers: CHOSEN_SAMPLERS.contains(&h),
        own_barriers: OWN_BARRIERS.iter().find(|e| e.0 == h).map(|e| e.1),
        ordered_views: ORDERED_VIEWS.contains(&h),
        exchanged_adds: EXCHANGED_ADDS.contains(&h),
        bounded_scalar_reads: BOUNDED_SCALAR_READS.contains(&h),
        cube_array_sample: CUBE_ARRAYS
            .iter()
            .find(|e| e.0 == h && cube_arrays_on())
            .map(|e| e.1),
        // The shadow and raster classifiers access packed tile flags through R32_UINT on AMD
        // hosts; NVIDIA breaks tiled shadows under R32_UINT (vodka #1159 / MiniXS #691).
        uint_buffer: (uint_enabled
            && matches!(
                h,
                0x9991e29feaa26e3e | 0x67353810417f6c19 | 0x4e9b58cc637d9272
            ))
        .then_some((4, 480)),
    }
}

thread_local! {
    /// The lowering details of the program being emitted on this thread ([`enter_lowering`]).
    static LOWERING: std::cell::Cell<Lowering> =
        const { std::cell::Cell::new(Lowering {
            alike: false,
            halves: false,
            batch: false,
            counted: false,
            chosen_samplers: false,
            own_barriers: None,
            ordered_views: false,
            exchanged_adds: false,
            bounded_scalar_reads: false,
            cube_array_sample: None,
            uint_buffer: None,
        }) };
}

/// Restores the details that held before [`enter_lowering`] when dropped.
pub(super) struct EnteredLowering(Lowering);

impl Drop for EnteredLowering {
    fn drop(&mut self) {
        LOWERING.set(self.0);
    }
}

/// Makes `l` the current details on this thread until the result is dropped: the lowering
/// reads them ([`current_lowering`]) for every form of the program it tries.
pub(super) fn enter_lowering(l: Lowering) -> EnteredLowering {
    EnteredLowering(LOWERING.replace(l))
}

/// The lowering details of the program being emitted on this thread; none outside
/// [`enter_lowering`].
pub(super) fn current_lowering() -> Lowering {
    LOWERING.get()
}

/// Programs whose stripped forms (`ir::without_early_outs`, `ir::without_skips`, alone or under
/// the wave-wide branches) keep each `s_cbranch_execz` they leave out as a mark, and keep a wave
/// that has no lane left there from what the console does not run behind it (`ir::gone_on`,
/// `lower::Lower::gone`): at an early-out it ends; behind a skip it loads and stores nothing and
/// leaves every loop at its next test. What in the console code asks for it: with the entries.
///
/// Keyed by hash so that no other program reaches the code: CS_ClusterLightsWorldSpace
/// (d3e5b737ea7cc150), whose APPROXIMATE local-waves form also leaves early-outs out, chose
/// another form with it and stays as it was.
pub(super) const STRIPPED_GONE: &[u64] = include!("by_hash/stripped_gone.rs");

/// Whether the program in `c` is one of [`STRIPPED_GONE`].
pub(super) fn stripped_gone(c: &Container) -> bool {
    stripped_gone_of(hash(c))
}

fn stripped_gone_of(h: u64) -> bool {
    STRIPPED_GONE.contains(&h)
}

/// The hash `c` is known by, as a number (its 16 hex digits).
pub(super) fn hash(c: &Container) -> u64 {
    let h = blake3::hash(c.raw);
    u64::from_be_bytes(h.as_bytes()[..8].try_into().expect("8 bytes"))
}

/// The rule for the program in `c`, if it has one.
pub(super) fn rule(c: &Container) -> Option<Rule> {
    rule_of(hash(c))
}

fn rule_of(h: u64) -> Option<Rule> {
    rule_of_with_paired_shadows(h, crate::paired_shadows())
}

fn rule_of_with_paired_shadows(h: u64, paired_shadows: bool) -> Option<Rule> {
    if matches!(
        h,
        0x922e1d0ee1e19a85 | 0xbe6ce5d849d51127 | 0x2620_6188_6907_2a85
    ) && !paired_shadows
    {
        return (h == 0x2620_6188_6907_2a85).then_some(Rule::WaveWide);
    }
    WHOLE.iter().find(|e| e.0 == h).map(|e| e.1)
}

/// [`rules_for`] of a program no table names.
pub const NO_RULES: [u8; 32] = [0; 32];

fn feed_replacements(f: &mut Feed, rules: impl IntoIterator<Item = &'static Code>) -> bool {
    let mut any = false;
    for rule in rules {
        let Code {
            len,
            fnv,
            from,
            to,
            words,
            every_host,
        } = rule;
        f.u64(1);
        f.usize(*len);
        f.u64(*fnv);
        f.usize(*from);
        f.usize(*to);
        f.list(words, |f, &w| f.u32(w));
        f.bool(*every_host);
        any = true;
    }
    any
}

fn feed_code(f: &mut Feed, len: usize, fnv: u64) -> bool {
    let mut any = feed_replacements(f, code_rules_for(len, fnv));
    if let Some(bytes) = lds_rule(len, fnv) {
        f.u64(10);
        f.u32(bytes);
        any = true;
    }
    any
}

/// Digest of the [`CODE`], [`SUN_TILE_PACK`], [`WATER_TAPS`], and [`WIRE_SHADOWS`] rules
/// matching a program's GFX10 code `(len, fnv)` on this host; [`NO_RULES`] when none applies.
/// Runs in nanoseconds without decompressing the container, allowing the shader cache to
/// validate `CODE` rules on hit against cached `(len, fnv)` metadata.
pub fn code_rules_digest(len: usize, fnv: u64) -> [u8; 32] {
    let mut f = Feed(blake3::Hasher::new());
    if feed_code(&mut f, len, fnv) {
        *f.0.finalize().as_bytes()
    } else {
        NO_RULES
    }
}

/// Digest of all container-keyed rules (tags 2..=7: [`TABLE`], [`WHOLE`], lowering lists,
/// [`IDLE_LDS_READS`], [`STRIPPED_GONE`], and [`super::sites`]) without decompressing the
/// container's `DXIL` part; [`NO_RULES`] when none applies. Combined with [`code_rules_digest`],
/// this gives the same invalidation coverage as [`rules_for`] at zero decompression cost.
pub fn static_rules_for(container: &[u8]) -> [u8; 32] {
    let Ok(c) = Container::parse(container) else {
        return NO_RULES;
    };
    let mut f = Feed(blake3::Hasher::new());
    if feed_static_rules(&c, &mut f) {
        *f.0.finalize().as_bytes()
    } else {
        NO_RULES
    }
}

fn feed_static_rules(c: &Container, f: &mut Feed) -> bool {
    let h = hash(c);
    let mut any = false;
    // [`TABLE`], by the code's key
    let r = rules(c);
    if r != Rules::default() {
        let Rules {
            swizzle_exec,
            unread,
        } = r;
        f.u64(2);
        f.bool(swizzle_exec);
        f.list(unread, |f, u| {
            let Unread { join, from, regs } = u;
            f.usize(*join);
            f.usize(*from);
            f.list(regs, |f, &r| f.reg(r));
        });
        any = true;
    }
    // [`WHOLE`]
    if let Some(rule) = rule_of(h) {
        f.u64(3);
        f.u64(match rule {
            Rule::WaveWide => 0,
            Rule::LanePairs => 1,
            Rule::ConsoleBranches => 2,
            Rule::WaveWideMade => 3,
            Rule::LocalWaves => 4,
        });
        any = true;
    }
    // the lowering lists
    let l = lowering_of(h);
    if l != Lowering::default() {
        let Lowering {
            alike,
            halves,
            batch,
            counted,
            chosen_samplers,
            own_barriers,
            ordered_views,
            exchanged_adds,
            bounded_scalar_reads,
            cube_array_sample,
            uint_buffer,
        } = l;
        f.u64(4);
        for on in [alike, halves, batch, counted, chosen_samplers] {
            f.bool(on);
        }
        match own_barriers {
            None => f.u64(0),
            Some(dwords) => {
                f.u64(1);
                f.u32(dwords);
            }
        }
        f.bool(ordered_views);
        f.bool(exchanged_adds);
        if let Some((user_data, dword)) = uint_buffer {
            f.u64(8);
            f.u64(u64::from(user_data));
            f.u32(dword);
        }
        // Only when on, so the digest of every program the list does not name stays as it was.
        if bounded_scalar_reads {
            f.u64(9);
        }
        if let Some(offset) = cube_array_sample {
            f.u64(13);
            f.usize(offset);
        }
        any = true;
    }
    if idle_lds_reads_of(h) {
        f.u64(5);
        any = true;
    }
    if stripped_gone_of(h) {
        f.u64(6);
        any = true;
    }
    // (tag 7)
    any |= super::sites::feed(h, f);
    // (tag 12) per-shader optimization profile (`PROFILES` / `REVIVE_SHADER_PROFILES`)
    let prof = opt_profile_of(h);
    if prof != OptProfile::Auto {
        f.u64(12);
        f.u64(prof.tag());
        any = true;
    }
    any
}

/// The rules by hash that apply to the program in `container`, as one digest of their values
/// (not of their source text, so that a comment or the order of a table's entries changes
/// nothing): what each lookup above gives for it, the same lookups [`super::translate`]
/// consults, and the [`super::sites`] entry ([`super::sites::feed`]), each in a canonical
/// encoding behind a tag of its own; [`NO_RULES`] when none applies. The shader cache keys
/// each translation on it (`vx-gpu` `shader_cache`), and the tables' data files
/// (`by_hash/`, `sites/`) are not among the translator's sources ([`crate::sources`]): an
/// entry edited, added or removed changes the key of the programs it applies to and of no
/// other. What an entry's fields mean is this file's and the lowering's code, which are.
pub fn rules_for(container: &[u8]) -> [u8; 32] {
    let Ok(c) = Container::parse(container) else {
        return NO_RULES;
    };
    let mut f = Feed(blake3::Hasher::new());
    // [`CODE`] / [`SUN_TILE_PACK`] / [`WATER_TAPS`] / [`WIRE_SHADOWS`], by the code of the
    // program `translate` builds from (`NativeProgram::patched_code`), on this host.
    let mut any = super::translated_program(&c)
        .is_ok_and(|p| feed_code(&mut f, p.code.len(), code_key(&p.code)));
    any |= feed_static_rules(&c, &mut f);
    if any {
        *f.0.finalize().as_bytes()
    } else {
        NO_RULES
    }
}

/// The encoding [`rules_for`] digests: every number as 8 bytes little-endian, a list with its
/// length first, a choice by a number of its own.
pub(super) struct Feed(blake3::Hasher);

impl Feed {
    pub(super) fn u64(&mut self, v: u64) {
        self.0.update(&v.to_le_bytes());
    }

    pub(super) fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }

    pub(super) fn u32(&mut self, v: u32) {
        self.u64(u64::from(v));
    }

    pub(super) fn u8(&mut self, v: u8) {
        self.u64(u64::from(v));
    }

    pub(super) fn bool(&mut self, v: bool) {
        self.u64(u64::from(v));
    }

    pub(super) fn reg(&mut self, r: Reg) {
        match r {
            Reg::S(n) => {
                self.u64(0);
                self.u8(n);
            }
            Reg::Scc => self.u64(1),
            Reg::V(n) => {
                self.u64(2);
                self.u8(n);
            }
        }
    }

    pub(super) fn list<T>(&mut self, items: &[T], mut each: impl FnMut(&mut Self, &T)) {
        self.usize(items.len());
        for item in items {
            each(self, item);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The water-culling and plane-shot programs keep their idle lanes' LDS reads guarded
    /// (LarpCity #3531): both are in [`IDLE_LDS_READS`].
    #[test]
    fn water_culling_and_plane_shot_programs_keep_idle_lds_reads_guarded() {
        assert!(idle_lds_reads_of(0xcbf9_b65f_2249_ba96));
        assert!(idle_lds_reads_of(0xbad0_1f53_f532_48e5));
    }

    /// Each program once per table: of a hash [`TABLE`], [`WHOLE`] or [`OWN_BARRIERS`] names
    /// twice only the first entry would be read, and a list that names one twice holds a copy
    /// meant for another program. ([`CODE`] may hold several stretches of one program's code.)
    /// The tables are grouped by program family, not sorted; lookups and [`rules_for`] do not
    /// depend on the order.
    #[test]
    fn tables_name_each_program_once() {
        let tables: [(&str, Vec<u64>); 15] = [
            ("TABLE", TABLE.iter().map(|e| e.0).collect()),
            ("WHOLE", WHOLE.iter().map(|e| e.0).collect()),
            ("PROFILES", PROFILES.iter().map(|e| e.0).collect()),
            (
                "NVIDIA_PROFILES",
                NVIDIA_PROFILES.iter().map(|e| e.0).collect(),
            ),
            ("OWN_BARRIERS", OWN_BARRIERS.iter().map(|e| e.0).collect()),
            ("IDLE_LDS_READS", IDLE_LDS_READS.to_vec()),
            ("ALIKE", ALIKE.to_vec()),
            ("HALF_WAVE_LDS", HALF_WAVE_LDS.to_vec()),
            ("BATCHED_LANE_READS", BATCHED_LANE_READS.to_vec()),
            ("COUNTED_VIEWS", COUNTED_VIEWS.to_vec()),
            ("CHOSEN_SAMPLERS", CHOSEN_SAMPLERS.to_vec()),
            ("ORDERED_VIEWS", ORDERED_VIEWS.to_vec()),
            ("EXCHANGED_ADDS", EXCHANGED_ADDS.to_vec()),
            ("CUBE_ARRAYS", CUBE_ARRAYS.iter().map(|e| e.0).collect()),
            ("STRIPPED_GONE", STRIPPED_GONE.to_vec()),
        ];
        for (name, table) in tables {
            let mut seen = std::collections::HashSet::new();
            let twice: Vec<String> = table
                .iter()
                .filter(|&&h| !seen.insert(h))
                .map(|h| format!("{h:016x}"))
                .collect();
            assert!(twice.is_empty(), "{name} names {twice:?} more than once");
        }
    }

    #[test]
    fn classifier_uint_gates_only_the_three_classifiers() {
        const CLASSIFIERS: [u64; 3] = [0x9991e29feaa26e3e, 0x67353810417f6c19, 0x4e9b58cc637d9272];
        for h in CLASSIFIERS {
            assert_eq!(
                lowering_of_with_uint(h, false).uint_buffer,
                None,
                "{h:016x} off"
            );
            assert_eq!(
                lowering_of_with_uint(h, true).uint_buffer,
                Some((4, 480)),
                "{h:016x} on"
            );
        }
        assert_eq!(
            lowering_of_with_uint(0x9991e29feaa26e3f, true).uint_buffer,
            None
        );
        assert_eq!(
            lowering_of_with_uint(0x9991e29feaa26e3f, false).uint_buffer,
            None
        );
        assert!(
            crate::SWITCHES.contains(&"REVIVE_CLASSIFIER_UINT"),
            "REVIVE_CLASSIFIER_UINT must be in SWITCHES so cache keys stay isolated"
        );
    }

    #[test]
    fn lds_bytes_rule_covers_full_res_reflection_resolves() {
        assert_eq!(lds_rule(8512, 0x425f_4f8e_ab8c_7578), Some(4608));
        assert_eq!(lds_rule(9728, 0x4a91_3b36_d8c4_f41d), Some(4608));
        assert_eq!(lds_rule(8512, 0), None);
        assert_ne!(code_rules_digest(8512, 0x425f_4f8e_ab8c_7578), NO_RULES);
        assert_ne!(code_rules_digest(9728, 0x4a91_3b36_d8c4_f41d), NO_RULES);
    }

    #[test]
    fn paired_shadows_switch_gates_cascades_and_rt_classifier_and_keeps_fallbacks() {
        let paired = [
            0xab5455fc6abb804f,
            0x31d703207b51549a,
            0x1d44a723bdebbf27,
            0x65de113e23fa4fdd,
            0x466ec41d3f9d24c0,
            0x56f3bf2d9388e5a7,
            0x240cb516c1af0bc3,
            0xb4b0427232707598,
            0xabd7a22106898c66,
            0xd7db57731ada919b,
            0x804b342cb4b9d1e9,
            0x922e1d0ee1e19a85,
            0xbe6ce5d849d51127,
        ];
        for h in paired {
            assert_eq!(
                rule_of_with_paired_shadows(h, true),
                Some(Rule::LanePairs),
                "{h:016x}"
            );
            assert!(stripped_gone_of(h), "missing guarded fallback: {h:016x}");
        }
        assert_eq!(rule_of_with_paired_shadows(0x922e1d0ee1e19a85, false), None);
        assert_eq!(rule_of_with_paired_shadows(0xbe6ce5d849d51127, false), None);
        assert_eq!(
            rule_of_with_paired_shadows(0x2620_6188_6907_2a85, true),
            Some(Rule::LanePairs)
        );
        assert_eq!(
            rule_of_with_paired_shadows(0x2620_6188_6907_2a85, false),
            Some(Rule::WaveWide)
        );
        assert_eq!(
            rule_of_with_paired_shadows(0xeb9a_057a_81d1_8c42, true),
            Some(Rule::WaveWide)
        );
        assert_eq!(
            rule_of_with_paired_shadows(0x7168_dd78_1ca7_efb9, true),
            Some(Rule::WaveWide)
        );
        assert_eq!(
            rule_of_with_paired_shadows(0xd2b1_69b8_2f67_ec5b, true),
            Some(Rule::WaveWide)
        );
        assert!(crate::SWITCHES.contains(&"REVIVE_PAIRED_SHADOWS"));
    }

    #[test]
    fn profile_digest_tracks_effective_overrides() {
        let digest = |text| parse_profile_spec(text).digest();
        assert_eq!(
            digest("a=agg, b=std, a=nohoistwide"),
            digest("0xB=standard\nA=nohoistwide # same overrides")
        );
        assert_ne!(digest("a=std"), digest("a=agg"));
        assert_ne!(digest("a=std"), digest("b=std"));
        assert_ne!(digest(""), digest("*=auto"));
        assert_ne!(digest(""), digest("a=auto"));
        assert_ne!(digest("*=standard"), digest("*=standard,a=auto"));
    }

    #[test]
    fn parses_profile_specs() {
        let spec =
            "# comment\n922e1d0ee1e19a85=BalancedSinkRemat\n0xbba90b2f00000001 = agg, *=Standard\n";
        let parsed = parse_profile_spec(spec);
        assert_eq!(
            parsed.map.get(&0x922e1d0ee1e19a85),
            Some(&OptProfile::BalancedSinkRemat)
        );
        assert_eq!(
            parsed.map.get(&0xbba90b2f00000001),
            Some(&OptProfile::Aggressive)
        );
        assert_eq!(parsed.wildcard, Some(OptProfile::Standard));
    }

    #[test]
    fn profile_selection_prefers_named_over_wildcard_over_builtin() {
        let (pinned, builtin) = PROFILES[0];
        assert_eq!(parse_profile_spec("").resolve(pinned), builtin);
        assert_eq!(
            parse_profile_spec("*=std").resolve(pinned),
            OptProfile::Standard
        );
        let env = parse_profile_spec(&format!("{pinned:016x}=auto, *=agg"));
        assert_eq!(env.resolve(pinned), OptProfile::Auto);
        assert_eq!(env.resolve(1), OptProfile::Aggressive);
    }

    #[test]
    fn nvidia_profiles_take_the_place_of_the_others_on_nvidia_only() {
        for &(h, profile) in NVIDIA_PROFILES {
            assert_eq!(builtin_profile(h, true), profile);
            let others = PROFILES
                .iter()
                .find(|e| e.0 == h)
                .map_or(OptProfile::Auto, |e| e.1);
            assert_eq!(builtin_profile(h, false), others);
            assert_ne!(profile, others, "{h:016x}: no entry of its own needed");
        }
        for &(h, profile) in PROFILES
            .iter()
            .filter(|e| NVIDIA_PROFILES.iter().all(|n| n.0 != e.0))
        {
            assert_eq!(builtin_profile(h, true), profile);
        }
    }

    #[test]
    fn profile_override_is_thread_local_and_restored_even_on_unwind() {
        let pinned = PROFILES[0].0;
        let before = opt_profile_of(pinned);
        let result = with_profile_override(" AGG ", || {
            assert_eq!(current_opt_profile(), OptProfile::Auto);
            let _hash = enter_hash(pinned);
            assert_eq!(current_opt_profile(), OptProfile::Aggressive);
            let other = std::thread::spawn(move || opt_profile_of(pinned));
            assert_eq!(other.join().expect("thread"), before);
            assert_eq!(
                with_profile_override("auto", current_opt_profile),
                Some(OptProfile::Auto)
            );
            assert_eq!(current_opt_profile(), OptProfile::Aggressive);
            assert!(with_profile_override("unknown", || panic!("invalid name")).is_none());
            let caught = std::panic::catch_unwind(|| {
                with_profile_override("std", || panic!("translation fault"))
            });
            assert!(caught.is_err());
            current_opt_profile()
        });
        assert_eq!(result, Some(OptProfile::Aggressive));
        assert_eq!(opt_profile_of(pinned), before);
    }

    #[test]
    fn profile_override_reaches_the_optimizer_and_shader_cache_key() {
        use crate::emit::bitcode::{Module, Term, opt};

        let bytes = crate::emit::container::build(&[]);
        let h = hash(&Container::parse(&bytes).unwrap());
        let before = static_rules_for(&bytes);
        let run = || {
            let key = static_rules_for(&bytes);
            let _hash = enter_hash(h);
            let mut module = Module::default();
            let entry = module.new_block();
            module.terminate(entry, Term::Ret);
            module.optimise(opt::LICM);
            (module.preserve_vgpr_pressure, key)
        };
        let (baseline, baseline_key) = with_profile_override("standard", run).unwrap();
        let (no_hoist, no_hoist_key) = with_profile_override("no_hoist", run).unwrap();
        assert!(!baseline && no_hoist);
        assert_ne!(baseline_key, no_hoist_key);
        assert_eq!(static_rules_for(&bytes), before);
    }

    #[test]
    fn sun_tile_pack_and_water_taps_gate_and_key_correctly() {
        const SUN_LEN: usize = 7424;
        const SUN_FNV: u64 = 0x7c6d_ae8c_1b0c_607b;
        const SUN_EDITS: [(usize, u32); 2] = [(0x1330, 0x8709_8F14), (0x1354, 0x98AE_0809)];

        assert!(sun_tile_requested(Some("1")));
        for value in [
            None,
            Some(""),
            Some("0"),
            Some("true"),
            Some("on"),
            Some(" 1 "),
        ] {
            assert!(!sun_tile_requested(value));
        }

        let mut code = vec![0xa5; SUN_LEN];
        code[0x1330..0x1334].copy_from_slice(&0x8F09_8414u32.to_le_bytes());
        code[0x1354..0x1358].copy_from_slice(&0x882E_0908u32.to_le_bytes());
        let mut expected = code.clone();
        apply_code_rules(&mut code, code_rules_with(SUN_LEN, SUN_FNV, || false));
        assert_eq!(code, expected);
        for (at, word) in SUN_EDITS {
            expected[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
        apply_code_rules(&mut code, code_rules_with(SUN_LEN, SUN_FNV, || true));
        assert_eq!(code, expected);
        for ((at, _), text) in SUN_EDITS
            .into_iter()
            .zip(["s_and_b32 s9, s20, 15", "s_lshl4_add_u32 s46, s9, s8"])
        {
            let mut bytes = code[at..at + 4].to_vec();
            bytes.extend(0xBF81_0000u32.to_le_bytes()); // s_endpgm
            let insts = crate::gfx10::decode(&bytes).unwrap();
            assert_eq!(insts.len(), 2);
            for wave64 in [false, true] {
                assert_eq!(insts[0].text(wave64), text);
            }
        }

        // Verify WATER_TAPS matches CS_TemporalResolve2_Water only when enabled.
        const WATER_LEN: usize = 78528;
        const WATER_FNV: u64 = 0x50dd_1599_dd20_8467;
        assert_eq!(water_tap_rules(WATER_LEN, WATER_FNV, || false).count(), 0);
        assert_eq!(water_tap_rules(WATER_LEN, WATER_FNV, || true).count(), 2);

        // Verify the 3 newly added IDLE_LDS_READS entries are present.
        for h in [
            0xeb9a057a81d18c42u64,
            0x34992f2b65a789a5,
            0x67353810417f6c19,
        ] {
            assert!(idle_lds_reads_of(h), "missing IDLE_LDS_READS: {h:016x}");
        }
        // Verify the 3 newly added CODE rules match their `(len, fnv)` keys.
        assert_eq!(
            code_rules_with(29632, 0x40c3_10aa_bce1_82f4, || false).count(),
            2
        );
        assert_eq!(
            code_rules_with(32896, 0x342a_9848_c7dc_1377, || false).count(),
            2
        );
        assert!(
            CODE.iter()
                .filter(|r| r.len == 2112 && r.fnv == 0x377a_8d97_4fb8_631f)
                .count()
                == 2
        );
        assert!(crate::SWITCHES.contains(&"REVIVE_SUN_TILE_PACK"));
        assert!(crate::SWITCHES.contains(&"REVIVE_WATER_TAPS"));
        assert!(crate::SWITCHES.contains(&"REVIVE_CUBE_ARRAYS"));
    }

    /// `REVIVE_WIRE_SHADOWS` (default off for console shadow parity; opt-in via `1`/`on`)
    /// adds one rule to `MSNC_VS_Cable_Cascade` (`7eefb872d56bb1d8`) and nothing to any
    /// other program. What it leaves for the code after `0x4e8`: the cascade VP matrix in
    /// `s[4:19]`, and the moved position in `v3`, `v2` and `v1`, with `0x4c4..0x4e8`
    /// padded with `s_nop`.
    #[test]
    fn wire_shadows_turns_cable_ribbon_to_sun_and_matches_only_its_program() {
        use std::ffi::OsStr;

        // Default-off opt-in switch parsing preserves console wire shadow widths unless requested.
        assert!(!opt_in_value(None));
        for off in [
            "", " ", "0", " 0 ", "off", "OFF", "false", "False", "no", "NO", "2",
        ] {
            assert!(
                !opt_in_value(Some(OsStr::new(off))),
                "{off:?} should stay disabled"
            );
        }
        for on in ["1", " 1 ", "on", "ON", "true", "True", "yes", "YES"] {
            assert!(opt_in_value(Some(OsStr::new(on))), "{on:?} should enable");
        }
        assert!(
            crate::SWITCHES.contains(&"REVIVE_WIRE_SHADOWS"),
            "REVIVE_WIRE_SHADOWS must be in SWITCHES so cache keys stay isolated"
        );

        let [rule] = WIRE_SHADOWS else {
            panic!("WIRE_SHADOWS must contain the single MSNC_VS_Cable_Cascade stretch");
        };
        assert_eq!(rule.len, 1856);
        assert_eq!(rule.fnv, 0xb123_78ff_e9f0_4728);
        assert_eq!((rule.from, rule.to), (0x418, 0x4e8));
        assert!(rule.every_host && rule.to <= rule.len);
        assert_eq!(rule.words.len(), 43);
        assert!(rule.words.len() * 4 <= rule.to - rule.from);

        // Every patched instruction decodes cleanly in Wave64 (and Wave32).
        let code_bytes: Vec<u8> = rule
            .words
            .iter()
            .chain(&[0xBF81_0000])
            .flat_map(|w| w.to_le_bytes())
            .collect();
        let text: Vec<String> = crate::gfx10::decode(&code_bytes)
            .unwrap()
            .iter()
            .map(|i| i.text(true))
            .collect();
        assert_eq!(text.len(), 31, "{text:#?}");
        assert!(
            text[0].starts_with("s_buffer_load_dwordx16 s[4:19], s[4:7]"),
            "{}",
            text[0]
        );
        // Key constants: 2 cm radius cap, 1e-20 cross-length guard, 1.01/640 half-texel,
        // 0.1 m (~50 m cascade) cutoff, 1.2x natural width floor.
        for lit in [
            0x3CA3_D70Au32,
            0x1E3C_E508,
            0x3ACE_D917,
            0.1f32.to_bits(),
            1.2f32.to_bits(),
        ] {
            assert!(rule.words.contains(&lit), "missing literal {lit:#010x}");
        }
        assert!((f32::from_bits(0x3ACE_D917) * 640.0 - 1.01).abs() < 1e-3);
        assert_eq!(
            text[27..],
            [
                "v_fmac_f32 v3, v6, v4",
                "v_fmac_f32 v2, v7, v4",
                "v_fmac_f32 v1, v8, v4",
                "s_endpgm",
            ]
        );

        // Applying the rule patches only 0x418..0x4e8 (words + S_NOP tail) and leaves
        // every surrounding byte untouched.
        let orig = vec![0xA5u8; rule.len];
        let mut patched = orig.clone();
        apply_code_rules(
            &mut patched,
            wire_shadow_rules(rule.len, rule.fnv, || false),
        );
        assert_eq!(patched, orig);
        apply_code_rules(&mut patched, wire_shadow_rules(rule.len, rule.fnv, || true));
        assert_eq!(&patched[..rule.from], &orig[..rule.from]);
        assert_eq!(&patched[rule.to..], &orig[rule.to..]);
        let words_end = rule.from + rule.words.len() * 4;
        for (i, &w) in rule.words.iter().enumerate() {
            let at = rule.from + i * 4;
            assert_eq!(&patched[at..at + 4], &w.to_le_bytes());
        }
        for at in (words_end..rule.to).step_by(4) {
            assert_eq!(&patched[at..at + 4], &S_NOP.to_le_bytes());
        }

        // Exact (len, fnv) matching and digest isolation: no other rule or length-1856
        // candidate can ever match.
        for (on, count) in [(true, 1), (false, 0)] {
            assert_eq!(wire_shadow_rules(rule.len, rule.fnv, || on).count(), count);
            assert_eq!(wire_shadow_rules(rule.len, rule.fnv ^ 1, || on).count(), 0);
            assert_eq!(wire_shadow_rules(rule.len + 4, rule.fnv, || on).count(), 0);
            assert_eq!(wire_shadow_rules(rule.len - 4, rule.fnv, || on).count(), 0);
        }
        let others = CODE
            .iter()
            .chain(SUN_TILE_PACK)
            .chain(WATER_TAPS)
            .map(|r| (r.len, r.fnv))
            .chain(LDS_BYTES.iter().map(|&(l, f, _)| (l, f)));
        let synthetic = (0..20_000u32).map(|i| (rule.len, code_key(&i.to_le_bytes())));
        for (len, fnv) in others.chain(synthetic) {
            assert_eq!(
                wire_shadow_rules(len, fnv, || true).count(),
                0,
                "unexpected match: {len} {fnv:#x}"
            );
        }

        let mut f_on = Feed(blake3::Hasher::new());
        assert!(feed_replacements(
            &mut f_on,
            wire_shadow_rules(rule.len, rule.fnv, || true)
        ));
        let mut f_off = Feed(blake3::Hasher::new());
        assert!(!feed_replacements(
            &mut f_off,
            wire_shadow_rules(rule.len, rule.fnv, || false)
        ));
        if std::env::var_os("REVIVE_WIRE_SHADOWS").is_none() {
            assert_eq!(code_rules_digest(rule.len, rule.fnv), NO_RULES);
        }
    }
}

#[cfg(test)]
mod cube_array_tests {
    use super::{CUBE_ARRAYS, cube_arrays_on, lowering_of};

    #[test]
    fn far_lamp_programs_sample_a_cube_array_at_their_offset() {
        assert_eq!(CUBE_ARRAYS.len(), 6);
        for &(h, offset) in CUBE_ARRAYS {
            assert_eq!(
                lowering_of(h).cube_array_sample,
                cube_arrays_on().then_some(offset)
            );
        }
        assert_eq!(lowering_of(0).cube_array_sample, None);
    }
}
