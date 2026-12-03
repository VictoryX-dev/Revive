//! The title's own thread affinity (`VICTORY_TITLE_AFFINITY`): what it asks
//! with `SetThreadAffinityMask`, `SetThreadGroupAffinity`,
//! `SetThreadIdealProcessor(Ex)` and `SetProcessAffinityMask`, which
//! `victory_hle`'s `affinity` module binds to these functions (before, the
//! title's imports of them went to Windows: `imports bound` counted them as
//! `host`).
//!
//! A console title names the console's cores: a thread pinned to `1 << k`
//! asks for core k of seven or eight. Passed to Windows as they are, the same
//! numbers are logical processors: on a PC with SMT, 0-7 are the two threads
//! each of physical cores 0-3, so eight busy threads share four cores of six
//! (or eight) while the others idle. A hard affinity also wins over the CPU
//! sets our own placement selects (`crate::placement`, `crate::cores`).
//!
//! - `keep` (unset): passed to Windows as before; only counted and logged.
//! - `free`: nothing is pinned. Each call succeeds or fails as Windows would
//!   (the same checks, the same errors) and returns what Windows would (the
//!   previous mask, the previous ideal processor), and the getters
//!   (`GetThreadGroupAffinity`, `GetThreadIdealProcessorEx`,
//!   `GetProcessAffinityMask`) say what the title set; the thread itself keeps
//!   the affinity and ideal processor it had, which leaves it to our placement
//!   and the scheduler.
//! - `spread`: console core k becomes the host's physical core k (modulo
//!   their count), both its logical processors; the cores in order of
//!   efficiency class, then of last-level cache, fastest first, and the core
//!   of `VICTORY_LANE_CORE` last ([`host_cores_of`], [`spread_mask`]). The
//!   title is told what it set, as with `free`. The process's own mask is
//!   never applied (as with `free`).
//!
//! Diagnostics builds: `VICTORY_AB=<s>,VICTORY_TITLE_AFFINITY` turns it from
//! `keep` (off) to `spread` (on, with `VICTORY_TITLE_AFFINITY=spread`) or
//! `free` (on, otherwise), and the threads the title pinned are given what
//! the phase says at its start ([`reapply`]).
//!
//! The first call from each call site with each value is logged (`title
//! thread affinity: ...`), with a summary of all calls a minute (`title
//! thread affinity calls`).
//!
//! Ported from crossducking/RAZDA4A-XEN 49cd123bed (the title told the masks
//! it set while the thread keeps its own) and 4aa59e69a3 (console cores onto
//! distinct physical cores), GPL-3.0. Theirs steers `spread`'s threads by CPU
//! sets and ideal processor; here it is a hard affinity onto whole physical
//! cores, which leaves the CPU sets to our placement.

// The title's calls through its import table, with the pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, FILETIME, GetLastError, HANDLE,
    STILL_ACTIVE, SetLastError,
};
use windows_sys::Win32::System::Kernel::PROCESSOR_NUMBER;
use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;
use windows_sys::Win32::System::Threading as th;

use crate::placement::Cpu;

/// `GROUP_AFFINITY`, as the title passes it.
pub type GroupAffinity = GROUP_AFFINITY;
/// `PROCESSOR_NUMBER`, as the title passes it.
pub type ProcessorNumber = PROCESSOR_NUMBER;

const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_NOACCESS: u32 = 998;
/// `SetThreadIdealProcessor` with this only says which it is (x64's
/// `MAXIMUM_PROCESSORS`).
const MAXIMUM_PROCESSORS: u32 = 64;

/// What `VICTORY_TITLE_AFFINITY` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Keep,
    Free,
    Spread,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Keep => "keep",
            Mode::Free => "free",
            Mode::Spread => "spread",
        }
    }
}

/// `VICTORY_TITLE_AFFINITY`'s value: unset, empty, `keep`, `off` or `0` is
/// `keep`; `free` (or `1`, `ignore`) and `spread` (or `physical`); anything
/// else is `keep` (and said).
pub(crate) fn parse_mode(value: Option<&str>) -> Mode {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Mode::Keep;
    };
    let is = |word: &str| value.eq_ignore_ascii_case(word);
    if is("keep") || is("off") || is("passthrough") || value == "0" {
        Mode::Keep
    } else if is("free") || is("ignore") || value == "1" {
        Mode::Free
    } else if is("spread") || is("physical") {
        Mode::Spread
    } else {
        tracing::warn!(
            value,
            "VICTORY_TITLE_AFFINITY is keep, free or spread; taken as keep"
        );
        Mode::Keep
    }
}

/// The mode the variable asks for, read and logged once.
fn configured() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_mode(std::env::var("VICTORY_TITLE_AFFINITY").ok().as_deref());
        tracing::info!(
            "title thread affinity (VICTORY_TITLE_AFFINITY=keep|free|spread): {}, {}",
            mode.name(),
            match mode {
                Mode::Keep => "passed to Windows as the title asks",
                Mode::Free => "the title is told what it set, nothing is pinned",
                Mode::Spread => "console cores pinned onto distinct physical cores",
            }
        );
        mode
    })
}

/// The mode now (it changes by phases with `VICTORY_AB` in diagnostics
/// builds).
pub fn mode() -> Mode {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_TITLE_AFFINITY") {
        return match (on, configured()) {
            (false, _) => Mode::Keep,
            (true, Mode::Spread) => Mode::Spread,
            (true, _) => Mode::Free,
        };
    }
    configured()
}

/// One physical core of the host: its group and its logical processors there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HostCore {
    pub(crate) group: u16,
    pub(crate) mask: usize,
}

/// The physical cores of `cpus` in the order console cores map onto them:
/// the highest efficiency class first, then the largest last-level cache,
/// else as the system lists them; a core with any of the sets in `last` (the
/// submitting thread's own, `VICTORY_LANE_CORE`) at the end. `allowed(group)`:
/// the processors the process may run on in that group (the others are left
/// out, and a core with none of them).
pub(crate) fn host_cores_of(
    cpus: &[Cpu],
    allowed: impl Fn(u16) -> usize,
    last: &[u32],
) -> Vec<HostCore> {
    struct Core {
        id: u32,
        group: u16,
        mask: usize,
        class: u8,
        cache: u64,
        last: bool,
    }
    let mut cores: Vec<Core> = Vec::new();
    for cpu in cpus {
        if u32::from(cpu.number) >= usize::BITS {
            continue;
        }
        let bit = 1usize << cpu.number;
        if allowed(cpu.group) & bit == 0 {
            continue;
        }
        let cache = cpu.cache.map_or(0, |c| c.1);
        let last_set = last.contains(&cpu.set);
        match cores
            .iter_mut()
            .find(|c| c.id == cpu.core && c.group == cpu.group)
        {
            Some(core) => {
                core.mask |= bit;
                core.class = core.class.max(cpu.class);
                core.cache = core.cache.max(cache);
                core.last |= last_set;
            }
            None => cores.push(Core {
                id: cpu.core,
                group: cpu.group,
                mask: bit,
                class: cpu.class,
                cache,
                last: last_set,
            }),
        }
    }
    // A stable sort: the system's order among equals.
    cores.sort_by_key(|c| {
        (
            c.last,
            std::cmp::Reverse(c.class),
            std::cmp::Reverse(c.cache),
        )
    });
    cores
        .into_iter()
        .map(|c| HostCore {
            group: c.group,
            mask: c.mask,
        })
        .collect()
}

/// What a console `mask` (bit k: console core k) becomes on `cores`: core k
/// is `cores[k % cores.len()]`, all of its logical processors. A mask over
/// cores of several groups keeps the group of its lowest core (an affinity
/// names one group). `None` for no cores or an empty mask.
pub(crate) fn spread_mask(mask: usize, cores: &[HostCore]) -> Option<(u16, usize)> {
    if cores.is_empty() || mask == 0 {
        return None;
    }
    let core = |k: u32| &cores[k as usize % cores.len()];
    let group = core(mask.trailing_zeros()).group;
    let mapped = (0..usize::BITS)
        .filter(|&k| mask >> k & 1 != 0 && core(k).group == group)
        .fold(0, |m, k| m | core(k).mask);
    Some((group, mapped))
}

/// Console core `k` as an ideal processor: the first logical processor of
/// `cores[k % cores.len()]`, as (group, number).
pub(crate) fn spread_ideal(k: u32, cores: &[HostCore]) -> Option<(u16, u8)> {
    let core = cores.get(k as usize % cores.len().max(1))?;
    Some((core.group, core.mask.trailing_zeros() as u8))
}

/// This machine's cores for `spread`, the process's own processors only
/// (`None` under two: nothing to spread over).
fn host_cores() -> Option<Vec<HostCore>> {
    let process = real_process_mask();
    let primary = primary_group();
    let allowed = |group: u16| {
        active_mask(group)
            & if group == primary {
                process
            } else {
                usize::MAX
            }
    };
    let cores = host_cores_of(
        crate::placement::topology(),
        allowed,
        &crate::cores::lane_sets(),
    );
    (cores.len() >= 2).then_some(cores)
}

/// The processors of `group` there are, as a mask.
fn active_mask(group: u16) -> usize {
    // SAFETY: a plain query.
    let n = unsafe { th::GetActiveProcessorCount(group) };
    match n {
        0 => 0,
        n if n >= usize::BITS => usize::MAX,
        n => (1usize << n) - 1,
    }
}

/// The process's affinity in its primary group, as Windows has it.
fn real_process_mask() -> usize {
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: our own process and two outputs.
    let ok =
        unsafe { th::GetProcessAffinityMask(th::GetCurrentProcess(), &mut process, &mut system) };
    if ok != 0 && process != 0 {
        process
    } else {
        usize::MAX
    }
}

/// The process's affinity as the title would see it: what it set with
/// `SetProcessAffinityMask` (`free`, `spread`: never applied), else Windows'.
static PROCESS: AtomicUsize = AtomicUsize::new(0);

fn process_mask() -> usize {
    match PROCESS.load(Relaxed) {
        0 => real_process_mask(),
        mask => mask,
    }
}

/// The group the process's mask is about: that of the first thread to ask.
fn primary_group() -> u16 {
    static GROUP: OnceLock<u16> = OnceLock::new();
    *GROUP.get_or_init(|| {
        let mut now = GroupAffinity::default();
        // SAFETY: the calling thread's pseudo handle and an output.
        unsafe { th::GetThreadGroupAffinity(th::GetCurrentThread(), &mut now) };
        now.Group
    })
}

/// Where `group`'s processors the title may name are (`free`'s checks).
fn allowed(group: u16) -> usize {
    // SAFETY: a plain query.
    if group >= unsafe { th::GetActiveProcessorGroupCount() } {
        return 0;
    }
    active_mask(group)
        & if group == primary_group() {
            process_mask()
        } else {
            usize::MAX
        }
}

/// One of the title's threads that asked, and what it asked.
struct Thread {
    id: u32,
    /// Its creation time: a thread id comes back after its thread ends.
    created: u64,
    /// A handle of ours (to give it a phase's affinity, `VICTORY_AB`); 0: none.
    handle: usize,
    /// Its affinity and ideal processor before it asked anything: what the
    /// title is told before it set anything.
    original: GroupAffinity,
    original_ideal: ProcessorNumber,
    /// What the title set last.
    asked: Option<GroupAffinity>,
    ideal: Option<ProcessorNumber>,
    /// Whether the thread's affinity, and its ideal processor, are not its
    /// original ones now.
    pinned: bool,
    ideal_set: bool,
}

static THREADS: Mutex<Vec<Thread>> = Mutex::new(Vec::new());
/// Threads that asked, since the start.
static THREADS_SEEN: AtomicU64 = AtomicU64::new(0);

fn threads() -> MutexGuard<'static, Vec<Thread>> {
    THREADS.lock().unwrap_or_else(|e| e.into_inner())
}

fn created_of(thread: HANDLE) -> u64 {
    let mut times = [FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    }; 4];
    let [created, ended, kernel, user] = &mut times;
    // SAFETY: a thread handle and four outputs.
    unsafe { th::GetThreadTimes(thread, created, ended, kernel, user) };
    u64::from(times[0].dwHighDateTime) << 32 | u64::from(times[0].dwLowDateTime)
}

/// A handle of ours to the title's thread, 0 if none.
fn duplicate(thread: HANDLE) -> usize {
    let mut ours: HANDLE = std::ptr::null_mut();
    // SAFETY: our own process; the title's thread handle.
    let ok = unsafe {
        let me = th::GetCurrentProcess();
        DuplicateHandle(
            me,
            thread,
            me,
            &mut ours,
            th::THREAD_SET_INFORMATION | th::THREAD_QUERY_INFORMATION,
            0,
            0,
        ) != 0
            || DuplicateHandle(me, thread, me, &mut ours, 0, 0, DUPLICATE_SAME_ACCESS) != 0
    };
    if ok { ours as usize } else { 0 }
}

/// Lets go of the threads that ended once there are many.
fn prune(threads: &mut Vec<Thread>) {
    if threads.len() < 256 {
        return;
    }
    threads.retain(|t| {
        let mut code = 0u32;
        // SAFETY: a handle of ours.
        let ended = t.handle != 0
            && unsafe { th::GetExitCodeThread(t.handle as HANDLE, &mut code) } != 0
            && code != STILL_ACTIVE as u32;
        if ended {
            // SAFETY: as above, closed once.
            unsafe { CloseHandle(t.handle as HANDLE) };
        }
        !ended
    });
    // Handles we could not have: the oldest go.
    if threads.len() >= 4096 {
        for t in threads.drain(..1024) {
            if t.handle != 0 {
                // SAFETY: a handle of ours, closed once.
                unsafe { CloseHandle(t.handle as HANDLE) };
            }
        }
    }
}

/// `f` on the record of `thread`, made at its first call with what Windows
/// has for it now. `Err` with Windows' error when the handle is not one it
/// takes (what the call would have failed with).
fn with_thread<R>(thread: HANDLE, f: impl FnOnce(&mut Thread) -> R) -> Result<R, u32> {
    let mut now = GroupAffinity::default();
    // SAFETY: the title's thread handle and an output.
    if unsafe { th::GetThreadGroupAffinity(thread, &mut now) } == 0 {
        // SAFETY: plain.
        return Err(unsafe { GetLastError() });
    }
    // SAFETY: as above.
    let id = unsafe { th::GetThreadId(thread) };
    let created = created_of(thread);
    let mut threads = threads();
    if let Some(t) = threads
        .iter_mut()
        .find(|t| t.id == id && t.created == created)
    {
        return Ok(f(t));
    }
    prune(&mut threads);
    let mut ideal = ProcessorNumber {
        Group: now.Group,
        Number: 0,
        Reserved: 0,
    };
    // SAFETY: as above.
    unsafe { th::GetThreadIdealProcessorEx(thread, &mut ideal) };
    THREADS_SEEN.fetch_add(1, Relaxed);
    threads.push(Thread {
        id,
        created,
        handle: duplicate(thread),
        original: now,
        original_ideal: ideal,
        asked: None,
        ideal: None,
        pinned: false,
        ideal_set: false,
    });
    let last = threads.len() - 1;
    Ok(f(&mut threads[last]))
}

/// `f` on the record of `thread` if it has one (no record is made).
fn find_thread<R>(thread: HANDLE, f: impl FnOnce(&Thread) -> Option<R>) -> Option<R> {
    // SAFETY: the title's thread handle.
    let id = unsafe { th::GetThreadId(thread) };
    if id == 0 {
        return None;
    }
    let created = created_of(thread);
    threads()
        .iter()
        .find(|t| t.id == id && t.created == created)
        .and_then(f)
}

/// After an affinity the title set (`free`, `spread`): an ideal processor
/// outside it moves into it, as Windows moves it ([`moved_ideal`]).
fn follow_ideal(t: &mut Thread) {
    let Some(affinity) = t.asked else {
        return;
    };
    let ideal = t.ideal.unwrap_or(t.original_ideal);
    let number = u32::from(ideal.Number);
    if ideal.Group != affinity.Group || number >= usize::BITS || affinity.Mask >> number & 1 == 0 {
        t.ideal = Some(ProcessorNumber {
            Group: affinity.Group,
            Number: moved_ideal(number, affinity.Mask),
            Reserved: 0,
        });
    }
}

/// Where an ideal processor `ideal` outside a new affinity `mask` goes: the
/// (ideal modulo its count)-th processor of the mask. Windows moves it into
/// the mask too, but where depends on the scheduler's own rotation (measured
/// on Windows 11: 4 under 0xc became 3, 5 became 2, 11 under 0xa80 stayed
/// out of order); only "inside the mask" can be relied on.
pub(crate) fn moved_ideal(ideal: u32, mask: usize) -> u8 {
    let nth = ideal % mask.count_ones().max(1);
    (0..usize::BITS)
        .filter(|&p| mask >> p & 1 != 0)
        .nth(nth as usize)
        .unwrap_or(0) as u8
}

fn group_affinity(group: u16, mask: usize) -> GroupAffinity {
    GroupAffinity {
        Mask: mask,
        Group: group,
        Reserved: [0; 3],
    }
}

/// Gives `thread` (the title's handle, or ours) what `mode` makes of what
/// the title set: its own (`keep`), its original (`free`), mapped
/// (`spread`; with no cores to spread over, as `free`). Whether Windows took
/// it (its error is the last error if not).
fn apply(
    t: &mut Thread,
    thread: HANDLE,
    mode: Mode,
    cores: Option<&[HostCore]>,
    part: Part,
) -> bool {
    let mut ok = true;
    let null = std::ptr::null_mut();
    if part != Part::Ideal {
        let affinity = match mode {
            Mode::Keep => t.asked,
            Mode::Free => None,
            Mode::Spread => t
                .asked
                .and_then(|a| spread_mask(a.Mask, cores?))
                .map(|(g, m)| group_affinity(g, m)),
        };
        match affinity {
            Some(a) => {
                // SAFETY: a thread handle and the affinity to give it.
                ok = unsafe { th::SetThreadGroupAffinity(thread, &a, null) } != 0;
                t.pinned |= ok;
            }
            None if t.pinned => {
                // SAFETY: as above.
                unsafe { th::SetThreadGroupAffinity(thread, &t.original, null) };
                t.pinned = false;
            }
            None => {}
        }
    }
    if part == Part::Affinity {
        return ok;
    }
    let ideal = match mode {
        Mode::Keep => t.ideal,
        Mode::Free => None,
        Mode::Spread => t
            .ideal
            .and_then(|i| spread_ideal(u32::from(i.Number), cores?))
            .map(|(g, n)| ProcessorNumber {
                Group: g,
                Number: n,
                Reserved: 0,
            }),
    };
    match ideal {
        Some(i) => {
            // SAFETY: a thread handle and the processor to prefer.
            let set =
                unsafe { th::SetThreadIdealProcessorEx(thread, &i, std::ptr::null_mut()) } != 0;
            t.ideal_set |= set;
            ok &= set;
        }
        None if t.ideal_set => {
            // SAFETY: as above.
            unsafe {
                th::SetThreadIdealProcessorEx(thread, &t.original_ideal, std::ptr::null_mut())
            };
            t.ideal_set = false;
        }
        None => {}
    }
    ok
}

/// What [`apply`] gives a thread.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Affinity,
    Ideal,
    /// Both (`reapply`).
    #[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
    Both,
}

/// The calls, for counts and logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    ThreadAffinityMask,
    ThreadGroupAffinity,
    ThreadIdealProcessor,
    ThreadIdealProcessorEx,
    ProcessAffinityMask,
}

impl Call {
    fn name(self) -> &'static str {
        match self {
            Call::ThreadAffinityMask => "SetThreadAffinityMask",
            Call::ThreadGroupAffinity => "SetThreadGroupAffinity",
            Call::ThreadIdealProcessor => "SetThreadIdealProcessor",
            Call::ThreadIdealProcessorEx => "SetThreadIdealProcessorEx",
            Call::ProcessAffinityMask => "SetProcessAffinityMask",
        }
    }
}

/// Where a call came from: the return address into the title, and how to
/// name it (`module+rva`).
#[derive(Clone, Copy)]
pub struct Site {
    pub address: usize,
    pub locate: fn(usize) -> String,
}

static CALLS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// Masks of one console core, of several.
static ONE_CORE: AtomicU64 = AtomicU64::new(0);
static SEVERAL: AtomicU64 = AtomicU64::new(0);
/// Getters answered with what the title set.
static TOLD: AtomicU64 = AtomicU64::new(0);
static CHANGED: AtomicBool = AtomicBool::new(false);
/// Call sites with values logged, and those past the most there is room for.
static SITES: Mutex<Vec<(Call, usize, u64)>> = Mutex::new(Vec::new());
static UNSAID: AtomicU64 = AtomicU64::new(0);

/// Counts a call and logs its first one from `site` with `value`:
/// `outcome` says what was asked and what came of it.
fn note(
    call: Call,
    site: Site,
    value: u64,
    mode: Mode,
    thread: u32,
    outcome: impl FnOnce() -> String,
) {
    CALLS[call as usize].fetch_add(1, Relaxed);
    CHANGED.store(true, Relaxed);
    {
        let mut sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
        if sites.contains(&(call, site.address, value)) {
            return;
        }
        if sites.len() >= 1024 {
            UNSAID.fetch_add(1, Relaxed);
            return;
        }
        sites.push((call, site.address, value));
    }
    tracing::info!(
        call = call.name(),
        site = %(site.locate)(site.address),
        thread,
        mode = mode.name(),
        "title thread affinity: {} (VICTORY_TITLE_AFFINITY)",
        outcome()
    );
}

/// The processors the title's threads were pinned to so far, a mask per
/// processor group (the first four), with `keep` (where its masks are what
/// Windows applies): for `VICTORY_CPU_PLACEMENT=apart`
/// (`crate::placement::apart_sets`).
static PINNED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The title pinned a thread to `mask` of `group` ([`PINNED`]).
fn note_pinned(group: u16, mask: usize) {
    if let Some(pinned) = PINNED.get(usize::from(group)) {
        pinned.fetch_or(mask as u64, Relaxed);
    }
}

/// [`PINNED`] now.
pub(crate) fn pinned() -> [u64; 4] {
    PINNED.each_ref().map(|p| p.load(Relaxed))
}

/// Counts a mask the title asked for, by how many console cores it names.
fn count_mask(mask: usize) {
    match mask.count_ones() {
        0 => {}
        1 => _ = ONE_CORE.fetch_add(1, Relaxed),
        _ => _ = SEVERAL.fetch_add(1, Relaxed),
    }
}

/// Sets the last error and returns `value`, once all else is done (a log
/// line may change the last error).
fn failed<T>(error: u32, value: T) -> T {
    REFUSED.fetch_add(1, Relaxed);
    // SAFETY: plain.
    unsafe { SetLastError(error) };
    value
}

fn last_error() -> u32 {
    // SAFETY: plain.
    unsafe { GetLastError() }
}

fn thread_id(thread: HANDLE) -> u32 {
    // SAFETY: the title's thread handle.
    unsafe { th::GetThreadId(thread) }
}

/// What the title is told of an affinity mask, and what it got.
fn affinity_outcome(
    asked: GroupAffinity,
    result: &Result<(usize, Option<GroupAffinity>), u32>,
    mode: Mode,
) -> String {
    let asked = format!("asked {:#x} (group {})", asked.Mask, asked.Group);
    match result {
        Err(error) => format!("{asked}: refused, error {error}"),
        Ok((previous, applied)) => {
            let applied = match (mode, applied) {
                (Mode::Keep, _) => "passed to Windows".to_string(),
                (_, Some(a)) => format!("pinned to {:#x} (group {})", a.Mask, a.Group),
                (_, None) => "not pinned".to_string(),
            };
            format!("{asked}, {applied}; told the previous {previous:#x}")
        }
    }
}

/// `SetThreadAffinityMask`: the previous mask, or 0 (with the last error).
pub fn set_thread_affinity_mask(thread: HANDLE, mask: usize, site: Site) -> usize {
    set_thread_affinity_mask_as(mode(), thread, mask, site)
}

fn set_thread_affinity_mask_as(mode: Mode, thread: HANDLE, mask: usize, site: Site) -> usize {
    count_mask(mask);
    if mode == Mode::Keep {
        let _ = with_thread(thread, |_| ());
        // SAFETY: the title's own arguments, to the call it made.
        let previous = unsafe { th::SetThreadAffinityMask(thread, mask) };
        let error = last_error();
        let result = if previous != 0 {
            let _ = with_thread(thread, |t| {
                let group = t.asked.unwrap_or(t.original).Group;
                t.asked = Some(group_affinity(group, mask));
                t.pinned = true;
                note_pinned(group, mask);
            });
            Ok((previous, None))
        } else {
            Err(error)
        };
        note(
            Call::ThreadAffinityMask,
            site,
            mask as u64,
            mode,
            thread_id(thread),
            || affinity_outcome(group_affinity(0, mask), &result, mode),
        );
        return if result.is_ok() {
            previous
        } else {
            failed(error, 0)
        };
    }
    let cores = if mode == Mode::Spread {
        host_cores()
    } else {
        None
    };
    let mut asked = group_affinity(0, mask);
    let result = with_thread(thread, |t| {
        let current = t.asked.unwrap_or(t.original);
        asked.Group = current.Group;
        // Windows: no processor, or one the process may not run on.
        if mask == 0 || (mode == Mode::Free && mask & !allowed(current.Group) != 0) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let before = t.asked.replace(asked);
        if !apply(t, thread, mode, cores.as_deref(), Part::Affinity) {
            t.asked = before;
            return Err(last_error());
        }
        follow_ideal(t);
        let applied = cores
            .as_deref()
            .and_then(|c| spread_mask(mask, c))
            .map(|(g, m)| group_affinity(g, m));
        Ok((current.Mask, applied))
    })
    .and_then(|r| r);
    note(
        Call::ThreadAffinityMask,
        site,
        mask as u64,
        mode,
        thread_id(thread),
        || affinity_outcome(asked, &result, mode),
    );
    match result {
        Ok((previous, _)) => previous,
        Err(error) => failed(error, 0),
    }
}

/// `SetThreadGroupAffinity`: TRUE, the previous affinity in `previous` (if
/// given), or FALSE (with the last error).
pub fn set_thread_group_affinity(
    thread: HANDLE,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
    site: Site,
) -> i32 {
    set_thread_group_affinity_as(mode(), thread, affinity, previous, site)
}

fn set_thread_group_affinity_as(
    mode: Mode,
    thread: HANDLE,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
    site: Site,
) -> i32 {
    if affinity.is_null() {
        if mode == Mode::Keep {
            // SAFETY: the title's own arguments (Windows says what it says).
            return unsafe { th::SetThreadGroupAffinity(thread, affinity, previous) };
        }
        return failed(ERROR_NOACCESS, 0);
    }
    // SAFETY: the title passes its `GROUP_AFFINITY`.
    let asked = unsafe { affinity.read_unaligned() };
    count_mask(asked.Mask);
    if mode == Mode::Keep {
        let _ = with_thread(thread, |_| ());
        // SAFETY: the title's own arguments, to the call it made.
        let ok = unsafe { th::SetThreadGroupAffinity(thread, affinity, previous) };
        let error = last_error();
        let result = if ok != 0 {
            let _ = with_thread(thread, |t| {
                t.asked = Some(asked);
                t.pinned = true;
            });
            note_pinned(asked.Group, asked.Mask);
            // SAFETY: Windows wrote it, if asked to.
            Ok((
                if previous.is_null() {
                    0
                } else {
                    unsafe { previous.read_unaligned() }.Mask
                },
                None,
            ))
        } else {
            Err(error)
        };
        note(
            Call::ThreadGroupAffinity,
            site,
            asked.Mask as u64 | u64::from(asked.Group) << 48,
            mode,
            thread_id(thread),
            || affinity_outcome(asked, &result, mode),
        );
        return if ok != 0 { ok } else { failed(error, 0) };
    }
    let cores = if mode == Mode::Spread {
        host_cores()
    } else {
        None
    };
    let result = with_thread(thread, |t| {
        let current = t.asked.unwrap_or(t.original);
        // Windows: reserved words set, no processor, a group there is not,
        // or processors the process may not run on.
        // SAFETY: a plain query.
        let groups = unsafe { th::GetActiveProcessorGroupCount() };
        let bad = asked.Reserved != [0; 3]
            || asked.Mask == 0
            || asked.Group >= groups
            || (mode == Mode::Free && asked.Mask & !allowed(asked.Group) != 0);
        if bad {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let before = t.asked.replace(asked);
        if !apply(t, thread, mode, cores.as_deref(), Part::Affinity) {
            t.asked = before;
            return Err(last_error());
        }
        follow_ideal(t);
        let applied = cores
            .as_deref()
            .and_then(|c| spread_mask(asked.Mask, c))
            .map(|(g, m)| group_affinity(g, m));
        Ok((current, applied))
    })
    .and_then(|r| r);
    let told = result
        .as_ref()
        .map(|(current, applied)| (current.Mask, *applied))
        .map_err(|e| *e);
    note(
        Call::ThreadGroupAffinity,
        site,
        asked.Mask as u64 | u64::from(asked.Group) << 48,
        mode,
        thread_id(thread),
        || affinity_outcome(asked, &told, mode),
    );
    match result {
        Ok((current, _)) => {
            if !previous.is_null() {
                // SAFETY: the title's output.
                unsafe { previous.write_unaligned(current) };
            }
            1
        }
        Err(error) => failed(error, 0),
    }
}

/// `GetThreadGroupAffinity`: what the title set, in `free` and `spread`.
pub fn get_thread_group_affinity(thread: HANDLE, affinity: *mut GroupAffinity) -> i32 {
    get_thread_group_affinity_as(mode(), thread, affinity)
}

fn get_thread_group_affinity_as(mode: Mode, thread: HANDLE, affinity: *mut GroupAffinity) -> i32 {
    if mode != Mode::Keep
        && !affinity.is_null()
        && let Some(asked) = find_thread(thread, |t| t.asked)
    {
        TOLD.fetch_add(1, Relaxed);
        // SAFETY: the title's output.
        unsafe { affinity.write_unaligned(asked) };
        return 1;
    }
    // SAFETY: the title's own arguments, to the call it made.
    unsafe { th::GetThreadGroupAffinity(thread, affinity) }
}

fn ideal_outcome(
    asked: ProcessorNumber,
    result: &Result<(u8, Option<(u16, u8)>), u32>,
    mode: Mode,
) -> String {
    let asked = format!("asked processor {} (group {})", asked.Number, asked.Group);
    match result {
        Err(error) => format!("{asked}: refused, error {error}"),
        Ok((previous, applied)) => {
            let applied = match (mode, applied) {
                (Mode::Keep, _) => "passed to Windows".to_string(),
                (_, Some((g, n))) => format!("ideal processor {n} (group {g})"),
                (_, None) => "not set".to_string(),
            };
            format!("{asked}, {applied}; told the previous {previous}")
        }
    }
}

/// Sets the title's ideal processor in `free` and `spread` and says the
/// previous one; `query`: only says it. `ex`: `SetThreadIdealProcessorEx`.
///
/// As Windows does (measured): `SetThreadIdealProcessor` with a processor
/// the group does not have (up to 63), or one outside the thread's affinity,
/// succeeds and changes nothing; `SetThreadIdealProcessorEx` refuses the
/// former (`ERROR_INVALID_PARAMETER`, as for reserved bytes or a group there
/// is not). `spread`: any of the console's 64 is taken.
fn set_ideal(
    thread: HANDLE,
    mode: Mode,
    asked: ProcessorNumber,
    query: bool,
    ex: bool,
) -> Result<(ProcessorNumber, Option<(u16, u8)>), u32> {
    let cores = if mode == Mode::Spread && !query {
        host_cores()
    } else {
        None
    };
    with_thread(thread, |t| {
        let current = t.ideal.unwrap_or(t.original_ideal);
        if query {
            return Ok((current, None));
        }
        let number = u32::from(asked.Number);
        let exists = number < usize::BITS && active_mask(asked.Group) >> number & 1 != 0;
        let bad = asked.Reserved != 0
            || match mode {
                Mode::Spread => number >= MAXIMUM_PROCESSORS,
                _ => ex && !exists,
            };
        if bad {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let affinity = t.asked.unwrap_or(t.original);
        let inside = affinity.Group == asked.Group
            && number < usize::BITS
            && affinity.Mask >> number & 1 != 0;
        if mode == Mode::Free && !(exists && inside) {
            return Ok((current, None));
        }
        let before = t.ideal.replace(asked);
        if !apply(t, thread, mode, cores.as_deref(), Part::Ideal) {
            t.ideal = before;
            return Err(last_error());
        }
        Ok((
            current,
            cores
                .as_deref()
                .and_then(|c| spread_ideal(u32::from(asked.Number), c)),
        ))
    })
    .and_then(|r| r)
}

/// `SetThreadIdealProcessor`: the previous ideal processor, or `u32::MAX`
/// (with the last error). `MAXIMUM_PROCESSORS` only says which it is.
pub fn set_thread_ideal_processor(thread: HANDLE, ideal: u32, site: Site) -> u32 {
    set_thread_ideal_processor_as(mode(), thread, ideal, site)
}

fn set_thread_ideal_processor_as(mode: Mode, thread: HANDLE, ideal: u32, site: Site) -> u32 {
    let query = ideal == MAXIMUM_PROCESSORS;
    if mode == Mode::Keep {
        if !query {
            let _ = with_thread(thread, |_| ());
        }
        // SAFETY: the title's own arguments, to the call it made.
        let previous = unsafe { th::SetThreadIdealProcessor(thread, ideal) };
        let error = last_error();
        if query {
            return if previous == u32::MAX {
                failed(error, previous)
            } else {
                previous
            };
        }
        let result = if previous != u32::MAX {
            let _ = with_thread(thread, |t| {
                let group = t.asked.unwrap_or(t.original).Group;
                t.ideal = Some(ProcessorNumber {
                    Group: group,
                    Number: ideal as u8,
                    Reserved: 0,
                });
                t.ideal_set = true;
            });
            Ok((previous as u8, None))
        } else {
            Err(error)
        };
        let asked = ProcessorNumber {
            Group: 0,
            Number: ideal as u8,
            Reserved: 0,
        };
        note(
            Call::ThreadIdealProcessor,
            site,
            u64::from(ideal),
            mode,
            thread_id(thread),
            || ideal_outcome(asked, &result, mode),
        );
        return if result.is_ok() {
            previous
        } else {
            failed(error, u32::MAX)
        };
    }
    if ideal > MAXIMUM_PROCESSORS {
        note(
            Call::ThreadIdealProcessor,
            site,
            u64::from(ideal),
            mode,
            thread_id(thread),
            || format!("asked processor {ideal}: refused, error {ERROR_INVALID_PARAMETER}"),
        );
        return failed(ERROR_INVALID_PARAMETER, u32::MAX);
    }
    // The thread's group, for the processor's number.
    let group =
        find_thread(thread, |t| Some(t.asked.unwrap_or(t.original).Group)).unwrap_or_else(|| {
            let mut now = GroupAffinity::default();
            // SAFETY: the title's thread handle and an output.
            unsafe { th::GetThreadGroupAffinity(thread, &mut now) };
            now.Group
        });
    let asked = ProcessorNumber {
        Group: group,
        Number: ideal as u8,
        Reserved: 0,
    };
    let result = set_ideal(thread, mode, asked, query, false);
    if query {
        return match result {
            Ok((current, _)) => u32::from(current.Number),
            Err(error) => failed(error, u32::MAX),
        };
    }
    let told = result.as_ref().map(|(p, a)| (p.Number, *a)).map_err(|e| *e);
    note(
        Call::ThreadIdealProcessor,
        site,
        u64::from(ideal),
        mode,
        thread_id(thread),
        || ideal_outcome(asked, &told, mode),
    );
    match result {
        Ok((previous, _)) => u32::from(previous.Number),
        Err(error) => failed(error, u32::MAX),
    }
}

/// `SetThreadIdealProcessorEx`: TRUE, the previous one in `previous` (if
/// given), or FALSE (with the last error).
pub fn set_thread_ideal_processor_ex(
    thread: HANDLE,
    ideal: *const ProcessorNumber,
    previous: *mut ProcessorNumber,
    site: Site,
) -> i32 {
    set_thread_ideal_processor_ex_as(mode(), thread, ideal, previous, site)
}

fn set_thread_ideal_processor_ex_as(
    mode: Mode,
    thread: HANDLE,
    ideal: *const ProcessorNumber,
    previous: *mut ProcessorNumber,
    site: Site,
) -> i32 {
    if ideal.is_null() {
        if mode == Mode::Keep {
            // SAFETY: the title's own arguments (Windows says what it says).
            return unsafe { th::SetThreadIdealProcessorEx(thread, ideal, previous) };
        }
        return failed(ERROR_NOACCESS, 0);
    }
    // SAFETY: the title passes its `PROCESSOR_NUMBER`.
    let asked = unsafe { ideal.read_unaligned() };
    let value = u64::from(asked.Number) | u64::from(asked.Group) << 48;
    if mode == Mode::Keep {
        let _ = with_thread(thread, |_| ());
        // SAFETY: the title's own arguments, to the call it made.
        let ok = unsafe { th::SetThreadIdealProcessorEx(thread, ideal, previous) };
        let error = last_error();
        let result = if ok != 0 {
            let _ = with_thread(thread, |t| {
                t.ideal = Some(asked);
                t.ideal_set = true;
            });
            // SAFETY: Windows wrote it, if asked to.
            Ok((
                if previous.is_null() {
                    0
                } else {
                    unsafe { previous.read_unaligned() }.Number
                },
                None,
            ))
        } else {
            Err(error)
        };
        note(
            Call::ThreadIdealProcessorEx,
            site,
            value,
            mode,
            thread_id(thread),
            || ideal_outcome(asked, &result, mode),
        );
        return if ok != 0 { ok } else { failed(error, 0) };
    }
    let result = set_ideal(thread, mode, asked, false, true);
    let told = result.as_ref().map(|(p, a)| (p.Number, *a)).map_err(|e| *e);
    note(
        Call::ThreadIdealProcessorEx,
        site,
        value,
        mode,
        thread_id(thread),
        || ideal_outcome(asked, &told, mode),
    );
    match result {
        Ok((current, _)) => {
            if !previous.is_null() {
                // SAFETY: the title's output.
                unsafe { previous.write_unaligned(current) };
            }
            1
        }
        Err(error) => failed(error, 0),
    }
}

/// `GetThreadIdealProcessorEx`: what the title set, in `free` and `spread`.
pub fn get_thread_ideal_processor_ex(thread: HANDLE, ideal: *mut ProcessorNumber) -> i32 {
    get_thread_ideal_processor_ex_as(mode(), thread, ideal)
}

fn get_thread_ideal_processor_ex_as(
    mode: Mode,
    thread: HANDLE,
    ideal: *mut ProcessorNumber,
) -> i32 {
    if mode != Mode::Keep
        && !ideal.is_null()
        && let Some(asked) = find_thread(thread, |t| t.ideal)
    {
        TOLD.fetch_add(1, Relaxed);
        // SAFETY: the title's output.
        unsafe { ideal.write_unaligned(asked) };
        return 1;
    }
    // SAFETY: the title's own arguments, to the call it made.
    unsafe { th::GetThreadIdealProcessorEx(thread, ideal) }
}

fn is_this_process(process: HANDLE) -> bool {
    // SAFETY: plain queries.
    process as isize == -1 || unsafe { th::GetProcessId(process) == th::GetCurrentProcessId() }
}

/// `SetProcessAffinityMask`: in `free` and `spread` our own process's is
/// kept for what the title is told, never applied.
pub fn set_process_affinity_mask(process: HANDLE, mask: usize, site: Site) -> i32 {
    set_process_affinity_mask_as(mode(), process, mask, site)
}

fn set_process_affinity_mask_as(mode: Mode, process: HANDLE, mask: usize, site: Site) -> i32 {
    if mode == Mode::Keep || !is_this_process(process) {
        // SAFETY: the title's own arguments, to the call it made.
        let ok = unsafe { th::SetProcessAffinityMask(process, mask) };
        let error = last_error();
        note(
            Call::ProcessAffinityMask,
            site,
            mask as u64,
            mode,
            0,
            || {
                format!(
                    "asked {mask:#x} for the process, passed to Windows: {}",
                    if ok != 0 {
                        "done".to_string()
                    } else {
                        format!("refused, error {error}")
                    }
                )
            },
        );
        return if ok != 0 { ok } else { failed(error, 0) };
    }
    let (mut ours, mut system) = (0usize, 0usize);
    // SAFETY: our own process and two outputs.
    unsafe { th::GetProcessAffinityMask(process, &mut ours, &mut system) };
    // Windows: no processor, or one the system does not have.
    let ok = mask != 0 && mask & !system == 0;
    note(
        Call::ProcessAffinityMask,
        site,
        mask as u64,
        mode,
        0,
        || {
            format!(
                "asked {mask:#x} for the process, {}",
                if ok {
                    "not applied"
                } else {
                    "refused, error 87"
                }
            )
        },
    );
    if !ok {
        return failed(ERROR_INVALID_PARAMETER, 0);
    }
    PROCESS.store(mask, Relaxed);
    1
}

/// `GetProcessAffinityMask`: in `free` and `spread`, the process's mask the
/// title set (if it set one).
pub fn get_process_affinity_mask(process: HANDLE, mask: *mut usize, system: *mut usize) -> i32 {
    // SAFETY: the title's own arguments, to the call it made.
    let ok = unsafe { th::GetProcessAffinityMask(process, mask, system) };
    let set = PROCESS.load(Relaxed);
    if ok != 0 && set != 0 && mode() != Mode::Keep && !mask.is_null() && is_this_process(process) {
        TOLD.fetch_add(1, Relaxed);
        // SAFETY: the title's output, which Windows just wrote.
        unsafe { mask.write_unaligned(set) };
    }
    ok
}

/// Diagnostics (`VICTORY_AB`): gives the threads the title pinned what the
/// phase that begins says.
#[cfg(feature = "diagnostics")]
pub(crate) fn reapply() {
    let mode = mode();
    let cores = if mode == Mode::Spread {
        host_cores()
    } else {
        None
    };
    let mut n = 0;
    for t in threads().iter_mut().filter(|t| t.handle != 0) {
        if t.asked.is_some() || t.ideal.is_some() {
            apply(t, t.handle as HANDLE, mode, cores.as_deref(), Part::Both);
            n += 1;
        }
    }
    tracing::info!(
        threads = n,
        mode = mode.name(),
        "title thread affinity: the title's threads as VICTORY_TITLE_AFFINITY says in this phase (VICTORY_AB)"
    );
}

/// Once a second (`crate::host::sweep`): a line a minute of what the title
/// asked, the first one whatever it is (none: the title pins nothing), then
/// only when there was something new.
pub(crate) fn tick() {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static SAID: AtomicBool = AtomicBool::new(false);
    let now = crate::host::now_ms();
    let next = NEXT.load(Relaxed);
    if next == 0 {
        NEXT.store(now + 60_000, Relaxed);
        return;
    }
    if now < next
        || NEXT
            .compare_exchange(next, now + 60_000, Relaxed, Relaxed)
            .is_err()
    {
        return;
    }
    let first = !SAID.swap(true, Relaxed);
    if !CHANGED.swap(false, Relaxed) && !first {
        return;
    }
    let calls: Vec<u64> = CALLS.iter().map(|c| c.load(Relaxed)).collect();
    let sites = SITES.lock().unwrap_or_else(|e| e.into_inner()).len();
    tracing::info!(
        "title thread affinity calls (VICTORY_TITLE_AFFINITY={}) since the start: SetThreadAffinityMask {}, SetThreadGroupAffinity {}, \
         SetThreadIdealProcessor {}, SetThreadIdealProcessorEx {}, SetProcessAffinityMask {}; {} threads, {} call sites with values ({} more not logged); \
         masks of one console core {}, of several {}; refused {}; reads told what the title set {}",
        mode().name(),
        calls[0],
        calls[1],
        calls[2],
        calls[3],
        calls[4],
        THREADS_SEEN.load(Relaxed),
        sites,
        UNSAID.load(Relaxed),
        ONE_CORE.load(Relaxed),
        SEVERAL.load(Relaxed),
        REFUSED.load(Relaxed),
        TOLD.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    /// `cores` cores of `smt` logical processors each from processor `first`
    /// (set ids from 256 + `first`), the cores numbered from `core`, of
    /// `class`, under a cache of `cache` bytes.
    fn cpus(first: u8, core: u32, cores: u32, smt: u32, class: u8, cache: u64) -> Vec<Cpu> {
        (0..cores * smt)
            .map(|i| Cpu {
                set: 256 + u32::from(first) + i,
                core: core + i / smt,
                class,
                cache: Some((core, cache)),
                group: 0,
                number: first + i as u8,
            })
            .collect()
    }

    fn all(_: u16) -> usize {
        usize::MAX
    }

    /// Single-bit console masks 0..8 on `cores`.
    fn each_core(cores: &[HostCore]) -> Vec<usize> {
        (0..8)
            .map(|k| spread_mask(1 << k, cores).unwrap().1)
            .collect()
    }

    #[test]
    fn the_switch() {
        assert_eq!(parse_mode(None), Mode::Keep);
        assert_eq!(parse_mode(Some(" ")), Mode::Keep);
        assert_eq!(parse_mode(Some("keep")), Mode::Keep);
        assert_eq!(parse_mode(Some("0")), Mode::Keep);
        assert_eq!(parse_mode(Some("FREE")), Mode::Free);
        assert_eq!(parse_mode(Some("ignore")), Mode::Free);
        assert_eq!(parse_mode(Some("spread")), Mode::Spread);
        assert_eq!(parse_mode(Some("physical")), Mode::Spread);
        assert_eq!(parse_mode(Some("sideways")), Mode::Keep);
    }

    /// A 5600X (six cores, two threads each): console cores 0-7 were
    /// processors 0-7, four physical cores; now each is a core of its own,
    /// and 6 and 7 come round to cores 0 and 1.
    #[test]
    fn six_cores_with_smt_get_a_console_core_each() {
        let cores = host_cores_of(&cpus(0, 0, 6, 2, 0, 32 * MB), all, &[]);
        assert_eq!(cores.len(), 6);
        assert_eq!(
            each_core(&cores),
            [0x3, 0xc, 0x30, 0xc0, 0x300, 0xc00, 0x3, 0xc]
        );
        // All eight: every core; the first four console cores: four cores.
        assert_eq!(spread_mask(0xff, &cores), Some((0, 0xfff)));
        assert_eq!(spread_mask(0x0f, &cores), Some((0, 0xff)));
        assert_eq!(spread_mask(0b1010_0000, &cores), Some((0, 0xc00 | 0xc)));
        assert_eq!(spread_mask(0, &cores), None);
        assert_eq!(spread_mask(1, &[]), None);
        // Ideal processors: the first thread of the core.
        let ideals: Vec<u8> = (0..8).map(|k| spread_ideal(k, &cores).unwrap().1).collect();
        assert_eq!(ideals, [0, 2, 4, 6, 8, 10, 0, 2]);
        assert_eq!(spread_ideal(0, &[]), None);
    }

    /// Eight cores with SMT (7800X3D): seven console cores on seven cores.
    /// Without SMT: one processor a core, as asked.
    #[test]
    fn eight_cores_and_no_smt() {
        let cores = host_cores_of(&cpus(0, 0, 8, 2, 0, 96 * MB), all, &[]);
        assert_eq!(
            each_core(&cores),
            [0x3, 0xc, 0x30, 0xc0, 0x300, 0xc00, 0x3000, 0xc000]
        );
        let cores = host_cores_of(&cpus(0, 0, 6, 1, 0, 32 * MB), all, &[]);
        assert_eq!(
            each_core(&cores),
            [0x1, 0x2, 0x4, 0x8, 0x10, 0x20, 0x1, 0x2]
        );
    }

    /// A 12900K lists its P-cores (two threads, class 1) before its E-cores;
    /// were they after, they still come first.
    #[test]
    fn the_fastest_class_comes_first() {
        let mut topology = cpus(0, 0, 8, 1, 0, 30 * MB);
        topology.extend(cpus(8, 8, 8, 2, 1, 30 * MB));
        let cores = host_cores_of(&topology, all, &[]);
        assert_eq!(cores.len(), 16);
        assert_eq!(
            each_core(&cores),
            [
                0x300, 0xc00, 0x3000, 0xc000, 0x3_0000, 0xc_0000, 0x30_0000, 0xc0_0000
            ]
        );
        // Console cores past the P-cores' count go on to the E-cores.
        assert_eq!(spread_mask(1 << 8, &cores), Some((0, 0x1)));
    }

    /// A 9950X3D with the stacked cache on its second complex: that one
    /// first. The core the submitting thread has to itself, and processors
    /// the process may not run on, last and left out.
    #[test]
    fn the_larger_cache_first_and_the_lane_core_last() {
        let mut topology = cpus(0, 0, 8, 2, 0, 32 * MB);
        topology.extend(cpus(16, 8, 8, 2, 0, 96 * MB));
        let cores = host_cores_of(&topology, all, &[]);
        assert_eq!(cores[0].mask, 0x3_0000);
        assert_eq!(cores[8].mask, 0x3);
        // The lane core (sets 256 + 0, 1: processors 0 and 1) on a 6-core.
        let cores = host_cores_of(&cpus(0, 0, 6, 2, 0, 32 * MB), all, &[256, 257]);
        assert_eq!(each_core(&cores)[..6], [0xc, 0x30, 0xc0, 0x300, 0xc00, 0x3]);
        // The process on processors 0-5 only: three cores.
        let cores = host_cores_of(&cpus(0, 0, 6, 2, 0, 32 * MB), |_| 0x3f, &[]);
        assert_eq!(cores.len(), 3);
        assert_eq!(spread_mask(0xff, &cores), Some((0, 0x3f)));
        // Half a core allowed: that half.
        let cores = host_cores_of(&cpus(0, 0, 2, 2, 0, 32 * MB), |_| 0b0111, &[]);
        assert_eq!(
            cores,
            [
                HostCore {
                    group: 0,
                    mask: 0b11
                },
                HostCore {
                    group: 0,
                    mask: 0b100
                }
            ]
        );
    }

    /// Cores in two groups: a mask keeps the group of its lowest core.
    #[test]
    fn two_groups() {
        let mut topology = cpus(0, 0, 2, 2, 0, 32 * MB);
        topology.extend(
            cpus(0, 2, 2, 2, 0, 32 * MB)
                .into_iter()
                .map(|c| Cpu { group: 1, ..c }),
        );
        let cores = host_cores_of(&topology, all, &[]);
        assert_eq!(cores.len(), 4);
        assert_eq!(spread_mask(0b1111, &cores), Some((0, 0xf)));
        assert_eq!(spread_mask(0b1100, &cores), Some((1, 0xf)));
        assert_eq!(spread_ideal(3, &cores), Some((1, 2)));
    }

    fn here() -> Site {
        Site {
            address: here as fn() -> Site as usize,
            locate: |a| format!("{a:#x}"),
        }
    }

    fn real_affinity(thread: HANDLE) -> GroupAffinity {
        let mut now = GroupAffinity::default();
        // SAFETY: a thread handle and an output.
        assert_ne!(unsafe { th::GetThreadGroupAffinity(thread, &mut now) }, 0);
        now
    }

    /// Where an ideal processor goes under a new affinity: inside it, as
    /// Windows moves it on this machine.
    #[test]
    fn ideal_processors_move_into_the_affinity_as_on_windows() {
        assert_eq!(moved_ideal(1, 0xf0), 5);
        assert_eq!(moved_ideal(5, 0xf00), 9);
        assert_eq!(moved_ideal(0, 0b1100), 2);
        assert_eq!(moved_ideal(7, 0b1), 0);
        assert_eq!(moved_ideal(3, 0), 0);
        on_a_thread(|thread| {
            let all = active_mask(0);
            for ideal in 0..all.count_ones().min(12) {
                for mask in [0x3usize, 0xc, 0xf0, 0x70, 0xa80, 0xff0]
                    .map(|m| m & all)
                    .into_iter()
                    .filter(|&m| m != 0)
                {
                    // SAFETY: this thread's own affinity and ideal processor.
                    unsafe {
                        th::SetThreadAffinityMask(thread, all);
                        th::SetThreadIdealProcessor(thread, ideal);
                        th::SetThreadAffinityMask(thread, mask);
                    }
                    let windows = u32::from(real_ideal(thread).Number);
                    let ours = u32::from(moved_ideal(ideal, mask));
                    let inside = |p: u32| mask >> p & 1 != 0;
                    let kept = mask >> ideal & 1 != 0;
                    assert!(
                        inside(windows) && inside(ours),
                        "ideal {ideal} under {mask:#x}: Windows {windows}, ours {ours}"
                    );
                    if kept {
                        assert_eq!(windows, ideal);
                    }
                }
            }
        });
    }

    fn real_ideal(thread: HANDLE) -> ProcessorNumber {
        let mut now = ProcessorNumber::default();
        // SAFETY: a thread handle and an output.
        assert_ne!(
            unsafe { th::GetThreadIdealProcessorEx(thread, &mut now) },
            0
        );
        now
    }

    /// Runs `f` on a thread of its own, with its pseudo handle.
    fn on_a_thread(f: impl FnOnce(HANDLE) + Send + 'static) {
        std::thread::spawn(move || {
            // SAFETY: the calling thread's pseudo handle.
            f(unsafe { th::GetCurrentThread() })
        })
        .join()
        .unwrap();
    }

    /// The highest processor of `mask`.
    fn highest(mask: usize) -> usize {
        1 << (usize::BITS - 1 - mask.leading_zeros())
    }

    /// `keep`: Windows' own, the thread pinned as asked and the same
    /// previous masks and errors.
    #[test]
    fn keep_is_windows() {
        on_a_thread(|thread| {
            let before = real_affinity(thread);
            let low = 1usize << before.Mask.trailing_zeros();
            assert_eq!(
                set_thread_affinity_mask_as(Mode::Keep, thread, low, here()),
                before.Mask
            );
            assert_eq!(real_affinity(thread).Mask, low);
            assert_eq!(
                set_thread_affinity_mask_as(Mode::Keep, thread, before.Mask, here()),
                low
            );
            assert_eq!(
                set_thread_affinity_mask_as(Mode::Keep, thread, 0, here()),
                0
            );
            assert_eq!(last_error(), ERROR_INVALID_PARAMETER);
            assert_eq!(
                find_thread(thread, |t| t.asked).map(|a| a.Mask),
                Some(before.Mask)
            );
            let ideal = real_ideal(thread);
            assert_eq!(
                set_thread_ideal_processor_as(Mode::Keep, thread, MAXIMUM_PROCESSORS, here()),
                u32::from(ideal.Number)
            );
        });
    }

    /// `free`: every call answers as Windows would, but the thread keeps its
    /// own affinity and ideal processor; the getters say what the title set.
    #[test]
    fn free_answers_as_windows_and_pins_nothing() {
        on_a_thread(|thread| {
            let before = real_affinity(thread);
            let ideal_before = real_ideal(thread);
            let low = 1usize << before.Mask.trailing_zeros();
            let high = highest(before.Mask);
            // The previous masks: the thread's own, then what was set.
            assert_eq!(
                set_thread_affinity_mask_as(Mode::Free, thread, low, here()),
                before.Mask
            );
            assert_eq!(
                set_thread_affinity_mask_as(Mode::Free, thread, high, here()),
                low
            );
            let after = real_affinity(thread);
            assert_eq!((after.Mask, after.Group), (before.Mask, before.Group));
            let mut told = GroupAffinity::default();
            assert_eq!(
                get_thread_group_affinity_as(Mode::Free, thread, &mut told),
                1
            );
            assert_eq!((told.Mask, told.Group), (high, before.Group));
            // The group's call writes the previous one out.
            let asked = group_affinity(before.Group, low | high);
            let mut previous = GroupAffinity::default();
            assert_eq!(
                set_thread_group_affinity_as(Mode::Free, thread, &asked, &mut previous, here()),
                1
            );
            assert_eq!((previous.Mask, previous.Group), (high, before.Group));
            // What Windows refuses: no processor, reserved words, a group
            // there is not, a processor there is not.
            assert_eq!(
                set_thread_affinity_mask_as(Mode::Free, thread, 0, here()),
                0
            );
            assert_eq!(last_error(), ERROR_INVALID_PARAMETER);
            let reserved = GroupAffinity {
                Reserved: [1, 0, 0],
                ..asked
            };
            assert_eq!(
                set_thread_group_affinity_as(Mode::Free, thread, &reserved, &mut previous, here()),
                0
            );
            assert_eq!(last_error(), ERROR_INVALID_PARAMETER);
            let nowhere = group_affinity(u16::MAX, 1);
            assert_eq!(
                set_thread_group_affinity_as(Mode::Free, thread, &nowhere, &mut previous, here()),
                0
            );
            assert_eq!(last_error(), ERROR_INVALID_PARAMETER);
            let past = highest(before.Mask) << 1;
            if past != 0 && active_mask(before.Group) & past == 0 {
                // SAFETY: Windows' own answer, to compare.
                let windows = unsafe { th::SetThreadAffinityMask(thread, past) };
                assert_eq!(windows, 0);
                assert_eq!(
                    set_thread_affinity_mask_as(Mode::Free, thread, past, here()),
                    0
                );
                assert_eq!(last_error(), ERROR_INVALID_PARAMETER);
            }
            assert_eq!(
                get_thread_group_affinity_as(Mode::Free, thread, &mut told),
                1
            );
            assert_eq!(told.Mask, low | high);
            // Ideal processors: the thread's own, moved into the affinity the
            // title set as Windows moves it; then the one set. The thread
            // keeps its own.
            let told_ideal =
                set_thread_ideal_processor_as(Mode::Free, thread, MAXIMUM_PROCESSORS, here());
            assert_ne!((low | high) >> told_ideal & 1, 0);
            let last = high.trailing_zeros();
            assert_eq!(
                set_thread_ideal_processor_as(Mode::Free, thread, last, here()),
                told_ideal
            );
            assert_eq!(
                set_thread_ideal_processor_as(Mode::Free, thread, MAXIMUM_PROCESSORS, here()),
                last
            );
            let first = low.trailing_zeros();
            let wanted = ProcessorNumber {
                Group: before.Group,
                Number: first as u8,
                Reserved: 0,
            };
            let mut was = ProcessorNumber::default();
            assert_eq!(
                set_thread_ideal_processor_ex_as(Mode::Free, thread, &wanted, &mut was, here()),
                1
            );
            assert_eq!(u32::from(was.Number), last);
            let mut now = ProcessorNumber::default();
            assert_eq!(
                get_thread_ideal_processor_ex_as(Mode::Free, thread, &mut now),
                1
            );
            assert_eq!(u32::from(now.Number), first);
            // One outside the affinity set: taken, nothing changes.
            let outside = before.Mask & !(low | high);
            if outside != 0 {
                let outside = outside.trailing_zeros();
                assert_eq!(
                    set_thread_ideal_processor_as(Mode::Free, thread, outside, here()),
                    first
                );
                assert_eq!(
                    set_thread_ideal_processor_as(Mode::Free, thread, MAXIMUM_PROCESSORS, here()),
                    first
                );
            }
            // A processor the group does not have: taken and nothing
            // changes, but refused by the Ex call, as Windows does; past 64
            // refused by both.
            let missing = active_mask(before.Group).count_ones();
            if missing < MAXIMUM_PROCESSORS {
                // SAFETY: Windows' own answers, to compare.
                let windows = unsafe { th::SetThreadIdealProcessor(thread, missing) };
                assert_ne!(windows, u32::MAX);
                assert_eq!(
                    set_thread_ideal_processor_as(Mode::Free, thread, missing, here()),
                    first
                );
                let past = ProcessorNumber {
                    Group: before.Group,
                    Number: missing as u8,
                    Reserved: 0,
                };
                // SAFETY: as above.
                let windows =
                    unsafe { th::SetThreadIdealProcessorEx(thread, &past, std::ptr::null_mut()) };
                assert_eq!(windows, 0);
                assert_eq!(
                    set_thread_ideal_processor_ex_as(Mode::Free, thread, &past, &mut was, here()),
                    0
                );
                assert_eq!(last_error(), ERROR_INVALID_PARAMETER);
            }
            assert_eq!(
                set_thread_ideal_processor_as(Mode::Free, thread, 65, here()),
                u32::MAX
            );
            assert_eq!(last_error(), ERROR_INVALID_PARAMETER);
            assert_eq!(real_ideal(thread).Number, ideal_before.Number);
            let after = real_affinity(thread);
            assert_eq!((after.Mask, after.Group), (before.Mask, before.Group));
        });
    }

    /// `spread` on this machine: console cores 0 and 1 pin the thread to the
    /// whole of the two cores they map to, the title is told the masks it
    /// set; `free` again gives the thread its own back.
    #[test]
    fn spread_pins_onto_whole_cores() {
        let Some(cores) = host_cores() else {
            return;
        };
        on_a_thread(move |thread| {
            let before = real_affinity(thread);
            assert_eq!(
                set_thread_affinity_mask_as(Mode::Spread, thread, 0b11, here()),
                before.Mask
            );
            let (group, mask) = spread_mask(0b11, &cores).unwrap();
            let now = real_affinity(thread);
            assert_eq!((now.Group, now.Mask), (group, mask));
            if cores[0].group == cores[1].group {
                assert_eq!(mask, cores[0].mask | cores[1].mask);
            }
            let mut told = GroupAffinity::default();
            assert_eq!(
                get_thread_group_affinity_as(Mode::Spread, thread, &mut told),
                1
            );
            assert_eq!(told.Mask, 0b11);
            assert_eq!(
                set_thread_affinity_mask_as(Mode::Spread, thread, 0b1, here()),
                0b11
            );
            assert_eq!(real_affinity(thread).Mask, cores[0].mask);
            assert_eq!(
                set_thread_affinity_mask_as(Mode::Spread, thread, 0b11, here()),
                0b1
            );
            // Console core 1 as the ideal processor: core 1's first thread.
            assert_ne!(
                set_thread_ideal_processor_as(Mode::Spread, thread, 1, here()),
                u32::MAX
            );
            let (g, n) = spread_ideal(1, &cores).unwrap();
            let ideal = real_ideal(thread);
            assert_eq!((ideal.Group, ideal.Number), (g, n));
            assert_eq!(
                set_thread_ideal_processor_as(Mode::Spread, thread, MAXIMUM_PROCESSORS, here()),
                1
            );
            // `free` from now: the thread's own again.
            with_thread(thread, |t| {
                assert!(apply(t, thread, Mode::Free, None, Part::Both))
            })
            .unwrap();
            assert_eq!(real_affinity(thread).Mask, before.Mask);
        });
    }
}
