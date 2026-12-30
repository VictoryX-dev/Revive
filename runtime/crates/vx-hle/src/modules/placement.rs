//! Which of the host's processors the title runs on.
//!
//! The console is uniform: eight cores of one kind with two hardware
//! threads each, seven of them the title's, which are the fourteen
//! processors its masks count. The title places its threads by those
//! numbers with `SetThreadGroupAffinity`, its only placement call (the five
//! recording threads share 8 to 12). On the console that only keeps groups
//! of threads apart; it says nothing about which of a host's cores are the
//! better ones, and a host has kinds: cores with a larger shared cache, or
//! cores of a faster class.
//!
//! `VICTORYX_CORES` says what is done:
//! - `fast`, the default: the threads that run the title are bound to the
//!   host's better cores ([`better`]), with the layer's threads that do a
//!   frame's work beside them, and the title's masks are not passed on: the
//!   host's scheduler spreads those threads over those cores. Every other
//!   thread runs on all the processors the process was started with, so
//!   that compiles and writes do not take processors from the title's
//!   threads while the others idle: the layer's pipeline workers, its
//!   writers and watchers, the emulated console units (storage, XMA), and
//!   the host libraries' threads (the host D3D12's, the card driver's, the
//!   host's thread pool). The process itself is not bound: a thread's mask
//!   must lie inside its process's. A new thread starts with its process's
//!   mask, not its creator's (on Windows; Wine's server does the same), so
//!   each thread is bound by itself, before it runs anything of its own:
//!   - the title's main thread first thing (`spawn_main`'s start, [`title_thread`]);
//!   - every thread a title image creates: the title's `CreateThread` is
//!     this module's, which creates it suspended and binds it ([`CreateThread`]);
//!   - the layer's threads that run title code (the task queues' workers,
//!     delayed deliveries and completions, input callbacks, suspend
//!     routines) as each starts ([`title_thread`]);
//!   - the layer's frame threads as each starts (`vx_gpu::on_frame_thread`).
//!
//!   A mask a title image gives a thread with `SetThreadAffinityMask` (the
//!   video library's, for its own threads: one console processor) is not
//!   passed on either ([`SetThreadAffinityMask`]): it would take the thread
//!   off those cores, or put it on one processor of them.
//!
//!   A thread the card driver starts from the host's own side under Proton
//!   is not a Windows thread: it takes its creator's mask (Linux), which is
//!   all of the process's processors unless a bound thread created it. A host
//!   whose cores are all alike to the process binds nothing. A CPU whose
//!   fastest cores sit under several third-level caches of one size (a
//!   symmetric multi-CCD part) counts as all alike: binding the title to one
//!   CCD gave more long frames while streaming (#1802).
//! - `ccd`: as `fast`, but on such a CPU the title's threads are bound to the
//!   first CCD that holds all of the console's processors (the placement of
//!   #1223, for CPU-bound runs that gain from one shared cache).
//! - `title`: the process is not bound, and a mask of console processors is
//!   translated: each console processor is one host core, taken in the
//!   host's order, and the thread may run on every hardware thread of the
//!   cores its mask names. (The call as it was put the five recording
//!   threads on two cores and a half on Windows, which numbers a core's two
//!   hardware threads next to each other: the other hardware thread of a
//!   recording thread's core busy for 76 to 84% of its running time, kernel
//!   traces.) A host that cannot give each console processor
//!   a core of its own gets no placement.
//! - `free`: nothing is bound and no mask is passed on.
//! - `split` (or `split:<n>`), adapted from `Edynu/larp-amd-rdna`: splits the
//!   host's cores between title/frame threads and all other threads (pipeline
//!   compiles, storage, audio, host D3D12/driver threads via `.CRT$XLAW`
//!   `DLL_THREAD_ATTACH`). With bare `split`, asymmetric CPUs (dual-CCD X3D,
//!   hybrid P+E) and symmetric dual-CCD CPUs with a console-sized CCD (e.g.
//!   16-core `8+8`) split along their natural cache/class boundary; homogeneous
//!   4–12 core CPUs reserve `N / 3` tail cores (`6c -> 4+2`, `8c -> 6+2`,
//!   `12c -> 8+4`). `split:<n>` reserves exactly `<n>` tail cores (clamped to
//!   `1..N-1`). Hosts with fewer than four cores get no placement.
#![allow(non_snake_case)]
// Title code calls this through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Mutex, OnceLock};

use crate::modules::files::host;
use crate::{HleModule, hle_export};

pub mod title_prio;
use title_prio::SetThreadPriority;

/// `GROUP_AFFINITY`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

/// Processors the console gives a title, numbered from 0.
const CONSOLE_PROCESSORS: usize = 14;

/// Why the host has no core for each console processor.
#[derive(Clone, Copy)]
enum NoCores {
    /// The host would not describe its cores.
    NotTold,
    /// Its processors are in more than one group: a thread's mask names
    /// processors of one group only.
    Groups,
    /// It has this many cores of its fastest kind, fewer than the console
    /// has processors.
    Few(usize),
}

/// The host's cores of its fastest kind in the host's order, as the mask of
/// each core's processors: the first [`CONSOLE_PROCESSORS`] of them, one
/// for each console processor.
fn cores() -> &'static Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    static CORES: OnceLock<Result<[u64; CONSOLE_PROCESSORS], NoCores>> = OnceLock::new();
    CORES.get_or_init(|| {
        let cores = host_cores();
        match &cores {
            Ok(cores) => tracing::info!(
                "thread placement: a console processor is a host core; console processors 0 to {} are the host's \
                 processors {}",
                CONSOLE_PROCESSORS - 1,
                cores.iter().map(|&core| listed(core)).collect::<Vec<_>>().join(", ")
            ),
            Err(why) => tracing::info!(
                "thread placement: the host has no core for each of the console's {CONSOLE_PROCESSORS} processors \
                 ({}); the title's placement of its threads is not passed on",
                match why {
                    NoCores::NotTold => "it would not describe its cores".to_owned(),
                    NoCores::Groups => "its processors are in more than one group".to_owned(),
                    NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                }
            ),
        }
        cores
    })
}

/// `RelationProcessorCore`.
const CORE: u32 = 0;
/// `RelationCache`.
const CACHE: u32 = 2;

/// The host's description of itself by `relation`
/// (`GetLogicalProcessorInformationEx`): of each entry, its bytes.
fn described(relation: u32) -> Option<Vec<Vec<u8>>> {
    let describe = host!("kernel32.dll", "GetLogicalProcessorInformationEx": extern "system" fn(u32, *mut u8, *mut u32) -> i32);
    let mut len = 0u32;
    describe(relation, std::ptr::null_mut(), &mut len);
    // (In 8-byte words: the entries hold 8-byte masks.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    if len == 0 || describe(relation, words.as_mut_ptr().cast(), &mut len) == 0 {
        return None;
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let size = word(&bytes, at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return None;
        }
        if word(&bytes, at, 4) as u32 == relation {
            entries.push(bytes[at..at + size].to_vec());
        }
        at += size;
    }
    Some(entries)
}

/// The `n` bytes of `bytes` at `at` as a number.
fn word(bytes: &[u8], at: usize, n: usize) -> u64 {
    bytes[at..at + n].iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
}

/// Returns the host's physical core count in group 0 (or via CPU Sets on
/// multi-group CPUs), for adaptive feature gating.
pub fn physical_core_count() -> Option<usize> {
    if let Ok(cores) = classed_cores()
        && !cores.is_empty()
    {
        return Some(cores.len());
    }
    if let Some((get_sets, _)) = cpu_set_apis()
        && let Some(entries) = query_cpu_sets(get_sets)
    {
        let mut keys: Vec<(u16, u8)> = entries.iter().map(|e| (e.group, e.core_index)).collect();
        keys.sort_unstable();
        keys.dedup();
        if !keys.is_empty() {
            return Some(keys.len());
        }
    }
    None
}

/// The host's cores: of each, its efficiency class and its processors.
fn classed_cores() -> Result<Vec<(u8, u64)>, NoCores> {
    /// A `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` of a core with one group:
    /// relationship and size, flags, efficiency class, 20 reserved bytes,
    /// the group count at 30, the group's mask at 32 and its number at 40.
    const ENTRY: usize = 48;
    let mut found = Vec::new();
    for entry in described(CORE).ok_or(NoCores::NotTold)? {
        if entry.len() < ENTRY {
            return Err(NoCores::NotTold);
        }
        if word(&entry, 30, 2) != 1 || word(&entry, 40, 2) != 0 {
            return Err(NoCores::Groups);
        }
        found.push((entry[9], word(&entry, 32, 8)));
    }
    Ok(found)
}

/// The processors under the largest L3 cache(s), restricted to the fastest core class.
///
/// On symmetric multi-CCD CPUs the equally sized L3 domains are unioned (the
/// cores are all alike), unless `one_domain` (`VICTORYX_CORES=ccd`): then the
/// lowest-numbered domain is picked when it can provide all console
/// processors; otherwise the union is kept.
fn largest_cache_mask(caches: &[(u64, u64)], fast: u64, one_domain: bool) -> u64 {
    let largest = caches
        .iter()
        .filter(|(_, mask)| *mask & fast != 0)
        .map(|(size, _)| *size)
        .max();
    let Some(largest) = largest else {
        return 0;
    };
    let mut masks: Vec<u64> = caches
        .iter()
        .filter(|(size, mask)| *size == largest && *mask & fast != 0)
        .map(|(_, mask)| *mask & fast)
        .collect();
    masks.sort_unstable();
    masks.dedup();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if one_domain
        && masks.len() > 1
        && let Some(mask) = masks
            .iter()
            .copied()
            .find(|mask| mask.count_ones() >= CONSOLE_PROCESSORS as u32)
    {
        return mask;
    }
    masks.into_iter().fold(0, |all, mask| all | mask)
}

/// The host's better cores, as a mask of their processors: of its cores of
/// the fastest class, those under the largest third-level cache where cache
/// sizes differ (or, with `VICTORYX_CORES=ccd`, one sufficiently large domain
/// when equal-sized L3 caches span multiple CCDs); otherwise all of that class. `None` where the host
/// does not describe its cores or has several processor groups.
fn better() -> Option<u64> {
    better_with_one_domain(mode() == Mode::Ccd)
}

fn better_with_one_domain(one_domain: bool) -> Option<u64> {
    /// A cache's entry: its level at 8, its size at 12, its processors'
    /// mask at 40 and their group at 48.
    const ENTRY: usize = 56;
    let cores = classed_cores().ok()?;
    let fastest = cores.iter().map(|core| core.0).max()?;
    let fast = cores.iter().filter(|core| core.0 == fastest).fold(0, |all, core| all | core.1);
    // (size, the processors under it) of each third-level cache over them.
    let caches: Vec<(u64, u64)> = described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= ENTRY && entry[8] == 3 && word(entry, 48, 2) == 0)
        .map(|entry| (word(entry, 12, 4), word(entry, 40, 8)))
        .filter(|cache| cache.1 & fast != 0)
        .collect();
    let under = largest_cache_mask(&caches, fast, one_domain);
    Some(if under & fast != 0 { under & fast } else { fast })
}

// Only asymmetric two-domain L3 layouts (dual-CCD X3D). During native NVIDIA
// startup warmup the title is waiting on pipeline compilation, so nvgpucomp64
// workers benefit from the larger L3 (3D V-Cache) physical cores first and
// restore their affinity mask immediately after each compile.
// Ported from `larpcity/larp#6307` (GPL-3.0-or-later).
fn preload_cores(cores: &[(u8, u64)], caches: &[(u64, u64)]) -> Option<(u64, u64)> {
    let &[(a, first), (b, second)] = caches else { return None };
    if a == b || a == 0 || b == 0 || first & second != 0 || first == 0 || second == 0 {
        return None;
    }
    let (large, small) = if a > b { (first, second) } else { (second, first) };
    let mut seen = 0;
    let mut large_cpus = 0;
    let mut small_cpus = 0;
    for &(_, core) in cores {
        let in_large = core & large != 0;
        let in_small = core & small != 0;
        if core == 0
            || core & seen != 0
            || (in_large && core & large != core)
            || (in_small && core & small != core)
            || (in_large && in_small)
        {
            return None;
        }
        seen |= core;
        let first_sibling = core & core.wrapping_neg();
        if in_large {
            large_cpus |= first_sibling;
        } else if in_small {
            small_cpus |= first_sibling;
        }
    }
    (seen == (first | second) && large_cpus != 0).then_some((large_cpus, small_cpus))
}

// GroupCount occupies two formerly reserved bytes. The older layout
// has one GroupMask at the same offset and reports zero in those bytes.
fn single_group_cache(entry: &[u8]) -> bool {
    word(entry, 16, 4) == 0 && word(entry, 38, 2) <= 1
}

/// Reads single-group L3 topology for temporary native NVIDIA warmup preload
/// placement ([`vx_gpu::set_preload_cores`]). Returns `(large_l3_phys, small_l3_phys)`
/// only for complete asymmetric two-domain L3 layouts covering `system`.
#[cfg(all(windows, target_arch = "x86_64"))]
fn preload_domains(system: u64) -> Option<(u64, u64)> {
    let cores = classed_cores().ok()?;
    if cores.iter().fold(0, |all, core| all | core.1) != system {
        return None;
    }
    let entries = described(CACHE)?;
    let mut caches = Vec::new();
    for entry in entries {
        if entry.len() < 56 || entry[8] > 3 {
            return None;
        }
        if entry[8] == 3 {
            if word(&entry, 48, 2) != 0 || !single_group_cache(&entry) {
                return None;
            }
            caches.push((word(&entry, 12, 4), word(&entry, 40, 8)));
        }
    }
    preload_cores(&cores, &caches)
}

/// What `VICTORYX_CORES` asks for (the module's text).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Fast,
    /// `fast`, with one CCD picked on a symmetric multi-CCD CPU.
    Ccd,
    Title,
    Free,
    /// Hard affinity split between title/frame cores and background/driver cores
    /// (`split` adaptive default or `split:<n>` explicit tail core count).
    Split(Option<usize>),
}

/// The mode, read when first asked ([`start`]).
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_mode(std::env::var_os("VICTORYX_CORES").as_deref());
        if mode == Mode::Free {
            tracing::info!("thread placement: VICTORYX_CORES=free; nothing is bound");
        }
        mode
    })
}

/// `VICTORYX_CORES` (`fast`, `ccd`, `title`, `free`, `split`, or `split:<n>`):
/// anything else is [`Mode::Fast`].
fn parse_mode(value: Option<&std::ffi::OsStr>) -> Mode {
    let Some(raw) = value else {
        return Mode::Fast;
    };
    let trimmed = raw.to_string_lossy();
    let lower = trimmed.trim().to_ascii_lowercase();
    if lower == "split" {
        return Mode::Split(None);
    }
    if let Some(rest) = lower.strip_prefix("split:") {
        if let Ok(n) = rest.trim().parse::<usize>() {
            return Mode::Split(Some(n));
        }
        tracing::warn!("thread placement: VICTORYX_CORES={} is invalid; fast is used", trimmed.trim());
        return Mode::Fast;
    }
    match vx_core::switch::word_in("VICTORYX_CORES", Some(raw), &["fast", "ccd", "title", "free"]) {
        Some("ccd") => Mode::Ccd,
        Some("title") => Mode::Title,
        Some("free") => Mode::Free,
        _ => Mode::Fast,
    }
}

/// Reads the mode and, in [`Mode::Fast`] / [`Mode::Ccd`], determines which
/// processors/CPU Sets threads are placed on, and registers callbacks for the
/// layer's frame and background worker threads. Called once, before any title
/// code runs.
pub fn start() {
    vx_gpu::on_frame_thread(frame_thread);
    if let Some(binding) = binding() {
        let (primary_threads, background_threads) = match binding {
            Binding::CpuSets(plan, _) => (plan.primary_ids.len(), plan.background_ids.len()),
            Binding::AffinityMask(mask) => (mask.count_ones() as usize, 0),
        };
        if primary_threads > 0 {
            vx_gpu::set_frame_threads(primary_threads);
            vx_gpu::set_stream_topology(primary_threads, background_threads);
        }
        vx_gpu::on_background_thread(background_thread);
        vx_gpu::on_clear_background_thread(clear_background_thread);
        vx_gpu::on_clear_background_thread_handle(clear_background_thread_handle);
        #[cfg(feature = "diagnostics")]
        vx_gpu::on_report(report);
    }
}

/// Runtime-resolved Win32 procedure lookup that returns `None` if absent.
fn try_host_proc(dll: &[u8], name: &[u8]) -> Option<*const c_void> {
    let get_mod = host!("kernel32.dll", "GetModuleHandleA": extern "system" fn(*const u8) -> *mut c_void);
    let get_proc = host!("kernel32.dll", "GetProcAddress": extern "system" fn(*mut c_void, *const u8) -> *const c_void);
    let module = get_mod(dll.as_ptr());
    if module.is_null() {
        return None;
    }
    let proc = get_proc(module, name.as_ptr());
    (!proc.is_null()).then_some(proc)
}

pub(super) fn on_wine() -> bool {
    static WINE: OnceLock<bool> = OnceLock::new();
    *WINE.get_or_init(|| try_host_proc(b"ntdll.dll\0", b"wine_get_version\0").is_some())
}

type GetSystemCpuSetInfoFn = extern "system" fn(*mut u8, u32, *mut u32, *mut c_void, u32) -> i32;
type SetThreadSelectedCpuSetsFn = extern "system" fn(*mut c_void, *const u32, u32) -> i32;

fn cpu_set_apis() -> Option<(GetSystemCpuSetInfoFn, SetThreadSelectedCpuSetsFn)> {
    if on_wine() {
        return None;
    }
    let get = try_host_proc(b"kernel32.dll\0", b"GetSystemCpuSetInformation\0")?;
    let set = try_host_proc(b"kernel32.dll\0", b"SetThreadSelectedCpuSets\0")?;
    // SAFETY: exact Win32 ABI signatures from kernel32.dll (Win10 1909+).
    unsafe {
        Some((
            std::mem::transmute::<*const c_void, GetSystemCpuSetInfoFn>(get),
            std::mem::transmute::<*const c_void, SetThreadSelectedCpuSetsFn>(set),
        ))
    }
}

/// Parsed fields from one `SYSTEM_CPU_SET_INFORMATION` (`CpuSetInformation`) record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CpuSetEntry {
    id: u32,
    group: u16,
    logical_processor: u8,
    core_index: u8,
    last_level_cache: u8,
    efficiency_class: u8,
}

/// Parses a raw buffer filled by `GetSystemCpuSetInformation`.
fn parse_cpu_set_buffer(bytes: &[u8]) -> Vec<CpuSetEntry> {
    // SYSTEM_CPU_SET_INFORMATION layout (winnt.h):
    //   0..4  Size (u32), >= 32
    //   4..8  Type (u32), 0 = CpuSetInformation
    //   8..12 Id (u32)
    //  12..14 Group (u16)
    //  14     LogicalProcessorIndex (u8)
    //  15     CoreIndex (u8)
    //  16     LastLevelCacheIndex (u8)
    //  18     EfficiencyClass (u8)
    const MIN_ENTRY: usize = 32;
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 8 <= bytes.len() {
        let size = word(bytes, at, 4) as usize;
        if size < MIN_ENTRY || at + size > bytes.len() {
            break;
        }
        let kind = word(bytes, at + 4, 4);
        if kind == 0 {
            out.push(CpuSetEntry {
                id: word(bytes, at + 8, 4) as u32,
                group: word(bytes, at + 12, 2) as u16,
                logical_processor: bytes[at + 14],
                core_index: bytes[at + 15],
                last_level_cache: bytes[at + 16],
                efficiency_class: bytes[at + 18],
            });
        }
        at += size;
    }
    out
}

/// Queries `GetSystemCpuSetInformation` for the current process.
fn query_cpu_sets(get_info: GetSystemCpuSetInfoFn) -> Option<Vec<CpuSetEntry>> {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let mut len = 0u32;
    get_info(std::ptr::null_mut(), 0, &mut len, process, 0);
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    if get_info(buf.as_mut_ptr(), len, &mut len, process, 0) == 0 {
        return None;
    }
    buf.truncate(len as usize);
    let entries = parse_cpu_set_buffer(&buf);
    (!entries.is_empty()).then_some(entries)
}

/// L3 cache domains across all processor groups: `(group, processor_mask, size_bytes)`.
fn l3_cache_domains() -> Vec<(u16, u64, u64)> {
    const ENTRY: usize = 56;
    described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= ENTRY && entry[8] == 3)
        .map(|entry| (word(entry, 48, 2) as u16, word(entry, 40, 8), word(entry, 12, 4)))
        .collect()
}

/// Soft CPU Set selection for native Windows (supports multi-group CPUs and
/// complementary background-worker scheduling).
#[derive(Clone, Debug, PartialEq, Eq)]
struct CpuSetPlan {
    /// Preferred CPU Set IDs for title and frame threads (V-Cache CCD / P-cores / CCD0).
    /// Empty on 6-9 core homogeneous CPUs so title/recording threads keep all cores
    /// while background workers are still steered onto [`Self::background_ids`].
    primary_ids: Vec<u32>,
    /// Complementary CPU Set IDs for background workers (`dstorage`, `pipeline`),
    /// keeping background L3 churn off the title's primary cores while still
    /// allowing OS spillover when idle.
    background_ids: Vec<u32>,
    /// Compatibility mask returned by intercepted `SetThreadAffinityMask`
    /// (`None` when title threads are unbound).
    compat_mask: Option<usize>,
}

/// `VICTORYX_BG_TAIL_CORES`: `1` (or `on`/`true`/`yes`) steers the background
/// workers of a CPU whose 6 to 9 cores are all alike under one L3 onto its
/// last one or two cores ([`select_cpu_sets`]), as before. Unset or anything
/// else (the default): such a CPU binds nothing and the workers run on every
/// core, as on VODKA, which confines them on hybrid CPUs only. Read once.
fn background_tail_cores() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_background_tail_cores(std::env::var("VICTORYX_BG_TAIL_CORES").ok().as_deref()))
}

fn parse_background_tail_cores(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// Computes a [`CpuSetPlan`] from CPU Set entries and L3 cache domains.
/// Returns `None` if all allowed processors are homogeneous / symmetric under
/// `Mode::Fast` (matching `#1802`). `tail_cores` ([`background_tail_cores`]):
/// whether a uniform 6-9 core CPU still steers its background workers onto its
/// last cores; without it that CPU binds nothing.
fn select_cpu_sets(
    entries: &[CpuSetEntry],
    l3_domains: &[(u16, u64, u64)],
    allowed_group0: Option<u64>,
    mode: Mode,
    tail_cores: bool,
) -> Option<CpuSetPlan> {
    if !matches!(mode, Mode::Fast | Mode::Ccd) || entries.is_empty() {
        return None;
    }
    let multi_group = entries.iter().any(|e| e.group != 0);
    let allowed: Vec<CpuSetEntry> = entries
        .iter()
        .copied()
        .filter(|e| match (multi_group, allowed_group0) {
            (false, Some(mask)) if e.group == 0 && e.logical_processor < 64 => (mask >> e.logical_processor) & 1 != 0,
            _ => true,
        })
        .collect();
    if allowed.is_empty() {
        return None;
    }

    let min_eff = allowed.iter().map(|e| e.efficiency_class).min()?;
    let max_eff = allowed.iter().map(|e| e.efficiency_class).max()?;
    let has_efficiency_classes = min_eff < max_eff;
    let fast: Vec<CpuSetEntry> = allowed.iter().copied().filter(|e| e.efficiency_class == max_eff).collect();
    if fast.is_empty() {
        return None;
    }

    let l3_size_of = |e: &CpuSetEntry| -> u64 {
        if e.logical_processor < 64 {
            let bit = 1u64 << e.logical_processor;
            if let Some(&(_, _, sz)) = l3_domains.iter().find(|&&(g, m, _)| g == e.group && (m & bit) != 0) {
                return sz;
            }
        }
        0
    };

    // Group fastest-class entries by L3 cache domain `(group, last_level_cache)`.
    let mut domains: Vec<((u16, u8), u64, Vec<CpuSetEntry>)> = Vec::new();
    for e in &fast {
        let key = (e.group, e.last_level_cache);
        let sz = l3_size_of(e);
        if let Some(d) = domains.iter_mut().find(|d| d.0 == key) {
            d.1 = d.1.max(sz);
            d.2.push(*e);
        } else {
            domains.push((key, sz, vec![*e]));
        }
    }
    domains.sort_by_key(|d| (d.0.0, d.2.iter().map(|e| e.logical_processor).min().unwrap_or(u8::MAX)));

    let max_l3 = domains.iter().map(|d| d.1).max().unwrap_or(0);
    let mut best_domains: Vec<&((u16, u8), u64, Vec<CpuSetEntry>)> =
        domains.iter().filter(|d| d.1 == max_l3).collect();

    if matches!(mode, Mode::Ccd | Mode::Fast)
        && best_domains.len() > 1
        && let Some(&one) = best_domains.iter().find(|d| d.2.len() >= CONSOLE_PROCESSORS)
    {
        // Soft CPU Sets never hard-starve spillover, so preferring one console-sized
        // CCD keeps title L3 locality while steering background workers to the other CCD.
        best_domains = vec![one];
    }

    let mut primary_ids: Vec<u32> = best_domains.iter().flat_map(|d| d.2.iter().map(|e| e.id)).collect();
    if primary_ids.is_empty() {
        return None;
    }
    let background_ids: Vec<u32> = if primary_ids.len() == allowed.len() {
        // Homogeneous single-CCD (or symmetric <14-thread CCD) CPU:
        // - < 6 physical cores: stay unbound.
        // - 6..=9 physical cores (e.g. 6c 9600X, 8c 7800X3D): stay unbound by default;
        //   with `VICTORYX_BG_TAIL_CORES=1` leave title & recording threads unbound
        //   across all cores (avoid starving 8 recording threads), and only steer
        //   background workers onto the last 1-2 cores.
        // - >= 10 physical cores (e.g. 12c 5900X): split primary (first N - N/3 cores)
        //   and background (last N/3 cores) since the title still gets >= 8 cores.
        let mut phys_cores: Vec<((u16, u8), u8)> = Vec::new();
        for e in &allowed {
            let key = (e.group, e.core_index);
            if let Some(c) = phys_cores.iter_mut().find(|c| c.0 == key) {
                c.1 = c.1.min(e.logical_processor);
            } else {
                phys_cores.push((key, e.logical_processor));
            }
        }
        phys_cores.sort_by_key(|c| (c.0.0, c.1));
        let n_cores = phys_cores.len();
        // (6-9 cores without `tail_cores`: the background workers are not confined
        // to one or two cores; the title's threads are unbound there in either case.)
        if n_cores < 6 || (n_cores < 10 && !tail_cores) {
            return None;
        }
        let bg_cores = if n_cores <= 6 {
            1
        } else if n_cores <= 9 {
            2
        } else {
            n_cores / 3
        };
        let bg_keys: Vec<(u16, u8)> = phys_cores[n_cores - bg_cores..].iter().map(|c| c.0).collect();
        let bg: Vec<u32> = allowed
            .iter()
            .filter(|e| bg_keys.contains(&(e.group, e.core_index)))
            .map(|e| e.id)
            .collect();
        if bg.is_empty() || bg.len() == allowed.len() {
            return None;
        }
        if n_cores < 10 {
            primary_ids.clear();
        } else {
            primary_ids = allowed
                .iter()
                .filter(|e| !bg_keys.contains(&(e.group, e.core_index)))
                .map(|e| e.id)
                .collect();
        }
        bg
    } else if has_efficiency_classes && fast.len() < CONSOLE_PROCESSORS && allowed.len() > fast.len() {
        // Non-SMT or <14-P-thread hybrid CPUs (e.g. Core Ultra 9 285K 8P+16E,
        // 265K 8P+12E, 245K 6P+8E): selecting only 6-8 P-cores in `primary_ids`
        // confines all 14+ title and frame threads onto too few logical CPUs
        // (`SetThreadSelectedCpuSets` does not spill onto unselected non-parked
        // E-cores). Leave `primary_ids` empty so Windows Thread Director runs
        // active title/frame threads on P-cores first and spills excess runnable
        // threads onto E-cores, while keeping background workers on E-cores.
        let slow: Vec<u32> = allowed
            .iter()
            .filter(|e| e.efficiency_class < max_eff)
            .map(|e| e.id)
            .collect();
        if slow.is_empty() {
            return None;
        }
        primary_ids.clear();
        slow
    } else {
        allowed
            .iter()
            .filter(|e| !primary_ids.contains(&e.id))
            .map(|e| e.id)
            .collect()
    };

    let compat_mask = if primary_ids.is_empty() {
        None
    } else {
        let group0_mask = allowed
            .iter()
            .filter(|e| primary_ids.contains(&e.id) && e.group == 0 && e.logical_processor < 64)
            .fold(0u64, |m, e| m | (1u64 << e.logical_processor));
        Some(if group0_mask != 0 { group0_mask as usize } else { 1 })
    };

    Some(CpuSetPlan { primary_ids, background_ids, compat_mask })
}

enum Binding {
    /// Native Windows soft CPU Sets (`SetThreadSelectedCpuSets`).
    CpuSets(CpuSetPlan, SetThreadSelectedCpuSetsFn),
    /// Fallback hard affinity mask (`SetThreadAffinityMask`, e.g. Wine/Proton).
    AffinityMask(usize),
}

impl Binding {
    fn compat_mask(&self) -> Option<usize> {
        match self {
            Binding::CpuSets(plan, _) => plan.compat_mask,
            Binding::AffinityMask(mask) => Some(*mask),
        }
    }
}

/// Processors for non-title threads in [`Mode::Split`] (`0` when inactive),
/// and the process mask they inherit before binding.
static SPLIT_OTHERS: AtomicUsize = AtomicUsize::new(0);
static SPLIT_PROCESS: AtomicUsize = AtomicUsize::new(0);
/// Threads bound to [`SPLIT_OTHERS`] as they started, and ones that kept an earlier mask.
static SPLIT_STARTED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `DLL_THREAD_ATTACH`.
const THREAD_ATTACH: u32 = 2;

/// Windows invokes TLS callbacks in `.CRT$XL*` for every thread as it starts.
/// Zero overhead outside [`Mode::Split`] (`SPLIT_OTHERS == 0`).
#[used]
#[unsafe(link_section = ".CRT$XLAW")]
static ON_THREAD_START: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) = on_thread_start;

unsafe extern "system" fn on_thread_start(_: *mut c_void, reason: u32, _: *mut c_void) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};
    if reason != THREAD_ATTACH {
        return;
    }
    let others = SPLIT_OTHERS.load(Relaxed);
    if others == 0 {
        return;
    }
    // SAFETY: pseudo-handle names the calling thread; masks lie within the process mask.
    let before = unsafe { SetThreadAffinityMask(GetCurrentThread(), others) };
    if before != 0 && before != SPLIT_PROCESS.load(Relaxed) {
        // Thread was already bound before start (e.g. title thread created suspended): restore it.
        // SAFETY: as above.
        unsafe { SetThreadAffinityMask(GetCurrentThread(), before) };
        SPLIT_STARTED[1].fetch_add(1, Relaxed);
    } else if before != 0 {
        SPLIT_STARTED[0].fetch_add(1, Relaxed);
    }
}

/// Computes `(title_mask, others_mask, title_cores, other_cores)` from per-core
/// processor masks.
///
/// - With `rest = Some(n)`: reserves the last `n` cores (clamped to `1..cores-1`)
///   for background/driver threads.
/// - With `rest = None`: when `preferred` (e.g. V-Cache CCD, P-cores, or one
///   console-sized CCD on a 16-core dual-CCD CPU) cleanly splits the host's
///   cores into non-empty title and background groups, splits on that hardware
///   boundary; otherwise reserves `(cores / 3).clamp(1, cores - 1)` tail cores.
/// - Returns `None` under four physical cores.
fn split_masks(mut masks: Vec<u64>, rest: Option<usize>, preferred: Option<u64>) -> Option<(u64, u64, usize, usize)> {
    masks.retain(|&mask| mask != 0);
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    let n = masks.len();
    if n < 4 {
        return None;
    }
    if rest.is_none()
        && let Some(pref) = preferred
    {
        let mut title = 0u64;
        let mut others = 0u64;
        let mut title_cores = 0usize;
        let mut other_cores = 0usize;
        for &m in &masks {
            if m & pref != 0 {
                title |= m;
                title_cores += 1;
            } else {
                others |= m;
                other_cores += 1;
            }
        }
        if title_cores > 0 && other_cores > 0 {
            return Some((title, others, title_cores, other_cores));
        }
    }
    let rest = rest.unwrap_or(n / 3).clamp(1, n - 1);
    let title = masks[..n - rest].iter().fold(0, |all, mask| all | mask);
    let others = masks[n - rest..].iter().fold(0, |all, mask| all | mask);
    Some((title, others, n - rest, rest))
}

fn split(rest: Option<usize>, allowed: u64) -> Option<usize> {
    let Ok(cores) = classed_cores() else {
        tracing::info!(
            "thread placement: VICTORYX_CORES=split, but the host does not describe its cores in one group; nothing is bound"
        );
        return None;
    };
    let masks: Vec<u64> = cores.iter().map(|core| core.1 & allowed).collect();
    let preferred = if rest.is_none() {
        better_with_one_domain(true).map(|m| m & allowed)
    } else {
        None
    };
    let Some((title, others, title_cores, other_cores)) = split_masks(masks, rest, preferred) else {
        tracing::info!("thread placement: VICTORYX_CORES=split needs four cores or more; nothing is bound");
        return None;
    };
    SPLIT_PROCESS.store(allowed as usize, Relaxed);
    SPLIT_OTHERS.store(others as usize, Relaxed);
    tracing::info!(
        title = listed(title),
        others = listed(others),
        title_cores,
        other_cores,
        "thread placement: VICTORYX_CORES=split: title and frame threads on {title_cores} cores, \
         background/driver threads on {other_cores} cores"
    );
    Some(title as usize)
}

fn binding() -> Option<&'static Binding> {
    static BINDING: OnceLock<Option<Binding>> = OnceLock::new();
    BINDING
        .get_or_init(|| {
            let m = mode();
            if !matches!(m, Mode::Fast | Mode::Ccd | Mode::Split(_)) {
                return None;
            }
            let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
            let get_aff = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
            let (mut allowed, mut system) = (0usize, 0usize);
            let allowed_g0 = (get_aff(process, &mut allowed, &mut system) != 0 && allowed != 0).then_some(allowed as u64);

            if let Mode::Split(rest) = m {
                return allowed_g0.and_then(|a| split(rest, a)).map(Binding::AffinityMask);
            }

            // Register asymmetric two-domain L3 physical cores for native NVIDIA
            // startup warmup preload (`larpcity/larp#6307`); AMD/Intel/Wine ignore it.
            #[cfg(all(windows, target_arch = "x86_64"))]
            if allowed != 0
                && allowed == system
                && let Some((preload_large, preload_small)) = preload_domains(system as u64)
            {
                vx_gpu::set_preload_cores(system, preload_large as usize, preload_small as usize);
            }

            if let Some((get_sets, set_sets)) = cpu_set_apis()
                && let Some(entries) = query_cpu_sets(get_sets)
            {
                let l3 = l3_cache_domains();
                if let Some(plan) = select_cpu_sets(&entries, &l3, allowed_g0, m, background_tail_cores()) {
                    if plan.primary_ids.is_empty() {
                        tracing::info!(
                            background_cpus = plan.background_ids.len(),
                            "thread placement: using Windows CPU Sets (background-only): title and frame threads \
                             use all cores; background workers prefer the tail CPU set"
                        );
                    } else {
                        tracing::info!(
                            primary_cpus = plan.primary_ids.len(),
                            background_cpus = plan.background_ids.len(),
                            "thread placement: using Windows CPU Sets (soft CCD/class affinity): title and frame threads \
                             prefer the primary CPU set; background workers prefer the complementary set"
                        );
                    }
                    return Some(Binding::CpuSets(plan, set_sets));
                }
                tracing::info!(
                    "thread placement: all allowed processors are alike under the current mode; nothing is bound"
                );
                return None;
            }
            chosen().map(Binding::AffinityMask)
        })
        .as_ref()
}

fn bound_to() -> Option<usize> {
    binding().and_then(Binding::compat_mask)
}

fn chosen() -> Option<usize> {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 {
        tracing::warn!("thread placement: the host would not say the process's processors; nothing is bound");
        return None;
    }
    let Some(better) = better() else {
        tracing::info!("thread placement: the host does not describe its cores in one group; nothing is bound");
        return None;
    };
    // (Inside what the process was started with.)
    let wanted = better & allowed as u64;
    if wanted == 0 || wanted == allowed as u64 {
        tracing::info!(
            processors = listed(allowed as u64),
            "thread placement: the host's cores are all alike to the process; nothing is bound"
        );
        return None;
    }
    if (wanted.count_ones() as usize) < CONSOLE_PROCESSORS
        && (allowed.count_ones() as usize) > (wanted.count_ones() as usize)
    {
        tracing::info!(
            fast_processors = wanted.count_ones(),
            processors = listed(allowed as u64),
            "thread placement: fast cores alone have fewer than {CONSOLE_PROCESSORS} logical processors; \
             title threads stay unrestricted across all process processors"
        );
        return None;
    }
    tracing::info!(
        bound = listed(wanted),
        free = listed(allowed as u64),
        "thread placement: the title's threads and the layer's frame threads are bound to the host's better cores \
         as each starts; every other thread (pipeline compiles, the layer's writers, storage and XMA, the host \
         libraries' threads) runs on all of the process's processors"
    );
    Some(wanted as usize)
}

/// Whose a bound thread is.
#[derive(Clone, Copy)]
enum Side {
    Title,
    Layer,
    Background,
}

/// Threads bound so far: title, frame, background; and binds the host refused.
static BOUND_THREADS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Places `thread` according to [`binding`], if any.
fn bind(thread: *mut c_void, side: Side) {
    if matches!(side, Side::Title | Side::Layer) {
        opt_out_thread_ecoqos(thread);
    }
    let Some(binding) = binding() else { return };
    let ok = match (binding, side) {
        (Binding::CpuSets(plan, set_sets), Side::Title | Side::Layer) => {
            if plan.primary_ids.is_empty() {
                return;
            }
            set_sets(thread, plan.primary_ids.as_ptr(), plan.primary_ids.len() as u32) != 0
        }
        (Binding::CpuSets(plan, set_sets), Side::Background) => {
            if plan.background_ids.is_empty() {
                return;
            }
            set_sets(thread, plan.background_ids.as_ptr(), plan.background_ids.len() as u32) != 0
        }
        (Binding::AffinityMask(mask), Side::Title | Side::Layer) => {
            let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
            set(thread, *mask) != 0
        }
        // Under hard affinity fallback, pin background workers to SPLIT_OTHERS when split mode is active.
        (Binding::AffinityMask(_), Side::Background) => {
            let others = SPLIT_OTHERS.load(Relaxed);
            if others == 0 {
                return;
            }
            let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
            set(thread, others) != 0
        }
    };
    if !ok {
        if BOUND_THREADS[3].fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "thread placement: the host refused to place a thread; it runs on all of the process's processors"
            );
        }
        return;
    }
    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
}

fn current_thread() -> *mut c_void {
    host!("kernel32.dll", "GetCurrentThread": extern "system" fn() -> *mut c_void)()
}

/// Effective logical processor count available to title and frame threads
/// (the bound P-core / L3-domain pool when `VICTORYX_CORES` binds, else total
/// logical processors).
pub fn effective_frame_threads() -> usize {
    match binding() {
        Some(Binding::CpuSets(plan, _)) if !plan.primary_ids.is_empty() => plan.primary_ids.len(),
        Some(Binding::AffinityMask(mask)) => mask.count_ones() as usize,
        _ => std::thread::available_parallelism().map_or(8, |n| n.get()),
    }
}

/// MXCSR's flush-to-zero (results) and denormals-are-zero (inputs) bits.
#[cfg(target_arch = "x86_64")]
const FTZ_DAZ: u32 = 0x8000 | 0x0040;

/// Whether audio worker threads get [`FTZ_DAZ`]: on unless `VICTORYX_DENORMALS=keep`
/// (adapted from `skuza-oss/vodka`, GPL-3.0-or-later).
fn flush_denormals() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let keep = std::env::var("VICTORYX_DENORMALS")
            .is_ok_and(|v| v.trim().eq_ignore_ascii_case("keep"));
        tracing::info!(
            flush = !keep,
            "audio worker thread: denormal floats flushed to zero as on the console (VICTORYX_DENORMALS=keep turns it off)"
        );
        !keep
    })
}

/// Enables the console's denormal handling (MXCSR FTZ+DAZ) on audio worker
/// threads to avoid microcode subnormal float stalls in XMA/DSP filters.
pub(crate) fn console_float_mode() {
    if !flush_denormals() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let mut csr = 0u32;
        // SAFETY: reads and writes this thread's SSE control word; only the
        // two denormal bits change.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack));
            csr |= FTZ_DAZ;
            std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const csr, options(nostack));
        }
    }
}

/// Binds the calling thread, one that runs title code, where the title's
/// threads run (the module's text). Called first by such a thread.
pub fn title_thread() {
    bind(current_thread(), Side::Title);
}

/// [`title_thread`] for a thread of the layer's that does a frame's work
/// (`vx_gpu::on_frame_thread`).
fn frame_thread() {
    bind(current_thread(), Side::Layer);
}

/// Sets soft CPU Set preference for a background worker thread (`dstorage`,
/// `pipeline::make`, `pipeline::blobs`) onto complementary cores so it avoids
/// evicting the title's hot L3 cache while still spilling over when idle.
pub fn background_thread() {
    bind(current_thread(), Side::Background);
}

/// Clears any thread-level CPU Set preference on `thread` so Windows schedules
/// it across all process processors (used during menu pipeline hold and when a
/// worker is boosted for a waiting draw thread).
fn clear_cpu_sets(thread: *mut c_void) {
    if let Some(Binding::CpuSets(_, set_sets)) = binding() {
        set_sets(thread, std::ptr::null(), 0);
    }
}

/// Clears soft CPU Set preference on the calling thread.
pub fn clear_background_thread() {
    clear_cpu_sets(current_thread());
}

const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;
const PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION: u32 = 0x4;
const THREAD_POWER_THROTTLING: i32 = 3;
const THREAD_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
const THREAD_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;

#[repr(C)]
struct PowerThrottlingState {
    version: u32,
    control_mask: u32,
    state_mask: u32,
}

fn parse_keep_ecoqos(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn keep_ecoqos() -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    *KEEP.get_or_init(|| parse_keep_ecoqos(std::env::var("VICTORYX_ECOQOS").ok().as_deref()))
}

/// Applies `ThreadPowerThrottling` (`EXECUTION_SPEED` controlled, `state_mask = 0`
/// HighQoS) to `thread` so Windows 11 22H2+/24H2 never applies EcoQoS clock or
/// E-core throttling to title and frame worker threads.
fn apply_thread_ecoqos_opt_out(thread: *mut c_void) -> bool {
    if thread.is_null() {
        return false;
    }
    type SetThreadInformationFn = extern "system" fn(*mut c_void, i32, *const c_void, u32) -> i32;
    static SET_INFO: OnceLock<Option<SetThreadInformationFn>> = OnceLock::new();
    let Some(set_info) = *SET_INFO.get_or_init(|| {
        let proc_fn = try_host_proc(b"kernel32.dll\0", b"SetThreadInformation\0")?;
        // SAFETY: `SetThreadInformation` exported by `kernel32.dll` matches this ABI.
        Some(unsafe { std::mem::transmute::<*const c_void, SetThreadInformationFn>(proc_fn) })
    }) else {
        return false;
    };
    let state = PowerThrottlingState {
        version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        control_mask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        state_mask: 0,
    };
    set_info(
        thread,
        THREAD_POWER_THROTTLING,
        (&raw const state).cast(),
        size_of::<PowerThrottlingState>() as u32,
    ) != 0
}

/// Opts `thread` out of Windows 11 EcoQoS throttling unless `VICTORYX_ECOQOS=1`.
fn opt_out_thread_ecoqos(thread: *mut c_void) {
    if !keep_ecoqos() {
        let _ = apply_thread_ecoqos_opt_out(thread);
    }
}

/// Applies process power-throttling opt-outs: when `keep_ecoqos` is set
/// (`VICTORYX_ECOQOS=1`), leaves execution speed to Windows while still
/// requesting `IGNORE_TIMER_RESOLUTION` so the 5.3 ms audio mixer's 1 ms
/// timers are never throttled; otherwise requests both in one call and falls
/// back to applying each flag independently if older Windows rejects the
/// combined mask (adapted from `skuza-oss/vodka` `4d323f0`, GPL-3.0-or-later).
fn configure_throttling(keep_ecoqos: bool, mut apply: impl FnMut(u32) -> bool) {
    let speed = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    let timer = PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
    if keep_ecoqos {
        apply(timer);
    } else if !apply(speed | timer) {
        // If the combined update is rejected, apply each opt-out independently
        // so the 1 ms mixer timer opt-out is never dropped silently.
        apply(speed);
        apply(timer);
    }
}

/// Opts the process out of Windows 11 EcoQoS / Efficiency Mode power
/// throttling and timer-resolution throttling (`ProcessPowerThrottling`) so
/// background scheduling heuristics do not park title/streaming threads or
/// throttle the audio mixer's 1 ms timers.
/// Set `VICTORYX_ECOQOS=1` to keep Windows EcoQoS while retaining timer opt-out.
pub fn opt_out_ecoqos() {
    let keep_ecoqos = keep_ecoqos();
    if keep_ecoqos {
        tracing::info!(
            "power throttling: EcoQoS opt-out disabled (VICTORYX_ECOQOS=1); keeping mixer timer resolution opt-out"
        );
    }
    const PROCESS_POWER_THROTTLING: i32 = 4;
    const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
    type SetProcessInformationFn = extern "system" fn(*mut c_void, i32, *const c_void, u32) -> i32;
    let Some(proc_fn) = try_host_proc(b"kernel32.dll\0", b"SetProcessInformation\0") else {
        return;
    };
    // SAFETY: `SetProcessInformation` exported by `kernel32.dll` matches this ABI.
    let set_info = unsafe { std::mem::transmute::<*const c_void, SetProcessInformationFn>(proc_fn) };
    let mut applied = 0u32;
    configure_throttling(keep_ecoqos, |mask| {
        let state = PowerThrottlingState {
            version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            control_mask: mask,
            state_mask: 0,
        };
        // SAFETY: standard Win32 `SetProcessInformation(ProcessPowerThrottling)`
        // call with the pseudo-handle for the current process (-1).
        let ok = set_info(
            (-1isize) as *mut c_void,
            PROCESS_POWER_THROTTLING,
            (&raw const state).cast(),
            size_of::<PowerThrottlingState>() as u32,
        ) != 0;
        if ok {
            applied |= mask;
        } else {
            let error = std::io::Error::last_os_error();
            tracing::debug!(mask, %error, "power throttling: could not apply opt-out mask");
        }
        ok
    });
    if applied != 0 && !keep_ecoqos {
        tracing::info!(
            mask = applied,
            "power throttling: EcoQoS and timer-throttling disabled for process (VICTORYX_ECOQOS=1 keeps Windows EcoQoS)"
        );
    }
}

/// Clears soft CPU Set preference on `handle` (a thread handle with
/// `THREAD_SET_LIMITED_INFORMATION`).
pub fn clear_background_thread_handle(handle: *mut c_void) {
    if !handle.is_null() {
        clear_cpu_sets(handle);
    }
}

/// The report's line, when threads were bound since the last one.
#[cfg(feature = "diagnostics")]
fn report() {
    static SAID: Mutex<[u64; 6]> = Mutex::new([0; 6]);
    let now = [
        BOUND_THREADS[0].load(Relaxed),
        BOUND_THREADS[1].load(Relaxed),
        BOUND_THREADS[2].load(Relaxed),
        BOUND_THREADS[3].load(Relaxed),
        SPLIT_STARTED[0].load(Relaxed),
        SPLIT_STARTED[1].load(Relaxed),
    ];
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said == now {
        return;
    }
    *said = now;
    tracing::debug!(
        "thread placement: placed so far: {} title threads, {} frame threads, {} background workers; \
         {} placements refused; split started: {} others ({} kept title mask)",
        now[0],
        now[1],
        now[2],
        now[3],
        now[4],
        now[5]
    );
}

/// `CREATE_SUSPENDED`.
const CREATE_SUSPENDED: u32 = 4;

/// A title image's new thread, bound where the title's threads run (the
/// module's text) before it runs: created suspended, bound, then let go
/// unless the title asked for it suspended.
pub extern "system" fn CreateThread(
    attributes: *const c_void,
    stack: usize,
    start: *const c_void,
    parameter: *mut c_void,
    flags: u32,
    id: *mut u32,
) -> *mut c_void {
    let create = host!("kernel32.dll", "CreateThread": extern "system" fn(*const c_void, usize, *const c_void, *mut c_void, u32, *mut u32) -> *mut c_void);
    if bound_to().is_none() {
        let thread = create(attributes, stack, start, parameter, flags, id);
        title_prio::created(thread, start, parameter);
        opt_out_thread_ecoqos(thread);
        return thread;
    }
    let thread = create(attributes, stack, start, parameter, flags | CREATE_SUSPENDED, id);
    if thread.is_null() {
        return thread;
    }
    title_prio::created(thread, start, parameter);
    bind(thread, Side::Title);
    if flags & CREATE_SUSPENDED == 0 {
        host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
    }
    thread
}

/// A title image's mask for a thread: in [`Mode::Fast`] not passed on (the
/// module's text; the answer is the mask the thread is taken to have, the
/// better cores); in the other modes the host's call as it is.
pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    static SAID: std::sync::Once = std::sync::Once::new();
    match bound_to() {
        Some(bound) => {
            SAID.call_once(|| {
                tracing::debug!(
                    asked = listed(mask as u64),
                    "thread placement: a title image places a thread with SetThreadAffinityMask; not passed on"
                )
            });
            bound
        }
        None => host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize)(thread, mask),
    }
}

fn host_cores() -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    // (efficiency class, the core's processors)
    let found = classed_cores()?;
    // On a host with two kinds of core, the faster kind (the higher class).
    let fastest = found.iter().map(|core| core.0).max().ok_or(NoCores::NotTold)?;
    let mut masks: Vec<u64> = found.iter().filter(|core| core.0 == fastest && core.1 != 0).map(|core| core.1).collect();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() < CONSOLE_PROCESSORS {
        return Err(NoCores::Few(masks.len()));
    }
    Ok(std::array::from_fn(|k| masks[k]))
}

/// The processors of `mask` as text: "8-12", "0-7, 13".
fn listed(mask: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut n = 0;
    while n < 64 {
        if mask >> n & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && mask >> n & 1 == 1 {
            n += 1;
        }
        out.push(if n - 1 == first { format!("{first}") } else { format!("{first}-{}", n - 1) });
    }
    out.join(", ")
}

/// What the layer does with a mask the title places a thread with, in
/// [`Mode::Title`].
enum Placed {
    /// A mask of console processors: these host processors.
    Host(u64),
    /// A mask of console processors on a host with no core for each: the
    /// thread is not placed.
    Dropped,
    /// Not console processors (no processor, or one past the console's:
    /// the title's mask of "all", which it makes from the host's own
    /// count): to the host as it is.
    AsItIs,
}

fn placed(mask: u64) -> Placed {
    if mask == 0 || mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match cores() {
        Ok(cores) => Placed::Host(
            (0..CONSOLE_PROCESSORS).filter(|k| mask >> k & 1 == 1).fold(0, |host, k| host | cores[k]),
        ),
        Err(_) => Placed::Dropped,
    }
}

/// Says each mask of console processors the title places threads with once,
/// with what became of it.
fn said(mask: u64, host: Option<u64>, done: bool) {
    static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(&mask) {
        return;
    }
    said.push(mask);
    match host {
        Some(host) => tracing::debug!(
            console = listed(mask),
            host = listed(host),
            accepted = done,
            "thread placement: the title places a thread on console processors; it runs on the host's"
        ),
        None => tracing::debug!(console = listed(mask), "thread placement: the title places a thread on console processors; not passed on"),
    }
}

/// The title's placement of a thread: not passed on, or translated from the
/// console's processors to the host's, by the mode (the module's text).
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    let set = host!("kernel32.dll", "SetThreadGroupAffinity": extern "system" fn(*mut c_void, *const GroupAffinity, *mut GroupAffinity) -> i32);
    if affinity.is_null() {
        return set(thread, affinity, previous);
    }
    // SAFETY: the title passes a `GROUP_AFFINITY`.
    let asked = unsafe { affinity.read_unaligned() };
    let placed = if mode() == Mode::Title { placed(asked.mask as u64) } else { Placed::Dropped };
    match placed {
        Placed::AsItIs => set(thread, affinity, previous),
        Placed::Host(mask) => {
            // (The group as the title has it: it reads the thread's own
            // first, and the cores are all of group 0.)
            let host = GroupAffinity { mask: mask as usize, ..asked };
            let done = set(thread, &host, previous);
            said(asked.mask as u64, Some(mask), done != 0);
            done
        }
        Placed::Dropped => {
            said(asked.mask as u64, None, true);
            if previous.is_null() {
                return 1;
            }
            // What the thread has, as the call would have told it.
            let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
            get(thread, previous)
        }
    }
}

/// `VICTORYX_PRIORITY_BOOST`: unset or `keep` (the default, as in VODKA),
/// the title's `SetProcessPriorityBoost` is ours
/// ([`SetProcessPriorityBoost`]) and does not pass on a disable. `0`, `off`,
/// `false`, `no`, `pass` or `title`: the call is not hooked at all and the
/// title's disable reaches Windows, as before. Read once.
fn keep_priority_boost() -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    *KEEP.get_or_init(|| parse_keep_priority_boost(std::env::var("VICTORYX_PRIORITY_BOOST").ok().as_deref()))
}

/// Whether the setting keeps the boost: anything but a pass word (any case, trimmed).
fn parse_keep_priority_boost(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no" | "pass" | "title")
    })
}

/// The title's `SetProcessPriorityBoost`, unless `VICTORYX_PRIORITY_BOOST=0`
/// ([`keep_priority_boost`]): the title turns Windows' dynamic
/// priority boost off for the whole process once at start, which takes it
/// from our host threads too (a thread woken from a wait is not lifted for
/// its next quantum). A disable is answered as done without being passed
/// on, so the boost stays as on any Windows process; an enable passes
/// through. Ported from MrEikka/jaxe 22318a8 (GPL-3.0-or-later), jaxe
/// c3a9cd2.
extern "system" fn SetProcessPriorityBoost(process: *mut c_void, disable: i32) -> i32 {
    if disable != 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                "priority boost: the title's disable is not passed on (VICTORYX_PRIORITY_BOOST=0 passes it on)"
            )
        });
        return 1;
    }
    let set = host!("kernel32.dll", "SetProcessPriorityBoost": extern "system" fn(*mut c_void, i32) -> i32);
    set(process, disable)
}

pub(crate) fn module() -> HleModule {
    let mut exports = vec![hle_export!(SetThreadGroupAffinity), hle_export!(SetThreadAffinityMask), hle_export!(CreateThread)];
    // Hooked unless `VICTORYX_PRIORITY_BOOST=0`: then the title's call reaches the host as before.
    if keep_priority_boost() {
        exports.push(hle_export!(SetProcessPriorityBoost));
    }
    // batch B9: likewise `VICTORYX_TITLE_PRIO=lmb` only.
    if title_prio::wanted() {
        exports.push(hle_export!(SetThreadPriority));
    }
    HleModule {
        name: "placement",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-processthreads-*",
        ],
        exports,
    }
}

#[cfg(test)]
mod tests {
    use super::{CONSOLE_PROCESSORS, Mode, largest_cache_mask, parse_keep_priority_boost, parse_mode};
    use std::ffi::OsStr;

    #[test]
    fn priority_boost_is_kept_unless_passed_on() {
        // Kept by default and when asked.
        assert!(parse_keep_priority_boost(None));
        assert!(parse_keep_priority_boost(Some("")));
        assert!(parse_keep_priority_boost(Some("1")));
        assert!(parse_keep_priority_boost(Some("keep")));
        assert!(parse_keep_priority_boost(Some(" Keep ")));
        // The title's disable passes on.
        for v in ["0", "off", " OFF ", "false", "no", "pass", "Title"] {
            assert!(!parse_keep_priority_boost(Some(v)), "{v:?}");
        }
    }

    #[test]
    fn cores_mode_reads_each_word_whatever_its_case() {
        let mode = |v: &str| parse_mode(Some(OsStr::new(v)));
        assert_eq!(parse_mode(None), Mode::Fast, "unset");
        assert_eq!(mode("fast"), Mode::Fast);
        assert_eq!(mode("ccd"), Mode::Ccd);
        assert_eq!(mode("title"), Mode::Title);
        assert_eq!(mode("free"), Mode::Free);
        assert_eq!(mode("FREE"), Mode::Free);
        assert_eq!(mode(" Title\r"), Mode::Title);
        assert_eq!(mode("split"), Mode::Split(None));
        assert_eq!(mode("SPLIT"), Mode::Split(None));
        assert_eq!(mode("split:4"), Mode::Split(Some(4)));
        assert_eq!(mode(" split: 1 "), Mode::Split(Some(1)));
        assert_eq!(mode("split:abc"), Mode::Fast);
    }

    #[test]
    fn split_masks_adapts_to_core_count_and_ccd_boundaries() {
        let smt_cores = |n: usize| -> Vec<u64> { (0..n).map(|i| 0b11u64 << (2 * i)).collect() };
        // < 4 cores: no split.
        assert_eq!(super::split_masks(smt_cores(3), None, None), None);
        // 6-core (9600X): 4+2 default, 5+1 with split:1.
        assert_eq!(super::split_masks(smt_cores(6), None, None), Some((0x00ff, 0x0f00, 4, 2)));
        assert_eq!(super::split_masks(smt_cores(6), Some(1), None), Some((0x03ff, 0x0c00, 5, 1)));
        // 8-core (7800X3D): 6+2 default, 7+1 with split:1.
        assert_eq!(super::split_masks(smt_cores(8), None, None), Some((0x0fff, 0xf000, 6, 2)));
        assert_eq!(super::split_masks(smt_cores(8), Some(1), None), Some((0x3fff, 0xc000, 7, 1)));
        // 12-core (5900X): 8+4 default.
        assert_eq!(super::split_masks(smt_cores(12), None, None), Some((0xffff, 0xff_0000, 8, 4)));
        // 16-core dual-CCD (9950X3D / 9950X): preferred 8-core CCD -> clean 8+8 instead of 11+5!
        assert_eq!(
            super::split_masks(smt_cores(16), None, Some(FIRST)),
            Some((FIRST, SECOND, 8, 8))
        );
        // 16-core X3D with V-Cache on CCD1 -> title gets CCD1, others get CCD0!
        assert_eq!(
            super::split_masks(smt_cores(16), None, Some(SECOND)),
            Some((SECOND, FIRST, 8, 8))
        );
        // Explicit split:4 overrides hardware boundary and takes the last 4 cores.
        assert_eq!(
            super::split_masks(smt_cores(16), Some(4), Some(FIRST)),
            Some((0x00ff_ffff, 0xff00_0000, 12, 4))
        );
    }

    #[test]
    fn cores_mode_reads_empty_and_other_values_as_fast() {
        let mode = |v: &str| parse_mode(Some(OsStr::new(v)));
        for value in ["", " ", "fre", "freely", "1"] {
            assert_eq!(mode(value), Mode::Fast, "{value:?}");
        }
    }

    /// A 5950X / 7950X / 9950X: two CCDs of 8 cores (16 processors) under
    /// two 32 MiB caches.
    const FIRST: u64 = 0xffff;
    const SECOND: u64 = 0xffff_0000;

    #[test]
    fn symmetric_l3_domains_are_all_alike_by_default() {
        // #1802: binding the title to one CCD gave more long frames.
        assert_eq!(
            largest_cache_mask(&[(32, SECOND), (32, FIRST)], FIRST | SECOND, false),
            FIRST | SECOND
        );
    }

    #[test]
    fn symmetric_l3_domains_choose_one_console_sized_domain_with_ccd() {
        assert_eq!(
            largest_cache_mask(&[(32, SECOND), (32, FIRST)], FIRST | SECOND, true),
            FIRST
        );
    }

    #[test]
    fn symmetric_l3_domains_smaller_than_console_keep_the_union() {
        let first = 0x0fff;
        let second = 0x0fff_0000;
        for one_domain in [false, true] {
            assert_eq!(
                largest_cache_mask(&[(32, first), (32, second)], first | second, one_domain),
                first | second
            );
        }
    }

    #[test]
    fn symmetric_l3_tie_uses_the_exact_console_processor_threshold() {
        let fourteen = (1u64 << CONSOLE_PROCESSORS) - 1;
        let second_fourteen = fourteen << 16;
        assert_eq!(
            largest_cache_mask(&[(32, second_fourteen), (32, fourteen)], fourteen | second_fourteen, true),
            fourteen
        );

        let thirteen = (1u64 << (CONSOLE_PROCESSORS - 1)) - 1;
        let second_thirteen = thirteen << 16;
        assert_eq!(
            largest_cache_mask(&[(32, second_thirteen), (32, thirteen)], thirteen | second_thirteen, true),
            thirteen | second_thirteen
        );
    }

    #[test]
    fn unequal_l3_sizes_keep_the_largest_domain() {
        // An X3D part: the stacked-cache CCD, in either mode.
        for one_domain in [false, true] {
            assert_eq!(
                largest_cache_mask(&[(32, FIRST), (96, SECOND)], FIRST | SECOND, one_domain),
                SECOND
            );
        }
    }

    #[test]
    fn a_single_largest_l3_domain_keeps_existing_selection() {
        let larger_cache = 0x0fff;
        let smaller_cache = 0xffff_0000;
        for one_domain in [false, true] {
            assert_eq!(
                largest_cache_mask(&[(96, larger_cache), (32, smaller_cache)], larger_cache | smaller_cache, one_domain),
                larger_cache
            );
        }
    }

    #[test]
    fn selected_l3_mask_is_limited_to_the_fastest_class() {
        let first = 0xffff;
        let fastest = 0x00ff;
        assert_eq!(largest_cache_mask(&[(96, first)], fastest, false), fastest);
    }

    #[test]
    fn no_l3_cache_data_returns_an_empty_mask() {
        assert_eq!(largest_cache_mask(&[], u64::MAX, false), 0);
    }

    fn make_entry(id: u32, group: u16, lp: u8, llc: u8, eff: u8) -> super::CpuSetEntry {
        super::CpuSetEntry {
            id,
            group,
            logical_processor: lp,
            core_index: lp / 2,
            last_level_cache: llc,
            efficiency_class: eff,
        }
    }

    #[test]
    fn cpu_sets_asymmetric_x3d_splits_vcache_ccd_and_background_ccd() {
        // 7950X3D / 9950X3D: CCD0 = 96 MiB (0..16), CCD1 = 32 MiB (16..32).
        let entries: Vec<_> = (0..32u8)
            .map(|lp| make_entry(256 + u32::from(lp), 0, lp, lp / 16, 0))
            .collect();
        let l3 = [(0, FIRST, 96 << 20), (0, SECOND, 32 << 20)];
        for m in [Mode::Fast, Mode::Ccd] {
            let plan = super::select_cpu_sets(&entries, &l3, Some(FIRST | SECOND), m, false)
                .expect("X3D must pick V-Cache CCD");
            let expected_primary: Vec<u32> = (256..272).collect();
            let expected_bg: Vec<u32> = (272..288).collect();
            assert_eq!(plan.primary_ids, expected_primary);
            assert_eq!(plan.background_ids, expected_bg);
            assert_eq!(plan.compat_mask, Some(FIRST as usize));
        }
    }

    #[test]
    fn cpu_sets_hybrid_intel_splits_p_cores_and_e_cores() {
        // 8P (16 threads, eff=1) + 8E (8 threads, eff=0) under one shared L3.
        let mut entries = Vec::new();
        for lp in 0..16u8 {
            entries.push(make_entry(256 + u32::from(lp), 0, lp, 0, 1));
        }
        for lp in 16..24u8 {
            entries.push(make_entry(256 + u32::from(lp), 0, lp, 0, 0));
        }
        let all = (1u64 << 24) - 1;
        let l3 = [(0, all, 36 << 20)];
        let plan = super::select_cpu_sets(&entries, &l3, Some(all), Mode::Fast, false)
            .expect("hybrid CPU must split P-cores and E-cores");
        assert_eq!(plan.primary_ids, (256..272).collect::<Vec<u32>>());
        assert_eq!(plan.background_ids, (272..280).collect::<Vec<u32>>());
        assert_eq!(plan.compat_mask, Some(0xffff));
    }

    #[test]
    fn cpu_sets_symmetric_dual_ccd_splits_ccd0_and_ccd1() {
        let entries: Vec<_> = (0..32u8)
            .map(|lp| make_entry(256 + u32::from(lp), 0, lp, lp / 16, 0))
            .collect();
        let l3 = [(0, FIRST, 32 << 20), (0, SECOND, 32 << 20)];
        for m in [Mode::Fast, Mode::Ccd] {
            let plan = super::select_cpu_sets(&entries, &l3, Some(FIRST | SECOND), m, false)
                .expect("16-core dual-CCD must split CCD0 primary and CCD1 background via soft CPU Sets");
            assert_eq!(plan.primary_ids, (256..272).collect::<Vec<u32>>());
            assert_eq!(plan.background_ids, (272..288).collect::<Vec<u32>>());
        }
    }

    #[test]
    fn cpu_sets_supports_multi_group_cpus_over_64_threads() {
        // 96-thread 2-group CPU: Group 0 has 64 threads (4x16 CCDs), Group 1 has 32 threads (2x16 CCDs).
        let mut entries = Vec::new();
        let mut id = 256u32;
        for lp in 0..64u8 {
            entries.push(make_entry(id, 0, lp, lp / 16, 0));
            id += 1;
        }
        for lp in 0..32u8 {
            entries.push(make_entry(id, 1, lp, lp / 16, 0));
            id += 1;
        }
        let l3 = [
            (0, 0x0000_0000_0000_ffff, 32 << 20),
            (0, 0x0000_0000_ffff_0000, 32 << 20),
            (0, 0x0000_ffff_0000_0000, 32 << 20),
            (0, 0xffff_0000_0000_0000, 32 << 20),
            (1, 0x0000_0000_0000_ffff, 96 << 20), // V-Cache CCD on Group 1!
            (1, 0x0000_0000_ffff_0000, 32 << 20),
        ];
        let plan = super::select_cpu_sets(&entries, &l3, None, Mode::Fast, false)
            .expect("multi-group X3D must pick Group 1 V-Cache CCD");
        assert_eq!(plan.primary_ids.len(), 16);
        assert_eq!(plan.background_ids.len(), 80);
        assert_eq!(plan.primary_ids[0], 256 + 64);
        assert!(plan.compat_mask.is_some());
    }

    #[test]
    fn cpu_sets_homogeneous_single_ccd_adapts_by_core_count() {
        // 4-core (8 threads): too few cores to split -> stays unbound.
        let quad: Vec<_> = (0..8u8).map(|lp| make_entry(256 + u32::from(lp), 0, lp, 0, 0)).collect();
        for tail in [false, true] {
            assert!(super::select_cpu_sets(&quad, &[(0, 0xff, 16 << 20)], Some(0xff), Mode::Fast, tail).is_none());
        }

        // 6-core (12 threads, e.g. 9600X): by default nothing is bound (background workers on every core).
        let hex: Vec<_> = (0..12u8).map(|lp| make_entry(256 + u32::from(lp), 0, lp, 0, 0)).collect();
        assert!(super::select_cpu_sets(&hex, &[(0, 0xfff, 32 << 20)], Some(0xfff), Mode::Fast, false).is_none());
        // With VICTORYX_BG_TAIL_CORES=1: title unbound (all 6 cores), bg workers prefer last 1 core.
        let p6 = super::select_cpu_sets(&hex, &[(0, 0xfff, 32 << 20)], Some(0xfff), Mode::Fast, true)
            .expect("6-core must isolate background workers on last 1 core");
        assert!(p6.primary_ids.is_empty());
        assert_eq!(p6.background_ids, (266..268).collect::<Vec<u32>>());
        assert_eq!(p6.compat_mask, None);

        // 8-core (16 threads, e.g. 7800X3D): by default nothing is bound, in either mode.
        let oct: Vec<_> = (0..16u8).map(|lp| make_entry(256 + u32::from(lp), 0, lp, 0, 0)).collect();
        for m in [Mode::Fast, Mode::Ccd] {
            assert!(super::select_cpu_sets(&oct, &[(0, FIRST, 96 << 20)], Some(FIRST), m, false).is_none());
        }
        // With VICTORYX_BG_TAIL_CORES=1: title unbound (all 8 cores), bg workers prefer last 2 cores.
        let p8 = super::select_cpu_sets(&oct, &[(0, FIRST, 96 << 20)], Some(FIRST), Mode::Fast, true)
            .expect("8-core must isolate background workers on last 2 cores");
        assert!(p8.primary_ids.is_empty());
        assert_eq!(p8.background_ids, (268..272).collect::<Vec<u32>>());
        assert_eq!(p8.compat_mask, None);

        // 12-core symmetric (24 threads, e.g. 5900X): full 8 + 4 soft CPU Set split.
        let dec2: Vec<_> = (0..24u8)
            .map(|lp| make_entry(256 + u32::from(lp), 0, lp, lp / 12, 0))
            .collect();
        let all24 = (1u64 << 24) - 1;
        let p12 = super::select_cpu_sets(
            &dec2,
            &[(0, 0xfff, 32 << 20), (0, 0xfff_000, 32 << 20)],
            Some(all24),
            Mode::Fast,
            false,
        )
        .expect("12-core must adaptively split 8+4");
        assert_eq!(p12.primary_ids, (256..272).collect::<Vec<u32>>());
        assert_eq!(p12.background_ids, (272..280).collect::<Vec<u32>>());
        assert_eq!(p12.compat_mask, Some(0xffff));
        // 10 cores and more keep their split whatever VICTORYX_BG_TAIL_CORES says.
        let l3 = [(0, 0xfff, 32 << 20), (0, 0xfff_000, 32 << 20)];
        assert_eq!(super::select_cpu_sets(&dec2, &l3, Some(all24), Mode::Fast, true), Some(p12));
    }

    #[test]
    fn background_tail_cores_are_off_unless_asked() {
        for v in [None, Some(""), Some("0"), Some("off"), Some("keep")] {
            assert!(!super::parse_background_tail_cores(v), "{v:?}");
        }
        for v in ["1", " ON ", "true", "yes"] {
            assert!(super::parse_background_tail_cores(Some(v)), "{v:?}");
        }
    }

    /// The other kinds of CPU are placed as before whatever `VICTORYX_BG_TAIL_CORES` says.
    #[test]
    fn background_tail_cores_change_only_uniform_six_to_nine_core_cpus() {
        let x3d: Vec<_> = (0..32u8).map(|lp| make_entry(256 + u32::from(lp), 0, lp, lp / 16, 0)).collect();
        let l3 = [(0, FIRST, 96 << 20), (0, SECOND, 32 << 20)];
        assert_eq!(
            super::select_cpu_sets(&x3d, &l3, Some(FIRST | SECOND), Mode::Fast, false),
            super::select_cpu_sets(&x3d, &l3, Some(FIRST | SECOND), Mode::Fast, true)
        );
        let mut hybrid = Vec::new();
        for lp in 0..24u8 {
            hybrid.push(make_entry(256 + u32::from(lp), 0, lp, 0, u8::from(lp < 16)));
        }
        let all = (1u64 << 24) - 1;
        let l3 = [(0, all, 36 << 20)];
        let plan = super::select_cpu_sets(&hybrid, &l3, Some(all), Mode::Fast, false).expect("hybrid splits");
        assert_eq!(Some(plan), super::select_cpu_sets(&hybrid, &l3, Some(all), Mode::Fast, true));
    }

    #[test]
    fn parse_cpu_set_buffer_roundtrips_win32_layout_and_live_host_query_works() {
        let mut raw = vec![0u8; 64];
        // Entry 0: Size=32, Type=0, Id=0x100, Group=0, LP=2, Core=1, LLC=1, Eff=1
        raw[0..4].copy_from_slice(&32u32.to_le_bytes());
        raw[8..12].copy_from_slice(&0x100u32.to_le_bytes());
        raw[12..14].copy_from_slice(&0u16.to_le_bytes());
        raw[14] = 2;
        raw[15] = 1;
        raw[16] = 1;
        raw[18] = 1;
        // Entry 1: Size=32, Type=0, Id=0x101, Group=1, LP=7, Core=3, LLC=2, Eff=0
        raw[32..36].copy_from_slice(&32u32.to_le_bytes());
        raw[40..44].copy_from_slice(&0x101u32.to_le_bytes());
        raw[44..46].copy_from_slice(&1u16.to_le_bytes());
        raw[46] = 7;
        raw[47] = 3;
        raw[48] = 2;
        raw[50] = 0;

        let parsed = super::parse_cpu_set_buffer(&raw);
        assert_eq!(parsed, vec![make_entry(0x100, 0, 2, 1, 1), make_entry(0x101, 1, 7, 2, 0)]);

        // Smoke-test live Windows host query when running natively on Windows 10+.
        if let Some((get_sets, _)) = super::cpu_set_apis() {
            let live = super::query_cpu_sets(get_sets).expect("live host GetSystemCpuSetInformation");
            assert!(!live.is_empty());
        }
    }

    #[test]
    fn legacy_and_current_single_group_cache_records_are_usable() {
        let mut entry = [0u8; 56];
        entry[8] = 3;
        entry[40..48].copy_from_slice(&FIRST.to_le_bytes());
        for groups in [1u16, 2, 0] {
            entry[38..40].copy_from_slice(&groups.to_le_bytes());
            assert_eq!(super::single_group_cache(&entry), groups < 2, "{groups}");
        }
        entry[16] = 1;
        assert!(!super::single_group_cache(&entry));
    }

    #[test]
    fn both_cache_orders_and_both_chiplet_layouts_pick_large_l3_first_with_one_sibling_per_core() {
        let cores: Vec<_> = (0..16).rev().map(|i| (0, 3 << (2 * i))).collect();
        for (big, small, large_cpus, small_cpus) in [
            (FIRST, SECOND, 0x5555, 0x5555_0000),
            (SECOND, FIRST, 0x5555_0000, 0x5555),
        ] {
            let a = (96 << 20, big);
            let b = (32 << 20, small);
            for caches in [[a, b], [b, a]] {
                assert_eq!(super::preload_cores(&cores, &caches), Some((large_cpus, small_cpus)));
            }
        }
    }

    #[test]
    fn preload_still_prefers_larger_l3_domain_when_fastest_class_is_on_smaller_cache() {
        let caches = [(96 << 20, FIRST), (32 << 20, SECOND)];
        let mut cores: Vec<_> = (0..8)
            .flat_map(|i| [(0, 0x101 << i), (0, 0x101_0000 << i)])
            .collect();
        cores[1].0 = 1;
        assert_eq!(super::preload_cores(&cores, &caches), Some((0xff, 0xff_0000)));
    }

    #[test]
    fn incomplete_overlapping_or_uniform_topology_has_no_preload_processors() {
        let cores = [(0, FIRST), (0, SECOND)];
        let a = (96 << 20, FIRST);
        let b = (32 << 20, SECOND);
        assert_eq!(super::preload_cores(&cores, &[a, b]), Some((1, 1 << 16)));
        for caches in [
            &[a][..],
            &[a, b, b],
            &[a, (a.0, SECOND)],
            &[a, (0, SECOND)],
            &[a, (b.0, SECOND | 1)],
            &[a, (b.0, SECOND & !(1 << 16))],
        ] {
            assert_eq!(super::preload_cores(&cores, caches), None);
        }
        assert_eq!(super::preload_cores(&cores[..1], &[a, b]), None);
        assert_eq!(super::preload_cores(&[(0, FIRST | SECOND)], &[a, b]), None);
        assert_eq!(super::preload_cores(&[(0, FIRST), (0, SECOND), (0, 1)], &[a, b]), None);
    }

    #[test]
    fn ecoqos_opt_out_preserves_timers_and_handles_older_windows() {
        let speed = super::PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
        let timer = super::PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
        let masks = |keep_ecoqos, success| {
            let mut calls = Vec::new();
            super::configure_throttling(keep_ecoqos, |mask| {
                calls.push(mask);
                success
            });
            calls
        };
        assert_eq!(masks(false, true), [speed | timer]);
        assert_eq!(masks(false, false), [speed | timer, speed, timer]);
        assert_eq!(masks(true, true), [timer]);
        assert_eq!(masks(true, false), [timer]);
    }

    #[test]
    fn cpu_sets_arrow_lake_non_smt_hybrid_avoids_p_core_starvation_while_raptor_lake_keeps_split() {
        let make_non_smt = |id: u32, lp: u8, eff: u8| super::CpuSetEntry {
            id,
            group: 0,
            logical_processor: lp,
            core_index: lp,
            last_level_cache: 0,
            efficiency_class: eff,
        };

        // Core Ultra 9 285K: 8 P-cores (no SMT, eff=1) + 16 E-cores (no SMT, eff=0) = 24 threads.
        let mut arrow_285k = Vec::new();
        for lp in 0..8u8 {
            arrow_285k.push(make_non_smt(256 + u32::from(lp), lp, 1));
        }
        for lp in 8..24u8 {
            arrow_285k.push(make_non_smt(256 + u32::from(lp), lp, 0));
        }
        let all24 = (1u64 << 24) - 1;
        let l3_24 = [(0, all24, 36 << 20)];
        for m in [Mode::Fast, Mode::Ccd] {
            for tail in [false, true] {
                let plan = super::select_cpu_sets(&arrow_285k, &l3_24, Some(all24), m, tail)
                    .expect("Arrow Lake 8P+16E must keep background E-core set while leaving primary open");
                assert!(plan.primary_ids.is_empty(), "primary_ids must stay empty when fast.len() == 8 < 14");
                assert_eq!(plan.background_ids, (264..280).collect::<Vec<u32>>());
                assert_eq!(plan.compat_mask, None);
            }
        }

        // Core Ultra 7 265K (8P+12E = 20 threads) & Core Ultra 5 245K (6P+8E = 14 threads).
        for (p_cores, e_cores) in [(8u8, 12u8), (6u8, 8u8)] {
            let total = p_cores + e_cores;
            let entries: Vec<_> = (0..total)
                .map(|lp| make_non_smt(256 + u32::from(lp), lp, u8::from(lp < p_cores)))
                .collect();
            let mask = (1u64 << total) - 1;
            let plan = super::select_cpu_sets(&entries, &[(0, mask, 30 << 20)], Some(mask), Mode::Fast, false)
                .expect("non-SMT hybrid must isolate background workers onto E-cores");
            assert!(plan.primary_ids.is_empty());
            assert_eq!(
                plan.background_ids,
                (256 + u32::from(p_cores)..256 + u32::from(total)).collect::<Vec<u32>>()
            );
            assert_eq!(plan.compat_mask, None);
        }

        // Raptor Lake 8P/16T + 16E (32 threads): fast.len() == 16 >= 14 -> keeps P-core primary split!
        let mut raptor_32 = Vec::new();
        for lp in 0..16u8 {
            raptor_32.push(make_entry(256 + u32::from(lp), 0, lp, 0, 1));
        }
        for lp in 16..32u8 {
            raptor_32.push(super::CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: 8 + (lp - 16),
                last_level_cache: 0,
                efficiency_class: 0,
            });
        }
        let all32 = (1u64 << 32) - 1;
        let plan_raptor = super::select_cpu_sets(&raptor_32, &[(0, all32, 36 << 20)], Some(all32), Mode::Fast, false)
            .expect("Raptor Lake 8P/16T + 16E must split 16 P-threads and 16 E-threads");
        assert_eq!(plan_raptor.primary_ids, (256..272).collect::<Vec<u32>>());
        assert_eq!(plan_raptor.background_ids, (272..288).collect::<Vec<u32>>());
        assert_eq!(plan_raptor.compat_mask, Some(0xffff));
    }

    #[test]
    fn thread_ecoqos_opt_out_parses_switch_and_succeeds_on_live_thread() {
        for v in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no")] {
            assert!(!super::parse_keep_ecoqos(v), "{v:?}");
        }
        for v in ["1", "on", " ON ", "true", "yes"] {
            assert!(super::parse_keep_ecoqos(Some(v)), "{v:?}");
        }
        assert!(!super::apply_thread_ecoqos_opt_out(std::ptr::null_mut()));
        if !super::on_wine() && super::try_host_proc(b"kernel32.dll\0", b"SetThreadInformation\0").is_some() {
            let ok = std::thread::spawn(|| super::apply_thread_ecoqos_opt_out(super::current_thread()))
                .join()
                .unwrap();
            assert!(ok, "SetThreadInformation(ThreadPowerThrottling) must succeed on a live Windows thread");
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn console_float_mode_sets_ftz_and_daz_on_worker_thread() {
        let csr = std::thread::spawn(|| {
            super::console_float_mode();
            let mut v = 0u32;
            // SAFETY: reads this spawned thread's MXCSR.
            unsafe { std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut v, options(nostack)) };
            v
        })
        .join()
        .unwrap();
        assert_eq!(csr & super::FTZ_DAZ, super::FTZ_DAZ);
    }

    /// Measures subnormal float IIR mul/add and div tail latency with MXCSR FTZ+DAZ off vs on.
    #[cfg(target_arch = "x86_64")]
    #[test]
    #[ignore = "benchmark"]
    fn bench_denormal_ftz_daz() {
        use std::time::Instant;
        fn run_case(ftz_daz: bool, use_div: bool) -> f64 {
            std::thread::spawn(move || {
                let mut csr = 0u32;
                // SAFETY: configures this isolated benchmark thread's MXCSR.
                unsafe {
                    std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack));
                    if ftz_daz {
                        csr |= super::FTZ_DAZ;
                    } else {
                        csr &= !super::FTZ_DAZ;
                    }
                    std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const csr, options(nostack));
                }
                const ITERS: usize = 2_000_000;
                let mut state = 1e-38f32;
                let decay = std::hint::black_box(1.000_001f32);
                let t0 = Instant::now();
                if use_div {
                    for _ in 0..ITERS {
                        state = (std::hint::black_box(state) + 1e-44f32) / decay;
                    }
                } else {
                    for _ in 0..ITERS {
                        state = std::hint::black_box(state) * 0.999_999f32 + 1e-44f32;
                    }
                }
                std::hint::black_box(state);
                t0.elapsed().as_secs_f64() * 1e3
            })
            .join()
            .unwrap()
        }
        let mul_off = run_case(false, false);
        let mul_on = run_case(true, false);
        let div_off = run_case(false, true);
        let div_on = run_case(true, true);
        println!(
            "DENORMALS 2M IIR mul/add: default={mul_off:.2} ms -> FTZ+DAZ={mul_on:.2} ms ({:.2}x)",
            mul_off / mul_on
        );
        println!(
            "DENORMALS 2M IIR div:     default={div_off:.2} ms -> FTZ+DAZ={div_on:.2} ms ({:.2}x)",
            div_off / div_on
        );
    }
}
