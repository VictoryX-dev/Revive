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

/// The pools' colours by their size: the two largest in the brand's cherry, the next in its
/// light, the rest in its muted grey (`super::paint` draws each pool's bar in it).
pub(crate) fn pool_colour(rank: usize) -> [u8; 3] {
    match rank {
        0 | 1 => super::config::BRAND,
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
    #[test]
    fn pool_colour_ranks_pools_by_size() {
        let brand = crate::overlay::hud::config::BRAND;
        assert_eq!(pool_colour(0), brand);
        assert_eq!(pool_colour(1), brand);
        assert_eq!(pool_colour(2), [0xF0, 0xF4, 0xFA]);
        assert_eq!(pool_colour(3), [0xF0, 0xF4, 0xFA]);
        assert_eq!(pool_colour(4), [0x7E, 0x8D, 0xA3]);
        assert_eq!(pool_colour(usize::MAX), [0x7E, 0x8D, 0xA3]);
    }

    #[test]
    fn rates_handle_short_windows_zeros_and_thresholds() {
        // Under 20 frames: no median, hitches, even share or spread; under 100: no lows.
        let r = rates(&[10.0; 19]);
        assert_eq!(
            (r.fps, r.frame_ms, r.avg, r.min, r.max),
            (
                Some(100.0),
                Some(10.0),
                Some(100.0),
                Some(100.0),
                Some(100.0)
            )
        );
        assert_eq!(
            (r.median_ms, r.hitches_per_min, r.even_share, r.spread_ms),
            (None, None, None, None)
        );
        assert_eq!((r.low1, r.low01, r.longest_ms), (None, None, None));
        // At 20 the spread and evenness appear.
        let r = rates(&[10.0; 20]);
        assert_eq!(
            (r.median_ms, r.hitches_per_min, r.even_share, r.spread_ms),
            (Some(10.0), Some(0.0), Some(1.0), Some(0.0))
        );
        // All-zero times: no rate, but the median and evenness still exist.
        let r = rates(&[0.0; 20]);
        assert_eq!(
            (r.fps, r.frame_ms, r.avg, r.min, r.max),
            (None, None, None, None, None)
        );
        assert_eq!(
            (r.median_ms, r.hitches_per_min, r.even_share, r.spread_ms),
            (Some(0.0), Some(0.0), Some(1.0), Some(0.0))
        );
        let r = rates(&[0.0; 100]);
        // 1000 / 0.001 in f32 (0.001 is not exact there): the 0.001 ms floor.
        assert!((r.low1.unwrap() - 1_000_000.0).abs() < 1.0, "{:?}", r.low1);
        assert!(
            (r.low01.unwrap() - 1_000_000.0).abs() < 1.0,
            "{:?}",
            r.low01
        );
        assert_eq!(r.longest_ms, Some(0.0));

        // A frame exactly twice the median is not a hitch; just over is.
        let mut at = vec![10.0f32; 20];
        at[0] = 20.0;
        assert_eq!(rates(&at).hitches_per_min, Some(0.0));
        at[0] = 20.01;
        let r = rates(&at);
        let hitches = r.hitches_per_min.unwrap();
        assert!(
            (hitches - 60_000.0 / (190.0 + 20.01)).abs() < 1e-2,
            "{hitches}"
        );
        // Exactly EVEN_MS from the median is even; just over is not.
        let mut even = vec![10.0f32; 20];
        even[0] = 12.0;
        assert_eq!(rates(&even).even_share, Some(1.0));
        even[0] = 12.01;
        assert_eq!(rates(&even).even_share, Some(0.95));

        // Half 10 ms and half 20 ms: the upper median (20), mean 15, spread 5.
        let mut split = vec![10.0f32; 10];
        split.extend([20.0f32; 10]);
        let r = rates(&split);
        assert_eq!(
            (r.median_ms, r.spread_ms, r.even_share, r.hitches_per_min),
            (Some(20.0), Some(5.0), Some(0.5), Some(0.0))
        );
        assert!((r.avg.unwrap() - 1000.0 / 15.0).abs() < 0.01);

        // The last second takes frames until the sum reaches 1000 ms, including the frame that does.
        let r = rates(&[5.0; 300]);
        assert_eq!((r.fps, r.frame_ms), (Some(200.0), Some(5.0)));
        let r = rates(&[10.0; 101]);
        assert_eq!((r.fps, r.frame_ms), (Some(100.0), Some(10.0)));
        let mut mixed = vec![100.0f32; 50];
        mixed.extend([10.0f32; 100]);
        let r = rates(&mixed);
        assert_eq!((r.fps, r.frame_ms), (Some(100.0), Some(10.0)));
        assert_eq!((r.min, r.max), (Some(10.0), Some(100.0)));
        assert!((r.avg.unwrap() - 25.0).abs() < 0.01);

        // 200 frames: the slowest hundredth is the mean of the two slowest, the thousandth the slowest.
        let mut slow = vec![10.0f32; 198];
        slow[0] = 50.0;
        slow[1] = 30.0;
        let r = rates(&slow);
        assert!((r.low1.unwrap() - 25.0).abs() < 0.01);
        assert!((r.low01.unwrap() - 20.0).abs() < 0.01);
        assert_eq!(r.longest_ms, Some(50.0));
        assert!((r.min.unwrap() - 20.0).abs() < 0.01);
        assert!((r.max.unwrap() - 100.0).abs() < 0.01);
    }

    #[test]
    fn smoothing_jumps_past_a_non_finite_reading() {
        let mut slot = Some(f32::NAN);
        assert_eq!(ease(&mut slot, Some(50.0)), Some(50.0));
        let mut slot = Some(100.0);
        assert!(ease(&mut slot, Some(f32::NAN)).unwrap().is_nan());
        assert_eq!(ease(&mut slot, Some(40.0)), Some(40.0));
    }

    #[test]
    fn memory_history_keeps_one_reading_before_the_minute() {
        let mut t = Taker::default();
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        // Under DELTA_FROM (10 s) there is no change yet; at exactly 10 s there is.
        t.remember(at(0), Some(100), Some(10), vec![("a".into(), 1)]);
        t.remember(at(9), Some(150), Some(15), vec![("a".into(), 2)]);
        assert_eq!((t.delta(|m| m.vram), t.delta(|m| m.commit)), (None, None));
        t.remember(at(10), Some(200), Some(20), vec![("a".into(), 4)]);
        assert_eq!(
            (t.delta(|m| m.vram), t.delta(|m| m.commit)),
            (Some(100), Some(10))
        );
        // A figure missing at either end has no change.
        assert_eq!(
            t.delta(|m| m.pools.iter().find(|p| p.0 == "b").map(|p| p.1)),
            None
        );
        t.remember(at(20), None, None, vec![("b".into(), 7)]);
        assert_eq!((t.delta(|m| m.vram), t.delta(|m| m.commit)), (None, None));

        // At 60 s after the 10 s reading, readings before it are dropped and the change is from it.
        t.remember(at(70), Some(500), Some(70), Vec::new());
        assert_eq!(
            (t.memory.len(), t.memory[0].at, t.memory[1].at),
            (3, at(10), at(20))
        );
        assert_eq!(
            (t.delta(|m| m.vram), t.delta(|m| m.commit)),
            (Some(300), Some(50))
        );
        // A minute after the 20 s reading it is dropped too; the base is the 70 s reading.
        t.remember(at(130), Some(900), Some(90), Vec::new());
        assert_eq!((t.memory[0].at, t.memory.len()), (at(70), 2));
        assert_eq!(
            (t.delta(|m| m.vram), t.delta(|m| m.commit)),
            (Some(400), Some(20))
        );
    }

    #[test]
    fn take_reads_the_wanted_widgets_and_eases_the_rates() {
        let mut t = Taker::default();
        let times = [10.0f32; 150];
        let s = t.take(&times, &[], 60, (1920, 1080));
        assert_eq!(s.output, (1920, 1080));
        assert_eq!((s.rates.fps, s.rates.frame_ms), (Some(100.0), Some(10.0)));
        assert_eq!(
            (s.rates.median_ms, s.rates.spread_ms),
            (Some(10.0), Some(0.0))
        );
        assert!(s.graph.is_empty());
        assert_eq!(s.shown_fps, None);
        assert_eq!(
            (s.gpu_busy, s.gpu_ms, s.cpu_load, s.cpu_ms),
            (None, None, None, None)
        );
        assert_eq!(s.copied_mb, None);
        assert_eq!(
            (s.commit, s.ram, s.vram_delta, s.commit_delta),
            (None, None, None, None)
        );
        assert!(s.pools.is_empty());
        assert_eq!((s.upscaler, s.render, s.clock), (None, None, None));
        assert_eq!(s.vram.is_some(), s.vram_target.is_some());
        let (each, name, _, _) = crate::overlay::perf::generation();
        assert_eq!(s.generation, (if each > 1 { each } else { 0 }, name));
        let [made, loaded, making, waiting] = crate::pipeline::host_counts();
        assert_eq!(
            s.pipelines,
            Some((made + loaded, making, waiting.saturating_sub(making)))
        );

        // Graph and clock: the graph is the tail of the frames, the clock a valid time of day.
        let s = t.take(
            &[1.0, 2.0, 3.0, 4.0, 5.0],
            &[Widget::Graph, Widget::Clock],
            3,
            (1280, 720),
        );
        assert_eq!(s.graph, vec![3.0, 4.0, 5.0]);
        let (h, m) = s.clock.unwrap();
        assert!(h < 24 && m < 60, "{h}:{m}");
        // 5 frames in 15 ms: 333.33 fps, eased from 100 at 0.45; mean 3 ms eased from 10.
        assert!(
            (s.rates.fps.unwrap() - 205.0).abs() < 0.01,
            "{:?}",
            s.rates.fps
        );
        assert!(
            (s.rates.frame_ms.unwrap() - 6.85).abs() < 0.01,
            "{:?}",
            s.rates.frame_ms
        );
        // Fps also asks for the graph; a graph longer than the frames takes them all; zero none.
        let s = t.take(&[1.0, 2.0, 3.0], &[Widget::Fps], 10, (1280, 720));
        assert_eq!(s.graph, vec![1.0, 2.0, 3.0]);
        let s = t.take(&[1.0, 2.0, 3.0], &[Widget::Graph], 0, (1280, 720));
        assert!(s.graph.is_empty());
        // No rate at all: the smoothed rate is cleared, not kept.
        let s = t.take(&[0.0; 30], &[], 60, (1280, 720));
        assert_eq!((s.rates.fps, s.rates.frame_ms), (None, None));

        // Memory: the process's commit and the PC's memory only with the RAM widget.
        let s = t.take(&times, &[Widget::Ram], 60, (1280, 720));
        assert!(s.commit.is_some());
        let (used, total) = s.ram.unwrap();
        assert!(total > 0 && used <= total, "{used} of {total}");

        // CPU load: no reading on the first call, a percentage on the next, none once not asked.
        let s = t.take(&times, &[Widget::Cpu], 60, (1280, 720));
        assert_eq!(s.cpu_load, None);
        let mut load = None;
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(50));
            let s = t.take(&times, &[Widget::Cpu], 60, (1280, 720));
            if let Some(v) = s.cpu_load {
                load = Some(v);
                break;
            }
        }
        let load = load.expect("a CPU load reading after waiting");
        assert!((0.0..=100.0).contains(&load), "{load}");
        let s = t.take(&times, &[], 60, (1280, 720));
        assert_eq!(s.cpu_load, None);

        // The upscaler and pool widgets ask the layer, which has nothing to report here.
        let s = t.take(
            &times,
            &[Widget::Upscaler, Widget::Resolution, Widget::VramPools],
            60,
            (1280, 720),
        );
        assert_eq!((s.upscaler, s.render), (None, None));
        assert!(s.pools.is_empty());
    }
}
