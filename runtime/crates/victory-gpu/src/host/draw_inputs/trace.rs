use super::*;
use std::sync::atomic::AtomicU64;

const KIND_COUNT: usize = 4;
const MAX_SAMPLES: usize = 8;
const SAMPLE_BYTES: u64 = 256;
static SEEN: [AtomicU64; KIND_COUNT] = [const { AtomicU64::new(0) }; KIND_COUNT];

pub(super) fn on() -> bool {
    super::on() && crate::host::geomtrace::on()
}

fn every() -> u64 {
    static EVERY: OnceLock<u64> = OnceLock::new();
    *EVERY.get_or_init(|| {
        std::env::var("VICTORY_DRAW_INPUT_SAMPLE_EVERY")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v != 0)
            .unwrap_or(64)
    })
}

struct Sample {
    back: ID3D12Resource,
    bytes: usize,
    kind: usize,
    used: bool,
}

#[derive(Default)]
pub(super) struct Recording {
    pending: [u64; KIND_COUNT],
    bindings: [u64; KIND_COUNT],
    commands: [u64; 2],
    samples: Vec<Sample>,
    first_pending: usize,
}

impl HostList {
    pub(crate) fn begin_draw_input_trace(&self) {
        if self.has_draw_input_writer.load(Ordering::Relaxed)
            && on()
            && let Some(inputs) = self.deferred().draw_inputs.as_mut()
        {
            inputs.trace.pending = [0; KIND_COUNT];
            inputs.trace.first_pending = inputs.trace.samples.len();
        }
    }

    pub(crate) fn finish_draw_input_trace(&self, draw: bool) {
        if !self.has_draw_input_writer.load(Ordering::Relaxed) || !on() {
            return;
        }
        let mut deferred = self.deferred();
        let Some(inputs) = deferred.draw_inputs.as_mut() else {
            return;
        };
        let recording = &mut inputs.trace;
        if recording.pending.iter().any(|&n| n != 0) {
            for (known, pending) in recording.bindings.iter_mut().zip(recording.pending) {
                *known += pending;
            }
            recording.commands[usize::from(!draw)] += 1;
            for sample in &mut recording.samples[recording.first_pending..] {
                sample.used = true;
            }
            recording.pending = [0; KIND_COUNT];
            recording.first_pending = recording.samples.len();
        }
    }

    pub(super) fn trace_draw_input(
        &self,
        kind: Kind,
        default: &Shadow,
        writer: &Shadow,
        address: u64,
        len: u64,
    ) {
        let kind = kind as usize;
        {
            let mut deferred = self.deferred();
            let Some(inputs) = deferred.draw_inputs.as_mut() else {
                return;
            };
            inputs.trace.pending[kind] += 1;
            if inputs.trace.samples.len() >= MAX_SAMPLES
                || !SEEN[kind]
                    .fetch_add(1, Ordering::Relaxed)
                    .is_multiple_of(every())
            {
                return;
            }
        }
        let bytes = len.min(SAMPLE_BYTES);
        let Some(back) = host().and_then(|h| h.read_back_buffer(bytes * 2)) else {
            return;
        };
        if super::super::place::sample_draw_input(
            &self.list,
            &back,
            [default, writer],
            address,
            bytes,
        ) {
            let mut deferred = self.deferred();
            if let Some(inputs) = deferred.draw_inputs.as_mut() {
                inputs.trace.samples.push(Sample {
                    back,
                    bytes: bytes as usize,
                    kind,
                    used: false,
                });
            }
        }
    }
}

#[derive(Default)]
struct Period {
    since: Option<std::time::Instant>,
    frames: f64,
    bindings: [u64; KIND_COUNT],
    commands: [u64; 2],
    sampled: [u64; KIND_COUNT],
    differed: [u64; KIND_COUNT],
}

fn period() -> std::sync::MutexGuard<'static, Period> {
    static PERIOD: OnceLock<Mutex<Period>> = OnceLock::new();
    PERIOD
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Reuse of a recording is settled before its next submission by the
/// ordinary readback/replay path, including when a submit names it twice.
pub(in crate::host) fn landed(list: &HostList) {
    if !list.has_draw_input_writer.load(Ordering::Relaxed) || !on() {
        return;
    }
    let deferred = list.deferred();
    let Some(inputs) = &deferred.draw_inputs else {
        return;
    };
    let recording = &inputs.trace;
    if recording.commands == [0; 2] {
        return;
    }
    let mut sampled = [0; KIND_COUNT];
    let mut differed = [0; KIND_COUNT];
    for sample in recording.samples.iter().filter(|s| s.used) {
        // SAFETY: this recording's GPU writes finished. The buffer holds
        // two snapshots and replay waits for this landing before reuse.
        unsafe {
            let mut data = std::ptr::null_mut();
            if sample.back.Map(0, None, Some(&mut data)).is_ok() {
                if !data.is_null() {
                    let both = std::slice::from_raw_parts(data.cast::<u8>(), sample.bytes * 2);
                    let (default, writer) = both.split_at(sample.bytes);
                    sampled[sample.kind] += 1;
                    differed[sample.kind] += u64::from(default != writer);
                }
                sample.back.Unmap(0, None);
            }
        }
    }
    let mut period = period();
    for i in 0..KIND_COUNT {
        period.bindings[i] += recording.bindings[i];
        period.sampled[i] += sampled[i];
        period.differed[i] += differed[i];
    }
    for (total, count) in period.commands.iter_mut().zip(recording.commands) {
        *total += count;
    }
}

pub(in crate::host) fn line(frames: f64) {
    if !on() {
        return;
    }
    let mut period = period();
    let since = *period.since.get_or_insert_with(std::time::Instant::now);
    period.frames += frames;
    if since.elapsed() < std::time::Duration::from_secs(10) {
        return;
    }
    let old = std::mem::take(&mut *period);
    period.since = Some(std::time::Instant::now());
    drop(period);
    let [draws, dispatches] = old.commands.map(|n| n as f64 / old.frames.max(1.0));
    tracing::info!(
        "draw input alias trace ({:.1} s, argument/count/index/vertex): routed {:?}, differing {:?} of {:?} sampled; routed draw calls/frame {draws:.2}, compute dispatches/frame {dispatches:.2}; first {SAMPLE_BYTES} bytes at use, 1 in {} per kind up to {MAX_SAMPLES} per recording, zero differences does not rule out an alias",
        since.elapsed().as_secs_f64(),
        old.bindings,
        old.differed,
        old.sampled,
        every()
    );
}

#[cfg(test)]
pub(crate) fn test_difference() -> [u64; KIND_COUNT] {
    period().differed
}
