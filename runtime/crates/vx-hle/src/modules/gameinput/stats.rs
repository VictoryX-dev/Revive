//! Counts of input's way through the layer, two debug lines per report
//! (`vx_gpu::on_every_report`): the title's reading calls per
//! device and frame, what the gamepad readings it got were (age, how far
//! behind the newest), the poll thread's interval and its host calls, the
//! title's rumble calls, and the time from a change of pad state, as the
//! poll thread reads it, to the title's first read of it and to the
//! presents after.
//!
//! The title reads each pad device's
//! current reading once per input update and walks no pad history, so a
//! pad reading's age is the time since the pad last changed: it measures
//! staleness only while the pad moves. The time since the poll thread last
//! finished (`since poll`) is how old the host state behind any current
//! reading is.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::Duration;

use super::{DEVICES, PADS, PadState, now};

/// Samples kept per measure and report (the rest are only counted).
const CAP: usize = 1 << 14;
/// Changes followed to their pickup and presents, per device not yet read
/// by the title (a device the title does not read must not push out
/// another's).
const UNREAD: usize = 128;
/// States kept per pad device for matching another pad's (`trails`).
const KEPT: usize = 128;
/// How far back another pad's state is matched (microseconds).
const TRAIL_WINDOW_US: u64 = 10_000_000;
/// Pad devices: host slots and the keyboard's stand-in.
const PAD_DEVICES: usize = PADS + 1;

/// Values (microseconds or counts) since the last report.
#[derive(Default)]
struct Samples {
    values: Vec<u32>,
    count: u64,
    worst: u64,
}

impl Samples {
    fn add(&mut self, value: u64) {
        self.count += 1;
        self.worst = self.worst.max(value);
        if self.values.len() < CAP {
            self.values.push(value.min(u64::from(u32::MAX)) as u32);
        }
    }

    fn add_duration(&mut self, d: Duration) {
        self.add(d.as_micros() as u64);
    }

    /// Count, median and worst, and empties it.
    fn take(&mut self) -> (u64, u64, u64) {
        let mut values = std::mem::take(&mut self.values);
        let median = if values.is_empty() {
            0
        } else {
            let mid = values.len() / 2;
            *values.select_nth_unstable(mid).1 as u64
        };
        let out = (self.count, median, self.worst);
        self.count = 0;
        self.worst = 0;
        out
    }

    /// "median/worst ms" of microsecond samples, or "-" with none.
    fn ms(&mut self) -> String {
        match self.take() {
            (0, ..) => "-".into(),
            (_, median, worst) => format!("{:.1}/{:.1}", median as f64 / 1e3, worst as f64 / 1e3),
        }
    }

    /// "median/worst" of plain counts, or "-" with none.
    fn plain(&mut self) -> String {
        match self.take() {
            (0, ..) => "-".into(),
            (_, median, worst) => format!("{median}/{worst}"),
        }
    }
}

/// The reading functions the title may call, by the table's order.
#[derive(Clone, Copy)]
pub(super) enum Call {
    Current = 0,
    Next = 1,
    Previous = 2,
    Temporal = 3,
}
const CALLS: usize = 4;
const CALL_NAMES: [&str; CALLS] = ["current", "next", "previous", "temporal"];

/// One device's calls (slot `DEVICES`: calls naming no device).
#[derive(Default, Clone, Copy)]
struct Calls {
    total: [u64; CALLS],
    /// The frame the counts below are for.
    frame: u64,
    in_frame: [u32; CALLS],
    /// The most in one frame.
    most: [u32; CALLS],
    /// Answers other than a reading: not found, reference too old.
    not_found: u64,
    too_old: u64,
}

impl Calls {
    fn count(&mut self, call: Call, frame: u64) {
        if frame != self.frame {
            self.frame = frame;
            self.in_frame = [0; CALLS];
        }
        let i = call as usize;
        self.total[i] += 1;
        self.in_frame[i] += 1;
        self.most[i] = self.most[i].max(self.in_frame[i]);
    }
}

/// A change of a pad's state the poll thread read, followed to the title's
/// first read of it (or of a newer one) and to the presents after.
struct Change {
    device: usize,
    sequence: u64,
    at: u64,
    frame: u64,
    /// Presents since the change.
    presents: u32,
    /// When the title first read it (or a newer reading): time, frame, and
    /// the presents since.
    picked: Option<(u64, u64, u32)>,
}

#[derive(Default)]
struct Stats {
    calls: [Calls; DEVICES + 1],
    timestamps: u64,
    /// Gamepad readings handed out: now minus their timestamp, and how many
    /// readings the device has had since.
    age: Samples,
    behind: Samples,
    /// At each current gamepad reading handed out: time since the poll
    /// thread last finished.
    since_poll: Samples,
    threads: Vec<ThreadId>,
    /// The poll thread: start to start; its wait for the host lock; the
    /// keyboard's query; XInputGetState on a connected slot, and on an
    /// empty one.
    interval: Samples,
    poll_wait: Samples,
    keys: Samples,
    get_state: Samples,
    get_state_empty: Samples,
    /// Rumble: XInputSetState, and the title's wait for the host lock.
    set_state: Samples,
    rumble_wait: Samples,
    rumbles: u64,
    /// Changes: to the title's first read (time, frames begun), to the next
    /// present (time, frames begun), from the first read to the first and
    /// second present after it.
    followed: VecDeque<Change>,
    to_pickup: Samples,
    to_pickup_frames: Samples,
    to_present: Samples,
    to_present_frames: Samples,
    pickup_to_first: Samples,
    pickup_to_second: Samples,
    /// Pad readings made per pad device, and those no longer followed
    /// because `UNREAD` newer ones of the device were not read yet; each one's recent active states
    /// (a button held or a stick or trigger past a quarter) and when; for
    /// each ordered pair, how long after one pad had a state the other
    /// reached the same: two devices of one controller, one late.
    made: [u64; PAD_DEVICES],
    dropped: [u64; PAD_DEVICES],
    recent: [VecDeque<(PadState, u64)>; PAD_DEVICES],
    trails: [[Samples; PAD_DEVICES]; PAD_DEVICES],
    last_poll_start: u64,
    last_frame: u64,
}

static STATS: LazyLock<Mutex<Stats>> = LazyLock::new(Mutex::default);
/// When the poll thread last finished reading the host, by `now`.
static POLLED: AtomicU64 = AtomicU64::new(0);

fn stats() -> MutexGuard<'static, Stats> {
    STATS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn frame() -> u64 {
    vx_gpu::frame::current()
}

/// Whether debug logging is enabled, so input statistics will ever be reported.
#[inline]
fn collecting() -> bool {
    tracing::enabled!(tracing::Level::DEBUG)
}

/// Records a host pad slot's packet-number change and step rise.
pub(super) fn host_packet(slot: usize, steps: u32) {
    if !collecting() {
        return;
    }
    super::HOST_PACKETS[slot].fetch_add(1, Ordering::Relaxed);
    super::HOST_PACKET_STEPS[slot].fetch_add(u64::from(steps), Ordering::Relaxed);
}

/// A reading call of the title's on `device` (`None`: none named).
pub(super) fn call(call: Call, device: Option<usize>) {
    if !collecting() {
        return;
    }
    let frame = frame();
    stats().calls[device.unwrap_or(DEVICES).min(DEVICES)].count(call, frame);
}

/// What a reading call answered instead of a reading.
pub(super) fn failed(device: Option<usize>, too_old: bool) {
    if !collecting() {
        return;
    }
    let mut s = stats();
    let c = &mut s.calls[device.unwrap_or(DEVICES).min(DEVICES)];
    if too_old {
        c.too_old += 1;
    } else {
        c.not_found += 1;
    }
}

pub(super) fn timestamp() {
    if !collecting() {
        return;
    }
    stats().timestamps += 1;
}

/// A gamepad reading handed out: its device, sequence and timestamp, the
/// device's newest sequence, and whether it was the current reading.
pub(super) fn pad_reading(device: usize, sequence: u64, timestamp: u64, newest: u64, current: bool) {
    if !collecting() {
        return;
    }
    let at = now();
    let frame = frame();
    let me = std::thread::current().id();
    let mut s = stats();
    s.age.add(at.saturating_sub(timestamp));
    s.behind.add(newest.saturating_sub(sequence));
    if !current {
        return;
    }
    s.since_poll.add(at.saturating_sub(POLLED.load(Ordering::Relaxed)));
    if s.threads.len() < 16 && !s.threads.contains(&me) {
        s.threads.push(me);
    }
    let s = &mut *s;
    for c in s.followed.iter_mut() {
        if c.device == device && c.sequence <= sequence && c.picked.is_none() {
            c.picked = Some((at, frame, 0));
            s.to_pickup.add(at.saturating_sub(c.at));
            s.to_pickup_frames.add(frame.saturating_sub(c.frame));
        }
    }
}

/// The poll thread begins a poll.
pub(super) fn poll_begins() {
    if !collecting() {
        return;
    }
    let at = now();
    let mut s = stats();
    if s.last_poll_start != 0 {
        let interval = at.saturating_sub(s.last_poll_start);
        s.interval.add(interval);
    }
    s.last_poll_start = at;
}

/// The poll thread waited `wait` for the host lock and the keyboard's query
/// took `keys`.
pub(super) fn poll_host(wait: Duration, keys: Duration) {
    if !collecting() {
        return;
    }
    let mut s = stats();
    s.poll_wait.add_duration(wait);
    s.keys.add_duration(keys);
}

/// The poll thread has read the host and recorded what changed.
pub(super) fn polled() {
    if !collecting() {
        return;
    }
    POLLED.store(now(), Ordering::Relaxed);
}

/// One XInputGetState: how long, and whether the slot had a pad.
pub(super) fn get_state(took: Duration, connected: bool) {
    if !collecting() {
        return;
    }
    let mut s = stats();
    if connected {
        s.get_state.add_duration(took);
    } else {
        s.get_state_empty.add_duration(took);
    }
}

/// One XInputSetState.
pub(super) fn set_state(took: Duration) {
    if !collecting() {
        return;
    }
    stats().set_state.add_duration(took);
}

/// The title's rumble call took `wait` (it leaves the levels for the rumble thread).
pub(super) fn rumble(wait: Duration) {
    if !collecting() {
        return;
    }
    let mut s = stats();
    s.rumbles += 1;
    s.rumble_wait.add_duration(wait);
}

/// A state worth matching across devices: not at rest.
fn active(p: &PadState) -> bool {
    p.buttons != 0
        || [p.left_trigger, p.right_trigger, p.left_x, p.left_y, p.right_x, p.right_y]
            .iter()
            .any(|v| v.abs() > 0.25)
}

/// The same state, to a few hundredths on each axis.
fn same(a: &PadState, b: &PadState) -> bool {
    let axes = |p: &PadState| [p.left_trigger, p.right_trigger, p.left_x, p.left_y, p.right_x, p.right_y];
    a.buttons == b.buttons && axes(a).iter().zip(axes(b)).all(|(x, y)| (x - y).abs() < 0.03)
}

/// The poll thread made a gamepad reading: the pad's state changed.
pub(super) fn changed(device: usize, sequence: u64, at: u64, state: &PadState) {
    if !collecting() {
        return;
    }
    if device >= PAD_DEVICES {
        return;
    }
    let frame = frame();
    let mut s = stats();
    {
        s.made[device] += 1;
        if active(state) {
            let s = &mut *s;
            for other in (0..PAD_DEVICES).filter(|&o| o != device) {
                let found = s.recent[other]
                    .iter()
                    .rev()
                    .take_while(|(_, then)| at.saturating_sub(*then) <= TRAIL_WINDOW_US)
                    .find(|(p, _)| same(p, state));
                if let Some((_, then)) = found {
                    s.trails[device][other].add(at.saturating_sub(*then));
                }
            }
            let recent = &mut s.recent[device];
            if recent.len() == KEPT {
                recent.pop_front();
            }
            recent.push_back((*state, at));
        }
    }
    let mut unread = s.followed.iter().filter(|c| c.device == device && c.picked.is_none());
    if unread.clone().count() >= UNREAD
        && let Some(oldest) = unread.next().map(|c| c.sequence)
    {
        s.followed.retain(|c| !(c.device == device && c.sequence == oldest));
        s.dropped[device] += 1;
    }
    s.followed.push_back(Change {
        device,
        sequence,
        at,
        frame,
        presents: 0,
        picked: None,
    });
}

/// After each present (`vx_gpu::queue::on_present`).
pub(super) fn presented() {
    if !collecting() {
        return;
    }
    let at = now();
    let frame = frame();
    let mut s = stats();
    let s = &mut *s;
    for c in s.followed.iter_mut() {
        c.presents += 1;
        if c.presents == 1 {
            s.to_present.add(at.saturating_sub(c.at));
            s.to_present_frames.add(frame.saturating_sub(c.frame));
        }
        if let Some((picked, _, n)) = &mut c.picked {
            *n += 1;
            match *n {
                1 => s.pickup_to_first.add(at.saturating_sub(*picked)),
                2 => s.pickup_to_second.add(at.saturating_sub(*picked)),
                _ => {}
            }
        }
    }
    // Done with: read, and its second present after.
    s.followed
        .retain(|c| !matches!(c.picked, Some((_, _, n)) if n >= 2));
}

/// The report's line (`vx_gpu::on_every_report`).
pub(super) fn report() {
    if !collecting() {
        return;
    }
    let packets: Vec<u64> =
        super::HOST_PACKETS.iter().map(|n| n.swap(0, std::sync::atomic::Ordering::Relaxed)).collect();
    let steps: Vec<u64> =
        super::HOST_PACKET_STEPS.iter().map(|n| n.swap(0, std::sync::atomic::Ordering::Relaxed)).collect();
    tracing::debug!(
        "host pads since the last line: packet number changes per slot {packets:?}, its rise per slot {steps:?} \
         (a rise above the changes: several changes of the host's state between two polls); a host pad used since \
         the start: {}",
        super::HOST_PAD_USED.load(std::sync::atomic::Ordering::Relaxed),
    );
    let frame = frame();
    let mut s = stats();
    let s = &mut *s;
    let frames = frame.saturating_sub(s.last_frame).max(1);
    s.last_frame = frame;
    let mut devices = String::new();
    for (i, c) in s.calls.iter_mut().enumerate() {
        if c.total.iter().all(|&n| n == 0) && c.not_found == 0 && c.too_old == 0 {
            continue;
        }
        let name = if i == DEVICES {
            "none named".to_string()
        } else {
            format!("device {i}")
        };
        let per: Vec<String> = (0..CALLS)
            .filter(|&k| c.total[k] != 0)
            .map(|k| {
                format!(
                    "{} {:.2}/frame (most {})",
                    CALL_NAMES[k],
                    c.total[k] as f64 / frames as f64,
                    c.most[k]
                )
            })
            .collect();
        devices.push_str(&format!(
            "; {name}: {}, not found {}, reference too old {}",
            per.join(", "),
            c.not_found,
            c.too_old
        ));
        let frame = c.frame;
        *c = Calls {
            frame,
            ..Calls::default()
        };
    }
    let threads = std::mem::take(&mut s.threads).len();
    let mut made = Vec::new();
    for i in 0..PAD_DEVICES {
        let (n, dropped) = (std::mem::take(&mut s.made[i]), std::mem::take(&mut s.dropped[i]));
        if n != 0 || dropped != 0 {
            let unread = s.followed.iter().filter(|c| c.device == i && c.picked.is_none()).count();
            made.push(format!(
                "device {i} {n} ({unread} not read by the title yet, {dropped} no longer followed)"
            ));
        }
    }
    let mut trails = Vec::new();
    for (late, row) in s.trails.iter_mut().enumerate() {
        for (early, t) in row.iter_mut().enumerate() {
            let n = t.count;
            if n != 0 {
                trails.push(format!("device {late} after device {early} {} ms ({n})", t.ms()));
            }
        }
    }
    let empty_calls = s.get_state_empty.count;
    tracing::debug!(
        "input over {frames} frames: reading calls{devices}{}; GetCurrentTimestamp {}; gamepad readings \
         handed out: age {} ms, readings behind the newest {}, since the poll thread last read the host {} ms \
         (median/worst; current readings from {threads} threads); poll thread: interval {} ms, its wait for \
         the host lock {} ms, keyboard query {} ms, XInputGetState {} ms on a pad, {} on an empty slot on a thread of its own ({} calls); \
         rumble: {:.2} calls/frame, XInputSetState {} ms on the rumble thread, the call itself {} ms; pad changes by device: \
         {}; the same active state reached by another pad later: {}; from a change: to the title's first read {} ms ({} frames \
         begun), to the next present {} ms ({} frames begun), the first read to the first present after it {} ms, \
         to the second {} ms",
        if devices.is_empty() { ": none" } else { "" },
        std::mem::take(&mut s.timestamps),
        s.age.ms(),
        s.behind.plain(),
        s.since_poll.ms(),
        s.interval.ms(),
        s.poll_wait.ms(),
        s.keys.ms(),
        s.get_state.ms(),
        s.get_state_empty.ms(),
        empty_calls,
        std::mem::take(&mut s.rumbles) as f64 / frames as f64,
        s.set_state.ms(),
        s.rumble_wait.ms(),
        if made.is_empty() { "none".into() } else { made.join(", ") },
        if trails.is_empty() { "none".into() } else { trails.join(", ") },
        s.to_pickup.ms(),
        s.to_pickup_frames.plain(),
        s.to_present.ms(),
        s.to_present_frames.plain(),
        s.pickup_to_first.ms(),
        s.pickup_to_second.ms(),
    );
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tracing::span::{Attributes, Id, Record};

    use super::*;

    struct Lines(Arc<Mutex<Vec<String>>>, tracing::Level);

    impl tracing::Subscriber for Lines {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= self.1
        }

        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }

        fn record(&self, _: &Id, _: &Record<'_>) {}

        fn record_follows_from(&self, _: &Id, _: &Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            struct Text(String);
            impl tracing::field::Visit for Text {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            let mut text = Text(String::new());
            event.record(&mut text);
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(text.0);
        }

        fn enter(&self, _: &Id) {}

        fn exit(&self, _: &Id) {}
    }

    fn serial() -> MutexGuard<'static, ()> {
        static SERIAL: Mutex<()> = Mutex::new(());
        SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[derive(Debug, PartialEq)]
    struct Snapshot {
        calls: [([u64; CALLS], u64, [u32; CALLS], [u32; CALLS], u64, u64); DEVICES + 1],
        timestamps: u64,
        age: u64,
        behind: u64,
        since_poll: u64,
        threads: usize,
        interval: u64,
        poll_wait: u64,
        keys: u64,
        get_state: u64,
        get_state_empty: u64,
        set_state: u64,
        rumble_wait: u64,
        rumbles: u64,
        followed: usize,
        to_pickup: u64,
        to_pickup_frames: u64,
        to_present: u64,
        to_present_frames: u64,
        pickup_to_first: u64,
        pickup_to_second: u64,
        made: [u64; PAD_DEVICES],
        dropped: [u64; PAD_DEVICES],
        recent: [usize; PAD_DEVICES],
        trails: [[u64; PAD_DEVICES]; PAD_DEVICES],
        last_poll_start: u64,
        last_frame: u64,
        polled: u64,
        host_packets: [u64; PADS],
        host_packet_steps: [u64; PADS],
    }

    impl Snapshot {
        fn capture() -> Self {
            let s = stats();
            Self {
                calls: std::array::from_fn(|i| {
                    let c = s.calls[i];
                    (c.total, c.frame, c.in_frame, c.most, c.not_found, c.too_old)
                }),
                timestamps: s.timestamps,
                age: s.age.count,
                behind: s.behind.count,
                since_poll: s.since_poll.count,
                threads: s.threads.len(),
                interval: s.interval.count,
                poll_wait: s.poll_wait.count,
                keys: s.keys.count,
                get_state: s.get_state.count,
                get_state_empty: s.get_state_empty.count,
                set_state: s.set_state.count,
                rumble_wait: s.rumble_wait.count,
                rumbles: s.rumbles,
                followed: s.followed.len(),
                to_pickup: s.to_pickup.count,
                to_pickup_frames: s.to_pickup_frames.count,
                to_present: s.to_present.count,
                to_present_frames: s.to_present_frames.count,
                pickup_to_first: s.pickup_to_first.count,
                pickup_to_second: s.pickup_to_second.count,
                made: s.made,
                dropped: s.dropped,
                recent: std::array::from_fn(|i| s.recent[i].len()),
                trails: std::array::from_fn(|i| std::array::from_fn(|j| s.trails[i][j].count)),
                last_poll_start: s.last_poll_start,
                last_frame: s.last_frame,
                polled: POLLED.load(Ordering::Relaxed),
                host_packets: std::array::from_fn(|i| {
                    super::super::HOST_PACKETS[i].load(Ordering::Relaxed)
                }),
                host_packet_steps: std::array::from_fn(|i| {
                    super::super::HOST_PACKET_STEPS[i].load(Ordering::Relaxed)
                }),
            }
        }
    }

    #[test]
    fn info_level_skips_stats_collection_and_report_without_panicking() {
        let _serial = serial();
        let before = Snapshot::capture();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let active_pad = PadState { buttons: 1, ..Default::default() };
        let idle_pad = PadState::default();

        tracing::subscriber::with_default(Lines(lines.clone(), tracing::Level::INFO), || {
            assert!(!collecting());
            let mut packets = super::super::Packets::default();
            packets.read(0, 1, 0, &idle_pad);
            packets.read(0, 4, 0, &idle_pad);
            poll_begins();
            poll_begins();
            poll_host(Duration::from_millis(1), Duration::from_millis(2));
            polled();
            get_state(Duration::from_millis(3), true);
            get_state(Duration::from_millis(4), false);
            set_state(Duration::from_millis(5));
            rumble(Duration::from_millis(6));
            call(Call::Current, Some(0));
            failed(Some(0), false);
            failed(Some(0), true);
            timestamp();
            changed(0, 900, 100, &active_pad);
            pad_reading(0, 900, 50, 900, true);
            presented();
            report();
        });

        assert!(lines.lock().unwrap_or_else(PoisonError::into_inner).is_empty());
        assert_eq!(Snapshot::capture(), before);
    }

    #[test]
    fn debug_level_collects_stats_and_emits_report_lines() {
        let _serial = serial();
        for c in &super::super::HOST_PACKETS {
            c.store(0, Ordering::Relaxed);
        }
        for c in &super::super::HOST_PACKET_STEPS {
            c.store(0, Ordering::Relaxed);
        }
        let lines = Arc::new(Mutex::new(Vec::new()));
        let active_pad = PadState { buttons: 1, ..Default::default() };
        let idle_pad = PadState::default();

        tracing::subscriber::with_default(Lines(lines.clone(), tracing::Level::DEBUG), || {
            assert!(collecting());
            let mut packets = super::super::Packets::default();
            packets.read(0, 10, 0, &idle_pad);
            packets.read(0, 13, 0, &idle_pad);
            poll_begins();
            poll_begins();
            poll_host(Duration::from_millis(1), Duration::from_millis(2));
            polled();
            get_state(Duration::from_millis(3), true);
            get_state(Duration::from_millis(4), false);
            set_state(Duration::from_millis(5));
            rumble(Duration::from_millis(6));
            call(Call::Current, Some(0));
            failed(Some(0), false);
            timestamp();
            let change_at = now().saturating_sub(1_000);
            changed(0, 1, change_at, &active_pad);
            pad_reading(0, 1, change_at, 1, true);
            presented();
            presented();
            report();
        });

        let lines = lines.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(lines.len(), 2, "{lines:#?}");
        assert!(
            lines[0].starts_with("host pads since the last line: "),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains("packet number changes per slot [2,"),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains("its rise per slot [3,"),
            "{}",
            lines[0]
        );
        assert!(lines[1].starts_with("input over "), "{}", lines[1]);
        assert!(
            lines[1].contains("device 0: current 1.00/frame (most 1), not found 1, reference too old 0"),
            "{}",
            lines[1]
        );
        assert!(lines[1].contains("GetCurrentTimestamp 1;"), "{}", lines[1]);
        assert!(
            lines[1].contains("pad changes by device: device 0 1 (0 not read by the title yet, 0 no longer followed);"),
            "{}",
            lines[1]
        );
        assert!(
            lines[1].contains("from a change: to the title's first read "),
            "{}",
            lines[1]
        );
    }
    fn reset() {
        *stats() = Stats::default();
        POLLED.store(0, Ordering::Relaxed);
        for c in &super::super::HOST_PACKETS {
            c.store(0, Ordering::Relaxed);
        }
        for c in &super::super::HOST_PACKET_STEPS {
            c.store(0, Ordering::Relaxed);
        }
    }

    fn debug_lines(f: impl FnOnce()) -> Vec<String> {
        let lines = Arc::new(Mutex::new(Vec::new()));
        tracing::subscriber::with_default(Lines(lines.clone(), tracing::Level::DEBUG), || f());
        std::mem::take(&mut *lines.lock().unwrap_or_else(PoisonError::into_inner))
    }

    #[test]
    fn samples_median_cap_saturation_and_formats() {
        let mut s = Samples::default();
        assert_eq!(s.take(), (0, 0, 0));
        assert_eq!(s.ms(), "-");
        assert_eq!(s.plain(), "-");

        s.add(1_000);
        s.add(3_000);
        s.add(2_000);
        assert_eq!(s.count, 3);
        assert_eq!(s.ms(), "2.0/3.0");
        assert_eq!((s.count, s.worst, s.values.len()), (0, 0, 0));
        s.add(500);
        s.add(1_000);
        s.add(2_000);
        s.add(3_000);
        s.add(4_000);
        assert_eq!(s.take(), (5, 2_000, 4_000));
        assert_eq!((s.count, s.worst, s.values.len()), (0, 0, 0));
        s.add(7);
        s.add(9);
        s.add(8);
        assert_eq!(s.plain(), "8/9");
        s.add(10);
        s.add(20);
        s.add(30);
        s.add(40);
        assert_eq!(s.take(), (4, 30, 40));

        // Worst is kept whole; the stored sample saturates to u32::MAX.
        s.add(u64::MAX);
        assert_eq!(s.take(), (1, u32::MAX as u64, u64::MAX));

        s.add_duration(Duration::from_micros(1_500));
        assert_eq!(s.ms(), "1.5/1.5");

        // Past CAP samples are counted and worst-ed, not stored.
        for v in 1..=CAP as u64 + 5 {
            s.add(v);
        }
        assert_eq!(s.count, CAP as u64 + 5);
        assert_eq!(s.values.len(), CAP);
        let (count, median, worst) = s.take();
        assert_eq!((count, worst), (CAP as u64 + 5, CAP as u64 + 5));
        // values are 1..=CAP; the upper median is CAP / 2 + 1.
        assert_eq!(median, CAP as u64 / 2 + 1);
    }

    #[test]
    fn calls_count_per_frame_and_keep_the_most_in_one() {
        let mut c = Calls::default();
        c.count(Call::Current, 7);
        c.count(Call::Current, 7);
        c.count(Call::Next, 7);
        assert_eq!(
            (c.total, c.frame, c.in_frame, c.most),
            ([2, 1, 0, 0], 7, [2, 1, 0, 0], [2, 1, 0, 0])
        );
        // A new frame resets the in-frame counts but keeps the most and the totals.
        c.count(Call::Current, 8);
        assert_eq!(
            (c.total, c.frame, c.in_frame, c.most),
            ([3, 1, 0, 0], 8, [1, 0, 0, 0], [2, 1, 0, 0])
        );
        c.count(Call::Temporal, 8);
        c.count(Call::Temporal, 8);
        c.count(Call::Temporal, 8);
        assert_eq!((c.total, c.most), ([3, 1, 0, 3], [2, 1, 0, 3]));
    }

    fn axis_state(v: f32, which: usize) -> PadState {
        let mut p = PadState::default();
        match which {
            0 => p.left_trigger = v,
            1 => p.right_trigger = v,
            2 => p.left_x = v,
            3 => p.left_y = v,
            4 => p.right_x = v,
            _ => p.right_y = v,
        }
        p
    }

    #[test]
    fn active_uses_a_quarter_and_same_a_thirty_milli_tolerance() {
        let idle = PadState::default();
        assert!(!active(&idle));
        assert!(active(&PadState { buttons: 1, ..idle }));
        for which in 0..6 {
            assert!(
                !active(&axis_state(0.25, which)),
                "0.25 is not past a quarter"
            );
            assert!(active(&axis_state(0.26, which)));
            assert!(!active(&axis_state(-0.25, which)));
            assert!(active(&axis_state(-0.26, which)));
        }
        assert!(same(&idle, &idle));
        assert!(!same(&idle, &PadState { buttons: 1, ..idle }));
        let near = PadState {
            left_x: 0.02,
            ..idle
        };
        assert!(same(&idle, &near));
        let off = PadState {
            left_x: 0.03,
            ..idle
        };
        assert!(!same(&idle, &off));
        let both = PadState {
            buttons: 4,
            right_y: 0.9,
            ..idle
        };
        let both2 = PadState {
            buttons: 4,
            right_y: 0.88,
            ..idle
        };
        assert!(same(&both, &both2));
    }

    #[test]
    fn changed_follows_trails_keeps_128_and_drops_the_oldest_unread() {
        let _serial = serial();
        reset();
        let active = PadState {
            buttons: 1,
            ..Default::default()
        };
        let two = PadState {
            buttons: 2,
            ..Default::default()
        };
        let idle = PadState::default();

        debug_lines(|| {
            // A state reached by another device within the window records how much later.
            changed(0, 1, 1_000, &active);
            assert_eq!(stats().made[0], 1);
            assert_eq!(stats().recent[0].len(), 1);
            changed(1, 1, 5_000, &active);
            {
                let s = stats();
                assert_eq!(
                    (s.trails[1][0].count, s.trails[1][0].values.clone()),
                    (1, vec![4_000])
                );
                assert_eq!(
                    s.trails[0][1].count, 0,
                    "device 0's state came before device 1's"
                );
                assert_eq!(s.followed.len(), 2);
                let c = s.followed.back().unwrap();
                assert_eq!(
                    (c.device, c.sequence, c.at, c.frame, c.presents),
                    (1, 1, 5_000, 0, 0)
                );
                assert!(c.picked.is_none());
            }
            // Exactly TRAIL_WINDOW_US later still matches; one microsecond past does not.
            changed(0, 2, 10_005_000, &active);
            {
                let s = stats();
                assert_eq!(
                    (s.trails[0][1].count, s.trails[0][1].values.clone()),
                    (1, vec![10_000_000])
                );
            }
            changed(0, 3, 20_005_001, &active);
            assert_eq!(stats().trails[0][1].count, 1);
            // An idle state is made but not kept for matching.
            let kept_before = stats().recent[0].len();
            changed(0, 4, 20_005_002, &idle);
            assert_eq!(stats().recent[0].len(), kept_before);
            assert_eq!(stats().made[0], 4);
        });

        // KEPT: 130 active states on device 2 keep the last 128.
        reset();
        debug_lines(|| {
            for i in 0..130u64 {
                changed(2, i + 1, 1_000 + i, &two);
            }
            let s = stats();
            assert_eq!(s.made[2], 130);
            assert_eq!(s.recent[2].len(), KEPT);
            assert_eq!(
                (
                    s.recent[2].front().unwrap().1,
                    s.recent[2].back().unwrap().1
                ),
                (1_002, 1_129)
            );
            // UNREAD: the 129th and 130th unread changes of device 2 drop its oldest two.
            assert_eq!(s.dropped[2], 2);
            let unread: Vec<u64> = s
                .followed
                .iter()
                .filter(|c| c.device == 2)
                .map(|c| c.sequence)
                .collect();
            assert_eq!(unread.len(), UNREAD);
            assert_eq!((unread[0], unread[unread.len() - 1]), (3, 130));
            // Device 2's states never matched device 0 or 1 (different buttons).
            assert_eq!((s.trails[2][0].count, s.trails[2][1].count), (0, 0));
        });

        // Another device's unread change is not dropped by device 2's overflow, and a device
        // past the pad devices is ignored.
        reset();
        debug_lines(|| {
            changed(4, 7, 5_000, &idle);
            for i in 0..UNREAD as u64 {
                changed(2, i + 1, 1_000 + i, &two);
            }
            assert_eq!(stats().dropped[2], 0);
            changed(2, 999, 9_000, &two);
            {
                let s = stats();
                assert_eq!(s.dropped[2], 1);
                let of4: Vec<u64> = s
                    .followed
                    .iter()
                    .filter(|c| c.device == 4)
                    .map(|c| c.sequence)
                    .collect();
                assert_eq!(of4, vec![7]);
                assert_eq!(s.dropped[4], 0);
            }
            let (made, followed) = {
                let s = stats();
                (s.made, s.followed.len())
            };
            changed(PAD_DEVICES, 1, 0, &active);
            {
                let s = stats();
                assert_eq!((s.made, s.followed.len()), (made, followed));
            }
        });
        reset();
    }

    #[test]
    fn pad_reading_pickup_presents_and_report_reset() {
        let _serial = serial();
        reset();
        let active = PadState {
            buttons: 1,
            ..Default::default()
        };
        let _ = now();
        std::thread::sleep(Duration::from_millis(10));
        let lines = debug_lines(|| {
            polled();
            // Two unpicked changes on device 0; a reading older than the first picks neither.
            changed(0, 10, now().saturating_sub(5_000), &active);
            changed(0, 12, now().saturating_sub(4_000), &active);
            pad_reading(0, 10, now().saturating_sub(7_000), 13, false);
            {
                let s = stats();
                assert_eq!((s.age.count, s.age.worst >= 7_000), (1, true));
                assert_eq!((s.behind.count, s.behind.worst), (1, 3));
                assert_eq!((s.since_poll.count, s.threads.len()), (0, 0));
                assert!(s.followed.iter().all(|c| c.picked.is_none()));
                assert_eq!((s.to_pickup.count, s.to_pickup_frames.count), (0, 0));
            }
            // A current reading of sequence 11 picks the change at 10 only; a wrong device or
            // an older sequence picks nothing.
            pad_reading(1, 11, now(), 11, true);
            pad_reading(0, 9, now(), 12, true);
            assert!(stats().followed.iter().all(|c| c.picked.is_none()));
            pad_reading(0, 11, now().saturating_sub(1_000), 13, true);
            {
                let s = stats();
                assert_eq!(
                    s.since_poll.count, 3,
                    "every current reading adds since_poll"
                );
                assert_eq!(s.threads.len(), 1, "one thread, counted once");
                assert!(s.followed[0].picked.is_some());
                assert!(s.followed[1].picked.is_none());
                assert_eq!((s.to_pickup.count, s.to_pickup_frames.count), (1, 1));
                assert!(s.to_pickup.worst >= 5_000, "{:?}", s.to_pickup.worst);
                let picked = s.followed[0].picked.unwrap();
                assert_eq!(picked.2, 0);
            }
            // The next current reading of 12 picks the second change; the first present then
            // counts the first pickup and a later present counts the second and retires it.
            pad_reading(0, 12, now(), 13, true);
            assert_eq!(stats().to_pickup.count, 2);
            presented();
            {
                let s = stats();
                assert_eq!((s.to_present.count, s.to_present_frames.count), (2, 2));
                assert_eq!(s.to_present.worst >= 4_000, true);
                assert_eq!((s.pickup_to_first.count, s.pickup_to_second.count), (2, 0));
                assert_eq!(s.to_present.count, 2, "both changes' first present timed");
                assert_eq!(s.followed.len(), 2, "picked once, not yet retired");
                assert_eq!((s.followed[0].presents, s.followed[1].presents), (1, 1));
            }
            presented();
            {
                let s = stats();
                assert_eq!((s.pickup_to_first.count, s.pickup_to_second.count), (2, 2));
                assert!(
                    s.followed.is_empty(),
                    "both changes read and seen by two presents"
                );
                assert_eq!(s.to_present.count, 2, "only the first present is timed");
            }
            // An unread change stays followed across presents and is reported as unread.
            changed(2, 1, 0, &PadState::default());
            presented();
            presented();
            presented();
            {
                let s = stats();
                assert_eq!((s.followed.len(), s.followed[0].presents), (1, 3));
            }

            // The report: calls, failures (a device past the last names no device), poll thread
            // and rumble figures, host packets, the trail and the unread change.
            call(Call::Current, Some(0));
            call(Call::Next, Some(99));
            failed(Some(0), true);
            failed(None, false);
            timestamp();
            poll_begins();
            poll_begins();
            poll_host(Duration::from_micros(1_500), Duration::from_micros(2_500));
            get_state(Duration::from_micros(1_000), true);
            get_state(Duration::from_micros(2_000), false);
            set_state(Duration::from_micros(3_000));
            rumble(Duration::from_micros(4_000));
            host_packet(1, 3);
            changed(0, 20, 1_000, &active);
            changed(1, 1, 4_000, &active);
            report();
            {
                let s = stats();
                assert_eq!(s.calls[0].total, [0; CALLS]);
                assert_eq!((s.calls[0].not_found, s.calls[0].too_old), (0, 0));
                assert_eq!(s.calls[DEVICES].total, [0; CALLS]);
                assert_eq!(
                    (s.calls[DEVICES].not_found, s.calls[DEVICES].too_old),
                    (0, 0)
                );
                assert_eq!((s.timestamps, s.rumbles, s.threads.len()), (0, 0, 0));
                assert_eq!((s.age.count, s.behind.count, s.since_poll.count), (0, 0, 0));
                assert_eq!(
                    (s.interval.count, s.poll_wait.count, s.keys.count),
                    (0, 0, 0)
                );
                assert_eq!(
                    (
                        s.get_state.count,
                        s.get_state_empty.count,
                        s.set_state.count
                    ),
                    (0, 0, 0)
                );
                assert_eq!(
                    (s.rumble_wait.count, s.made, s.dropped),
                    (0, [0; PAD_DEVICES], [0; PAD_DEVICES])
                );
                assert_eq!(
                    (
                        s.to_pickup.count,
                        s.to_present.count,
                        s.pickup_to_first.count
                    ),
                    (0, 0, 0)
                );
                assert_eq!(
                    (s.to_pickup_frames.count, s.to_present_frames.count),
                    (0, 0)
                );
                assert_eq!(s.trails[1][0].count, 0);
                assert_eq!(s.last_frame, 0);
                assert_eq!(s.followed.len(), 3, "three unread changes stay followed");
            }
            // A second report has nothing to say: none for calls, changes and trails.
            report();
        });
        let first = lines
            .iter()
            .find(|l| l.starts_with("host pads since the last line: "))
            .unwrap();
        assert!(
            first.contains("packet number changes per slot [0, 1,"),
            "{first}"
        );
        assert!(first.contains("its rise per slot [0, 3,"), "{first}");
        let input: Vec<&String> = lines
            .iter()
            .filter(|l| l.starts_with("input over "))
            .collect();
        assert_eq!(input.len(), 2, "{lines:#?}");
        let l = input[0];
        assert!(l.starts_with("input over 1 frames: reading calls; device 0: current 1.00/frame (most 1), not found 0, reference too old 1"), "{l}");
        assert!(
            l.contains(
                "; none named: next 1.00/frame (most 1), not found 1, reference too old 0; "
            ),
            "{l}"
        );
        assert!(l.contains("GetCurrentTimestamp 1; "), "{l}");
        assert!(
            l.contains("(median/worst; current readings from 1 threads)"),
            "{l}"
        );
        assert!(
            l.contains("its wait for the host lock 1.5/1.5 ms, keyboard query 2.5/2.5 ms"),
            "{l}"
        );
        assert!(l.contains("XInputGetState 1.0/1.0 ms on a pad, 2.0/2.0 on an empty slot on a thread of its own (1 calls)"), "{l}");
        assert!(l.contains("rumble: 1.00 calls/frame, XInputSetState 3.0/3.0 ms on the rumble thread, the call itself 4.0/4.0 ms"), "{l}");
        assert!(l.contains("pad changes by device: device 0 3 (1 not read by the title yet, 0 no longer followed), device 1 1 (1 not read by the title yet, 0 no longer followed), device 2 1 (1 not read by the title yet, 0 no longer followed)"), "{l}");
        assert!(l.contains("the same active state reached by another pad later: device 1 after device 0 3.0/3.0 ms (1); "), "{l}");
        assert!(
            l.contains("from a change: to the title's first read "),
            "{l}"
        );
        let l = input[1];
        assert!(l.contains("reading calls: none; "), "{l}");
        assert!(l.contains("pad changes by device: none; the same active state reached by another pad later: none; "), "{l}");
        reset();
    }
}
