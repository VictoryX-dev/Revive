//! DualSense haptics (`REVIVE_DS_HAPTICS`, default on when a PlayStation
//! controller is detected; `0` disables): the PS5 build's haptic sounds,
//! played on the controller's actuators. Ported from lobomfz/VIctory-xmem#273
//! (`crates/victory-loader/src/haptics.rs`, f9b5585), Windows only.
//!
//! Sounds meant for the pad's actuators carry effect route 7, which both
//! builds' mixers send to the `PadHaptics` mix group. A mix group is one of
//! the title's software submixes: per channel, a buffer of 256 floats each
//! mixer frame (pointers at group+0x670, channel count at group+0x7d0). The
//! PS5 build hands that stereo submix to its pad's haptics port; the Xbox
//! build makes the same group but gives it no output (no sends, nothing at
//! group+0x7b0), so it reaches no speaker.
//!
//! A hook in front of the mixer's per-group output step (`0x144e59960`, run
//! on the title's mixer thread once per frame for each live group) copies
//! that group's two channels into a ring; a thread of ours plays the ring on
//! channels 3 and 4 (the actuators) of the controller's 4-channel USB audio
//! endpoint, "Speakers (DualSense Wireless Controller)", through WASAPI in
//! shared mode. A separate mono Pad group carries phone, calls and police
//! radio on channels 1 and 2. Bluetooth consumes the same independent rings.
//! Only a ready sink can take over speech from the main mix. Channel routing
//! follows PengVIn, crates/pengvin-game/src/haptics.rs (GPLv3, 1962ea0ed).
//!
//! Gain: the title's audio settings give haptics +14 dB on PC with a PS5
//! controller (`Haptics_PC_With_PS5_Controller_Gain`, our case: Windows
//! audio to the controller) and +20 dB on the PS5 (`Haptics_PS5_Gain`); the
//! Xbox build applies neither. The default is +8 dB: in play the group peaks
//! around -5 dBFS, so +14 clips the loudest events, and +8 felt right on a
//! wired pad. `REVIVE_HAPTICS_GAIN_DB` overrides it. `REVIVE_HAPTICS_LOG=1`
//! logs the group's state once and the levels and frame counts every few
//! seconds.

#[cfg(windows)]
use std::sync::Condvar;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

#[cfg(windows)]
mod bluetooth;
#[cfg(windows)]
mod pad_speaker;

/// The mixer's per-group output step (title offset) and its first 17 bytes
/// (`push rsi; push rdi; push rbx; sub rsp, 0xa0; mov rsi, [rcx+0x7b0]`, all
/// position independent).
const OUTPUT_STEP: usize = 0x4e5_9960;
const OUTPUT_PROLOGUE: [u8; 17] = [
    0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xa0, 0x00, 0x00, 0x00, 0x48, 0x8b, 0xb1, 0xb0, 0x07, 0x00,
    0x00,
];
/// The mix group manager (a pointer, title offset) and the `PadHaptics`
/// group's index (u16, a field of the audio engine object at 0x14aa31d00).
const MANAGER: usize = 0xa92_4088;
const PAD_HAPTICS_ID: usize = 0xaa3_6944;
/// In the manager: group count (u32) and the groups (pointer).
const GROUP_COUNT: usize = 0x14;
const GROUPS: usize = 0x18;
const GROUP_SIZE: usize = 0x820;
/// In a group: channel buffer pointers, channel count, output object,
/// output (send) count.
const GROUP_BUFFERS: usize = 0x670;
const GROUP_CHANNELS: usize = 0x7d0;
const GROUP_OUTPUT: usize = 0x7b0;
const GROUP_SENDS: usize = 0x7cc;

/// Samples per channel in a mixer frame.
const FRAME: usize = 256;
/// The mixer's and the controller's rate.
const RATE: u32 = 48_000;
/// Ring capacity in stereo frames (~85 ms); older audio is dropped beyond it.
const RING: usize = 4096;
/// Most frames kept waiting for the player (~43 ms).
const BACKLOG: usize = 2048;
const DEFAULT_GAIN_DB: f32 = 8.0;

static IMAGE: AtomicUsize = AtomicUsize::new(0);
static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);
static PLAYER_STARTED: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static OUTPUT_READY: AtomicBool = AtomicBool::new(false);
static SPEAKER_INSTALLED: AtomicBool = AtomicBool::new(false);
/// The ready sink is the USB endpoint, whose automatic level is full volume
/// (Bluetooth starts from its own preset).
static USB_OUTPUT: AtomicBool = AtomicBool::new(false);
static LIVE_DISABLED: AtomicBool = AtomicBool::new(false);
static STOPPING: AtomicBool = AtomicBool::new(false);
static LOG: AtomicBool = AtomicBool::new(false);
static DESCRIBED: AtomicBool = AtomicBool::new(false);
/// Linear gain, as f32 bits.
static GAIN: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HapticsSetting {
    Off,
    Auto,
    ForceOn,
}

fn parse_haptics_setting(raw: Option<&str>) -> HapticsSetting {
    let Some(val) = raw.map(str::trim) else {
        return HapticsSetting::Auto;
    };
    if val.is_empty() {
        return HapticsSetting::Auto;
    }
    if val == "0"
        || val.eq_ignore_ascii_case("off")
        || val.eq_ignore_ascii_case("false")
        || val.eq_ignore_ascii_case("no")
    {
        return HapticsSetting::Off;
    }
    if val == "1"
        || val.eq_ignore_ascii_case("on")
        || val.eq_ignore_ascii_case("true")
        || val.eq_ignore_ascii_case("yes")
    {
        return HapticsSetting::ForceOn;
    }
    HapticsSetting::Auto
}

/// Stereo frames from the mixer to the player.
struct Ring {
    data: Box<[[f32; 2]]>,
    start: usize,
    len: usize,
    /// For the log: mixer frames seen, frames dropped, peak before gain.
    frames: u64,
    dropped: u64,
    peak: f32,
}

impl Ring {
    fn new(capacity: usize) -> Self {
        Self {
            data: vec![[0.0; 2]; capacity].into_boxed_slice(),
            start: 0,
            len: 0,
            frames: 0,
            dropped: 0,
            peak: 0.0,
        }
    }

    fn push(&mut self, left: &[f32], right: &[f32]) {
        let cap = self.data.len();
        for (&l, &r) in left.iter().zip(right) {
            if self.len == cap {
                self.start = (self.start + 1) % cap;
                self.len -= 1;
                self.dropped += 1;
            }
            self.data[(self.start + self.len) % cap] = [l, r];
            self.len += 1;
            self.peak = self.peak.max(l.abs()).max(r.abs());
        }
        self.frames += 1;
    }

    /// Takes up to `out.len()` frames; returns how many.
    fn pop_into(&mut self, out: &mut [[f32; 2]]) -> usize {
        let n = out.len().min(self.len);
        let cap = self.data.len();
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = self.data[(self.start + i) % cap];
        }
        self.start = (self.start + n) % cap;
        self.len -= n;
        n
    }

    /// Drops the oldest frames beyond `max`, so latency stays bounded when
    /// the mixer runs a little faster than the controller.
    fn trim(&mut self, max: usize) {
        if self.len > max {
            let extra = self.len - max;
            self.start = (self.start + extra) % self.data.len();
            self.len = max;
            self.dropped += extra as u64;
        }
    }

    fn clear(&mut self) {
        self.start = 0;
        self.len = 0;
    }
}

/// One lock for both submixes, with independent cursors. The title may skip a
/// silent group entirely so the two frame counts need not match.
struct Audio {
    haptics: Ring,
    speaker: Option<Ring>,
}

impl Audio {
    fn new(speaker: bool) -> Self {
        Self {
            haptics: Ring::new(RING),
            speaker: speaker.then(|| Ring::new(RING)),
        }
    }

    fn add_speaker(&mut self) {
        if self.speaker.is_none() {
            self.speaker = Some(Ring::new(RING));
        }
    }

    fn clear(&mut self) {
        self.haptics.clear();
        if let Some(speaker) = &mut self.speaker {
            speaker.clear();
        }
    }

    fn pop(&mut self, haptics: &mut [[f32; 2]], speaker: &mut [[f32; 2]]) -> (usize, usize) {
        fn drain(ring: Option<&mut Ring>, out: &mut [[f32; 2]]) -> usize {
            let n = ring.map_or(0, |r| {
                r.trim(BACKLOG);
                r.pop_into(out)
            });
            out[n..].fill([0.0; 2]);
            n
        }
        let h = drain(Some(&mut self.haptics), haptics);
        let s = drain(self.speaker.as_mut(), speaker);
        (h, s)
    }
}

static RING_STATE: Mutex<Option<Audio>> = Mutex::new(None);

fn lock() -> std::sync::MutexGuard<'static, Option<Audio>> {
    RING_STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn output_active() -> bool {
    OUTPUT_READY.load(Ordering::Acquire) && ACTIVE.load(Ordering::Acquire)
}

fn speaker_enabled() -> bool {
    SPEAKER_INSTALLED.load(Ordering::Acquire)
}

#[cfg(windows)]
pub(super) fn speaker_available() -> bool {
    // group() also checks the active sink and the registered mixer index.
    speaker_enabled() && pad_speaker::group().is_some()
}

// Only the playback thread talks to the device. Changing this scalar does
// not need to restart the player, flush the rings or wake the mixer.
const AUTO_VOLUME: u8 = u8::MAX;
static SPEAKER_VOLUME: AtomicU8 = AtomicU8::new(AUTO_VOLUME);

pub(super) fn set_speaker_volume(percent: Option<u8>) {
    SPEAKER_VOLUME.store(
        percent.map_or(AUTO_VOLUME, |v| v.min(100)),
        Ordering::Relaxed,
    );
}

fn speaker_override() -> Option<u8> {
    let value = SPEAKER_VOLUME.load(Ordering::Relaxed);
    (value != AUTO_VOLUME).then_some(value)
}

fn bluetooth_preset(raw: Option<&str>) -> u8 {
    raw.and_then(|v| v.trim().parse::<u8>().ok())
        .filter(|v| (1..=100).contains(v))
        .unwrap_or(49) // nearest percentage to the original firmware byte 0x50
}

pub(super) fn bluetooth_volume() -> u8 {
    static PRESET: LazyLock<u8> = LazyLock::new(|| {
        bluetooth_preset(
            std::env::var("REVIVE_DS_BT_SPEAKER_VOLUME")
                .ok()
                .as_deref(),
        )
    });
    speaker_override().unwrap_or_else(|| *PRESET)
}

fn active_volume(chosen: Option<u8>, usb: bool, bluetooth: u8) -> u8 {
    chosen.unwrap_or(if usb { 100 } else { bluetooth })
}

/// The level heard now, for the first menu step away from Auto.
pub(super) fn output_volume() -> u8 {
    active_volume(
        speaker_override(),
        USB_OUTPUT.load(Ordering::Relaxed),
        bluetooth_volume(),
    )
}

/// Called on sink transitions and at shutdown. A failed or
/// disappearing device must release speech immediately. Do not retain frames
/// across reconnects, including a change from USB to Bluetooth.
fn set_output_active(ready: bool) {
    let mut guard = lock();
    if let Some(audio) = guard.as_mut() {
        audio.clear();
    }
    OUTPUT_READY.store(ready, Ordering::Release);
}

/// Local to the playback thread. Both USB and Bluetooth use this stage
/// after the mixer lock has been released, before conversion or encoding.
struct SpeakerLevel {
    db: f32,
    linear: f32,
    volume: f32,
    meter: SpeakerMeter,
}

#[derive(Default)]
struct SpeakerMeter {
    input_peak: f32,
    output_peak: f32,
    limited: u64,
    over_full_scale: u64,
}

impl SpeakerLevel {
    fn from_env() -> Self {
        Self::new(std::env::var("REVIVE_DS_SPEAKER_GAIN_DB").ok().as_deref())
    }

    fn new(raw: Option<&str>) -> Self {
        let db = raw
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|db| db.is_finite())
            .unwrap_or(0.0)
            .clamp(-24.0, 12.0);
        Self {
            db,
            linear: 10f32.powf(db / 20.0),
            volume: 1.0,
            meter: SpeakerMeter::default(),
        }
    }

    fn set_usb_volume(&mut self, percent: Option<u8>) {
        self.volume = f32::from(percent.unwrap_or(100).min(100)) / 100.0;
    }

    fn apply(&mut self, voice: &mut [[f32; 2]]) {
        const KNEE: f32 = 0.8;
        const HEADROOM: f32 = 1.0 - KNEE;
        let meter = &mut self.meter;
        for sample in voice.iter_mut().flatten() {
            if !sample.is_finite() {
                *sample = 0.0;
                continue;
            }
            meter.input_peak = meter.input_peak.max(sample.abs());
            let scaled = *sample * self.linear;
            let peak = scaled.abs();
            meter.over_full_scale += u64::from(peak > 1.0);
            *sample = if self.linear > 1.0 && peak > KNEE {
                // Unit slope at the knee, approaching full scale smoothly.
                meter.limited += 1;
                (1.0 - HEADROOM * HEADROOM / (HEADROOM + (peak - KNEE))).copysign(scaled)
            } else {
                scaled
            };
            // Scale after the limiter so a lower level also attenuates
            // loud peaks. Bluetooth delegates nonzero levels to firmware.
            *sample *= self.volume;
            meter.output_peak = meter.output_peak.max(sample.abs());
        }
    }
}

fn pop_audio(
    haptics: &mut [[f32; 2]],
    speaker: &mut [[f32; 2]],
    level: &mut SpeakerLevel,
) -> (usize, usize) {
    let (h, s) = {
        let mut guard = lock();
        let Some(audio) = guard.as_mut() else {
            haptics.fill([0.0; 2]);
            speaker.fill([0.0; 2]);
            return (0, 0);
        };
        audio.pop(haptics, speaker)
    };
    level.apply(&mut speaker[..s]);
    (h, s)
}

/// Speaker channels 1 and 2 carry no haptic gain. Channels 3 and 4 carry
/// only actuator samples. An incompatible endpoint receives silence.
fn interleave(
    frames: &[[f32; 2]],
    speaker: &[[f32; 2]],
    gain: f32,
    channels: usize,
    out: &mut [f32],
) {
    out.fill(0.0);
    if channels != 4 {
        return;
    }
    for (frame, o) in frames.iter().zip(out.chunks_exact_mut(channels)) {
        o[2] = (frame[0] * gain).clamp(-1.0, 1.0);
        o[3] = (frame[1] * gain).clamp(-1.0, 1.0);
    }
    for (frame, o) in speaker.iter().zip(out.chunks_exact_mut(channels)) {
        o[0] = frame[0].clamp(-1.0, 1.0);
        o[1] = frame[1].clamp(-1.0, 1.0);
    }
}

fn gain_from_env() -> f32 {
    let db = std::env::var("REVIVE_HAPTICS_GAIN_DB")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|db| db.is_finite())
        .unwrap_or(DEFAULT_GAIN_DB);
    10f32.powf(db / 20.0)
}

/// The `PadHaptics` group, once the title has made it.
///
/// # Safety
/// The title's image is mapped at `base`.
unsafe fn pad_haptics_group(base: usize) -> Option<usize> {
    // SAFETY: globals of the mapped image; the manager and its groups are the
    // title's, alive while its mixer runs.
    unsafe {
        let manager = std::ptr::read_volatile((base + MANAGER) as *const usize);
        if manager == 0 {
            return None;
        }
        let id = std::ptr::read_volatile((base + PAD_HAPTICS_ID) as *const u16);
        let count = std::ptr::read_volatile((manager + GROUP_COUNT) as *const u32);
        let groups = std::ptr::read_volatile((manager + GROUPS) as *const usize);
        (id != 0xffff && u32::from(id) < count && groups != 0)
            .then(|| groups + usize::from(id) * GROUP_SIZE)
    }
}

/// In front of the mixer's per-group output step.
unsafe extern "system" fn output_step(group: usize) -> usize {
    if output_active() {
        let base = IMAGE.load(Ordering::Relaxed);
        // SAFETY: the title's group, on its mixer thread, after the frame's mix and effects.
        unsafe {
            if pad_haptics_group(base) == Some(group) {
                take(group, false);
            } else {
                #[cfg(windows)]
                if pad_speaker::group() == Some(group) {
                    take(group, true);
                }
            }
        }
    }
    let original = TRAMPOLINE.load(Ordering::Acquire);
    // SAFETY: our trampoline executes the displaced prologue and jumps back.
    unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> usize>(original)(group)
    }
}

/// Copies the group's frame into the ring.
///
/// # Safety
/// `group` is the title's `PadHaptics` or `Pad` group, during its output step.
unsafe fn take(group: usize, speaker: bool) {
    // SAFETY: fields of the title's group; its buffers hold FRAME floats each.
    unsafe {
        let channels = std::ptr::read_volatile((group + GROUP_CHANNELS) as *const u32) as usize;
        let buffers = (group + GROUP_BUFFERS) as *const *const f32;
        if !speaker && LOG.load(Ordering::Relaxed) && !DESCRIBED.swap(true, Ordering::Relaxed) {
            tracing::info!(
                group = format_args!("{group:#x}"),
                channels,
                output = format_args!(
                    "{:#x}",
                    std::ptr::read_volatile((group + GROUP_OUTPUT) as *const usize)
                ),
                sends = std::ptr::read_volatile((group + GROUP_SENDS) as *const u32),
                "haptics: first PadHaptics frame"
            );
        }
        if channels == 0 {
            return;
        }
        let left = *buffers;
        let right = if channels >= 2 { *buffers.add(1) } else { left };
        if left.is_null() || right.is_null() {
            return;
        }
        let left = std::slice::from_raw_parts(left, FRAME);
        let right = std::slice::from_raw_parts(right, FRAME);
        let mut guard = lock();
        if !output_active() {
            return;
        }
        if let Some(audio) = guard.as_mut() {
            if speaker {
                if let Some(ring) = &mut audio.speaker {
                    ring.push(left, right);
                }
            } else {
                audio.haptics.push(left, right);
            }
        }
    }
}

/// Starts the controller player thread and enables ring capture once (at startup
/// when a PlayStation pad is present or `REVIVE_DS_HAPTICS=1`, or later when a
/// PlayStation pad connects after launch).
#[cfg(windows)]
fn start_player() {
    if STOPPING.load(Ordering::Acquire) || PLAYER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    {
        // Read under the lock: `install_speaker` may add the route meanwhile.
        let mut guard = lock();
        *guard = Some(Audio::new(speaker_enabled()));
    }
    ACTIVE.store(true, Ordering::Release);
    if let Err(e) = std::thread::Builder::new()
        .name("vx-haptics".into())
        .spawn(player::run)
    {
        ACTIVE.store(false, Ordering::Release);
        PLAYER_STARTED.store(false, Ordering::Release);
        tracing::warn!(error = %e, "haptics: the player thread did not start");
        return;
    }
    tracing::info!(
        gain_db = format_args!(
            "{:.1}",
            20.0 * f32::from_bits(GAIN.load(Ordering::Relaxed)).log10()
        ),
        log = LOG.load(Ordering::Relaxed),
        "haptics: the PadHaptics submix goes to the DualSense's actuators (REVIVE_DS_HAPTICS, REVIVE_HAPTICS_GAIN_DB, REVIVE_HAPTICS_LOG)"
    );
}

#[cfg(windows)]
static WAKE_SEQ: Mutex<u64> = Mutex::new(0);
#[cfg(windows)]
static WAKE: Condvar = Condvar::new();

#[cfg(windows)]
fn wake_seq() -> u64 {
    *WAKE_SEQ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(windows)]
fn wake_player() {
    let mut seq = WAKE_SEQ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *seq = seq.wrapping_add(1);
    WAKE.notify_all();
}

#[cfg(windows)]
fn wait_for_retry(since_seq: u64, timeout: std::time::Duration) {
    let guard = WAKE_SEQ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = WAKE.wait_timeout_while(guard, timeout, |seq| {
        *seq == since_seq && !STOPPING.load(Ordering::Acquire)
    });
}

/// Resume a player and report whether it needs a retry notification.
/// An inactive player can still be finishing its previous stream.
#[cfg(windows)]
fn resume_needs_wake(active: &AtomicBool, ready: &AtomicBool) -> bool {
    !active.swap(true, Ordering::AcqRel) || !ready.load(Ordering::Acquire)
}

/// A pad arriving or a change between On and Auto can resume an idle
/// player. Neither changes the format of a stream already in progress.
#[cfg(windows)]
fn resume_player() {
    if !PLAYER_STARTED.load(Ordering::Acquire) {
        start_player();
    } else if resume_needs_wake(&ACTIVE, &OUTPUT_READY) {
        wake_player();
    }
}

/// Called by [`super::playstation`] when a PlayStation pad connects after
/// launch. Wake the player on reconnection without the three-second retry.
#[cfg(windows)]
pub(super) fn on_playstation_connected() {
    if HOOKED.load(Ordering::Acquire)
        && !STOPPING.load(Ordering::Acquire)
        && !LIVE_DISABLED.load(Ordering::Acquire)
    {
        resume_player();
    }
}

/// A Bluetooth pad has its first state, so it can be opened for audio: at
/// connection it could not yet. Look now instead of at the next retry, but
/// leave a stream that already plays alone.
#[cfg(windows)]
pub(super) fn on_bluetooth_ready() {
    if PLAYER_STARTED.load(Ordering::Acquire)
        && ACTIVE.load(Ordering::Acquire)
        && !STOPPING.load(Ordering::Acquire)
        && !OUTPUT_READY.load(Ordering::Acquire)
    {
        wake_player();
    }
}

/// Updates the controller actuator gain live in dB (clamped to `-24..=24` dB).
pub(super) fn set_gain_db(db: f32) {
    if !db.is_finite() {
        return;
    }
    let linear = 10f32.powf(db.clamp(-24.0, 24.0) / 20.0);
    GAIN.store(linear.to_bits(), Ordering::Relaxed);
}

/// Whether the PadHaptics mixer hook is installed (so live toggling is available).
#[cfg(windows)]
pub(super) fn is_hooked() -> bool {
    HOOKED.load(Ordering::Acquire)
}

/// Applies a live controller audio mode (`"0"`, `"1"`, or `"auto"`) from the F10
/// menu. Returns `true` if applied immediately, or `false` if the mixer hook
/// was disabled at startup (requires restart).
#[cfg(windows)]
pub(super) fn set_live_mode(mode: &str) -> bool {
    if !HOOKED.load(Ordering::Acquire) || STOPPING.load(Ordering::Acquire) {
        return false;
    }
    let setting = parse_haptics_setting(Some(mode));
    LIVE_DISABLED.store(setting == HapticsSetting::Off, Ordering::Release);
    if setting == HapticsSetting::ForceOn
        || (setting == HapticsSetting::Auto && super::playstation::present())
    {
        resume_player();
    } else {
        ACTIVE.store(false, Ordering::Release);
        if let Some(audio) = lock().as_mut() {
            audio.clear();
        }
    }
    true
}

/// Stops ring capture and signals the controller player thread to stop on exit.
/// Safe and idempotent when called repeatedly or when haptics was never started.
#[cfg(windows)]
pub(super) fn stop() {
    STOPPING.store(true, Ordering::Release);
    ACTIVE.store(false, Ordering::Release);
    set_output_active(false);
    wake_player();
}

#[cfg(all(windows, test))]
pub(super) fn player_started_for_test() -> bool {
    PLAYER_STARTED.load(Ordering::Acquire)
}

#[cfg(all(windows, test))]
pub(super) fn reset_for_test() {
    STOPPING.store(false, Ordering::Release);
    ACTIVE.store(false, Ordering::Release);
    LIVE_DISABLED.store(false, Ordering::Release);
}

/// Puts the hook in front of the mixer's output step and starts the player
/// when enabled (on by default when a PlayStation controller is detected or
/// connects later; `REVIVE_DS_HAPTICS=0` disables it).
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and nothing of it runs yet.
#[cfg(windows)]
pub(super) unsafe fn apply_asked(base: usize, size: usize) {
    let setting = parse_haptics_setting(std::env::var("REVIVE_DS_HAPTICS").ok().as_deref());
    match setting {
        HapticsSetting::Off => {
            tracing::debug!("haptics: disabled by REVIVE_DS_HAPTICS=0");
            return;
        }
        HapticsSetting::Auto if super::playstation::mode() == super::playstation::Mode::Off => {
            tracing::debug!("haptics: skipped because REVIVE_DUALSENSE=0");
            return;
        }
        HapticsSetting::Auto | HapticsSetting::ForceOn => {}
    }
    LOG.store(
        super::playstation::env_flag("REVIVE_HAPTICS_LOG"),
        Ordering::Relaxed,
    );
    if OUTPUT_STEP + OUTPUT_PROLOGUE.len() > size || PAD_HAPTICS_ID + 2 > size {
        return;
    }
    // SAFETY: the loader verifies the full position-independent prologue
    // before installing this matching callback in the idle mixer.
    if let Err(error) = unsafe {
        vx_loader::detour(
            base + OUTPUT_STEP,
            &OUTPUT_PROLOGUE,
            &[],
            output_step as *const () as usize,
            &TRAMPOLINE,
        )
    } {
        tracing::warn!(%error, "haptics: incompatible or unavailable mixer");
        return;
    }
    GAIN.store(gain_from_env().to_bits(), Ordering::Relaxed);
    IMAGE.store(base, Ordering::Relaxed);
    // Haptics alone for now: `install_speaker` adds speech once the build is known.
    HOOKED.store(true, Ordering::Release);
    if setting == HapticsSetting::ForceOn || super::playstation::present() {
        start_player();
    } else {
        tracing::info!(
            "haptics: mixer hook ready in standby (will start automatically when a PlayStation pad connects; REVIVE_DS_HAPTICS=0 disables)"
        );
    }
}

/// Adds the speech route to an installed haptics hook. It calls and writes
/// title addresses that no code bytes vouch for, so only the caller's check
/// of the image's hash admits it; any other build keeps plain haptics.
///
/// # Safety
/// `base` is the mapped image of build 1.0.2.1 (its hash checked) and no
/// title thread runs yet.
#[cfg(windows)]
pub(super) unsafe fn install_speaker(base: usize) {
    if !HOOKED.load(Ordering::Acquire)
        || IMAGE.load(Ordering::Relaxed) != base
        || speaker_enabled()
    {
        return;
    }
    // Let players keep voice audio on their main output without losing HD
    // haptics. In that case leave all of the title's voice routes intact.
    let voice = parse_haptics_setting(std::env::var("REVIVE_DS_SPEAKER").ok().as_deref());
    // SAFETY: the caller's promise.
    let speaker = voice != HapticsSetting::Off
        && unsafe { pad_speaker::install(base, crate::runtime::image_size(base)) };
    tracing::info!(speaker, "controller audio: mixer ready");
    if !speaker {
        return;
    }
    {
        // A pad present at the start already has its player, without speech.
        let mut guard = lock();
        if let Some(audio) = guard.as_mut() {
            audio.add_speaker();
        }
        SPEAKER_INSTALLED.store(true, Ordering::Release);
    }
    // A Bluetooth stream chose its report format at setup: set it up again.
    wake_player();
}

/// Plays the ring on the controller's audio endpoint.
#[cfg(windows)]
mod player {
    use super::{ACTIVE, GAIN, LOG, RATE, STOPPING, interleave, lock, pop_audio};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, IAudioClient, IAudioRenderClient, IMMDevice,
        IMMDeviceEnumerator, MMDeviceEnumerator, eRender,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        STGM_READ,
    };
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::core::GUID;

    /// `PKEY_Device_FriendlyName`.
    const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };
    /// Buffer asked of WASAPI and how full we keep it (100 ns units / frames).
    const BUFFER_HNS: i64 = 400_000;
    const TARGET_FRAMES: u32 = RATE / 1000 * 25;
    const PCM_TAG: u16 = 1;
    const FLOAT_TAG: u16 = 3;
    const EXTENSIBLE_TAG: u16 = 0xfffe;
    const PCM_SUBTYPE: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    const FLOAT_SUBTYPE: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

    #[derive(Debug, PartialEq, Eq)]
    enum Sample {
        Float32,
        Pcm16,
    }

    /// The render loop writes four interleaved samples per frame, at the
    /// title's mixer rate. Reject other layouts before starting the client.
    fn sample_format(
        channels: u16, rate: u32, tag: u16, subtype: Option<GUID>, bits: u16, frame_bytes: u16,
    ) -> Option<Sample> {
        if channels != 4 || rate != RATE {
            return None;
        }
        let tag = match tag {
            EXTENSIBLE_TAG if subtype == Some(FLOAT_SUBTYPE) => FLOAT_TAG,
            EXTENSIBLE_TAG if subtype == Some(PCM_SUBTYPE) => PCM_TAG,
            tag => tag,
        };
        match (tag, bits, frame_bytes) {
            (FLOAT_TAG, 32, 16) => Some(Sample::Float32),
            (PCM_TAG, 16, 8) => Some(Sample::Pcm16),
            _ => None,
        }
    }

    struct Endpoint {
        render: IAudioRenderClient,
        client: IAudioClient,
        size: u32,
        sample: Sample,
    }

    pub fn run() {
        // SAFETY: COM on this thread of ours. Only the USB path needs it.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok();
        if let Err(e) = &com {
            tracing::warn!(error = %e, "controller audio: USB unavailable");
        }
        let mut announced = false;
        while !STOPPING.load(Ordering::Acquire) {
            let before_probe = super::wake_seq();
            if !ACTIVE.load(Ordering::Acquire) {
                super::wait_for_retry(before_probe, Duration::from_secs(3));
                continue;
            }
            if com.is_ok() {
                // SAFETY: COM calls with parameters built here.
                match unsafe { find() } {
                    Ok(Some((endpoint, name))) => {
                        announced = false;
                        // SAFETY: as above.
                        let result = unsafe { play(endpoint, &name) };
                        super::USB_OUTPUT.store(false, Ordering::Relaxed);
                        super::set_output_active(false);
                        if let Err(error) = result
                            && !STOPPING.load(Ordering::Acquire)
                        {
                            tracing::warn!(%error, "controller audio: USB playback stopped");
                        }
                    }
                    Ok(None) => {}
                    Err(error) => tracing::debug!(%error, "controller audio: USB probe failed"),
                }
            }
            // Also handle a stale USB endpoint that was listed but failed
            // to open or disappeared while the controller switched modes.
            if STOPPING.load(Ordering::Acquire) {
                break;
            }
            if ACTIVE.load(Ordering::Acquire) {
                if super::bluetooth::try_play() {
                    announced = false;
                } else if !announced {
                    tracing::warn!("controller audio: no USB or Bluetooth DualSense, retrying");
                    announced = true;
                }
                super::set_output_active(false);
            }
            super::wait_for_retry(before_probe, Duration::from_secs(3));
        }
    }

    /// Whether an endpoint name is the controller's.
    pub(super) fn is_dualsense(name: &str) -> bool {
        name.contains("DualSense") || name.contains("Wireless Controller")
    }

    /// Keep looking past incompatible formats and clients that failed to start.
    pub(super) fn select_endpoint<D, T, E, I, F>(
        candidates: I,
        mut open: F,
    ) -> Option<(T, String)>
    where
        I: IntoIterator<Item = (D, String)>,
        F: FnMut(&D) -> Result<Option<T>, E>,
        E: std::fmt::Display,
    {
        for (device, name) in candidates {
            if !is_dualsense(&name) {
                continue;
            }
            match open(&device) {
                Ok(Some(endpoint)) => return Some((endpoint, name)),
                Ok(None) => {
                    tracing::debug!(name, "haptics: skipping incompatible controller format");
                }
                Err(error) => {
                    tracing::debug!(name, %error, "haptics: skipping unavailable controller endpoint");
                }
            }
        }
        None
    }

    /// Returns only a successfully started, compatible USB audio stream.
    unsafe fn find() -> windows::core::Result<Option<(Endpoint, String)>> {
        // SAFETY: COM calls with parameters built here; the property and the
        // mix format are read, then freed.
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let list = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            let count = list.GetCount()?;
            let mut candidates = Vec::with_capacity(count as usize);
            for i in 0..count {
                let Ok(device) = list.Item(i) else {
                    continue;
                };
                let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
                    continue;
                };
                let Ok(mut value) = store.GetValue(&FRIENDLY_NAME) else {
                    continue;
                };
                let inner = &value.Anonymous.Anonymous;
                let name = if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
                    inner.Anonymous.pwszVal.to_string().unwrap_or_default()
                } else {
                    String::new()
                };
                let _ = PropVariantClear(&mut value);
                candidates.push((device, name));
            }
            Ok(select_endpoint(candidates, |device| open(device)))
        }
    }

    unsafe fn open(device: &IMMDevice) -> windows::core::Result<Option<Endpoint>> {
        // SAFETY: WASAPI owns the format layout and supplies cbSize bytes
        // after its header. Free the allocation even if initialisation fails.
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = client.GetMixFormat()?;
            if format.is_null() {
                return Ok(None);
            }
            let f = *format;
            let subtype = (f.wFormatTag == EXTENSIBLE_TAG && f.cbSize >= 22).then(|| {
                // WAVEFORMATEXTENSIBLE: SubFormat follows the 18-byte header and 6 more bytes.
                (format as *const u8).add(24).cast::<GUID>().read_unaligned()
            });
            let Some(sample) = sample_format(
                f.nChannels, f.nSamplesPerSec, f.wFormatTag, subtype, f.wBitsPerSample, f.nBlockAlign,
            ) else {
                CoTaskMemFree(Some(format as *const _));
                return Ok(None);
            };
            let result =
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, BUFFER_HNS, 0, format, None);
            CoTaskMemFree(Some(format as *const _));
            result?;
            let size = client.GetBufferSize()?;
            if size == 0 {
                return Ok(None);
            }
            let render: IAudioRenderClient = client.GetService()?;
            client.Start()?;
            Ok(Some(Endpoint { render, client, size, sample }))
        }
    }

    unsafe fn play(endpoint: Endpoint, name: &str) -> windows::core::Result<()> {
        let Endpoint { render, client, size, sample } = endpoint;
        let channels = 4;
        // SAFETY: an opened four-channel client, with the render buffer
        // written only between GetBuffer and ReleaseBuffer.
        unsafe {
            super::USB_OUTPUT.store(true, Ordering::Relaxed);
            super::set_output_active(true);
            let mut level = super::SpeakerLevel::from_env();
            tracing::info!(
                speaker_gain_db = level.db,
                name,
                channels,
                rate = RATE,
                ?sample,
                buffer = size,
                speaker = super::speaker_enabled(),
                "controller audio: playing on USB"
            );
            let target = TARGET_FRAMES.min(size);
            let mut frames = vec![[0f32; 2]; size as usize];
            let mut speaker = vec![[0f32; 2]; size as usize];
            let mut mixed = vec![0f32; size as usize * channels];
            let mut logged = Instant::now();
            let (mut played, mut starved, mut voice_frames) = (0u64, 0u64, 0u64);
            while !STOPPING.load(Ordering::Acquire) && ACTIVE.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(3));
                if STOPPING.load(Ordering::Acquire) {
                    break;
                }
                let padding = client.GetCurrentPadding()?;
                if padding >= target {
                    continue;
                }
                let want = (target - padding) as usize;
                level.set_usb_volume(super::speaker_override());
                let (h, s) = pop_audio(&mut frames[..want], &mut speaker[..want], &mut level);
                let got = h.max(s);
                // Nothing to play: let the endpoint run dry (it plays silence)
                // rather than add latency ahead of the next haptic sound.
                if got > 0 {
                    let data = render.GetBuffer(got as u32)?;
                    let gain = f32::from_bits(GAIN.load(Ordering::Relaxed));
                    let out = &mut mixed[..got * channels];
                    interleave(&frames[..h], &speaker[..s], gain, channels, out);
                    if sample == Sample::Float32 {
                        std::ptr::copy_nonoverlapping(out.as_ptr(), data.cast::<f32>(), out.len());
                    } else {
                        let data = std::slice::from_raw_parts_mut(data.cast::<i16>(), out.len());
                        for (d, &s) in data.iter_mut().zip(out.iter()) {
                            *d = (s * 32767.0) as i16;
                        }
                    }
                    render.ReleaseBuffer(got as u32, 0)?;
                    played += got as u64;
                    voice_frames += s as u64;
                } else if padding == 0 {
                    starved += 1;
                }
                if LOG.load(Ordering::Relaxed) && logged.elapsed() >= Duration::from_secs(5) {
                    let stats = {
                        let mut guard = lock();
                        let Some(audio) = guard.as_mut() else {
                            return Ok(());
                        };
                        let ring = &mut audio.haptics;
                        let stats = (ring.frames, ring.dropped, ring.peak);
                        ring.frames = 0;
                        ring.dropped = 0;
                        ring.peak = 0.0;
                        stats
                    };
                    let meter = std::mem::take(&mut level.meter);
                    let secs = logged.elapsed().as_secs_f32();
                    tracing::info!(
                        mixer_frames_per_s = stats.0 as f32 / secs,
                        dropped = stats.1,
                        peak_db = 20.0 * stats.2.max(1e-9).log10(),
                        played_per_s = played as f32 / secs,
                        speaker_frames = voice_frames,
                        speaker_input_peak = meter.input_peak,
                        speaker_output_peak = meter.output_peak,
                        speaker_limited = meter.limited,
                        speaker_over_full_scale = meter.over_full_scale,
                        starved,
                        "haptics: levels"
                    );
                    logged = Instant::now();
                    played = 0;
                    voice_frames = 0;
                    starved = 0;
                }
            }
            let _ = client.Stop();
            Ok(())
        }
    }

    #[test]
    fn only_compatible_four_channel_mix_formats_can_be_started() {
        let format = |tag, sub, bits, bytes| sample_format(4, RATE, tag, sub, bits, bytes);
        assert_eq!(format(FLOAT_TAG, None, 32, 16), Some(Sample::Float32));
        assert_eq!(format(PCM_TAG, None, 16, 8), Some(Sample::Pcm16));
        assert_eq!(format(EXTENSIBLE_TAG, Some(FLOAT_SUBTYPE), 32, 16), Some(Sample::Float32));
        assert_eq!(format(EXTENSIBLE_TAG, Some(PCM_SUBTYPE), 16, 8), Some(Sample::Pcm16));
        assert_eq!(format(EXTENSIBLE_TAG, None, 16, 8), None);
        assert_eq!(format(EXTENSIBLE_TAG, Some(FLOAT_SUBTYPE), 16, 8), None);
        assert_eq!(format(PCM_TAG, None, 24, 12), None);
        assert_eq!(format(0x55, None, 16, 8), None);
        assert_eq!(format(FLOAT_TAG, None, 32, 8), None);
        assert_eq!(sample_format(2, RATE, FLOAT_TAG, None, 32, 8), None);
        assert_eq!(sample_format(4, 44_100, PCM_TAG, None, 16, 8), None);
    }
}

/// Hooks the mixer when `REVIVE_DS_HAPTICS` is on (default on when a PlayStation
/// controller is detected; `0` disables), once, in the main image.
#[cfg(windows)]
pub(super) fn install() {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(base) = crate::runtime::main_image() else {
        return;
    };
    // SAFETY: called while the HLE modules are set up, before the title runs.
    unsafe { apply_asked(base, crate::runtime::image_size(base)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_keeps_order_and_drops_oldest() {
        let mut r = Ring::new(4);
        r.push(&[1.0, 2.0, 3.0], &[-1.0, -2.0, -3.0]);
        r.push(&[4.0, 5.0], &[-4.0, -5.0]);
        assert_eq!(r.dropped, 1);
        assert_eq!(r.frames, 2);
        assert_eq!(r.peak, 5.0);
        let mut out = [[0.0; 2]; 8];
        assert_eq!(r.pop_into(&mut out), 4);
        assert_eq!(
            out[..4],
            [[2.0, -2.0], [3.0, -3.0], [4.0, -4.0], [5.0, -5.0]]
        );
        assert_eq!(r.pop_into(&mut out), 0);
        r.push(&[1.0, 2.0, 3.0], &[0.0; 3]);
        r.trim(1);
        assert_eq!(r.pop_into(&mut out), 1);
        assert_eq!(out[0], [3.0, 0.0]);
    }

    #[test]
    fn interleaves_on_channels_3_and_4() {
        let mut out = [9.0f32; 8];
        interleave(&[[0.1, -0.2], [0.5, 0.9]], &[], 2.0, 4, &mut out);
        assert_eq!(out, [0.0, 0.0, 0.2, -0.4, 0.0, 0.0, 1.0, 1.0]);
        // Fewer than 4 channels: nothing is played.
        let mut out = [9.0f32; 4];
        interleave(&[[0.1, 0.2], [0.3, 0.4]], &[[1.0; 2]], 1.0, 2, &mut out);
        assert_eq!(out, [0.0; 4]);
    }

    #[test]
    fn live_usb_volume_scales_limited_speech_and_resets_without_affecting_actuators() {
        let mut level = SpeakerLevel::new(Some("6"));
        let input = [[0.10, -0.75]];
        let mut reference = input;
        level.apply(&mut reference);
        assert!(reference[0][1].abs() > 0.8);
        for (setting, factor) in [
            (Some(50), 0.5),
            (Some(0), 0.0),
            (None, 1.0),
            (Some(100), 1.0),
        ] {
            level.set_usb_volume(setting);
            let mut voice = input;
            level.apply(&mut voice);
            let mut out = [0.0; 4];
            interleave(&[[0.25, -0.12]], &voice, 2.0, 4, &mut out);
            assert_eq!(out[..2], reference[0].map(|v| v * factor));
            assert_eq!(out[2..], [0.50, -0.24]);
        }
    }

    #[test]
    fn automatic_volume_is_full_on_usb_and_the_preset_on_bluetooth() {
        assert_eq!(active_volume(None, true, 49), 100);
        assert_eq!(active_volume(None, false, 49), 49);
        assert_eq!(active_volume(None, false, 80), 80);
        for usb in [true, false] {
            assert_eq!(active_volume(Some(0), usb, 80), 0);
            assert_eq!(active_volume(Some(30), usb, 80), 30);
        }
    }

    #[test]
    fn speech_joins_a_running_player_and_keeps_its_haptics() {
        let mut audio = Audio::new(false);
        audio.haptics.push(&[0.5], &[-0.5]);
        audio.add_speaker();
        audio.speaker.as_mut().unwrap().push(&[0.25], &[0.25]);
        audio.add_speaker(); // a second time drops nothing
        let mut frames = [[0.0; 2]; 1];
        let mut voice = [[0.0; 2]; 1];
        assert_eq!(audio.pop(&mut frames, &mut voice), (1, 1));
        assert_eq!((frames[0], voice[0]), ([0.5, -0.5], [0.25, 0.25]));
    }

    #[cfg(windows)]
    #[test]
    fn speech_is_not_installed_without_the_haptics_hook() {
        // Returns before it reads the image: the address is not mapped.
        // SAFETY: as said; `IMAGE` is never this address in tests.
        unsafe { install_speaker(0x1000) };
        assert!(!speaker_enabled());
        assert!(!speaker_available());
    }

    #[test]
    fn speaker_gain_defaults_to_unity_and_ignores_invalid_levels() {
        for raw in [
            None,
            Some(""),
            Some("nan"),
            Some("inf"),
            Some("-inf"),
            Some("6dB"),
            Some("0"),
        ] {
            let mut level = SpeakerLevel::new(raw);
            let original = [[-0.95, 0.8], [0.0, 1.0]];
            let mut voice = original;
            level.apply(&mut voice);
            assert_eq!(voice, original);
            assert_eq!(level.meter.limited, 0);
        }
        assert_eq!(SpeakerLevel::new(Some("-100")).db, -24.0);
        assert_eq!(SpeakerLevel::new(Some("100")).db, 12.0);
        assert_eq!(SpeakerLevel::new(Some(" +6 ")).db, 6.0);
    }

    #[test]
    fn speaker_boost_uses_a_smooth_knee_on_loud_peaks_and_keeps_motors_independent() {
        let mut level = SpeakerLevel::new(Some("6"));
        let mut voice = [
            [0.10, -0.10],
            [0.45, -0.45],
            [1.0, -1.0],
            [f32::NAN, f32::INFINITY],
        ];
        level.apply(&mut voice);
        assert!((voice[0][0] - 0.199526).abs() < 0.00001);
        assert!(voice[1][0] > 0.8 && voice[1][0] < 0.45 * level.linear);
        assert!(voice[2][0] > voice[1][0] && voice[2][0] < 1.0);
        for [left, right] in voice {
            assert_eq!(left, -right);
        }
        assert_eq!(voice[3], [0.0, 0.0]);
        assert_eq!(level.meter.input_peak, 1.0);
        assert_eq!(level.meter.output_peak, voice[2][0]);
        assert_eq!(level.meter.limited, 4);
        assert_eq!(level.meter.over_full_scale, 2);
        let mut out = [0.0; 4];
        interleave(&[[0.12, -0.25]], &voice, 2.0, 4, &mut out);
        assert_eq!(&out[..2], &voice[0]);
        assert_eq!(&out[2..], &[0.24, -0.5]);
    }

    #[test]
    fn speaker_and_actuators_have_independent_lengths_and_gain() {
        let mut audio = Audio::new(true);
        audio.haptics.push(&[0.4], &[-0.3]);
        let mono = [0.6, -2.0];
        audio.speaker.as_mut().unwrap().push(&mono, &mono);
        let mut frames = [[8.0; 2]; 3];
        let mut voice = [[8.0; 2]; 3];
        let (h, s) = audio.pop(&mut frames, &mut voice);
        assert_eq!((h, s), (1, 2));
        assert_eq!(&frames[1..], &[[0.0; 2]; 2]);
        assert_eq!(voice[2], [0.0; 2]);
        let mut out = [8.0; 8];
        interleave(&frames[..h], &voice[..s], 2.0, 4, &mut out);
        assert_eq!(out, [0.6, 0.6, 0.8, -0.6, -1.0, -1.0, 0.0, 0.0]);
        audio.speaker.as_mut().unwrap().push(&mono, &mono);
        assert_eq!(audio.pop(&mut frames, &mut voice), (0, 2));
        assert_eq!(frames, [[0.0; 2]; 3]);
    }

    #[test]
    fn reconnect_discards_old_audio_and_unavailable_speaker_stays_silent() {
        let mut frames = [[8.0; 2]; 2];
        let mut voice = [[8.0; 2]; 2];
        let mut audio = Audio::new(true);
        audio.haptics.push(&[0.5], &[-0.5]);
        audio.speaker.as_mut().unwrap().push(&[0.1], &[0.1]);
        audio.clear();
        assert_eq!(audio.pop(&mut frames, &mut voice), (0, 0));
        assert_eq!(frames, [[0.0; 2]; 2]);
        assert_eq!(voice, [[0.0; 2]; 2]);
        let mut unavailable = Audio::new(false);
        unavailable.haptics.push(&[0.5], &[-0.5]);
        voice.fill([8.0; 2]);
        assert_eq!(unavailable.pop(&mut frames, &mut voice), (1, 0));
        assert_eq!(frames[0], [0.5, -0.5]);
        assert_eq!(voice, [[0.0; 2]; 2]);
    }

    #[cfg(windows)]
    #[test]
    fn endpoint_names() {
        assert!(player::is_dualsense(
            "Speakers (DualSense Wireless Controller)"
        ));
        assert!(player::is_dualsense("Speakers (Wireless Controller)"));
        assert!(!player::is_dualsense("Speakers (Realtek(R) Audio)"));
    }

    #[cfg(windows)]
    #[test]
    fn endpoint_selection_skips_failed_or_incompatible_clients_until_one_starts() {
        let candidates = vec![
            (0u32, "Speakers (Realtek(R) Audio)".to_owned()),
            (1u32, "Speakers (Wireless Controller)".to_owned()),
            (2u32, "Headset (Wireless Controller)".to_owned()),
            (3u32, "Speakers (DualSense Wireless Controller)".to_owned()),
        ];
        let picked = player::select_endpoint(candidates, |&id| match id {
            1 => Err("AUDCLNT_E_DEVICE_INVALIDATED"),
            2 => Ok(None),
            3 => Ok(Some(id)),
            other => panic!("non-DualSense endpoint {other} should not be probed"),
        });
        assert_eq!(
            picked,
            Some((3u32, "Speakers (DualSense Wireless Controller)".to_owned()))
        );

        // No endpoint becomes ready if every candidate failed or was incompatible.
        let none = player::select_endpoint(
            vec![
                (10u32, "Speakers (Wireless Controller)".to_owned()),
                (11u32, "Headset (DualSense Wireless Controller)".to_owned()),
            ],
            |&id| if id == 10 { Err("unavailable") } else { Ok(None::<u32>) },
        );
        assert_eq!(none, None);
    }

    #[cfg(windows)]
    #[test]
    fn reconnects_and_repeated_live_modes_only_wake_an_idle_player() {
        let active = AtomicBool::new(true);
        let ready = AtomicBool::new(true);
        assert!(!resume_needs_wake(&active, &ready));
        assert!(!resume_needs_wake(&active, &ready));
        active.store(false, Ordering::Release);
        assert!(resume_needs_wake(&active, &ready));
        assert!(active.load(Ordering::Acquire));
        ready.store(false, Ordering::Release);
        assert!(resume_needs_wake(&active, &ready));
    }

    #[cfg(windows)]
    #[test]
    fn wake_player_interrupts_reconnect_wait_promptly() {
        use std::time::{Duration, Instant};

        let seq = wake_seq();
        let waker = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(20));
            wake_player();
        });
        let started = Instant::now();
        wait_for_retry(seq, Duration::from_secs(3));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "retry wait should wake promptly on USB reconnect or shutdown"
        );
        waker.join().unwrap();
    }

    #[test]
    fn haptics_env_parser_trims_whitespace() {
        assert_eq!(parse_haptics_setting(None), HapticsSetting::Auto);
        assert_eq!(parse_haptics_setting(Some("")), HapticsSetting::Auto);
        assert_eq!(parse_haptics_setting(Some("   ")), HapticsSetting::Auto);
        assert_eq!(parse_haptics_setting(Some("0")), HapticsSetting::Off);
        // Windows cmd `set REVIVE_DS_HAPTICS=0 && ...` leaves a trailing space.
        assert_eq!(parse_haptics_setting(Some("0 ")), HapticsSetting::Off);
        assert_eq!(parse_haptics_setting(Some(" off ")), HapticsSetting::Off);
        assert_eq!(parse_haptics_setting(Some("FALSE")), HapticsSetting::Off);
        assert_eq!(parse_haptics_setting(Some("1")), HapticsSetting::ForceOn);
        assert_eq!(parse_haptics_setting(Some("1 ")), HapticsSetting::ForceOn);
        assert_eq!(
            parse_haptics_setting(Some(" true ")),
            HapticsSetting::ForceOn
        );
    }

    #[test]
    fn live_gain_updates_linear_scale_and_clamps() {
        set_gain_db(0.0);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - 1.0).abs() < 1e-5);
        set_gain_db(6.0);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - 1.995_262).abs() < 1e-4);
        set_gain_db(100.0);
        let max_scale = 10f32.powf(24.0 / 20.0);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - max_scale).abs() < 1e-4);
        set_gain_db(-100.0);
        let min_scale = 10f32.powf(-24.0 / 20.0);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - min_scale).abs() < 1e-5);
        set_gain_db(f32::NAN);
        set_gain_db(f32::INFINITY);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - min_scale).abs() < 1e-5);
    }
}
