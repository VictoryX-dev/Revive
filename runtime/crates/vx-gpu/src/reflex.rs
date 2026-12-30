//! Reflex (NVIDIA's low latency mode): the driver holds the title's update
//! thread at the start of a game tick until the card can take the frame that
//! tick makes, so the frame's input is read as late as it can be and no
//! frame waits in the queue behind another.
//!
//! The driver needs two things from an application: a call in which it may
//! sleep, just before a frame's simulation reads its input, and markers that
//! say where a frame's simulation, its submission and its present begin and
//! end, each with the frame's number. The title has neither (a console has
//! no such driver), so the layer gives both from what it knows of the
//! title's frame:
//!
//! - The sleep and the simulation's markers stand around the title's
//!   in-game tick (`vx_game::hooks::Hooks::ingame_tick`), on its update
//!   thread: the tick runs the job graph that reads the pads, updates the
//!   game, then waits for the render thread and builds the frame's draws.
//! - The submission begins where the title's submit thread begins a frame
//!   (the origin event, [`crate::frame`]) and ends at its present; the
//!   present's markers stand around the layer's present of it. With frame
//!   generation that is where the frame is handed over: the driver puts the
//!   number on the swap chain's next present, whichever picture that shows.
//!
//! A frame's number is given at its tick and has to stand on its present,
//! which another thread makes a tick or two later. It goes there with the
//! frame, by the three places where the title hands a frame on:
//!
//! - The update thread flips the frame heaps once in the tick, when the
//!   render thread has finished the frame before and before it is let into
//!   this one ([`frame_built`]): the tick's number waits there for the
//!   render thread. A number still waiting from an earlier flip is of a
//!   frame the render thread never began.
//! - The render thread begins a frame by posting its token item to the
//!   submit thread ([`frame_posted`], `Hooks::post_frame_token`): the
//!   number joins a queue in the items' order, or with no number waiting
//!   (a frame no tick built: the loading screen) a new one does.
//! - The submit thread runs that item as the origin event and takes the
//!   queue's oldest number; the present that follows carries it.
//!
//! A tick that builds no frame (a change of the game's state) marks a
//! simulation whose number no present takes.
//!
//! The calls are NVAPI's (`nvapi64.dll`): the driver's own on Windows, and
//! under Proton dxvk-nvapi's, which hands them to vkd3d-proton's low latency
//! device (`VK_NV_low_latency2`). dxvk-nvapi numbers the frames anew in the
//! order it first sees each; vkd3d-proton takes the number 0 as none,
//! expects the presents' numbers to rise, and gives each submission the
//! lowest number of a simulation start above the last present's end. Numbers
//! from one counter, first marked at their ticks and presented in the ticks'
//! order, meet all of it; where frames of ticks and frames of none mix (into
//! and out of the loading screen) a present can come out of order, and
//! vkd3d-proton then leaves it without a number.
//!
//! The mode is asked for ([`set`]: off, on, or on with boost, which also
//! holds the card at its highest clock whatever the load) by the layer's
//! settings, at the start and from its menu while the title runs. What is
//! asked for is given to the driver by the title's thread that next comes
//! to a tick, an origin event or a present, so NVAPI is first called where
//! the host device is sure to be there, and is not loaded at all while the
//! mode stays off.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use windows::core::Interface;

/// NVAPI's functions, by their numbers for `nvapi_QueryInterface`.
const INITIALIZE: u32 = 0x0150_E828;
const SET_SLEEP_MODE: u32 = 0xAC1C_A9E0;
const SLEEP: u32 = 0x852C_D1D2;
const SET_LATENCY_MARKER: u32 = 0xD998_4C05;

/// `NV_SET_SLEEP_MODE_PARAMS_V1`.
#[repr(C)]
struct SleepMode {
    version: u32,
    low_latency: u8,
    boost: u8,
    /// The shortest frame the driver's sleep allows, 0 for no limit.
    minimum_interval_us: u32,
    use_markers: u8,
    use_min_queue_time: u8,
    reserved: [u8; 30],
}

/// `NV_LATENCY_MARKER_PARAMS_V1`.
#[repr(C)]
struct Marker {
    version: u32,
    frame: u64,
    kind: u32,
    reserved0: u64,
    reserved: [u8; 56],
}

const _: () = assert!(size_of::<SleepMode>() == 44 && size_of::<Marker>() == 88);

/// A structure's version word: its size, and version 1 above it.
const fn version<T>() -> u32 {
    size_of::<T>() as u32 | 1 << 16
}

/// `NV_LATENCY_MARKER_TYPE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Kind {
    SimulationStart = 0,
    SimulationEnd = 1,
    SubmitStart = 2,
    SubmitEnd = 3,
    PresentStart = 4,
    PresentEnd = 5,
}

struct Api {
    /// Through Streamline (`crate::slfg`, whose frame generation needs its
    /// Reflex): the NVAPI fields are not used.
    streamline: bool,
    /// The host device (it lives as long as the process), as NVAPI takes it.
    device: usize,
    set_sleep_mode: unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32,
    sleep: unsafe extern "C" fn(*mut c_void) -> i32,
    marker: unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32,
}

/// What the driver's low latency mode is asked to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Mode {
    Off = 0,
    On = 1,
    /// On, and the card held at its highest clock.
    Boost = 2,
}

/// NVAPI's calls, or why there are none; looked for when the mode is first
/// asked to be on.
static API: OnceLock<Result<Api, String>> = OnceLock::new();
/// The mode asked for, the one last given to the driver (`NONE` before the
/// first), and whether the driver has the mode on.
static WANTED: AtomicU8 = AtomicU8::new(Mode::On as u8);
static GIVEN: AtomicU8 = AtomicU8::new(NONE);
static ACTIVE: AtomicBool = AtomicBool::new(false);
const NONE: u8 = u8::MAX;

/// Asks for `mode`, from any thread at any time.
pub fn set(mode: Mode) {
    WANTED.store(mode as u8, Relaxed);
}

/// For the settings menu: how the mode stands now.
pub fn status() -> String {
    let wanted = wanted_now();
    if GIVEN.load(Relaxed) != wanted {
        return vx_core::i18n::text("status.reflex_next_frame").to_owned();
    }
    match API.get() {
        Some(Err(why)) if wanted != Mode::Off as u8 => vx_core::i18n::format("status.not_there", &[why]),
        _ if wanted != Mode::Off as u8 && !ACTIVE.load(Relaxed) => {
            vx_core::i18n::text("status.reflex_refused").to_owned()
        }
        _ => String::new(),
    }
}

/// The calls while the mode is on. A change of what is asked for is given
/// to the driver first.
/// The mode asked for; at least on while Streamline generates frames,
/// which needs Reflex.
fn wanted_now() -> u8 {
    let wanted = WANTED.load(Relaxed);
    if wanted == Mode::Off as u8 && crate::slfg::live() && crate::dlssfg::asked_count() != 0 { Mode::On as u8 } else { wanted }
}

fn api() -> Option<&'static Api> {
    let wanted = wanted_now();
    if GIVEN.load(Relaxed) != wanted {
        give(wanted);
    }
    if ACTIVE.load(Relaxed) { API.get()?.as_ref().ok() } else { None }
}

/// Gives the mode asked for to the driver: one thread at a time.
#[cold]
fn give(wanted: u8) {
    static GIVING: Mutex<()> = Mutex::new(());
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    if GIVEN.load(Relaxed) == wanted {
        return;
    }
    let on = wanted != Mode::Off as u8;
    // Off with NVAPI never loaded: nothing to tell the driver.
    let api = if on { Some(API.get_or_init(load)) } else { API.get() };
    let active = match api {
        None => false,
        Some(Err(why)) => {
            if on {
                tracing::info!("Reflex: not available: {why}");
            }
            false
        }
        Some(Ok(api)) => {
            let boost = wanted == Mode::Boost as u8;
            let mut mode = SleepMode {
                version: version::<SleepMode>(),
                low_latency: u8::from(on),
                boost: u8::from(boost),
                minimum_interval_us: 0,
                use_markers: 1,
                use_min_queue_time: 0,
                reserved: [0; 30],
            };
            // SAFETY: the host device and a structure of the version it
            // names. The mode is the device's: a swap chain made later
            // takes it.
            let status = if api.streamline {
                crate::slfg::reflex_set(u32::from(on) + u32::from(boost))
            } else {
                unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut mode) }
            };
            if status != 0 {
                tracing::warn!(status, "Reflex: NvAPI_D3D_SetSleepMode refused the low latency mode (status -3: the driver has none)");
                false
            } else if on {
                tracing::info!(
                    boost,
                    "Reflex: low latency mode on; the update thread sleeps before each game tick for as long as the driver says"
                );
                true
            } else {
                tracing::info!("Reflex: low latency mode off");
                false
            }
        }
    };
    ACTIVE.store(active, Relaxed);
    GIVEN.store(wanted, Relaxed);
}

fn load() -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let host = crate::host::host().ok_or("no host device")?;
    if crate::slfg::reflex_ready() {
        unsafe extern "C" fn unused_mode(_: *mut c_void, _: *mut SleepMode) -> i32 {
            -1
        }
        unsafe extern "C" fn unused_sleep(_: *mut c_void) -> i32 {
            -1
        }
        unsafe extern "C" fn unused_marker(_: *mut c_void, _: *mut Marker) -> i32 {
            -1
        }
        tracing::info!("Reflex: through Streamline (its frame generation needs Streamline's Reflex and PCL markers)");
        return Ok(Api { streamline: true, device: 0, set_sleep_mode: unused_mode, sleep: unused_sleep, marker: unused_marker });
    }
    let name: Vec<u16> = "nvapi64.dll\0".encode_utf16().collect();
    // SAFETY: a terminated name.
    let module = unsafe { LoadLibraryW(name.as_ptr()) };
    if module.is_null() {
        return Err("no nvapi64.dll: the card's driver is not NVIDIA's".into());
    }
    // SAFETY: a loaded module and a terminated name.
    let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }
        .ok_or("nvapi64.dll has no nvapi_QueryInterface")?;
    // SAFETY: NVAPI's one export, which takes a function's number and
    // returns the function or null.
    let query: unsafe extern "C" fn(u32) -> *mut c_void = unsafe { std::mem::transmute(query) };
    let find = |id: u32, name: &str| {
        // SAFETY: as above.
        let f = unsafe { query(id) };
        if f.is_null() { Err(format!("NVAPI has no {name}")) } else { Ok(f) }
    };
    // SAFETY: each is NVAPI's function of that number, with its signature
    // from NVAPI's header.
    let (initialize, set_sleep_mode, sleep, marker) = unsafe {
        (
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(find(INITIALIZE, "NvAPI_Initialize")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32>(find(
                SET_SLEEP_MODE,
                "NvAPI_D3D_SetSleepMode",
            )?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void) -> i32>(find(SLEEP, "NvAPI_D3D_Sleep")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32>(find(
                SET_LATENCY_MARKER,
                "NvAPI_D3D_SetLatencyMarker",
            )?),
        )
    };
    // SAFETY: NVAPI's initialisation, which takes nothing.
    let status = unsafe { initialize() };
    if status != 0 {
        return Err(format!("NvAPI_Initialize: status {status}"));
    }
    Ok(Api { streamline: false, device: host.device.as_raw() as usize, set_sleep_mode, sleep, marker })
}

/// A frame's number, and whether a tick gave it.
type Frame = (u64, bool);

/// Frames whose token item the render thread has posted and the submit
/// thread has not run, oldest first, and the frame the submit thread is in.
struct Submitting {
    posted: VecDeque<Frame>,
    current: Option<Frame>,
}

impl Submitting {
    const fn new() -> Self {
        Self {
            posted: VecDeque::new(),
            current: None,
        }
    }
}

/// The render thread ends a frame only when the submit thread has made the
/// present before last (one present is in flight), so more posted frames
/// than this are of items that did not come to the origin event.
const POSTED: usize = 4;

/// Lock-free and queue-backed state tracking frame IDs across the title's
/// update (`ingame_tick` / `frameheap_flip`), render (`post_frame_token`),
/// and submit (`WaitFrameEventX(ORIGIN)` / `PresentX`) threads.
struct PhaseState {
    /// Monotonic counter the frames' numbers come from (the first is 1).
    last: AtomicU64,
    /// The frame of the tick being run (only the update thread ticks).
    tick: AtomicU64,
    /// The last tick frame whose heaps flipped.
    flipped: AtomicU64,
    /// The last tick frame whose `SimulationEnd` marker was emitted.
    sim_ended: AtomicU64,
    /// The frame the update thread has built and the render thread has not
    /// begun, 0 for none.
    built: AtomicU64,
    /// The number of the frame currently being presented.
    presenting: AtomicU64,
    /// Queue of posted frames and the active submit-thread frame.
    submitting: Mutex<Submitting>,
    /// Telemetry counters since the last report line.
    of_a_tick: AtomicU64,
    of_their_own: AtomicU64,
    not_begun: AtomicU64,
    not_run: AtomicU64,
}

impl PhaseState {
    const fn new() -> Self {
        Self {
            last: AtomicU64::new(0),
            tick: AtomicU64::new(0),
            flipped: AtomicU64::new(0),
            sim_ended: AtomicU64::new(0),
            built: AtomicU64::new(0),
            presenting: AtomicU64::new(0),
            submitting: Mutex::new(Submitting::new()),
            of_a_tick: AtomicU64::new(0),
            of_their_own: AtomicU64::new(0),
            not_begun: AtomicU64::new(0),
            not_run: AtomicU64::new(0),
        }
    }

    fn next_number(&self) -> u64 {
        self.last.fetch_add(1, Relaxed) + 1
    }

    fn begin_tick(&self, frame: u64, mut emit: impl FnMut(u64, Kind)) {
        self.tick.store(frame, Relaxed);
        emit(frame, Kind::SimulationStart);
    }

    /// Marks `SimulationEnd` at most once per active simulation tick.
    fn end_simulation(&self, mut emit: impl FnMut(u64, Kind)) {
        let frame = self.tick.load(Relaxed);
        if frame != 0 && self.sim_ended.swap(frame, Relaxed) != frame {
            emit(frame, Kind::SimulationEnd);
        }
    }

    fn end_tick(&self, emit: impl FnMut(u64, Kind)) {
        self.end_simulation(emit);
        self.tick.store(0, Relaxed);
    }

    fn note_frame_built(&self, emit: impl FnMut(u64, Kind)) {
        let frame = self.tick.load(Relaxed);
        if frame != 0 && self.flipped.swap(frame, Relaxed) != frame {
            self.end_simulation(emit);
            if self.built.swap(frame, Relaxed) != 0 {
                self.not_begun.fetch_add(1, Relaxed);
            }
        }
    }

    fn note_frame_posted(&self, token: u64, active: bool) {
        let built = self.built.swap(0, Relaxed);
        if token != 0 {
            self.not_begun.fetch_add(u64::from(built != 0), Relaxed);
            return;
        }
        if !active {
            return;
        }
        let frame = if built != 0 { (built, true) } else { (self.next_number(), false) };
        let mut submitting = self.submitting.lock().unwrap_or_else(PoisonError::into_inner);
        submitting.posted.push_back(frame);
        while submitting.posted.len() > POSTED {
            submitting.posted.pop_front();
            self.not_run.fetch_add(1, Relaxed);
        }
    }

    fn begin_submit(&self, mut emit: impl FnMut(u64, Kind)) {
        let (aborted, frame) = {
            let mut submitting = self.submitting.lock().unwrap_or_else(PoisonError::into_inner);
            let frame = submitting.posted.pop_front().unwrap_or_else(|| (self.next_number(), false));
            let aborted = submitting.current.replace(frame).map(|(prev, _)| prev);
            (aborted, frame.0)
        };
        if let Some(prev) = aborted {
            self.not_run.fetch_add(1, Relaxed);
            emit(prev, Kind::SubmitEnd);
        }
        emit(frame, Kind::SubmitStart);
    }

    fn begin_present(&self, mut emit: impl FnMut(u64, Kind)) -> u64 {
        let current = self.submitting.lock().unwrap_or_else(PoisonError::into_inner).current.take();
        let had_submit_start = current.is_some();
        let (frame, ticked) = current.unwrap_or_else(|| (self.next_number(), false));
        if ticked { &self.of_a_tick } else { &self.of_their_own }.fetch_add(1, Relaxed);
        if !had_submit_start {
            emit(frame, Kind::SubmitStart);
        }
        emit(frame, Kind::SubmitEnd);
        emit(frame, Kind::PresentStart);
        self.presenting.store(frame, Relaxed);
        frame
    }

    fn end_present(&self, frame: u64, mut emit: impl FnMut(u64, Kind)) {
        if frame != 0 {
            emit(frame, Kind::PresentEnd);
        }
    }
}

static PHASES: PhaseState = PhaseState::new();

/// Since the last line: sleeps, their microseconds and the longest; calls
/// NVAPI refused.
static SLEEPS: AtomicU64 = AtomicU64::new(0);
static SLEPT_US: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

fn mark(api: &Api, frame: u64, kind: Kind) {
    if api.streamline {
        if crate::slfg::pcl_marker(frame, kind as u32) != 0 {
            REFUSED.fetch_add(1, Relaxed);
        }
        return;
    }
    let mut marker = Marker { version: version::<Marker>(), frame, kind: kind as u32, reserved0: 0, reserved: [0; 56] };
    // SAFETY: the host device and a structure of the version it names.
    if unsafe { (api.marker)(api.device as *mut c_void, &mut marker) } != 0 {
        REFUSED.fetch_add(1, Relaxed);
    }
}

fn parse_sleep_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether [`tick_begin`] invokes the driver's pre-tick sleep (`VICTORYX_REFLEX_SLEEP`,
/// default `1`). Setting `VICTORYX_REFLEX_SLEEP=0` keeps Reflex initialized and all
/// Streamline PCL frame markers active (required by DLSS Frame Generation) while
/// allowing one queued frame ahead so copy-queue work can overlap with graphics
/// work instead of waiting behind the pre-tick sleep.
fn sleep_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_sleep_enabled(std::env::var("VICTORYX_REFLEX_SLEEP").ok().as_deref());
        if !on {
            tracing::info!(
                "Reflex: pre-tick CPU sleep disabled (VICTORYX_REFLEX_SLEEP=0); Streamline Reflex & PCL markers remain active for frame generation"
            );
        }
        on
    })
}

/// The title's update thread is about to run a game tick: the driver's
/// sleep, then the simulation of a new frame begins.
pub fn tick_begin() {
    let Some(api) = api() else { return };
    let frame = PHASES.next_number();
    if sleep_enabled() {
        let _zone = vx_tracy::zone!("Reflex: the driver's sleep before the game tick");
        let before = Instant::now();
        let refused = if api.streamline {
            crate::slfg::reflex_sleep(frame) != 0
        } else {
            // SAFETY: the host device.
            unsafe { (api.sleep)(api.device as *mut c_void) != 0 }
        };
        if refused {
            REFUSED.fetch_add(1, Relaxed);
        }
        slept(before.elapsed().as_micros() as u64);
    }
    PHASES.begin_tick(frame, |f, kind| mark(api, f, kind));
}

/// Counts a sleep before a game tick of `us` microseconds, for [`line`].
fn slept(us: u64) {
    SLEEPS.fetch_add(1, Relaxed);
    SLEPT_US.fetch_add(us, Relaxed);
    LONGEST_US.fetch_max(us, Relaxed);
}

/// Marks `SIMULATION_END` for the active simulation tick once (idempotent
/// across [`frame_built`] at `frameheap_flip` entry and [`tick_end`] when
/// the game tick returns).
pub fn simulation_end() {
    PHASES.end_simulation(|frame, kind| {
        if let Some(api) = api() {
            mark(api, frame, kind);
        }
    });
}

/// The game tick [`tick_begin`] opened has returned.
pub fn tick_end() {
    PHASES.end_tick(|frame, kind| {
        if let Some(api) = api() {
            mark(api, frame, kind);
        }
    });
}

/// The update thread flips the frame heaps: closes `SIMULATION_END` right at
/// `frameheap_flip` entry before the render thread begins the built frame,
/// and hands the tick's frame number over. Outside a tick (the title's start
/// and end) and at a tick's second flip, nothing.
pub fn frame_built() {
    PHASES.note_frame_built(|frame, kind| {
        if let Some(api) = api() {
            mark(api, frame, kind);
        }
    });
}

/// The render thread posts a frame's token item, with the token the frame's
/// record has: 0 for a new frame, whose item the submit thread runs as the
/// origin event. A record that has its token is shown again with no origin
/// event; its present takes a number of its own.
pub fn frame_posted(token: u64) {
    PHASES.note_frame_posted(token, ACTIVE.load(Relaxed));
}

/// The title's submit thread begins submitting a frame once the origin
/// event's wait and housekeeping have finished: the oldest posted one, or
/// with none posted one of its own.
pub(crate) fn submit_begin() {
    let Some(api) = api() else { return };
    PHASES.begin_submit(|frame, kind| mark(api, frame, kind));
}

/// The title presents: the frame its submission ends and its present
/// begins with, for [`present_end`]; 0 without the mode.
pub(crate) fn present_begin() -> u64 {
    let Some(api) = api() else { return 0 };
    PHASES.begin_present(|frame, kind| mark(api, frame, kind))
}

pub(crate) fn presenting() -> u64 {
    if ACTIVE.load(Relaxed) { PHASES.presenting.load(Relaxed) } else { 0 }
}

/// The present [`present_begin`] opened has been made.
pub(crate) fn present_end(frame: u64) {
    if frame != 0
        && let Some(api) = api()
    {
        PHASES.end_present(frame, |f, kind| mark(api, f, kind));
    }
}

/// The log's lines of what was counted since the last, while the mode is
/// on, right after the frame line (`crate::host`'s meter): the sleeps for a
/// release build too, indented as that line's continuation, where there
/// were any (none with `VICTORYX_REFLEX_SLEEP=0` or without a game tick).
pub(crate) fn line() {
    // Taken while the mode is off too: sleeps from before it went off are
    // not of the time since the last line once it is on again.
    let sleeps = SLEEPS.swap(0, Relaxed);
    let slept = SLEPT_US.swap(0, Relaxed);
    let longest = LONGEST_US.swap(0, Relaxed);
    if !ACTIVE.load(Relaxed) {
        return;
    }
    if sleeps != 0 {
        tracing::info!(
            "  Reflex: {} sleeps before a game tick since the last line, {:.1} ms on average, the longest {:.1} ms",
            sleeps,
            slept as f64 / 1e3 / sleeps as f64,
            longest as f64 / 1e3,
        );
    }
    tracing::debug!(
        "Reflex since the last line: {} sleeps before a game tick, {:.1} ms on average, the longest {:.1} ms; presents with a tick's frame number {} and with one of their own {}; built frames the render thread did not begin {} and posted ones the submit thread did not {}; calls refused {}",
        sleeps,
        slept as f64 / 1e3 / sleeps.max(1) as f64,
        longest as f64 / 1e3,
        PHASES.of_a_tick.swap(0, Relaxed),
        PHASES.of_their_own.swap(0, Relaxed),
        PHASES.not_begun.swap(0, Relaxed),
        PHASES.not_run.swap(0, Relaxed),
        REFUSED.swap(0, Relaxed),
    );
}

/// For tests of [`line`] through the frame meter (`crate::host`'s
/// `meter_tests`, under their lock: the mode and the counts are
/// process-wide).
#[cfg(test)]
pub(crate) mod testing {
    use super::{ACTIVE, LONGEST_US, Relaxed, SLEEPS, SLEPT_US};

    /// The mode on, as if the driver had taken it, until dropped; then off
    /// with no sleeps counted.
    pub(crate) struct On;

    impl On {
        pub(crate) fn new() -> Self {
            ACTIVE.store(true, Relaxed);
            On
        }
    }

    impl Drop for On {
        fn drop(&mut self) {
            ACTIVE.store(false, Relaxed);
            for count in [&SLEEPS, &SLEPT_US, &LONGEST_US] {
                count.store(0, Relaxed);
            }
        }
    }

    /// A sleep before a game tick of `us` microseconds, counted as
    /// `tick_begin` counts the driver's.
    pub(crate) fn slept(us: u64) {
        super::slept(us);
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, PhaseState, Relaxed, parse_sleep_enabled};

    #[test]
    fn reflex_sleep_defaults_on_and_honors_disable_values() {
        assert!(parse_sleep_enabled(None));
        assert!(parse_sleep_enabled(Some("")));
        assert!(parse_sleep_enabled(Some("1")));
        assert!(parse_sleep_enabled(Some("true")));
        assert!(!parse_sleep_enabled(Some("0")));
        assert!(!parse_sleep_enabled(Some("off")));
        assert!(!parse_sleep_enabled(Some("FALSE")));
        assert!(!parse_sleep_enabled(Some(" no ")));
    }

    #[test]
    fn simulation_end_closes_at_frameheap_flip_and_is_idempotent_at_tick_end() {
        let phases = PhaseState::new();
        let mut events = Vec::new();

        let f1 = phases.next_number();
        phases.begin_tick(f1, |f, k| events.push((f, k)));
        // `frameheap_flip` entry triggers `frame_built`, emitting SimulationEnd immediately.
        phases.note_frame_built(|f, k| events.push((f, k)));
        // Duplicate flip, explicit simulation_end(), and tick_end() must NOT emit another SimulationEnd.
        phases.note_frame_built(|f, k| events.push((f, k)));
        phases.end_simulation(|f, k| events.push((f, k)));
        phases.end_tick(|f, k| events.push((f, k)));

        assert_eq!(
            events,
            vec![(1, Kind::SimulationStart), (1, Kind::SimulationEnd)]
        );

        // Render thread posts origin token -> submit thread begins -> presents.
        phases.note_frame_posted(0, true);
        phases.begin_submit(|f, k| events.push((f, k)));
        let presenting = phases.begin_present(|f, k| events.push((f, k)));
        assert_eq!(presenting, 1);
        phases.end_present(presenting, |f, k| events.push((f, k)));

        assert_eq!(
            events,
            vec![
                (1, Kind::SimulationStart),
                (1, Kind::SimulationEnd),
                (1, Kind::SubmitStart),
                (1, Kind::SubmitEnd),
                (1, Kind::PresentStart),
                (1, Kind::PresentEnd),
            ]
        );
        assert_eq!(phases.of_a_tick.load(Relaxed), 1);
        assert_eq!(phases.of_their_own.load(Relaxed), 0);
    }

    #[test]
    fn tick_without_flip_still_closes_simulation_and_aborted_or_midframe_submits_balance() {
        let phases = PhaseState::new();
        let mut events = Vec::new();

        // Tick 1 builds no frame (no frameheap_flip): tick_end still emits SimulationEnd.
        let f1 = phases.next_number();
        phases.begin_tick(f1, |f, k| events.push((f, k)));
        phases.end_tick(|f, k| events.push((f, k)));
        assert_eq!(
            events,
            vec![(1, Kind::SimulationStart), (1, Kind::SimulationEnd)]
        );

        // Aborted submit followed by another submit closes the prior SubmitEnd first.
        events.clear();
        phases.begin_submit(|f, k| events.push((f, k)));
        phases.begin_submit(|f, k| events.push((f, k)));
        let p = phases.begin_present(|f, k| events.push((f, k)));
        phases.end_present(p, |f, k| events.push((f, k)));
        assert_eq!(
            events,
            vec![
                (2, Kind::SubmitStart),
                (2, Kind::SubmitEnd),
                (3, Kind::SubmitStart),
                (3, Kind::SubmitEnd),
                (3, Kind::PresentStart),
                (3, Kind::PresentEnd),
            ]
        );
        assert_eq!(phases.not_run.load(Relaxed), 1);

        // Present arriving without a prior begin_submit (e.g. mode turned on mid-frame) balances SubmitStart/SubmitEnd.
        events.clear();
        let p2 = phases.begin_present(|f, k| events.push((f, k)));
        phases.end_present(p2, |f, k| events.push((f, k)));
        assert_eq!(
            events,
            vec![
                (4, Kind::SubmitStart),
                (4, Kind::SubmitEnd),
                (4, Kind::PresentStart),
                (4, Kind::PresentEnd),
            ]
        );
    }
}
