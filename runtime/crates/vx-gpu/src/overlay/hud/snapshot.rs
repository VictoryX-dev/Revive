//! The figures the HUD shows, taken by its painting thread a few times a second ([`Snapshot`]):
//! the frame times the present path noted (`super::Recorder`), and counts kept elsewhere
//! (atomics, the frame line's per-second figures, the system's memory and processor queries).
//! Nothing here runs on the present path.
//!
//! The figures are made steady for reading: the last second's rates and the loads are smoothed
//! from one refresh to the next ([`Taker`]), and the memory figures carry their change over the
//! last minute.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::config::Widget;

/// A frame rate and the frame time it is the mean of, and how even the frames are.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Rates {
    /// The last second's rate and mean frame time.
    pub fps: Option<f32>,
    pub frame_ms: Option<f32>,
    /// The mean rates of the slowest hundredth and thousandth of the window's frames, and the
    /// longest frame's time.
    pub low1: Option<f32>,
    pub low01: Option<f32>,
    pub longest_ms: Option<f32>,
    /// The window's lowest (its longest frame's), mean and highest rate.
    pub min: Option<f32>,
    pub avg: Option<f32>,
    pub max: Option<f32>,
    /// The window's median frame time.
    pub median_ms: Option<f32>,
    /// Hitches (frames more than [`HITCH`] times the median) a minute.
    pub hitches_per_min: Option<f32>,
    /// The share of frames within [`EVEN_MS`] of the median, and the frame times' standard
    /// deviation.
    pub even_share: Option<f32>,
    pub spread_ms: Option<f32>,
}

/// A frame this many times as long as the median is a hitch.
pub(crate) const HITCH: f32 = 2.0;
/// A frame this close to the median (ms) is an even one.
const EVEN_MS: f32 = 2.0;

/// The rates of `times` (milliseconds, oldest first): the last second's, and the lows, the
/// lowest, mean and highest over all of them (the lows from 100 frames on), the median, the
/// hitches and how even the frames are (from 20 frames on).
pub(crate) fn rates(times: &[f32]) -> Rates {
    let (mut n, mut sum) = (0u32, 0.0f32);
    for &ms in times.iter().rev() {
        if sum >= 1000.0 {
            break;
        }
        (n, sum) = (n + 1, sum + ms);
    }
    let mut r = Rates::default();
    if n > 0 && sum > 0.0 {
        r.fps = Some(n as f32 * 1000.0 / sum);
        r.frame_ms = Some(sum / n as f32);
    }
    if let Some([one, tenth, longest]) = super::super::perf::frame_lows(times.iter().copied()) {
        r.low1 = Some(1000.0 / one.max(0.001));
        r.low01 = Some(1000.0 / tenth.max(0.001));
        r.longest_ms = Some(longest);
    }
    let total: f32 = times.iter().sum();
    if !times.is_empty() && total > 0.0 {
        let longest = times.iter().copied().fold(0.0f32, f32::max);
        let shortest = times.iter().copied().fold(f32::INFINITY, f32::min);
        r.avg = Some(times.len() as f32 * 1000.0 / total);
        r.min = Some(1000.0 / longest.max(0.001));
        r.max = Some(1000.0 / shortest.max(0.001));
    }
    if times.len() >= 20 {
        let mut sorted = times.to_vec();
        let mid = sorted.len() / 2;
        let median = *sorted.select_nth_unstable_by(mid, f32::total_cmp).1;
        r.median_ms = Some(median);
        let hitches = times.iter().filter(|&&ms| ms > HITCH * median).count();
        r.hitches_per_min = Some(hitches as f32 * 60_000.0 / total.max(1.0));
        let even = times
            .iter()
            .filter(|&&ms| (ms - median).abs() <= EVEN_MS)
            .count();
        r.even_share = Some(even as f32 / times.len() as f32);
        let mean = total / times.len() as f32;
        let var = times
            .iter()
            .map(|&ms| (ms - mean) * (ms - mean))
            .sum::<f32>()
            / times.len() as f32;
        r.spread_ms = Some(var.sqrt());
    }
    r
}

/// A pool of the card's memory: its name, size, colour and change over the last minute.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Pool {
    pub name: String,
    pub bytes: u64,
    pub colour: [u8; 3],
    pub delta: Option<i64>,
}

/// The figures a picture of the HUD is made from.
#[derive(Clone, Debug, Default)]
pub(crate) struct Snapshot {
    pub rates: Rates,
    /// The rate frames reach the screen at while frame generation runs.
    pub shown_fps: Option<f32>,
    /// The last frames' times, oldest first, for the graph.
    pub graph: Vec<f32>,
    /// The card's busy share (percent) and what that makes of a frame (ms).
    pub gpu_busy: Option<f32>,
    pub gpu_ms: Option<f32>,
    /// The PC's processor load (percent) and the layer's time preparing a frame's submissions.
    pub cpu_load: Option<f32>,
    pub cpu_ms: Option<f32>,
    /// The card's memory in use and its budget, bytes; the target the layer keeps it under; its
    /// change over the last minute; the pools largest first.
    pub vram: Option<(u64, u64)>,
    pub vram_target: Option<u64>,
    pub vram_delta: Option<i64>,
    pub pools: Vec<Pool>,
    /// The process's committed memory and its change over the last minute, and the PC's memory
    /// in use and all of it.
    pub commit: Option<u64>,
    pub commit_delta: Option<i64>,
    pub ram: Option<(u64, u64)>,
    /// The upscaler answering and the part of the output it renders at; none for the title's own.
    pub upscaler: Option<(&'static str, f32)>,
    /// Frame generation: frames shown per title frame (0 off) and whose.
    pub generation: (u32, &'static str),
    /// The render size and the output size the upscaler makes; the back buffer's size.
    pub render: Option<((u32, u32), (u32, u32))>,
    pub output: (u32, u32),
    /// Host pipelines made or loaded, being made, and queued (always read: the header's badge).
    pub pipelines: Option<(u64, u64, u64)>,
    /// Megabytes of title memory a frame copied.
    pub copied_mb: Option<f32>,
    /// Hours and minutes, local time.
    pub clock: Option<(u8, u8)>,
    /// How long the process has run.
    pub session: Option<Duration>,
}

/// How long the memory figures' change is over.
const DELTA_OVER: Duration = Duration::from_secs(60);
/// The least history a change is shown from.
const DELTA_FROM: Duration = Duration::from_secs(10);
/// How much of a new reading the smoothed figures take each refresh.
const SMOOTH: f32 = 0.45;

/// Memory as read at one refresh: the card's, the process's, and the pools'.
struct Memory {
    at: Instant,
    vram: Option<u64>,
    commit: Option<u64>,
    pools: Vec<(String, u64)>,
}

/// What the painting thread keeps from one snapshot to the next: the presents' count and the
/// processor's times at the last, the smoothed figures and the last minute's memory.
#[derive(Default)]
pub(super) struct Taker {
    presents: Option<(Instant, super::super::perf::PresentCount)>,
    cpu: Option<[u64; 3]>,
    /// fps, frame time, shown fps, GPU busy, GPU ms, CPU load, CPU ms.
    smooth: [Option<f32>; 7],
    memory: VecDeque<Memory>,
}

/// The pools' colours by their size: the two largest in the theme's accent, the next in its
/// light, the rest in its muted grey (`super::paint` draws each pool's bar in it).
pub(crate) fn pool_colour(rank: usize) -> [u8; 3] {
    match rank {
        0 | 1 => super::super::brand::skin().accent,
        2..=3 => [0xF0, 0xF4, 0xFA],
        _ => [0x7E, 0x8D, 0xA3],
    }
}

/// `value` folded into the smoothed `slot` (a reading after none is taken as it is).
fn ease(slot: &mut Option<f32>, value: Option<f32>) -> Option<f32> {
    *slot = match (*slot, value) {
        (Some(old), Some(new)) if old.is_finite() => Some(old + (new - old) * SMOOTH),
        (_, new) => new,
    };
    *slot
}

impl Taker {
    /// The figures now, of the frames `times` (oldest first) for an output `output`, reading only
    /// what `widgets` show (and what the header's warnings need).
    pub fn take(
        &mut self,
        times: &[f32],
        widgets: &[Widget],
        graph_len: usize,
        output: (u32, u32),
    ) -> Snapshot {
        let wants = |w: Widget| widgets.contains(&w);
        let mut s = Snapshot {
            rates: rates(times),
            output,
            ..Snapshot::default()
        };
        let now = Instant::now();
        let presents = super::super::perf::presents();
        let (each, name, _, streamline) = super::super::perf::generation();
        s.generation = (if each > 1 { each } else { 0 }, name);
        let shown = match (each > 1, streamline, self.presents) {
            (true, true, _) => s.rates.fps.map(|f| f * each as f32),
            (true, false, Some((at, count))) if now > at => presents
                .since(count)
                .map(|delta| delta as f32 / now.duration_since(at).as_secs_f32()),
            _ => None,
        };
        self.presents = Some((now, presents));
        let load = if wants(Widget::Cpu) {
            self.cpu_load()
        } else {
            None
        };
        let [fps, ms, shown_fps, busy_s, gpu_ms_s, cpu_s, cpu_ms_s] = &mut self.smooth;
        s.rates.fps = ease(fps, s.rates.fps);
        s.rates.frame_ms = ease(ms, s.rates.frame_ms);
        s.shown_fps = ease(shown_fps, shown);
        if wants(Widget::Graph) || wants(Widget::Fps) {
            s.graph = times[times.len().saturating_sub(graph_len)..].to_vec();
        }
        let (busy, copied, submit) = super::super::perf::seconds();
        s.gpu_busy = ease(busy_s, busy);
        s.gpu_ms = ease(
            gpu_ms_s,
            busy.zip(s.rates.frame_ms).map(|(b, ms)| b / 100.0 * ms),
        );
        s.copied_mb = copied;
        s.cpu_ms = ease(cpu_ms_s, submit);
        s.cpu_load = ease(cpu_s, load);
        // The card's memory and the pipelines are read whatever shows: the header warns of them.
        if let Some(g) = crate::host::host().and_then(|h| h.video_memory_groups()) {
            s.vram = Some((g[0][1], g[0][0]));
            s.vram_target = Some(crate::cardmem::figures().map_or(g[0][0], |f| f.target()));
        }
        let [made, loaded, making, waiting] = crate::pipeline::host_counts();
        s.pipelines = Some((made + loaded, making, waiting.saturating_sub(making)));
        let mut pools: Vec<(String, u64)> = Vec::new();
        if wants(Widget::VramPools) {
            use crate::hostmem::Place;
            pools = crate::hostmem::now()
                .largest(Place::Card)
                .into_iter()
                .map(|(p, bytes)| (p.name().to_owned(), bytes))
                .collect();
            pools.sort_by_key(|p| std::cmp::Reverse(p.1));
        }
        if wants(Widget::Ram) {
            s.commit = Some(crate::host::private_bytes());
            s.ram = system_memory();
        }
        self.remember(now, s.vram.map(|v| v.0), s.commit, pools);
        s.vram_delta = self.delta(|m| m.vram);
        s.commit_delta = self.delta(|m| m.commit);
        if let Some(last) = self.memory.back() {
            s.pools = last
                .pools
                .iter()
                .enumerate()
                .map(|(rank, (name, bytes))| Pool {
                    name: name.clone(),
                    bytes: *bytes,
                    colour: pool_colour(rank),
                    delta: self.delta(|m| m.pools.iter().find(|p| &p.0 == name).map(|p| p.1)),
                })
                .collect();
        }
        if wants(Widget::Upscaler) || wants(Widget::Resolution) {
            s.upscaler = crate::dlss::hud_upscaler();
            s.render = crate::dlss::hud_render_size().filter(|_| s.upscaler.is_some());
        }
        if wants(Widget::Clock) {
            s.clock = Some(local_time());
        }
        if wants(Widget::Session) {
            s.session = session_time();
        }
        s
    }

    /// Notes the memory read now, forgetting what is older than a minute (but the one reading
    /// before that, which the change is from).
    fn remember(
        &mut self,
        at: Instant,
        vram: Option<u64>,
        commit: Option<u64>,
        pools: Vec<(String, u64)>,
    ) {
        self.memory.push_back(Memory {
            at,
            vram,
            commit,
            pools,
        });
        while self.memory.len() > 2 && at.duration_since(self.memory[1].at) >= DELTA_OVER {
            self.memory.pop_front();
        }
    }

    /// The change of a memory figure since a minute ago (since the first reading under a
    /// minute), from [`DELTA_FROM`] of readings on.
    fn delta(&self, of: impl Fn(&Memory) -> Option<u64>) -> Option<i64> {
        let (first, last) = (self.memory.front()?, self.memory.back()?);
        if last.at.duration_since(first.at) < DELTA_FROM {
            return None;
        }
        Some(of(last)? as i64 - of(first)? as i64)
    }

    /// The PC's processor load since the last call, percent (none at the first).
    fn cpu_load(&mut self) -> Option<f32> {
        use windows_sys::Win32::Foundation::FILETIME;
        let (mut idle, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: three FILETIMEs of ours.
        if unsafe {
            windows_sys::Win32::System::Threading::GetSystemTimes(&mut idle, &mut kernel, &mut user)
        } == 0
        {
            return None;
        }
        let v = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
        let now = [v(idle), v(kernel), v(user)];
        let before = self.cpu.replace(now)?;
        let [idle, kernel, user] = [0, 1, 2].map(|i| now[i].saturating_sub(before[i]));
        // (The kernel's time holds the idle time.)
        let total = kernel + user;
        (total > 0).then(|| 100.0 * (1.0 - idle as f32 / total as f32).clamp(0.0, 1.0))
    }
}

/// The PC's memory in use and all of it, bytes.
fn system_memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a zeroed MEMORYSTATUSEX is valid; its length is set as the call asks.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: as above.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then(|| {
        (
            m.ullTotalPhys.saturating_sub(m.ullAvailPhys),
            m.ullTotalPhys,
        )
    })
}

/// How long the process has run: its age as the system gives it at the first call, counted on from
/// there, so that a change of the PC's clock does not move it. None when the system does not say.
fn session_time() -> Option<Duration> {
    static FIRST: std::sync::OnceLock<Option<(Instant, Duration)>> = std::sync::OnceLock::new();
    let (at, age) = (*FIRST.get_or_init(|| process_age().map(|age| (Instant::now(), age))))?;
    Some(age + at.elapsed())
}

/// The time since the process was created, by the system's clock.
fn process_age() -> Option<Duration> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user, mut now) = (zero, zero, zero, zero, zero);
    // SAFETY: our own process and valid out pointers.
    let ok = unsafe {
        GetSystemTimeAsFileTime(&mut now);
        GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user)
    };
    // (Counts of 100 ns.)
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    let age = ticks(now).checked_sub(ticks(created))?;
    (ok != 0).then(|| Duration::from_nanos(age.saturating_mul(100)))
}

/// Hours and minutes, local time.
fn local_time() -> (u8, u8) {
    // SAFETY: a plain query into a SYSTEMTIME of ours.
    let t = unsafe {
        let mut t = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        t
    };
    let t: windows_sys::Win32::Foundation::SYSTEMTIME = t;
    (t.wHour as u8, t.wMinute as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_time_counts_on_from_the_processes_start() {
        let first = session_time().expect("the process has a start");
        // (A test process is young: not the years an epoch mixed up would make.)
        assert!(first < Duration::from_secs(24 * 3600), "{first:?}");
        std::thread::sleep(Duration::from_millis(20));
        assert!(session_time().unwrap() >= first + Duration::from_millis(20));
    }

    #[test]
    fn rates_of_steady_and_uneven_frames() {
        assert_eq!(rates(&[]), Rates::default());
        // 200 frames of 10 ms: 100 fps everywhere, no hitch, every frame even.
        let steady = vec![10.0f32; 200];
        let r = rates(&steady);
        for v in [r.fps, r.low1, r.low01, r.min, r.avg, r.max] {
            assert!((v.unwrap() - 100.0).abs() < 0.01, "{r:?}");
        }
        assert!((r.frame_ms.unwrap() - 10.0).abs() < 1e-4);
        assert_eq!(
            (r.hitches_per_min, r.even_share, r.median_ms),
            (Some(0.0), Some(1.0), Some(10.0))
        );
        assert!(r.spread_ms.unwrap() < 1e-3);
        // One frame of 50 ms among them: the lows and the minimum fall, the last second does not
        // reach it when it is old; it is a hitch.
        let mut uneven = steady.clone();
        uneven[0] = 50.0;
        let r = rates(&uneven);
        assert!((r.fps.unwrap() - 100.0).abs() < 0.01);
        assert!((r.min.unwrap() - 20.0).abs() < 0.01);
        assert_eq!(r.longest_ms, Some(50.0));
        // The slowest 2 of 200 frames: 50 and 10 ms.
        assert!((r.low1.unwrap() - 1000.0 / 30.0).abs() < 0.01);
        assert!((r.low01.unwrap() - 20.0).abs() < 0.01);
        // One hitch in 2.04 s of frames: about 29 a minute.
        assert!((r.hitches_per_min.unwrap() - 60_000.0 / 2040.0).abs() < 0.1);
        assert!((r.even_share.unwrap() - 0.995).abs() < 1e-4);
        // Under 100 frames there is no low.
        assert_eq!(rates(&[16.0; 99]).low1, None);
    }

    #[test]
    fn smoothing_follows_a_change_without_jumping() {
        let mut slot = None;
        assert_eq!(ease(&mut slot, Some(60.0)), Some(60.0));
        let next = ease(&mut slot, Some(120.0)).unwrap();
        assert!(next > 60.0 && next < 120.0);
        for _ in 0..20 {
            ease(&mut slot, Some(120.0));
        }
        assert!((slot.unwrap() - 120.0).abs() < 0.01);
        assert_eq!(ease(&mut slot, None), None);
    }

    #[test]
    fn memory_changes_are_over_the_last_minute() {
        let mut t = Taker::default();
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        t.remember(at(0), Some(1000), Some(50), vec![("a".into(), 10)]);
        assert_eq!(t.delta(|m| m.vram), None);
        t.remember(at(30), Some(1500), Some(40), vec![("a".into(), 30)]);
        assert_eq!(t.delta(|m| m.vram), Some(500));
        assert_eq!(t.delta(|m| m.commit), Some(-10));
        assert_eq!(t.delta(|m| m.pools.first().map(|p| p.1)), Some(20));
        // Two minutes on, the change is from about a minute ago.
        for s in (60..=150).step_by(10) {
            t.remember(at(s), Some(2000 + s), None, Vec::new());
        }
        assert_eq!(t.delta(|m| m.vram), Some(60));
        assert_eq!(t.delta(|m| m.commit), None);
    }
}
