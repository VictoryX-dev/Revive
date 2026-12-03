//! Host pipelines are made by workers, not by the title thread that first
//! records a draw with them. Translating a shader and the host driver's
//! compile take from milliseconds to seconds each (structurisation of the
//! biggest compute programs ~0.4 s, some driver compiles 3.4 s), and
//! the title's first world frame wants over 1,200 new pipelines: made
//! on its recording threads, that frame took more than 30 s and the
//! title's GPU watchdog ended the run (decision 0007, "Pipelines made off
//! the title's threads").
//!
//! A first use queues the pipeline and waits for it within a budget per
//! frame, so the cheap ones (menus, one-off passes such as a colour-grading
//! bake) are there at once as before; past the budget a draw or dispatch
//! whose pipeline is not ready is dropped, as an untranslated one is.
//!
//! The default budget is half a second per title frame. A pass the title
//! runs only once and whose pipeline takes longer is lost. Passes over the
//! screen (no vertex input, no depth) have workers and a longer budget of
//! their own ([`screen_budget`]): the title fills its lighting tables with
//! such draws once, at the world's first frame, and behind a world's worth of
//! pipelines they were dropped; that run had no lamps and no diffuse light to
//! its end (run textures-d2, the first after a new translation; Belobug
//! 18e57db8 found the same).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    /// Taken by a worker from [`Queue::slow`].
    was_slow: AtomicBool,
    made: OnceLock<Option<HostPipeline>>,
    /// A first use waited a whole frame budget before this pipeline was ready.
    waited_out: AtomicBool,
    /// What identifies it across runs (shader containers and state), and
    /// whether a draw or dispatch has requested it yet.
    key: String,
    used: AtomicBool,
    /// A pass over the screen ([`GraphicsState::screen_pass`]).
    screen: bool,
    /// What kept it from being made, if anything did ([`LEFT_OUT_BAD`],
    /// [`LEFT_OUT_CRASHED`]): for the count of dropped draws.
    left_out: AtomicU8,
    /// The description it stands for, if it is a stub of a creation method
    /// that is not written (`super::unwritten`): never made, never queued.
    unwritten: Option<Arc<super::unwritten::Seen>>,
}

/// [`Pending::left_out`]: not made for being on the bad list; the driver's
/// compiler crashed making it; left out by a switch ([`water_light_left_out`]).
const LEFT_OUT_BAD: u8 = 1;
const LEFT_OUT_CRASHED: u8 = 2;
const LEFT_OUT_ASKED: u8 = 3;

/// The light in the water's volume, in tiles (the title's
/// `water_shading:CS_TransmissionVolumetrics_Tiled` and `_Tiled_LocalLights`,
/// by the hash of their console programs): programs of one 64-lane wave a
/// group, which a host of 32-lane waves (NVIDIA) gets in the wave-wide form
/// only. In that form they leave whole tiles of open water dark (around
/// boats, along shores, under bridges) and took about 15 ms of the card a
/// frame on an RTX 5070 (VIctory-NVIDIA's runs: 25 fps with them, 30
/// without). `VICTORY_WATER_LIGHT=0` leaves them out on such a host only: the
/// water has no light of its own depth (darker, bluer) and no dark blocks.
/// Unset, or on a host of 64-lane waves (AMD), they run as before. From
/// SeggsHaver/VictorEZ 3aa76c9 (VIctory-NVIDIA's `VICTORY_WATER_LIGHT`), here
/// opt-in.
const WATER_LIGHT: [&str; 2] = ["5dc3b25986622949", "6f225b641c5b0708"];

fn water_light_left_out(shaders: &[Arc<Shader>]) -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var_os("VICTORY_WATER_LIGHT").is_some_and(|v| v == "0"))
        && victory_shader::emit::host_settings()[0] == 32
        && shaders.iter().any(|s| WATER_LIGHT.contains(&s.hash.as_str()))
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let mut key = blake3::Hasher::new();
        for s in &shaders {
            key.update(s.stage.as_bytes());
            key.update(s.hash.as_bytes());
        }
        key.update(graphics.as_ref().map(|g| g.describe()).unwrap_or_default().as_bytes());
        Pending {
            screen: graphics.as_ref().is_some_and(|g| g.screen_pass()),
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            was_slow: AtomicBool::new(false),
            made: OnceLock::new(),
            waited_out: AtomicBool::new(false),
            key: key.finalize().to_hex()[..32].to_owned(),
            used: AtomicBool::new(false),
            left_out: AtomicU8::new(0),
            unwritten: None,
        }
    }

    /// The stub of a pipeline whose creation method is not written, for the
    /// description `seen`: answered "no host pipeline" from the start, so a
    /// draw with it queues nothing, waits for nothing and leaves no note
    /// for the next run (it counts as used already).
    pub(super) fn of_unwritten(seen: Arc<super::unwritten::Seen>) -> Pending {
        let made = OnceLock::new();
        let _ = made.set(None);
        Pending {
            screen: false,
            shaders: Vec::new(),
            graphics: None,
            queue_state: AtomicU8::new(MAKING),
            was_slow: AtomicBool::new(false),
            made,
            waited_out: AtomicBool::new(false),
            key: seen.key(),
            used: AtomicBool::new(true),
            left_out: AtomicU8::new(0),
            unwritten: Some(seen),
        }
    }

    /// The description a stub stands for ([`Pending::of_unwritten`]).
    pub(super) fn unwritten(&self) -> Option<&Arc<super::unwritten::Seen>> {
        self.unwritten.as_ref()
    }

    /// Tests: a `Pending` whose host pipeline is already built, so `ready()`
    /// returns it immediately without invoking shader translation workers.
    #[cfg(test)]
    pub(crate) fn from_ready(shaders: Vec<Arc<Shader>>, host: HostPipeline) -> Pending {
        let made = OnceLock::new();
        let _ = made.set(Some(host));
        Pending {
            screen: false,
            shaders,
            graphics: None,
            queue_state: AtomicU8::new(NOT_QUEUED),
            was_slow: AtomicBool::new(false),
            made,
            waited_out: AtomicBool::new(false),
            key: String::from("test-ready"),
            used: AtomicBool::new(true),
            left_out: AtomicU8::new(0),
            unwritten: None,
        }
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    fn make(&self) {
        self.make_with(|| self.build());
    }

    /// [`Pending::make`] by `build`. A build that panics (a shader the
    /// translator trips over) is a pipeline refused: the entry is complete,
    /// its waiters are woken and the worker goes on to the next one. Before,
    /// the panic ended the worker's thread with the entry never made: every
    /// draw with it waited out its budget, and with each such pipeline one
    /// worker fewer made the others. `VICTORY_PIPELINE_PANIC_CATCH=0`: the
    /// panic goes on, as before.
    ///
    /// Ported from ProjectLeonida/mandy 89a08ac2 (there from
    /// aki-gta6/aki-runtime d9d1341, their port of fxceless/victory-fork
    /// 46da5ee, pull request 1353), GPL-3.0.
    fn make_with(&self, build: impl FnOnce() -> Option<HostPipeline>) {
        // Not through `OnceLock::get_or_init`: a worker the driver's compiler
        // crashed under stays inside the call for good (see [`guard_start`]),
        // and anyone else asking would wait for it forever.
        if self.made.get().is_none() {
            let made = if panic_caught() {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(build)) {
                    Ok(made) => made,
                    Err(_) => {
                        PANICKED.fetch_add(1, Ordering::Relaxed);
                        // (What the build would have set back.)
                        super::library::title_key("");
                        tracing::warn!(key = self.key, shaders = ?self.shaders, "a host pipeline's build panicked: it counts as refused");
                        None
                    }
                }
            } else {
                build()
            };
            let _ = self.made.set(made);
        }
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }

    /// The host pipeline, or none ([`Pending::make`]).
    fn build(&self) -> Option<HostPipeline> {
        {
            // A pipeline the driver's compiler crashes on that `warm` found a
            // translation of its shaders for: made from that one, bad list
            // or not (`crate::fallback`).
            let fallback = crate::fallback::for_pipeline(&self.key);
            let bad = fallback.is_none() && is_bad_key(&self.key);
            let retry = bad && retry_bad(&self.key, &self.shaders);
            if water_light_left_out(&self.shaders) {
                self.left_out.store(LEFT_OUT_ASKED, Ordering::Relaxed);
                tracing::info!(key = self.key, shaders = ?self.shaders, "not made: the water's tiled light on a host of 32-lane waves (VICTORY_WATER_LIGHT=0)");
                None
            } else if bad && !retry {
                SKIPPED_BAD.fetch_add(1, Ordering::Relaxed);
                self.left_out.store(LEFT_OUT_BAD, Ordering::Relaxed);
                tracing::warn!(key = self.key, shaders = ?self.shaders, "not made: the driver's compiler crashed on it before");
                None
            } else {
                let _building = crate::timeline::span("pipeline: build a host pipeline");
                super::library::title_key(&self.key);
                let began = Instant::now();
                let made = match fallback {
                    Some(variant) => {
                        let shaders = super::variants(&self.shaders, variant);
                        match variant {
                            crate::fallback::Variant::Rest(_) => tracing::warn!(
                                key = self.key,
                                ?shaders,
                                variant = variant.tag(),
                                "made from a fallback translation that skips a loop (fallbacks.txt): it writes what it writes for an item the loop has nothing to do for, as the driver's compiler crashes on the whole program (VICTORY_FALLBACKS=0: dropped instead)"
                            ),
                            _ => tracing::info!(key = self.key, ?shaders, variant = variant.tag(), "made from a fallback translation (fallbacks.txt): the driver's compiler crashes on the ordinary one"),
                        }
                        HostPipeline::new(&shaders, self.graphics.as_deref())
                    }
                    None => HostPipeline::new(&self.shaders, self.graphics.as_deref()),
                };
                super::library::note_time(&self.key, began.elapsed().as_millis() as u64);
                crate::spikes::add_with(crate::spikes::k::PIPE_BUILD, began.elapsed().as_micros() as u64, || {
                    (crate::spikes::key_number(&self.key), 0)
                });
                super::library::title_key("");
                if retry {
                    retried(&self.key, &self.shaders, made.is_some());
                }
                made
            }
        }
    }
}

/// Whether a host pipeline's build that panics is caught
/// ([`Pending::make_with`]; `VICTORY_PIPELINE_PANIC_CATCH=0`: not).
fn panic_caught() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_PANIC_CATCH").is_none_or(|v| v != "0"))
}

/// Host pipeline builds that panicked and were counted as refused.
static PANICKED: AtomicU64 = AtomicU64::new(0);

/// Pipelines not made for being on the list of those the driver's compiler
/// crashes on.
static SKIPPED_BAD: AtomicU64 = AtomicU64::new(0);

/// The keys of the pipelines the driver's compiler crashed or hung on
/// (`warm-bad.txt` beside the pipeline library). Recorded entries use
/// `<key> fp=<fingerprint> ...` so older binaries still see the key in
/// column one while driver or translator changes retry them automatically;
/// bare `<key> ...` lines remain compatible and `#` begins a comment.
/// Loaded on first use; `VICTORY_WARM_BAD=0` leaves the file unread.
static BAD_KEYS: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);

fn bad_keys<R>(f: impl FnOnce(&mut std::collections::HashSet<String>) -> R) -> R {
    let mut keys = BAD_KEYS.lock().unwrap_or_else(|e| e.into_inner());
    let keys = keys.get_or_insert_with(|| {
        if super::known::bad_list_disabled() {
            return Default::default();
        }
        let listed = super::library::folder()
            .and_then(|d| std::fs::read_to_string(d.join(super::known::WARM_BAD_FILE)).ok())
            .unwrap_or_default();
        if listed.is_empty() {
            return Default::default();
        }
        super::known::parse_bad_keys(&listed, &super::known::fingerprint())
    });
    f(keys)
}

fn is_bad_key(key: &str) -> bool {
    bad_keys(|keys| keys.contains(key))
}

/// The keys of the bad list this run has made an attempt at ([`retry_bad`]).
static TRIED: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);

/// The fingerprint attempts are noted under (read once).
fn attempts_fingerprint() -> &'static str {
    static FP: OnceLock<String> = OnceLock::new();
    FP.get_or_init(super::known::fingerprint)
}

/// Whether `key`, on the bad list, is made anyway now: once in a run with
/// `VICTORY_PREBUILT_ONLY=1` (`crate::prebuilt::retry_bad`), on a worker the
/// compiler guard watches (a crash there costs the worker, not the run).
/// Noted as begun beside the library first: a run that ends inside the
/// attempt leaves it unfinished, and the runs after it do not try again.
fn retry_bad(key: &str, shaders: &[Arc<Shader>]) -> bool {
    use crate::prebuilt::{self, ATTEMPTS_FILE, Attempt};
    static BLOCKED: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    let mode = prebuilt::mode();
    if mode != prebuilt::Mode::Background || !COMPILING.with(std::cell::Cell::get) {
        return false;
    }
    let fingerprint = attempts_fingerprint();
    let blocked = BLOCKED
        .get_or_init(|| {
            let mut blocked = prebuilt::parse_blocked_attempts(&prebuilt::read(ATTEMPTS_FILE), fingerprint);
            blocked.extend(super::known::calm_confirmed(&prebuilt::read(super::known::WARM_BAD_FILE), fingerprint));
            blocked
        })
        .contains(key);
    {
        let mut tried = TRIED.lock().unwrap_or_else(|e| e.into_inner());
        let tried = tried.get_or_insert_with(Default::default);
        if !prebuilt::retry_bad(mode, blocked, tried.contains(key)) {
            if blocked && tried.insert(key.to_owned()) {
                tracing::warn!(key, ?shaders, "a pipeline on the bad list is not tried in this run: it ended the driver's compiler in a process with nothing else compiling (`victory warm`'s calm pass), or an earlier run's attempt ended in it; its draws are dropped");
            }
            return false;
        }
        tried.insert(key.to_owned());
    }
    prebuilt::append(ATTEMPTS_FILE, &prebuilt::format_attempt(fingerprint, key, Attempt::Begun));
    tracing::info!(key, ?shaders, "a pipeline on the bad list is made once in this run (VICTORY_PREBUILT_ONLY=1; a crash of the driver's compiler is caught)");
    true
}

/// The attempt at `key` of the bad list ended, with a host pipeline or not.
/// One made comes off the list (`warm-bad.txt`, a `cleared` line) and is
/// noted as made for `victory warm`; it went into the host pipeline library
/// as any other made in a run (and from there into `prebuilt-pipelines.txt`
/// at the library's save).
fn retried(key: &str, shaders: &[Arc<Shader>], made: bool) {
    use crate::prebuilt::{self, ATTEMPTS_FILE, Attempt};
    let fingerprint = attempts_fingerprint();
    let how = if made { Attempt::Made } else { Attempt::None };
    prebuilt::append(ATTEMPTS_FILE, &prebuilt::format_attempt(fingerprint, key, how));
    if !made {
        tracing::warn!(key, ?shaders, "a pipeline on the bad list was tried in this run: still no host pipeline");
        return;
    }
    bad_keys(|keys| keys.remove(key));
    prebuilt::append(
        super::known::WARM_BAD_FILE,
        &super::known::format_cleared_entry(key, fingerprint, "made in a run (VICTORY_PREBUILT_ONLY=1)"),
    );
    prebuilt::append("warm-done.txt", &format!("{fingerprint} {key}"));
    tracing::info!(key, ?shaders, "a pipeline on the bad list was made in this run: taken off the list");
}

/// Why `p` has no host pipeline, counted for each draw or dispatch that
/// asks for it ([`crate::prebuilt::dropped`]); nothing if it has one.
fn note_missing(p: &Pending) {
    use crate::prebuilt::Missing;
    // A stub of a creation method that is not written is no miss of the
    // store: its draws are counted where they are dropped
    // (`super::unwritten_drew`).
    if p.unwritten.is_some() {
        return;
    }
    let made = p.made.get().map(Option::is_some);
    let left_out = match p.left_out.load(Ordering::Relaxed) {
        LEFT_OUT_BAD => Some(Missing::BadList),
        LEFT_OUT_CRASHED => Some(Missing::Crashed),
        LEFT_OUT_ASKED => Some(Missing::Asked),
        _ => None,
    };
    let shader_failed =
        made == Some(false) && p.shaders.iter().any(|s| matches!(s.translated.get(), Some(None)));
    if let Some(why) = crate::prebuilt::classify(made, left_out, shader_failed) {
        crate::prebuilt::dropped(&p.key, why, || format!("{:?}", p.shaders));
    }
}

/// Whether the driver's compiler crashes are caught
/// (`VICTORY_COMPILER_GUARD=0`: not).
fn guard_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COMPILER_GUARD").is_none_or(|v| v != "0"))
}

/// Worker threads that can be told apart by the guard, over the run.
const MAX_SLOTS: usize = 128;
/// Per worker slot: its compile crashed (set in the handler), where.
static CRASHED: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];
static FAULT_ADDR: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static FAULT_RIP: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
/// The event the handler signals (a Win32 handle).
static CRASH_EVENT: AtomicUsize = AtomicUsize::new(0);
/// What each slot's worker is making, and whether it takes passes over the
/// screen alone. Never locked by the handler.
static ACTIVE_JOBS: Mutex<Vec<Option<(Arc<Pending>, bool)>>> = Mutex::new(Vec::new());

thread_local! {
    /// This worker's slot (`usize::MAX`: none).
    static WORKER_SLOT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    /// Whether this thread is inside the compile of a pipeline.
    static COMPILING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A worker's compile of `p`: noted for the guard while it lasts.
struct Compile {
    slot: usize,
}

impl Compile {
    fn begin(slot: usize, p: &Arc<Pending>, screens_only: bool) -> Compile {
        if slot < MAX_SLOTS && guard_on() {
            let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
            if jobs.len() < MAX_SLOTS {
                jobs.resize(MAX_SLOTS, None);
            }
            jobs[slot] = Some((p.clone(), screens_only));
            COMPILING.set(true);
        }
        Compile { slot }
    }
}

impl Drop for Compile {
    fn drop(&mut self) {
        if COMPILING.replace(false) && self.slot < MAX_SLOTS {
            let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(job) = jobs.get_mut(self.slot) {
                *job = None;
            }
        }
    }
}

/// Installs the handler for the driver's compiler crashing (AMD's does on an
/// RX 9070 XT, and not on the same pipelines in every run: an access of the
/// first pages in `amdxc64.dll`) and the thread that deals with what it
/// left. The handler does the least there is: it notes where, signals, and
/// leaves the worker asleep for good. No allocation, no lock, no file: the
/// crash may have been under any of them. The watcher puts the pipeline on
/// the list of those left out (`warm-bad.txt`), says it is not made, gives
/// the worker's place in the counts back and starts another worker.
fn guard_start() {
    use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
    use windows_sys::Win32::System::Threading::CreateEventW;
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !guard_on() {
        return;
    }
    ONCE.call_once(|| {
        // SAFETY: an unnamed auto-reset event, no security attributes.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            tracing::warn!("no event for the driver's compiler crashes: they are not caught");
            return;
        }
        CRASH_EVENT.store(event as usize, Ordering::Release);
        let spawned = std::thread::Builder::new().name("victory-pipeline-watch".into()).spawn(watch);
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "no thread for the driver's compiler crashes: they are not caught");
            return;
        }
        // SAFETY: a handler that lives as long as the process.
        unsafe {
            AddVectoredExceptionHandler(1, Some(compiler_crashed));
        }
        tracing::info!("the driver's compiler crashing on a worker is caught (VICTORY_COMPILER_GUARD=0: not)");
    });
}

/// The handler: a worker inside a compile read or wrote one of the first
/// pages. See [`guard_start`].
unsafe extern "system" fn compiler_crashed(
    info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32 {
    use windows_sys::Win32::System::Threading::{SetEvent, Sleep};
    const ACCESS_VIOLATION: i32 = 0xc000_0005_u32 as i32;
    const CONTINUE_SEARCH: i32 = 0;
    // SAFETY: the system passes a live record.
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != ACCESS_VIOLATION || record.NumberParameters < 2 || record.ExceptionInformation[1] >= 0x10000 {
        return CONTINUE_SEARCH;
    }
    if !COMPILING.try_with(|c| c.get()).unwrap_or(false) {
        return CONTINUE_SEARCH;
    }
    let slot = WORKER_SLOT.try_with(|s| s.get()).unwrap_or(usize::MAX);
    if slot >= MAX_SLOTS {
        return CONTINUE_SEARCH;
    }
    let _ = COMPILING.try_with(|c| c.set(false));
    FAULT_ADDR[slot].store(record.ExceptionInformation[1] as u64, Ordering::Relaxed);
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the system passes a live context.
    FAULT_RIP[slot].store(unsafe { (*(*info).ContextRecord).Rip }, Ordering::Relaxed);
    CRASHED[slot].store(true, Ordering::Release);
    let event = CRASH_EVENT.load(Ordering::Acquire);
    if event != 0 {
        // SAFETY: the event lives as long as the process.
        unsafe { SetEvent(event as windows_sys::Win32::Foundation::HANDLE) };
    }
    loop {
        // SAFETY: a plain sleep.
        unsafe { Sleep(u32::MAX - 1) };
    }
}

/// The thread that deals with the workers the compiler crashed under.
fn watch() {
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    loop {
        let event = CRASH_EVENT.load(Ordering::Acquire);
        // SAFETY: the event lives as long as the process.
        unsafe { WaitForSingleObject(event as windows_sys::Win32::Foundation::HANDLE, INFINITE) };
        for slot in 0..MAX_SLOTS {
            if CRASHED[slot].swap(false, Ordering::AcqRel) {
                lost(slot);
            }
        }
    }
}

/// The worker at `slot` is gone with the pipeline it was making.
fn lost(slot: usize) {
    let job = {
        let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
        jobs.get_mut(slot).and_then(Option::take)
    };
    let Some((p, screens_only)) = job else {
        return;
    };
    tracing::error!(
        key = p.key,
        shaders = ?p.shaders,
        rip = format_args!("{:#x}", FAULT_RIP[slot].load(Ordering::Relaxed)),
        address = format_args!("{:#x}", FAULT_ADDR[slot].load(Ordering::Relaxed)),
        "the driver's compiler crashed making a pipeline: it is left out, the worker is replaced"
    );
    p.left_out.store(LEFT_OUT_CRASHED, Ordering::Relaxed);
    let tried = TRIED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|t| t.contains(&p.key));
    if tried {
        // An attempt at a pipeline of the bad list: the runs after this one
        // leave it to `victory warm`'s calm pass.
        let fingerprint = attempts_fingerprint();
        crate::prebuilt::append(
            crate::prebuilt::ATTEMPTS_FILE,
            &crate::prebuilt::format_attempt(fingerprint, &p.key, crate::prebuilt::Attempt::Crashed),
        );
    }
    let known = bad_keys(|keys| !keys.insert(p.key.clone()));
    if !known && let Some(dir) = super::library::folder() {
        use std::io::Write;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(super::known::WARM_BAD_FILE));
        if let Ok(mut f) = file {
            let fingerprint = super::known::fingerprint();
            let reason = format!("ended the compiler in a run: {:?}", p.shaders);
            let _ = writeln!(f, "{}", super::known::format_bad_entry(&p.key, &fingerprint, &reason));
        }
    }
    let _ = p.made.set(None);
    if p.was_slow.swap(false, Ordering::Relaxed) {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        queue.slow_now = queue.slow_now.saturating_sub(1);
        AVAILABLE.notify_all();
    }
    {
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        drained();
    }
    if !spawn_worker(screens_only) {
        tracing::warn!("no worker to take the place of the one the compiler crashed under");
    }
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) if p.unwritten.is_some() => p
            .unwritten
            .as_ref()
            .map(|seen| format!("of a creation method that is not written, description {}", seen.label())),
        Some(None) if p.left_out.load(Ordering::Relaxed) == LEFT_OUT_BAD => Some(format!("on the bad list {:?}", p.shaders)),
        Some(None) if p.left_out.load(Ordering::Relaxed) == LEFT_OUT_CRASHED => {
            Some(format!("the compiler crashed on it {:?}", p.shaders))
        }
        Some(None) if p.left_out.load(Ordering::Relaxed) == LEFT_OUT_ASKED => Some(format!("left out by a switch {:?}", p.shaders)),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// The hashes of the shaders `p` is made of.
pub(crate) fn hashes(p: &Pending) -> String {
    let hashes: Vec<&str> = p.shaders.iter().map(|s| s.hash.as_str()).collect();
    hashes.join("+")
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
fn wait_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_PIPELINE_WAIT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(500);
        tracing::info!(millis, "host pipeline wait budget per frame");
        Duration::from_millis(millis)
    })
}

/// As [`wait_budget`], for passes over the screen (`VICTORY_SCREEN_WAIT_MS`,
/// 10 s; 0: like the others). Below the title's 30 s watchdog.
fn screen_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_SCREEN_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000);
        Duration::from_millis(millis)
    })
}

/// Whether passes over the screen go before the others.
fn screens_first() -> bool {
    !screen_budget().is_zero()
}

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    // A still-pending pipeline was requested by the title too. Prewarm it
    // on the next launch, even if this run never got to use it.
    if !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed) {
        super::library::note_used(&p.key);
    }
    if p.made.get().is_none() {
        crate::spikes::count(crate::spikes::k::PIPE_ASKED, 1);
        start(p, REQUESTED);
        // Within the frame's budget, as without `VICTORY_PREBUILT_ONLY`:
        // whatever the store did not have is made on the workers once, and
        // a pass the title draws once (its lighting tables, a bake) is lost
        // for the run if its first draw does not wait for it. With
        // `=strict` only a pipeline `warm` put into the library is waited
        // for (a load): no other is made.
        if !crate::prebuilt::strict() || super::library::prebuilt(&p.key) {
            wait(p, crate::frame::current());
        }
    }
    match p.made.get() {
        Some(Some(made)) => Some(made),
        _ => {
            note_missing(p);
            None
        }
    }
}

/// Every one of `ps` made: on this thread if it is not made yet, or with
/// `VICTORY_PREBUILT_ONLY` handed to the workers, waited for up to `limit`;
/// whether all of them have a host pipeline. For the structure builder,
/// whose stages run all or none (`super::Builder`): with
/// `VICTORY_PREBUILT_ONLY` its programs were handed to the workers and not
/// waited for, the first look found them "being made", and that turned the
/// builder off for the run although they were loaded from the library a
/// millisecond later.
pub(crate) fn all_within(ps: &[Arc<Pending>], limit: Duration) -> bool {
    for p in ps {
        if crate::prebuilt::on() {
            start(p, REQUESTED);
        } else {
            p.make();
        }
    }
    let deadline = Instant::now() + limit;
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while ps.iter().any(|p| p.made.get().is_none()) {
        let rest = deadline.saturating_duration_since(Instant::now());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(held);
    ps.iter().all(|p| p.made.get().is_some_and(|made| made.is_some()))
}

/// Where `p` stands, in a word (for the structure builder's log line).
pub(crate) fn state(p: &Pending) -> &'static str {
    match p.made.get() {
        Some(Some(_)) => "made",
        None => "being made",
        Some(None) if p.left_out.load(Ordering::Relaxed) == LEFT_OUT_ASKED => "left out by a switch",
        Some(None) if p.left_out.load(Ordering::Relaxed) != 0 => "left out (the driver's compiler crashed on it)",
        Some(None) => "no host pipeline",
    }
}

/// At the title's creation of a pipeline: starts it at once if an earlier
/// run drew with it (during loading, so the world's first frames find it).
pub(crate) fn early(p: &Arc<Pending>) {
    if !p.shaders.is_empty() && super::library::wanted_early(&p.key) {
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        start(p, EARLY);
    }
}

/// Whether the frame's budget is one for all threads together: a thread
/// that waits takes what is left of it and gives back what it did not
/// use. Counted only when a wait had ended, the budget was one per thread:
/// each of the title's five recording threads began its first wait of a
/// frame with nothing counted yet and waited the whole half second, 2.5 s
/// of waiting in every frame in which pipelines were being made (runs
/// 34-49: "2504 ms waiting for pipelines" in each such frame).
/// On by default; `VICTORY_PIPELINE_WAIT_SHARED=0` counts as before.
fn shared_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_SHARED").is_none_or(|v| v != "0"))
}

/// Pipelines a first use has waited a frame's whole budget for without
/// their being made: later uses do not wait for them again
/// (their draws are left out until they are made). A program the driver
/// takes seconds to compile held every frame half a second, frame after
/// frame: a friend's run of 2026-11-28 22:50 (a pipeline library without 25
/// of the title's pipelines) waited 8 s in 23 frames for one compute
/// pipeline and ran at 3-4 frames a second while the world loaded.
/// `VICTORY_PIPELINE_WAIT_ONCE=0`: every frame waits, as before. Not passes
/// over the screen, which have a budget of their own.
fn wait_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_ONCE").is_none_or(|v| v != "0"))
}

#[derive(Default)]
struct FrameWaitBudget {
    frame: u64,
    spent: Duration,
}

impl FrameWaitBudget {
    fn reserve(&mut self, frame: u64, budget: Duration, shared: bool) -> Duration {
        // Another recording thread may have reached the next frame since this
        // caller read the title's frame counter. Keep that frame's reservation.
        if frame < self.frame {
            return Duration::ZERO;
        }
        if frame > self.frame {
            *self = Self { frame, spent: Duration::ZERO };
        }
        let left = budget.saturating_sub(self.spent);
        if shared {
            self.spent += left;
        }
        left
    }

    fn finish(&mut self, frame: u64, reserved: Duration, waited: Duration, shared: bool) {
        if self.frame == frame {
            if shared {
                self.spent = self.spent.saturating_sub(reserved - waited);
            } else {
                self.spent += waited;
            }
        }
    }
}

/// Waits for `p` while frame `frame` has budget left.
fn wait(p: &Pending, frame: u64) {
    let screen = p.screen && screens_first();
    let budget = if screen { screen_budget() } else { wait_budget() };
    if budget.is_zero() {
        return;
    }
    if !screen && wait_once() && p.waited_out.load(Ordering::Relaxed) {
        return;
    }
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now); of the passes over the screen too.
    static SPENT: [Mutex<FrameWaitBudget>; 2] =
        [const { Mutex::new(FrameWaitBudget { frame: 0, spent: Duration::ZERO }) }; 2];
    let spent_of = &SPENT[usize::from(screen)];
    let shared = shared_budget();
    let left = spent_of.lock().unwrap_or_else(|e| e.into_inner()).reserve(frame, budget, shared);
    if left.is_zero() {
        return;
    }
    let waiting = crate::timeline::span("pipeline: first use waits for a host pipeline");
    let started = Instant::now();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(held);
    let waited = started.elapsed().min(left);
    waiting.end();
    // Waited the frame's whole budget and not made: not waited for again.
    if !screen
        && wait_once()
        && p.made.get().is_none()
        && waited >= budget
        && !p.waited_out.swap(true, Ordering::Relaxed)
    {
        tracing::info!(
            ms = waited.as_millis() as u64,
            shaders = ?p.shaders,
            "a host pipeline still being made after a frame's whole wait: later frames do not wait for it (VICTORY_PIPELINE_WAIT_ONCE=0: they do)"
        );
    }
    crate::spikes::add_with(crate::spikes::k::PIPE_WAIT, started.elapsed().as_micros() as u64, || {
        (crate::spikes::key_number(&p.key), 0)
    });
    if screen && waited > Duration::from_millis(500) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made = p.made.get().is_some(),
            shaders = ?p.shaders,
            "a pass over the screen was waited for (VICTORY_SCREEN_WAIT_MS=0: dropped past half a second a frame)"
        );
    }
    spent_of.lock().unwrap_or_else(|e| e.into_inner()).finish(frame, left, waited, shared);
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

const NOT_QUEUED: u8 = 0;
const EARLY: u8 = 1;
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// How many workers may make pipelines at once that are known to take long
/// and that no draw has asked for: a quarter of them. On a fresh cache (a
/// change of the translator or the driver) the early list begins with
/// programs that take tens of seconds each: all 16 workers were in them
/// through the whole of the title's loading, 97 pipelines made in 20 s, and
/// the first minute and a half of the world ran at 0.5 to 1.6 s a frame,
/// dropping up to 2,900 draws a frame (run shaders-1).
/// `VICTORY_PIPELINE_SLOW=0`: in the order the title creates them, as before.
fn slow_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        if std::env::var_os("VICTORY_PIPELINE_SLOW").is_some_and(|v| v == "0") {
            usize::MAX
        } else {
            (worker_count(None, std::thread::available_parallelism().map_or(2, |n| n.get())) / 4).max(1)
        }
    })
}

struct Queue {
    /// Requested passes over the screen: before all others, and the only ones
    /// [`SCREEN_WORKERS`] take.
    screen: VecDeque<Arc<Pending>>,
    early: VecDeque<Arc<Pending>>,
    /// Those of the early ones known to take long, and how many of them are
    /// being made ([`slow_limit`]).
    slow: VecDeque<Arc<Pending>>,
    slow_now: usize,
    requested: VecDeque<Arc<Pending>>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            screen: VecDeque::new(),
            early: VecDeque::new(),
            slow: VecDeque::new(),
            slow_now: 0,
            requested: VecDeque::new(),
        }
    }

    /// Queues an unrequested pipeline or promotes one queued at creation.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        self.push_as(p, priority, slow_limit() != usize::MAX && super::library::slow(&p.key))
    }

    fn push_as(&mut self, p: &Arc<Pending>, priority: u8, slow: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED && p.screen && screens_first() {
            self.screen.push_back(p.clone());
        } else if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if slow {
            self.slow.push_back(p.clone());
        } else {
            self.early.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    fn pop(&mut self, screens_only: bool, slow_limit: usize) -> Option<Arc<Pending>> {
        // An early entry can have been promoted and claimed already.
        let unclaimed = |list: &mut VecDeque<Arc<Pending>>| {
            std::iter::from_fn(|| list.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == EARLY)
        };
        let mut p = self.screen.pop_front();
        if p.is_none() && !screens_only {
            p = self.requested.pop_front().or_else(|| unclaimed(&mut self.early));
            if p.is_none() && self.slow_now < slow_limit {
                p = unclaimed(&mut self.slow);
                if let Some(p) = &p {
                    p.was_slow.store(true, Ordering::Relaxed);
                    self.slow_now += 1;
                }
            }
        }
        let p = p?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Start or promote work for a draw without waiting behind the entire early
/// list. Queue changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    if p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        // (One woken could be a worker that takes passes over the screen
        // alone: it would leave the pipeline to nobody.)
        AVAILABLE.notify_all();
    }
}

/// Workers that make passes over the screen alone, besides the others.
const SCREEN_WORKERS: usize = 2;

fn next(screens_only: bool) -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(p) = queue.pop(screens_only, slow_limit()) {
            return p;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: `asked` (`VICTORY_PIPELINE_WORKERS`, 1 to
/// 64), else two thirds of the logical processors, 2 to 16. They run below the
/// title's own threads, and a cold cache queues hundreds at once.
fn worker_count(asked: Option<usize>, processors: usize) -> usize {
    match asked {
        Some(n) => n.clamp(1, 64),
        None => (processors * 2 / 3).clamp(2, 16),
    }
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count(
            std::env::var("VICTORY_PIPELINE_WORKERS")
                .ok()
                .and_then(|v| v.trim().parse().ok()),
            std::thread::available_parallelism().map_or(2, |n| n.get()),
        );
        tracing::info!(workers, "pipeline workers");
        let screens = if screens_first() { SCREEN_WORKERS } else { 0 };
        guard_start();
        for i in 0..workers + screens {
            if spawn_worker(i >= workers) {
                running = true;
            }
        }
        running
    })
}

/// Starts one worker: one for passes over the screen alone, or one of the
/// others.
fn spawn_worker(screens_only: bool) -> bool {
    let slot = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
    let spawned = std::thread::Builder::new()
        .name(format!("victory-pipelines-{slot}"))
        .spawn(move || {
            WORKER_SLOT.set(slot);
            // Background work: the complex without the V-Cache where
            // `VICTORY_CPU_PLACEMENT` places threads (`crate::placement`).
            crate::placement::place_current(crate::placement::Role::Background, "victory-pipelines");
            // Below the title's own threads (loading, recording),
            // and the streaming one, which is below normal itself
            // (`VICTORY_PIPELINE_LOWEST=0`: level with it, as before).
            let lowest = !screens_only && std::env::var_os("VICTORY_PIPELINE_LOWEST").is_none_or(|v| v != "0");
            // SAFETY: a plain call on our own thread.
            unsafe {
                use windows::Win32::System::Threading::*;
                let priority = if lowest { THREAD_PRIORITY_LOWEST } else { THREAD_PRIORITY_BELOW_NORMAL };
                let _ = SetThreadPriority(GetCurrentThread(), priority);
            }
            loop {
                let p = next(screens_only);
                {
                    // (If the compiler crashes in here this thread never
                    // returns: `lost` does what follows for it.)
                    let _compile = Compile::begin(slot, &p, screens_only);
                    p.make();
                }
                if p.was_slow.load(Ordering::Relaxed) {
                    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                    queue.slow_now -= 1;
                    AVAILABLE.notify_all();
                }
                if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
                    drained();
                } else {
                    super::library::save_while_busy();
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "no pipeline worker");
        false
    } else {
        true
    }
}

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: logged after a batch of 10 or more, and
/// the cache saved (at most every 20 s).
fn drained() {
    use super::library::{EARLY, LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            "host pipelines all made"
        );
    }
    super::library::save(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_recording_thread_cannot_reset_a_new_frame_wait_budget() {
        let budget = Duration::from_millis(500);
        let mut spent = FrameWaitBudget::default();
        assert_eq!(spent.reserve(10, budget, true), budget);
        assert_eq!(spent.reserve(11, budget, true), budget);
        assert_eq!(spent.reserve(10, budget, true), Duration::ZERO);
        spent.finish(10, budget, Duration::from_millis(20), true);
        assert_eq!(spent.reserve(11, budget, true), Duration::ZERO);
        spent.finish(11, budget, Duration::from_millis(100), true);
        assert_eq!(spent.reserve(11, budget, true), Duration::from_millis(400));
    }

    #[test]
    fn a_new_pending_pipeline_gets_its_own_first_use_wait() {
        let mut pipeline = Pending::new(Vec::new(), None);
        assert!(!pipeline.waited_out.swap(true, Ordering::Relaxed));
        assert!(pipeline.waited_out.load(Ordering::Relaxed));
        pipeline = Pending::new(Vec::new(), None);
        assert!(!pipeline.waited_out.load(Ordering::Relaxed));
    }

    /// The builder's look: every pipeline is answered within the wait, and
    /// one without a host pipeline makes the answer no.
    #[test]
    fn all_within_waits_for_every_pipeline() {
        let ps: Vec<Arc<Pending>> = (0..3).map(|_| Arc::new(Pending::new(Vec::new(), None))).collect();
        // (No shaders: answered "no host pipeline".)
        assert!(!all_within(&ps, Duration::from_secs(10)));
        assert!(ps.iter().all(|p| p.made.get().is_some()));
        assert!(ps.iter().all(|p| state(p) == "no host pipeline"));
        assert!(all_within(&[], Duration::ZERO));
    }

    #[test]
    fn worker_count_follows_the_processors_and_the_switch() {
        assert_eq!(worker_count(None, 1), 2);
        assert_eq!(worker_count(None, 24), 16);
        assert_eq!(worker_count(None, 64), 16);
        assert_eq!(worker_count(Some(0), 24), 1);
        assert_eq!(worker_count(Some(20), 24), 20);
    }

    /// A first use queues the pipeline and, within the budget, gets the
    /// worker's answer (here: no host pipeline for no shaders).
    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        assert!(ready(&p).is_none());
        assert_ne!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
    }

    /// A pipeline the compiler crashed on is not made again: no compile.
    #[test]
    fn a_pipeline_on_the_bad_list_is_not_compiled() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "bad-pipeline-test".to_owned();
        bad_keys(|keys| keys.insert(p.key.clone()));
        let before = SKIPPED_BAD.load(Ordering::Relaxed);
        p.make();
        assert!(matches!(p.made.get(), Some(None)));
        assert!(SKIPPED_BAD.load(Ordering::Relaxed) > before);
    }

    /// A build that panics leaves a refused pipeline, and the thread that
    /// made it goes on (mandy 89a08ac2, after fxceless 46da5ee).
    #[test]
    fn a_panicking_pipeline_is_refused_and_the_worker_continues() {
        let bad = Arc::new(Pending::new(Vec::new(), None));
        let good = Arc::new(Pending::new(Vec::new(), None));
        let (failed, next) = (bad.clone(), good.clone());
        let before = PANICKED.load(Ordering::Relaxed);
        let worker = std::thread::spawn(move || {
            failed.make_with(|| panic!("synthetic pipeline build panic"));
            next.make_with(|| None);
        });
        worker.join().expect("the pipeline worker should survive");
        assert!(matches!(bad.made.get(), Some(None)));
        assert!(matches!(good.made.get(), Some(None)));
        assert_eq!(state(&bad), "no host pipeline");
        assert!(PANICKED.load(Ordering::Relaxed) > before);
        // (Complete: it is not built a second time.)
        bad.make_with(|| panic!("the refused pipeline should stay complete"));
    }

    #[test]
    fn pending_pipeline_is_recorded_for_the_next_launch() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "pending-pipeline-test".to_owned();
        // Simulate a worker that has taken the job but cannot finish it yet.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);

        assert!(!super::super::library::wanted_early(&p.key));
        assert!(ready(&p).is_none());
        assert!(p.made.get().is_none());
        assert!(super::super::library::wanted_early(&p.key));
    }

    #[test]
    fn draws_promote_early_pipelines_without_claiming_them_twice() {
        let earlier = Arc::new(Pending::new(Vec::new(), None));
        let promoted = Arc::new(Pending::new(Vec::new(), None));
        let requested = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();

        assert_eq!(queue.push(&earlier, EARLY), Some(true));
        assert_eq!(queue.push(&promoted, EARLY), Some(true));
        assert_eq!(queue.push(&requested, REQUESTED), Some(true));
        assert_eq!(queue.push(&promoted, REQUESTED), Some(false));
        assert_eq!(queue.push(&promoted, REQUESTED), None);

        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &requested));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &promoted));
        assert_eq!(queue.push(&promoted, REQUESTED), None);
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &earlier));
        assert!(queue.pop(false, 1).is_none());
    }

    #[test]
    fn pipelines_known_to_take_long_leave_workers_for_the_others() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (long, longer, asked, quick) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        for p in [&long, &longer, &asked] {
            assert_eq!(queue.push_as(p, EARLY, true), Some(true));
        }
        assert_eq!(queue.push_as(&quick, EARLY, false), Some(true));
        // The quick one first, then one long one at a time; one a draw asks
        // for waits for nobody.
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &quick));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &long));
        assert!(queue.pop(false, 1).is_none());
        assert_eq!(queue.push_as(&asked, REQUESTED, true), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &asked));
        assert!(!asked.was_slow.load(Ordering::Relaxed));
        assert!(queue.pop(false, 1).is_none());
        queue.slow_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &longer));
        assert!(queue.pop(false, 1).is_none());
    }

    /// Passes over the screen go before all others, and workers of their own
    /// take nothing else.
    #[test]
    fn passes_over_the_screen_go_first() {
        let of = |screen| {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = screen;
            Arc::new(p)
        };
        let (world, screen) = (of(false), of(true));
        let mut queue = Queue::new();
        assert_eq!(queue.push(&world, REQUESTED), Some(true));
        assert_eq!(queue.push(&screen, REQUESTED), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(true, 1).unwrap(), &screen));
        assert!(queue.pop(true, 1).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &world));
    }
}
