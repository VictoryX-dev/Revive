//! Differential GPU bit-compare of two translations of the same console program.
//!
//! Why: every rewrite behind `REVIVE_EXACT_OPT` must give the same bits as the translation
//! without it, for every input. The proof is the case analysis that comes with each rewrite;
//! this test is the check that the proof and its implementation agree, with a D3D12 device's
//! shader compiler in the loop (WARP's; the card's, amdxc, with `VX_DIFF_ADAPTER=hw`), which
//! no CPU-side test covers. It translates each
//! program twice in this process ([`emit::with_exact_opt`]: side A with the switch off, side B
//! on), binds both DXILs to the same synthetic inputs, runs them, and compares every byte they
//! can write. Each side runs twice, in turns (A, B, A, B): an output that differs between two
//! runs of one side (the lanes a wave holds, atomics, races between groups) is reported and
//! left out of that seed's comparison instead of being taken for a rewrite's fault; every
//! other output must be equal in every byte.
//!
//! Run in release, by default on the software adapter (WARP):
//!
//! ```text
//! VX_DIFF_PROGRAMS=<dir with <hash>.bin containers | file[;file...]>
//! cargo test --release -p vx-shader --features host --test gpu_diff -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Why WARP by default: the inputs are made up, and a title program fed made-up data can read
//! out of bounds, through a descriptor of the wrong kind or loop for a long time. WARP answers
//! that with an error or a slow run; a card can answer it with a GPU hang, a TDR and a driver
//! reset for the whole desktop (an earlier version of this test, run on the card, reset the
//! driver twice). WARP runs the same DXIL as the card would, by the DXIL rules, which is what
//! an exact rewrite must keep.
//!
//! - `VX_DIFF_ADAPTER`: `warp` (default) or `hw`, the default hardware adapter (the host
//!   compiler, amdxc, in the loop). `hw` runs only the programs a WARP run recorded as
//!   finished (`VX_DIFF_FINISHED`, required with `hw`), with 1 seed and 2x2x1 groups unless
//!   set, and stops at the first lost device without running anything more. Never with the
//!   game running.
//! - `VX_DIFF_FINISHED`: a file of program names, one per line. A WARP run adds each program
//!   that ran to the end there; a `hw` run runs only those.
//! - `VX_DIFF_HOST`: what the translator translates for: `adapter` (default: the adapter the
//!   test runs on, as `vx-gpu` would) or `rdna4` (an RX 9070 XT: AMD, RDNA 4, waves of 64,
//!   native 16-bit ops), so the AMD forms of the translation run on WARP too.
//!
//! - `VX_DIFF_SEEDS`: how many input sets (`8`: seeds 0..8), a list (`3,7,11`) or a range
//!   (`16..32`); default 8. Seed `s` takes special floats (±0, denormals, ±Inf, NaN payloads,
//!   huge and tiny values) with a probability of 1/32, 1/8, 1/4 or 1/2 by `s % 4`; seeds with
//!   `s % 8 >= 4` take tame data (mostly small whole numbers and floats in [0, 1]), so that
//!   stores a program guards with sizes from its data are reached too.
//! - `VX_DIFF_A` / `VX_DIFF_B`: `REVIVE_EXACT_OPT` of each side (default `0` / `1`).
//!   `VX_DIFF_B=0` compares the baseline with itself: the harness's own check.
//! - `VX_DIFF_PROFILE_B`: WARP only. Compare the normal profile against this override,
//!   with the production `emit::exact_opt()` setting on both sides (ignores `VX_DIFF_A/B`).
//!   Each file must contain exactly one compute container, with its 16 lowercase hex
//!   program hash as the file stem. Proofs accept 1 to 4096 distinct seeds.
//!   Each program emits a `TUNE_PROOF` line. Passing requires different DXIL, every output
//!   stable and bit-identical on every seed, and at least one output per seed that differs
//!   from its initial contents and is not all zero. Skips and partial runs fail the test.
//! - `VX_DIFF_ATTRS`: the pixel programs' vertex attributes: `flat` (one value per draw, the
//!   same at every corner), `vary` (random per corner), or by default flat for even seeds and
//!   varied for odd ones. A console program may read a lane's value as the wave's (the
//!   console keeps it in a scalar register): with varied attributes that is the first lane's,
//!   and which pixels share a wave changes from run to run.
//! - `VX_DIFF_GROUPS`: compute dispatch `x,y,z` (default `4,4,1`); `VX_DIFF_SIZE`: the pixel
//!   programs' square target in pixels (default 64); `VX_DIFF_SHOW`: differences listed per
//!   output (default 8).
//! - `VX_DIFF_DUMP`: a directory to write both DXIL containers to (`<name>.a.dxil`,
//!   `<name>.b.dxil`); `VX_DIFF_TRANSLATE_ONLY`: translate and compare the DXIL, run nothing.
//!
//! What is bound (what `vx-gpu` binds at run time, with made-up contents): user data (root
//! constants random; a view table's dword the byte offset of its list in `t252` times 8; a
//! sampler table's its first sampler's index times 16; the group base 0; promoted-view shifts
//! random), the lists (`t252`: each entry's word the heap slot of a view of the kind the
//! translation makes of it ([`emit::take_last_heap_kinds`]), or for a raw view read only as
//! bytes, now and then the word that names bytes in the heap view, `BYTES_IN_HEAP`), the heap
//! view (`heap_view_slot`), view strides (`t255`) and shifts (`t253`, random 0/4/8/12 for raw
//! views), promoted CBVs / SRVs / table SRVs / bundles / table UAVs / samplers, direct
//! constants, root views, immediate samplers (the translation's own), and for pixel programs
//! a vertex shader that passes on per-corner attributes over a full-screen quad
//! ([`vx_shader::emit::host::passthrough_vs`]). Writable resources (UAVs, render targets,
//! depth) start with random contents too, so a write of the value already there still counts
//! as unwritten only where it really is.
//!
//! Views a program picks from the heap at a slot it computes from its data (root type
//! `ResourceHeap`): made-up data makes that any slot of the title's, and a view of the wrong
//! kind there is undefined (WARP removes the device or stalls; on a card this is what hung the
//! GPU). Both sides are translated with such a handle reading a slot of its own per kind
//! ([`emit::with_pinned_heap_picks`]), where the test puts a view of that kind; what the
//! program computes of the slot is left out of the comparison, nothing else. On a device
//! whose waves cannot be of the size a translation declares (WARP has waves of 4 lanes),
//! both sides are translated without the declaration ([`emit::with_undeclared_wave_size`]):
//! the code is the same, its cross-lane results are the device's, the same for both sides.
//! The root views' address range (4 GiB past each, a 32-bit offset) is a reservation that
//! reads zeros where nothing is mapped; WARP reserves at most about 4,032 MiB, so a read in
//! the last ~64 MiB of that range would remove the WARP device (reported, not hidden).
//!
//! Not run (reported as skipped with the reason): vertex and mesh programs; programs that read
//! title memory by address (`t254` pages, view addresses in user data); programs that pick
//! views from the heap by root constants (`root_indexed_views`) or through a handle that may
//! take either a table's view or a slot computed from data; a list entry taken as views that
//! are no one view (a buffer and a texture, a shader view and a UAV; one view read through
//! handles of several kinds is bound once, see `entry_kind`); multisampled or ray-tracing
//! views. A comparison sampler picked from a sampler table gets a plain sampler here
//! (undefined on the host); none of the translations this was written for has one.

#![cfg(all(windows, feature = "host"))]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use vx_shader::emit::host::{Host, VertexElement};
use vx_shader::emit::{self, HostShader, UserData};
use vx_shader::{Container, FourCC, HwStage, NativeProgram, ResourceType, RootType};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

/// Descriptors in the view heap, as `vx-gpu` makes them on every host (`PORTABLE_VIEWS`): the
/// translation clamps computed indices to the last one, so the heap must be this large.
const HEAP_VIEWS: u32 = 1_000_000;
/// The null slot at the heap's end (`set_view_heap_limit`).
const NULL_SLOT: u32 = HEAP_VIEWS - 1;
/// Where the title's slots end (`vx-gpu` `descriptor::host::title_end`): a null slot, the heap
/// view right after it (`emit::heap_view_slot`).
const TITLE_END: u32 = HEAP_VIEWS - 2 - (1 << 17) - (1 << 18);
/// The first slot of the test's own views: past the title's slots, the null slot at their end
/// and the heap view. A slot the program computes from its data stops at the null slot
/// ([`emit::HEAP_PICKED`]), so it never lands on one of these, whose kinds it does not take.
const PLAN_FIRST: u32 = TITLE_END + 2;
/// The first of the slots the translation reads views picked by data from
/// ([`emit::with_pinned_heap_picks`]); the test's own views lie below it.
const PIN_BASE: u32 = PLAN_FIRST + 8192;
/// Samplers in the sampler heap; each sampler table takes [`SAMPLER_SPAN`] of them.
const SAMPLERS: u32 = 2048;
const SAMPLER_SPAN: u32 = 256;
/// Words of each view table's list in `t252`.
const LIST_ENTRIES: u32 = 4096;
/// Bytes of the heap view (title memory read in place).
const HEAP_VIEW_BYTES: u64 = 1 << 20;
/// Bytes of a buffer view; root views (no bounds on the host) get [`ROOT_SLACK`] more.
const BUFFER_BYTES: u64 = 1 << 16;
const ROOT_SLACK: u64 = 1 << 16;
/// Bytes of a root view of the title's (an address the title sets; no bounds on the host).
const TITLE_ROOT_BYTES: u64 = 1 << 20;

// ---------------------------------------------------------------------------------------
// Settings

struct Settings {
    programs: Vec<PathBuf>,
    seeds: Vec<u64>,
    sides: [bool; 2],
    profile_b: Option<String>,
    groups: [u32; 3],
    size: u32,
    show: usize,
    /// Flat attributes: always (`Some(true)`), never, or for even seeds.
    flat: Option<bool>,
    /// `VX_DIFF_ADAPTER=hw`: the hardware adapter instead of WARP.
    hardware: bool,
    /// `VX_DIFF_HOST=rdna4`: translate as for an RDNA 4 card, whatever the adapter.
    as_rdna4: bool,
    /// `VX_DIFF_FINISHED`: the record of programs that ran to the end on WARP.
    finished: Option<PathBuf>,
}

fn settings() -> Result<Option<Settings>, String> {
    let hardware = match std::env::var("VX_DIFF_ADAPTER").ok().as_deref().map(str::trim) {
        None | Some("" | "warp") => false,
        Some("hw") => true,
        Some(other) => return Err(format!("VX_DIFF_ADAPTER={other}: `warp` or `hw`")),
    };
    let as_rdna4 = match std::env::var("VX_DIFF_HOST").ok().as_deref().map(str::trim) {
        None | Some("" | "adapter") => false,
        Some("rdna4") => true,
        Some(other) => return Err(format!("VX_DIFF_HOST={other}: `adapter` or `rdna4`")),
    };
    let finished = std::env::var_os("VX_DIFF_FINISHED").map(PathBuf::from);
    if hardware && finished.as_ref().is_none_or(|f| !f.is_file()) {
        return Err("VX_DIFF_ADAPTER=hw runs only programs that finished on WARP: set VX_DIFF_FINISHED to the file a WARP run wrote".into());
    }
    let profile_b = match std::env::var("VX_DIFF_PROFILE_B") {
        Err(std::env::VarError::NotPresent) => None,
        Err(e) => return Err(format!("VX_DIFF_PROFILE_B: {e}")),
        Ok(value) => {
            if hardware {
                return Err("VX_DIFF_PROFILE_B requires WARP".into());
            }
            let profile = value.trim();
            emit::with_profile_override(profile, || ())
                .ok_or_else(|| format!("unknown VX_DIFF_PROFILE_B={profile:?}"))?;
            Some(profile.to_owned())
        }
    };
    let Some(set) = settings_of_programs(profile_b)? else {
        return Ok(None);
    };
    let mut set = Settings { hardware, as_rdna4, finished, ..set };
    if hardware {
        // Small by default on the card: one input set, four groups.
        if std::env::var_os("VX_DIFF_SEEDS").is_none() {
            set.seeds = vec![0];
        }
        if std::env::var_os("VX_DIFF_GROUPS").is_none() {
            set.groups = [2, 2, 1];
        }
    }
    Ok(Some(set))
}

/// The names a WARP run recorded as finished ([`Settings::finished`]).
fn finished_names(path: &Path) -> BTreeSet<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

fn settings_of_programs(profile_b: Option<String>) -> Result<Option<Settings>, String> {
    let Ok(programs) = std::env::var("VX_DIFF_PROGRAMS") else {
        if profile_b.is_some() {
            return Err("VX_DIFF_PROFILE_B requires VX_DIFF_PROGRAMS".into());
        }
        return Ok(None);
    };
    let mut paths = Vec::new();
    for part in programs.split([';', ',']).map(str::trim).filter(|p| !p.is_empty()) {
        let p = PathBuf::from(part);
        if p.is_dir() {
            let entries = std::fs::read_dir(&p).map_err(|e| format!("VX_DIFF_PROGRAMS {}: {e}", p.display()))?;
            let mut found = Vec::new();
            for entry in entries {
                let path = match entry {
                    Ok(entry) => entry.path(),
                    Err(e) if profile_b.is_some() => return Err(format!("VX_DIFF_PROGRAMS {}: {e}", p.display())),
                    Err(_) => continue,
                };
                if path.extension().is_some_and(|x| x == "bin") {
                    found.push(path);
                }
            }
            if profile_b.is_some() && found.is_empty() {
                return Err(format!("VX_DIFF_PROGRAMS {}: no .bin programs", p.display()));
            }
            found.sort();
            paths.extend(found);
        } else {
            paths.push(p);
        }
    }
    let seed_spec = match std::env::var("VX_DIFF_SEEDS") {
        Err(e @ std::env::VarError::NotUnicode(_)) if profile_b.is_some() => return Err(format!("VX_DIFF_SEEDS: {e}")),
        spec => spec.ok(),
    };
    let side = |name: &str, default: bool| match std::env::var(name).ok().as_deref().map(str::trim) {
        Some("0") => false,
        Some("1") => true,
        _ => default,
    };
    let (seeds, sides) = if profile_b.is_some() {
        if paths.is_empty() {
            return Err("VX_DIFF_PROFILE_B requires at least one program".into());
        }
        (parse_proof_seeds(seed_spec.as_deref())?, [emit::exact_opt(); 2])
    } else {
        (parse_seeds(seed_spec.as_deref()), [side("VX_DIFF_A", false), side("VX_DIFF_B", true)])
    };
    let groups = std::env::var("VX_DIFF_GROUPS")
        .ok()
        .and_then(|g| {
            let v: Vec<u32> = g.split(',').filter_map(|x| x.trim().parse().ok()).collect();
            (v.len() == 3 && v.iter().all(|&x| (1..=65535).contains(&x))).then(|| [v[0], v[1], v[2]])
        })
        .unwrap_or([4, 4, 1]);
    let number = |name: &str, default: usize| {
        std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
    };
    Ok(Some(Settings {
        programs: paths,
        seeds,
        sides,
        profile_b,
        groups,
        size: number("VX_DIFF_SIZE", 64).clamp(8, 1024) as u32,
        show: number("VX_DIFF_SHOW", 8),
        flat: match std::env::var("VX_DIFF_ATTRS").ok().as_deref().map(str::trim) {
            Some("flat") => Some(true),
            Some("vary") => Some(false),
            _ => None,
        },
        hardware: false,
        as_rdna4: false,
        finished: None,
    }))
}

/// `VX_DIFF_SEEDS`: a count, a list or a range; 8 seeds by default (wild and tame data).
fn parse_seeds(value: Option<&str>) -> Vec<u64> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return (0..8).collect();
    };
    if let Some((a, b)) = v.split_once("..") {
        let (a, b) = (a.trim().parse().unwrap_or(0), b.trim().parse().unwrap_or(4));
        return (a..b).collect();
    }
    if v.contains(',') {
        return v.split(',').filter_map(|s| s.trim().parse().ok()).collect();
    }
    (0..v.parse().unwrap_or(8)).collect()
}

const MAX_PROOF_SEEDS: usize = 4096;

/// A proof must cover exactly the requested inputs. Bound counts before expanding ranges.
fn parse_proof_seeds(spec: Option<&str>) -> Result<Vec<u64>, String> {
    let Some(spec) = spec else { return Ok(parse_seeds(None)) };
    let invalid = || {
        format!("VX_DIFF_SEEDS must specify 1 to {MAX_PROOF_SEEDS} distinct seeds for a profile proof")
    };
    let number = |s: &str| s.trim().parse::<u64>().map_err(|_| invalid());
    let (start, end) = if let Some((a, b)) = spec.split_once("..") {
        (number(a)?, number(b)?)
    } else if spec.contains(',') {
        let mut seeds = Vec::new();
        let mut seen = BTreeSet::new();
        for item in spec.split(',') {
            let seed = number(item)?;
            if seeds.len() == MAX_PROOF_SEEDS || !seen.insert(seed) {
                return Err(invalid());
            }
            seeds.push(seed);
        }
        return Ok(seeds);
    } else {
        (0, number(spec)?)
    };
    if end <= start || end - start > MAX_PROOF_SEEDS as u64 {
        return Err(invalid());
    }
    Ok((start..end).collect())
}

#[test]
fn seeds_parse_as_count_list_or_range() {
    assert_eq!(parse_seeds(None), [0, 1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(parse_seeds(Some("2")), [0, 1]);
    assert_eq!(parse_seeds(Some("3, 7,11")), [3, 7, 11]);
    assert_eq!(parse_seeds(Some("5..8")), [5, 6, 7]);
}

#[test]
fn profile_seeds_cannot_fall_back_or_drop_inputs() {
    for spec in ["0", "7..7", "7..2", "bad..2", "..2", "2..", "3,bad,7", "3,", "2,2", ""] {
        assert!(parse_proof_seeds(Some(spec)).is_err(), "{spec:?}");
    }
    for spec in [None, Some("2"), Some("11, 3,7"), Some("5..8")] {
        assert_eq!(parse_proof_seeds(spec).unwrap(), parse_seeds(spec));
    }
}

#[test]
fn profile_seeds_bound_expansion_without_limiting_seed_ids() {
    let max = u64::MAX;
    let too_many = MAX_PROOF_SEEDS + 1;
    for spec in [
        max.to_string(),
        format!("0..{max}"),
        format!("bad..{max}"),
        format!("1..{}", too_many + 1),
    ] {
        assert!(parse_proof_seeds(Some(&spec)).is_err(), "{spec}");
    }
    let list = (0..too_many).map(|s| s.to_string()).collect::<Vec<_>>().join(",");
    assert!(parse_proof_seeds(Some(&list)).is_err());
    assert_eq!(parse_proof_seeds(Some(&MAX_PROOF_SEEDS.to_string())).unwrap().len(), MAX_PROOF_SEEDS);
    assert_eq!(parse_proof_seeds(Some(&format!("{}..{max}", max - 2))).unwrap(), [max - 2, max - 1]);
    assert_eq!(parse_proof_seeds(Some(&format!("{max},0"))).unwrap(), [max, 0]);
    assert_eq!(parse_seeds(Some(&too_many.to_string())).len(), too_many);
}

// ---------------------------------------------------------------------------------------
// Data

/// SplitMix64, seeded by the run's seed and the name of what it fills: the same bytes for both
/// sides and every run of a seed, other bytes for every resource.
#[derive(Clone)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64, what: &str) -> Self {
        let mut h = 0xcbf2_9ce4_8422_2325u64 ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        for b in what.bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        Rng(h)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u32) -> u32 {
        (self.next() % u64::from(n.max(1))) as u32
    }

    /// A float in `[lo, hi)`, as bits.
    fn float(&mut self, lo: f32, hi: f32) -> u32 {
        let t = self.below(1 << 24) as f32 / (1u32 << 24) as f32;
        (lo + (hi - lo) * t).to_bits()
    }

    /// A dword for data: small integers, ordinary and whole floats, any bits, and with a probability
    /// of 1/32, 1/8, 1/4 or 1/2 by `chaos % 4` a special float. With `chaos % 8 >= 4`, tame
    /// data: mostly small whole numbers and floats in [0, 1], specials 1 in 16. Why: a program
    /// that checks a thread or an index against sizes read from its data writes nothing when
    /// they are huge, so wild data alone leaves its stores, and what feeds them, unchecked.
    fn word(&mut self, chaos: u64) -> u32 {
        if chaos % 8 >= 4 {
            if self.below(16) == 0 {
                return self.special();
            }
            return match self.below(8) {
                0..=2 => self.below(64),
                3 => (self.below(65) as f32).to_bits(),
                _ => self.float(0.0, 1.0),
            };
        }
        let rarity = [32, 8, 4, 2][(chaos % 4) as usize];
        if self.below(rarity) == 0 {
            return self.special();
        }
        match self.below(20) {
            0..=3 => self.below(16),
            4..=5 => self.below(1024),
            6..=9 => self.float(0.0, 1.0),
            10..=11 => self.float(-1.0, 1.0),
            12..=13 => self.float(-1000.0, 1000.0),
            // Whole numbers as floats: sizes and counts a program checks a thread against.
            14..=15 => (self.below(2049) as f32).to_bits(),
            16 => [1.0f32, -1.0, 0.5, 2.0][self.below(4) as usize].to_bits(),
            _ => self.next() as u32,
        }
    }

    /// ±0, denormals, ±Inf, quiet and signalling NaNs with payloads, huge and tiny normals,
    /// ±FLT_MAX, the smallest denormal and normal, all ones.
    fn special(&mut self) -> u32 {
        let sign = (self.next() as u32) & 0x8000_0000;
        match self.below(12) {
            0 => 0,
            1 => 0x8000_0000,
            2 => sign | (1 + self.below(0x7f_fffe)),
            3 => sign | 0x7f80_0000,
            4 => sign | 0x7fc0_0000 | self.below(0x40_0000),
            5 => sign | 0x7f80_0000 | (1 + self.below(0x3f_fffe)),
            6 => sign | ((0xf0 + self.below(15)) << 23) | self.below(0x80_0000),
            7 => sign | ((1 + self.below(8)) << 23) | self.below(0x80_0000),
            8 => sign | 0x7f7f_ffff,
            9 => sign | 1,
            10 => sign | 0x0080_0000,
            _ => 0xffff_ffff,
        }
    }

    fn bytes(&mut self, n: usize, chaos: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(n.next_multiple_of(4));
        while out.len() < n {
            out.extend_from_slice(&self.word(chaos).to_le_bytes());
        }
        out.truncate(n);
        out
    }
}

#[test]
fn data_is_the_same_for_a_seed_and_name_and_has_specials() {
    let a = Rng::new(3, "x").bytes(4096, 3);
    assert_eq!(a, Rng::new(3, "x").bytes(4096, 3));
    assert_ne!(a, Rng::new(3, "y").bytes(4096, 3));
    assert_ne!(a, Rng::new(4, "x").bytes(4096, 3));
    let words: Vec<u32> = a.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    let f = |w: &u32| f32::from_bits(*w);
    assert!(words.iter().any(|w| f(w).is_nan()));
    assert!(words.iter().any(|w| f(w).is_infinite()));
    assert!(words.iter().any(|w| f(w).is_subnormal()));
    assert!(words.contains(&0x8000_0000));
}

// ---------------------------------------------------------------------------------------
// What a binding holds

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Shape {
    Tex1D,
    Tex2D,
    Tex3D,
    Cube,
    Tex1DArray,
    Tex2DArray,
    CubeArray,
    Typed,
    Raw,
    Structured(u32),
    Constants,
}

/// A view: its shape, whether writable, and its channels' DXIL component type and count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ViewKind {
    shape: Shape,
    uav: bool,
    comp: u8,
    count: u8,
}

impl ViewKind {
    const RAW: ViewKind = ViewKind { shape: Shape::Raw, uav: false, comp: 0, count: 0 };

    /// The view a handle with DXIL resource properties `props` needs.
    fn of_props((p0, p1): (u32, u32)) -> Result<ViewKind, String> {
        let uav = p0 & 0x1000 != 0;
        let (comp, count) = ((p1 & 0xff) as u8, ((p1 >> 8) & 0xff) as u8);
        let shape = match p0 & 0xff {
            1 => Shape::Tex1D,
            2 => Shape::Tex2D,
            4 => Shape::Tex3D,
            5 => Shape::Cube,
            6 => Shape::Tex1DArray,
            7 => Shape::Tex2DArray,
            9 => Shape::CubeArray,
            10 => Shape::Typed,
            11 => return Ok(ViewKind { uav, ..ViewKind::RAW }),
            12 => Shape::Structured(p1.max(4)),
            13 => return Ok(ViewKind { shape: Shape::Constants, uav: false, comp: 0, count: 0 }),
            k => return Err(format!("a view of DXIL resource kind {k} (props {p0:#x}, {p1:#x})")),
        };
        Ok(ViewKind { shape, uav, comp, count: count.max(1) })
    }

    /// A promoted table view's (`dxil_shape`, bit 0x80 unsigned).
    fn of_promoted(encoded: u8, uav: bool) -> Result<ViewKind, String> {
        let comp = if encoded & 0x80 != 0 { 5 } else { 9 };
        let k = Self::of_props((u32::from(encoded & 0x7f), 0x400 | comp))?;
        Ok(ViewKind { uav, ..k })
    }

    fn format(self) -> DXGI_FORMAT {
        match (self.comp, self.count) {
            (6 | 7, _) => DXGI_FORMAT_R32G32_UINT,
            (5, 1) => DXGI_FORMAT_R32_UINT,
            (4, 1) => DXGI_FORMAT_R32_SINT,
            (9, 1) => DXGI_FORMAT_R32_FLOAT,
            (5, _) => DXGI_FORMAT_R32G32B32A32_UINT,
            (4, _) => DXGI_FORMAT_R32G32B32A32_SINT,
            _ => DXGI_FORMAT_R32G32B32A32_FLOAT,
        }
    }

    /// What `vx-gpu` keeps for the view in the strides table (`descriptor::host::view_stride`
    /// and `view_kind`).
    fn stride_word(self) -> u32 {
        match self.shape {
            Shape::Raw => 1,
            Shape::Structured(s) => s,
            Shape::Typed => {
                let bytes = texel_bytes(self.format());
                let integer = match self.comp {
                    5 | 7 => emit::VIEW_INTEGER,
                    4 | 6 => emit::VIEW_INTEGER | emit::VIEW_SIGNED,
                    _ => 0,
                };
                bytes | integer
            }
            Shape::Constants => emit::VIEW_CONSTANT,
            _ => 0,
        }
    }
}

fn texel_bytes(f: DXGI_FORMAT) -> u32 {
    match f {
        DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R32_SINT | DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_D32_FLOAT => 4,
        DXGI_FORMAT_R32G32_UINT | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => 8,
        _ => 16,
    }
}

#[test]
fn view_kinds_follow_dxil_resource_properties() {
    let tex = ViewKind::of_props((2, 0x409)).unwrap();
    assert_eq!((tex.shape, tex.uav, tex.format()), (Shape::Tex2D, false, DXGI_FORMAT_R32G32B32A32_FLOAT));
    let rw = ViewKind::of_props((0x1002, 0x105)).unwrap();
    assert_eq!((rw.shape, rw.uav, rw.format()), (Shape::Tex2D, true, DXGI_FORMAT_R32_UINT));
    assert_eq!(ViewKind::of_props((0x100b, 0)).unwrap(), ViewKind { uav: true, ..ViewKind::RAW });
    assert_eq!(ViewKind::of_props((12, 24)).unwrap().shape, Shape::Structured(24));
    assert!(ViewKind::of_props((3, 0x409)).is_err(), "multisampled");
    assert!(ViewKind::of_props((16, 0)).is_err(), "ray-tracing structure");
    let promoted = ViewKind::of_promoted(0x80 | 10, false).unwrap();
    assert_eq!((promoted.shape, promoted.format()), (Shape::Typed, DXGI_FORMAT_R32G32B32A32_UINT));
    assert_eq!(promoted.stride_word(), 16 | emit::VIEW_INTEGER);
}

// ---------------------------------------------------------------------------------------
// The device

struct Gpu {
    host: Host,
    queue: ID3D12CommandQueue,
    alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    fence_value: u64,
    views: ID3D12DescriptorHeap,
    samplers: ID3D12DescriptorHeap,
    rtvs: ID3D12DescriptorHeap,
    dsvs: ID3D12DescriptorHeap,
    view_step: usize,
    sampler_step: usize,
    rtv_step: usize,
    name: String,
    /// Seconds a submission may take: short on a card (whose own watchdog resets the driver
    /// after 2 s anyway), long on WARP, which runs big programs on the CPU.
    timeout: u64,
    /// The view slots below this one were written by an earlier plan.
    dirty: std::cell::Cell<u32>,
    /// The device's wave sizes, fewest and most lanes.
    waves: (u32, u32),
    /// The hardware adapter, not WARP.
    hardware: bool,
}

fn hr(e: windows::core::Error) -> String {
    format!("{:#010x} {}", e.code().0, e.message())
}

impl Gpu {
    /// The test's device: WARP, or the hardware adapter where `hardware`; translations for it,
    /// or for an RDNA 4 card where `as_rdna4`.
    fn new(hardware: bool, as_rdna4: bool) -> Result<Self, String> {
        // Page-fault reports (DRED) before the device exists: a device lost to a read out of
        // bounds names the address, which `fault_place` then names as one of the inputs.
        // SAFETY: a plain debug-interface query.
        unsafe {
            let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            if D3D12GetDebugInterface(&mut dred).is_ok() {
                if let Some(d) = dred {
                    d.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                    d.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                }
            }
        }
        let host = Host::on(!hardware)?;
        let device = host.device.clone();
        // SAFETY: plain D3D12 object creation with valid descriptions.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(hr)?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(hr)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(hr)?;
            list.Close().map_err(hr)?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(hr)?;
            let heap = |kind, n, visible: bool| -> Result<ID3D12DescriptorHeap, String> {
                device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: n,
                        Flags: if visible {
                            D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE
                        } else {
                            D3D12_DESCRIPTOR_HEAP_FLAG_NONE
                        },
                        NodeMask: 0,
                    })
                    .map_err(hr)
            };
            let views = heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, HEAP_VIEWS, true)?;
            let samplers = heap(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, SAMPLERS, true)?;
            let rtvs = heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 8, false)?;
            let dsvs = heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 1, false)?;
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(hr)?;
            let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(device.GetAdapterLuid()).map_err(hr)?;
            let desc = adapter.GetDesc1().map_err(hr)?;
            let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            let name = format!(
                "{} (vendor {:#06x}, device {:#06x})",
                String::from_utf16_lossy(&desc.Description[..end]),
                desc.VendorId,
                desc.DeviceId
            );
            let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
            let waves = if device
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
                .is_ok()
            {
                (o1.WaveLaneCountMin, o1.WaveLaneCountMax)
            } else {
                (0, 0)
            };
            if as_rdna4 {
                set_host_rdna4();
            } else {
                set_host(&device, desc.VendorId, desc.DeviceId, desc.Flags);
            }
            let view_step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            // Every slot a null view before anything runs: a program may take a slot from its
            // data (a bindless index, clamped to the title's slots), and a never-written
            // descriptor is undefined, on a card possibly a fault or a hang.
            let start = views.GetCPUDescriptorHandleForHeapStart();
            let mut null = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                ..Default::default()
            };
            null.Anonymous.Buffer = D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 0, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW };
            for s in 0..HEAP_VIEWS as usize {
                device.CreateShaderResourceView(None, Some(&null), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + s * view_step });
            }
            Ok(Gpu {
                view_step,
                timeout: if hardware { 20 } else { 1800 },
                hardware,
                waves,
                sampler_step: device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER) as usize,
                rtv_step: device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize,
                host,
                queue,
                alloc,
                list,
                fence,
                fence_value: 0,
                dirty: std::cell::Cell::new(0),
                views,
                samplers,
                rtvs,
                dsvs,
                name,
            })
        }
    }

    fn device(&self) -> &ID3D12Device {
        &self.host.device
    }

    fn begin(&self) -> Result<(), String> {
        // SAFETY: the allocator's lists have finished (`submit` waits).
        unsafe {
            self.alloc.Reset().map_err(hr)?;
            self.list.Reset(&self.alloc, None).map_err(hr)
        }
    }

    /// Runs the recorded list and waits for it, at most `seconds`.
    fn submit(&mut self, seconds: u64) -> Result<(), String> {
        // SAFETY: a recorded list whose resources outlive the wait.
        unsafe {
            self.list.Close().map_err(hr)?;
            let cmd: ID3D12CommandList = self.list.cast().map_err(hr)?;
            self.queue.ExecuteCommandLists(&[Some(cmd)]);
            self.fence_value += 1;
            self.queue.Signal(&self.fence, self.fence_value).map_err(hr)?;
            let start = std::time::Instant::now();
            // A lost device completes every fence: asked after the wait too.
            loop {
                let done = self.fence.GetCompletedValue() >= self.fence_value;
                if let Err(e) = self.device().GetDeviceRemovedReason() {
                    let fault = self
                        .device()
                        .cast::<ID3D12DeviceRemovedExtendedData1>()
                        .ok()
                        .and_then(|d| d.GetPageFaultAllocationOutput1().ok())
                        .map_or(String::new(), |f| {
                            format!(
                                "; page fault at {:#x} (DRED: there {}; freed there {})",
                                f.PageFaultVA,
                                dred_names(f.pHeadExistingAllocationNode),
                                dred_names(f.pHeadRecentFreedAllocationNode)
                            )
                        });
                    return Err(format!("device removed: {}{fault}", hr(e)));
                }
                if done {
                    break;
                }
                if start.elapsed().as_secs() > seconds {
                    return Err(format!("the GPU work did not finish in {seconds} s"));
                }
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
            Ok(())
        }
    }

    fn view_cpu(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: a plain getter.
        let start = unsafe { self.views.GetCPUDescriptorHandleForHeapStart() };
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + slot as usize * self.view_step }
    }

    fn view_gpu(&self, slot: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        // SAFETY: a plain getter.
        let start = unsafe { self.views.GetGPUDescriptorHandleForHeapStart() };
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: start.ptr + (slot as usize * self.view_step) as u64 }
    }

    fn sampler_gpu(&self, index: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        // SAFETY: a plain getter.
        let start = unsafe { self.samplers.GetGPUDescriptorHandleForHeapStart() };
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: start.ptr + (index as usize * self.sampler_step) as u64 }
    }
}

/// The names of a DRED allocation list (the resources' `SetName`).
///
/// # Safety
/// `node` is null or the head of a list DRED returned.
unsafe fn dred_names(mut node: *const D3D12_DRED_ALLOCATION_NODE1) -> String {
    let mut names = Vec::new();
    while !node.is_null() && names.len() < 8 {
        // SAFETY: a node of the list, per the caller.
        let n = unsafe { &*node };
        let name = if n.ObjectNameW.is_null() { "?".to_owned() } else { unsafe { n.ObjectNameW.to_string() }.unwrap_or_default() };
        names.push(format!("{name} (type {})", n.AllocationType.0));
        node = n.pNext;
    }
    if names.is_empty() { "none".into() } else { names.join(", ") }
}

/// The device id of an RX 9070 XT ([`set_host_rdna4`]).
const RX_9070_XT: u32 = 0x7550;

/// Tells the translator it translates for an RX 9070 XT, whatever device the test runs on, as
/// `vx-gpu` does on that card: so the AMD forms of the translation (waves of 64, native 16-bit
/// ops, the AMD-only rewrites) run on WARP, where a made-up input cannot hang the card.
fn set_host_rdna4() {
    assert!(emit::rdna4_device(RX_9070_XT));
    emit::set_host_max_wave(64);
    emit::set_host_nvidia(false);
    emit::set_host_amd(true);
    emit::set_host_rdna2(false);
    emit::set_host_amd_rdna4(true);
    emit::set_host_uses_native_f16(emit::resolve_host_native_f16_device(
        true,
        false,
        false,
        true,
        false,
        emit::host_native_f16_override(),
    ));
    emit::set_host_point_loads(false);
    emit::set_view_heap_limit(NULL_SLOT);
    emit::set_view_title_limit(TITLE_END);
}

/// Tells the translator what host it translates for, as `vx-gpu`'s `host.rs` and
/// `descriptor::host::probe_view_limit` do at start-up: the same translation as in the game.
fn set_host(device: &ID3D12Device, vendor: u32, device_id: u32, flags: u32) {
    let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
    let mut o4 = D3D12_FEATURE_DATA_D3D12_OPTIONS4::default();
    // SAFETY: feature queries into structures of the sizes given.
    let (wave, f16) = unsafe {
        let w = device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
            .is_ok()
            .then_some(o1.WaveLaneCountMax);
        let f = device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS4, (&raw mut o4).cast(), size_of_val(&o4) as u32)
            .is_ok()
            && o4.Native16BitShaderOpsSupported.as_bool();
        (w, f)
    };
    if verbose() {
        let mut o0 = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        // SAFETY: a feature query into a structure of the size given.
        let _ = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut o0).cast(), size_of_val(&o0) as u32) };
        eprintln!(
            "gpu_diff: adapter waves {}..{} lanes, native 16-bit ops {f16}, tiled resources tier {}",
            o1.WaveLaneCountMin, o1.WaveLaneCountMax, o0.TiledResourcesTier.0
        );
    }
    if let Some(w) = wave {
        emit::set_host_max_wave(w);
    }
    let nvidia = vendor == 0x10de;
    let amd = vendor == 0x1002;
    let turing = nvidia && emit::nvidia_turing_device(device_id);
    let rdna2 = amd && emit::rdna2_device(device_id);
    let rdna4 = amd && emit::rdna4_device(device_id);
    let software = vendor == 0x1414 || flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
    emit::set_host_nvidia(nvidia);
    emit::set_host_amd(amd);
    emit::set_host_rdna2(rdna2);
    emit::set_host_amd_rdna4(rdna4);
    emit::set_host_uses_native_f16(emit::resolve_host_native_f16_device(
        f16,
        nvidia,
        turing,
        rdna4,
        software,
        emit::host_native_f16_override(),
    ));
    emit::set_host_point_loads(emit::on_wine() && nvidia);
    emit::set_view_heap_limit(NULL_SLOT);
    emit::set_view_title_limit(TITLE_END);
}

#[test]
fn heap_limits_are_vx_gpus() {
    assert_eq!(TITLE_END, 606_782);
    assert_eq!(TITLE_END + 1, 606_783, "the heap view's slot as replacements have it built in");
}

#[test]
fn slot_regions_do_not_overlap() {
    // Title slots (and their null slot), the heap view, the test's own views, the pinned
    // picks, the heap's null slot: in this order, each past the one before.
    assert_eq!(PLAN_FIRST, TITLE_END + 2);
    assert!(PIN_BASE > PLAN_FIRST);
    assert!(PIN_BASE + emit::PINNED_PICK_SPAN < NULL_SLOT);
    // Every kind a pinned pick can have lands inside the span, and different kinds apart.
    let texture = emit::pinned_heap_pick_slot(PIN_BASE, (2, 0x409));
    let cube = emit::pinned_heap_pick_slot(PIN_BASE, (5, 0x409));
    let rw_texture = emit::pinned_heap_pick_slot(PIN_BASE, (0x1002, 0x409));
    let uint_texture = emit::pinned_heap_pick_slot(PIN_BASE, (2, 0x405));
    let all = [texture, cube, rw_texture, uint_texture, emit::pinned_heap_pick_slot(PIN_BASE, (0x10ff, 0xfff))];
    assert!(all.iter().all(|&s| (PIN_BASE..PIN_BASE + emit::PINNED_PICK_SPAN).contains(&s)));
    assert_eq!(all[..4].iter().collect::<BTreeSet<_>>().len(), 4);
    // Coherence (another bit of the first word) shares the slot.
    assert_eq!(emit::pinned_heap_pick_slot(PIN_BASE, (0x5002, 0x409)), rw_texture);
}

// ---------------------------------------------------------------------------------------
// Resources

fn barrier(r: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer the barrier does not release.
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: from,
                StateAfter: to,
            }),
        },
    }
}

fn committed(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    heap: D3D12_HEAP_TYPE,
    state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: a valid description; the result is checked.
    unsafe { device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut res) }.map_err(hr)?;
    res.ok_or_else(|| "no resource".to_owned())
}

fn buffer_desc(bytes: u64, uav: bool) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes.max(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
        ..Default::default()
    }
}

/// Where each subresource lies in a buffer the copies go through.
struct Footprints {
    layouts: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    row_bytes: Vec<u64>,
    total: u64,
}

impl Footprints {
    fn of(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC, subresources: u32) -> Self {
        let n = subresources as usize;
        let mut f = Footprints {
            layouts: vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); n],
            rows: vec![0; n],
            row_bytes: vec![0; n],
            total: 0,
        };
        // SAFETY: arrays of `subresources` entries.
        unsafe {
            device.GetCopyableFootprints(
                desc,
                0,
                subresources,
                0,
                Some(f.layouts.as_mut_ptr()),
                Some(f.rows.as_mut_ptr()),
                Some(f.row_bytes.as_mut_ptr()),
                Some(&mut f.total),
            );
        }
        f
    }

    /// Bytes of subresource `i` without row padding.
    fn packed(&self, i: usize) -> usize {
        (self.row_bytes[i] * u64::from(self.rows[i]) * u64::from(self.layouts[i].Footprint.Depth)) as usize
    }

    fn packed_total(&self) -> usize {
        (0..self.layouts.len()).map(|i| self.packed(i)).sum()
    }

    /// Calls `f(subresource, byte in the footprint buffer, byte in the packed form, bytes)` for
    /// each row.
    fn rows_of(&self, mut f: impl FnMut(usize, usize, usize, usize)) {
        let mut packed = 0usize;
        for i in 0..self.layouts.len() {
            let l = &self.layouts[i];
            let row = self.row_bytes[i] as usize;
            for z in 0..l.Footprint.Depth as usize {
                for y in 0..self.rows[i] as usize {
                    let at = l.Offset as usize + (z * self.rows[i] as usize + y) * l.Footprint.RowPitch as usize;
                    f(i, at, packed, row);
                    packed += row;
                }
            }
        }
    }
}

/// One resource the test made: its initial contents (packed, subresource after subresource)
/// in an upload buffer, whether the program may write it (an output), and where it is bound.
struct Res {
    name: String,
    res: ID3D12Resource,
    /// Where a buffer begins in `res` (an [`Arena`]'s; 0 for a resource of its own).
    offset: u64,
    desc: D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
    foot: Footprints,
    upload: ID3D12Resource,
    init: Vec<u8>,
    output: bool,
}

impl Res {
    fn is_buffer(&self) -> bool {
        self.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
    }

    /// Records the copy of the initial contents (the resource in `COPY_DEST`).
    fn record_fill(&self, list: &ID3D12GraphicsCommandList) {
        // SAFETY: copies between live resources of matching footprints.
        unsafe {
            if self.is_buffer() {
                list.CopyBufferRegion(&self.res, self.offset, &self.upload, 0, self.desc.Width);
                return;
            }
            for (i, l) in self.foot.layouts.iter().enumerate() {
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&self.res),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&self.upload),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *l },
                };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            }
        }
    }

    /// Records the copy of the contents to `back` (the resource in `COPY_SOURCE`).
    fn record_read(&self, list: &ID3D12GraphicsCommandList, back: &ID3D12Resource) {
        // SAFETY: copies between live resources of matching footprints.
        unsafe {
            if self.is_buffer() {
                list.CopyBufferRegion(back, 0, &self.res, self.offset, self.desc.Width);
                return;
            }
            for (i, l) in self.foot.layouts.iter().enumerate() {
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&self.res),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
                };
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(back),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *l },
                };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            }
        }
    }

    /// A subresource's bytes per texel, its width and height, for naming a byte's place.
    fn place(&self, byte: usize) -> String {
        if self.is_buffer() {
            return format!("byte {byte:#x} (dword {})", byte / 4);
        }
        let mut left = byte;
        for i in 0..self.foot.layouts.len() {
            let n = self.foot.packed(i);
            if left < n {
                let fp = &self.foot.layouts[i].Footprint;
                let texel = (self.foot.row_bytes[i] / u64::from(fp.Width.max(1))).max(1) as usize;
                let row = self.foot.row_bytes[i] as usize;
                let (z, rest) = (left / (row * self.foot.rows[i] as usize), left % (row * self.foot.rows[i] as usize));
                let (y, x) = (rest / row, rest % row);
                return format!("subresource {i} x {} y {y} z {z} byte {} of the texel", x / texel, x % texel);
            }
            left -= n;
        }
        format!("byte {byte}")
    }
}

/// Makes a resource with `init` (packed) as its contents, recording the copy into the open
/// list; it ends in `state`.
fn make_res(
    gpu: &Gpu,
    name: String,
    desc: D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
    output: bool,
    init: impl FnOnce(usize) -> Vec<u8>,
) -> Result<Res, String> {
    make_in(gpu, None, name, desc, state, output, init)
}

/// [`make_res`], for a buffer in `arena` where one is given.
fn make_in(
    gpu: &Gpu,
    arena: Option<&mut Arena>,
    name: String,
    desc: D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
    output: bool,
    init: impl FnOnce(usize) -> Vec<u8>,
) -> Result<Res, String> {
    let device = gpu.device();
    let planes = if desc.Format == DXGI_FORMAT_D32_FLOAT_S8X24_UINT { 2 } else { 1 };
    let subresources = if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        1
    } else {
        let layers = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize) };
        u32::from(desc.MipLevels) * layers * planes
    };
    let foot = Footprints::of(device, &desc, subresources);
    let packed = if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER { desc.Width as usize } else { foot.packed_total() };
    let init = init(packed);
    let arena_backed = arena.is_some();
    let (res, offset) = match arena {
        Some(a) => (a.res.clone(), a.take(desc.Width)?),
        None => (committed(device, &desc, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COPY_DEST)?, 0),
    };
    if !arena_backed {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: a nul-terminated name.
        let _ = unsafe { res.SetName(windows::core::PCWSTR(wide.as_ptr())) };
    }
    let upload_bytes = if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER { desc.Width } else { foot.total };
    let upload = committed(device, &buffer_desc(upload_bytes, false), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)?;
    // SAFETY: the upload buffer is mapped for its size; rows are written inside it.
    unsafe {
        let mut p = std::ptr::null_mut();
        upload.Map(0, None, Some(&mut p)).map_err(hr)?;
        let base = p.cast::<u8>();
        if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            std::ptr::copy_nonoverlapping(init.as_ptr(), base, init.len().min(desc.Width as usize));
        } else {
            foot.rows_of(|_, at, from, n| std::ptr::copy_nonoverlapping(init[from..].as_ptr(), base.add(at), n));
        }
        upload.Unmap(0, None);
    }
    let r = Res { name, res, offset, desc, state, foot, upload, init, output };
    if arena_backed {
        // SAFETY: a transition of a live resource (the arena stays in `state` between fills).
        unsafe { gpu.list.ResourceBarrier(&[barrier(&r.res, state, D3D12_RESOURCE_STATE_COPY_DEST)]) };
    }
    r.record_fill(&gpu.list);
    if state != D3D12_RESOURCE_STATE_COPY_DEST {
        // SAFETY: a transition of a live resource.
        unsafe { gpu.list.ResourceBarrier(&[barrier(&r.res, D3D12_RESOURCE_STATE_COPY_DEST, state)]) };
    }
    Ok(r)
}

/// Bytes of an [`Arena`] backed by memory, and of the address range it reserves past them.
const ARENA_MAPPED: u64 = 64 << 20;
const ARENA_RESERVED: u64 = ARENA_MAPPED + (4 << 30);

/// One reserved buffer for the buffers bound as root views, of which only the first
/// [`ARENA_MAPPED`] bytes have memory.
///
/// Why: a root view has no bounds on the host, and a program fed random data reads through
/// one at offsets of up to 4 GiB (a byte offset of 32 bits), which in the game lands in title
/// memory and here would fault and lose the device. Past the mapped bytes the reservation has
/// no memory: reads give 0 and writes are dropped (tiled resources tier 2 and up), the same
/// for both sides, so such a read is compared like any other.
struct Arena {
    res: ID3D12Resource,
    _memory: ID3D12Heap,
    next: u64,
    state: D3D12_RESOURCE_STATES,
    /// Bytes the reservation has (less than [`ARENA_RESERVED`] on WARP, which takes no more).
    reserved: u64,
}

impl Arena {
    fn new(gpu: &Gpu, uav: bool, state: D3D12_RESOURCE_STATES) -> Result<Arena, String> {
        let device = gpu.device();
        let tile = u64::from(D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES);
        let mut res: Option<ID3D12Resource> = None;
        let mut memory: Option<ID3D12Heap> = None;
        // SAFETY: a reserved buffer and a heap of valid descriptions; the mapping names
        // tiles inside both.
        unsafe {
            // WARP refuses a reservation of 4 GiB: there, the largest it takes (to 64 MiB). A
            // read past it is out of every resource, which WARP (a CPU device) answers with
            // a removed device, never a GPU hang; the card gets the full range or nothing.
            let mut reserved = ARENA_RESERVED;
            if device.CreateReservedResource(&buffer_desc(reserved, uav), state, None, &mut res).is_err() {
                if gpu.hardware {
                    return Err(format!("the root view arena ({} MiB reserved) is refused", reserved >> 20));
                }
                let step = ARENA_MAPPED;
                let (mut lo, mut hi) = (0u64, ARENA_RESERVED / step);
                while hi - lo > 1 {
                    let mid = (lo + hi) / 2;
                    let mut probe: Option<ID3D12Resource> = None;
                    if device.CreateReservedResource(&buffer_desc(mid * step, uav), state, None, &mut probe).is_ok() {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                reserved = lo * step;
                if reserved < 2 * ARENA_MAPPED {
                    return Err(format!("the root view arena: WARP reserves only {} MiB", reserved >> 20));
                }
                device.CreateReservedResource(&buffer_desc(reserved, uav), state, None, &mut res).map_err(hr)?;
            }
            let heap = D3D12_HEAP_DESC {
                SizeInBytes: ARENA_MAPPED,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Alignment: 0,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            };
            device.CreateHeap(&heap, &mut memory).map_err(|e| format!("the root view arena's memory: {}", hr(e)))?;
            let (res, memory) = (res.ok_or("no arena")?, memory.ok_or("no arena memory")?);
            let tiles = (ARENA_MAPPED / tile) as u32;
            let start = D3D12_TILED_RESOURCE_COORDINATE::default();
            let size = D3D12_TILE_REGION_SIZE { NumTiles: tiles, ..Default::default() };
            let flags = D3D12_TILE_RANGE_FLAG_NONE;
            let (offset, count) = (0u32, tiles);
            gpu.queue.UpdateTileMappings(
                &res,
                1,
                Some(&start),
                Some(&size),
                &memory,
                1,
                Some(&flags),
                Some(&offset),
                Some(&count),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
            let wide: Vec<u16> = format!("root view arena ({})", if uav { "UAVs" } else { "reads" }).encode_utf16().chain([0]).collect();
            let _ = res.SetName(windows::core::PCWSTR(wide.as_ptr()));
            Ok(Arena { res, _memory: memory, next: 0, state, reserved })
        }
    }

    /// The offset of `bytes` more, at a tile of their own.
    fn take(&mut self, bytes: u64) -> Result<u64, String> {
        let at = self.next;
        let end = at + bytes.next_multiple_of(u64::from(D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES));
        if end > ARENA_MAPPED {
            return Err(format!("the root views need more than {} MiB", ARENA_MAPPED >> 20));
        }
        self.next = end;
        Ok(at)
    }
}

fn tex_desc(dim: D3D12_RESOURCE_DIMENSION, w: u64, h: u32, depth: u16, mips: u16, format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: dim,
        Width: w,
        Height: h,
        DepthOrArraySize: depth,
        MipLevels: mips,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------------------
// The binding plan

/// A root argument after the user data, in the order of `Host::root_signature_for`.
#[derive(Debug, Clone, Copy)]
enum RootArg {
    Table(D3D12_GPU_DESCRIPTOR_HANDLE),
    Cbv(u64),
    Srv(u64),
    Uav(u64),
}

/// Everything bound for one program and seed.
struct Plan {
    res: Vec<Res>,
    user: Vec<u32>,
    root: Vec<RootArg>,
    /// The pixel programs': vertex buffer, targets' RTV handles, the depth target's.
    vertices: Option<(ID3D12Resource, u32, u32)>,
    rtvs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    dsv: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
    /// The highest view slot taken (for the log).
    slots: u32,
    /// What the binding had to choose (an entry of several kinds).
    notes: BTreeSet<String>,
    _arenas: Vec<Arena>,
}

/// Why a program is not run.
struct Skip(String);

/// The resource kind a table entry's list word must name, from the translation's record:
/// the entry's own kinds and those of the table's computed entries; and a note where the
/// program takes it as more than one kind.
///
/// A console descriptor is one view, and a program may read it through handles of several
/// kinds (a typed buffer also as bytes; a texture as floats and as integers); `vx-gpu` then
/// binds the one view the title made and the other handles read it as the host reads such a
/// mismatch. The test does the same with the kind that keeps the most of the view (typed
/// over structured over raw, four channels of floats for a texture); both sides read the same
/// descriptor, so the comparison holds. Kinds that are no one view (a buffer and a texture,
/// a shader view and a UAV, two shapes of texture) are not run.
fn entry_kind(kinds: &BTreeSet<(u32, (u32, u32))>, entry: u32) -> Result<(Option<ViewKind>, Option<String>), String> {
    let mut found: BTreeSet<ViewKind> = BTreeSet::new();
    for &(e, props) in kinds {
        if e == entry || e == emit::EVERY_ENTRY {
            found.insert(ViewKind::of_props(props)?);
        }
    }
    if found.len() <= 1 {
        return Ok((found.into_iter().next(), None));
    }
    let several = || format!("entry {entry} is taken as several kinds of view: {found:?}");
    let first = *found.iter().next().expect("two or more");
    if found.iter().any(|k| k.uav != first.uav) {
        return Err(several());
    }
    let buffer = |s: Shape| matches!(s, Shape::Raw | Shape::Typed | Shape::Structured(_));
    let chosen = if found.iter().all(|k| buffer(k.shape)) {
        let rank = |k: &ViewKind| match k.shape {
            Shape::Typed => 0,
            Shape::Structured(_) => 1,
            _ => 2,
        };
        *found.iter().min_by_key(|k| rank(k)).expect("two or more")
    } else if found.iter().all(|k| k.shape == first.shape) {
        ViewKind { comp: 9, count: 4, ..first }
    } else {
        return Err(several());
    };
    Ok((Some(chosen), Some(format!("{}; bound as {chosen:?}", several()))))
}

#[test]
fn an_entry_of_several_kinds_is_bound_as_the_fullest_view() {
    let kinds = |list: &[(u32, (u32, u32))]| list.iter().copied().collect::<BTreeSet<_>>();
    let typed_and_raw = kinds(&[(7, (0x100a, 0x409)), (7, (0x100b, 0))]);
    let (k, note) = entry_kind(&typed_and_raw, 7).unwrap();
    assert_eq!(k.unwrap().shape, Shape::Typed);
    assert!(note.is_some());
    let float_and_uint = kinds(&[(56, (2, 0x409)), (56, (2, 0x405))]);
    let k = entry_kind(&float_and_uint, 56).unwrap().0.unwrap();
    assert_eq!((k.shape, k.format()), (Shape::Tex2D, DXGI_FORMAT_R32G32B32A32_FLOAT));
    // A computed entry's kind counts for every entry; one kind is no note.
    let every = kinds(&[(emit::EVERY_ENTRY, (0x100b, 0))]);
    assert_eq!(entry_kind(&every, 3).unwrap(), (Some(ViewKind { uav: true, ..ViewKind::RAW }), None));
    assert_eq!(entry_kind(&kinds(&[(1, (2, 0x409))]), 2).unwrap(), (None, None));
    // No one view: a shader view and a UAV, a buffer and a texture, two texture shapes.
    assert!(entry_kind(&kinds(&[(1, (2, 0x409)), (1, (0x1002, 0x409))]), 1).is_err());
    assert!(entry_kind(&kinds(&[(1, (2, 0x409)), (1, (11, 0))]), 1).is_err());
    assert!(entry_kind(&kinds(&[(1, (2, 0x409)), (1, (4, 0x409))]), 1).is_err());
}

struct Builder<'g> {
    gpu: &'g Gpu,
    /// The root views' buffers: read (constant and shader views), written (UAVs).
    arenas: [Option<Arena>; 2],
    seed: u64,
    chaos: u64,
    res: Vec<Res>,
    next_slot: u32,
    /// Per heap slot: the strides table word and the raw view shift.
    strides: BTreeMap<u32, u32>,
    shifts: BTreeMap<u32, u32>,
}

impl<'g> Builder<'g> {
    fn rng(&self, what: &str) -> Rng {
        Rng::new(self.seed, what)
    }

    fn slot(&mut self) -> Result<u32, String> {
        let s = self.next_slot;
        if s >= PIN_BASE {
            return Err("out of view slots".into());
        }
        self.next_slot += 1;
        self.gpu.dirty.set(self.gpu.dirty.get().max(self.next_slot));
        Ok(s)
    }

    fn data(&self, what: &str, n: usize) -> Vec<u8> {
        self.rng(what).bytes(n, self.chaos)
    }

    /// A buffer of random contents; its index in `res`.
    fn buffer(&mut self, name: String, bytes: u64, uav: bool, state: D3D12_RESOURCE_STATES) -> Result<usize, String> {
        let data = self.data(&name, bytes as usize);
        let r = make_res(self.gpu, name, buffer_desc(bytes, uav), state, uav, |_| data)?;
        self.res.push(r);
        Ok(self.res.len() - 1)
    }

    /// A buffer bound as a root view, in the arena of its kind (see [`Arena`]), with random
    /// contents or `data`.
    fn root_buffer(&mut self, name: String, bytes: u64, uav: bool, data: Option<Vec<u8>>) -> Result<usize, String> {
        let k = usize::from(uav);
        if self.arenas[k].is_none() {
            let state = if uav {
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
            };
            self.arenas[k] = Some(Arena::new(self.gpu, uav, state)?);
        }
        let data = data.unwrap_or_else(|| self.data(&name, bytes as usize));
        let arena = self.arenas[k].as_mut().expect("made above");
        let state = arena.state;
        let r = make_in(self.gpu, Some(arena), name, buffer_desc(bytes, uav), state, uav, |_| data)?;
        self.res.push(r);
        Ok(self.res.len() - 1)
    }

    /// A buffer whose contents `fill` gives.
    fn buffer_with(&mut self, name: String, bytes: u64, uav: bool, state: D3D12_RESOURCE_STATES, data: Vec<u8>) -> Result<usize, String> {
        let r = make_res(self.gpu, name, buffer_desc(bytes, uav), state, uav, |_| data)?;
        self.res.push(r);
        Ok(self.res.len() - 1)
    }

    fn va(&self, i: usize) -> u64 {
        // SAFETY: a plain getter.
        (unsafe { self.res[i].res.GetGPUVirtualAddress() }) + self.res[i].offset
    }

    /// A resource of `kind` with random contents and its view at heap slot `slot`, with the
    /// slot's word in the strides and shifts tables.
    fn view(&mut self, name: &str, kind: ViewKind, slot: u32) -> Result<(), String> {
        self.view_to(name, kind, self.gpu.view_cpu(slot))?;
        self.strides.insert(slot, kind.stride_word());
        if kind.shape == Shape::Raw {
            let shift = 4 * self.rng(&format!("shift {slot}")).below(4);
            self.shifts.insert(slot, shift);
        }
        Ok(())
    }

    /// A resource of `kind` with random contents and its view written at `at`.
    fn view_to(&mut self, name: &str, kind: ViewKind, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Result<(), String> {
        let state = if kind.uav {
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS
        } else if kind.shape == Shape::Constants {
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
        } else {
            D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE
        };
        let uav_flag = if kind.uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE };
        let name = format!("{name} {}{:?}", if kind.uav { "RW " } else { "" }, kind.shape);
        let format = kind.format();
        let mips = |n: u16| if kind.uav { 1 } else { n };
        let desc = match kind.shape {
            Shape::Raw | Shape::Typed | Shape::Structured(_) | Shape::Constants => buffer_desc(BUFFER_BYTES, kind.uav),
            Shape::Tex1D => tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE1D, 64, 1, 1, mips(7), format, uav_flag),
            Shape::Tex1DArray => tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE1D, 64, 1, 4, mips(7), format, uav_flag),
            Shape::Tex2D => tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 64, 64, 1, mips(7), format, uav_flag),
            Shape::Tex2DArray => tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 32, 32, 4, mips(6), format, uav_flag),
            Shape::Cube => tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 16, 16, 6, mips(5), format, uav_flag),
            Shape::CubeArray => tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 16, 16, 12, mips(5), format, uav_flag),
            Shape::Tex3D => tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE3D, 16, 16, 16, mips(5), format, uav_flag),
        };
        let data_name = name.clone();
        let rng = self.rng(&data_name);
        let chaos = self.chaos;
        let r = make_res(self.gpu, name, desc, state, kind.uav, |n| rng.clone().bytes(n, chaos))?;
        let device = self.gpu.device();
        let texels = |bytes: u64, each: u32| (bytes / u64::from(each)) as u32;
        // SAFETY: views of a live resource written into the heap.
        unsafe {
            if kind.shape == Shape::Constants {
                let cbv = D3D12_CONSTANT_BUFFER_VIEW_DESC { BufferLocation: r.res.GetGPUVirtualAddress(), SizeInBytes: BUFFER_BYTES as u32 };
                device.CreateConstantBufferView(Some(&cbv), at);
            } else if kind.uav {
                let mut d = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: format, ..Default::default() };
                match kind.shape {
                    Shape::Raw | Shape::Typed | Shape::Structured(_) => {
                        let (f, n, stride, flags) = match kind.shape {
                            Shape::Raw => (DXGI_FORMAT_R32_TYPELESS, texels(BUFFER_BYTES, 4), 0, D3D12_BUFFER_UAV_FLAG_RAW),
                            Shape::Structured(s) => (DXGI_FORMAT_UNKNOWN, texels(BUFFER_BYTES, s), s, D3D12_BUFFER_UAV_FLAG_NONE),
                            _ => (format, texels(BUFFER_BYTES, texel_bytes(format)), 0, D3D12_BUFFER_UAV_FLAG_NONE),
                        };
                        d.Format = f;
                        d.ViewDimension = D3D12_UAV_DIMENSION_BUFFER;
                        d.Anonymous.Buffer = D3D12_BUFFER_UAV { FirstElement: 0, NumElements: n, StructureByteStride: stride, CounterOffsetInBytes: 0, Flags: flags };
                    }
                    Shape::Tex1D => d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE1D,
                    Shape::Tex1DArray => {
                        d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE1DARRAY;
                        d.Anonymous.Texture1DArray = D3D12_TEX1D_ARRAY_UAV { MipSlice: 0, FirstArraySlice: 0, ArraySize: 4 };
                    }
                    Shape::Tex2D => d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D,
                    Shape::Tex2DArray | Shape::Cube | Shape::CubeArray => {
                        d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
                        d.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV { MipSlice: 0, FirstArraySlice: 0, ArraySize: u32::from(r.desc.DepthOrArraySize), PlaneSlice: 0 };
                    }
                    Shape::Tex3D => {
                        d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE3D;
                        d.Anonymous.Texture3D = D3D12_TEX3D_UAV { MipSlice: 0, FirstWSlice: 0, WSize: 16 };
                    }
                    Shape::Constants => unreachable!(),
                }
                device.CreateUnorderedAccessView(&r.res, None, Some(&d), at);
            } else {
                let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    ..Default::default()
                };
                let all = u32::MAX;
                match kind.shape {
                    Shape::Raw | Shape::Typed | Shape::Structured(_) => {
                        let (f, n, stride, flags) = match kind.shape {
                            Shape::Raw => (DXGI_FORMAT_R32_TYPELESS, texels(BUFFER_BYTES, 4), 0, D3D12_BUFFER_SRV_FLAG_RAW),
                            Shape::Structured(s) => (DXGI_FORMAT_UNKNOWN, texels(BUFFER_BYTES, s), s, D3D12_BUFFER_SRV_FLAG_NONE),
                            _ => (format, texels(BUFFER_BYTES, texel_bytes(format)), 0, D3D12_BUFFER_SRV_FLAG_NONE),
                        };
                        d.Format = f;
                        d.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
                        d.Anonymous.Buffer = D3D12_BUFFER_SRV { FirstElement: 0, NumElements: n, StructureByteStride: stride, Flags: flags };
                    }
                    Shape::Tex1D => {
                        d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE1D;
                        d.Anonymous.Texture1D = D3D12_TEX1D_SRV { MostDetailedMip: 0, MipLevels: all, ResourceMinLODClamp: 0.0 };
                    }
                    Shape::Tex1DArray => {
                        d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE1DARRAY;
                        d.Anonymous.Texture1DArray = D3D12_TEX1D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: all, FirstArraySlice: 0, ArraySize: 4, ResourceMinLODClamp: 0.0 };
                    }
                    Shape::Tex2D => {
                        d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
                        d.Anonymous.Texture2D = D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: all, PlaneSlice: 0, ResourceMinLODClamp: 0.0 };
                    }
                    Shape::Tex2DArray => {
                        d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DARRAY;
                        d.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: all, FirstArraySlice: 0, ArraySize: 4, PlaneSlice: 0, ResourceMinLODClamp: 0.0 };
                    }
                    Shape::Cube => {
                        d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURECUBE;
                        d.Anonymous.TextureCube = D3D12_TEXCUBE_SRV { MostDetailedMip: 0, MipLevels: all, ResourceMinLODClamp: 0.0 };
                    }
                    Shape::CubeArray => {
                        d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURECUBEARRAY;
                        d.Anonymous.TextureCubeArray = D3D12_TEXCUBE_ARRAY_SRV { MostDetailedMip: 0, MipLevels: all, First2DArrayFace: 0, NumCubes: 2, ResourceMinLODClamp: 0.0 };
                    }
                    Shape::Tex3D => {
                        d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE3D;
                        d.Anonymous.Texture3D = D3D12_TEX3D_SRV { MostDetailedMip: 0, MipLevels: all, ResourceMinLODClamp: 0.0 };
                    }
                    Shape::Constants => unreachable!(),
                }
                device.CreateShaderResourceView(&r.res, Some(&d), at);
            }
        }
        self.res.push(r);
        Ok(())
    }

    /// A null view of `kind`'s dimension at `slot` (a bundle's or a UAV range's gap).
    fn null_view(&self, slot: u32, uav: bool) {
        let device = self.gpu.device();
        let at = self.gpu.view_cpu(slot);
        // SAFETY: null descriptors written into the heap.
        unsafe {
            if uav {
                let d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_FLOAT,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                device.CreateUnorderedAccessView(None, None, Some(&d), at);
            } else {
                let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    ..Default::default()
                };
                d.Anonymous.Buffer = D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 0, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW };
                device.CreateShaderResourceView(None, Some(&d), at);
            }
        }
    }
}

/// The interface as both sides must have it: everything of [`HostShader`] but the DXIL.
fn interface(s: &HostShader) -> HostShader {
    HostShader { dxil: Vec::new(), ..s.clone() }
}

/// Binds `cs`/`ps` (its interface) for seed `seed`, recording the uploads into the open list.
#[allow(clippy::too_many_arguments)]
fn plan(
    gpu: &Gpu,
    shader: &HostShader,
    native: &NativeProgram,
    kinds: &[(u8, u32, (u32, u32))],
    vertex: Option<&[VertexElement]>,
    seed: u64,
    size: u32,
    flat: bool,
) -> Result<Result<Plan, Skip>, String> {
    let skip = |why: String| -> Result<Result<Plan, Skip>, String> { Ok(Err(Skip(why))) };
    if !shader.root_indexed_views.is_empty() {
        return skip("views picked from the heap by root constants (root_indexed_views)".into());
    }
    if shader.root_srvs.contains(&emit::SLOT_MEMORY) {
        return skip("title memory by address (t254 pages)".into());
    }
    let mut b = Builder { gpu, arenas: [None, None], seed, chaos: seed % 8, res: Vec::new(), next_slot: PLAN_FIRST, strides: BTreeMap::new(), shifts: BTreeMap::new() };

    // Tables: views (lists in t252) and samplers (runs of the sampler heap).
    let sampler_tables: BTreeSet<u8> = native
        .used
        .iter()
        .filter(|u| u.root == RootType::Table && u.kind == ResourceType::Sampler)
        .map(|u| u.slot)
        .collect();
    let mut tables: Vec<u8> = shader
        .user_data
        .iter()
        .filter(|u| u.root == RootType::Table && !sampler_tables.contains(&u.slot))
        .map(|u| u.slot)
        .collect();
    tables.sort_unstable();
    tables.dedup();
    let samplers_of: Vec<u8> = {
        let mut s: Vec<u8> = shader
            .user_data
            .iter()
            .filter(|u| u.root == RootType::Table && sampler_tables.contains(&u.slot))
            .map(|u| u.slot)
            .chain(shader.promoted_samplers.iter().map(|p| p.1))
            .collect();
        s.sort_unstable();
        s.dedup();
        s
    };
    if samplers_of.len() as u32 * SAMPLER_SPAN > SAMPLERS {
        return skip(format!("{} sampler tables", samplers_of.len()));
    }
    let sampler_base = |slot: u8| samplers_of.iter().position(|&s| s == slot).map(|k| k as u32 * SAMPLER_SPAN);

    let mut notes = BTreeSet::new();
    // The test's own slots an earlier plan wrote, null again: a view left from an earlier
    // plan names freed memory.
    for s in PLAN_FIRST..gpu.dirty.get().max(PLAN_FIRST) {
        b.null_view(s, false);
    }
    // The views of the handles whose slot the program computes from its data: translated
    // with a slot of their own per kind ([`emit::with_pinned_heap_picks`]), a view of that
    // kind there. Every title slot stays a null view: a computed slot of a handle that may
    // also take a table's word could be any of them, and a view of another kind there is
    // undefined (WARP removes the device for it, a card may hang), so such a program is not run.
    for &(_, entry, props) in kinds.iter().filter(|k| k.0 == emit::HEAP_PICKED) {
        if entry != emit::EVERY_ENTRY {
            return skip("a handle takes either a table's view or a slot the program computes from its data".into());
        }
        let kind = match ViewKind::of_props(props) {
            Ok(k) => k,
            Err(e) => return skip(format!("a view picked from the heap by data: {e}")),
        };
        b.view("picked from the heap by data", kind, emit::pinned_heap_pick_slot(PIN_BASE, props))?;
    }
    b.null_view(TITLE_END, false);
    b.null_view(NULL_SLOT, false);
    // The raw view a word of no entry the program reads names.
    let default_raw = b.slot()?;
    b.view("default raw", ViewKind::RAW, default_raw)?;
    let heap = b.buffer("heap view".into(), HEAP_VIEW_BYTES, false, D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE)?;
    {
        let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        };
        d.Anonymous.Buffer = D3D12_BUFFER_SRV { FirstElement: 0, NumElements: (HEAP_VIEW_BYTES / 4) as u32, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW };
        // SAFETY: a view of a live buffer.
        unsafe { gpu.device().CreateShaderResourceView(&b.res[heap].res, Some(&d), gpu.view_cpu(TITLE_END + 1)) };
        b.strides.insert(TITLE_END + 1, 1);
    }

    // The lists.
    let mut by_table: BTreeMap<u8, BTreeSet<(u32, (u32, u32))>> = BTreeMap::new();
    for &(slot, entry, props) in kinds {
        by_table.entry(slot).or_default().insert((entry, props));
    }
    let slot_alone: BTreeSet<(u8, u32)> = shader.slot_views.iter().copied().collect();
    let mut words = vec![0u32; tables.len() * LIST_ENTRIES as usize];
    for (k, &table) in tables.iter().enumerate() {
        let none = BTreeSet::new();
        let tk = by_table.get(&table).unwrap_or(&none);
        let used_max = native
            .used
            .iter()
            .filter(|u| u.root == RootType::Table && u.slot == table)
            .map(|u| u.table_offset_dwords / 8 + 1)
            .chain(tk.iter().filter(|e| e.0 != emit::EVERY_ENTRY).map(|e| e.0 + 1))
            .max()
            .unwrap_or(0);
        let own = (used_max + 8).max(16).min(LIST_ENTRIES);
        let every = slot_alone.contains(&(table, emit::EVERY_ENTRY));
        let mut rng = b.rng(&format!("list {table}"));
        // The word of the entries past those the program names: a view of the kind its
        // computed entries take, or the default raw view.
        let rest = match entry_kind(tk, u32::MAX - 1) {
            Ok((Some(kind), note)) => {
                notes.extend(note.map(|n| format!("table {table}: {n}")));
                let s = b.slot()?;
                b.view(&format!("table {table} other entries"), kind, s)?;
                s
            }
            Ok((None, _)) => default_raw,
            Err(e) => return skip(format!("table {table}: {e}")),
        };
        for entry in 0..LIST_ENTRIES {
            let word = if entry >= own {
                rest
            } else {
                let kind = match entry_kind(tk, entry) {
                    Ok((k, note)) => {
                        notes.extend(note.map(|n| format!("table {table}: {n}")));
                        k
                    }
                    Err(e) => return skip(format!("table {table}: {e}")),
                };
                let alone = every || slot_alone.contains(&(table, entry));
                let kind = kind.unwrap_or(ViewKind::RAW);
                if kind == ViewKind::RAW && !alone && rng.below(4) == 0 {
                    // Bytes in the heap view (`BYTES_IN_HEAP`), 16-byte units, well inside it.
                    emit::BYTES_IN_HEAP | rng.below(((HEAP_VIEW_BYTES - BUFFER_BYTES) / 16) as u32)
                } else {
                    let s = b.slot()?;
                    b.view(&format!("table {table} entry {entry}"), kind, s)?;
                    let packed = if shader.packed_shifts && kind == ViewKind::RAW && !alone {
                        let shift = b.shifts.get(&s).copied().unwrap_or(0);
                        (shift >> 2) << emit::SHIFT_PACK_SHIFT
                    } else {
                        0
                    };
                    s | packed
                }
            };
            words[k * LIST_ENTRIES as usize + entry as usize] = word;
        }
    }

    // Samplers: every one of the heap, varied (the program's own immediate samplers are in
    // the root signature).
    {
        let mut rng = b.rng("samplers");
        let start = unsafe { gpu.samplers.GetCPUDescriptorHandleForHeapStart() };
        let filters = [D3D12_FILTER_MIN_MAG_MIP_POINT, D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT, D3D12_FILTER_ANISOTROPIC];
        let modes = [D3D12_TEXTURE_ADDRESS_MODE_WRAP, D3D12_TEXTURE_ADDRESS_MODE_CLAMP, D3D12_TEXTURE_ADDRESS_MODE_MIRROR, D3D12_TEXTURE_ADDRESS_MODE_BORDER];
        for i in 0..SAMPLERS {
            let mode = |r: &mut Rng| modes[r.below(4) as usize];
            let d = D3D12_SAMPLER_DESC {
                Filter: filters[rng.below(4) as usize],
                AddressU: mode(&mut rng),
                AddressV: mode(&mut rng),
                AddressW: mode(&mut rng),
                MipLODBias: 0.0,
                MaxAnisotropy: 4,
                ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
                BorderColor: [0.25, 0.5, 0.75, 1.0],
                MinLOD: 0.0,
                MaxLOD: f32::MAX,
            };
            // SAFETY: a sampler written into the heap.
            unsafe { gpu.device().CreateSampler(&d, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + i as usize * gpu.sampler_step }) };
        }
    }

    // User data.
    let mut user = vec![0u32; shader.user_data_dwords().max(1) as usize];
    let mut ud_rng = b.rng("user data");
    for &UserData { index, slot, root, dword } in &shader.user_data {
        let value = match root {
            RootType::Constants => {
                let _ = dword;
                ud_rng.word(b.chaos)
            }
            RootType::Table => match sampler_base(slot) {
                Some(base) if sampler_tables.contains(&slot) => base * 16,
                _ => match tables.iter().position(|&t| t == slot) {
                    Some(k) => (k as u32 * LIST_ENTRIES * 4) * 8,
                    None => return skip(format!("a table at root parameter {slot} the plan has no list for")),
                },
            },
            RootType::Other(emit::USER_GROUP_BASE | emit::USER_ZERO | emit::USER_VIEW_BIAS) => 0,
            RootType::Other(emit::USER_QUAD_MASK) => 0xf,
            RootType::Other(emit::USER_PROMOTED_SRV_SHIFTS) => ud_rng.next() as u32,
            other => return skip(format!("user data of root type {other:?} (dword {index})")),
        };
        user[index as usize] = value;
    }

    // Root views, in the order `Host::root_signature_for` declares them.
    let mut root = Vec::new();
    let mut views: Vec<(u8, u8)> = shader
        .root_cbvs
        .iter()
        .map(|&r| (r, 0))
        .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
        .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
        .collect();
    views.sort_unstable();
    views.dedup();
    let list_bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    for (slot, kind) in views {
        let arg = match (kind, slot) {
            (1, emit::SLOT_TABLES) => {
                let bytes = (list_bytes.len() as u64).max(256);
                let i = b.buffer_with("lists (t252)".into(), bytes, false, D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE, list_bytes.clone())?;
                let s = b.slot()?;
                let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    ..Default::default()
                };
                d.Anonymous.Buffer = D3D12_BUFFER_SRV { FirstElement: 0, NumElements: (bytes / 4) as u32, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW };
                // SAFETY: a view of a live buffer.
                unsafe { gpu.device().CreateShaderResourceView(&b.res[i].res, Some(&d), gpu.view_cpu(s)) };
                RootArg::Table(gpu.view_gpu(s))
            }
            (1, emit::SLOT_STRIDES) | (1, emit::SLOT_SHIFTS) => RootArg::Srv(0), // after the views are made
            (2, s) if s < 64 => {
                let slot_ = b.slot()?;
                b.view(&format!("root UAV u{s}"), ViewKind { uav: true, ..ViewKind::RAW }, slot_)?;
                RootArg::Table(gpu.view_gpu(slot_))
            }
            (0, s) => {
                let bytes = BUFFER_BYTES + ROOT_SLACK;
                let name = if shader.promoted_cbvs.iter().any(|p| p.0 == s) {
                    format!("promoted CBV b{s}")
                } else {
                    format!("root CBV b{s} (title root view)")
                };
                let i = b.root_buffer(name, bytes, false, None)?;
                RootArg::Cbv(b.va(i))
            }
            (1, s) => {
                let (name, bytes) = if let Some(p) = shader.promoted_srvs.iter().find(|p| p.0 == s) {
                    (format!("promoted SRV t{s}"), (u64::from(p.3) + ROOT_SLACK).max(BUFFER_BYTES + ROOT_SLACK))
                } else if shader.direct_constants.iter().any(|d| d.root_slot == s) {
                    (format!("direct constants t{s}"), BUFFER_BYTES + ROOT_SLACK)
                } else {
                    (format!("root SRV t{s} (title root view)"), TITLE_ROOT_BYTES)
                };
                let i = b.root_buffer(name, bytes, false, None)?;
                RootArg::Srv(b.va(i))
            }
            (2, s) => {
                let bytes = if s == emit::SLOT_FAULTS { u64::from(emit::MEMORY_FAULTS) * 4 } else { TITLE_ROOT_BYTES };
                let i = b.root_buffer(format!("root UAV u{s}"), bytes, true, None)?;
                RootArg::Uav(b.va(i))
            }
            _ => unreachable!(),
        };
        root.push((slot, kind, arg));
    }

    // Promoted tables: own SRV tables, the bundle, samplers, the UAV range.
    let mut tail = Vec::new();
    let (own, bundled) = shader.table_srv_split();
    for &(t_reg, table, entry, shape) in own {
        let s = b.slot()?;
        let kind = match ViewKind::of_promoted(shape, false) {
            Ok(k) => k,
            Err(e) => return skip(format!("promoted t{t_reg}: {e}")),
        };
        b.view(&format!("promoted t{t_reg} (table {table} entry {entry})"), kind, s)?;
        tail.push(RootArg::Table(gpu.view_gpu(s)));
    }
    if let Some((first, count)) = shader.bundle_range() {
        let base = b.next_slot;
        for _ in 0..count {
            b.slot()?;
        }
        for k in 0..u32::from(count) {
            b.null_view(base + k, false);
        }
        for &(t_reg, table, entry, shape) in bundled {
            let kind = match ViewKind::of_promoted(shape, false) {
                Ok(k) => k,
                Err(e) => return skip(format!("bundled t{t_reg}: {e}")),
            };
            b.view(&format!("bundled t{t_reg} (table {table} entry {entry})"), kind, base + u32::from(t_reg - first))?;
        }
        tail.push(RootArg::Table(gpu.view_gpu(base)));
    }
    for &(_, table, first_entry, _) in &shader.promoted_samplers {
        let Some(base) = sampler_base(table) else {
            return skip(format!("promoted samplers of table {table}"));
        };
        tail.push(RootArg::Table(gpu.sampler_gpu(base + first_entry)));
    }
    if !shader.promoted_table_uavs.is_empty() {
        let first = shader.promoted_table_uavs.iter().map(|e| e.0).min().unwrap_or(0);
        let last = shader.promoted_table_uavs.iter().map(|e| e.0).max().unwrap_or(0);
        let base = b.next_slot;
        for k in 0..=u32::from(last - first) {
            b.slot()?;
            b.null_view(base + k, true);
        }
        for &(u_reg, table, entry, shape) in &shader.promoted_table_uavs {
            let kind = match ViewKind::of_promoted(shape, true) {
                Ok(k) => k,
                Err(e) => return skip(format!("promoted u{u_reg}: {e}")),
            };
            b.view(&format!("promoted u{u_reg} (table {table} entry {entry})"), kind, base + u32::from(u_reg - first))?;
        }
        tail.push(RootArg::Table(gpu.view_gpu(base)));
    }

    // The strides and shifts tables, now that every view has its slot.
    let mut root_args = Vec::new();
    for (slot, kind, arg) in root {
        let arg = match (kind, slot) {
            (1, emit::SLOT_STRIDES) | (1, emit::SLOT_SHIFTS) => {
                let table = if slot == emit::SLOT_STRIDES { &b.strides } else { &b.shifts };
                let mut data = vec![0u8; emit::SLOT_STRIDES_COUNT as usize * 4];
                for (&s, &w) in table {
                    data[s as usize * 4..s as usize * 4 + 4].copy_from_slice(&w.to_le_bytes());
                }
                let name = if slot == emit::SLOT_STRIDES { "strides (t255)" } else { "shifts (t253)" };
                let i = b.root_buffer(name.into(), data.len() as u64, false, Some(data))?;
                RootArg::Srv(b.va(i))
            }
            _ => arg,
        };
        root_args.push(arg);
    }
    root_args.extend(tail);

    // A pixel program's quad, targets and depth.
    let (mut vertices, mut rtvs, mut dsv) = (None, Vec::new(), None);
    if let Some(layout) = vertex {
        let stride: u32 = layout.iter().map(|e| u32::from(e.cols) * 4).sum();
        let corners = [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)];
        let mut rng = b.rng("vertices");
        let start = rng.clone();
        let mut corner_data: Vec<Vec<u8>> = Vec::new();
        for &(x, y) in &corners {
            if flat {
                rng = start.clone();
            }
            let mut v = Vec::new();
            for e in layout {
                for c in 0..u32::from(e.cols) {
                    let w = if e.position {
                        [x.to_bits(), y.to_bits(), 0.5f32.to_bits(), 1.0f32.to_bits()][c as usize]
                    } else if e.comp == 9 {
                        rng.float(-2.0, 2.0)
                    } else {
                        rng.below(64)
                    };
                    v.extend_from_slice(&w.to_le_bytes());
                }
            }
            corner_data.push(v);
        }
        let data: Vec<u8> = [0usize, 1, 2, 2, 1, 3].iter().flat_map(|&c| corner_data[c].clone()).collect();
        let bytes = data.len() as u64;
        let vb = committed(gpu.device(), &buffer_desc(bytes, false), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)?;
        // SAFETY: the upload buffer is mapped for its size.
        unsafe {
            let mut p = std::ptr::null_mut();
            vb.Map(0, None, Some(&mut p)).map_err(hr)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p.cast::<u8>(), data.len());
            vb.Unmap(0, None);
        }
        vertices = Some((vb, bytes as u32, stride));
        let (targets, depth) = vx_shader::emit::host::pixel_targets(&shader.dxil)?;
        let rtv_start = unsafe { gpu.rtvs.GetCPUDescriptorHandleForHeapStart() };
        let max_target = targets.iter().map(|t| t.0).max().map_or(0, |m| m + 1);
        for n in 0..max_target {
            let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_start.ptr + n * gpu.rtv_step };
            let format = targets.iter().find(|t| t.0 == n).map(|t| t.1);
            let Some(format) = format else {
                // SAFETY: a null RTV for an unused target slot below a used one.
                unsafe {
                    let d = D3D12_RENDER_TARGET_VIEW_DESC { Format: DXGI_FORMAT_R32G32B32A32_FLOAT, ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D, ..Default::default() };
                    gpu.device().CreateRenderTargetView(None, Some(&d), at);
                }
                rtvs.push(at);
                continue;
            };
            let desc = tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, u64::from(size), size, 1, 1, format, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
            let name = format!("render target {n}");
            let rng = b.rng(&name);
            let chaos = b.chaos;
            let r = make_res(gpu, name, desc, D3D12_RESOURCE_STATE_RENDER_TARGET, true, |n| rng.clone().bytes(n, chaos))?;
            // SAFETY: a view of a live target.
            unsafe { gpu.device().CreateRenderTargetView(&r.res, None, at) };
            b.res.push(r);
            rtvs.push(at);
        }
        if depth != DXGI_FORMAT_UNKNOWN {
            let desc = tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, u64::from(size), size, 1, 1, depth, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
            let half = 0.5f32.to_bits().to_le_bytes();
            let r = make_res(gpu, "depth".into(), desc, D3D12_RESOURCE_STATE_DEPTH_WRITE, true, |n| {
                let mut v: Vec<u8> = half.iter().copied().cycle().take(n).collect();
                if depth == DXGI_FORMAT_D32_FLOAT_S8X24_UINT {
                    // The stencil plane (after the depth plane): zeros.
                    let depth_bytes = (size * size * 4) as usize;
                    v[depth_bytes.min(n)..].fill(0);
                }
                v
            })?;
            let at = unsafe { gpu.dsvs.GetCPUDescriptorHandleForHeapStart() };
            // SAFETY: a view of a live depth target.
            unsafe { gpu.device().CreateDepthStencilView(&r.res, None, at) };
            b.res.push(r);
            dsv = Some(at);
        }
    }
    let slots = b.next_slot - PLAN_FIRST;
    let arenas: Vec<Arena> = b.arenas.into_iter().flatten().collect();
    for a in arenas.iter().filter(|a| a.reserved < ARENA_RESERVED) {
        notes.insert(format!("root views reserve {} MiB here, not 4 GiB: a read past that is out of every resource", a.reserved >> 20));
    }
    Ok(Ok(Plan { res: b.res, user, root: root_args, vertices, rtvs, dsv, slots, notes, _arenas: arenas }))
}

// ---------------------------------------------------------------------------------------
// Running

/// One run of `pso`: writable resources back to their initial contents, the dispatch or the
/// draw, every output read back (packed, in [`Plan::res`] order of the outputs).
#[allow(clippy::too_many_arguments)]
fn run(
    gpu: &mut Gpu,
    plan: &Plan,
    root_sig: &ID3D12RootSignature,
    pso: &ID3D12PipelineState,
    pixel: bool,
    groups: [u32; 3],
    size: u32,
) -> Result<Vec<Vec<u8>>, String> {
    gpu.begin()?;
    let list = gpu.list.clone();
    let outputs: Vec<&Res> = plan.res.iter().filter(|r| r.output).collect();
    let mut backs = Vec::new();
    // SAFETY: commands on live objects; the wait below keeps them alive while they run.
    unsafe {
        for r in &outputs {
            list.ResourceBarrier(&[barrier(&r.res, r.state, D3D12_RESOURCE_STATE_COPY_DEST)]);
            r.record_fill(&list);
            list.ResourceBarrier(&[barrier(&r.res, D3D12_RESOURCE_STATE_COPY_DEST, r.state)]);
        }
        list.SetDescriptorHeaps(&[Some(gpu.views.clone()), Some(gpu.samplers.clone())]);
        if pixel {
            list.SetGraphicsRootSignature(root_sig);
            list.SetPipelineState(pso);
            // Parameter 0: the vertex stage's user data (none); 1: the pixel stage's.
            list.SetGraphicsRoot32BitConstants(0, 1, [0u32].as_ptr().cast(), 0);
            list.SetGraphicsRoot32BitConstants(1, plan.user.len() as u32, plan.user.as_ptr().cast(), 0);
            for (k, arg) in plan.root.iter().enumerate() {
                let p = 2 + k as u32;
                match *arg {
                    RootArg::Table(h) => list.SetGraphicsRootDescriptorTable(p, h),
                    RootArg::Cbv(va) => list.SetGraphicsRootConstantBufferView(p, va),
                    RootArg::Srv(va) => list.SetGraphicsRootShaderResourceView(p, va),
                    RootArg::Uav(va) => list.SetGraphicsRootUnorderedAccessView(p, va),
                }
            }
            let (vb, bytes, stride) = plan.vertices.as_ref().ok_or("no vertices")?;
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.IASetVertexBuffers(0, Some(&[D3D12_VERTEX_BUFFER_VIEW { BufferLocation: vb.GetGPUVirtualAddress(), SizeInBytes: *bytes, StrideInBytes: *stride }]));
            list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: size as f32, Height: size as f32, MinDepth: 0.0, MaxDepth: 1.0 }]);
            list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: size as i32, bottom: size as i32 }]);
            let rtvs = (!plan.rtvs.is_empty()).then_some(plan.rtvs.as_ptr());
            let dsv = plan.dsv.as_ref().map(|d| d as *const _);
            list.OMSetRenderTargets(plan.rtvs.len() as u32, rtvs, false, dsv);
            list.DrawInstanced(6, 1, 0, 0);
        } else {
            list.SetComputeRootSignature(root_sig);
            list.SetPipelineState(pso);
            list.SetComputeRoot32BitConstants(0, plan.user.len() as u32, plan.user.as_ptr().cast(), 0);
            for (k, arg) in plan.root.iter().enumerate() {
                let p = 1 + k as u32;
                match *arg {
                    RootArg::Table(h) => list.SetComputeRootDescriptorTable(p, h),
                    RootArg::Cbv(va) => list.SetComputeRootConstantBufferView(p, va),
                    RootArg::Srv(va) => list.SetComputeRootShaderResourceView(p, va),
                    RootArg::Uav(va) => list.SetComputeRootUnorderedAccessView(p, va),
                }
            }
            list.Dispatch(groups[0], groups[1], groups[2]);
        }
        for r in &outputs {
            let bytes = if r.is_buffer() { r.desc.Width } else { r.foot.total };
            let back = committed(gpu.device(), &buffer_desc(bytes, false), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)?;
            list.ResourceBarrier(&[barrier(&r.res, r.state, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            r.record_read(&list, &back);
            list.ResourceBarrier(&[barrier(&r.res, D3D12_RESOURCE_STATE_COPY_SOURCE, r.state)]);
            backs.push(back);
        }
    }
    gpu.submit(gpu.timeout)?;
    let mut out = Vec::new();
    for (r, back) in outputs.iter().zip(&backs) {
        // SAFETY: a finished readback buffer, mapped for its size.
        unsafe {
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(hr)?;
            let base = p.cast::<u8>();
            let mut packed = vec![0u8; if r.is_buffer() { r.desc.Width as usize } else { r.foot.packed_total() }];
            if r.is_buffer() {
                std::ptr::copy_nonoverlapping(base, packed.as_mut_ptr(), packed.len());
            } else {
                r.foot.rows_of(|_, at, to, n| std::ptr::copy_nonoverlapping(base.add(at), packed[to..].as_mut_ptr(), n));
            }
            back.Unmap(0, None);
            out.push(packed);
        }
    }
    Ok(out)
}

/// Names the input a page fault reported in `error` (DRED) lies in or past: a buffer read out
/// of bounds through a root view, which has none on the host.
fn fault_place(plan: &Plan, error: &str) -> String {
    let Some(at) = error
        .split("page fault at 0x")
        .nth(1)
        .and_then(|h| u64::from_str_radix(h.split(|c: char| !c.is_ascii_hexdigit()).next()?, 16).ok())
    else {
        return String::new();
    };
    let mut best: Option<(u64, &Res)> = None;
    for r in plan.res.iter().filter(|r| r.is_buffer()) {
        // SAFETY: a plain getter.
        let va = unsafe { r.res.GetGPUVirtualAddress() } + r.offset;
        if va <= at && best.is_none_or(|(b, _)| va > b) {
            best = Some((va, r));
        }
    }
    match best {
        Some((va, r)) if at - va < r.desc.Width => format!(" (in {}, byte {:#x})", r.name, at - va),
        Some((va, r)) => format!(" ({:#x} bytes past the end of {}, the nearest input below it)", at - va - r.desc.Width, r.name),
        None => " (below every input buffer)".into(),
    }
}

/// The dwords (as byte offsets) where `a` and `b` differ.
fn differing(a: &[u8], b: &[u8]) -> Vec<usize> {
    a.chunks(4).zip(b.chunks(4)).enumerate().filter(|(_, (x, y))| x != y).map(|(i, _)| i * 4).collect()
}

#[test]
fn differing_names_each_changed_dword_once() {
    let a = [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
    let mut b = a;
    b[5] ^= 1;
    b[6] ^= 1;
    b[11] ^= 0x80;
    assert_eq!(differing(&a, &b), [4, 8]);
    assert!(differing(&a, &a).is_empty());
}

// ---------------------------------------------------------------------------------------
// The test

/// One program's outcome, for the summary.
#[derive(Default)]
struct Outcome {
    name: String,
    /// Filled only after checking the compute container read for this proof.
    proof_hash: Option<String>,
    stage: String,
    status: String,
    /// None until both translations are available.
    changed_dxil: Option<bool>,
    completed: usize,
    written_seeds: usize,
    device_lost: bool,
    outputs: usize,
    written: BTreeSet<String>,
    zero: BTreeSet<String>,
    unwritten: BTreeSet<String>,
    /// Outputs with dwords that differ between runs of one side: the most of them in a seed.
    nondeterministic: BTreeMap<String, usize>,
    /// Per output: the seeds it was compared in, and those it was left out of as unstable.
    compared: BTreeMap<String, (usize, usize)>,
    differences: usize,
    notes: BTreeSet<String>,
}

impl Outcome {
    /// Heap picks can share a name. Use the readback ordinal among writable resources
    /// because the number of read-only views in the plan can vary with the seed.
    fn output_key(&self, ordinal: usize, name: &str) -> String {
        if self.proof_hash.is_some() { format!("[{ordinal}] {name}") } else { name.to_owned() }
    }

    /// Record one output for this seed and report whether it has a stable, nonzero write.
    fn record_output(
        &mut self,
        ordinal: usize,
        name: &str,
        unstable: usize,
        data: &[u8],
        init: &[u8],
    ) -> bool {
        let key = self.output_key(ordinal, name);
        let tally = self.compared.entry(key.clone()).or_default();
        if unstable != 0 {
            tally.1 += 1;
            let most = self.nondeterministic.entry(key).or_default();
            *most = (*most).max(unstable);
            return false;
        }
        tally.0 += 1;
        if data.iter().all(|&x| x == 0) {
            self.zero.insert(key);
        } else if data == init {
            self.unwritten.insert(key);
        } else {
            self.written.insert(key);
            return true;
        }
        false
    }

    /// Counts in `compared` cover individual outputs. Checking the totals as well as the
    /// seed count prevents a missing output or a skipped comparison from passing.
    fn tune_proof(&self, profile: &str, seeds: &[u64]) -> (bool, String) {
        let requested = seeds.len();
        let changed = self.changed_dxil == Some(true);
        let complete = !self.device_lost
            && requested > 0
            && self.completed == requested
            && self.outputs > 0
            && self.compared.len() == self.outputs
            && self.compared.values().all(|&(checked, skipped)| checked + skipped == requested);
        let deterministic = complete
            && self.nondeterministic.is_empty()
            && self.compared.values().all(|&(_, skipped)| skipped == 0);
        let matching = deterministic && self.differences == 0;
        let non_vacuous = complete && self.written_seeds == requested && !self.written.is_empty();
        let pass = self.proof_hash.as_ref() == Some(&self.name) && changed && matching && non_vacuous;
        // Windows file stems can contain spaces. Keep each key=value a single token.
        let name = self.name.replace('%', "%25").replace(' ', "%20").replace('=', "%3D");
        let ids = seeds.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
        let line = format!(
            "TUNE_PROOF name={name} profile={profile} seeds={requested} seed_ids={ids} completed={} \
             changed_dxil={} complete={} deterministic={} matching={} non_vacuous={} \
             outputs={} written={} written_seeds={} unstable={} differences={} pass={}",
            self.completed, u8::from(changed), u8::from(complete), u8::from(deterministic),
            u8::from(matching), u8::from(non_vacuous), self.outputs, self.written.len(),
            self.written_seeds, self.nondeterministic.len(), self.differences, u8::from(pass)
        );
        (pass, line)
    }
}

#[test]
fn profile_proof_tracks_same_named_outputs_by_readback_ordinal() {
    let mut o = Outcome {
        name: "0123456789abcdef".into(),
        proof_hash: Some("0123456789abcdef".into()),
        changed_dxil: Some(true),
        completed: 2,
        written_seeds: 2,
        outputs: 2,
        ..Default::default()
    };
    let name = "picked from the heap by data RW Typed";
    for _ in 0..2 {
        assert!(o.record_output(0, name, 0, &[1], &[0]));
        assert!(o.record_output(1, name, 0, &[2], &[0]));
    }
    let (pass, line) = o.tune_proof("balanced", &[3, 7]);
    assert!(pass && line.contains("outputs=2 written=2 "), "{line}");

    o.completed += 1;
    o.written_seeds += 1;
    assert!(o.record_output(0, name, 0, &[1], &[0]));
    assert!(o.record_output(1, "other UAV", 0, &[2], &[0]));
    let (pass, line) = o.tune_proof("balanced", &[3, 7, 11]);
    assert!(!pass && line.contains(" complete=0 "), "{line}");
}

#[test]
fn profile_proof_requires_changed_dxil_and_a_stable_write_on_every_seed() {
    let good = || Outcome {
        name: "0123456789abcdef".into(),
        proof_hash: Some("0123456789abcdef".into()),
        changed_dxil: Some(true),
        completed: 2,
        written_seeds: 2,
        outputs: 1,
        written: BTreeSet::from(["out".into()]),
        compared: BTreeMap::from([("out".into(), (2, 0))]),
        ..Default::default()
    };
    let proof = |o: Outcome| o.tune_proof("balanced", &[3, 7]);
    let (pass, line) = proof(good());
    assert!(pass);
    assert_eq!(line, "TUNE_PROOF name=0123456789abcdef profile=balanced seeds=2 seed_ids=3,7 completed=2 \
                      changed_dxil=1 complete=1 deterministic=1 matching=1 non_vacuous=1 \
                      outputs=1 written=1 written_seeds=2 unstable=0 differences=0 pass=1");
    let (pass, line) = proof(Outcome { name: "test shader".into(), ..good() });
    assert!(!pass && line.starts_with("TUNE_PROOF name=test%20shader "));
    for rejected in [
        Outcome::default(),
        Outcome { proof_hash: None, ..good() },
        Outcome { name: "0123456789abcdee".into(), ..good() },
        Outcome { name: "0123456789ABCDEF".into(), ..good() },
        Outcome { changed_dxil: Some(false), ..good() },
        Outcome { completed: 1, ..good() },
        Outcome { device_lost: true, ..good() },
        Outcome { outputs: 0, ..good() },
        Outcome { written_seeds: 1, ..good() },
        Outcome { written: BTreeSet::new(), ..good() },
        Outcome { compared: BTreeMap::from([("out".into(), (1, 0))]), ..good() },
        Outcome { compared: BTreeMap::from([("out".into(), (1, 1))]), ..good() },
        Outcome { nondeterministic: BTreeMap::from([("out".into(), 1)]), ..good() },
        Outcome { differences: 1, ..good() },
    ] {
        let (pass, line) = proof(rejected);
        assert!(!pass && line.ends_with(" pass=0"), "{line}");
    }
}

fn translate(bytes: &[u8], on: bool, undeclared_wave: bool) -> (Result<HostShader, String>, Vec<(u8, u32, (u32, u32))>) {
    let _ = emit::take_last_heap_kinds();
    // Views picked by data at slots of their own (see `plan`); on a device without the
    // program's wave size, no wave size declared.
    let run = || emit::with_pinned_heap_picks(PIN_BASE, || emit::with_exact_opt(on, || emit::translate(bytes)));
    let shader = if undeclared_wave { emit::with_undeclared_wave_size(run) } else { run() };
    (shader.map_err(|e| e.to_string()), emit::take_last_heap_kinds())
}

/// The wave size a translation declares (its `PSV0` range), if any.
fn declared_wave(dxil: &[u8]) -> Option<u32> {
    let c = Container::parse(dxil).ok()?;
    let psv = c.part(FourCC::PSV0)?.data;
    let min = u32::from_le_bytes(psv.get(20..24)?.try_into().ok()?);
    (min != 0).then_some(min)
}

fn native_of(bytes: &[u8]) -> Option<(Container<'_>, NativeProgram)> {
    let c = Container::parse(bytes).ok()?;
    let part = c.part(FourCC::DXIL)?;
    let native = vx_shader::native_programs(part.data)
        .ok()?
        .into_iter()
        .find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms))?;
    Some((c, native))
}

/// Match emit::by_hash::hash on the declared DXBC bytes. A proof file must end there.
fn proof_hash(c: &Container<'_>, file_len: usize, stage: HwStage, name: &str) -> Result<String, String> {
    if c.raw.len() != file_len {
        return Err("trailing data after the program container".into());
    }
    if stage != HwStage::Cs {
        return Err(format!("profile proof requires a compute program, found {stage:?}"));
    }
    let hash = blake3::hash(c.raw).to_hex()[..16].to_owned();
    if name != hash {
        return Err(format!("profile proof requires the file stem to equal the program hash {hash}"));
    }
    Ok(hash)
}

#[path = "page_boundaries/page_boundary_input.rs"]
mod page_boundary_input;

#[test]
fn profile_proof_requires_compute_and_an_exact_program_hash() {
    let bytes = page_boundary_input::boundary_container(&[0xbf81_0000], 1, 0, [1; 3]);
    let (c, native) = native_of(&bytes).unwrap();
    let digest = blake3::hash(&bytes);
    let key = u64::from_be_bytes(digest.as_bytes()[..8].try_into().unwrap());
    let name = format!("{key:016x}");
    assert_eq!(proof_hash(&c, bytes.len(), native.stage, &name).unwrap(), name);
    for bad in [
        format!("{:016x}", key ^ 1), name[..15].to_owned(), format!("0{name}"), format!("g{}", &name[1..]),
    ] {
        assert!(proof_hash(&c, bytes.len(), native.stage, &bad).is_err(), "{bad}");
    }
    for stage in [HwStage::Ps, HwStage::Vs, HwStage::Ms] {
        assert!(proof_hash(&c, bytes.len(), stage, &name).is_err(), "{stage:?}");
    }
}

#[test]
fn profile_proof_rejects_trailing_bytes_under_either_hash() {
    let mut bytes = page_boundary_input::boundary_container(&[0xbf81_0000], 1, 0, [1; 3]);
    assert!(native_of(&bytes[..bytes.len() - 1]).is_none());
    let declared = blake3::hash(&bytes).to_hex();
    bytes.push(0);
    let whole = blake3::hash(&bytes).to_hex();
    // Ordinary comparisons still accept the declared container at the start of the file.
    let (c, native) = native_of(&bytes).unwrap();
    for name in [&declared[..16], &whole[..16]] {
        assert!(proof_hash(&c, bytes.len(), native.stage, name).is_err());
    }
}

/// Runs one program for every seed; differences go to `failures`.
fn one_program(gpu: &mut Gpu, set: &Settings, path: &Path, failures: &mut Vec<String>) -> Outcome {
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut o = Outcome { name: name.clone(), ..Default::default() };
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            o.status = format!("unreadable: {e}");
            return o;
        }
    };
    let Some((container, native)) = native_of(&bytes) else {
        o.status = "no console program in the container".into();
        return o;
    };
    o.stage = format!("{:?}", native.stage);
    if set.profile_b.is_some() {
        match proof_hash(&container, bytes.len(), native.stage, &name) {
            Ok(hash) => o.proof_hash = Some(hash),
            Err(reason) => {
                o.status = reason;
                return o;
            }
        }
    }
    // A device whose waves cannot be of the size the translation declares (WARP: 4 lanes)
    // refuses its pipeline: there both sides are translated without the declaration.
    let declared = match translate(&bytes, set.sides[0], false).0 {
        Ok(s) => declared_wave(&s.dxil),
        Err(_) => None,
    };
    let undeclared = declared.is_some_and(|w| !(gpu.waves.0..=gpu.waves.1).contains(&w));
    if let (true, Some(w)) = (undeclared, declared) {
        o.notes.insert(format!(
            "run without its WaveSize({w}): this device's waves are of {}..{} lanes, so cross-lane results are its own (the same for both sides)",
            gpu.waves.0, gpu.waves.1
        ));
    }
    let (a, ka) = translate(&bytes, set.sides[0], undeclared);
    let side_b = || translate(&bytes, set.sides[1], undeclared);
    let (b, kb) = match &set.profile_b {
        Some(profile) => emit::with_profile_override(profile, side_b).expect("profile checked in settings"),
        None => side_b(),
    };
    let (a, b) = match (a, b) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), Ok(_)) => {
            o.status = format!("side A does not translate: {e}");
            return o;
        }
        (Ok(_), Err(e)) => {
            o.status = format!("FAIL: side B does not translate ({e})");
            failures.push(format!("{name}: side B does not translate, side A does: {e}"));
            return o;
        }
        (Err(e), Err(_)) => {
            o.status = format!("does not translate: {e}");
            return o;
        }
    };
    o.changed_dxil = Some(a.dxil != b.dxil);
    if interface(&a) != interface(&b) || ka != kb {
        o.status = "FAIL: the two translations bind differently".into();
        failures.push(format!("{name}: interface differs between the sides:\nA {:?}\nB {:?}", interface(&a), interface(&b)));
        return o;
    }
    // The two DXIL containers, for counting what a rewrite changed (`dxc -dumpbin`), and for
    // the programs nothing here can run.
    if let Some(dir) = std::env::var_os("VX_DIFF_DUMP").map(PathBuf::from) {
        for (side, s) in [("a", &a), ("b", &b)] {
            let file = dir.join(format!("{name}.{side}.dxil"));
            if let Err(e) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&file, &s.dxil)) {
                eprintln!("gpu_diff: {}: {e}", file.display());
            }
        }
    }
    if std::env::var_os("VX_DIFF_TRANSLATE_ONLY").is_some() {
        o.status = "translated only (VX_DIFF_TRANSLATE_ONLY)".into();
        return o;
    }
    if set.profile_b.is_some() && o.changed_dxil == Some(false) {
        o.status = "skipped: identical profile DXIL".into();
        return o;
    }
    let pixel = match a.stage {
        HwStage::Cs => false,
        HwStage::Ps => true,
        other => {
            o.status = format!("skipped: {other:?} programs are not run");
            return o;
        }
    };
    // Pipelines: the root signature of side A's interface (the same as B's).
    let (vs, layout) = if pixel {
        match vx_shader::emit::host::passthrough_vs(&a) {
            Ok((vs, l)) => (Some(vs), Some(l)),
            Err(e) => {
                o.status = format!("skipped: no vertex shader for it: {e}");
                return o;
            }
        }
    } else {
        (None, None)
    };
    let root_sig = match &vs {
        Some(vs) => gpu.host.root_signature(vs, &a),
        None => gpu.host.root_signature_for(&[(&a, D3D12_SHADER_VISIBILITY_ALL)]),
    };
    let root_sig = match root_sig {
        Ok(r) => r,
        Err(e) => {
            o.status = format!("skipped: root signature refused: {e}");
            return o;
        }
    };
    let make = |dxil: &[u8]| match &vs {
        Some(vs) => gpu.host.pipeline_with(&root_sig, &vs.dxil, dxil),
        None => gpu.host.compute_pipeline_with(&root_sig, dxil),
    };
    let t = std::time::Instant::now();
    let (pa, pb) = match (make(&a.dxil), make(&b.dxil)) {
        (Ok(pa), Ok(pb)) => (pa, pb),
        (Err(e), _) => {
            o.status = format!("skipped: side A's pipeline refused: {e}");
            return o;
        }
        (Ok(_), Err(e)) => {
            o.status = format!("FAIL: side B's pipeline refused: {e}");
            failures.push(format!("{name}: side B's pipeline refused, side A's made: {e}"));
            return o;
        }
    };
    eprintln!(
        "{name}: {:?}, DXIL {} / {} bytes{}, pipelines in {:.1} s",
        a.stage,
        a.dxil.len(),
        b.dxil.len(),
        if o.changed_dxil == Some(false) { " (identical)" } else { "" },
        t.elapsed().as_secs_f64()
    );
    if verbose() {
        eprintln!("  interface: {:?}", interface(&a));
        eprintln!("  list kinds: {ka:?}");
    }
    for &seed in &set.seeds {
        if let Err(e) = gpu.begin() {
            o.status = format!("device: {e}");
            return o;
        }
        let flat = set.flat.unwrap_or(seed % 2 == 0);
        let planned = plan(gpu, &a, &native, &ka, layout.as_deref(), seed, set.size, flat);
        let plan = match planned {
            Ok(Ok(p)) => p,
            Ok(Err(Skip(why))) => {
                // SAFETY: closes the list the plan was recorded into; nothing of it runs.
                let _ = unsafe { gpu.list.Close() };
                o.status = format!("skipped: {why}");
                return o;
            }
            Err(e) => {
                // SAFETY: closes the list the plan was recorded into; nothing of it runs.
                let _ = unsafe { gpu.list.Close() };
                o.status = format!("skipped: the inputs could not be made: {e}");
                return o;
            }
        };
        if verbose() {
            eprintln!("  seed {seed}: inputs planned, uploading");
        }
        if let Err(e) = gpu.submit(gpu.timeout) {
            o.status = format!("device: uploading the inputs: {e}");
            return o;
        }
        let groups = set.groups;
        // A and B in turns, twice: a dword that differs between two runs of the same side
        // (wave composition of pixel quads, atomics, races between groups) is not the
        // rewrite's to answer for and is left out; every other one must be equal.
        let mut results: [Vec<Vec<Vec<u8>>>; 2] = [Vec::new(), Vec::new()];
        for round in 0..2 {
            for (side, pso) in [(0usize, &pa), (1, &pb)] {
                if verbose() {
                    eprintln!("  seed {seed}: run {} {}", ["A", "B"][side], round + 1);
                }
                match run(gpu, &plan, &root_sig, pso, pixel, groups, set.size) {
                    Ok(r) => results[side].push(r),
                    Err(e) => {
                        let e = format!("{e}{}", fault_place(&plan, &e));
                        let which = ["A", "B"][side];
                        o.status = format!("FAIL: run {which} {} of seed {seed}: {e}", round + 1);
                        failures.push(format!("{name}: seed {seed}, run {which} {}: {e}", round + 1));
                        return o;
                    }
                }
            }
        }
        o.notes.extend(plan.notes.iter().cloned());
        let outputs: Vec<&Res> = plan.res.iter().filter(|r| r.output).collect();
        o.outputs = outputs.len();
        let mut wrote = false;
        for (k, r) in outputs.iter().enumerate() {
            let (ra, rb) = (&results[0][0][k], &results[1][0][k]);
            let unstable: BTreeSet<usize> = differing(ra, &results[0][1][k])
                .into_iter()
                .chain(differing(rb, &results[1][1][k]))
                .collect();
            wrote |= o.record_output(k, &r.name, unstable.len(), ra, &r.init);
            if !unstable.is_empty() {
                // The whole output is left out for this seed, not only the dwords seen to move:
                // a program whose result depends on the wave's lanes can give any dword either
                // way, and two runs of a side do not show every way.
                continue;
            }
            let diffs = differing(ra, rb);
            if !diffs.is_empty() {
                o.differences += diffs.len();
                let output = o.output_key(k, &r.name);
                let mut text = format!("{name}: seed {seed}, {output}: {} dwords differ (A vs B)", diffs.len());
                for &at in diffs.iter().take(set.show) {
                    let w = |v: &[u8]| u32::from_le_bytes(v[at..at + 4].try_into().unwrap_or([0; 4]));
                    text.push_str(&format!(
                        "\n    {}: A {:#010x} ({:e}) B {:#010x} ({:e})",
                        r.place(at),
                        w(ra),
                        f32::from_bits(w(ra)),
                        w(rb),
                        f32::from_bits(w(rb))
                    ));
                }
                eprintln!("  {text}");
                failures.push(text);
            }
        }
        o.completed += 1;
        o.written_seeds += usize::from(wrote);
        eprintln!(
            "  seed {seed}: {} outputs, {} view slots, {} differing dwords so far",
            outputs.len(),
            plan.slots,
            o.differences
        );
    }
    // An output written in one seed is written; zero or unwritten only if never written.
    let written = o.written.clone();
    o.zero.retain(|n| !written.contains(n));
    o.unwritten.retain(|n| !written.contains(n) && !o.zero.contains(n));
    o.status = if o.differences == 0 { "ran: no difference".into() } else { "FAIL: differences".into() };
    o
}

/// Translates each program of `VX_DIFF_PROGRAMS` both ways as for an RX 9070 XT and writes
/// both containers to `VX_DIFF_DUMP`, without making any device (not even WARP's): what a
/// rewrite changed can be counted (`dxc -dumpbin`) while the card is busy with something else.
#[test]
#[ignore]
fn translate_dump_rdna4() {
    // When all ignored tests are selected, the WARP profile run owns its DXIL dumps.
    if std::env::var_os("VX_DIFF_PROFILE_B").is_some() {
        return;
    }
    let Ok(Some(set)) = settings_of_programs(None) else {
        eprintln!("translate_dump_rdna4: set VX_DIFF_PROGRAMS");
        return;
    };
    let dir = PathBuf::from(std::env::var_os("VX_DIFF_DUMP").expect("VX_DIFF_DUMP: where to write"));
    std::fs::create_dir_all(&dir).expect("VX_DIFF_DUMP");
    set_host_rdna4();
    for path in &set.programs {
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let bytes = std::fs::read(path).expect("program");
        let mut same = true;
        let mut dxil = Vec::new();
        for (side, on) in [("a", set.sides[0]), ("b", set.sides[1])] {
            match translate(&bytes, on, false).0 {
                Ok(s) => {
                    std::fs::write(dir.join(format!("{name}.{side}.dxil")), &s.dxil).expect("write");
                    dxil.push(s.dxil);
                }
                Err(e) => {
                    eprintln!("{name}: side {side} does not translate: {e}");
                    same = false;
                }
            }
        }
        same &= dxil.len() == 2 && dxil[0] == dxil[1];
        eprintln!("{name}: {}", if same { "same DXIL" } else { "DXIL differs" });
    }
}

/// Run with `--ignored --exact profile_production_rdna4` to compare with game warm-up dumps.
/// Keep production heap picks and wave sizes on both sides, without creating a device.
#[test]
#[ignore]
fn profile_production_rdna4() {
    let Some(profile) = std::env::var_os("VX_DIFF_PROFILE_B") else { return };
    let Some(dir) = std::env::var_os("VX_DIFF_DUMP") else { return };
    let profile = profile.to_str().expect("VX_DIFF_PROFILE_B").trim();
    let set = settings_of_programs(Some(profile.to_owned())).expect("profile inputs").expect("VX_DIFF_PROGRAMS");
    let dir = PathBuf::from(dir);
    vx_core::ensure_outside_repo(&dir).expect("VX_DIFF_DUMP must be outside the workspace");
    std::fs::create_dir_all(&dir).expect("VX_DIFF_DUMP");
    set_host_rdna4();
    for path in &set.programs {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let (container, native) = native_of(&bytes).unwrap_or_else(|| panic!("{name}: no console program"));
        let hash = proof_hash(&container, bytes.len(), native.stage, &name).unwrap_or_else(|e| panic!("{name}: {e}"));

        let a = emit::translate(&bytes).unwrap_or_else(|e| panic!("{hash}: side A: {e}"));
        let ka = emit::take_last_heap_kinds();
        let b = emit::with_profile_override(profile, || emit::translate(&bytes))
            .unwrap_or_else(|| panic!("unknown VX_DIFF_PROFILE_B={profile:?}"))
            .unwrap_or_else(|e| panic!("{hash}: side B: {e}"));
        let kb = emit::take_last_heap_kinds();
        assert_eq!(interface(&a), interface(&b), "{hash}: binding interface differs");
        assert_eq!(ka, kb, "{hash}: heap kinds differ");
        for (side, shader) in [("a", &a), ("b", &b)] {
            let file = dir.join(format!("{hash}.production.{side}.dxil"));
            std::fs::write(&file, &shader.dxil).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        }
    }
}

/// WARP processes the requested paths in order. A lost or unavailable device leaves a
/// suffix without outcomes. Emit explicit rejections for that suffix too.
fn report_proofs(set: &Settings, outcomes: &[Outcome], failures: &mut Vec<String>) {
    let Some(profile) = &set.profile_b else { return };
    for (i, path) in set.programs.iter().enumerate() {
        let skipped;
        let outcome = match outcomes.get(i) {
            Some(o) => o,
            None => {
                skipped = Outcome {
                    name: path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
                    status: "skipped: WARP unavailable".into(),
                    ..Default::default()
                };
                &skipped
            }
        };
        let (pass, line) = outcome.tune_proof(profile, &set.seeds);
        // Start on a fresh line even when libtest has printed a test name without a newline.
        println!("\n{line}");
        if !pass {
            failures.push(format!("{}: rejected profile {profile} ({})", outcome.name, outcome.status));
        }
    }
}

#[test]
#[ignore]
fn gpu_diff_exact_opt() {
    let set = match settings() {
        Ok(Some(set)) => set,
        Ok(None) => {
            eprintln!("gpu_diff: set VX_DIFF_PROGRAMS to a directory of console containers or a list of them");
            return;
        }
        Err(e) => panic!("gpu_diff: {e}"),
    };
    report_crashes();
    let mut failures = Vec::new();
    let mut gpu = match Gpu::new(set.hardware, set.as_rdna4) {
        Ok(g) => g,
        Err(e) => {
            if set.profile_b.is_some() {
                report_proofs(&set, &[], &mut failures);
                panic!("gpu_diff: no WARP device: {e}");
            }
            eprintln!("gpu_diff: no {} device: {e}", if set.hardware { "hardware" } else { "WARP" });
            return;
        }
    };
    eprintln!(
        "gpu_diff on {}{}: side A REVIVE_EXACT_OPT={}, side B ={}; seeds {:?}; groups {:?}; pixel target {}x{}",
        gpu.name,
        if set.as_rdna4 { ", translated as for an RX 9070 XT" } else { "" },
        u8::from(set.sides[0]),
        u8::from(set.sides[1]),
        set.seeds,
        set.groups,
        set.size,
        set.size
    );
    // On the card: only what ran to the end on WARP (`VX_DIFF_FINISHED`).
    let allowed = set.hardware.then(|| finished_names(set.finished.as_deref().expect("checked in settings")));
    let mut finished = Vec::new();
    let mut outcomes = Vec::new();
    for path in &set.programs {
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if allowed.as_ref().is_some_and(|a| !a.contains(&stem)) {
            outcomes.push(Outcome { name: stem, status: "skipped: not recorded as finished on WARP".into(), ..Default::default() });
            continue;
        }
        let mut o = one_program(&mut gpu, &set, path, &mut failures);
        eprintln!("{}: {}", o.name, o.status);
        if o.status.starts_with("ran") || o.status == "FAIL: differences" {
            finished.push(o.name.clone());
        }
        // SAFETY: a plain query.
        let removed = unsafe { gpu.device().GetDeviceRemovedReason() };
        // On the card, any run that did not finish ends the test: nothing more is sent to a
        // device that may be about to be reset.
        let gone = o.status.starts_with("device")
            || removed.is_err()
            || (set.hardware && o.status.starts_with("FAIL: run"));
        if let Err(e) = removed {
            o.device_lost = true;
            eprintln!("gpu_diff: the device is gone ({}); the programs after {} are not run", hr(e), o.name);
        }
        outcomes.push(o);
        if gone {
            break;
        }
    }
    report_proofs(&set, &outcomes, &mut failures);
    if let (false, Some(path)) = (set.hardware, &set.finished) {
        let mut all = finished_names(path);
        all.extend(finished);
        let text: String = all.iter().map(|n| format!("{n}\n")).collect();
        std::fs::write(path, text).expect("write VX_DIFF_FINISHED");
    }
    eprintln!("\n== gpu_diff summary ({} programs) ==", outcomes.len());
    for o in &outcomes {
        eprintln!(
            "{} {:3} {}{} | outputs {}: written {}, all zero {}, unwritten {}, partly unstable {}",
            o.name,
            o.stage,
            o.status,
            if o.changed_dxil == Some(false) { " (same DXIL)" } else { "" },
            o.outputs,
            o.written.len(),
            o.zero.len(),
            o.unwritten.len(),
            o.nondeterministic.len()
        );
        for (what, set) in [("written", &o.written), ("all zero", &o.zero), ("unwritten", &o.unwritten), ("note", &o.notes)] {
            if !set.is_empty() {
                eprintln!("    {what}: {}", set.iter().cloned().collect::<Vec<_>>().join("; "));
            }
        }
        if !o.nondeterministic.is_empty() {
            let each: Vec<String> = o
                .nondeterministic
                .iter()
                .map(|(n, d)| {
                    let (c, l) = o.compared.get(n).copied().unwrap_or_default();
                    format!("{n} (up to {d} dwords moved; compared in {c} seeds, left out of {l})")
                })
                .collect();
            eprintln!("    unstable between runs of one side: {}", each.join("; "));
        }
    }
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// `VX_DIFF_VERBOSE`: the interface, the list kinds and each step of a seed in the log.
fn verbose() -> bool {
    std::env::var_os("VX_DIFF_VERBOSE").is_some()
}

/// A crash of this process (an exception nobody handles), named before Windows ends it: the
/// exception, the module and offset it happened in, and for an access violation the address.
/// Why: WARP runs the programs in this process, and a fault it does not catch itself ends the
/// test with no word of where; with this, the log says whether it was WARP's code.
fn report_crashes() {
    #[repr(C)]
    struct ExceptionRecord {
        code: u32,
        flags: u32,
        record: *const ExceptionRecord,
        address: *const std::ffi::c_void,
        parameters: u32,
        information: [usize; 15],
    }
    #[repr(C)]
    struct ExceptionPointers {
        record: *const ExceptionRecord,
        context: *const std::ffi::c_void,
    }
    type Filter = unsafe extern "system" fn(*const ExceptionPointers) -> i32;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetUnhandledExceptionFilter(filter: Option<Filter>) -> Option<Filter>;
        fn GetModuleHandleExW(flags: u32, address: *const std::ffi::c_void, module: *mut isize) -> i32;
        fn GetModuleFileNameW(module: isize, name: *mut u16, size: u32) -> u32;
    }
    unsafe extern "system" fn filter(info: *const ExceptionPointers) -> i32 {
        // SAFETY: Windows passes a valid record; the module calls take valid out pointers.
        unsafe {
            let r = &*(*info).record;
            let mut module = 0isize;
            let mut name = [0u16; 260];
            // FROM_ADDRESS | UNCHANGED_REFCOUNT
            let place = if GetModuleHandleExW(6, r.address, &mut module) != 0 {
                let n = GetModuleFileNameW(module, name.as_mut_ptr(), 260) as usize;
                let file = String::from_utf16_lossy(&name[..n]);
                let file = file.rsplit('\\').next().unwrap_or("?").to_owned();
                format!("{file}+{:#x}", r.address as usize - module as usize)
            } else {
                format!("{:#x}", r.address as usize)
            };
            let access = if r.code == 0xC000_0005 && r.parameters >= 2 {
                format!(", {} at {:#x}", if r.information[0] == 1 { "writing" } else { "reading" }, r.information[1])
            } else {
                String::new()
            };
            eprintln!("gpu_diff: this process crashed: exception {:#010x} in {place}{access}", r.code);
        }
        0 // EXCEPTION_CONTINUE_SEARCH
    }
    // SAFETY: installs a filter that only reads the record and prints.
    unsafe {
        SetUnhandledExceptionFilter(Some(filter));
    }
}
