//! Keeps D3D12's own `"D3D Background Thread N"` workers out of the title's
//! way while it plays (`REVIVE_D3D_BG_WATCH`, off by default).
//!
//! On them the D3D12 runtime has the driver compile shaders again for minutes
//! after pipelines were made. `host::disable_background_processing` ends that
//! work, but leaves it on for NVIDIA cards, and Windows may refuse. For those,
//! this watcher finds the workers and, while the title draws its world, has
//! Windows run them for efficiency (EcoQoS) and no higher than
//! `THREAD_PRIORITY_BELOW_NORMAL`. It never does so while pipelines are made
//! at the menu, in menus and loading screens, or while a title thread waits
//! for a pipeline ([`playing`]); as soon as one of these holds (looked at
//! every [`TICK`]) each worker is set back to what it was.
//!
//! - Only threads of this process are walked (`NtGetNextThread`), never the
//!   system's.
//! - No thread is ever set to `THREAD_PRIORITY_IDLE`, where one holding a
//!   lock of the driver might not run for as long as the title keeps every
//!   processor busy.
//! - None is raised either. D3D12 runtimes seen here start these workers at
//!   `THREAD_PRIORITY_IDLE` already (224 of 224 in the thread lists of this
//!   project's logs): below normal is *above* that, so there only EcoQoS is
//!   added. `REVIVE_D3D_BG_WATCH=below` sets below normal in any case, as
//!   Xiaohu does: more processor time for the workers, and less time for
//!   which a lock one holds can stay taken.
//!
//! Ported from Beer 0.15.5 (Beer-XOF/Beer) by way of Xiaohu 4.1.0's `d3dbg.rs`
//! (both GPL-3.0-or-later), without its placement on two processors.

use std::collections::HashMap;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeThread, GetThreadDescription, GetThreadId, GetThreadInformation, GetThreadPriority,
    SetThreadInformation, SetThreadPriority, THREAD_POWER_THROTTLING_CURRENT_VERSION,
    THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_BELOW_NORMAL,
    THREAD_QUERY_INFORMATION, THREAD_SET_INFORMATION, ThreadPowerThrottling,
};

/// What the D3D12 runtime names its workers, before their number.
const NAME: &str = "D3D Background Thread";
/// Presents after which the run is past its start.
const PLAY_AFTER_PRESENTS: u64 = 120;
/// Draws a frame from which the title draws its world: its menus and loading
/// screens draw 1 to 200, and 200 to 500 is rare (247 of the 27,767 frame
/// lines in this project's logs). `list::thin` takes the same figure.
const PLAY_DRAWS: u64 = 500;
/// How often it is looked whether the title plays.
const TICK: Duration = Duration::from_millis(250);
/// How many looks in a row must find it playing before the workers are held.
/// One that does not is enough to let them go.
const STEADY: u32 = 4;
/// How often new workers are looked for while they are held.
const SCAN: Duration = Duration::from_secs(5);
/// What `GetThreadPriority` gives when it fails.
const PRIORITY_UNKNOWN: i32 = i32::MAX;
/// What `GetExitCodeThread` gives for a thread that runs.
const STILL_ACTIVE: u32 = 259;

/// What the switch asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// EcoQoS, and below normal for a worker above it.
    Lower,
    /// EcoQoS, and below normal for every worker, also one below it.
    Below,
}

/// `REVIVE_D3D_BG_WATCH`: `None`, the default, is off.
fn parse(word: Option<&str>) -> Option<Mode> {
    match word? {
        "1" | "on" | "true" | "yes" => Some(Mode::Lower),
        "below" => Some(Mode::Below),
        _ => None,
    }
}

/// Starts the watcher, once and if asked for: called when the menu's hold is
/// over and D3D12's background work was not ended.
pub(crate) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        const WORDS: &[&str] = &["0", "off", "false", "no", "1", "on", "true", "yes", "below"];
        let Some(mode) = parse(vx_core::switch::word("REVIVE_D3D_BG_WATCH", WORDS)) else { return };
        let Some(next) = next_thread() else {
            tracing::warn!("D3D background threads: no NtGetNextThread, they are left as they are");
            return;
        };
        tracing::info!(?mode, "D3D background threads: held back while the title plays (REVIVE_D3D_BG_WATCH)");
        if let Err(e) = std::thread::Builder::new().name("vx-d3dbg".into()).spawn(move || watch(next, mode)) {
            tracing::warn!(error = %e, "D3D background threads: no thread to watch them, they are left as they are");
        }
    });
}

/// What is looked at to tell whether the title plays.
#[derive(Clone, Copy, Debug)]
struct Look {
    /// Frames presented and draws recorded since the start.
    presented: u64,
    drawn: u64,
    /// The title is held at its menu while pipelines are made.
    held_at_menu: bool,
    /// Its world is built (or that cannot be told).
    world: bool,
    /// A title thread waits for a pipeline, or makes one.
    waits_for_pipeline: bool,
}

fn look() -> Look {
    Look {
        presented: crate::queue::presented(),
        drawn: crate::draw::drawn(),
        held_at_menu: crate::pipeline::holding_input(),
        world: crate::pipeline::world_built(),
        waits_for_pipeline: crate::pipeline::asked_unmade(),
    }
}

/// Whether the title plays now, from this look and the one before. With no
/// frame presented between the two it does not: it loads, or stands.
fn playing(before: &Look, now: &Look) -> bool {
    let frames = now.presented.saturating_sub(before.presented);
    let draws = now.drawn.saturating_sub(before.drawn);
    now.presented >= PLAY_AFTER_PRESENTS
        && !now.held_at_menu
        && now.world
        && !now.waits_for_pipeline
        && frames > 0
        && draws / frames >= PLAY_DRAWS
}

/// Whether the workers are held: from the [`STEADY`]th look in a row that
/// finds the title playing, up to the first that does not.
#[derive(Default)]
struct Gate(u32);

impl Gate {
    fn holds(&mut self, playing: bool) -> bool {
        self.0 = if playing { (self.0 + 1).min(STEADY) } else { 0 };
        self.0 == STEADY
    }
}

fn watch(next: NextThread, mode: Mode) {
    let mut gate = Gate::default();
    let mut workers: HashMap<u32, Worker> = HashMap::new();
    let mut scanned: Option<Instant> = None;
    let mut before = look();
    let mut said = false;
    loop {
        std::thread::sleep(TICK);
        let now = look();
        let hold = gate.holds(playing(&before, &now));
        before = now;
        if !hold {
            if scanned.take().is_some() {
                workers.values_mut().for_each(Worker::let_go);
            }
            continue;
        }
        if scanned.is_some_and(|at| at.elapsed() < SCAN) {
            continue;
        }
        scanned = Some(Instant::now());
        workers.retain(|_, w| w.runs());
        find(next, &mut workers);
        for w in workers.values_mut() {
            w.hold(mode);
        }
        if !said && !workers.is_empty() {
            said = true;
            let mut were: Vec<i32> = workers.values().map(Worker::own_priority).collect();
            were.sort_unstable();
            tracing::info!(
                threads = workers.len(),
                priorities_before = ?were,
                ?mode,
                "D3D background threads: held back (EcoQoS) from now, set back outside play"
            );
        }
    }
}

/// `NtGetNextThread` (ntdll): the thread of a process after the given one,
/// as a new handle.
type NextThread = unsafe extern "system" fn(HANDLE, HANDLE, u32, u32, u32, *mut HANDLE) -> i32;

fn next_thread() -> Option<NextThread> {
    // SAFETY: a NUL-terminated name; ntdll is in every process for good.
    let ntdll = unsafe { GetModuleHandleW(windows_sys::w!("ntdll.dll")) };
    if ntdll.is_null() {
        return None;
    }
    // SAFETY: a live module and a NUL-terminated name.
    let found = unsafe { GetProcAddress(ntdll, c"NtGetNextThread".as_ptr().cast()) }?;
    // SAFETY: `NtGetNextThread` has this signature since Windows Vista.
    Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, NextThread>(found) })
}

/// Adds the workers of this process that `workers` lacks.
fn find(next: NextThread, workers: &mut HashMap<u32, Worker>) {
    let access = THREAD_QUERY_INFORMATION | THREAD_SET_INFORMATION;
    // The thread the walk stands at: the next one is found from it, so it is
    // let go only after that, and not at all if it is kept in `workers`.
    let mut at: HANDLE = std::ptr::null_mut();
    let mut kept = true;
    loop {
        let mut found: HANDLE = std::ptr::null_mut();
        // SAFETY: this process's pseudo handle, none or a live thread handle of it, a writable handle.
        let status = unsafe { next(GetCurrentProcess(), at, access, 0, 0, &mut found) };
        if !kept {
            // SAFETY: a handle of this walk that nothing else has.
            unsafe { CloseHandle(at) };
        }
        if status < 0 || found.is_null() {
            return;
        }
        at = found;
        // SAFETY: a live thread handle.
        let id = unsafe { GetThreadId(at) };
        kept = id != 0 && !workers.contains_key(&id) && named(at);
        if kept {
            workers.insert(id, Worker { thread: at, held: None });
        }
    }
}

/// Whether `thread` has the name of one of D3D12's workers.
fn named(thread: HANDLE) -> bool {
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: a live thread handle and a writable pointer.
    if unsafe { GetThreadDescription(thread, &mut text) } < 0 || text.is_null() {
        return false;
    }
    // SAFETY: Windows gave a NUL-terminated text; it is read up to its end.
    let is = is_worker((0..).map(|i| unsafe { *text.add(i) }).take_while(|&c| c != 0));
    // SAFETY: the text is this caller's to free, and read no more.
    unsafe { LocalFree(text.cast::<c_void>()) };
    is
}

/// [`NAME`] alone or followed by a space and a number.
fn is_worker(name: impl Iterator<Item = u16>) -> bool {
    let name: Vec<u16> = name.take(64).collect();
    let prefix: Vec<u16> = NAME.encode_utf16().collect();
    match name.strip_prefix(prefix.as_slice()) {
        Some([]) => true,
        Some([space, digits @ ..]) => {
            *space == u16::from(b' ')
                && !digits.is_empty()
                && digits.iter().all(|c| (u16::from(b'0')..=u16::from(b'9')).contains(c))
        }
        None => false,
    }
}

/// What a worker had before it was held.
#[derive(Clone, Copy, Debug)]
struct Before {
    /// Its priority, if it was given another.
    priority: Option<i32>,
    /// Its power throttling's control and state masks.
    power: (u32, u32),
}

/// One of D3D12's workers, by a handle of ours.
struct Worker {
    thread: HANDLE,
    /// `Some` while it is held.
    held: Option<Before>,
}

impl Worker {
    fn runs(&self) -> bool {
        let mut code = 0;
        // SAFETY: a live thread handle and a writable number.
        unsafe { GetExitCodeThread(self.thread, &mut code) != 0 && code == STILL_ACTIVE }
    }

    /// Holds it back; again for one held already, whose priority its owner
    /// may have changed since: that is then what it is set back to.
    fn hold(&mut self, mode: Mode) {
        // SAFETY: a live thread handle.
        let priority = unsafe { GetThreadPriority(self.thread) };
        if priority == PRIORITY_UNKNOWN {
            return;
        }
        let thread = self.thread;
        let before = self.held.get_or_insert_with(|| {
            let before = Before { priority: None, power: power(thread) };
            let eco = THREAD_POWER_THROTTLING_EXECUTION_SPEED;
            set_power(thread, (eco, eco));
            before
        });
        let target = target(mode, priority);
        // SAFETY: a live thread handle.
        if priority != target && unsafe { SetThreadPriority(thread, target) } != 0 {
            before.priority = Some(priority);
        }
    }

    /// Sets it back to what it was, unless its owner changed its priority
    /// since: then that stays.
    fn let_go(&mut self) {
        let Some(before) = self.held.take() else { return };
        if let Some(priority) = before.priority
            // SAFETY: a live thread handle.
            && unsafe { GetThreadPriority(self.thread) } == THREAD_PRIORITY_BELOW_NORMAL
        {
            // SAFETY: as above.
            unsafe { SetThreadPriority(self.thread, priority) };
        }
        set_power(self.thread, before.power);
    }

    /// The priority it has when it is not held.
    fn own_priority(&self) -> i32 {
        // SAFETY: a live thread handle.
        self.held.and_then(|before| before.priority).unwrap_or_else(|| unsafe { GetThreadPriority(self.thread) })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // One that has ended is past setting back: the calls fail then.
        self.let_go();
        // SAFETY: the handle is this worker's alone.
        unsafe { CloseHandle(self.thread) };
    }
}

/// The priority a worker that has `priority` is held at: below normal, or
/// lower only if it was lower and is not to be raised.
fn target(mode: Mode, priority: i32) -> i32 {
    match mode {
        Mode::Lower => priority.min(THREAD_PRIORITY_BELOW_NORMAL),
        Mode::Below => THREAD_PRIORITY_BELOW_NORMAL,
    }
}

/// The control and state masks of `thread`'s power throttling; none, which
/// leaves it to Windows, if it cannot be read.
fn power(thread: HANDLE) -> (u32, u32) {
    let mut state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: 0,
        StateMask: 0,
    };
    // SAFETY: a live thread handle and a writable state of the size given.
    let read = unsafe {
        GetThreadInformation(
            thread,
            ThreadPowerThrottling,
            (&raw mut state).cast(),
            size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        )
    };
    if read == 0 { (0, 0) } else { (state.ControlMask, state.StateMask) }
}

fn set_power(thread: HANDLE, (control, state): (u32, u32)) {
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: control,
        StateMask: state,
    };
    // SAFETY: a live thread handle and a state of the size given.
    unsafe {
        SetThreadInformation(
            thread,
            ThreadPowerThrottling,
            (&raw const state).cast(),
            size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadDescription, THREAD_PRIORITY_IDLE, THREAD_PRIORITY_NORMAL,
    };

    const ECO: (u32, u32) = (THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_EXECUTION_SPEED);

    fn is(name: &str) -> bool {
        is_worker(name.encode_utf16())
    }

    #[test]
    fn only_the_runtimes_names_are_its_workers() {
        assert!(is("D3D Background Thread") && is("D3D Background Thread 0") && is("D3D Background Thread 15"));
        for other in [
            "",
            "D3D Background",
            "D3D Background Thread ",
            "D3D Background Thread15",
            "D3D Background Thread x",
            "D3D Background Thread 1x",
            "d3d background thread 1",
            "My D3D Background Thread 1",
            "vx-pipelines-0",
        ] {
            assert!(!is(other), "{other:?}");
        }
    }

    #[test]
    fn the_switch_is_off_unless_asked_for() {
        for off in [None, Some("0"), Some("off"), Some("false"), Some("no")] {
            assert_eq!(parse(off), None, "{off:?}");
        }
        assert_eq!(parse(Some("1")), Some(Mode::Lower));
        assert_eq!(parse(Some("on")), Some(Mode::Lower));
        assert_eq!(parse(Some("below")), Some(Mode::Below));
    }

    #[test]
    fn no_worker_is_raised_unless_asked_and_none_is_set_to_idle() {
        assert_eq!(target(Mode::Lower, THREAD_PRIORITY_NORMAL), THREAD_PRIORITY_BELOW_NORMAL);
        assert_eq!(target(Mode::Lower, THREAD_PRIORITY_BELOW_NORMAL), THREAD_PRIORITY_BELOW_NORMAL);
        assert_eq!(target(Mode::Lower, THREAD_PRIORITY_IDLE), THREAD_PRIORITY_IDLE, "left where it was");
        assert_eq!(target(Mode::Below, THREAD_PRIORITY_IDLE), THREAD_PRIORITY_BELOW_NORMAL);
        for priority in THREAD_PRIORITY_IDLE + 1..=15 {
            for mode in [Mode::Lower, Mode::Below] {
                assert!(target(mode, priority) > THREAD_PRIORITY_IDLE, "{mode:?} {priority}");
            }
        }
    }

    const BEFORE: Look =
        Look { presented: 1_000, drawn: 0, held_at_menu: false, world: true, waits_for_pipeline: false };

    /// `BEFORE` after 10 frames of `draws` each.
    fn after(draws: u64) -> Look {
        Look { presented: BEFORE.presented + 10, drawn: 10 * draws, ..BEFORE }
    }

    #[test]
    fn only_a_world_being_drawn_is_play() {
        assert!(playing(&BEFORE, &after(6_000)));
        assert!(playing(&BEFORE, &after(PLAY_DRAWS)));
        assert!(!playing(&BEFORE, &after(PLAY_DRAWS - 1)));
        assert!(!playing(&BEFORE, &after(200)) && !playing(&BEFORE, &after(11)), "menus, loading screens");
        assert!(!playing(&BEFORE, &Look { held_at_menu: true, ..after(6_000) }));
        assert!(!playing(&BEFORE, &Look { world: false, ..after(6_000) }));
        assert!(!playing(&BEFORE, &Look { waits_for_pipeline: true, ..after(6_000) }));
        assert!(!playing(&BEFORE, &Look { presented: BEFORE.presented, ..after(6_000) }), "no frame presented");
        let start = Look { presented: 0, ..BEFORE };
        assert!(!playing(&start, &Look { presented: PLAY_AFTER_PRESENTS - 1, drawn: u64::MAX, ..BEFORE }));
    }

    #[test]
    fn workers_are_held_after_steady_play_and_let_go_at_once() {
        let mut gate = Gate::default();
        let held: Vec<bool> =
            [true, true, true, false, true, true, true, true, true, false, true].map(|p| gate.holds(p)).to_vec();
        assert_eq!(held, [false, false, false, false, false, false, false, true, true, false, false]);
    }

    /// A thread named `name` at `priority` that stands until it is dropped.
    struct Stand {
        end: Option<mpsc::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
        id: u32,
    }

    impl Stand {
        fn new(name: &str, priority: i32) -> Stand {
            let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
            let (end, ended) = mpsc::channel::<()>();
            let (tell, told) = mpsc::channel();
            let thread = std::thread::spawn(move || {
                // SAFETY: this thread's pseudo handle and a NUL-terminated name.
                unsafe {
                    assert!(SetThreadDescription(GetCurrentThread(), name.as_ptr()) >= 0);
                    assert_ne!(SetThreadPriority(GetCurrentThread(), priority), 0);
                    tell.send(GetThreadId(GetCurrentThread())).unwrap();
                }
                let _ = ended.recv();
            });
            Stand { end: Some(end), thread: Some(thread), id: told.recv().unwrap() }
        }

        fn end(&mut self) {
            drop(self.end.take());
            if let Some(thread) = self.thread.take() {
                thread.join().unwrap();
            }
        }
    }

    impl Drop for Stand {
        fn drop(&mut self) {
            self.end();
        }
    }

    fn priority(w: &Worker) -> i32 {
        // SAFETY: a live thread handle.
        unsafe { GetThreadPriority(w.thread) }
    }

    /// Real threads of this process: found by name, held, and set back.
    #[test]
    fn workers_are_found_held_and_set_back_to_what_they_were() {
        let next = next_thread().expect("NtGetNextThread");
        let mut normal = Stand::new("D3D Background Thread 901", THREAD_PRIORITY_NORMAL);
        let idle = Stand::new("D3D Background Thread 902", THREAD_PRIORITY_IDLE);
        let other = Stand::new("vx-pipelines-901", THREAD_PRIORITY_NORMAL);
        let mut workers = HashMap::new();
        find(next, &mut workers);
        // Other tests of this process may have made D3D12 devices.
        workers.retain(|id, _| [normal.id, idle.id, other.id].contains(id));
        assert_eq!(workers.len(), 2);
        assert!(!workers.contains_key(&other.id));
        find(next, &mut workers);
        workers.retain(|id, _| [normal.id, idle.id].contains(id));
        assert_eq!(workers.len(), 2, "each is found once");

        let was = workers.iter().map(|(&id, w)| (id, power(w.thread))).collect::<HashMap<_, _>>();
        for _ in 0..2 {
            workers.values_mut().for_each(|w| w.hold(Mode::Lower));
            assert_eq!(priority(&workers[&normal.id]), THREAD_PRIORITY_BELOW_NORMAL);
            assert_eq!(priority(&workers[&idle.id]), THREAD_PRIORITY_IDLE, "not raised");
            assert!(workers.values().all(|w| power(w.thread) == ECO));
        }
        workers.values_mut().for_each(Worker::let_go);
        assert_eq!(priority(&workers[&normal.id]), THREAD_PRIORITY_NORMAL);
        assert_eq!(priority(&workers[&idle.id]), THREAD_PRIORITY_IDLE);
        assert!(workers.iter().all(|(id, w)| power(w.thread) == was[id]));

        let w = workers.get_mut(&idle.id).unwrap();
        w.hold(Mode::Below);
        assert_eq!(priority(w), THREAD_PRIORITY_BELOW_NORMAL);
        w.let_go();
        assert_eq!(priority(w), THREAD_PRIORITY_IDLE);

        // Its owner's own change while it is held stands.
        let w = workers.get_mut(&normal.id).unwrap();
        w.hold(Mode::Lower);
        // SAFETY: a live thread handle.
        unsafe { SetThreadPriority(w.thread, 1) };
        w.let_go();
        assert_eq!(priority(w), 1);
        let w = workers.get_mut(&idle.id).unwrap();
        w.hold(Mode::Lower);
        assert_eq!(w.own_priority(), THREAD_PRIORITY_IDLE);
        // SAFETY: a live thread handle.
        unsafe { SetThreadPriority(w.thread, THREAD_PRIORITY_BELOW_NORMAL) };
        w.hold(Mode::Lower);
        w.let_go();
        assert_eq!(priority(w), THREAD_PRIORITY_BELOW_NORMAL, "raised by its owner: not set to idle again");

        assert!(w.runs());
        normal.end();
        assert!(!workers[&normal.id].runs());
        workers.retain(|_, w| w.runs());
        assert_eq!(workers.len(), 1);
    }
}
