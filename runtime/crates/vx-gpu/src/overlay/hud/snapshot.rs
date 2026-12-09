//! The figures the HUD shows, taken by its painting thread a few times a second ([`Snapshot`]):
//! the frame times the present path noted (`super::Recorder`), and counts kept elsewhere
//! (atomics, the frame line's per-second figures, the system's memory and processor queries).
//! Nothing here runs on the present path.

use std::time::Instant;

use super::config::Widget;

/// A frame rate and the frame time it is the mean of.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Rates {
    /// The last second's rate and mean frame time.
    pub fps: Option<f32>,
    pub frame_ms: Option<f32>,
    /// The mean rates of the slowest hundredth and thousandth of the window's frames.
    pub low1: Option<f32>,
    pub low01: Option<f32>,
    /// The window's lowest (its longest frame's), mean and highest rate.
    pub min: Option<f32>,
    pub avg: Option<f32>,
    pub max: Option<f32>,
}

/// The rates of `times` (milliseconds, oldest first): the last second's, and the lows, the
/// lowest, mean and highest over all of them (the lows from 100 frames on).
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
    if let Some([one, tenth, _]) = super::super::perf::frame_lows(times.iter().copied()) {
        r.low1 = Some(1000.0 / one.max(0.001));
        r.low01 = Some(1000.0 / tenth.max(0.001));
    }
    if !times.is_empty() {
        let total: f32 = times.iter().sum();
        let longest = times.iter().copied().fold(0.0f32, f32::max);
        let shortest = times.iter().copied().fold(f32::INFINITY, f32::min);
        if total > 0.0 {
            r.avg = Some(times.len() as f32 * 1000.0 / total);
            r.min = Some(1000.0 / longest.max(0.001));
            r.max = Some(1000.0 / shortest.max(0.001));
        }
    }
    r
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
    /// The card's memory in use and its budget, bytes; the pools (name, bytes, colour) largest
    /// first.
    pub vram: Option<(u64, u64)>,
    pub pools: Vec<(String, u64, [u8; 3])>,
    /// The process's committed memory, and the PC's memory in use and all of it.
    pub commit: Option<u64>,
    pub ram: Option<(u64, u64)>,
    /// The upscaler answering and the part of the output it renders at; none for the title's own.
    pub upscaler: Option<(&'static str, f32)>,
    /// Frame generation: frames shown per title frame (0 off) and whose.
    pub generation: (u32, &'static str),
    /// The render size and the output size the upscaler makes; the back buffer's size.
    pub render: Option<((u32, u32), (u32, u32))>,
    pub output: (u32, u32),
    /// Host pipelines made or loaded, being made, and queued.
    pub pipelines: Option<(u64, u64, u64)>,
    /// Megabytes of title memory a frame copied.
    pub copied_mb: Option<f32>,
    /// Hours and minutes, local time.
    pub clock: Option<(u8, u8)>,
}

/// What the painting thread keeps from one snapshot to the next: the presents' count and the
/// processor's times at the last.
#[derive(Default)]
pub(super) struct Taker {
    presents: Option<(Instant, u64)>,
    cpu: Option<[u64; 3]>,
}

/// The pools' colours (`crate::hostmem`), from VictoryX's palette: its reds, whites and greys.
fn pool_colour(pool: crate::hostmem::Pool) -> [u8; 3] {
    use crate::hostmem::Pool;
    match pool {
        Pool::Streamed => [226, 18, 36],
        Pool::Textures => [246, 246, 246],
        Pool::Copies => [176, 178, 190],
        Pool::FedHeap => [255, 96, 86],
        Pool::Geometry => [190, 190, 194],
        Pool::RayTracing => [190, 40, 60],
        Pool::Bind => [255, 120, 110],
        Pool::FrameGen => [255, 150, 150],
        Pool::Sharpen => [214, 214, 222],
        Pool::Upload => [140, 30, 44],
        Pool::ReadBack => [120, 120, 135],
        Pool::Diagnostics => [90, 90, 105],
        Pool::AliasPool => [255, 190, 190],
    }
}

impl Taker {
    /// The figures now, of the frames `times` (oldest first) for an output `output`, reading only
    /// what `widgets` show.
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
        s.shown_fps = match (each > 1, streamline, self.presents) {
            (true, true, _) => s.rates.fps.map(|f| f * each as f32),
            (true, false, Some((at, count))) if now > at && presents >= count => {
                Some((presents - count) as f32 / now.duration_since(at).as_secs_f32())
            }
            _ => None,
        };
        self.presents = Some((now, presents));
        if wants(Widget::Graph) {
            s.graph = times[times.len().saturating_sub(graph_len)..].to_vec();
        }
        let (busy, copied, submit) = super::super::perf::seconds();
        s.gpu_busy = busy;
        s.gpu_ms = busy.zip(s.rates.frame_ms).map(|(b, ms)| b / 100.0 * ms);
        s.copied_mb = copied;
        s.cpu_ms = submit;
        if wants(Widget::Cpu) {
            s.cpu_load = self.cpu_load();
        }
        if wants(Widget::Vram) || wants(Widget::VramPools) {
            if let Some(g) = crate::host::host().and_then(|h| h.video_memory_groups()) {
                s.vram = Some((g[0][1], g[0][0]));
            }
            if wants(Widget::VramPools) {
                use crate::hostmem::Place;
                let a = crate::hostmem::now();
                s.pools = a
                    .largest(Place::Card)
                    .into_iter()
                    .map(|(p, bytes)| (p.name().to_owned(), bytes, pool_colour(p)))
                    .collect();
                s.pools.sort_by_key(|p| std::cmp::Reverse(p.1));
            }
        }
        if wants(Widget::Ram) {
            s.commit = Some(crate::host::private_bytes());
            s.ram = system_memory();
        }
        if wants(Widget::Upscaler) || wants(Widget::Resolution) {
            s.upscaler = crate::dlss::hud_upscaler();
            s.render = crate::dlss::hud_render_size().filter(|_| s.upscaler.is_some());
        }
        if wants(Widget::Pipelines) {
            let [made, loaded, making, waiting] = crate::pipeline::host_counts();
            s.pipelines = Some((made + loaded, making, waiting.saturating_sub(making)));
        }
        if wants(Widget::Clock) {
            s.clock = Some(local_time());
        }
        s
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
        // 200 frames of 10 ms: 100 fps everywhere.
        let steady = vec![10.0f32; 200];
        let r = rates(&steady);
        for v in [r.fps, r.low1, r.low01, r.min, r.avg, r.max] {
            assert!((v.unwrap() - 100.0).abs() < 0.01, "{r:?}");
        }
        assert!((r.frame_ms.unwrap() - 10.0).abs() < 1e-4);
        // One frame of 50 ms among them: the lows and the minimum fall, the last second does not
        // reach it when it is old.
        let mut uneven = steady.clone();
        uneven[0] = 50.0;
        let r = rates(&uneven);
        assert!((r.fps.unwrap() - 100.0).abs() < 0.01);
        assert!((r.min.unwrap() - 20.0).abs() < 0.01);
        // The slowest 2 of 200 frames: 50 and 10 ms.
        assert!((r.low1.unwrap() - 1000.0 / 30.0).abs() < 0.01);
        assert!((r.low01.unwrap() - 20.0).abs() < 0.01);
        // Under 100 frames there is no low.
        assert_eq!(rates(&[16.0; 99]).low1, None);
    }
}
