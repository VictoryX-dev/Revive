//! Trims cold NVIDIA DXCache mappings from the Windows working set.
//!
//! Ported from `skuza-oss/vodka` (`crates/larp-gpu/src/drivercache.rs`,
//! GPL-3.0-or-later) and adapted for `vx-gpu` with strict native-NVIDIA
//! default gating so AMD / Wine hosts incur zero background address-space scans.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Memory::WIN32_MEMORY_REGION_INFORMATION;

/// Scheduled looks, independent of uncached pipeline notifications.
const LOOKS: u32 = 5;
const PIECE: usize = 64 << 20;
const PAGE: usize = 4096;
/// Available physical RAM threshold (2 GiB) below which pressure mode pulls a
/// scheduled trim forward when commit headroom is still ample.
const PRESSURE_FLOOR: u64 = 2 << 30;

// Advisory only. Pipeline compilation never waits for this idle thread.
static PRESSURE_CHECK: AtomicBool = AtomicBool::new(false);

// Only native NVIDIA automatic/pressure schedules publish a worker.
static WORKER: OnceLock<std::thread::Thread> = OnceLock::new();
static PENDING: AtomicBool = AtomicBool::new(false);

fn request_check(pending: &AtomicBool) -> bool {
    !pending.swap(true, Ordering::Relaxed)
}

/// Notifies the idle NVIDIA DXCache trimmer that an uncached pipeline finished
/// compiling so newly mapped `.nvph` views are trimmed after a short burst
/// debounce (`150 ms`) and cooldown (`5 s`). No-op on AMD/Intel/Wine.
pub(crate) fn uncached_pipeline_created() {
    if let Some(worker) = WORKER.get()
        && request_check(&PENDING)
    {
        worker.unpark();
    }
}

/// Coalesces a burst of uncached compiles from its first completion without
/// letting continuous compilation push the deadline back forever.
#[derive(Default)]
struct BurstTimer {
    due: Option<Instant>,
    allowed: Option<Instant>,
}

impl BurstTimer {
    const DEBOUNCE: Duration = Duration::from_millis(150);
    const COOLDOWN: Duration = Duration::from_secs(5);

    fn delay(&mut self, now: Instant, pending: bool) -> Option<Duration> {
        if !pending {
            return None;
        }
        let due = *self.due.get_or_insert_with(|| {
            let first = now + Self::DEBOUNCE;
            self.allowed.map_or(first, |allowed| allowed.max(first))
        });
        Some(due.saturating_duration_since(now))
    }

    fn completed(&mut self, now: Instant) {
        self.due = None;
        self.allowed = Some(now + Self::COOLDOWN);
    }

    fn wait(&mut self, until: Option<Instant>, mut inspect: impl FnMut()) {
        loop {
            let now = Instant::now();
            if until.is_some_and(|end| now >= end) {
                return;
            }
            let delay = self.delay(now, PENDING.load(Ordering::Relaxed));
            if delay == Some(Duration::ZERO) {
                PENDING.store(false, Ordering::Relaxed);
                inspect();
                self.completed(Instant::now());
                continue;
            }
            match (delay, until.map(|end| end - now)) {
                (Some(a), Some(b)) => std::thread::park_timeout(a.min(b)),
                (Some(dt), None) | (None, Some(dt)) => std::thread::park_timeout(dt),
                (None, None) => std::thread::park(),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Schedule {
    Automatic,
    Pressure,
    Report,
    Seconds(u64),
}

impl Schedule {
    fn parse(value: Option<&str>) -> Option<Self> {
        match value.unwrap_or("1").trim() {
            "report" => Some(Self::Report),
            "pressure" => Some(Self::Pressure),
            "1" => Some(Self::Automatic),
            s => s.parse::<u64>().ok().filter(|&n| n >= 2).map(Self::Seconds),
        }
    }

    fn interval(self) -> Duration {
        Duration::from_secs(match self {
            Self::Automatic | Self::Pressure | Self::Report => 60,
            Self::Seconds(n) => n,
        })
    }

    fn adaptive(self, nvidia: bool, wine: bool) -> bool {
        nvidia && !wine && matches!(self, Self::Automatic | Self::Pressure)
    }

    fn should_start(self, nvidia: bool, wine: bool) -> bool {
        match self {
            Self::Automatic | Self::Pressure => nvidia && !wine,
            Self::Report | Self::Seconds(_) => !wine,
        }
    }

    fn keep_waiting(self, look: u32, accelerated: bool) -> bool {
        self == Self::Pressure && !accelerated && look < LOOKS
    }
}

/// Returns `(available_commit_bytes, available_physical_ram_bytes)` via a
/// lightweight `GlobalMemoryStatusEx` syscall.
fn avail_memory_headroom() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: `dwLength` initialized to struct size per Win32 contract.
    let mut ms: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    ms.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `ms` is a valid mutable `MEMORYSTATUSEX` buffer.
    if unsafe { GlobalMemoryStatusEx(&raw mut ms) } == 0 {
        return None;
    }
    Some((ms.ullAvailPageFile, ms.ullAvailPhys))
}

fn physical_pressure(sample: Option<(u64, u64)>, floor: Option<u64>) -> bool {
    matches!((sample, floor), (Some((commit, ram)), Some(limit)) if ram < limit && commit >= limit)
}

fn wait_for_pressure(
    mut remaining: Duration,
    step: Duration,
    mut sleep: impl FnMut(Duration),
    mut sample: impl FnMut() -> bool,
) -> bool {
    let mut low = false;
    while remaining > step {
        sleep(step);
        remaining -= step;
        let now = sample();
        if low && now {
            return true;
        }
        low = now;
    }
    sleep(remaining);
    false
}

/// Whether a mapped file is the NVIDIA driver's shader cache, by its NT path
/// (`\Device\HarddiskVolumeN\...\NVIDIA\DXCache\x.nvph`).
fn is_driver_cache(path: &str) -> bool {
    path.to_ascii_lowercase().contains("\\nvidia\\dxcache\\")
}

/// Starts the background NVIDIA DXCache working-set trimmer once the host
/// adapter vendor is known (`VICTORYX_DRIVER_CACHE_TRIM`: `1` default on native
/// NVIDIA Windows, `0`/`off` disables, `pressure` accelerates under physical
/// RAM pressure, `report` logs working-set residency without trimming, or an
/// integer `>= 2` for custom seconds interval).
///
/// On non-NVIDIA adapters (AMD/Intel) and Wine/Proton, default schedules return
/// immediately without spawning a thread.
pub(crate) fn start() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let value = std::env::var("VICTORYX_DRIVER_CACHE_TRIM").ok();
        let Some(schedule) = Schedule::parse(value.as_deref()) else {
            return;
        };
        let nvidia = vx_shader::emit::host_nvidia();
        let wine = crate::host::on_wine();
        if !schedule.should_start(nvidia, wine) {
            return;
        }
        let adaptive = schedule.adaptive(nvidia, wine);
        PRESSURE_CHECK.store(adaptive, Ordering::Relaxed);
        match std::thread::Builder::new()
            .name("vx-driver-cache".into())
            .spawn(move || run(schedule, adaptive))
        {
            Ok(handle) if adaptive => {
                let _ = WORKER.set(handle.thread().clone());
            }
            Ok(_) => {}
            Err(error) => {
                PRESSURE_CHECK.store(false, Ordering::Relaxed);
                tracing::warn!(%error, "could not start the driver cache trimmer");
            }
        }
    });
}

#[derive(Clone, PartialEq, Eq)]
struct CacheView {
    base: usize,
    len: usize,
    path: String,
}

fn run(schedule: Schedule, mut adaptive: bool) {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE};
    // SAFETY: lowers only this background maintenance thread to IDLE so
    // address-space walks and VirtualUnlock never preempt title or D3D12 threads.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE);
    }
    let mut done: Vec<CacheView> = Vec::new();
    let trim = schedule != Schedule::Report;
    let every = schedule.interval();
    let trial = adaptive && schedule == Schedule::Pressure;
    let step = Duration::from_millis(if trial { 500 } else { 1000 });
    let mut inspect = |look: Option<u32>, early: bool| {
        let t0 = Instant::now();
        let views = find();
        done.retain(|view| views.contains(view));
        let headroom = || avail_memory_headroom().map(|(c, p)| (c >> 20, p >> 20));
        let before_trim = (trial && early).then(headroom).flatten();
        let mapped: u64 = views.iter().map(|v| v.len as u64).sum();
        let fresh: Vec<_> = views.iter().filter(|v| !done.contains(v)).collect();
        // `resident()` issues `K32QueryWorkingSetEx` across large DXCache views
        // and holds the working-set lock; only query in diagnostic `report` mode.
        let back: u64 = if !trim {
            done.iter().map(|v| resident(v.base, v.len)).sum()
        } else {
            0
        };
        let before: u64 = if !trim {
            fresh.iter().map(|v| resident(v.base, v.len)).sum()
        } else {
            0
        };
        let mut skipped = 0;
        let earlier = done.len();
        if trim {
            for &view in &fresh {
                let missed = take_out(view);
                skipped += missed;
                if missed == 0 {
                    done.push(view.clone());
                }
            }
        }
        if trial && early {
            let mut retried = 0;
            for view in &done[..earlier] {
                if !physical_pressure(avail_memory_headroom(), Some(PRESSURE_FLOOR)) {
                    break;
                }
                retried += 1;
                skipped += take_out(view);
            }
            tracing::info!(
                look,
                retried,
                before_commit_physical_mb = ?before_trim,
                after_commit_physical_mb = ?headroom(),
                elapsed_ms = t0.elapsed().as_millis(),
                "driver shader cache: physical RAM pressure check finished"
            );
        }
        let mb = |b: u64| b >> 20;
        let Some(look) = look else {
            if !fresh.is_empty() {
                tracing::info!(
                    mapped_mb = mb(mapped),
                    new_views = fresh.len(),
                    skipped,
                    elapsed_ms = t0.elapsed().as_millis(),
                    "driver shader cache: trimmed new views after uncached pipeline creation"
                );
            }
            return;
        };
        tracing::info!(
            "driver shader cache (VICTORYX_DRIVER_CACHE_TRIM), look {look} of {LOOKS}: {} views of {} MB mapped; \
             new views {} {}; pieces skipped as the range was no longer that view {} (must be 0); {} ms",
            views.len(),
            mb(mapped),
            fresh.len(),
            if trim {
                if fresh.is_empty() {
                    "already trimmed".to_owned()
                } else {
                    "trimmed from working set".to_owned()
                }
            } else {
                format!(
                    "with {} MB in the working set (report: left in); earlier views {} MB resident",
                    mb(before),
                    mb(back),
                )
            },
            skipped,
            t0.elapsed().as_millis(),
        );
    };
    let proactive = adaptive;
    let mut bursts = BurstTimer::default();
    for look in 1..=LOOKS {
        let mut sleep = |dt| {
            if proactive {
                bursts.wait(Some(Instant::now() + dt), || inspect(None, false));
            } else {
                std::thread::sleep(dt);
            }
        };
        let early = if adaptive {
            wait_for_pressure(every, step, &mut sleep, || {
                physical_pressure(avail_memory_headroom(), Some(PRESSURE_FLOOR))
            })
        } else {
            sleep(every);
            false
        };
        if early {
            tracing::info!(look, "driver shader cache: advancing check under sustained physical RAM pressure");
        }
        inspect(Some(look), early);
        adaptive &= schedule.keep_waiting(look, early);
        PRESSURE_CHECK.store(adaptive, Ordering::Relaxed);
    }
    if proactive {
        bursts.wait(None, || inspect(None, false));
    }
}

fn query(at: usize) -> Option<windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain data filled in by the query.
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    (unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } != 0).then_some(m)
}

fn mapped_path(at: usize) -> Option<String> {
    use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut name = [0u16; 1024];
    // SAFETY: queries a mapping in this process and writes at most name.len() words.
    let n = unsafe { K32GetMappedFileNameW(GetCurrentProcess(), at as *const _, name.as_mut_ptr(), name.len() as u32) };
    (n > 0 && (n as usize) < name.len()).then(|| String::from_utf16_lossy(&name[..n as usize]))
}

/// Queries the whole allocation containing `at`, even across protection changes.
fn allocation_info(at: usize) -> Option<WIN32_MEMORY_REGION_INFORMATION> {
    use std::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows_sys::Win32::System::Memory::MemoryRegionInfo;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    type Query = unsafe extern "system" fn(*mut c_void, *const c_void, i32, *mut c_void, usize, *mut usize) -> i32;
    static API: OnceLock<Option<Query>> = OnceLock::new();
    let query = API.get_or_init(|| {
        if crate::host::on_wine() {
            return None;
        }
        // SAFETY: the memory API set resolves to an already loaded system
        // module; the signature matches `QueryVirtualMemoryInformation`.
        unsafe {
            let module = GetModuleHandleA(c"api-ms-win-core-memory-l1-1-4.dll".as_ptr().cast());
            if module.is_null() {
                return None;
            }
            let proc = GetProcAddress(module, c"QueryVirtualMemoryInformation".as_ptr().cast())?;
            Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, Query>(proc))
        }
    });
    let query = query.as_ref()?;

    let mut info = WIN32_MEMORY_REGION_INFORMATION::default();
    // SAFETY: inspects our own process address space into `info`.
    let ok = unsafe {
        query(
            GetCurrentProcess(),
            at as *const _,
            MemoryRegionInfo,
            std::ptr::from_mut(&mut info).cast(),
            size_of_val(&info),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(info)
}

fn allocation_end(base: usize, from: usize) -> Option<usize> {
    let info = allocation_info(base)?;
    let end = base.checked_add(info.RegionSize)?;
    (info.AllocationBase as usize == base && end >= from && end.is_multiple_of(PAGE)).then_some(end)
}

/// Skips an allocation in one `QueryVirtualMemoryInformation` call when
/// available, falling back to exponential galloping + binary search via
/// `VirtualQuery` to avoid walking fragmented private/mapped arenas.
fn skip_allocation(alloc_base: usize, from: usize) -> usize {
    allocation_end(alloc_base, from).unwrap_or_else(|| walk_allocation(alloc_base, from))
}

fn walk_allocation(alloc_base: usize, from: usize) -> usize {
    let mut lo = from;
    let mut step = 64usize << 10;
    let mut hi: Option<usize> = None;
    while let Some(probe) = lo.checked_add(step) {
        if let Some(m) = query(probe)
            && m.AllocationBase as usize == alloc_base
        {
            lo = (m.BaseAddress as usize).saturating_add(m.RegionSize);
            step = step.saturating_mul(2).min(1usize << 30);
        } else {
            hi = Some(probe);
            break;
        }
    }
    let Some(mut hi) = hi else {
        return lo;
    };
    while lo < hi {
        let mid = lo + ((hi - lo) / 2);
        let aligned = mid & !(PAGE - 1);
        if aligned <= lo {
            if let Some(m) = query(lo)
                && m.AllocationBase as usize == alloc_base
            {
                lo = (m.BaseAddress as usize).saturating_add(m.RegionSize);
            }
            break;
        }
        if let Some(m) = query(aligned)
            && m.AllocationBase as usize == alloc_base
        {
            lo = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        } else {
            hi = aligned;
        }
    }
    lo
}

// memoryapi.h: MappedDataFile is bit 1.
const MAPPED_DATA_FILE: u32 = 1 << 1;

fn allocation_span(at: usize, info: &WIN32_MEMORY_REGION_INFORMATION) -> Option<(usize, bool)> {
    let end = at.checked_add(info.RegionSize)?;
    if at == 0 || info.AllocationBase as usize != at || end <= at || !end.is_multiple_of(PAGE) {
        return None;
    }
    // SAFETY: `QueryVirtualMemoryInformation` initialized this union.
    let flags = unsafe { info.Anonymous.Flags };
    Some((end, flags & MAPPED_DATA_FILE != 0))
}

fn scan_region(at: usize) -> Option<(usize, bool)> {
    use windows_sys::Win32::System::Memory::MEM_MAPPED;
    if let Some(span) = allocation_info(at).and_then(|info| allocation_span(at, &info)) {
        return Some(span);
    }
    let m = query(at)?;
    let base = m.BaseAddress as usize;
    let alloc = m.AllocationBase as usize;
    let next = base.checked_add(m.RegionSize)?;
    if alloc == 0 {
        return Some((next, false));
    }
    if m.Type == MEM_MAPPED && alloc == base && base == at {
        let len = view_len(base);
        return if len == 0 { Some((next, false)) } else { Some((base.checked_add(len)?, true)) };
    }
    Some((skip_allocation(alloc, next), false))
}

/// Finds mapped NVIDIA DXCache views (`>= 4 MiB`) in this process.
fn find() -> Vec<CacheView> {
    const MIN_CACHE_REGION: usize = 4 << 20;
    let mut views = Vec::new();
    let mut at = 0usize;
    let mut steps = 0u32;
    while let Some((end, file)) = scan_region(at) {
        if end <= at {
            break;
        }
        let len = end - at;
        if file
            && len >= MIN_CACHE_REGION
            && let Some(path) = mapped_path(at).filter(|p| is_driver_cache(p))
        {
            views.push(CacheView { base: at, len, path });
        }
        at = end;
        steps = steps.wrapping_add(1);
        if steps.is_multiple_of(128) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    views
}

fn view_len(base: usize) -> usize {
    let Some(m) = query(base) else {
        return 0;
    };
    if m.AllocationBase as usize != base {
        return 0;
    }
    let end = skip_allocation(base, (m.BaseAddress as usize).saturating_add(m.RegionSize));
    end.saturating_sub(base)
}

fn covers_piece(view: &CacheView, at: usize, last: usize, info: &WIN32_MEMORY_REGION_INFORMATION) -> bool {
    // SAFETY: `QueryVirtualMemoryInformation` initialized this union.
    let flags = unsafe { info.Anonymous.Flags };
    flags & MAPPED_DATA_FILE != 0
        && info.AllocationBase as usize == view.base
        && info.RegionSize == view.len
        && view.base <= at
        && at <= last
        && view.base.checked_add(info.RegionSize).is_some_and(|end| last < end)
}

fn still_view(view: &CacheView, at: usize, last: usize) -> bool {
    if let Some(info) = allocation_info(at) {
        return covers_piece(view, at, last, &info);
    }
    [at, last].into_iter().all(|addr| {
        query(addr).is_some_and(|m| {
            m.Type == windows_sys::Win32::System::Memory::MEM_MAPPED && m.AllocationBase as usize == view.base
        })
    })
}

/// Bytes of `[base, base + len)` currently resident in the process working set.
fn resident(base: usize, len: usize) -> u64 {
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut q: Vec<[usize; 2]> = Vec::with_capacity(PIECE / PAGE);
    let mut pages = 0u64;
    let mut at = base;
    while at < base + len {
        let n = PIECE.min(base + len - at);
        q.clear();
        q.extend((0..n / PAGE).map(|i| [at + i * PAGE, 0]));
        // SAFETY: our own process; `q` matches `PSAPI_WORKING_SET_EX_INFORMATION` layout.
        if unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), q.as_mut_ptr().cast(), size_of_val(&q[..]) as u32) } != 0
        {
            pages += q.iter().filter(|e| e[1] & 1 != 0).count() as u64;
        }
        at += n;
        std::thread::sleep(Duration::from_millis(1));
    }
    pages * PAGE as u64
}

/// Evicts `[view.base, view.base + view.len)` from the Windows working set in
/// 64 MiB pieces (2 ms pause between pieces), re-verifying the mapped file
/// before each `VirtualUnlock` call. Returns skipped piece count (0 on success).
fn take_out(view: &CacheView) -> u64 {
    use windows_sys::Win32::System::Memory::VirtualUnlock;
    let mut at = view.base;
    let Some(end) = view.base.checked_add(view.len) else {
        return view.len.div_ceil(PIECE) as u64;
    };
    let mut skipped = 0;
    while at < end {
        let n = PIECE.min(end - at);
        if !still_view(view, at, at + n - 1) || mapped_path(at).as_deref() != Some(view.path.as_str()) {
            skipped += (end - at).div_ceil(PIECE) as u64;
            break;
        }
        // SAFETY: verified mapped file view of this process; `VirtualUnlock` on
        // unlocked pages evicts them from the working set (returns ERROR_NOT_LOCKED).
        unsafe { VirtualUnlock(at as *const _, n) };
        at += n;
        std::thread::sleep(Duration::from_millis(2));
    }
    skipped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncached_completions_wake_once_per_gameplay_burst() {
        let pending = AtomicBool::new(false);
        assert!(request_check(&pending));
        for _ in 0..100 {
            assert!(!request_check(&pending));
        }
        pending.store(false, Ordering::Relaxed);
        assert!(request_check(&pending));
    }

    #[test]
    fn uncached_bursts_have_a_fixed_deadline_and_a_trailing_check() {
        let mut timer = BurstTimer::default();
        let start = Instant::now();
        let first = start + BurstTimer::DEBOUNCE;
        assert_eq!(timer.delay(start, false), None);
        assert_eq!(timer.delay(start, true), Some(BurstTimer::DEBOUNCE));
        let midway = start + BurstTimer::DEBOUNCE / 2;
        assert_eq!(timer.delay(midway, true), Some(first - midway));
        assert_eq!(timer.delay(first, true), Some(Duration::ZERO));
        let finish = first + Duration::from_secs(1);
        timer.completed(finish);
        assert_eq!(timer.delay(finish, true), Some(BurstTimer::COOLDOWN));
        let next = finish + BurstTimer::COOLDOWN;
        assert_eq!(timer.delay(next, true), Some(Duration::ZERO));
        timer.completed(next);
        assert_eq!(timer.delay(next, false), None);
        assert_eq!(timer.delay(next + Duration::from_secs(600), true), Some(BurstTimer::DEBOUNCE));
    }

    #[test]
    fn schedules_gate_default_trim_strictly_to_native_nvidia_windows() {
        assert_eq!(Schedule::parse(None), Some(Schedule::Automatic));
        assert_eq!(Schedule::parse(Some(" 1 ")), Some(Schedule::Automatic));
        for schedule in [Schedule::Automatic, Schedule::Pressure] {
            assert!(schedule.should_start(true, false));
            assert!(!schedule.should_start(false, false), "AMD/Intel must not spawn default NVIDIA trimmer");
            assert!(!schedule.should_start(true, true), "Wine must not spawn native Windows trimmer");
            assert!(schedule.adaptive(true, false));
            assert!(!schedule.adaptive(false, false));
            assert!(!schedule.adaptive(true, true));
        }
        assert!(!Schedule::Automatic.keep_waiting(1, false));
        for (value, secs) in [("report", 60), ("60", 60), ("8", 8), ("2", 2)] {
            let schedule = Schedule::parse(Some(value)).unwrap();
            assert!(!schedule.adaptive(true, false));
            assert_eq!(schedule.interval(), Duration::from_secs(secs));
            assert_eq!(schedule == Schedule::Report, value == "report");
        }
        for value in ["0", "off", "", "invalid"] {
            assert_eq!(Schedule::parse(Some(value)), None);
        }
    }

    #[test]
    fn pressure_advances_only_on_two_consecutive_low_physical_ram_samples() {
        let floor = Some(2048);
        let mut elapsed = Duration::ZERO;
        let mut samples = [(30945, 10069), (33002, 1646), (32897, 1554)].into_iter();
        assert!(wait_for_pressure(
            Schedule::Pressure.interval(),
            Duration::from_millis(500),
            |dt| elapsed += dt,
            || physical_pressure(samples.next(), floor),
        ));
        assert_eq!(elapsed, Duration::from_millis(1500));
        assert!(!physical_pressure(None, floor));
        assert!(!physical_pressure(Some((4096, 1024)), None));
        assert!(!physical_pressure(Some((1024, 4096)), floor));
        assert!(!physical_pressure(Some((1800, 1500)), floor));
        assert!(!physical_pressure(Some((2048, 2048)), floor));
        assert!(physical_pressure(Some((2048, 2047)), floor));
    }

    #[test]
    fn skips_a_partly_committed_reservation_without_crossing_its_end() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };

        let size = 32 * PAGE;
        // SAFETY: reserve private pages and commit only the first one.
        let ptr = unsafe { VirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, PAGE_READWRITE) };
        assert!(!ptr.is_null());
        let base = ptr as usize;
        // SAFETY: first page lies in our reservation.
        let committed = unsafe { VirtualAlloc(ptr, PAGE, MEM_COMMIT, PAGE_READWRITE) };
        let from = base + PAGE;
        let direct = allocation_end(base, from);
        let walked = walk_allocation(base, from);
        let skipped = skip_allocation(base, from);
        let scanned = scan_region(base);
        let interior = allocation_end(from, from + PAGE);
        let too_short = allocation_end(base, base + size + PAGE);
        let private = CacheView { base, len: size, path: String::new() };
        let mistaken_for_file = still_view(&private, from, base + size - 1);
        // SAFETY: release the reservation by its original base.
        unsafe { VirtualFree(ptr, 0, MEM_RELEASE) };
        assert_eq!(committed, ptr);
        assert_eq!(walked, base + size);
        assert_eq!(skipped, walked);
        assert_eq!(scanned, Some((walked, false)));
        assert!(direct.is_none_or(|end| end == walked));
        assert_eq!(interior, None);
        assert_eq!(too_short, None);
        assert!(!mistaken_for_file);
    }

    #[test]
    fn interior_query_recognizes_a_real_read_only_data_view() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY, UnmapViewOfFile,
        };

        let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        let len = PAGE * 4;
        // SAFETY: file stays open through creation; view owns a mapping reference.
        let mapped = unsafe {
            let handle =
                CreateFileMappingW(file.as_raw_handle(), std::ptr::null(), PAGE_READONLY, 0, 0, std::ptr::null());
            assert!(!handle.is_null());
            let mapped = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, len);
            CloseHandle(handle);
            mapped
        };
        let base = mapped.Value as usize;
        assert_ne!(base, 0);
        let view = CacheView { base, len, path: String::new() };
        let at = base + PAGE;
        let last = base + len - 1;
        let info = allocation_info(at);
        let span = scan_region(base);
        let valid = still_view(&view, at, last);
        // SAFETY: test owns this view and no longer queries it.
        unsafe { UnmapViewOfFile(mapped) };
        assert!(valid);
        assert_eq!(span, Some((base + len, true)));
        if let Some(info) = info {
            assert!(covers_piece(&view, at, last, &info));
        }
    }

    #[test]
    fn checks_both_endpoints_and_identity_of_large_file_views() {
        let base = 1usize << 36;
        let len = 16usize << 30;
        let end = base + len;
        let view = CacheView { base, len, path: String::new() };
        let mut info = WIN32_MEMORY_REGION_INFORMATION {
            AllocationBase: base as *mut _,
            RegionSize: len,
            ..Default::default()
        };
        info.Anonymous.Flags = 0b10;
        assert!(covers_piece(&view, base, end - 1, &info));
        assert_eq!(allocation_span(base, &info), Some((end, true)));
        assert_eq!(allocation_span(base + PAGE, &info), None);
        assert!(!covers_piece(&view, base - PAGE, base, &info));
        assert!(!covers_piece(&view, end - PAGE, end, &info));
    }

    #[test]
    fn skips_all_pieces_if_the_view_end_overflows_and_matches_nv_cache_paths() {
        let view = CacheView { base: usize::MAX - PAGE + 1, len: PIECE + PAGE, path: String::new() };
        assert_eq!(take_out(&view), 2);
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DXCache\408da91c99a368bd.nvph"
        ));
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DxCache\0002a91c.nvph"
        ));
        assert!(!is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\D3DSCache\31ef\a.dxcache-shm"
        ));
    }

    #[test]
    #[ignore = "Windows working-set benchmark: VirtualUnlock RAM eviction + address-space scan"]
    fn bench_drivercache_virtual_unlock_ram_trim() {
        use std::io::Write;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY, UnmapViewOfFile,
        };

        const SIZE: usize = 64 << 20; // 64 MiB simulated DXCache view
        let tmp_path = std::env::temp_dir().join(format!("vx_drivercache_bench_{}.bin", std::process::id()));
        {
            let mut f = std::fs::File::create(&tmp_path).unwrap();
            let chunk = vec![0x5Au8; 1 << 20];
            for _ in 0..(SIZE >> 20) {
                f.write_all(&chunk).unwrap();
            }
            f.sync_all().unwrap();
        }
        let file = std::fs::File::open(&tmp_path).unwrap();
        // SAFETY: mapping our own 64 MiB read-only test file.
        let mapped = unsafe {
            let handle =
                CreateFileMappingW(file.as_raw_handle(), std::ptr::null(), PAGE_READONLY, 0, 0, std::ptr::null());
            assert!(!handle.is_null());
            let mapped = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, SIZE);
            CloseHandle(handle);
            mapped
        };
        let base = mapped.Value as usize;
        assert_ne!(base, 0);
        // Fault every 4 KiB page into the process working set.
        let mut checksum = 0u64;
        for off in (0..SIZE).step_by(PAGE) {
            // SAFETY: within our 64 MiB read-only mapping.
            checksum = checksum.wrapping_add(u64::from(unsafe { *((base + off) as *const u8) }));
        }
        std::hint::black_box(checksum);
        let before_mb = resident(base, SIZE) as f64 / (1024.0 * 1024.0);
        let path = mapped_path(base).expect("mapped file path");
        let view = CacheView { base, len: SIZE, path };

        let t0 = Instant::now();
        let skipped = take_out(&view);
        let trim_ms = t0.elapsed().as_secs_f64() * 1e3;
        let after_mb = resident(base, SIZE) as f64 / (1024.0 * 1024.0);

        let t_scan = Instant::now();
        let _ = find();
        let scan_ms = t_scan.elapsed().as_secs_f64() * 1e3;

        // SAFETY: unmap test view and clean up temp file.
        unsafe { UnmapViewOfFile(mapped) };
        drop(file);
        let _ = std::fs::remove_file(&tmp_path);

        assert_eq!(skipped, 0);
        assert!(after_mb < before_mb / 2.0, "expected VirtualUnlock to evict resident pages: {before_mb:.1} -> {after_mb:.1} MiB");
        eprintln!(
            "drivercache VirtualUnlock 64 MiB mapped view: resident={before_mb:.1} MiB -> {after_mb:.1} MiB (freed {:.1} MiB in {trim_ms:.2} ms, full process scan={scan_ms:.2} ms)",
            before_mb - after_mb,
        );
    }
}
