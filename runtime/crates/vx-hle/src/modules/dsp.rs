//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Unsupported streams complete immediately.
//!
//! Mono 1024-sample convolution streams are computed on the CPU using
//! partitioned frequency-domain convolution ([`convolution`]) with a 2048-point
//! real-to-complex and complex-to-real FFT ([`fft`]). Unsupported stream kinds,
//! channel counts, or block sizes output silence.
//!
//! `REVIVE_DSP_ASYNC` (on by default, set to 0 for inline processing): a
//! convolution stream's commands run on dedicated workers (`vx-dsp-N`,
//! highest priority, the console's float mode), not on the title's audio
//! thread that submits them, as the console's coprocessor runs them
//! beside the title's code. The input block is copied at submission, the
//! output written by the worker, and `completed` published after it with
//! a release store, in submission order (one FIFO per stream). At most two
//! commands of a stream are in flight; a third submission waits for the
//! first to complete. Deactivation waits until none is. The workers run at
//! highest, as VODKA settled on (f57e5a4) after lower ones let render
//! threads preempt audio.
//! Ported from skuza-oss/vodka 6afd6b4 and da4549a `dsp.rs`
//! (GPL-3.0-or-later), on by default there.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

mod convolution;
mod fft;

use convolution::ConvolutionState;

use super::apu::workers::{Pool, Workers};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
/// Option bits that need a stereo stream, and one convolution refuses.
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

const BLOCK_SIZE: usize = 1024;

pub struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

/// What activation describes.
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The status block a stream's owner polls.
#[repr(C)]
pub struct Status {
    submitted: AtomicU32,
    completed: AtomicU32,
    reserved: u32,
    result: AtomicI32,
}

pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    /// Written by the submitter (`submitted`) and by whoever runs a command
    /// (`result`, `completed`), read by the title.
    status: Status,
    /// Keep ticket assignment and FIFO insertion in the same critical section.
    submission: Mutex<()>,
    /// Which worker's FIFO the stream's commands go to.
    id: u32,
    /// Its commands run on the DSP workers (`REVIVE_DSP_ASYNC`).
    asynchronous: bool,
    blocks: Blocks,
    convolution: Mutex<Option<ConvolutionState>>,
}

/// A stream's commands in flight at most (`REVIVE_DSP_ASYNC`).
const MAX_IN_FLIGHT: u32 = 2;

/// A stream's commands in flight on the workers, and a spare input copy.
#[derive(Default)]
struct Blocks {
    state: Mutex<BlockState>,
    completed: Condvar,
}

#[derive(Default)]
struct BlockState {
    in_flight: u32,
    spare: Option<Vec<f32>>,
}

impl Blocks {
    /// Takes a place in flight, waiting while [`MAX_IN_FLIGHT`] are; a
    /// buffer for the input copy.
    fn reserve(&self) -> Vec<f32> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let full = state.in_flight >= MAX_IN_FLIGHT;
        let mut state = self
            .completed
            .wait_while(state, |s| s.in_flight >= MAX_IN_FLIGHT)
            .unwrap_or_else(|e| e.into_inner());
        state.in_flight += 1;
        let spare = state.spare.take().unwrap_or_default();
        drop(state);
        if full {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!("audio DSP: a command waited for room, {MAX_IN_FLIGHT} of its stream's still running (said once)")
            });
        }
        spare
    }

    /// A command done. The last touch of the stream by a worker: the
    /// notification is made under the lock, so a deactivation waiting in
    /// [`Blocks::drain`] cannot free the stream before it is made.
    fn complete(&self, input: Vec<f32>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.spare.is_none() {
            state.spare = Some(input);
        }
        state.in_flight -= 1;
        self.completed.notify_all();
    }

    /// Waits until no command is in flight (said after 5 s, then waited
    /// for anyway: the workers still write into the stream).
    fn drain(&self) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (state, waited) = self
            .completed
            .wait_timeout_while(state, Duration::from_secs(5), |s| s.in_flight != 0)
            .unwrap_or_else(|e| e.into_inner());
        if waited.timed_out() {
            tracing::error!(
                left = state.in_flight,
                "audio DSP: a deactivation still waits after 5 s for its commands"
            );
            drop(
                self.completed
                    .wait_while(state, |s| s.in_flight != 0)
                    .unwrap_or_else(|e| e.into_inner()),
            );
        }
    }
}

/// Read once. Each worker owns a single FIFO, indexed by stream ID modulo pool size.
fn asynchronous() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on_unless_off("REVIVE_DSP_ASYNC");
        if on {
            tracing::info!("audio DSP: convolutions run on their own workers (REVIVE_DSP_ASYNC=1)");
        }
        on
    })
}

/// One command for a worker.
struct Job {
    stream: *const Stream,
    input: Vec<f32>,
    gains: [f32; 2],
    output: *mut f32,
    ticket: u32,
}

// SAFETY: the stream outlives its commands (deactivation drains them), and
// `output` is the title's buffer for this command, which it leaves alone
// until the command completes, as with the console's coprocessor.
unsafe impl Send for Job {}

fn workers() -> &'static Workers<Job> {
    static WORKERS: OnceLock<Workers<Job>> = OnceLock::new();
    WORKERS.get_or_init(|| Workers::new(Pool::Dsp, run))
}

/// One block of work.
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::debug!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP: connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected once.
    let active = *unsafe { &*dsp }
        .active
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if active != 0 {
        // Its streams' deactivations still count down in it: kept.
        tracing::warn!(
            active,
            "audio DSP: disconnected with streams still active; the connection is kept for them"
        );
        return S_OK;
    }
    // SAFETY: as above; no stream refers to it any more.
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    activate(dsp, desc, status, stream, asynchronous())
}

/// [`XDspActivate`], with the stream's commands on the workers if
/// `on_workers` (and it convolves).
fn activate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
    on_workers: bool,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description.
    let desc = unsafe { &*desc };
    if !valid(desc) {
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    tracing::trace!(
        kind,
        options,
        frames,
        channels,
        "audio DSP stream: activated"
    );
    {
        // SAFETY: a connection from `XDspConnectWithMaximumStreamLimit`.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    static IDS: AtomicU32 = AtomicU32::new(0);
    let convolution = ConvolutionState::from_desc(desc);
    let new = Box::new(Stream {
        dsp,
        frames: desc.frames,
        channels: desc.channels,
        submission: Mutex::new(()),
        status: Status {
            submitted: AtomicU32::new(0),
            completed: AtomicU32::new(0),
            reserved: 0,
            result: AtomicI32::new(S_OK),
        },
        id: IDS.fetch_add(1, Ordering::Relaxed),
        // Streams that only output silence complete at once anyway.
        asynchronous: on_workers && convolution.is_some(),
        blocks: Blocks::default(),
        convolution: Mutex::new(convolution),
    });
    // SAFETY: checked non-null.
    unsafe {
        let ptr = Box::into_raw(new);
        status.write(&raw const (*ptr).status);
        stream.write(ptr);
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // Its commands still on the workers write into it: wait for them.
    // SAFETY: made by `XDspActivate`, not yet deactivated.
    unsafe { &(*stream).blocks }.drain();
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

/// Processes one block and publishes completion: mono 1024-sample convolution
/// runs on the CPU; unsupported modes write silence. With
/// `REVIVE_DSP_ASYNC`, a convolution stream's block is copied and run on
/// a worker ([`run`]), which publishes its completion.
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a stream from `XDspActivate`, the title's command.
    let (stream, command) = unsafe { (&*stream, &*command) };
    let _submission = stream.submission.lock().unwrap_or_else(|e| e.into_inner());
    let status = &stream.status;
    let next = status.submitted.load(Ordering::Relaxed).wrapping_add(1);
    if stream.asynchronous {
        // Every command of the stream goes the same way, so `completed`
        // moves in submission order.
        let mut input = stream.blocks.reserve();
        input.clear();
        if !command.output.is_null() && !command.input.is_null() {
            // SAFETY: a mono 1024-sample convolution stream; the title's
            // input block, read before the submission returns.
            input.extend_from_slice(unsafe {
                std::slice::from_raw_parts(command.input, BLOCK_SIZE)
            });
        }
        status.submitted.store(next, Ordering::Release);
        if !ticket.is_null() {
            // SAFETY: optional out parameter.
            unsafe { ticket.write(next) };
        }
        let job = Job {
            stream,
            input,
            gains: command.gains,
            output: command.output,
            ticket: next,
        };
        if let Err(job) = workers().send(stream.id as usize, job) {
            run(job);
        }
        return S_OK;
    }
    if !command.output.is_null() {
        let mut convolution = stream.convolution.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(conv) = convolution.as_mut()
            && !command.input.is_null()
        {
            // SAFETY: mono 1024-sample convolution stream; title provides one
            // `BLOCK_SIZE` input block and one `BLOCK_SIZE` output block.
            let (input, output) = unsafe {
                (
                    std::slice::from_raw_parts(command.input, BLOCK_SIZE),
                    std::slice::from_raw_parts_mut(command.output, BLOCK_SIZE),
                )
            };
            conv.process(input, output, command.gains);
        } else {
            let samples = (stream.frames * stream.channels) as usize;
            // SAFETY: the title's output buffer holds one block of the stream.
            unsafe { std::ptr::write_bytes(command.output, 0, samples) };
        }
    }
    status.submitted.store(next, Ordering::Relaxed);
    status.result.store(S_OK, Ordering::Relaxed);
    status.completed.store(next, Ordering::Release);
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    S_OK
}

/// Runs one command of an asynchronous stream ([`XDspSubmitCommand`]) and
/// publishes its completion.
fn run(job: Job) {
    let Job {
        stream,
        input,
        gains,
        output,
        ticket,
    } = job;
    // SAFETY: the stream outlives its commands (deactivation drains them).
    let stream = unsafe { &*stream };
    if !output.is_null() {
        let mut convolution = stream.convolution.lock().unwrap_or_else(|e| e.into_inner());
        match convolution.as_mut() {
            Some(conv) if input.len() == BLOCK_SIZE => {
                // SAFETY: the title's output block for this command; the
                // input is our copy.
                let output = unsafe { std::slice::from_raw_parts_mut(output, BLOCK_SIZE) };
                conv.process(&input, output, gains);
            }
            _ => {
                let samples = (stream.frames * stream.channels) as usize;
                // SAFETY: the title's output buffer holds one block of the stream.
                unsafe { std::ptr::write_bytes(output, 0, samples) };
            }
        }
    }
    stream.status.result.store(S_OK, Ordering::Relaxed);
    stream.status.completed.store(ticket, Ordering::Release);
    stream.blocks.complete(input);
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}

#[cfg(test)]
pub(super) fn test_desc(kind: u32, frames: u32, channels: u32, ir: &[f32]) -> StreamDesc {
    StreamDesc {
        kind,
        options: 0,
        frames,
        channels,
        ir_floats: ir.len() as u32,
        ir: if ir.is_empty() {
            std::ptr::null()
        } else {
            ir.as_ptr()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::fft::{FFT_SIZE, IFFT_SCALE};
    use super::*;

    #[test]
    fn unsupported_modes_output_silence_and_publish_completion() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        let hr = XDspConnectWithMaximumStreamLimit(
            dsp_mem.as_mut_ptr().cast(),
            dsp_mem.len() as u32,
            1,
            4,
            2,
            &mut dsp,
        );
        assert_eq!(hr, S_OK);
        assert!(!dsp.is_null());

        let dummy_ir = vec![1.0f32; FFT_SIZE];
        for (kind, frames, channels, ir) in [
            (CONVOLUTION, BLOCK_SIZE as u32, 2, &[][..]),
            (CONVOLUTION, 0x200, 1, dummy_ir.as_slice()),
            (2, BLOCK_SIZE as u32, 1, &[][..]),
        ] {
            let desc = test_desc(kind, frames, channels, ir);
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);
            assert!(!status_ptr.is_null());
            assert!(!stream.is_null());

            let samples = (frames * channels) as usize;
            let input = vec![1.0f32; samples];
            let mut output = vec![1.0f32; samples + 16];
            let cmd = Command {
                gains: [1.0, 1.0],
                input: input.as_ptr(),
                output: output.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0u32;
            assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
            assert_eq!(ticket, 1);
            assert!(output[..samples].iter().all(|&s| s == 0.0));
            assert!(output[samples..].iter().all(|&s| s == 1.0));

            // SAFETY: `status_ptr` points to the stream's live status block until deactivation.
            let status = unsafe { &*status_ptr };
            assert_eq!(status.submitted.load(Ordering::Acquire), 1);
            assert_eq!(status.completed.load(Ordering::Acquire), 1);
            assert_eq!(status.result.load(Ordering::Acquire), S_OK);

            assert_eq!(XDspDeactivate(stream), S_OK);
        }

        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn active_mono_convolution_runs_through_submit_command() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                dsp_mem.as_mut_ptr().cast(),
                dsp_mem.len() as u32,
                1,
                4,
                2,
                &mut dsp,
            ),
            S_OK
        );

        let mut ir = vec![0.0f32; FFT_SIZE];
        ir[2 * 4] = 1.0;
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut status_ptr = std::ptr::null();
        let mut stream = std::ptr::null_mut();
        assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);

        let mut input = vec![0.0f32; BLOCK_SIZE];
        input[0] = 1.0;
        let mut output = vec![0.0f32; BLOCK_SIZE];
        let cmd = Command {
            gains: [0.25, 0.75],
            input: input.as_ptr(),
            output: output.as_mut_ptr(),
            reserved: 0,
        };
        let mut ticket = 0u32;
        assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
        assert_eq!(ticket, 1);

        // SAFETY: the stream stays live until deactivation. The default may run on a worker.
        unsafe { &*stream }.blocks.drain();
        // SAFETY: the status is live and no worker can still write this block.
        let status = unsafe { &*status_ptr };
        assert_eq!(
            (
                status.submitted.load(Ordering::Acquire),
                status.completed.load(Ordering::Acquire),
                status.result.load(Ordering::Acquire)
            ),
            (1, 1, S_OK)
        );

        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + i) as f32;
            let gain = 0.25 + 0.5 * (i as f32 / BLOCK_SIZE as f32);
            let expected = 2.0
                * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos()
                * IFFT_SCALE
                * gain;
            assert!(
                (sample - expected).abs() < 1e-5,
                "sample {i}: {sample} vs {expected}"
            );
        }

        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    /// A connection, and a mono convolution stream on it with an impulse
    /// response whose echo makes each output depend on earlier inputs.
    fn reverb(on_workers: bool) -> (*mut Dsp, *const Status, *mut Stream, Vec<f32>) {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        let hr = XDspConnectWithMaximumStreamLimit(
            dsp_mem.as_mut_ptr().cast(),
            dsp_mem.len() as u32,
            1,
            4,
            2,
            &mut dsp,
        );
        assert_eq!(hr, S_OK);
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        for (k, v) in ir.iter_mut().enumerate().step_by(7) {
            *v = 1.0 / (1 + k) as f32;
        }
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let (mut status, mut stream) = (std::ptr::null(), std::ptr::null_mut());
        assert_eq!(
            activate(dsp, &desc, &mut status, &mut stream, on_workers),
            S_OK
        );
        // SAFETY: just activated.
        assert_eq!(unsafe { &*stream }.asynchronous, on_workers);
        (dsp, status, stream, ir)
    }

    fn input_block(k: usize) -> Vec<f32> {
        (0..BLOCK_SIZE)
            .map(|i| ((i * 31 + k * 17) % 97) as f32 / 97.0 - 0.5)
            .collect()
    }

    /// The outputs of `blocks` commands submitted back to back.
    fn outputs(on_workers: bool, blocks: usize) -> Vec<Vec<f32>> {
        let (dsp, status, stream, _ir) = reverb(on_workers);
        let inputs: Vec<Vec<f32>> = (0..blocks).map(input_block).collect();
        let mut outputs = vec![vec![f32::NAN; BLOCK_SIZE]; blocks];
        for (k, (input, output)) in inputs.iter().zip(outputs.iter_mut()).enumerate() {
            let cmd = Command {
                gains: [1.0, 0.5],
                input: input.as_ptr(),
                output: output.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0;
            assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
            assert_eq!(ticket, k as u32 + 1, "tickets count submissions");
        }
        // Completion is published in order, after the output.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        // SAFETY: the stream's status block, live until deactivation.
        let completed = || unsafe { (*status).completed.load(Ordering::Acquire) };
        while completed() != blocks as u32 && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(completed(), blocks as u32);
        // SAFETY: as above.
        assert_eq!(
            unsafe { (*status).submitted.load(Ordering::Acquire) },
            blocks as u32
        );
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
        outputs
    }

    #[test]
    fn workers_give_the_same_samples_in_the_same_order_as_inline() {
        // The workers' float mode, so the comparison can be exact.
        crate::modules::placement::console_float_mode();
        let inline = outputs(false, 9);
        let on_workers = outputs(true, 9);
        assert!(inline.iter().flatten().all(|s| s.is_finite()));
        assert_eq!(inline, on_workers, "bit-identical, block by block");
    }

    #[test]
    fn concurrent_submitters_preserve_ticket_order_across_wrap() {
        let (dsp, status, stream, _ir) = reverb(true);
        // SAFETY: no jobs yet, and the stream is live.
        let status = unsafe { &*status };
        let start = u32::MAX - 5;
        status.submitted.store(start, Ordering::Relaxed);
        status.completed.store(start, Ordering::Relaxed);
        let mut results = vec![(0u32, vec![0.0; BLOCK_SIZE]); 12];
        let address = stream as usize;
        std::thread::scope(|scope| {
            for (index, (ticket, output)) in results.iter_mut().enumerate() {
                scope.spawn(move || {
                    let input = input_block(index);
                    let cmd = Command {
                        gains: [1.0, 0.5],
                        input: input.as_ptr(),
                        output: output.as_mut_ptr(),
                        reserved: 0,
                    };
                    assert_eq!(
                        XDspSubmitCommand(address as *mut Stream, &cmd, ticket),
                        S_OK
                    );
                });
            }
        });
        // SAFETY: submissions have returned and outputs are still allocated.
        unsafe { &*stream }.blocks.drain();
        assert_eq!(
            status.completed.load(Ordering::Acquire),
            start.wrapping_add(12)
        );
        XDspDeactivate(stream);
        XDspDisconnect(dsp);
        crate::modules::placement::console_float_mode();
        let (dsp, _, stream, _ir) = reverb(false);
        let mut ordered: Vec<_> = results.iter().enumerate().collect();
        ordered.sort_by_key(|(_, (ticket, _))| ticket.wrapping_sub(start));
        for (i, (index, (ticket, actual))) in ordered.into_iter().enumerate() {
            assert_eq!(ticket.wrapping_sub(start), i as u32 + 1);
            let input = input_block(index);
            let mut expected = vec![0.0; BLOCK_SIZE];
            let cmd = Command {
                gains: [1.0, 0.5],
                input: input.as_ptr(),
                output: expected.as_mut_ptr(),
                reserved: 0,
            };
            assert_eq!(XDspSubmitCommand(stream, &cmd, std::ptr::null_mut()), S_OK);
            assert_eq!(*actual, expected);
        }
        XDspDeactivate(stream);
        XDspDisconnect(dsp);
    }

    #[test]
    fn deactivation_waits_for_commands_still_on_the_workers() {
        for _ in 0..16 {
            let (dsp, _status, stream, _ir) = reverb(true);
            let inputs: Vec<Vec<f32>> = (0..3).map(input_block).collect();
            let mut outputs = vec![vec![f32::NAN; BLOCK_SIZE]; 3];
            for (input, output) in inputs.iter().zip(outputs.iter_mut()) {
                let cmd = Command {
                    gains: [1.0, 1.0],
                    input: input.as_ptr(),
                    output: output.as_mut_ptr(),
                    reserved: 0,
                };
                assert_eq!(XDspSubmitCommand(stream, &cmd, std::ptr::null_mut()), S_OK);
            }
            assert_eq!(XDspDeactivate(stream), S_OK);
            assert!(
                outputs.iter().flatten().all(|s| s.is_finite()),
                "every command ran before the stream went"
            );
            assert_eq!(XDspDisconnect(dsp), S_OK);
        }
    }

    #[test]
    fn a_third_command_waits_until_one_of_two_completes() {
        let blocks = std::sync::Arc::new(Blocks::default());
        let first = blocks.reserve();
        let _second = blocks.reserve();
        let (tx, rx) = std::sync::mpsc::channel();
        let third = {
            let blocks = std::sync::Arc::clone(&blocks);
            std::thread::spawn(move || {
                let _ = blocks.reserve();
                tx.send(()).unwrap();
            })
        };
        assert!(
            rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "two in flight: the third waits"
        );
        blocks.complete(first);
        rx.recv_timeout(Duration::from_secs(2))
            .expect("one completed: the third goes");
        third.join().unwrap();
        assert_eq!(blocks.state.lock().unwrap().in_flight, 2);
    }

    #[test]
    fn a_disconnection_with_active_streams_keeps_the_connection_for_them() {
        let (dsp, _status, stream, _ir) = reverb(false);
        assert_eq!(XDspDisconnect(dsp), S_OK);
        // The stream's deactivation still counts down in the connection.
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }
}

/// Sizes and offsets matching GDK `xdspaudio.h`.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(StreamDesc, 28, {
            kind: 0,
            options: 4,
            frames: 8,
            channels: 12,
            ir_floats: 16,
            ir: 20,
        });
        assert_layout!(Status, 16, {
            submitted: 0,
            completed: 4,
            reserved: 8,
            result: 12,
        });
        assert_layout!(Command, 32, {
            gains: 0,
            input: 8,
            output: 16,
            reserved: 24,
        });
    }
}
