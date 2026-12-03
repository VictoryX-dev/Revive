//! Bounded, opt-in acquisition and ownership trace of the title-memory guards.

use std::io::{self, BufWriter, Write};
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
use std::time::Duration;

use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

const CAPACITY: usize = 131_072;
const GRACE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy)]
pub(super) enum Access {
    Shared = 1,
    Exclusive = 2,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Region {
    address: usize,
    bytes: usize,
}

impl Region {
    pub(super) fn new(address: usize, bytes: usize) -> Self {
        Self { address, bytes }
    }
}

struct Slot {
    wait_begin: AtomicU64,
    acquired: AtomicU64,
    unlock_begin: AtomicU64,
    released: AtomicU64,
    thread_id: AtomicU32,
    mode: AtomicU32,
    line: AtomicU32,
    column: AtomicU32,
    address: AtomicUsize,
    bytes: AtomicUsize,
}

impl Slot {
    const fn new() -> Self {
        Self {
            wait_begin: AtomicU64::new(0),
            acquired: AtomicU64::new(0),
            unlock_begin: AtomicU64::new(0),
            released: AtomicU64::new(0),
            thread_id: AtomicU32::new(0),
            mode: AtomicU32::new(0),
            line: AtomicU32::new(0),
            column: AtomicU32::new(0),
            address: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
        }
    }

    fn start(&self, access: Access, site: &Location<'static>, region: Region) {
        // SAFETY: asks only for this thread's integer ID.
        self.thread_id.store(unsafe { GetCurrentThreadId() }, Relaxed);
        self.mode.store(access as u32, Relaxed);
        self.line.store(site.line(), Relaxed);
        self.column.store(site.column(), Relaxed);
        self.address.store(region.address, Relaxed);
        self.bytes.store(region.bytes, Relaxed);
        self.wait_begin.store(ticks(), Release);
    }

    fn write(&self, out: &mut impl Write) -> io::Result<Option<bool>> {
        let begin = self.wait_begin.load(Acquire);
        if begin == 0 {
            return Ok(None);
        }
        // Read the milestones backwards so a published release includes its earlier timestamps.
        let released = self.released.load(Acquire);
        let unlock = self.unlock_begin.load(Acquire);
        let acquired = self.acquired.load(Acquire);
        let mode = if self.mode.load(Relaxed) == Access::Shared as u32 { "shared" } else { "exclusive" };
        writeln!(out, "{},{},{},{},{:#x},{},{},{},{},{}",
            self.thread_id.load(Relaxed), mode, self.line.load(Relaxed), self.column.load(Relaxed),
            self.address.load(Relaxed), self.bytes.load(Relaxed), begin, acquired, unlock, released,
        )?;
        Ok(Some(released != 0))
    }
}

struct Records<const N: usize> {
    next: AtomicUsize,
    slots: [Slot; N],
}

impl<const N: usize> Records<N> {
    const fn new() -> Self {
        Self { next: AtomicUsize::new(0), slots: [const { Slot::new() }; N] }
    }

    fn reserve(&self) -> Option<&Slot> {
        let index = self.next.fetch_add(1, Relaxed);
        self.slots.get(index)
    }
}

// One capture per process. A slot has exactly one producer, and is never reused.
static RECORDS: Records<CAPACITY> = Records::new();
static END: AtomicU64 = AtomicU64::new(0);

pub(super) struct Acquisition(&'static Slot);

pub(super) fn begin(access: Access, site: &Location<'static>, region: Region) -> Option<Acquisition> {
    let end = END.load(Acquire);
    if end == 0 || ticks() >= end {
        return None;
    }
    let slot = RECORDS.reserve()?;
    slot.start(access, site, region);
    Some(Acquisition(slot))
}

/// The same standard-library guard, with optional timestamps around its lifetime.
pub(super) struct Observed<G> {
    guard: ManuallyDrop<G>,
    acquisition: Option<Acquisition>,
}

impl<G> Observed<G> {
    pub(super) fn new(guard: G, acquisition: Option<Acquisition>) -> Self {
        if let Some(Acquisition(slot)) = acquisition.as_ref() {
            slot.acquired.store(ticks(), Release);
        }
        Self { guard: ManuallyDrop::new(guard), acquisition }
    }
}

impl<G: Deref> Deref for Observed<G> {
    type Target = G::Target;

    fn deref(&self) -> &Self::Target {
        self.guard.deref()
    }
}

impl<G: DerefMut> DerefMut for Observed<G> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.guard.deref_mut()
    }
}

impl<G> Drop for Observed<G> {
    fn drop(&mut self) {
        let slot = self.acquisition.take().map(|Acquisition(slot)| slot);
        if let Some(slot) = slot {
            slot.unlock_begin.store(ticks(), Release);
        }
        // SAFETY: this is the unique drop of the contained lock guard.
        unsafe { ManuallyDrop::drop(&mut self.guard) };
        if let Some(slot) = slot {
            slot.released.store(ticks(), Release);
        }
    }
}

fn ticks() -> u64 {
    let mut time = 0;
    // SAFETY: the out parameter is a live signed 64-bit integer.
    unsafe { QueryPerformanceCounter(&mut time) };
    time as u64
}

fn settings(value: &str) -> Option<(Duration, Duration, PathBuf)> {
    let mut parts = value.splitn(3, ',');
    let delay: u64 = parts.next()?.parse().ok()?;
    let seconds: u64 = parts.next()?.parse().ok()?;
    let output = PathBuf::from(parts.next()?);
    if delay > 3600 || !(1..=10).contains(&seconds) || !output.is_absolute() {
        return None;
    }
    Some((Duration::from_secs(delay), Duration::from_secs(seconds), output))
}

/// Called at the first frame telemetry line, outside any guard or fault handler.
pub(super) fn arm() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let Some(value) = std::env::var_os("VICTORY_GUARD_TRACE") else { return };
        let Some((delay, duration, output)) = value.to_str().and_then(settings) else {
            tracing::warn!("VICTORY_GUARD_TRACE expects <delay-seconds>,<duration-seconds>,<absolute CSV path> (duration 1-10)");
            return;
        };
        if let Err(error) = std::thread::Builder::new().name("victory-guard-trace".into()).spawn(move || {
            if let Err(error) = capture(delay, duration, &output) {
                tracing::warn!(%error, path = %output.display(), "guard lock trace could not be written");
            }
        }) {
            tracing::warn!(%error, "guard lock trace thread could not start");
        }
    });
}

fn capture(delay: Duration, duration: Duration, path: &Path) -> io::Result<()> {
    let mut frequency = 0;
    // SAFETY: the out parameter is a live signed 64-bit integer.
    if unsafe { QueryPerformanceFrequency(&mut frequency) } == 0 || frequency <= 0 {
        return Err(io::Error::other("QPC frequency unavailable"));
    }
    std::thread::sleep(delay);
    let mut out = BufWriter::new(std::fs::OpenOptions::new().write(true).create_new(true).open(path)?);
    let start = ticks();
    let end = start + frequency as u64 * duration.as_secs();
    END.store(end, Release);
    std::thread::sleep(duration + GRACE);
    END.store(0, Release);

    writeln!(out, "# frequency_hz={frequency},window_begin_qpc={start},window_end_qpc={end},capacity={CAPACITY},source=watch.rs")?;
    writeln!(out, "thread_id,mode,line,column,address,bytes,wait_begin_qpc,acquired_qpc,unlock_begin_qpc,released_qpc")?;
    let attempted = RECORDS.next.load(Acquire);
    let mut rows = 0;
    let mut incomplete = 0;
    for slot in &RECORDS.slots[..attempted.min(CAPACITY)] {
        if let Some(finished) = slot.write(&mut out)? {
            rows += 1;
            incomplete += usize::from(!finished);
        }
    }
    let dropped = attempted.saturating_sub(CAPACITY);
    let unpublished = attempted.min(CAPACITY) - rows;
    writeln!(out, "# rows={rows},incomplete={incomplete},unpublished={unpublished},dropped={dropped}")?;
    out.flush()?;
    tracing::info!(path = %path.display(), rows, incomplete, unpublished, dropped, "guard lock trace written");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservations_saturate_without_reusing_earlier_slots() {
        let records = Records::<2>::new();
        let first = records.reserve().unwrap();
        let second = records.reserve().unwrap();
        assert!(!std::ptr::eq(first, second));
        assert!(records.reserve().is_none());
        assert_eq!(records.next.load(Relaxed), 3);
    }

    #[test]
    fn records_hold_windows_thread_and_unlock_interval() {
        let slot = Box::leak(Box::new(Slot::new()));
        let mutex = std::sync::RwLock::new(9);
        slot.start(Access::Exclusive, Location::caller(), Region::new(0x10000, 4096));
        let mut guard = Observed::new(mutex.write().unwrap(), Some(Acquisition(slot)));
        *guard = 10;
        assert!(mutex.try_read().is_err());
        let mut row = Vec::new();
        assert_eq!(slot.write(&mut row).unwrap(), Some(false));
        drop(guard);
        assert_eq!(*mutex.try_read().unwrap(), 10);
        assert!(slot.wait_begin.load(Relaxed) <= slot.acquired.load(Relaxed));
        assert!(slot.acquired.load(Relaxed) <= slot.unlock_begin.load(Relaxed));
        assert!(slot.unlock_begin.load(Relaxed) <= slot.released.load(Relaxed));
        row.clear();
        assert_eq!(slot.write(&mut row).unwrap(), Some(true));
        let row = String::from_utf8(row).unwrap();
        assert!(row.starts_with(&format!("{},exclusive,", unsafe { GetCurrentThreadId() })));
        assert!(row.contains(",0x10000,4096,"));
    }

    #[test]
    fn captures_owner_during_another_threads_lock_wait() {
        let owner: &'static Slot = Box::leak(Box::new(Slot::new()));
        let waiter: &'static Slot = Box::leak(Box::new(Slot::new()));
        let lock = std::sync::RwLock::new(());
        owner.start(Access::Exclusive, Location::caller(), Region::default());
        let exclusive = Observed::new(lock.write().unwrap(), Some(Acquisition(owner)));
        std::thread::scope(|scope| {
            let (started, wait_reported) = std::sync::mpsc::channel();
            let lock = &lock;
            scope.spawn(move || {
                waiter.start(Access::Shared, Location::caller(), Region::default());
                assert!(lock.try_read().is_err());
                started.send(()).unwrap();
                let _shared = Observed::new(lock.read().unwrap(), Some(Acquisition(waiter)));
            });
            wait_reported.recv().unwrap();
            drop(exclusive);
        });
        assert_ne!(owner.thread_id.load(Relaxed), waiter.thread_id.load(Relaxed));
        assert!(owner.acquired.load(Relaxed) <= waiter.wait_begin.load(Relaxed));
        assert!(waiter.wait_begin.load(Relaxed) <= owner.unlock_begin.load(Relaxed));
        assert!(owner.unlock_begin.load(Relaxed) <= waiter.acquired.load(Relaxed));
        // The reader may acquire between our two unlock timestamps.
        assert_ne!(waiter.released.load(Relaxed), 0);
    }

    #[test]
    fn settings_require_a_bounded_window_and_absolute_output() {
        let valid = r"76,3,C:\test,city.csv";
        assert_eq!(settings(valid).unwrap().2, PathBuf::from(r"C:\test,city.csv"));
        assert!(settings("76,0,logs.csv").is_none());
        assert!(settings(r"0,11,C:\invalid.csv").is_none());
    }
}
