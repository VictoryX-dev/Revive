//! Which core complex our threads and the title's busiest ones prefer, on a
//! processor whose complexes have last-level caches of different sizes
//! (AMD's X3D parts with two complexes: 7900X3D, 7950X3D, 9900X3D, 9950X3D),
//! and how many threads translate lists (VictoryX).
//!
//! `VICTORY_CPU_PLACEMENT`:
//!
//! - `off` (and unset): as before. Our threads ask for the fast cores as
//!   `crate::cores` says (`VICTORY_FAST_CORES`, `VICTORY_CACHE_CORES`,
//!   `VICTORY_LANE_CORE`), eight threads translate lists.
//! - `auto`: the processor's topology is read once
//!   (`GetLogicalProcessorInformationEx` with `RelationProcessorCore` and
//!   `RelationCache`, `GetSystemCpuSetInformation`). Where the complexes'
//!   last-level caches differ ([`Kind::SplitCache`]), what a frame waits for
//!   prefers the complex of the larger cache (the V-Cache one): the
//!   submission thread, the list translators, the helpers of submissions and
//!   landings, the title's main thread and those it gives a priority above
//!   normal ([`title_priority`]); background work prefers the other complex:
//!   pipeline workers, uploads ahead (texture detiling), the texture store,
//!   the relay of what shaders wrote, the DirectStorage workers. A preference
//!   is a selection of CPU sets (`SetThreadSelectedCpuSets`), not an affinity
//!   mask: the scheduler still runs a thread elsewhere when its sets are all
//!   taken by other processes' reserved sets. `crate::cores`' own selection
//!   then stands aside. On any other processor (one complex, complexes
//!   alike, Intel's two kinds of cores) nothing is placed: `crate::cores`
//!   goes on as with `off`. The number of list translators follows the cores
//!   ([`list_threads_for`]) on every processor.
//! - `vcache`: as `auto`, and every thread of the process that selects
//!   nothing of its own (the title's other threads among them) prefers the
//!   V-Cache complex too (`SetProcessDefaultCpuSets`), as AMD's "prefer
//!   cache" game mode would; background work still goes to the other one.
//! - `apart` (RC3, opt-in, for an A/B against `auto`): every thread of ours,
//!   what a frame waits for and background work alike, prefers the complex
//!   of the **smaller** cache, and the title's threads are left as they pin
//!   themselves (the title's main thread and its threads above normal
//!   priority are not placed). The title pins its threads by console core
//!   number, which `VICTORY_TITLE_AFFINITY=keep` passes on as the first
//!   logical processors, on a 9950X3D normally the V-Cache complex's: with `auto`
//!   our frame threads share those cores with the title's; with `apart` they
//!   do not, at the cost of the smaller cache. The list translators are
//!   counted from that complex's physical cores ([`list_threads_for`]).
//!
//! The decision is logged once (`CPU placement`), with the logical
//! processors of each complex, so that the title's pin masks in the log
//! (`title thread affinity: asked 0x...`) can be read against them.

use std::sync::{Mutex, OnceLock};

/// What `VICTORY_CPU_PLACEMENT` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Auto,
    Vcache,
    /// All of ours on the complex of the smaller cache, the title's threads
    /// left as they pin.
    Apart,
}

/// `VICTORY_CPU_PLACEMENT`'s value: unset, empty, `off` or `0` is off;
/// anything else that is not `auto` or `vcache` is off too (and said).
pub(crate) fn parse_mode(value: Option<&str>) -> Mode {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Mode::Off;
    };
    if value.eq_ignore_ascii_case("auto") || value == "1" {
        Mode::Auto
    } else if value.eq_ignore_ascii_case("vcache") || value.eq_ignore_ascii_case("cache") {
        Mode::Vcache
    } else if value.eq_ignore_ascii_case("apart") {
        Mode::Apart
    } else {
        if !(value.eq_ignore_ascii_case("off") || value == "0") {
            tracing::warn!(value, "VICTORY_CPU_PLACEMENT is auto, vcache, apart or off; taken as off");
        }
        Mode::Off
    }
}

/// One logical processor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cpu {
    /// Its CPU set id.
    pub(crate) set: u32,
    /// The physical core it belongs to (the `RelationProcessorCore` record).
    pub(crate) core: u32,
    /// The core's efficiency class (higher is faster).
    pub(crate) class: u8,
    /// The last-level cache it is under (the `RelationCache` record) and its
    /// bytes, if known.
    pub(crate) cache: Option<(u32, u64)>,
    /// Its processor group and its number in the group (what affinity masks
    /// and ideal processors name).
    pub(crate) group: u16,
    pub(crate) number: u8,
}

/// What kind of processor it is, as far as placement goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Nothing known.
    Unknown,
    /// One last-level cache for all (7800X3D, 9800X3D, 5600X, ...).
    Single,
    /// Several caches, all of one size (9950X, 7950X, servers).
    Uniform,
    /// Cores of two efficiency classes under one cache (Intel's P and E
    /// cores: 12900K).
    Hybrid,
    /// Several caches of different sizes, the larger one serving at least
    /// four logical processors (7950X3D, 9950X3D, 7900X3D, 9900X3D).
    SplitCache,
}

/// The decision, made once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Decision {
    pub(crate) mode: Mode,
    pub(crate) kind: Kind,
    pub(crate) logical: usize,
    pub(crate) physical: usize,
    /// The CPU sets of the larger cache, and of the others ([`Kind::SplitCache`]
    /// only), with the caches' bytes.
    pub(crate) vcache: Vec<u32>,
    pub(crate) other: Vec<u32>,
    pub(crate) cache_bytes: [u64; 2],
    /// Whether threads are placed at all.
    pub(crate) active: bool,
    /// Whether the process's default sets are the V-Cache ones (`vcache`).
    pub(crate) process_default: bool,
    /// How many threads translate lists (`VICTORY_THIN_THREADS` unset).
    pub(crate) list_threads: usize,
}

/// The kind of processor, and for [`Kind::SplitCache`] the sets of the larger
/// cache and of the others.
pub(crate) fn classify(cpus: &[Cpu]) -> (Kind, Vec<u32>, Vec<u32>, [u64; 2]) {
    let none = || (Vec::new(), Vec::new(), [0, 0]);
    if cpus.is_empty() {
        let (a, b, c) = none();
        return (Kind::Unknown, a, b, c);
    }
    // The caches, by record: bytes and how many processors each serves.
    let mut caches: Vec<(u32, u64)> = cpus.iter().filter_map(|c| c.cache).collect();
    caches.sort_unstable();
    caches.dedup();
    let known = cpus.iter().all(|c| c.cache.is_some_and(|(_, bytes)| bytes > 0));
    if known && caches.len() >= 2 {
        let most = caches.iter().map(|c| c.1).max().unwrap_or(0);
        let least = caches.iter().map(|c| c.1).min().unwrap_or(0);
        if most != least {
            let large = |c: &&Cpu| c.cache.is_some_and(|(_, bytes)| bytes == most);
            let vcache: Vec<u32> = cpus.iter().filter(large).map(|c| c.set).collect();
            let other: Vec<u32> = cpus.iter().filter(|c| !large(c)).map(|c| c.set).collect();
            let other_bytes = cpus.iter().filter(|c| !large(c)).filter_map(|c| c.cache).map(|c| c.1).max().unwrap_or(0);
            if vcache.len() >= 4 && !other.is_empty() {
                return (Kind::SplitCache, vcache, other, [most, other_bytes]);
            }
        }
    }
    let (a, b, c) = none();
    let best = cpus.iter().map(|c| c.class).max().unwrap_or(0);
    if cpus.iter().any(|c| c.class != best) {
        (Kind::Hybrid, a, b, c)
    } else if caches.len() <= 1 {
        (Kind::Single, a, b, c)
    } else {
        (Kind::Uniform, a, b, c)
    }
}

fn physical_of<'a>(cpus: impl Iterator<Item = &'a Cpu>) -> usize {
    let mut cores: Vec<u32> = cpus.map(|c| c.core).collect();
    cores.sort_unstable();
    cores.dedup();
    cores.len()
}

/// How many threads translate lists: one a fast physical core (the P-cores
/// of a hybrid processor, those of the V-Cache complex, else every core),
/// leaving two cores to the title's own threads, two at least and eight at
/// most. Eight was the 12900K's eight P-cores, and stays that there.
pub(crate) fn list_threads_for(kind: Kind, cpus: &[Cpu], vcache: &[u32]) -> usize {
    let physical = physical_of(cpus.iter());
    if physical == 0 {
        return 8;
    }
    let fast = match kind {
        Kind::Hybrid => {
            let best = cpus.iter().map(|c| c.class).max().unwrap_or(0);
            physical_of(cpus.iter().filter(|c| c.class == best))
        }
        Kind::SplitCache => physical_of(cpus.iter().filter(|c| vcache.contains(&c.set))),
        _ => physical,
    };
    fast.min(physical.saturating_sub(2)).clamp(2, 8)
}

/// The decision for `mode` on a processor of `cpus`.
pub(crate) fn decide(mode: Mode, cpus: &[Cpu]) -> Decision {
    let (kind, vcache, other, cache_bytes) = classify(cpus);
    let active = mode != Mode::Off && kind == Kind::SplitCache;
    let list_threads = match mode {
        Mode::Off => 8,
        // (Counted from the complex they run on.)
        Mode::Apart if kind == Kind::SplitCache => list_threads_for(kind, cpus, &other),
        _ => list_threads_for(kind, cpus, &vcache),
    };
    Decision {
        mode,
        kind,
        logical: cpus.len(),
        physical: physical_of(cpus.iter()),
        vcache,
        other,
        cache_bytes,
        active,
        process_default: active && mode == Mode::Vcache,
        list_threads,
    }
}

/// One `GetLogicalProcessorInformationEx` answer: the buffer and its bytes.
fn processor_records(relation: i32) -> (Vec<u64>, usize) {
    use windows_sys::Win32::System::SystemInformation::GetLogicalProcessorInformationEx;
    let mut bytes = 0u32;
    // SAFETY: a size query, then the call into a buffer of that size.
    unsafe { GetLogicalProcessorInformationEx(relation, std::ptr::null_mut(), &mut bytes) };
    let mut buffer = vec![0u64; (bytes as usize).div_ceil(8).max(1)];
    // SAFETY: as above; the buffer holds `bytes` bytes, aligned for the records.
    let ok = unsafe { GetLogicalProcessorInformationEx(relation, buffer.as_mut_ptr().cast(), &mut bytes) };
    let len = if ok != 0 { bytes as usize } else { 0 };
    (buffer, len)
}

/// Each record of [`processor_records`].
fn each_record(
    (buffer, len): &(Vec<u64>, usize),
    mut f: impl FnMut(&windows_sys::Win32::System::SystemInformation::SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX),
) {
    use windows_sys::Win32::System::SystemInformation::SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX;
    let mut at = 0usize;
    while at + size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>() <= *len {
        // SAFETY: a record inside the buffer; each says its own size.
        let info = unsafe { &*(buffer.as_ptr().cast::<u8>().add(at).cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>()) };
        if info.Size == 0 {
            break;
        }
        f(info);
        at += info.Size as usize;
    }
}

/// The machine's logical processors, as the system says.
fn read_topology() -> Vec<Cpu> {
    use std::collections::HashMap;
    use windows_sys::Win32::System::SystemInformation::{
        GROUP_AFFINITY, GetSystemCpuSetInformation, RelationCache, RelationProcessorCore, SYSTEM_CPU_SET_INFORMATION,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let each_processor = |mask: &GROUP_AFFINITY, f: &mut dyn FnMut((u16, u8))| {
        for p in 0..usize::BITS as u8 {
            if mask.Mask >> p & 1 != 0 {
                f((mask.Group, p));
            }
        }
    };
    // Physical cores: (group, index) to the core's record and class.
    let mut cores: HashMap<(u16, u8), (u32, u8)> = HashMap::new();
    let mut n = 0u32;
    each_record(&processor_records(RelationProcessorCore), |info| {
        if info.Relationship != RelationProcessorCore {
            return;
        }
        // SAFETY: a processor record (asked for).
        let core = unsafe { &info.Anonymous.Processor };
        let count = usize::from(core.GroupCount.max(1));
        // SAFETY: `GroupCount` masks follow inside the record.
        let masks = unsafe { std::slice::from_raw_parts(core.GroupMask.as_ptr(), count) };
        for mask in masks {
            each_processor(mask, &mut |p| {
                cores.insert(p, (n, core.EfficiencyClass));
            });
        }
        n += 1;
    });
    // Caches: (group, index) to the last-level cache's record and bytes
    // (level 3, or the highest level there is).
    let mut caches: HashMap<(u16, u8), (u8, u32, u64)> = HashMap::new();
    let mut n = 0u32;
    each_record(&processor_records(RelationCache), |info| {
        if info.Relationship != RelationCache {
            return;
        }
        // SAFETY: a cache record (asked for).
        let cache = unsafe { &info.Anonymous.Cache };
        let count = usize::from(cache.GroupCount.max(1));
        // SAFETY: `GroupCount` masks follow inside the record.
        let masks = unsafe { std::slice::from_raw_parts(cache.Anonymous.GroupMasks.as_ptr(), count) };
        for mask in masks {
            each_processor(mask, &mut |p| {
                let entry = caches.entry(p).or_insert((0, u32::MAX, 0));
                if cache.Level > entry.0 || (cache.Level == entry.0 && u64::from(cache.CacheSize) > entry.2) {
                    *entry = (cache.Level, n, u64::from(cache.CacheSize));
                }
            });
        }
        n += 1;
    });
    // CPU set ids.
    let mut bytes = 0u32;
    // SAFETY: a size query, then the call into a buffer of that size.
    unsafe { GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, GetCurrentProcess(), 0) };
    let mut buffer = vec![0u64; (bytes as usize).div_ceil(8).max(1)];
    // SAFETY: as above; the buffer holds `bytes` bytes, aligned for the records.
    let ok = unsafe { GetSystemCpuSetInformation(buffer.as_mut_ptr().cast(), bytes, &mut bytes, GetCurrentProcess(), 0) };
    let mut cpus = Vec::new();
    let mut at = 0usize;
    while ok != 0 && at + size_of::<SYSTEM_CPU_SET_INFORMATION>() <= bytes as usize {
        // SAFETY: a record inside the buffer; each says its own size.
        let info = unsafe { &*(buffer.as_ptr().cast::<u8>().add(at).cast::<SYSTEM_CPU_SET_INFORMATION>()) };
        if info.Size == 0 {
            break;
        }
        // SAFETY: the record's type is CpuSet (the only one there is).
        let set = unsafe { &info.Anonymous.CpuSet };
        let p = (set.Group, set.LogicalProcessorIndex);
        let (core, class) = cores.get(&p).copied().unwrap_or((u32::from(set.CoreIndex), set.EfficiencyClass));
        let cache = caches.get(&p).map(|&(_, record, bytes)| (record, bytes));
        cpus.push(Cpu { set: set.Id, core, class, cache, group: set.Group, number: set.LogicalProcessorIndex });
        at += info.Size as usize;
    }
    cpus
}

/// This machine's logical processors ([`read_topology`]), read once.
pub(crate) fn topology() -> &'static [Cpu] {
    static CPUS: OnceLock<Vec<Cpu>> = OnceLock::new();
    CPUS.get_or_init(read_topology)
}

/// The decision ([`decide`] for `VICTORY_CPU_PLACEMENT` and this machine),
/// made and logged once; the process's default sets told then (`vcache`).
pub(crate) fn decision() -> &'static Decision {
    static DECISION: OnceLock<Decision> = OnceLock::new();
    DECISION.get_or_init(|| {
        let mode = parse_mode(std::env::var("VICTORY_CPU_PLACEMENT").ok().as_deref());
        let d = decide(mode, topology());
        if d.process_default {
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessDefaultCpuSets};
            // SAFETY: our own process and the system's own set ids.
            let ok = unsafe { SetProcessDefaultCpuSets(GetCurrentProcess(), d.vcache.as_ptr(), d.vcache.len() as u32) };
            if ok == 0 {
                tracing::warn!(error = %std::io::Error::last_os_error(), "the process's threads could not be told to prefer the V-Cache complex");
            }
        }
        let cpus = topology();
        if d.active && d.mode == Mode::Apart && d.other.iter().any(|&set| cpus_first(cpus, set)) {
            tracing::warn!(
                other_processors = %processors_of(cpus, &d.other),
                "CPU placement apart: the complex of the smaller cache holds processor 0, where a title's pins start as a rule \
                 (console cores 0 up): ours go to the complex the title's pins do not name once they are seen, before that \
                 to the smaller cache, onto those cores"
            );
        }
        tracing::info!(
            mode = ?d.mode,
            kind = ?d.kind,
            logical = d.logical,
            physical = d.physical,
            vcache_sets = d.vcache.len(),
            other_sets = d.other.len(),
            vcache_processors = %processors_of(cpus, &d.vcache),
            other_processors = %processors_of(cpus, &d.other),
            vcache_cache_mib = d.cache_bytes[0] >> 20,
            other_cache_mib = d.cache_bytes[1] >> 20,
            placed = d.active,
            process_prefers_vcache = d.process_default,
            list_threads = d.list_threads,
            "CPU placement (VICTORY_CPU_PLACEMENT=auto|vcache|apart|off): {} (processors as group:number, what the title's affinity masks name)",
            match (d.active, d.mode) {
                (true, Mode::Apart) => "all of ours on the complex the title's pins do not name (before they are seen, the smaller cache), the title's threads as they pin",
                (true, _) => "frame work on the V-Cache complex, background work on the other",
                (false, Mode::Off) => "off, as before",
                (false, _) => "nothing to place on this processor",
            }
        );
        d
    })
}

/// Whether the CPU set `set` is processor 0 of group 0.
fn cpus_first(cpus: &[Cpu], set: u32) -> bool {
    cpus.iter().any(|c| c.set == set && c.group == 0 && c.number == 0)
}

/// The logical processors of the CPU sets `sets`, as `group:first-last`
/// runs (`0:0-15`), in the numbering of affinity masks and ideal
/// processors; `none` for none.
pub(crate) fn processors_of(cpus: &[Cpu], sets: &[u32]) -> String {
    let mut them: Vec<(u16, u8)> = cpus.iter().filter(|c| sets.contains(&c.set)).map(|c| (c.group, c.number)).collect();
    them.sort_unstable();
    them.dedup();
    let mut runs: Vec<(u16, u8, u8)> = Vec::new();
    for (group, number) in them {
        match runs.last_mut() {
            Some((g, _, last)) if *g == group && u16::from(*last) + 1 == u16::from(number) => *last = number,
            _ => runs.push((group, number, number)),
        }
    }
    if runs.is_empty() {
        return "none".to_owned();
    }
    runs.iter()
        .map(|&(g, a, b)| if a == b { format!("{g}:{a}") } else { format!("{g}:{a}-{b}") })
        .collect::<Vec<_>>()
        .join(",")
}

/// Makes the decision now (and logs it), before threads start.
pub fn init() {
    let _ = decision();
}

/// Whether threads are placed ([`Decision::active`]).
pub(crate) fn active() -> bool {
    decision().active
}

/// How many threads translate lists when `VICTORY_THIN_THREADS` does not say
/// ([`list_threads_for`]; eight with `VICTORY_CPU_PLACEMENT=off`).
pub(crate) fn list_threads() -> usize {
    decision().list_threads
}

/// Which complex a thread prefers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// What a frame waits for: the V-Cache complex.
    Frame,
    /// Work ahead of or beside the frame: the other complex.
    Background,
}

/// The role of one of our threads that asks `crate::cores` for the fast
/// cores, by its name: the relay of what shaders wrote is background work,
/// the rest are what a frame waits for.
pub(crate) fn role_of(what: &str) -> Role {
    if what.starts_with("victory-relay") { Role::Background } else { Role::Frame }
}

/// Names already said, so that each is logged once.
static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Places `thread` (a handle with `THREAD_SET_LIMITED_INFORMATION`; the
/// pseudo handle of the calling thread too) as `role` asks, where placement
/// is on. Whether it was placed.
fn place(thread: usize, role: Role, what: &str) -> bool {
    use windows_sys::Win32::System::Threading::SetThreadSelectedCpuSets;
    let d = decision();
    if !d.active {
        return false;
    }
    let sets = if d.mode == Mode::Apart {
        apart_sets(d, topology(), &crate::title_affinity::pinned())
    } else {
        sets_for(d, role)
    };
    // SAFETY: a thread handle and the system's own set ids.
    let ok = unsafe { SetThreadSelectedCpuSets(thread as _, sets.as_ptr(), sets.len() as u32) } != 0;
    if !ok {
        tracing::warn!(what, ?role, error = %std::io::Error::last_os_error(), "a thread could not be placed (VICTORY_CPU_PLACEMENT)");
        return false;
    }
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.iter().any(|s| s == what) {
        said.push(what.to_owned());
        tracing::info!(what, ?role, sets = sets.len(), "threads placed (VICTORY_CPU_PLACEMENT)");
    }
    true
}

/// The CPU sets a thread of `role` prefers under `d`: the V-Cache complex
/// for what a frame waits for and the other for background work, or the
/// other for both with `apart`.
pub(crate) fn sets_for(d: &Decision, role: Role) -> &[u32] {
    match (d.mode, role) {
        (Mode::Apart, _) | (_, Role::Background) => &d.other,
        (_, Role::Frame) => &d.vcache,
    }
}

/// The CPU sets of ours under `apart`: the complex the title's pins do not
/// name. `pinned`: the processors the title's threads were pinned to so far,
/// a mask per processor group (`crate::title_affinity::pinned`, with
/// `VICTORY_TITLE_AFFINITY=keep`). Pins on the V-Cache complex alone, or on
/// both, or none seen yet: the other complex, the smaller cache ([`sets_for`]).
/// Pins on the smaller-cache complex alone: the V-Cache complex, so that ours
/// are still apart from the title's (said once).
pub(crate) fn apart_sets<'a>(d: &'a Decision, cpus: &[Cpu], pinned: &[u64; 4]) -> &'a [u32] {
    let named = |sets: &[u32]| {
        cpus.iter().any(|c| {
            sets.contains(&c.set) && pinned.get(usize::from(c.group)).is_some_and(|m| c.number < 64 && m >> c.number & 1 != 0)
        })
    };
    if named(&d.other) && !named(&d.vcache) {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::info!(
                pinned = format_args!("{:#x}", pinned[0]),
                vcache_processors = %processors_of(cpus, &d.vcache),
                "CPU placement apart: the title's threads pin to the complex of the smaller cache; ours placed from now on prefer the V-Cache complex"
            );
        }
        return &d.vcache;
    }
    &d.other
}

/// Whether the title's own threads (its main thread, those above normal
/// priority) are placed: not with `apart`, which leaves them as they pin.
pub(crate) fn places_title(d: &Decision) -> bool {
    d.active && d.mode != Mode::Apart
}

/// Places the calling thread ([`place`]).
pub fn place_current(role: Role, what: &str) -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentThread;
    // SAFETY: the calling thread's pseudo handle.
    place(unsafe { GetCurrentThread() } as usize, role, what)
}

/// The title's main thread (a handle with `THREAD_SET_LIMITED_INFORMATION`):
/// what a frame waits for.
pub fn title_main(thread: usize) {
    if places_title(decision()) {
        place(thread, Role::Frame, "title-main");
    }
}

/// The title's threads placed because of their priority, by thread id.
static BUSY: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// The title gave `thread` a priority (`SetThreadPriority`, the value it
/// asked for): one above normal (`THREAD_PRIORITY_ABOVE_NORMAL` and up, the
/// title's busiest) prefers the V-Cache complex; one placed that way that
/// comes down to normal or below has its selection taken back.
pub fn title_priority(thread: usize, priority: i32) {
    use windows_sys::Win32::System::Threading::{GetThreadId, SetThreadSelectedCpuSets};
    const ABOVE_NORMAL: i32 = 1;
    if !places_title(decision()) {
        return;
    }
    // SAFETY: the title's thread handle.
    let id = unsafe { GetThreadId(thread as _) };
    let mut busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let known = busy.contains(&id);
    if priority >= ABOVE_NORMAL {
        if !known && place(thread, Role::Frame, "title threads above normal priority") && id != 0 {
            busy.push(id);
        }
    } else if known {
        // SAFETY: as above; no sets: as the process's default.
        unsafe { SetThreadSelectedCpuSets(thread as _, std::ptr::null(), 0) };
        busy.retain(|&b| b != id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    /// `cores` cores of `smt` logical processors each from set id `first`,
    /// the cores numbered from `core`, of `class`, under cache `cache`.
    fn complex(first: u32, core: u32, cores: u32, smt: u32, class: u8, cache: Option<(u32, u64)>) -> Vec<Cpu> {
        (0..cores * smt).map(|i| Cpu { set: first + i, core: core + i / smt, class, cache, group: 0, number: ((first + i) % 64) as u8 }).collect()
    }

    /// Ryzen 9 9950X3D: two complexes of eight cores with SMT, 96 MB of L3 on
    /// the first (stacked) and 32 MB on the second, one efficiency class.
    fn r9950x3d() -> Vec<Cpu> {
        let mut cpus = complex(256, 0, 8, 2, 0, Some((0, 96 * MB)));
        cpus.extend(complex(272, 8, 8, 2, 0, Some((1, 32 * MB))));
        cpus
    }

    #[test]
    fn a_9950x3d_puts_frame_work_on_the_v_cache_complex() {
        let cpus = r9950x3d();
        let d = decide(Mode::Auto, &cpus);
        assert_eq!(d.kind, Kind::SplitCache);
        assert!(d.active && !d.process_default);
        assert_eq!(d.vcache, (256..272).collect::<Vec<_>>());
        assert_eq!(d.other, (272..288).collect::<Vec<_>>());
        assert_eq!(d.cache_bytes, [96 * MB, 32 * MB]);
        assert_eq!((d.logical, d.physical), (32, 16));
        assert_eq!(d.list_threads, 8);
        // `vcache`: the process's other threads prefer it too.
        let d = decide(Mode::Vcache, &cpus);
        assert!(d.active && d.process_default);
        // Off: nothing, eight translators as before.
        let d = decide(Mode::Off, &cpus);
        assert!(!d.active && !d.process_default);
        assert_eq!(d.list_threads, 8);
        // The stacked cache on the second complex: that one.
        let mut flipped = complex(256, 0, 8, 2, 0, Some((0, 32 * MB)));
        flipped.extend(complex(272, 8, 8, 2, 0, Some((1, 96 * MB))));
        assert_eq!(decide(Mode::Auto, &flipped).vcache, (272..288).collect::<Vec<_>>());
    }

    /// Each mode's role selection on a 9950X3D: which complex what a frame
    /// waits for and background work prefer, and whether the title's
    /// threads are placed.
    #[test]
    fn the_roles_in_each_mode() {
        let cpus = r9950x3d();
        let (vcache, other): (Vec<u32>, Vec<u32>) = ((256..272).collect(), (272..288).collect());
        let auto = decide(Mode::Auto, &cpus);
        assert_eq!(sets_for(&auto, Role::Frame), &vcache[..]);
        assert_eq!(sets_for(&auto, Role::Background), &other[..]);
        assert!(places_title(&auto));
        let all = decide(Mode::Vcache, &cpus);
        assert_eq!(sets_for(&all, Role::Frame), &vcache[..]);
        assert_eq!(sets_for(&all, Role::Background), &other[..]);
        assert!(places_title(&all) && all.process_default);
        let apart = decide(Mode::Apart, &cpus);
        assert!(apart.active && !apart.process_default);
        assert_eq!(sets_for(&apart, Role::Frame), &other[..]);
        assert_eq!(sets_for(&apart, Role::Background), &other[..]);
        assert!(!places_title(&apart));
        // Translators from the other complex's eight cores.
        assert_eq!(apart.list_threads, 8);
        // The title's pins: none seen, on the V-Cache complex (0-15), on both:
        // the smaller cache; on the smaller cache's alone (16-31): V-Cache.
        assert_eq!(apart_sets(&apart, &cpus, &[0; 4]), &other[..]);
        assert_eq!(apart_sets(&apart, &cpus, &[0xff, 0, 0, 0]), &other[..]);
        assert_eq!(apart_sets(&apart, &cpus, &[0x1_0001, 0, 0, 0]), &other[..]);
        assert_eq!(apart_sets(&apart, &cpus, &[0xff_0000, 0, 0, 0]), &vcache[..]);
        // Another group's pins name neither.
        assert_eq!(apart_sets(&apart, &cpus, &[0, 0xff_0000, 0, 0]), &other[..]);
        // The flipped layout: the smaller cache holds 0-15, where pins start.
        let mut flipped = complex(256, 0, 8, 2, 0, Some((0, 32 * MB)));
        flipped.extend(complex(272, 8, 8, 2, 0, Some((1, 96 * MB))));
        let flipped_apart = decide(Mode::Apart, &flipped);
        assert!(flipped_apart.other.iter().any(|&set| cpus_first(&flipped, set)));
        assert!(!apart.other.iter().any(|&set| cpus_first(&cpus, set)));
        assert_eq!(apart_sets(&flipped_apart, &flipped, &[0xff, 0, 0, 0]), &flipped_apart.vcache[..]);
        let off = decide(Mode::Off, &cpus);
        assert!(!off.active && !places_title(&off));
        // Six cores on each side (7900X3D): six translators either way.
        let mut six = complex(0, 0, 6, 2, 0, Some((0, 96 * MB)));
        six.extend(complex(12, 6, 6, 2, 0, Some((1, 32 * MB))));
        assert_eq!(decide(Mode::Apart, &six).list_threads, 6);
        // Nothing to place on one complex: `apart` is off there, as `auto` is.
        let one = decide(Mode::Apart, &complex(256, 0, 8, 2, 0, Some((0, 96 * MB))));
        assert!(!one.active && !places_title(&one));
        assert_eq!(one.list_threads, 6);
    }

    #[test]
    fn the_complexes_processors_are_named() {
        let cpus = r9950x3d();
        let d = decide(Mode::Auto, &cpus);
        assert_eq!(processors_of(&cpus, &d.vcache), "0:0-15");
        assert_eq!(processors_of(&cpus, &d.other), "0:16-31");
        assert_eq!(processors_of(&cpus, &[]), "none");
        assert_eq!(processors_of(&cpus, &[256, 258, 259]), "0:0,0:2-3");
    }

    #[test]
    fn a_7900x3d_has_six_cores_on_each_side() {
        let mut cpus = complex(0, 0, 6, 2, 0, Some((0, 96 * MB)));
        cpus.extend(complex(12, 6, 6, 2, 0, Some((1, 32 * MB))));
        let d = decide(Mode::Auto, &cpus);
        assert_eq!(d.kind, Kind::SplitCache);
        assert_eq!(d.vcache.len(), 12);
        assert_eq!(d.list_threads, 6);
    }

    #[test]
    fn a_7800x3d_has_one_cache_and_nothing_is_placed() {
        let cpus = complex(256, 0, 8, 2, 0, Some((0, 96 * MB)));
        for mode in [Mode::Auto, Mode::Vcache] {
            let d = decide(mode, &cpus);
            assert_eq!(d.kind, Kind::Single);
            assert!(!d.active && !d.process_default && d.vcache.is_empty());
            // Eight cores, two left to the title.
            assert_eq!(d.list_threads, 6);
        }
    }

    #[test]
    fn a_12900k_goes_by_its_classes_and_keeps_eight_translators() {
        // Eight P-cores with two threads each, eight E-cores with one, one
        // 30 MB L3.
        let mut cpus = complex(256, 0, 8, 2, 1, Some((0, 30 * MB)));
        cpus.extend(complex(272, 8, 8, 1, 0, Some((0, 30 * MB))));
        let d = decide(Mode::Auto, &cpus);
        assert_eq!(d.kind, Kind::Hybrid);
        assert!(!d.active);
        assert_eq!((d.logical, d.physical), (24, 16));
        assert_eq!(d.list_threads, 8);
    }

    #[test]
    fn complexes_alike_and_small_processors() {
        // 9950X: two 32 MB caches.
        let mut cpus = complex(0, 0, 8, 2, 0, Some((0, 32 * MB)));
        cpus.extend(complex(16, 8, 8, 2, 0, Some((1, 32 * MB))));
        let d = decide(Mode::Auto, &cpus);
        assert_eq!(d.kind, Kind::Uniform);
        assert!(!d.active);
        assert_eq!(d.list_threads, 8);
        // Six cores (5600X): four translators; four cores: two.
        assert_eq!(decide(Mode::Auto, &complex(0, 0, 6, 2, 0, Some((0, 32 * MB)))).list_threads, 4);
        assert_eq!(decide(Mode::Auto, &complex(0, 0, 4, 2, 0, Some((0, 8 * MB)))).list_threads, 2);
        assert_eq!(decide(Mode::Auto, &complex(0, 0, 2, 1, 0, Some((0, 8 * MB)))).list_threads, 2);
        // Nothing known: as before.
        let d = decide(Mode::Auto, &[]);
        assert_eq!(d.kind, Kind::Unknown);
        assert!(!d.active);
        assert_eq!(d.list_threads, 8);
        // Caches not known for every processor: not split.
        let mut part = r9950x3d();
        part[3].cache = None;
        assert_ne!(decide(Mode::Auto, &part).kind, Kind::SplitCache);
        // A larger cache over fewer than four processors: not split.
        let mut few = complex(0, 0, 1, 2, 0, Some((0, 64 * MB)));
        few.extend(complex(2, 1, 7, 2, 0, Some((1, 32 * MB))));
        assert_eq!(decide(Mode::Auto, &few).kind, Kind::Uniform);
    }

    #[test]
    fn the_switch_and_the_roles() {
        assert_eq!(parse_mode(None), Mode::Off);
        assert_eq!(parse_mode(Some("off")), Mode::Off);
        assert_eq!(parse_mode(Some("Auto")), Mode::Auto);
        assert_eq!(parse_mode(Some("vcache")), Mode::Vcache);
        assert_eq!(parse_mode(Some(" Apart ")), Mode::Apart);
        assert_eq!(parse_mode(Some("sideways")), Mode::Off);
        assert_eq!(role_of("victory-relay"), Role::Background);
        assert_eq!(role_of("victory-submit"), Role::Frame);
        assert_eq!(role_of("victory-list"), Role::Frame);
    }

    /// This machine's topology reads, and whatever it is, a decision comes
    /// of it.
    #[test]
    fn this_machine_reads() {
        let cpus = read_topology();
        assert!(!cpus.is_empty());
        let d = decide(Mode::Auto, &cpus);
        println!("{d:?}");
        assert!((2..=8).contains(&d.list_threads));
    }
}
