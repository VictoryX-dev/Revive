//! `VICTORYX_TITLE_PRIO=lmb` (off by default; for A/B only): the
//! priorities the title asks for its own threads, retuned for a PC.
//!
//! On the console each of the title's threads has a core to itself or
//! shares it with threads the title chose; here they compete with our
//! translators, pipeline workers and streaming, and with each other. With
//! the switch, the title's `SetThreadPriority` is ours, and by the entry
//! point the thread was created with:
//!
//! - the subrender recording workers (title+0x43c4140) and the render
//!   thread (title+0x23cefb0, which tail-calls title+0x23cefe0) are raised
//!   to highest (+2) from any normal level below it; the frame waits on
//!   them;
//! - the SysDependency job workers, which share their entry
//!   (title+0x221c1f0) with the audio mixer and ask for +2, are given
//!   normal (0), below the render threads;
//! - the audio mixer, the same entry asking for time critical (15), and
//!   every other thread get what they ask for.
//!
//! Our own boost of critical subrender phases (the app's
//! `VICTORYX_SUBRENDER_BOOST_PRIORITY`) raises a thread only when it runs
//! below the boost, so with this a subrender worker stays at +2 and never
//! goes past it.
//!
//! Nothing changes what the threads do, only when they run; a timing
//! change whose effect on the 1% lows and hitches is unmeasured, so it is
//! off until an A/B says otherwise. It can starve streaming and job threads
//! when every core is busy. Entries are mapped only on the one known build
//! ([`install`]); on any other, nothing is changed.
//!
//! Ported from larp-more-better/larp-more-better 2f3d9c9
//! (`crates/larp-hle/src/modules/placement.rs`, `SetThreadPriority` and the
//! thread-start wrapper's entry record; GPL-3.0-or-later). Its CPU-set
//! tiers and interrupt shield are not taken: they are for hybrid and
//! multi-CCD processors.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Mutex, OnceLock};

use crate::modules::files::host;

/// The one build whose entry points these are.
const KNOWN_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
/// The title's thread-start wrapper: its parameter is a block
/// `[entry, argument, handle]`, the entry being the thread's real one.
const START_WRAPPER: usize = 0x0221_5ea0;
const SUBRENDER: usize = 0x043c_4140;
const RENDER: [usize; 2] = [0x023c_efb0, 0x023c_efe0];
/// SysDependency job workers and the audio mixer.
const JOBS_AND_MIXER: usize = 0x0221_c1f0;

const HIGHEST: i32 = 2;
const NORMAL: i32 = 0;
/// What the SysDependency workers ask for (the mixer asks time critical).
const JOBS_ASK: i32 = 2;

static ON: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);
/// The real entry (image offset) of each title thread, by thread id.
static ENTRIES: Mutex<Option<HashMap<u32, usize>>> = Mutex::new(None);

/// Whether `VICTORYX_TITLE_PRIO` asks for the retune: `lmb`, read once.
pub(super) fn wanted() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| parse(std::env::var("VICTORYX_TITLE_PRIO").ok().as_deref()))
}

/// Whether the value is `lmb` (any case, trimmed).
fn parse(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("lmb"))
}

/// Turns the retune on for the title at `base` if asked for and the image
/// (`blake3_hex`) is the known build; says why not otherwise.
pub fn install(blake3_hex: &str, base: usize) {
    if !wanted() {
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(KNOWN_BLAKE3) {
        tracing::warn!("title thread priorities (VICTORYX_TITLE_PRIO=lmb): the image {blake3_hex} is not the known build; left as asked");
        return;
    }
    BASE.store(base, Relaxed);
    ON.store(true, Relaxed);
    tracing::info!(
        "title thread priorities (VICTORYX_TITLE_PRIO=lmb): render and subrender threads at highest, SysDependency jobs at normal"
    );
}

/// Records the real entry of a title thread just created with `start` and
/// `parameter`, when it starts through the title's wrapper.
pub(super) fn created(thread: *mut c_void, start: *const c_void, parameter: *mut c_void) {
    if !ON.load(Relaxed) || thread.is_null() || parameter.is_null() {
        return;
    }
    let base = BASE.load(Relaxed);
    if (start as usize).wrapping_sub(base) != START_WRAPPER {
        return;
    }
    // SAFETY: the wrapper's parameter, a block the title made for it whose
    // first word is the real entry.
    let entry = unsafe { parameter.cast::<usize>().read_unaligned() };
    // SAFETY: a thread handle the host just gave.
    let id = unsafe { windows_sys::Win32::System::Threading::GetThreadId(thread) };
    if id == 0 {
        return;
    }
    let mut entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    entries.get_or_insert_with(HashMap::new).insert(id, entry.wrapping_sub(base));
}

/// The priority a thread created at `entry` gets when it asks for `asked`.
fn adjusted(entry: Option<usize>, asked: i32) -> i32 {
    match entry {
        // From the normal levels only: an idle or time-critical ask stays.
        Some(e) if (e == SUBRENDER || RENDER.contains(&e)) && (-2..HIGHEST).contains(&asked) => HIGHEST,
        // The mixer asks time critical from the same entry: untouched.
        Some(JOBS_AND_MIXER) if asked == JOBS_ASK => NORMAL,
        _ => asked,
    }
}

/// The title's `SetThreadPriority` with the retune on: the priority
/// [`adjusted`] for the thread's entry, passed to the host's.
pub(super) extern "system" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    let set = host!("kernel32.dll", "SetThreadPriority": extern "system" fn(*mut c_void, i32) -> i32);
    if !ON.load(Relaxed) {
        return set(thread, priority);
    }
    // SAFETY: the title's handle (a pseudo handle names the caller).
    let id = unsafe { windows_sys::Win32::System::Threading::GetThreadId(thread) };
    let entry = ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&id).copied());
    let given = adjusted(entry, priority);
    if given != priority {
        tracing::info!(
            entry = format_args!("title+{:#x}", entry.unwrap_or_default()),
            asked = priority,
            given,
            "title thread priorities (VICTORYX_TITLE_PRIO=lmb): a thread's priority retuned"
        );
    }
    set(thread, given)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lmb_turns_it_on() {
        assert!(!parse(None));
        assert!(!parse(Some("1")));
        assert!(!parse(Some("on")));
        assert!(parse(Some("lmb")));
        assert!(parse(Some(" LMB ")));
    }

    #[test]
    fn render_threads_go_to_highest_and_jobs_to_normal_but_never_the_mixer() {
        for entry in [SUBRENDER, RENDER[0], RENDER[1]] {
            assert_eq!(adjusted(Some(entry), 0), HIGHEST);
            assert_eq!(adjusted(Some(entry), 1), HIGHEST);
            assert_eq!(adjusted(Some(entry), -2), HIGHEST);
            assert_eq!(adjusted(Some(entry), 2), 2);
            assert_eq!(adjusted(Some(entry), 15), 15, "time critical stays");
            assert_eq!(adjusted(Some(entry), -15), -15, "idle stays");
        }
        assert_eq!(adjusted(Some(JOBS_AND_MIXER), 2), NORMAL);
        assert_eq!(adjusted(Some(JOBS_AND_MIXER), 15), 15, "the mixer's ask is untouched");
        assert_eq!(adjusted(Some(JOBS_AND_MIXER), 0), 0);
        assert_eq!(adjusted(Some(0x1234), 1), 1);
        assert_eq!(adjusted(None, 1), 1);
    }
#[test]
fn created_records_only_the_wrapper_entry_with_a_live_thread_id() {
    use std::ptr;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId};

    let old_on = ON.swap(false, Relaxed);
    let old_base = BASE.swap(0x1000_0000, Relaxed);
    let old_entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).take();
    // SAFETY: caller-thread pseudo handle.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: caller-thread id.
    let id = unsafe { GetCurrentThreadId() };
    let mut first: usize = 0x1000_1234;
    let mut second: usize = 0x1000_5678;
    let start = (0x1000_0000usize).wrapping_add(START_WRAPPER);
    let first_ptr = ptr::from_mut(&mut first).cast::<c_void>();
    let second_ptr = ptr::from_mut(&mut second).cast::<c_void>();

    created(thread, start as *const c_void, first_ptr);
    let while_off = ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).is_none();

    ON.store(true, Relaxed);
    ENTRIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(HashMap::from([(id.wrapping_add(1), 42)]));
    created(ptr::null_mut(), start as *const c_void, first_ptr);
    created(thread, start as *const c_void, ptr::null_mut());
    created(thread, start.wrapping_add(1) as *const c_void, first_ptr);
    created(thread, (0x1000_0000usize) as *const c_void, first_ptr);
    let before_valid = ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    created(thread, start as *const c_void, first_ptr);
    created(thread, start as *const c_void, second_ptr);
    let recorded = ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).clone();

    *ENTRIES.lock().unwrap_or_else(|e| e.into_inner()) = old_entries;
    BASE.store(old_base, Relaxed);
    ON.store(old_on, Relaxed);

    assert_ne!(id, 0);
    assert!(while_off, "off stores no entry");
    assert_eq!(
        before_valid,
        Some(HashMap::from([(id.wrapping_add(1), 42)]))
    );
    assert_eq!(
        recorded,
        Some(HashMap::from([(id.wrapping_add(1), 42), (id, 0x5678)]))
    );
}
}
