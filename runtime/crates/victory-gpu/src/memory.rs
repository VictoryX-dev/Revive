//! Title memory by address, for translated shaders that read and write
//! through raw 40-bit addresses (`victory_shader::emit::SLOT_MEMORY`: the
//! console's ray-tracing structure builder and the programs that walk its
//! structures; the structures themselves lie in plain title memory, in no
//! buffer object).
//!
//! A 64 KiB page in a title buffer that holds all of it is in that buffer's
//! copy ([`crate::shadow`]), which every other access uses. A page outside
//! buffers has a page of its own in an **arena**: memory of ours with a copy
//! on the card ([`crate::shadow::by_address`]). The streamed structures lie
//! anywhere between other data (6.6 GB of title memory in 4 MiB windows, run
//! light-1; 8 GB in windows of 256 KiB, light-2), so a page is what is kept.
//!
//! This module keeps what a shader needs to find the pages:
//!
//! - the **directory**: per 64 KiB page of title address space the number
//!   of the copy that holds the page (0: none) and the page's byte offset
//!   in it; one for all lists, entries only ever go from empty to filled.
//!   The CPU writes it in memory of its own and shaders read a copy of that
//!   on the card, brought up to date as title memory is (over the bus, every
//!   step of every ray waited for it);
//! - per view heap a run of slots with a raw unordered access view of each
//!   numbered copy (slot 0 of the run: a null view, for pages without a
//!   copy);
//! - the **faults**: the page numbers shaders found empty, read back here
//!   once a frame, so the pages are there from the next frame on. A pointer a
//!   shader takes out of memory cannot be known before it runs.
//!
//! **A page that is not there when a shader touches it is a lost access**:
//! the read gives 0, the store is dropped, and the fault note only helps
//! the next frame. For the structure builder that is the same as a dropped
//! stage, so before one of its dispatches the host makes ready what it can
//! see the dispatch name:
//!
//! - 256 KiB from each root view outside buffers, and where title memory has a
//!   packed ("dehydrated") structure there, all of it: the title ships its
//!   structures packed, and the builder's rehydration stages unpack each in
//!   place once it is streamed in;
//! - 4 MiB from each unordered access view outside buffers (structures built);
//! - the page of each pair of root constants that is a title address and of
//!   each root constant that is one in 256-byte units;
//! - the first page of every structure a list's upload memory names
//!   (a top-level build's instances).
//!
//! **What comes back to title memory**: what the builder stores in title
//! buffers of at most [`BACK`] bytes it names (the sizes the title reads to
//! make a structure smaller). Structures and scratch memory stay on the card
//! (the first whole run of the builder wrote garbage over the title's
//! objects). So an arena's page is the only place a structure is whole, and
//! title memory must not go over it: of a page the title wrote only the
//! dwords that changed since they were last taken go up. A packed structure
//! goes up whole when the builder comes to it, whatever is known of it: the
//! same bytes streamed in again do not differ from those last taken, and the
//! card holds them unpacked (run light-3: a quarter of the structures
//! unpacked a second time, into garbage all over their neighbours).
//!
//! **Stores are bounded**: a structure the builder misreads makes it store
//! anywhere. Pages of title buffers take its stores only once one of its
//! dispatches was given that buffer as an unordered access view (its scratch
//! memory, its results); what else a store reaches is an arena's.
//!
//! A packed structure is gone when title memory has no header of it any more
//! (looked at over [`SWEEP`] frames); the pages it alone has are given back.
//!
//! **Lifecycle.** A number whose title buffer the title released (or whose
//! copy was taken out of the tables) is taken back: the directory's entries
//! that name it are emptied, the copy is let go behind the submissions that
//! may still read it (`crate::host::retire`), and the number is given out
//! again only once those submissions have run. The same holds for an
//! arena's page given back (its packed structure gone, or the title's memory
//! there released): it is used again only after the submissions that may
//! still read it through the directory have run. Each view heap's run of
//! slots is kept by the heap's own id, never by its address, which a heap
//! made later may have.
//!
//! **One CPU side** (`VICTORY_ARENA_ONE_SIDE=1`, off by default until a run
//! measures it): an arena is otherwise held twice in the PC's memory, as
//! memory of ours at a console address (what the merge writes) and as the
//! copy's CPU side (what goes up), with the same bytes, plus once on the
//! card. With the switch the merge writes the CPU side itself and names the
//! dwords that changed for the next send; nothing refreshes it.
//!
//! shortcut: a page held for anything else is kept until the title's memory
//! there is released.
//! shortcut: pages a list does not name are looked at again in turn, over
//! [`SWEEP`] frames.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use victory_shader::emit::{MEMORY_FAULTS, MEMORY_PAGES, MEMORY_READ_ONLY};
use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::host::HostHeap;
use crate::host::{HostList, host};
use crate::shadow::Shadow;

/// Keep the established admission order and count distinct pages for logging.
fn order_fault_reports(pages: &mut [u64]) -> usize {
    pages.sort_unstable();
    usize::from(!pages.is_empty()) + pages.windows(2).filter(|pair| pair[0] != pair[1]).count()
}

/// Copies that can be numbered (the run of heap slots is one longer).
const COPIES: u32 = (1 << 12) - 1;
/// A directory page.
const PAGE: u64 = 1 << 16;
/// An arena's bytes.
const ARENA: u64 = 64 << 20;
/// What is compared at a time.
const PIECE: usize = 4096;
/// Pages held, at most (3 GiB).
const MOST: usize = 3 << 14;
/// Pages of title memory with small title buffers in them, at most.
const WINDOWS: usize = 512;
/// The biggest packed structure taken for one.
const PACKED: u64 = 64 << 20;
/// For so many frames what a page holds may still be on its way.
const YOUNG: u64 = 4;
/// Free pages there are, at least, when a list is recorded.
const SPARE: usize = 1024;
/// A packed structure not named for so many frames is another one.
const AGAIN: u64 = 8;
/// From a root view; from one that is written (a structure being built).
const VIEW: u64 = 256 << 10;
const BUILT: u64 = 4 << 20;
/// The biggest title buffer whose builder results come back.
const BACK: u64 = 256 << 10;
/// Pages taken from the faults, of one frame and in all, at most: a ray in a
/// structure that is not right goes anywhere, and 2,048 a frame took all the
/// pages there are in the first seconds (run light-4).
const FAULTS: usize = 128;
const FAULTS_ALL: usize = 2048;
/// Frames over which every page is looked at once.
const SWEEP: usize = 128;

/// What a number holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A title buffer's copy (`crate::shadow::find`): taken back when the
    /// title releases the buffer.
    Buffer,
    /// Title memory around small title buffers.
    Window,
    /// An arena: pages of ours.
    Arena,
}

/// Something that may be used again once the submissions that may still
/// read it have run: `crate::host::retire` drops the marker then.
struct Cooling(Arc<AtomicBool>);

impl Drop for Cooling {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// A marker that turns true when the submissions started so far have run.
fn cooling() -> Arc<AtomicBool> {
    let done = Arc::new(AtomicBool::new(false));
    crate::host::retire(Cooling(done.clone()));
    done
}

/// `VICTORY_ARENA_ONE_SIDE=1`: see the module.
fn one_side() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // (Not one of `VICTORY_AB`'s: arenas made one way stay so.)
    *ON.get_or_init(|| std::env::var_os("VICTORY_ARENA_ONE_SIDE").is_some_and(|v| v == "1"))
}

/// Whether a number taken back while `wait` was the newest list begun
/// still waits for lists, the oldest begun and not executed being `oldest`
/// (`u64::MAX`: none).
fn lists_hold(wait: u64, oldest: u64) -> bool {
    oldest <= wait
}

/// Takes out of `waiting` (numbers that wait for lists: the number, the
/// newest list begun at its release, whether counted) the one to give out
/// regardless when no number is left: the one whose lists are the oldest,
/// so the fewest and the longest unsent, and of those the one taken back
/// first. A list reset and left idle holds every number taken back after
/// it; the newest of those may wait for a list the title is about to
/// execute as well, and reads through it.
fn force_one(waiting: &mut Vec<(usize, u64, bool)>) -> Option<usize> {
    let at = (0..waiting.len()).min_by_key(|&i| waiting[i].1)?;
    Some(waiting.remove(at).0)
}

/// The number to give a new copy: a spare one, else the next one while
/// there are fewer than [`COPIES`].
fn numbering(spare: &mut Vec<usize>, used: usize) -> Option<usize> {
    spare.pop().or_else(|| (used < COPIES as usize).then_some(used))
}

/// A view heap's run of slots: its first slot, and per number the
/// generation of the copy whose view the slot has (0: the null view).
struct Run {
    base: u32,
    written: Vec<u32>,
    /// [`Memory::epoch`] when it was last brought up to date.
    epoch: u64,
}

/// What a draw or dispatch does with title memory by address.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Use {
    Reads,
    /// Stores by address, as the structure builder; `back`: its results in
    /// small title buffers come back.
    Builds { back: bool },
}

/// A page of title memory in an arena.
struct Held {
    /// Where in the arena's memory, and the arena's place in `copies`.
    at: usize,
    copy: usize,
    /// The write-watch asking after which it was last taken (0: never).
    taken: u64,
    /// The frame it was last looked at in, and the one it came in.
    looked: u64,
    born: u64,
    /// Packed structures that have bytes in it, and whether it is held for
    /// them alone.
    owners: u32,
    theirs: bool,
}

/// A packed structure the builder came to.
struct Packed {
    /// The frame it last did.
    frame: u64,
    len: u64,
    /// Its first two dwords in title memory.
    header: u64,
    /// The exact CPU payload last staged for rehydration, if every page was held.
    payload: Option<blake3::Hash>,
    /// Latest guest write-watch asking checked against that payload (0: unknown).
    checked: u64,
}

/// Live values in insertion order around a round-robin sweep. Keeping the
/// links in the map makes remove/reinsert of an address a new visit without
/// leaving an old entry that can become live again.
struct SweepMap<T> {
    entries: HashMap<u64, SweepEntry<T>>,
    next: Option<u64>,
}

struct SweepEntry<T> {
    previous: u64,
    next: u64,
    value: T,
}

impl<T> Default for SweepMap<T> {
    fn default() -> Self {
        Self { entries: HashMap::new(), next: None }
    }
}

impl<T> SweepMap<T> {
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn contains_key(&self, key: &u64) -> bool {
        self.entries.contains_key(key)
    }

    fn get(&self, key: &u64) -> Option<&T> {
        self.entries.get(key).map(|entry| &entry.value)
    }

    fn get_mut(&mut self, key: &u64) -> Option<&mut T> {
        self.entries.get_mut(key).map(|entry| &mut entry.value)
    }

    fn insert(&mut self, key: u64, value: T) {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.value = value;
            return;
        }
        let (previous, next) = if let Some(next) = self.next {
            let previous = self.entries[&next].previous;
            self.entries.get_mut(&previous).unwrap().next = key;
            self.entries.get_mut(&next).unwrap().previous = key;
            (previous, next)
        } else {
            self.next = Some(key);
            (key, key)
        };
        self.entries.insert(key, SweepEntry { previous, next, value });
    }

    fn remove(&mut self, key: &u64) -> Option<T> {
        let entry = self.entries.remove(key)?;
        if entry.next == *key {
            self.next = None;
        } else {
            self.entries.get_mut(&entry.previous).unwrap().next = entry.next;
            self.entries.get_mut(&entry.next).unwrap().previous = entry.previous;
            if self.next == Some(*key) {
                self.next = Some(entry.next);
            }
        }
        Some(entry.value)
    }

    fn next_key(&mut self) -> Option<u64> {
        let key = self.next?;
        self.next = Some(self.entries[&key].next);
        Some(key)
    }

    #[cfg(feature = "diagnostics")]
    fn iter(&self) -> impl Iterator<Item = (&u64, &T)> {
        self.entries.iter().map(|(key, entry)| (key, &entry.value))
    }
}

struct Memory {
    /// The CPU's entries (number, offset), and the copy shaders read.
    directory: (*mut u32, Arc<Shadow>),
    faults: (ID3D12Resource, *mut u32, u64),
    /// Copy `n` is `copies[n - 1]` (none: the number is free or cooling).
    copies: Vec<Option<Arc<Shadow>>>,
    /// What each number holds, and how often it was given out.
    kinds: Vec<Kind>,
    gens: Vec<u32>,
    /// Counts every numbering and every number taken back.
    epoch: u64,
    /// Numbers free to give out again, and those waiting until the
    /// submissions that may read their old copy have run.
    spare: Vec<usize>,
    /// (The third: the newest list begun when the number was taken back,
    /// if one begun was not executed then and `VICTORY_NUMBERS_WAIT_LISTS`
    /// asks; 0: nothing to wait for past the marker.)
    cool_numbers: Vec<(usize, Arc<AtomicBool>, u64)>,
    /// Numbers whose submissions have run and that wait for the title's
    /// lists begun before their release (`crate::list::numbers_wait_lists`):
    /// the number, the newest such list, and whether it was counted as
    /// held. Once those are executed the number cools once more, behind the
    /// submissions they made.
    list_numbers: Vec<(usize, u64, bool)>,
    /// Pages given back, waiting likewise: copy, address in the arena.
    cool_pages: Vec<(usize, usize, Arc<AtomicBool>)>,
    /// Arenas whose CPU side is their only CPU memory ([`one_side`]).
    one_side: bool,
    /// Places of title buffers' copies among `copies`.
    numbers: HashMap<usize, usize>,
    /// Arenas: place in `copies`, address.
    arenas: Vec<(usize, usize)>,
    /// By title page.
    pages: SweepMap<Held>,
    /// Windows of title memory itself ([`Memory::map`]).
    windows: usize,
    /// Packed structures the builder came to: the frame it last did.
    packed: SweepMap<Packed>,
    /// Places of pages that are free: the copy, the address in the arena.
    free: Vec<(usize, usize)>,
    /// Copies of title buffers the builder may store in.
    open: std::collections::HashSet<usize>,
    /// Pages taken from faults.
    faulted: usize,
    /// Reusable CPU scratch for nonempty slots in the fault buffer.
    fault_pages: Vec<u64>,
    /// Per host view heap (by its id): its run of slots.
    heaps: HashMap<u64, Run>,
    /// The frame the faults were last read in.
    frame: u64,
    /// Pages asked for this frame that are not the title's memory.
    refused: std::collections::HashSet<u64>,
    /// No arena could be made lately ([`Spell`]).
    spell: Spell,
    stats: Stats,
    life: Life,
    #[cfg(feature = "diagnostics")]
    dump: dump::Dump,
}

/// Since the last report.
#[derive(Default)]
struct Stats {
    from: Option<(std::time::Instant, u64)>,
    uses: [u64; 2],
    faults: u64,
    unique_fault_pages: u64,
    unknown: u64,
    back: u64,
    /// Pages looked at, bytes that changed, packed structures sent.
    looked: u64,
    changed: u64,
    packed: u64,
    packed_bytes: u64,
    gone: u64,
    /// Packed input replaced while keeping the same address, version and size.
    packed_replaced: u64,
    /// Same-header CPU payload comparisons and comparisons without a verified source.
    packed_probed: u64,
    packed_unverified: u64,
    /// Pages that came for an address in constants, a written view, another
    /// view, a structure named in upload memory.
    came: [u64; 4],
    micros: u64,
}

/// Since the start: copies of released title buffers taken back, pages given
/// back because the title released their memory, places of pages and
/// numbers used again, arenas that could not be made.
#[derive(Default)]
struct Life {
    copies_back: u64,
    pages_released: u64,
    pages_reused: u64,
    numbers_reused: u64,
    /// `VICTORY_NUMBERS_WAIT_LISTS`: numbers taken back while a list begun
    /// was not executed; of them those whose submissions had run while such
    /// a list was still to be executed; and numbers given out regardless,
    /// for want of any other.
    numbers_waited: u64,
    numbers_held: u64,
    numbers_forced: u64,
    /// Arenas tried and not made (at most one try a frame while short).
    another_failed: u64,
    /// The short spells: how many, and the frames, builds and pages without
    /// a copy in all of them.
    short: Short,
}

/// A spell of frames in which no arena could be made (the PC's commit
/// critical: `crate::commit`). Pages a build names that get no place are
/// read as 0 and its stores to them dropped: what it builds then may be
/// incomplete until the title builds it again.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Short {
    pub(crate) spells: u64,
    pub(crate) frames: u64,
    pub(crate) builds: u64,
    pub(crate) faults: u64,
}

/// The spell under way: the frame it began and the last frame an arena was
/// tried and refused in.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Spell {
    pub(crate) began: Option<u64>,
    pub(crate) refused_in: Option<u64>,
    pub(crate) now: Short,
}

impl Spell {
    /// Whether an arena may be tried in `frame`: once a frame while short.
    pub(crate) fn may_try(&self, frame: u64) -> bool {
        self.refused_in != Some(frame)
    }

    /// An arena was refused in `frame`; true when a spell begins.
    pub(crate) fn refused(&mut self, frame: u64) -> bool {
        let begins = self.began.is_none();
        if begins {
            self.began = Some(frame);
            self.now = Short { spells: 1, ..Short::default() };
        }
        if self.refused_in != Some(frame) {
            self.now.frames += 1;
        }
        self.refused_in = Some(frame);
        begins
    }

    /// An arena was made: the spell that ends, if one was under way.
    pub(crate) fn made(&mut self) -> Option<(u64, Short)> {
        let began = self.began.take()?;
        self.refused_in = None;
        Some((began, std::mem::take(&mut self.now)))
    }

    pub(crate) fn short(&self) -> bool {
        self.began.is_some()
    }
}

// SAFETY: the mappings are of memory the struct owns; all access is under
// the mutex.
unsafe impl Send for Memory {}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

/// What a draw binds.
pub(crate) struct Ready {
    pub(crate) directory: u64,
    pub(crate) faults: u64,
    /// The view heap slot of the null view; copy `n`'s view is `n` further.
    pub(crate) base: u32,
}

impl Memory {
    fn new() -> Option<Memory> {
        let host = host()?;
        let bytes = u64::from(MEMORY_PAGES) * 8;
        // Zeroed, and watched for writes as the title's memory is.
        let entries = crate::upload::reserve_pending(bytes as usize)?;
        let (faults, data) = host.shared_buffer(u64::from(MEMORY_FAULTS) * 4)?;
        let directory = crate::shadow::by_address(entries.start() as u64, bytes)?;
        crate::host::name(&directory.buffer, || "title memory by address: directory".into());
        crate::host::name(&faults, || "title memory by address: faults".into());
        // SAFETY: a fresh mapping of at least that many bytes.
        unsafe { std::ptr::write_bytes(data, 0, MEMORY_FAULTS as usize * 4) };
        // SAFETY: a live buffer.
        let gpu = unsafe { faults.GetGPUVirtualAddress() };
        tracing::info!("title memory by address: a shader reads or writes through raw addresses");
        Some(Memory {
            directory: (entries.publish() as *mut u32, directory),
            faults: (faults, data.cast::<u32>(), gpu),
            copies: Vec::new(),
            kinds: Vec::new(),
            gens: Vec::new(),
            epoch: 0,
            spare: Vec::new(),
            cool_numbers: Vec::new(),
            list_numbers: Vec::new(),
            cool_pages: Vec::new(),
            one_side: one_side(),
            numbers: HashMap::new(),
            arenas: Vec::new(),
            pages: SweepMap::default(),
            windows: 0,
            packed: SweepMap::default(),
            free: Vec::new(),
            open: Default::default(),
            faulted: 0,
            fault_pages: Vec::new(),
            heaps: HashMap::new(),
            frame: u64::MAX,
            refused: Default::default(),
            stats: Stats::default(),
            spell: Spell::default(),
            life: Life::default(),
            #[cfg(feature = "diagnostics")]
            dump: Default::default(),
        })
    }

    /// The directory's entry of `page`.
    fn entry(&self, page: u64) -> *mut u32 {
        debug_assert!(page < u64::from(MEMORY_PAGES));
        // SAFETY: inside the directory.
        unsafe { self.directory.0.add(page as usize * 2) }
    }

    /// The place in `copies` of the copy that holds `page`, if one does.
    fn copy_of(&self, page: u64) -> Option<usize> {
        if page >= u64::from(MEMORY_PAGES) {
            return None;
        }
        // SAFETY: an entry of the directory.
        ((unsafe { self.entry(page).read() } & !MEMORY_READ_ONLY) as usize).checked_sub(1)
    }

    /// Whether `page` can be given a place: in the directory, not turned down
    /// this frame, and the title's GPU memory. (A shader's pointer, or a
    /// constant taken for an address, may be anything.)
    fn possible(&mut self, page: u64) -> bool {
        // Not the last entry: addresses past the directory read it, and it
        // stays empty.
        if page < 0x1_0000 || page >= u64::from(MEMORY_PAGES) - 1 || self.refused.contains(&page) {
            return false;
        }
        let at = (page * PAGE) as usize;
        let ours = crate::texture::committed(at as *const u8, PAGE as usize)
            && crate::watch::writes(at, at + PAGE as usize, true).is_some();
        if !ours {
            self.refused.insert(page);
            self.stats.unknown += 1;
        }
        ours
    }

    /// Copy `n`. Only numbers the directory or an arena names are asked
    /// for, and those are never taken back while named.
    fn copy(&self, n: usize) -> &Arc<Shadow> {
        self.copies[n].as_ref().expect("a numbered copy")
    }

    /// Gives a copy a number, if one is left.
    fn number(&mut self, shadow: Arc<Shadow>, kind: Kind) -> Option<usize> {
        let key = Arc::as_ptr(&shadow) as usize;
        if let Some(&n) = self.numbers.get(&key) {
            return Some(n);
        }
        // SAFETY: a live buffer.
        let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
        if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return None;
        }
        self.give(shadow, kind)
    }

    /// [`Memory::number`] of a copy shaders may write and that has none.
    fn give(&mut self, shadow: Arc<Shadow>, kind: Kind) -> Option<usize> {
        let key = Arc::as_ptr(&shadow) as usize;
        if self.spare.is_empty()
            && self.copies.len() >= COPIES as usize
            && let Some(n) = force_one(&mut self.list_numbers)
        {
            // No number left, and some wait only for lists the title may
            // never execute: the one this copy needs goes out as it would
            // without the rule (its submissions have run), counted. One,
            // not all: the others may wait for a list about to be executed.
            self.life.numbers_forced += 1;
            self.spare.push(n);
        }
        let n = match numbering(&mut self.spare, self.copies.len()) {
            Some(n) if n < self.copies.len() => {
                self.copies[n] = Some(shadow);
                self.life.numbers_reused += 1;
                n
            }
            Some(n) => {
                self.copies.push(Some(shadow));
                self.kinds.push(kind);
                self.gens.push(0);
                n
            }
            None => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!(COPIES, "title memory by address: no number left for another copy; its pages read zeros"));
                return None;
            }
        };
        self.kinds[n] = kind;
        self.gens[n] = self.gens[n].wrapping_add(1).max(1);
        self.epoch += 1;
        self.numbers.insert(key, n);
        Some(n)
    }

    /// Number `n`'s title buffer is gone: no directory entry names it from
    /// now on, its copy goes when no submission can read it any more, and the
    /// number is given out again after that.
    fn take_back(&mut self, n: usize) {
        let Some(shadow) = self.copies[n].take() else { return };
        let (first, len) = shadow.span();
        let end = (first + len).div_ceil(PAGE).min(u64::from(MEMORY_PAGES) - 1);
        for page in first / PAGE..end {
            if self.copy_of(page) == Some(n) && !self.pages.contains_key(&page) {
                let writing = entry_writing(self.entry(page));
                // SAFETY: an entry of the directory, under the mutex.
                unsafe { self.entry(page).write_volatile(0) };
                drop(writing);
                crate::watch::wrote(self.entry(page) as usize, 8);
            }
        }
        self.numbers.remove(&(Arc::as_ptr(&shadow) as usize));
        self.open.remove(&n);
        self.epoch += 1;
        let lists = if crate::list::numbers_wait_lists() { crate::list::begun_unsent().unwrap_or(0) } else { 0 };
        if lists != 0 {
            self.life.numbers_waited += 1;
        }
        self.cool_numbers.push((n, cooling(), lists));
        self.life.copies_back += 1;
        crate::host::retire(shadow);
    }

    /// Once a frame: copies of title buffers the title released are taken
    /// back, and numbers and pages whose submissions have run are free again.
    fn tend(&mut self) {
        for n in 0..self.copies.len() {
            if self.kinds[n] == Kind::Buffer
                && let Some(shadow) = &self.copies[n]
                && !crate::shadow::still_held(shadow)
            {
                self.take_back(n);
            }
        }
        let (spare, lists) = (&mut self.spare, &mut self.list_numbers);
        self.cool_numbers.retain(|(n, done, wait)| {
            let cool = done.load(Ordering::Acquire);
            if cool && *wait != 0 {
                lists.push((*n, *wait, false));
            } else if cool {
                spare.push(*n);
            }
            !cool
        });
        if !self.list_numbers.is_empty() {
            let oldest = crate::list::oldest_begun_unsent();
            let (cool, life) = (&mut self.cool_numbers, &mut self.life);
            self.list_numbers.retain_mut(|(n, wait, counted)| {
                if lists_hold(*wait, oldest) {
                    // The submissions made by its release have run, and a
                    // list begun before it is still to be executed: by
                    // those submissions alone it would be given out now.
                    if !*counted {
                        *counted = true;
                        life.numbers_held += 1;
                    }
                    return true;
                }
                // Executed since: behind the submissions made by now.
                cool.push((*n, cooling(), 0));
                false
            });
        }
        let free = &mut self.free;
        let mut reused = 0;
        self.cool_pages.retain(|(copy, at, done)| {
            let cool = done.load(Ordering::Acquire);
            if cool {
                free.push((*copy, *at));
                reused += 1;
            }
            !cool
        });
        self.life.pages_reused += reused;
    }

    /// `page`'s place in its arena is given back: the directory forgets it at
    /// once, and the place is used again after the submissions that may still
    /// read it through the directory have run.
    fn let_go(&mut self, page: u64) {
        let Some(held) = self.pages.remove(&page) else { return };
        let writing = entry_writing(self.entry(page));
        // SAFETY: an entry of the directory, under the mutex.
        unsafe { self.entry(page).write_volatile(0) };
        drop(writing);
        crate::watch::wrote(self.entry(page) as usize, 8);
        self.cool_pages.push((held.copy, held.at, cooling()));
    }

    /// Gives `page` a place, if it has none and the memory is the title's;
    /// whether it has one then.
    fn map(&mut self, page: u64) -> bool {
        if self.copy_of(page).is_some() {
            return true;
        }
        if !self.possible(page) {
            return false;
        }
        let start = page * PAGE;
        if crate::shadow::in_buffer(start, PAGE).is_some() {
            let Some(shadow) = crate::shadow::find(start, PAGE) else {
                return false;
            };
            let fresh = !self.numbers.contains_key(&(Arc::as_ptr(&shadow) as usize));
            // (Taken back when the title releases it; a copy the tables do
            // not hold for a buffer never is.)
            let kind = if crate::shadow::still_held(&shadow) { Kind::Buffer } else { Kind::Window };
            let Some(n) = self.number(shadow.clone(), kind) else {
                return false;
            };
            // Every page the copy holds whole, not only the one asked for.
            // shortcut: a page of a title buffer inside this one that has a
            // copy of its own is given this copy too.
            if fresh {
                let (first, len) = shadow.span();
                let mut at = first.next_multiple_of(PAGE);
                while at + PAGE <= first + len && at / PAGE < u64::from(MEMORY_PAGES) - 1 {
                    let entry = self.entry(at / PAGE);
                    // SAFETY: an entry of the directory.
                    if unsafe { entry.read() } == 0 {
                        close(entry, n, at - first);
                    }
                    at += PAGE;
                }
            }
            // SAFETY: as above.
            if unsafe { self.entry(page).read() } == 0 {
                close(self.entry(page), n, start - shadow.span().0);
            }
            return true;
        }
        // Small title buffers in it: what the builder stores in them comes
        // back, so title memory itself.
        if self.windows < WINDOWS && crate::shadow::small_buffer_in(start, PAGE, BACK) {
            if let Some(shadow) = crate::shadow::by_address(start, PAGE)
                && let Some(n) = self.number(shadow, Kind::Window)
            {
                self.windows += 1;
                fill(self.entry(page), n, 0);
                return true;
            }
            return false;
        }
        if self.pages.len() >= MOST {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(MOST, "title memory by address: no more pages are taken; others read zeros"));
            return false;
        }
        if let Some((copy, at)) = self.free.pop() {
            self.hold(page, at, copy);
            return true;
        }
        if !self.another() {
            return false;
        }
        let Some((copy, at)) = self.free.pop() else {
            return false;
        };
        self.hold(page, at, copy);
        true
    }

    /// Another arena's pages. Nothing is kept of one that could not be made
    /// whole (its memory, its copy, a number).
    fn another(&mut self) -> bool {
        // Refused already this frame (commit critical): not asked again for
        // every dispatch (the run of 2026-11-30 18:41, Series X: 465,972
        // refusals in 140 s, one per builder dispatch, for some ten arenas'
        // worth of need).
        if !self.spell.may_try(self.frame) {
            return false;
        }
        let made = if self.one_side {
            crate::shadow::by_address_own(ARENA).and_then(|s| {
                let at = s.span().0 as usize;
                self.number(s, Kind::Arena).map(|n| (n, at))
            })
        } else {
            // Given back when dropped unpublished: nothing is kept of an
            // arena whose copy or number could not be made.
            crate::upload::reserve_pending(ARENA as usize).and_then(|reservation| {
                let shadow = crate::shadow::by_address(reservation.start() as u64, ARENA)?;
                let n = self.number(shadow, Kind::Arena)?;
                Some((n, reservation.publish()))
            })
        };
        let Some((n, at)) = made else {
            self.life.another_failed += 1;
            if self.spell.refused(self.frame) {
                static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                    tracing::warn!(
                        frame = self.frame,
                        pages = self.pages.len(),
                        arenas = self.arenas.len(),
                        "title memory by address: no arena can be made (the PC's commit is critical): pages structure builds name without a place read 0 and their stores are dropped, so what is built now may be incomplete until the title builds it again"
                    );
                }
            }
            return false;
        };
        if let Some((began, spell)) = self.spell.made() {
            let l = &mut self.life.short;
            l.spells += spell.spells;
            l.frames += spell.frames;
            l.builds += spell.builds;
            l.faults += spell.faults;
            tracing::warn!(
                began,
                frame = self.frame,
                frames_refused = spell.frames,
                builds = spell.builds,
                pages_without_a_copy = spell.faults,
                "title memory by address: arenas made again after a spell without room; the builds of that spell ran with pages missing"
            );
        }
        self.arenas.push((n, at));
        // The lowest first.
        self.free.extend((0..(ARENA / PAGE) as usize).rev().map(|i| (n, at + i * PAGE as usize)));
        true
    }

    /// `page` is held at `at` in the arena that is `copy`.
    fn hold(&mut self, page: u64, at: usize, copy: usize) {
        self.pages.insert(page, Held { at, copy, taken: 0, looked: u64::MAX, born: self.frame, owners: 0, theirs: false });
        fill(self.entry(page), copy, at as u64 - self.copy(copy).span().0);
    }

    /// The packed structure at `address` is gone: the pages it alone had are
    /// given back.
    fn gone(&mut self, address: u64) {
        let Some(packed) = self.packed.remove(&address) else { return };
        for page in address / PAGE..=(address + packed.len - 1) / PAGE {
            let Some(held) = self.pages.get_mut(&page) else { continue };
            held.owners = held.owners.saturating_sub(1);
            if held.owners == 0 && held.theirs {
                self.let_go(page);
            }
        }
        self.stats.gone += 1;
    }

    /// Whether the packed structure at `address` is still in title memory.
    fn there(&self, address: u64) -> bool {
        let mut header = [0u8; 8];
        crate::texture::committed(address as *const u8, 8) && {
            crate::host::copy_mapped(header.as_mut_ptr(), address as *const u8, 8, false);
            self.packed.get(&address).is_some_and(|p| p.header == u64::from_le_bytes(header))
        }
    }

    /// Looks at some of the pages and packed structures again.
    fn look_again(&mut self) {
        for _ in 0..self.pages.len().div_ceil(SWEEP) {
            let Some(page) = self.pages.next_key() else { break };
            let asking = std::time::Instant::now();
            let released = !crate::texture::committed((page * PAGE) as *const u8, PAGE as usize);
            self.stats.micros += asking.elapsed().as_micros() as u64;
            if released {
                // The title released its memory there: what the page held is
                // nobody's any more, and the next use takes it anew.
                self.let_go(page);
                self.life.pages_released += 1;
            } else {
                self.bring(page, page + 1);
            }
        }
        for _ in 0..self.packed.len().div_ceil(SWEEP) {
            let Some(address) = self.packed.next_key() else { break };
            if !self.there(address) {
                self.gone(address);
            }
        }
    }

    /// A dispatch of the builder was given `address` to write: if it is in a
    /// title buffer's copy, stores by address reach that from here on.
    fn opens(&mut self, address: u64) {
        let Some(n) = self.map(address / PAGE).then(|| self.copy_of(address / PAGE)).flatten() else {
            return;
        };
        if self.pages.contains_key(&(address / PAGE)) || !self.open.insert(n) {
            return;
        }
        // (Its pages hold what the CPU writes beside the builder's scratch.)
        self.copy(n).keep_stores();
        let (first, len) = self.copy(n).span();
        tracing::info!(
            start = format_args!("{first:#x}"),
            len,
            "title memory by address: the structure builder may store in a title buffer"
        );
        for page in first.div_ceil(PAGE)..(first + len) / PAGE {
            if self.copy_of(page) == Some(n) {
                fill(self.entry(page), n, page * PAGE - first);
            }
        }
    }

    /// [`Memory::map`] of the pages of `[address, address + len)`, up to the
    /// first that is not the title's, and what the title wrote there since
    /// they were taken goes into the arenas.
    fn ready(&mut self, address: u64, len: u64) {
        let first = address / PAGE;
        let mut end = first;
        while end * PAGE < address + len && self.map(end) {
            end += 1;
        }
        self.bring(first, end);
    }

    /// Takes the pages `[first, end)` that are in arenas from title memory
    /// where it wrote them.
    fn bring(&mut self, first: u64, end: u64) {
        // Once a frame: the builder names the same pages list after list.
        let frame = self.frame;
        if !(first..end).any(|page| self.pages.get(&page).is_some_and(|h| h.looked != frame)) {
            return;
        }
        let started = std::time::Instant::now();
        let answer = crate::watch::writes((first * PAGE) as usize, (end * PAGE) as usize, true);
        for page in first..end {
            let Some(held) = self.pages.get_mut(&page) else {
                continue;
            };
            if held.looked == frame {
                continue;
            }
            held.looked = frame;
            self.stats.looked += 1;
            let wrote = answer
                .as_ref()
                .map(|(_, w)| w.binary_search_by_key(&(page as usize), |w| w.0).map_or(0, |i| w[i].1));
            let now = answer.as_ref().map_or(1, |a| a.0);
            let stale = held.taken == 0 || wrote.is_none_or(|w| w > held.taken);
            if !stale {
                continue;
            }
            let never = std::mem::replace(&mut held.taken, now.max(1)) == 0;
            let (copy, at) = (held.copy, held.at);
            let shadow = self.copy(copy).clone();
            let base = at - shadow.span().0 as usize;
            let mut title = [0u8; PIECE];
            let mut changed = 0;
            for piece in (0..PAGE as usize).step_by(PIECE) {
                let from = (page * PAGE) as usize + piece;
                // (Pages that are not there read as zeros.)
                crate::host::copy_mapped(title.as_mut_ptr(), from as *const u8, PIECE, false);
                // SAFETY: a page of an arena of ours, under the mutex.
                let ours = unsafe { std::slice::from_raw_parts_mut((at + piece) as *mut u8, PIECE) };
                if self.one_side && !never {
                    // Nothing refreshes the CPU side: the runs that changed
                    // go up by name.
                    let runs = merge_runs(&title, ours);
                    changed += runs.iter().map(|r| (r.1 - r.0) / 4).sum::<usize>();
                    for (a, b) in runs {
                        shadow.resend(base + piece + a, base + piece + b);
                    }
                } else {
                    changed += merge(&title, ours, never);
                }
            }
            self.stats.changed += changed as u64 * 4;
            if never {
                shadow.resend(base, base + PAGE as usize);
            }
        }
        self.stats.micros += started.elapsed().as_micros() as u64;
    }

    /// The bytes of a packed structure title memory has at `address` by now,
    /// and its first two dwords.
    fn packed_at(&self, address: u64) -> Option<(u64, u64)> {
        if address & 0xFF != 0 {
            return None;
        }
        let mut header = [0u8; 8];
        crate::host::copy_mapped(header.as_mut_ptr(), address as *const u8, 8, false);
        let header = u64::from_le_bytes(header);
        Some((packed_len(header)?, header))
    }

    /// At the submission of a list whose builder dispatch was given `address`
    /// outside buffers, in the order of its copies: what title memory has
    /// there now goes up. When the dispatch is recorded it may not be there
    /// yet: the title's queue waits for its streaming. (Nothing is asked of
    /// the write watch here: the submission's asking stands.)
    fn land(&mut self, address: u64) {
        let page = address / PAGE;
        if !crate::texture::committed((page * PAGE) as *const u8, PAGE as usize) {
            return;
        }
        let Some((len, header)) = self.packed_at(address) else {
            // Anything else: what came since its page was first taken.
            for page in page..=(address + VIEW - 1) / PAGE {
                if self.pages.get(&page).is_some_and(|h| h.born + YOUNG >= self.frame) {
                    self.take(page, 0, PAGE as usize, false, None);
                }
            }
            return;
        };
        let watched = crate::watch::writes(address as usize, (address + len) as usize, true);
        let checked = watched.as_ref().map_or(0, |(stamp, _)| *stamp);
        if let Some(known) = self.packed.get_mut(&address) {
            let soon = known.frame + AGAIN >= self.frame;
            known.frame = self.frame;
            if known.header != header {
                self.gone(address);
            } else if soon {
                // Rehydration mutates the GPU copy, never this packed CPU input.
                // A new streamed payload can have the same header. Compare its
                // actual bytes when the guest's write watch cannot prove it clean:
                // the watch alone also sees writes to neighbors sharing a page.
                let dirty = watched.as_ref().map(|(_, writes)| writes.iter().any(|(_, stamp)| *stamp > known.checked));
                match packed_replacement(known.payload, known.checked, dirty, || {
                    self.stats.packed_probed += 1;
                    packed_fingerprint(address, len)
                }) {
                    Some(true) => self.stats.packed_replaced += 1,
                    Some(false) => {
                        known.checked = checked;
                        return;
                    }
                    None => {
                        self.stats.packed_unverified += 1;
                        return;
                    }
                }
            }
        }
        let last = (address + len - 1) / PAGE;
        if !self.packed.contains_key(&address) {
            self.packed.insert(address, Packed { frame: self.frame, len, header, payload: None, checked: 0 });
            for page in page..=last {
                let new = self.copy_of(page).is_none();
                if new && !self.place(page) {
                    continue;
                }
                if let Some(held) = self.pages.get_mut(&page) {
                    held.owners += 1;
                    held.theirs |= new;
                }
            }
            self.stats.packed_bytes += len;
        }
        let mapping = crate::watch::changes();
        let mut payload = blake3::Hasher::new();
        let mut complete = true;
        for page in page..=last {
            let from = address.max(page * PAGE) - page * PAGE;
            let to = (address + len).min((page + 1) * PAGE) - page * PAGE;
            complete &= self.take(page, from as usize, to as usize, true, Some(&mut payload));
        }
        if let Some(packed) = self.packed.get_mut(&address) {
            packed.payload = (complete && mapping.is_multiple_of(2) && crate::watch::changes() == mapping)
                .then(|| payload.finalize());
            packed.checked = checked;
        }
        self.stats.packed += 1;
    }

    /// A place in an arena for a page of committed title memory, at a
    /// submission: only one there is already (the list brings up the arenas
    /// it knew when it was recorded).
    fn place(&mut self, page: u64) -> bool {
        if page < 0x1_0000
            || page >= u64::from(MEMORY_PAGES) - 1
            || !crate::texture::committed((page * PAGE) as *const u8, PAGE as usize)
            || crate::shadow::in_buffer(page * PAGE, PAGE).is_some()
        {
            return false;
        }
        let Some((copy, at)) = self.free.pop() else {
            return false;
        };
        self.hold(page, at, copy);
        crate::watch::wrote(self.entry(page) as usize, 8);
        self.take(page, 0, PAGE as usize, true, None);
        true
    }

    /// Bytes `from..to` of `page` from title memory into its arena's page, at
    /// a submission; `whole`: sent whether they differ from those last taken
    /// or not.
    fn take(&mut self, page: u64, from: usize, to: usize, whole: bool, mut payload: Option<&mut blake3::Hasher>) -> bool {
        let Some(held) = self.pages.get(&page) else { return false };
        let shadow = self.copy(held.copy);
        let base = held.at - shadow.span().0 as usize;
        let mut title = [0u8; PIECE];
        let mut at = from;
        let mut complete = true;
        while at < to {
            let n = (PIECE - at % PIECE).min(to - at);
            let source = page as usize * PAGE as usize + at;
            if let Some(hash) = payload.as_deref_mut()
                && read_packed_bytes(source, &mut title[..n])
            {
                hash.update(&title[..n]);
            } else {
                // Preserve the ordinary submission path for unmapped pieces,
                // but never give the synthesized zeros a valid fingerprint.
                complete = false;
                crate::host::copy_mapped(title.as_mut_ptr(), source as *const u8, n, false);
            }
            // SAFETY: a page of an arena of ours, under the mutex.
            let ours = unsafe { std::slice::from_raw_parts_mut((held.at + at) as *mut u8, n) };
            if self.one_side {
                // Only the dwords that changed: the card's side holds the
                // builder's stores beside them (a whole range goes up below).
                for (a, b) in merge_runs(&title[..n], ours) {
                    if !whole {
                        shadow.resend(base + at + a, base + at + b);
                    }
                }
            } else if *ours != title[..n] {
                // (`VICTORY_TAKE_ONCE`: an arena's page is watched memory
                // with copies over it; marked before, stamped after.)
                let writing = crate::take_once::writing(crate::writes::Writer::Other, held.at + at, n);
                ours.copy_from_slice(&title[..n]);
                drop(writing);
                crate::watch::wrote(held.at + at, n);
            }
            at += n;
        }
        if whole {
            shadow.resend(base + from, base + to);
        }
        complete
    }

    /// The pages shaders found empty since the last frame.
    fn take_faults(&mut self) {
        let mut pages = std::mem::take(&mut self.fault_pages);
        for i in 1..MEMORY_FAULTS as usize {
            // SAFETY: inside the faults' mapping; the GPU may be writing,
            // a number missed now is written again next frame.
            let at = unsafe { self.faults.1.add(i) };
            // SAFETY: as above.
            let page = unsafe { at.read_volatile() };
            if page != 0 {
                pages.push(u64::from(page));
                // SAFETY: as above.
                unsafe { at.write_volatile(0) };
            }
        }
        if pages.is_empty() {
            self.fault_pages = pages;
            return;
        }
        let reported = pages.len();
        let unique = order_fault_reports(&mut pages);
        let mut made = 0;
        for &page in &pages {
            if made < FAULTS && self.faulted < FAULTS_ALL && self.copy_of(page).is_none() && self.map(page) {
                made += 1;
                self.faulted += 1;
                self.bring(page, page + 1);
            }
        }
        self.stats.faults += reported as u64;
        if self.spell.short() {
            self.spell.now.faults += reported as u64;
        }
        self.stats.unique_fault_pages += unique as u64;
        // Each is an access that read 0 or was dropped.
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let said = SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if said < 40 || said.is_multiple_of(100) {
            let some: Vec<String> = pages
                .iter()
                .step_by(pages.len().div_ceil(12))
                .map(|&p| format!("{:#x}", p * PAGE))
                .collect();
            tracing::warn!(
                frame = self.frame,
                pages = reported,
                unique_pages = unique,
                made,
                held = self.pages.len(),
                ?some,
                "title memory by address: shaders touched pages that had no copy (those accesses read 0 or were dropped); those that are the title's are there now"
            );
        }
        pages.clear();
        self.fault_pages = pages;
    }

    /// The structures named in a list's upload memory around `address`
    /// (instances of a top-level build: a structure's address is their last
    /// 8 bytes): the first page of each.
    fn named_in_upload(&mut self, address: u64) {
        let Some((from, len)) = crate::upload::block(address as usize) else {
            return;
        };
        // SAFETY: the block is handed out and stays mapped; the title wrote
        // it before it recorded the dispatch.
        let words = unsafe { std::slice::from_raw_parts(from as *const u64, len / 8) };
        let mut seen = std::collections::HashSet::new();
        for &word in words {
            if word & 0xFF == 0 && (1 << 32..1 << 37).contains(&word) && seen.insert(word / PAGE) && self.map(word / PAGE) {
                let page = word / PAGE;
                self.bring(page, page + 1);
            }
        }
    }

    /// A small title buffer whose results come back, if its pages are
    /// windows of title memory itself (or a copy of the buffer's own).
    fn small(&mut self, list: &HostList, start: u64, len: u64) {
        let mut at = start;
        while at < start + len {
            let page = at / PAGE;
            let n = ((page + 1) * PAGE).min(start + len) - at;
            self.map(page);
            if let Some(k) = self.copy_of(page)
                && !self.pages.contains_key(&page)
            {
                self.copy(k).refresh(list, at, n);
                self.copy(k).gpu_writes(list, at, n);
                self.stats.back += 1;
            }
            at += n;
        }
    }

    /// Every copy is brought up to date when `list` is submitted, after what
    /// it deferred so far (once until a copy of the title's intervenes).
    fn bring_up(&self, list: &HostList) {
        let (start, len) = self.directory.1.span();
        self.directory.1.refresh(list, start, len);
        for (shadow, &kind) in self.copies.iter().zip(&self.kinds) {
            // (An arena with one CPU side has no title memory to take.)
            if let Some(shadow) = shadow
                && !(kind == Kind::Arena && self.one_side)
            {
                let (start, len) = shadow.span();
                shadow.refresh(list, start, len);
            }
        }
    }

    /// Every ten seconds or so, what was used.
    fn report(&mut self) {
        let now = std::time::Instant::now();
        let (since, frame) = *self.stats.from.get_or_insert((now, self.frame));
        if now.duration_since(since).as_secs_f64() < 10.0 {
            return;
        }
        let frames = self.frame.wrapping_sub(frame).max(1) as f64;
        let s = std::mem::take(&mut self.stats);
        // The arenas' memory at console addresses: none with one CPU side
        // (`VICTORY_ARENA_ONE_SIDE`), whose CPU side is counted with the
        // card copies' staging instead.
        let arena_backing_mib = if self.one_side { 0 } else { (self.arenas.len() as u64 * ARENA) >> 20 };
        let arena_cpu_side_mib = (self.arenas.len() as u64 * ARENA) >> 20;
        let directory_backing_mib = (u64::from(MEMORY_PAGES) * 8) >> 20;
        tracing::info!(
            arena_backing_mib,
            arena_cpu_side_mib,
            directory_backing_mib,
            packed_replaced = s.packed_replaced,
            packed_probed = s.packed_probed,
            packed_unverified = s.packed_unverified,
            unique_fault_pages = s.unique_fault_pages,
            "title memory by address: {} pages ({} MB) in {} arenas, {} copies in all; per frame {:.0} dispatches that read, {:.0} that build, \
             {:.1} pages that had no copy, {:.1} pages turned down, {:.1} results brought back; {:.0} pages looked at, {:.1} KB changed, \
             {:.1} packed structures ({} there), {:.2} ms; {} windows; since the last line {} KB of packed structures came and {} of them went, \
             and pages for constants {}, views written {}, others {}, upload memory {}, faults in all {}; \
             numbers {} of {} given ({} spare, {} cooling, {} given again; waiting for lists begun before their release {} now, {} did since the start, {} of them past their submissions, {} given out regardless for want of numbers (one at a time, the longest waiting), VICTORY_NUMBERS_WAIT_LISTS {}), copies of released title buffers taken back {}, \
             free places {} ({} cooling, {} used again), pages of released title memory let go {}, arenas not made {} (tries, one a frame while refused; \
             {} spells without room, {} frames, {} builds ran in them, {} pages without a copy then), one CPU side {}",
            self.pages.len(),
            (self.pages.len() as u64 * PAGE) >> 20,
            self.arenas.len(),
            self.copies.iter().filter(|c| c.is_some()).count(),
            s.uses[0] as f64 / frames,
            s.uses[1] as f64 / frames,
            s.faults as f64 / frames,
            s.unknown as f64 / frames,
            s.back as f64 / frames,
            s.looked as f64 / frames,
            s.changed as f64 / 1024.0 / frames,
            s.packed as f64 / frames,
            self.packed.len(),
            s.micros as f64 / 1000.0 / frames,
            self.windows,
            s.packed_bytes >> 10,
            s.gone,
            s.came[0],
            s.came[1],
            s.came[2],
            s.came[3],
            self.faulted,
            self.copies.iter().filter(|c| c.is_some()).count(),
            COPIES,
            self.spare.len(),
            self.cool_numbers.len(),
            self.life.numbers_reused,
            self.list_numbers.len(),
            self.life.numbers_waited,
            self.life.numbers_held,
            self.life.numbers_forced,
            if crate::list::numbers_wait_lists() { "on" } else { "off" },
            self.life.copies_back,
            self.free.len(),
            self.cool_pages.len(),
            self.life.pages_reused,
            self.life.pages_released,
            self.life.another_failed,
            self.life.short.spells + self.spell.now.spells,
            self.life.short.frames + self.spell.now.frames,
            self.life.short.builds + self.spell.now.builds,
            self.life.short.faults + self.spell.now.faults,
            self.one_side
        );
        self.stats.from = Some((now, self.frame));
    }
}

/// A list with this key ([`HostList::used`]) asks the builder for sizes.
const SIZES: usize = usize::MAX - (9 << 33);

/// Whether a submission that asks for the sizes of structures is waited for,
/// and landed, before the title goes on (`VICTORY_BVH_SIZES_WAIT=1`; off).
///
/// Off: it does not help. In run light-15, with it, 33 of 154 copies had the
/// slot's old size still (all of them recorded one frame after the size was
/// asked for) against 53 of 230 in light-11, 48 of 275 dynamic structures
/// were good, and the title asks in every frame, so every frame waits (109 ms
/// against 90). The title reads the slot before our submission of the asking
/// list is through, or reads it for another purpose; not known.
///
/// The title asks for a new structure's compacted size (a program of one
/// thread stores it into a small buffer), reads it a frame or two later
/// without looking whether it is there, takes memory of that size and copies
/// the structure into it. With submissions that land up to two frames late it
/// read what the slot held before, some other structure's size, and the copy
/// wrote over its neighbours: of 230 such copies of run light-11, 99 were
/// asked for two frames earlier and landed in that frame, none of those with
/// the right size.
fn sizes_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_SIZES_WAIT").is_some_and(|v| v == "1"))
}

/// Whether a dispatch of the builder is its program of a structure's size:
/// one thread, the structure's address and what to store (1: the compacted
/// size) as constants, a small title buffer to store into.
fn asks_size(written: &[u64], constants: &[u32], threads: Option<[u32; 3]>) -> bool {
    threads == Some([1, 1, 1])
        && matches!(*constants, [_, hi, 1..=3, ..] if (1..0x20).contains(&hi))
        && written.first().is_some_and(|&at| crate::shadow::in_buffer(at, 1).is_some_and(|b| b.1 <= BACK))
}

/// Title memory the card writes and that comes back when the submission
/// that writes it has landed ([`Recent`]): the slots the builder's program of
/// a size stores into, and the destinations of copies out of them done once
/// their list has run ([`size_copy_late`]), so that a copy out of one of those
/// is done late too, after it.
static RECENT: Mutex<Recent> = Mutex::new(Recent::new());

/// One result: where it ends, the submission that sent its list (none
/// yet), and the frame it was noted in.
struct Pending {
    end: u64,
    submission: Arc<AtomicU64>,
    frame: u64,
}

#[derive(Default)]
struct RecordedResults {
    /// Shared by every write of one recording. Zero means unsent.
    /// The Recent lock serializes access to the marker.
    submission: Arc<AtomicU64>,
    keys: Vec<(u64, u64)>,
}

/// The results whose submission has not landed, by start and the order they
/// were noted in (each write kept: two of one place may differ in length and
/// in the submission that lands them). A result goes when the submission
/// that sent its list has landed ([`Recent::prune`], against the host's
/// finished count): what title memory holds there is the card's from then
/// on. One whose list is reset unsent goes then ([`Recent::reset`]: it never
/// lands); [`NEVER_SENT_FRAMES`] is only a backstop, said when it acts.
/// Nothing is dropped for room; past [`RECENT_SAID`] that is said once.
struct Recent {
    map: std::collections::BTreeMap<(u64, u64), Pending>,
    /// Each unfinished recording owns its reset keys and submission
    /// marker. Submission drops the keys and stamps the shared marker once.
    unsent: std::collections::BTreeMap<usize, RecordedResults>,
    next: u64,
    /// The longest result kept, so that a look from below finds every one
    /// that reaches in, however many shorter ones start between.
    longest: u64,
    said: bool,
}

/// Frames a result whose list was neither sent nor reset is kept (a backstop:
/// a list is reset whether it ran or not).
const NEVER_SENT_FRAMES: u64 = 3600;
/// Results kept past which the log says so (once).
const RECENT_SAID: usize = 1 << 16;

impl Recent {
    const fn new() -> Recent {
        Recent {
            map: std::collections::BTreeMap::new(),
            unsent: std::collections::BTreeMap::new(),
            next: 0,
            longest: 0,
            said: false,
        }
    }

    fn note(&mut self, at: u64, len: u64, list: usize, frame: u64) {
        let len = len.max(1);
        self.longest = self.longest.max(len);
        self.next += 1;
        let key = (at, self.next);
        let recording = self.unsent.entry(list).or_default();
        recording.keys.push(key);
        self.map.insert(key, Pending { end: at.saturating_add(len), submission: Arc::clone(&recording.submission), frame });
        if self.map.len() > RECENT_SAID && !self.said {
            self.said = true;
            tracing::warn!(kept = self.map.len(), "results of the card not landed yet: many kept (none dropped)");
        }
    }

    /// The lists at these addresses were sent as submission `number`.
    fn sent(&mut self, lists: impl IntoIterator<Item = usize>, number: u64) {
        debug_assert_ne!(number, 0);
        for list in lists {
            if let Some(recording) = self.unsent.remove(&list) {
                recording.submission.store(number, Ordering::Relaxed);
            }
        }
    }

    fn live(submission: u64, finished: u64) -> bool {
        submission == 0 || submission > finished
    }

    /// Whether `[from, end)` touches a result not landed by `finished`.
    fn touches(&self, from: u64, end: u64, finished: u64) -> bool {
        self.map.range((from.saturating_sub(self.longest), 0)..(end, 0))
            .any(|(_, p)| p.end > from && Self::live(p.submission.load(Ordering::Relaxed), finished))
    }

    /// The list at this address is reset: what it noted and never sent will
    /// not land.
    fn reset(&mut self, list: usize) {
        let Some(recording) = self.unsent.remove(&list) else { return };
        // Dense recordings are cheaper to remove in one pass than with a
        // tree lookup per result. The marker identifies this recording
        // even when an older submission used the same list address.
        if recording.keys.len() > self.map.len() / 4 {
            self.map.retain(|_, pending| !Arc::ptr_eq(&pending.submission, &recording.submission));
        } else {
            for key in recording.keys {
                self.map.remove(&key);
            }
        }
    }

    /// The landed ones go, and (a backstop) unsent ones far older than any
    /// list lives; how many of those.
    fn prune(&mut self, finished: u64, frame: u64) -> usize {
        let mut stale = 0;
        let mut longest = 0;
        self.map.retain(|&(start, _), p| {
            let submission = p.submission.load(Ordering::Relaxed);
            let old = submission == 0 && p.frame + NEVER_SENT_FRAMES < frame;
            stale += usize::from(old);
            let keep = Self::live(submission, finished) && !old;
            if keep {
                longest = longest.max(p.end - start);
            }
            keep
        });
        self.longest = longest;
        // The lifetime backstop rarely expires a live recording. Its keys
        // still need removing even when their list also has recent results.
        if stale != 0 {
            self.unsent.retain(|_, recording| {
                recording.keys.retain(|key| self.map.contains_key(key));
                !recording.keys.is_empty()
            });
        }
        stale
    }
}

fn recent_mut() -> std::sync::MutexGuard<'static, Recent> {
    RECENT.lock().unwrap_or_else(|e| e.into_inner())
}

/// `[at, at + len)` is written by the card by `list`, recorded in `frame`.
pub(crate) fn result_written(at: u64, len: u64, list: &HostList, frame: u64) {
    recent_mut().note(at, len, std::ptr::from_ref(list) as usize, frame);
}

/// The lists of submission `number` are sent (`Host::submit`).
pub(crate) fn results_sent(lists: &[&HostList], number: u64) {
    let mut recent = recent_mut();
    if recent.unsent.is_empty() {
        return;
    }
    recent.sent(lists.iter().map(|l| std::ptr::from_ref(*l) as usize), number);
}

/// Whether `[from, from + len)` touches a result of the card's that has not
/// landed ([`Recent`]).
pub(crate) fn recent_result(from: usize, len: usize) -> bool {
    let (from, end) = (from as u64, (from as u64).saturating_add(len.max(1) as u64));
    recent_mut().touches(from, end, crate::host::landed_through())
}

/// At each frame: the results landed since go.
fn results_prune(frame: u64) {
    let stale = recent_mut().prune(crate::host::landed_through(), frame);
    if stale > 0 {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(stale, frame, "results of the card never sent nor reset after a minute: forgotten (a list kept unsent?)");
        }
    }
}

/// `list` is reset ([`HostList::reset`]): its unsent results never land.
pub(crate) fn results_list_reset(list: &HostList) {
    let mut recent = recent_mut();
    if !recent.unsent.is_empty() {
        recent.reset(std::ptr::from_ref(list) as usize);
    }
}

/// `VICTORY_SIZE_COPY_LATE=1` (off by default; A/B-able): a copy the title
/// records out of a result of the card's not landed yet ([`recent_result`]:
/// a slot the builder's program of a compacted size stores into, or what
/// such a copy puts), that is not done on the card at its place and whose
/// destination has no host copy, is done once its list has run, in order
/// with the list's bottom-of-pipe writes and before its fences are set,
/// instead of by the CPU at submission. On the console such a copy runs on
/// the GPU after the program that stores the size; at submission the CPU
/// read the slot before that program ran, the title made the compacted
/// structure the room of the slot's earlier value, and the copy overran the
/// next structure. Run of 2026-11-30 16:57, A/B by the minute: with it off
/// 9,646 such copies read early and 148 copies were given too little room;
/// with it on, none of either (the 2 lines in an "on" minute were 7 ms
/// into it, of copies recorded before).
pub(crate) fn size_copy_late() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_SIZE_COPY_LATE") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SIZE_COPY_LATE").is_some_and(|v| v == "1"))
}

/// Whether one of `lists` asks for sizes.
pub(crate) fn asked_sizes<'a>(lists: impl Iterator<Item = &'a HostList>) -> bool {
    let mut lists = lists;
    let asked = sizes_wait() && lists.any(|l| l.used(SIZES));
    if asked {
        static TIMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = TIMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n.is_power_of_two() || n.is_multiple_of(100) {
            tracing::info!(n, frame = crate::frame::current(), "submissions that ask for structures' sizes, waited for");
        }
    }
    asked
}

/// [`fill`] of a page stores by address do not reach.
fn close(entry: *mut u32, n: usize, offset: u64) {
    fill(entry, n | MEMORY_READ_ONLY as usize, offset);
}

/// The offset first: a shader that sees the number sees it too.
fn fill(entry: *mut u32, n: usize, offset: u64) {
    let _writing = entry_writing(entry);
    // SAFETY: an entry of the directory, under the mutex.
    unsafe {
        entry.add(1).write_volatile(offset as u32);
        entry.write_volatile(n as u32 + 1);
    }
}

/// `VICTORY_TAKE_ONCE`: a write into the directory's `entry` (two dwords)
/// is under way until this is dropped (`crate::take_once::writing`): the
/// directory is memory a host copy may lie over, as the watch is told.
fn entry_writing(entry: *mut u32) -> crate::take_once::Writing {
    crate::take_once::writing(crate::writes::Writer::Other, entry as usize, 8)
}

/// The bytes of a packed structure whose first two dwords these are: the
/// version (6) with the marks of a bottom level and of one that is packed,
/// and its size unpacked in 64-byte nodes.
fn packed_len(header: u64) -> Option<u64> {
    let (version, nodes) = (header as u32, header >> 32);
    let marks = version >> 16;
    // The header counts its nodes of 64 bytes without the last one: the
    // builder's own program of a structure's size stores one more.
    let len = (nodes + 1) * 64;
    (version & 0xFFFF == 6 && marks & 0x8100 == 0x8100 && nodes > 0 && len <= PACKED).then_some(len)
}

/// A clean guest watch needs no payload read. An unknown watch still permits
/// an exact byte check. A partial CPU copy cannot establish a new generation.
fn packed_replacement(
    previous: Option<blake3::Hash>,
    checked: u64,
    dirty: Option<bool>,
    read: impl FnOnce() -> Option<blake3::Hash>,
) -> Option<bool> {
    let previous = previous?;
    if checked != 0 && dirty == Some(false) {
        return Some(false);
    }
    read().map(|next| next != previous)
}

/// Read exactly the CPU bytes before comparing a same-header replacement.
/// A temporary hole must not masquerade as newly streamed zeros.
fn read_packed_bytes(address: usize, bytes: &mut [u8]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    if crate::safecopy::on() {
        // SAFETY: the destination is exclusively borrowed here. The safe
        // copy exit handles an unreadable title page.
        return unsafe { crate::safecopy::copy(bytes.as_mut_ptr(), address as *const u8, bytes.len()) };
    }
    let mut done = 0;
    // SAFETY: Windows checks the source range; `bytes` is a writable slice.
    (unsafe { ReadProcessMemory(GetCurrentProcess(), address as *const _, bytes.as_mut_ptr().cast(), bytes.len(), &mut done) != 0 })
        && done == bytes.len()
}

fn packed_fingerprint(address: u64, len: u64) -> Option<blake3::Hash> {
    let mapping = crate::watch::changes();
    if !mapping.is_multiple_of(2) {
        return None;
    }
    let mut hash = blake3::Hasher::new();
    let mut bytes = [0u8; PAGE as usize];
    let mut offset = 0;
    while offset < len {
        let count = (len - offset).min(PAGE) as usize;
        if !read_packed_bytes((address + offset) as usize, &mut bytes[..count]) {
            return None;
        }
        hash.update(&bytes[..count]);
        offset += count as u64;
    }
    (crate::watch::changes() == mapping).then(|| hash.finalize())
}

/// Puts what `title` holds into `ours` (what was last taken): the dwords that
/// differ. How many.
fn merge(title: &[u8; PIECE], ours: &mut [u8], never: bool) -> usize {
    if never {
        ours.copy_from_slice(title);
        return PIECE / 4;
    }
    if ours == title {
        return 0;
    }
    let mut changed = 0;
    for (t, o) in title.chunks_exact(4).zip(ours.chunks_exact_mut(4)) {
        if t != o {
            o.copy_from_slice(t);
            changed += 1;
        }
    }
    changed
}

/// [`merge`] that names what changed: the byte runs of `ours` whose dwords
/// took new values (a last part shorter than a dword counts as one), runs
/// joined only where they touch. Exactly those may go up: the card's side
/// holds what the builder stored beside them, which the CPU's side does not
/// have.
fn merge_runs(title: &[u8], ours: &mut [u8]) -> Vec<(usize, usize)> {
    debug_assert_eq!(title.len(), ours.len());
    let mut runs: Vec<(usize, usize)> = Vec::new();
    if *ours == *title {
        return runs;
    }
    for (i, (t, o)) in title.chunks(4).zip(ours.chunks_mut(4)).enumerate() {
        if t != o {
            o.copy_from_slice(t);
            let (at, end) = (i * 4, i * 4 + t.len());
            match runs.last_mut() {
                Some(last) if last.1 == at => last.1 = end,
                _ => runs.push((at, end)),
            }
        }
    }
    runs
}

/// Before a draw whose shader reads title memory by address: what its
/// root arguments name is made ready (`addresses`: its root views, of them
/// `written` those it writes; `constants`: its root constants, see the
/// module), every numbered copy
/// has its view in `heap`'s run and is brought up to date when `list` is
/// submitted. None if the host cannot hold it; the draw is then dropped.
pub(crate) fn ready(
    list: &HostList,
    heap: &HostHeap,
    addresses: &[u64],
    written: &[u64],
    constants: &[u32],
    use_: Use,
    threads: Option<[u32; 3]>,
) -> Option<Ready> {
    let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Memory::new();
    }
    let m = guard.as_mut()?;
    let frame = crate::frame::current();
    if m.frame != frame {
        m.frame = frame;
        m.refused.clear();
        m.tend();
        m.take_faults();
        results_prune(frame);
        m.look_again();
        m.report();
        #[cfg(feature = "diagnostics")]
        trace::look(frame);
    }
    #[cfg(feature = "diagnostics")]
    if use_ != Use::Reads {
        trace::dispatch(frame, list, addresses, written, constants, threads);
    }
    let builds = use_ != Use::Reads;
    if builds && asks_size(written, constants, threads) {
        if sizes_wait() {
            list.first_use(SIZES);
        }
        // The size lands with the flight that runs it: a copy out of the
        // slot waits for it ([`size_copy_late`]).
        if let Some(&slot) = written.first() {
            result_written(slot, 8, list, frame);
        }
    }
    while builds && m.free.len() < SPARE && m.pages.len() + m.free.len() < MOST && m.another() {}
    m.stats.uses[usize::from(builds)] += 1;
    if builds && m.spell.short() {
        m.spell.now.builds += 1;
    }
    // Once per list and page named: the builder dispatches hundreds of times
    // a frame with the same arguments.
    const READ: usize = usize::MAX - 0x6d;
    let named = |kind: usize, at: u64| list.first_use(usize::MAX - (kind << 26) - (at / PAGE) as usize);
    // A title address in two constants (low dword, then bits 32 to 39), or
    // in one in 256-byte units (the builder's alone). A constant that only
    // looks like one names memory nothing reads; one that is not the title's
    // memory is refused.
    let held = |m: &Memory| m.pages.len() as u64;
    let before = held(m);
    for (i, &c) in constants.iter().enumerate() {
        if let Some(&high) = constants.get(i + 1)
            && (1..=0x1F).contains(&high)
            && c >= 0x1_0000
        {
            let at = u64::from(c) | u64::from(high) << 32;
            if named(1, at) {
                m.ready(at, 1);
            }
        }
        if builds && (0x0100_0000..0x2000_0000).contains(&c) {
            let at = u64::from(c) << 8;
            if named(1, at) {
                m.ready(at, 1);
            }
        }
    }
    let mut came = [held(m) - before, 0, 0, 0];
    for &at in addresses.iter().filter(|&&a| a >= 1 << 32) {
        // (Several structures to a page.)
        let mut packed = false;
        if builds
            && list.first_use(usize::MAX - (3 << 33) - (at >> 8) as usize)
            && crate::shadow::in_buffer(at, 1).is_none()
            && m.possible(at / PAGE)
        {
            // What it needs, as far as it is known now; the rest when the
            // list is submitted ([`Memory::land`]).
            if let Some((len, _)) = m.packed_at(at) {
                packed = true;
                for page in at / PAGE..=(at + len - 1) / PAGE {
                    let new = m.copy_of(page).is_none();
                    if m.map(page)
                        && new
                        && let Some(held) = m.pages.get_mut(&page)
                    {
                        held.theirs = true;
                    }
                }
                m.bring(at / PAGE, (at + len - 1) / PAGE + 1);
            }
            list.defer_host(move || {
                if let Some(m) = MEMORY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    m.land(at);
                }
            });
            m.bring_up(list);
        }
        if builds && written.contains(&at) && list.first_use(usize::MAX - (4 << 33) - (at >> 2 & 0x7FFF_FFFF) as usize) {
            if let Some((start, len)) = crate::shadow::in_buffer(at, 1)
                && len <= BACK
                && use_ == (Use::Builds { back: true })
                && list.first_use(usize::MAX - (5 << 33) - (start >> 2 & 0x7FFF_FFFF) as usize)
            {
                m.small(list, start, len);
            }
            m.opens(at);
            if !packed && crate::shadow::in_buffer(at, 1).is_none() {
                #[cfg(feature = "diagnostics")]
                {
                    let built = m.dump.built.entry(at).or_insert((frame, frame, 0));
                    (built.1, built.2) = (frame, built.2 + 1);
                }
                let before = held(m);
                m.ready(at, BUILT);
                came[1] += held(m).saturating_sub(before);
            }
        }
        if packed || !named(2, at) {
            continue;
        }
        let before = held(m);
        match crate::shadow::in_buffer(at, 1) {
            Some(_) => {
                m.ready(at, 1);
                m.named_in_upload(at);
                came[3] += held(m).saturating_sub(before);
            }
            None => {
                m.ready(at, if builds { VIEW } else { PAGE });
                came[2] += held(m).saturating_sub(before);
            }
        }
    }
    for (sum, n) in m.stats.came.iter_mut().zip(came) {
        *sum += n;
    }
    if !m.heaps.contains_key(&heap.id) {
        // Held for the heap's life: not given back with a list's slots.
        let base = heap.dynamic(COPIES + 1)?;
        // Every slot of the run: a number shows no view of another kind.
        for n in 0..=COPIES {
            heap.null_raw_uav_at(base + n);
        }
        m.heaps.insert(heap.id, Run { base, written: Vec::new(), epoch: u64::MAX });
    }
    let base = {
        let Memory { heaps, copies, gens, epoch, .. } = &mut *m;
        let run = heaps.get_mut(&heap.id)?;
        if run.epoch != *epoch {
            // A number given out or taken back since: the slots that show
            // another copy than theirs are written again. A number taken
            // back keeps its old view until it is given out again (lists
            // in the air may read it); it is given out only after they ran.
            run.written.resize(copies.len(), 0);
            for (n, (shadow, &generation)) in copies.iter().zip(gens.iter()).enumerate() {
                if let Some(shadow) = shadow
                    && run.written[n] != generation
                {
                    heap.raw_uav_at(run.base + 1 + n as u32, &shadow.buffer, 0, shadow.span().1);
                    run.written[n] = generation;
                }
            }
            run.epoch = *epoch;
        }
        run.base
    };
    // Every copy by every list that has come to by-address memory, whoever
    // numbered it: an arena another list made while this one was being
    // recorded was brought up to date by that list's submission alone, which
    // may run after this one's (structures unpacked from zeros, and then
    // written over by the arena's first upload: in frames that stream much in
    // half of them, run light-8).
    let first_read = list.first_use(READ);
    if list.first_use(usize::MAX - (6 << 33) - (m.epoch & 0xFFFF_FFFF) as usize) {
        m.bring_up(list);
    }
    if first_read {
        list.keep(&m.faults.0);
        #[cfg(feature = "diagnostics")]
        m.dump(list, addresses);
    }
    #[cfg(feature = "diagnostics")]
    if use_ == Use::Reads {
        m.dump.walked(addresses);
    }
    let directory = &m.directory.1;
    Some(Ready {
        directory: directory.gpu(directory.span().0),
        faults: m.faults.2,
        base,
    })
}

/// `VICTORY_BVH_TRACE=1`: the sizes the builder is asked for (its program of
/// one thread that stores a structure's compacted size) and when title memory
/// has them, and the copies to a place of that size.
///
/// Each ask is followed through: the list it is recorded in carries a key of
/// its own ([`trace::key`]), so the submission that sends it is known
/// ([`trace_sent`], the flight's number), then when that flight landed
/// ([`trace_landed`]: what its shaders wrote is in title memory and the title
/// is told), what the slot held then (the size the ask **published**), and
/// when title memory's slot changed.
///
/// Each compaction copy is judged by the **room the title made for it**: the
/// distance from its destination to the next copy's of the same list in the
/// same frame (the title places a batch's copies one after another, each
/// rounded up to 256 bytes; run of 2026-11-30 15:58). Room smaller than the
/// published size is a copy that writes into the next one's place, and both
/// were placed by one list in one frame, so both are live: genuine. The room
/// is also compared with what the slot held before the size landed (the
/// ring's earlier value): equal means the title read the slot before our
/// landing. A copy whose source was written by the builder again after its
/// ask (a later build of that address) is not judged by that ask.
///
/// Copies that reach into an earlier batch's extent are counted apart: the
/// title may have given that place back (a structure's lifetime is not seen
/// here), so they are not called corruption.
///
/// `=1` logs the anomalies (with the call capture's history of the source,
/// `VICTORY_BVH_CALL_CAPTURE=2`) and every ten seconds a line of sums ("bvh
/// sizes"); `=2` every ask, landing and copy as well. With a timeline
/// (`VICTORY_TIMELINE`) the asks, landings and copies are marked in it, to
/// see what the title waited for before it read a slot.
#[cfg(feature = "diagnostics")]
mod trace {
    use super::*;
    use std::collections::VecDeque;

    /// Keys of the asks in their lists ([`HostList::first_use`]).
    const KEYS: usize = usize::MAX - (10 << 33);
    /// Keys of the title's copies of a slot in their lists.
    const COPY_KEYS: usize = usize::MAX - (11 << 33);
    /// The title's copies of slots kept, at most.
    const SLOT_COPIES: usize = 1024;
    /// Asks and copies kept to be judged, at most.
    const KEPT: usize = 8192;
    /// Frames after which an ask whose slot never changed is judged as is.
    const LATE: u64 = 60;
    /// Frames a copy's extent is compared with later batches' copies.
    const EXTENT_FRAMES: u64 = 4;
    /// The biggest size taken for one (larger: not a size).
    const EXTENT_MOST: u64 = 256 << 20;
    /// Destinations further apart than this are not one place after another.
    const ROOM_MOST: u64 = 64 << 20;
    /// Lines at most (anomalies, and with `=2` the rest).
    const LINES: u32 = 20_000;
    /// Structures whose last builder write is remembered, at most.
    const WRITES_KEPT: usize = 1 << 16;

    pub(super) fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_TRACE").is_some_and(|v| v == "1" || v == "2"))
    }

    /// `=2`: every ask, landing and copy logged.
    fn verbose() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_TRACE").is_some_and(|v| v == "2"))
    }

    fn value(at: u64) -> u64 {
        let mut b = [0u8; 8];
        crate::host::copy_mapped(b.as_mut_ptr(), at as *const u8, 8, false);
        u64::from_le_bytes(b)
    }

    /// A multiple of 256 at least `v`: how the title rounds a copy's room.
    fn rounded(v: u64) -> u64 {
        v.saturating_add(0xFF) & !0xFF
    }

    /// The call capture's history of `structure`, if it runs.
    fn history(structure: u64) -> String {
        BVH_HISTORY.get().map_or_else(String::new, |h| format!("; calls of {structure:#x}: {}", h(structure)))
    }

    /// A mark in the timeline, if one is recorded.
    fn mark(name: &'static str, at: u64, value: u64) {
        #[cfg(windows)]
        crate::timeline::told(name, at as usize, value);
        #[cfg(not(windows))]
        let _ = (name, at, value);
    }

    /// The key of ask `id` in its list.
    pub(super) fn key(id: u64) -> usize {
        KEYS - (id & 0xFF_FFFF) as usize
    }

    fn copy_key(id: u64) -> usize {
        COPY_KEYS - (id & 0xFF_FFFF) as usize
    }

    /// A copy of title memory the title recorded whose source holds the
    /// slot of an ask that had not landed: a copy of the size to where the
    /// title reads it, perhaps (a read-back buffer).
    struct SlotCopy {
        id: u64,
        frame: u64,
        to: u64,
        from: u64,
        ask: u64,
        /// On the card at its place in the list (after the ask, if the ask
        /// is earlier in the queue), or by the CPU at submission.
        placed: bool,
        /// By the CPU once its list has run (`VICTORY_SIZE_COPY_LATE`).
        late: bool,
    }

    #[derive(Clone, Copy)]
    struct Ask {
        id: u64,
        frame: u64,
        /// Where the size goes, the structure, what title memory had.
        at: u64,
        structure: u64,
        was: u64,
        /// The builder dispatches seen before it ([`Trace::dispatches`]).
        seq: u64,
        /// The flight that sent it and the frame; the frame it landed in.
        sent: Option<(u64, u64)>,
        landed: Option<u64>,
        /// What the slot changed to, and the frame it was seen.
        value: Option<(u64, u64)>,
        /// What the slot held when its flight landed: the size this ask
        /// published (later asks into the same slot land in later flights).
        published: Option<u64>,
    }

    /// Where an ask was when a copy was recorded.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Stage {
        Unsent,
        InAir,
        Landed,
    }

    struct Copy {
        id: u64,
        frame: u64,
        list: usize,
        from: u64,
        to: u64,
        /// The ask of `from` it goes with, its stage then, and what the slot
        /// held then.
        ask: u64,
        stage: Stage,
        slot: u64,
        /// The source was written by the builder after its ask.
        rebuilt: bool,
        /// The room the title made for it: the distance to the next copy of
        /// its list in its frame.
        room: Option<u64>,
    }

    /// How the room the title made for a copy compares.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Room {
        /// The published size, rounded: right.
        Published,
        /// What the slot held before the size landed, rounded (and not the
        /// published size): the title read it before our landing.
        Earlier,
        /// Something else, at least the published size.
        Enough,
        /// Something else, less than the published size.
        Short,
    }

    fn room_of(room: u64, published: u64, was: u64) -> Room {
        if room == rounded(published) {
            Room::Published
        } else if room == rounded(was) {
            Room::Earlier
        } else if room >= published {
            Room::Enough
        } else {
            Room::Short
        }
    }

    /// Since the last line, and since the start.
    #[derive(Default, Clone, Copy)]
    struct Sums {
        asks: u64,
        copies: u64,
        unasked: u64,
        /// Copies whose source the builder wrote again after the ask.
        rebuilt: u64,
        good: u64,
        stale: [u64; 3],
        /// The copies' room ([`Room`], in its order), and none known (the
        /// last copy of its list in the frame, or no published size).
        room: [u64; 4],
        room_unknown: u64,
        /// Copies given less room than their size by the earlier value; and
        /// the bytes written past their room by all short ones.
        earlier_short: u64,
        past_bytes: u64,
        /// Copies whose extent by their published size reaches into an
        /// earlier batch's copy of the last frames, and the bytes in both.
        later_overlaps: u64,
        overlap_bytes: u64,
        /// Of the stale ones, those whose slot held less than the size: and
        /// the bytes in all.
        short: u64,
        short_bytes: u64,
        /// Frames from ask to send (0, 1, 2, more), to landing, to the slot's
        /// change, and from ask to copy.
        to_send: [u64; 4],
        to_land: [u64; 4],
        to_value: [u64; 4],
        to_copy: [u64; 4],
        never_sent: u64,
        /// Two asks into one slot within one flight.
        one_flight: u64,
        /// The title's copies of a slot whose ask had not landed when they
        /// were recorded: on the card, by the CPU at a submission sent
        /// before the ask landed (they read the earlier value), by the CPU
        /// at a submission after, by the CPU once their list had run.
        slot_copies: [u64; 4],
    }

    impl Sums {
        fn add(&mut self, o: &Sums) {
            self.asks += o.asks;
            self.copies += o.copies;
            self.unasked += o.unasked;
            self.rebuilt += o.rebuilt;
            self.good += o.good;
            self.short += o.short;
            self.short_bytes += o.short_bytes;
            self.room_unknown += o.room_unknown;
            self.earlier_short += o.earlier_short;
            self.past_bytes += o.past_bytes;
            self.later_overlaps += o.later_overlaps;
            self.overlap_bytes += o.overlap_bytes;
            self.never_sent += o.never_sent;
            self.one_flight += o.one_flight;
            for i in 0..4 {
                self.slot_copies[i] += o.slot_copies[i];
            }
            for i in 0..4 {
                if i < 3 {
                    self.stale[i] += o.stale[i];
                }
                self.room[i] += o.room[i];
                self.to_send[i] += o.to_send[i];
                self.to_land[i] += o.to_land[i];
                self.to_value[i] += o.to_value[i];
                self.to_copy[i] += o.to_copy[i];
            }
        }
    }

    fn bucket(frames: u64) -> usize {
        frames.min(3) as usize
    }

    #[derive(Default)]
    pub(super) struct Trace {
        next: u64,
        asks: VecDeque<Ask>,
        copies: VecDeque<Copy>,
        copies_made: u64,
        /// Builder dispatches seen, and per structure the last that wrote it.
        dispatches: u64,
        written: HashMap<u64, u64>,
        /// Per list the last copy it recorded: its frame, id and destination.
        last_copy: HashMap<usize, (u64, u64, u64)>,
        /// The extents of the copies judged in the last [`EXTENT_FRAMES`]
        /// frames: destination, end, source, frame, list.
        extents: VecDeque<(u64, u64, u64, u64, usize)>,
        /// The slots of the asks not landed: slot, ask.
        pending: std::collections::BTreeMap<u64, u64>,
        slot_copies: VecDeque<SlotCopy>,
        next_slot_copy: u64,
        sums: Sums,
        all: Sums,
        from: Option<std::time::Instant>,
        said: u32,
    }

    static TRACE: Mutex<Option<Trace>> = Mutex::new(None);

    fn with<T>(f: impl FnOnce(&mut Trace) -> T) -> T {
        f(TRACE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Trace::default))
    }

    /// At a submission sent ahead (`Host::send_late`): the asks recorded in
    /// `lists` are in flight `number`.
    pub(crate) fn sent<'a>(lists: &[&'a HostList], number: u64) {
        if !on() {
            return;
        }
        let frame = crate::frame::current();
        with(|t| {
            for ask in t.asks.iter_mut().filter(|a| a.sent.is_none()) {
                if lists.iter().any(|l| l.used(key(ask.id))) {
                    ask.sent = Some((number, frame));
                }
            }
            // The title's copies of slots in these lists: those the CPU made
            // at this submission read title memory now.
            let mut lines = Vec::new();
            let mut i = 0;
            while i < t.slot_copies.len() {
                if !lists.iter().any(|l| l.used(copy_key(t.slot_copies[i].id))) {
                    i += 1;
                    continue;
                }
                let c = t.slot_copies.remove(i).expect("looked at above");
                let ask = t.asks.iter().find(|a| a.id == c.ask);
                let landed = ask.is_none_or(|a| a.landed.is_some());
                let which = if c.placed {
                    0
                } else if c.late {
                    3
                } else if landed {
                    2
                } else {
                    1
                };
                t.sums.slot_copies[which] += 1;
                if which == 1
                    && let Some(a) = ask
                {
                    lines.push(format!(
                        "frame {frame} flight {number}: SLOT READ EARLY: the title's copy of {:#x} (the size slot of {:#x}, asked in frame {}, sent in flight {:?}, not landed) to {:#x}, recorded in frame {}, was made by the CPU at this submission: it read {:#x}, the slot's value before the size lands{}",
                        c.from,
                        a.structure,
                        a.frame,
                        a.sent.map(|s| s.0),
                        c.to,
                        c.frame,
                        value(a.at),
                        history(a.structure)
                    ));
                }
            }
            for line in lines {
                t.say(line);
            }
        });
    }

    /// `list` records a copy of title memory: `len` bytes from `from` to
    /// `to`, on the card at its place (`placed`) or by the CPU at submission.
    pub(crate) fn title_copy(list: &HostList, to: u64, from: u64, len: u64, placed: bool, late: bool) {
        if !on() || len == 0 {
            return;
        }
        let frame = crate::frame::current();
        with(|t| {
            let Some((&at, &ask)) = t.pending.range(from..from.saturating_add(len)).next() else {
                return;
            };
            mark("bvh trace: the title copies a slot not landed (destination, slot)", to, at);
            t.next_slot_copy += 1;
            let id = t.next_slot_copy;
            list.first_use(copy_key(id));
            if t.slot_copies.len() >= SLOT_COPIES {
                t.slot_copies.pop_front();
            }
            t.slot_copies.push_back(SlotCopy { id, frame, to, from: at, ask, placed, late });
            t.say_verbose(|| {
                format!(
                    "frame {frame}: the title copies slot {at:#x} (ask {ask}, not landed) to {to:#x}, {len} bytes, {}",
                    if placed {
                        "on the card"
                    } else if late {
                        "once its list has run"
                    } else {
                        "at submission"
                    }
                )
            });
        });
    }

    /// Flight `number` landed: what its shaders wrote is in title memory.
    pub(crate) fn landed(number: u64) {
        if !on() {
            return;
        }
        let frame = crate::frame::current();
        with(|t| {
            // What each ask of this flight published: read now, after the
            // flight's writes are in title memory and before any later
            // flight's (the title's slots are a ring it reuses a frame on).
            let mut lines = Vec::new();
            let mut anomalies = Vec::new();
            let mut slots: HashMap<u64, u64> = HashMap::new();
            for ask in t.asks.iter_mut().filter(|a| a.landed.is_none()) {
                if ask.sent.is_some_and(|(n, _)| n == number) {
                    ask.landed = Some(frame);
                    if t.pending.get(&ask.at) == Some(&ask.id) {
                        t.pending.remove(&ask.at);
                    }
                    let published = value(ask.at);
                    ask.published = Some(published);
                    mark("bvh trace: a size published (slot, size)", ask.at, published);
                    if let Some(other) = slots.insert(ask.at, ask.structure)
                        && other != ask.structure
                    {
                        anomalies.push(format!(
                            "frame {frame} flight {number}: slot {:#x} asked for {other:#x} and {:#x} in one flight: only the last size is in it",
                            ask.at, ask.structure
                        ));
                    }
                    if verbose() {
                        lines.push(format!(
                            "frame {frame} flight {number}: published size of {:#x} at {:#x} = {published:#x} (asked in frame {})",
                            ask.structure, ask.at, ask.frame
                        ));
                    }
                }
            }
            t.sums.one_flight += anomalies.len() as u64;
            for line in anomalies.into_iter().chain(lines) {
                t.say(line);
            }
        });
    }

    impl Trace {
        fn say(&mut self, text: String) {
            self.said += 1;
            if self.said <= LINES {
                tracing::info!("bvh trace: {text}");
            }
        }

        /// A line only `=2` logs.
        fn say_verbose(&mut self, text: impl FnOnce() -> String) {
            if verbose() {
                self.say(text());
            }
        }

        fn stage(ask: &Ask) -> Stage {
            match (ask.sent, ask.landed) {
                (_, Some(_)) => Stage::Landed,
                (Some(_), None) => Stage::InAir,
                _ => Stage::Unsent,
            }
        }

        /// Judges the copies whose ask is settled and whose room is known
        /// (or will not be).
        fn judge(&mut self, frame: u64) {
            while let Some(copy) = self.copies.front() {
                let Some(ask) = self.asks.iter().find(|a| a.id == copy.ask).copied() else {
                    // (Its ask was dropped for room: not judged.)
                    self.copies.pop_front();
                    continue;
                };
                let settled = ask.published.is_some() || frame > ask.frame + LATE;
                // The room is known once the next copy of its list came, in
                // the frame it was recorded in; after that frame it will not.
                if !settled || (copy.room.is_none() && copy.frame >= frame) {
                    break;
                }
                // The size the ask published at its landing; the slot's first
                // change only when that is not known (it may be a later ask's).
                let new = ask.published.or(ask.value.map(|v| v.0)).unwrap_or(ask.was);
                let copy = self.copies.pop_front().expect("looked at above");
                self.sums.copies += 1;
                self.sums.to_copy[bucket(copy.frame - ask.frame)] += 1;
                if copy.rebuilt {
                    // Another build of the address since the ask: its size
                    // is not this copy's.
                    self.sums.rebuilt += 1;
                    continue;
                }
                let published = ask.published.filter(|&v| v > 0 && v <= EXTENT_MOST);
                match (copy.room, published) {
                    (Some(room), Some(size)) => {
                        let kind = room_of(room, size, ask.was);
                        self.sums.room[kind as usize] += 1;
                        if room < size {
                            self.sums.past_bytes += size - room;
                            if kind == Room::Earlier {
                                self.sums.earlier_short += 1;
                            }
                            let text = format!(
                                "frame {}: ROOM: copy of {:#x} to {:#x} given {room:#x} bytes by the title (to the next destination of list {:x}), its size published {size:#x}: {:#x} bytes into the next copy's place; the room is {} (the slot held {:#x} when asked in frame {}, sent {:?}, landed {:?}; the ask was {:?} when the copy was recorded){}",
                                copy.frame,
                                copy.from,
                                copy.to,
                                copy.list,
                                size - room,
                                match kind {
                                    Room::Earlier => "the slot's value before the size landed: read before our landing",
                                    _ => "neither the published size nor the slot's earlier value",
                                },
                                ask.was,
                                ask.frame,
                                ask.sent,
                                ask.landed,
                                copy.stage,
                                history(copy.from)
                            );
                            self.say(text);
                        }
                    }
                    _ => self.sums.room_unknown += 1,
                }
                // Into an earlier batch's copy (another list or frame): the
                // earlier one's place may have been given back; counted, not
                // called corruption.
                if let Some(size) = published {
                    let (start, end) = (copy.to, copy.to + size);
                    self.extents.retain(|e| e.3 + EXTENT_FRAMES >= copy.frame);
                    let hit = self
                        .extents
                        .iter()
                        .find(|e| (e.3, e.4) != (copy.frame, copy.list) && e.0 != start && e.0 < end && start < e.1)
                        .copied();
                    if let Some((other, other_end, other_from, other_frame, _)) = hit {
                        let both = end.min(other_end) - start.max(other);
                        self.sums.later_overlaps += 1;
                        self.sums.overlap_bytes += both;
                        self.say_verbose(|| {
                            format!(
                                "frame {}: copy of {:#x} to {:#x}..{end:#x} (its published size {size:#x}) reaches into the copy of {other_from:#x} to {other:#x}..{other_end:#x} (frame {other_frame}, another batch) by {both:#x} bytes",
                                copy.frame, copy.from, copy.to
                            )
                        });
                    }
                    self.extents.push_back((start, end, copy.from, copy.frame, copy.list));
                }
                if copy.slot == new {
                    self.sums.good += 1;
                    continue;
                }
                self.sums.stale[copy.stage as usize] += 1;
                // (A size in bytes: the builder's program stores one.)
                if copy.slot < new {
                    self.sums.short += 1;
                    self.sums.short_bytes += new - copy.slot;
                }
                self.say_verbose(|| {
                    format!(
                        "frame {}: copy of {:#x} to {:#x} recorded while its size slot held {:#x} (reused since: the title's ring), the size its ask in frame {} published is {:#x}; the ask was {:?} then (sent {:?}, landed {:?}, slot changed {:?})",
                        copy.frame,
                        copy.from,
                        copy.to,
                        copy.slot,
                        ask.frame,
                        new,
                        copy.stage,
                        ask.sent,
                        ask.landed,
                        ask.value
                    )
                });
            }
        }

        pub(super) fn look(&mut self, frame: u64) {
            if !on() {
                return;
            }
            let mut said = Vec::new();
            for ask in self.asks.iter_mut().filter(|a| a.value.is_none()) {
                let now = value(ask.at);
                if now != ask.was {
                    ask.value = Some((now, frame));
                    if verbose() {
                        said.push(format!(
                            "frame {frame}: size of {:#x} at {:#x} asked in {}: {:#x} -> {now:#x} (sent {:?}, landed {:?})",
                            ask.structure, ask.at, ask.frame, ask.was, ask.sent, ask.landed
                        ));
                    }
                }
            }
            for text in said {
                self.say(text);
            }
            self.judge(frame);
            // The asks no copy waits for any more, once settled.
            while self.asks.len() > KEPT
                || self.asks.front().is_some_and(|a| {
                    (a.value.is_some() || frame > a.frame + LATE) && frame > a.frame + LATE && !self.copies.iter().any(|c| c.ask == a.id)
                })
            {
                let ask = self.asks.pop_front().expect("looked at above");
                let s = &mut self.sums;
                match ask.sent {
                    Some((_, at)) => s.to_send[bucket(at - ask.frame)] += 1,
                    None => s.never_sent += 1,
                }
                if let Some(at) = ask.landed {
                    s.to_land[bucket(at - ask.frame)] += 1;
                }
                if let Some((_, at)) = ask.value {
                    s.to_value[bucket(at - ask.frame)] += 1;
                }
            }
            // Copies never sent, and asks that never landed, after a while.
            self.slot_copies.retain(|c| frame <= c.frame + LATE);
            if self.pending.len() > KEPT {
                let oldest = self.asks.front().map_or(self.next, |a| a.id);
                self.pending.retain(|_, id| *id >= oldest);
            }
            if self.written.len() > WRITES_KEPT {
                // Writes older than every ask kept tell nothing any more.
                let oldest = self.asks.front().map_or(self.dispatches, |a| a.seq);
                self.written.retain(|_, seq| *seq >= oldest);
                if self.written.len() > WRITES_KEPT {
                    self.written.clear();
                }
            }
            let now = std::time::Instant::now();
            let since = *self.from.get_or_insert(now);
            if now.duration_since(since).as_secs_f64() >= 10.0 {
                self.from = Some(now);
                let s = std::mem::take(&mut self.sums);
                self.all.add(&s);
                let a = self.all;
                tracing::info!(
                    "bvh sizes (VICTORY_BVH_TRACE) in the last 10 s: {} asks, {} copies ({} with no ask seen, {} of a source built again since its ask: not judged); \
                     room the title made (to the next copy of its list): by the published size {}, by the slot's value before the size landed {}, other but enough {}, other and short {}, not known {}; \
                     given less room than their size by the earlier value {}, {} KB past their room in all; \
                     reaching into another batch's recent copy (it may have been given back) {} ({} KB); \
                     slot at the copy: own size {}, reused since (the title's ring) {} ({} smaller, {} KB); two asks into one slot in one flight {}; \
                     the title's copies of a slot not landed: on the card {}, by the CPU at a submission before the size landed {}, at one after {}, once their list had run {}; \
                     frames from ask to send 0/1/2/3+ {:?} (never sent {}), to landing {:?}, to the slot's change {:?}, to the copy {:?}. \
                     Since the start: {} copies, room by published {}, by earlier value {}, other enough {}, other short {}, unknown {}; {} short by the earlier value, {} KB past their room",
                    s.asks,
                    s.copies,
                    s.unasked,
                    s.rebuilt,
                    s.room[Room::Published as usize],
                    s.room[Room::Earlier as usize],
                    s.room[Room::Enough as usize],
                    s.room[Room::Short as usize],
                    s.room_unknown,
                    s.earlier_short,
                    s.past_bytes >> 10,
                    s.later_overlaps,
                    s.overlap_bytes >> 10,
                    s.good,
                    s.stale.iter().sum::<u64>(),
                    s.short,
                    s.short_bytes >> 10,
                    s.one_flight,
                    s.slot_copies[0],
                    s.slot_copies[1],
                    s.slot_copies[2],
                    s.slot_copies[3],
                    s.to_send,
                    s.never_sent,
                    s.to_land,
                    s.to_value,
                    s.to_copy,
                    a.copies,
                    a.room[Room::Published as usize],
                    a.room[Room::Earlier as usize],
                    a.room[Room::Enough as usize],
                    a.room[Room::Short as usize],
                    a.room_unknown,
                    a.earlier_short,
                    a.past_bytes >> 10,
                );
            }
        }

        pub(super) fn dispatch(
            &mut self,
            frame: u64,
            list: &HostList,
            addresses: &[u64],
            written: &[u64],
            constants: &[u32],
            threads: Option<[u32; 3]>,
        ) {
            let _ = addresses;
            let id = std::ptr::from_ref(list) as usize & 0xFFFF_FFFF;
            if threads == Some([1, 1, 1])
                && let [lo, hi, mode, ..] = *constants
                && (1..=3).contains(&mode)
                && hi < 0x20
                && let Some(&at) = written.first()
                && crate::shadow::in_buffer(at, 1).is_some_and(|b| b.1 <= BACK)
            {
                let structure = u64::from(lo) | u64::from(hi) << 32;
                let was = value(at);
                self.say_verbose(|| format!("frame {frame} list {id:x}: asks mode {mode} of {structure:#x} to {at:#x}, there {was:#x}"));
                if mode == 1 {
                    mark("bvh trace: a size asked (slot, structure)", at, structure);
                    self.next += 1;
                    self.pending.insert(at, self.next);
                    list.first_use(key(self.next));
                    self.sums.asks += 1;
                    self.asks.push_back(Ask {
                        id: self.next,
                        frame,
                        at,
                        structure,
                        was,
                        seq: self.dispatches,
                        sent: None,
                        landed: None,
                        value: None,
                        published: None,
                    });
                }
            } else if threads == Some([32, 1, 1])
                && let [from, to] = *written
                && [from, to].iter().all(|&a| a >= 1 << 32 && crate::shadow::in_buffer(a, 1).is_none())
            {
                mark("bvh trace: a copy recorded (destination, source)", to, from);
                let ask = self.asks.iter().rev().find(|a| a.structure == from).copied();
                self.say_verbose(|| {
                    format!(
                        "frame {frame} list {id:x}: copies {from:#x} to {to:#x} constants {:x?}, its ask {:?}",
                        &constants[..constants.len().min(8)],
                        ask.map(|a| (a.frame, a.value, a.sent, a.landed))
                    )
                });
                // The copy before it in this list and frame was given the
                // room up to here.
                self.copies_made += 1;
                let this = self.copies_made;
                if let Some((f, before, before_to)) = self.last_copy.insert(id, (frame, this, to))
                    && f == frame
                    && let Some(room) = to.checked_sub(before_to).filter(|&r| r > 0 && r <= ROOM_MOST)
                    && let Some(c) = self.copies.iter_mut().rev().find(|c| c.id == before)
                {
                    c.room = Some(room);
                }
                match ask {
                    Some(ask) => {
                        let rebuilt = self.written.get(&from).is_some_and(|&seq| seq > ask.seq);
                        let copy = Copy {
                            id: this,
                            frame,
                            list: id,
                            from,
                            to,
                            ask: ask.id,
                            stage: Self::stage(&ask),
                            slot: value(ask.at),
                            rebuilt,
                            room: None,
                        };
                        if self.copies.len() < KEPT {
                            self.copies.push_back(copy);
                        }
                    }
                    None => self.sums.unasked += 1,
                }
            } else {
                // A builder dispatch: the structures it writes are built (again).
                self.dispatches += 1;
                for &at in written.iter().filter(|&&a| a >= 1 << 32) {
                    self.written.insert(at, self.dispatches);
                }
            }
        }
    }

    /// The trace's own state, behind its own lock: the submitting and
    /// landing threads tell it things without the memory's lock.
    pub(super) fn look(frame: u64) {
        if on() {
            with(|t| t.look(frame));
        }
    }

    pub(super) fn dispatch(
        frame: u64,
        list: &HostList,
        addresses: &[u64],
        written: &[u64],
        constants: &[u32],
        threads: Option<[u32; 3]>,
    ) {
        if on() {
            with(|t| t.dispatch(frame, list, addresses, written, constants, threads));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_copys_room_is_named_by_the_size_it_matches() {
            // Run of 2026-11-30 15:58, frame 2006: room 0x5200, the slot held
            // 0x5180 before the size 0x13180 landed.
            assert_eq!(room_of(0x5200, 0x13180, 0x5180), Room::Earlier);
            assert_eq!(room_of(0x13200, 0x13180, 0x5180), Room::Published);
            assert_eq!(room_of(0x3b00, 0x3b00, 0x3b00), Room::Published);
            assert_eq!(room_of(0x20000, 0x13180, 0x5180), Room::Enough);
            assert_eq!(room_of(0x6c00, 0x13380, 0x4800), Room::Short);
            // By the earlier value but more than needed: nothing written past.
            assert_eq!(room_of(0x6000, 0x22c0, 0x6000), Room::Earlier);
            assert_eq!(rounded(0), 0);
            assert_eq!(rounded(u64::MAX), u64::MAX & !0xFF);
        }
    }
}

/// Where [`trace`] asks for a structure's history of builds and copies (the
/// call capture's, `VICTORY_BVH_CALL_CAPTURE=2`, set by victory-hle).
#[cfg(feature = "diagnostics")]
static BVH_HISTORY: std::sync::OnceLock<fn(u64) -> String> = std::sync::OnceLock::new();

#[cfg(feature = "diagnostics")]
pub(crate) fn set_bvh_history(history: fn(u64) -> String) {
    let _ = BVH_HISTORY.set(history);
}

/// [`trace`]: `list` records a copy of title memory, `len` bytes from `from`
/// to `to`, on the card at its place (`placed`) or at submission.
#[cfg(feature = "diagnostics")]
pub(crate) fn trace_title_copy(list: &HostList, to: usize, from: usize, len: usize, placed: bool, late: bool) {
    trace::title_copy(list, to as u64, from as u64, len as u64, placed, late);
}

/// [`trace`]: the lists of a submission sent ahead as flight `number`.
#[cfg(feature = "diagnostics")]
pub(crate) fn trace_sent(lists: &[&HostList], number: u64) {
    trace::sent(lists, number);
}

/// [`trace`]: flight `number` landed.
#[cfg(feature = "diagnostics")]
pub(crate) fn trace_landed(number: u64) {
    trace::landed(number);
}

/// `VICTORY_MEMORY_DUMP=<folder>`: when a file `go` appears there, the arenas
/// as the card holds them are copied out and written (`arena-<n>.bin`), with
/// `pages.txt` (title page, arena, offset) and the structures the walking
/// programs were given: to look at the structures offline.
#[cfg(feature = "diagnostics")]
mod dump {
    use super::*;

    #[derive(Default)]
    pub(super) struct Dump {
        walked: std::collections::BTreeSet<u64>,
        /// Views the builder was given to write outside buffers: the first
        /// and the last frame, how often.
        pub(super) built: std::collections::BTreeMap<u64, (u64, u64, u64)>,
        /// The frame it is written at, and the copies.
        due: Option<(u64, Vec<(ID3D12Resource, usize)>)>,
        done: bool,
    }

    impl Dump {
        pub(super) fn walked(&mut self, addresses: &[u64]) {
            if !self.done && self.walked.len() < 64 {
                self.walked.extend(addresses);
            }
        }
    }

    fn folder() -> Option<&'static std::path::PathBuf> {
        static FOLDER: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        FOLDER.get_or_init(|| std::env::var_os("VICTORY_MEMORY_DUMP").map(Into::into)).as_ref()
    }

    fn turn(buffer: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: the same pointer, not counted; the barrier is
                    // used while the buffer lives.
                    pResource: unsafe { std::mem::transmute_copy(buffer) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    }

    impl Memory {
        /// At a list's first use: the copies are recorded into it.
        pub(super) fn dump(&mut self, list: &HostList, _: &[u64]) {
            let Some(folder) = folder() else { return };
            if let Some((due, _)) = &self.dump.due {
                if self.frame < *due {
                    return;
                }
                let copies = self.dump.due.take().map(|d| d.1).unwrap_or_default();
                let mut text = String::new();
                for a in &self.dump.walked {
                    text += &format!("walked {a:#x}\n");
                }
                for (a, (first, last, n)) in &self.dump.built {
                    text += &format!("built {a:#x} {first} {last} {n}\n");
                }
                for (a, p) in self.packed.iter() {
                    text += &format!("packed {a:#x} {} {}\n", p.len, p.frame);
                }
                text += &format!("frame {}\n", self.frame);
                for (page, held) in self.pages.iter() {
                    let arena = self.arenas.iter().position(|a| a.0 == held.copy).unwrap_or(usize::MAX);
                    let at = held.at - self.arenas[arena].1;
                    text += &format!("{:#x} {arena} {at:#x}\n", page * PAGE);
                }
                let _ = std::fs::write(folder.join("pages.txt"), text);
                for (n, (_, data)) in copies.iter().enumerate() {
                    // SAFETY: a mapping of an arena's bytes; the copies ran
                    // frames ago.
                    let bytes = unsafe { std::slice::from_raw_parts(*data as *const u8, ARENA as usize) };
                    let _ = std::fs::write(folder.join(format!("arena-{n}.bin")), bytes);
                }
                tracing::info!(arenas = copies.len(), "title memory by address: the arenas are written out");
                return;
            }
            if self.dump.done || !folder.join("go").exists() {
                return;
            }
            self.dump.done = true;
            let Some(host) = host() else { return };
            let mut copies = Vec::new();
            for &(n, _) in &self.arenas {
                let buffer = &self.copy(n).buffer;
                let Some((to, data)) = host.shared_buffer(ARENA) else { break };
                // SAFETY: an open list; live buffers of those sizes. The list
                // has not used the arena yet.
                unsafe {
                    list.list.ResourceBarrier(&[turn(buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.list.CopyBufferRegion(&to, 0, buffer, 0, ARENA);
                    list.list.ResourceBarrier(&[turn(buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
                }
                list.keep(&to);
                copies.push((to, data as usize));
            }
            self.dump.due = Some((self.frame + 12, copies));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review of 85c5f99, (b): an entry of the directory written by `fill`
    /// (and so by `hold`, `place` and the other fills) is marked and stamped
    /// for `VICTORY_TAKE_ONCE`, and a take after the submit and before the
    /// write keeps its page taken. (Before: nothing in `crate::memory`
    /// stamped, and the page was `Spare`.)
    #[test]
    fn a_directory_entry_written_is_stamped_for_take_once() {
        crate::take_once::arm_for_tests();
        let since = crate::watch::next_asking_for_tests();
        let taken = crate::watch::next_asking_for_tests();
        let mut entry = [0u32; 2];
        fill(entry.as_mut_ptr(), 5, 0x40);
        assert_eq!(entry, [6, 0x40]);
        let page = entry.as_ptr() as usize / crate::watch::PAGE;
        assert_eq!(crate::take_once::judged(page, taken, since), crate::take_once::Verdict::Ours);
    }

    #[test]
    fn an_arena_is_tried_once_a_frame_while_refused_and_the_spell_is_counted() {
        let mut spell = Spell::default();
        assert!(spell.may_try(10) && !spell.short());
        assert!(spell.refused(10), "a spell begins");
        assert!(!spell.may_try(10), "not again in that frame");
        assert!(spell.may_try(11));
        assert!(!spell.refused(11), "the same spell");
        spell.now.builds += 5;
        spell.now.faults += 40;
        assert_eq!(spell.made(), Some((10, Short { spells: 1, frames: 2, builds: 5, faults: 40 })));
        assert!(!spell.short() && spell.made().is_none());
        assert!(spell.may_try(11), "made: tried again at once");
    }

    #[test]
    fn a_result_stays_until_its_submission_lands_whatever_the_frames() {
        let mut r = Recent::new();
        r.note(0x1000, 8, 7, 100);
        // Not sent: live, frames on.
        assert!(r.touches(0x1000, 0x1008, 50));
        r.prune(50, 300);
        assert!(r.touches(0x1000, 0x1008, 50), "frames alone do not end it");
        // Sent as submission 60: live until 60 has landed (delayed landing).
        r.sent([9], 60);
        assert_eq!(r.map.values().next().unwrap().submission.load(Ordering::Relaxed), 0, "another list's submission");
        r.sent([7, 9], 60);
        assert!(r.touches(0x1000, 0x1008, 59));
        r.prune(59, 1000);
        assert!(r.touches(0x1000, 0x1008, 59), "not landed: kept");
        assert!(!r.touches(0x1000, 0x1008, 60), "landed: title memory has it");
        r.prune(60, 1000);
        assert!(r.map.is_empty());
        // Never sent: gone when its list is reset (it never lands)...
        r.note(0x2000, 8, 7, 100);
        r.note(0x3000, 8, 8, 100);
        r.reset(7);
        assert!(!r.touches(0x2000, 0x2008, 60));
        assert!(r.touches(0x3000, 0x3008, 60), "another list's");
        // ...or, a backstop, after its frames (said).
        assert_eq!(r.prune(60, 100 + NEVER_SENT_FRAMES), 0);
        assert_eq!(r.prune(60, 101 + NEVER_SENT_FRAMES), 1);
        assert!(r.map.is_empty());
    }

    #[test]
    fn reusing_a_list_preserves_sent_results_and_pruning_clears_its_stale_keys() {
        let mut r = Recent::new();
        const LIST: usize = 7;

        r.note(0x1000, 0x100, LIST, 100);
        r.sent([LIST], 10);
        r.note(0x1000, 8, LIST, 101);
        r.reset(LIST);
        assert!(r.unsent.is_empty());
        assert_eq!(r.map.len(), 1);
        assert!(r.touches(0x1080, 0x1088, 9));
        assert!(!r.touches(0x1000, 0x1008, 10));

        // The backstop forgets the first unsent write. It must leave the
        // newer result at the same address available to its submission.
        r.note(0x1000, 0x100, LIST, 102);
        r.note(0x1000, 8, LIST, 103);
        assert_eq!(r.prune(10, 103 + NEVER_SENT_FRAMES), 1);
        assert_eq!(r.unsent.get(&LIST).map(|recording| recording.keys.len()), Some(1));
        assert!(!r.touches(0x1080, 0x1088, 10));
        r.sent([LIST], 12);
        r.sent([LIST], 13);
        assert!(r.unsent.is_empty());
        assert!(r.touches(0x1000, 0x1008, 11));
        assert!(!r.touches(0x1000, 0x1008, 12));
        r.prune(12, 103 + NEVER_SENT_FRAMES);
        assert!(r.map.is_empty());
    }

    #[test]
    fn two_writes_of_one_place_are_both_kept_until_each_lands() {
        let mut r = Recent::new();
        // A long write, then a shorter one of the same start by a later list.
        r.note(0x1000, 0x100, 1, 0);
        r.note(0x1000, 0x8, 2, 0);
        r.sent([1], 10);
        r.sent([2], 11);
        // Neither landed: the long one's tail counts (the shorter, noted
        // later at the same start, used to replace it).
        assert!(r.touches(0x1080, 0x1088, 9), "the long write's tail");
        assert!(r.touches(0x1000, 0x1008, 9));
        // The long one landed (10), the short one not (11).
        assert!(!r.touches(0x1080, 0x1088, 10));
        assert!(r.touches(0x1000, 0x1008, 10));
        r.prune(10, 0);
        assert!(!r.touches(0x1080, 0x1088, 10), "landed");
        assert!(r.touches(0x1000, 0x1008, 10), "the second, sent later, not yet");
        r.prune(11, 0);
        assert!(r.map.is_empty());
    }

    #[test]
    fn a_long_result_is_found_past_many_short_ones_and_none_is_dropped_for_room() {
        let mut r = Recent::new();
        // One long, then many short ones starting inside it.
        r.note(0x10_0000, 0x10_0000, 1, 0);
        for i in 0..64 {
            r.note(0x10_0000 + 0x1000 + i * 0x100, 8, 1, 0);
        }
        // Past all the short ones' places, still inside the long one.
        assert!(r.touches(0x1F_0000, 0x1F_0008, 0));
        assert!(!r.touches(0x20_0000, 0x20_0008, 0), "past its end");
        // Gaps between short ones inside the long one are the long one's.
        assert!(r.touches(0x10_1008, 0x10_1010, 0));
        // Saturation: everything kept.
        for i in 0..(RECENT_SAID as u64 + 10) {
            r.note(0x1_0000_0000 + i * 16, 8, 2, 0);
        }
        assert!(r.map.len() > RECENT_SAID);
        assert!(r.touches(0x1_0000_0000, 0x1_0000_0008, 0), "the first is still there");
    }

    #[test]
    fn a_chained_copy_waits_for_the_copy_before_it() {
        let mut r = Recent::new();
        // A slot written by list 1; a late copy of it to 0x9000 by list 2
        // (its destination a result of list 2's submission).
        r.note(0x1000, 8, 1, 10);
        assert!(r.touches(0x1000, 0x1008, 0));
        r.note(0x9000, 8, 2, 10);
        r.sent([1], 5);
        r.sent([2], 6);
        // The slot landed (5), the copy's submission not (6): a copy out of
        // the copy's destination still waits.
        assert!(!r.touches(0x1000, 0x1008, 5));
        assert!(r.touches(0x9000, 0x9008, 5));
        assert!(!r.touches(0x9000, 0x9008, 6));
    }

    /// A memory with a directory of `entries` and no host objects behind it
    /// (never dropped: its fault buffer is not a real one).
    fn bare(entries: &mut [u32]) -> std::mem::ManuallyDrop<Memory> {
        // SAFETY: an interface pointer nothing calls.
        let none = || unsafe { std::mem::transmute::<usize, ID3D12Resource>(8) };
        let directory = Shadow::unbacked(entries.as_mut_ptr() as u64, entries.as_mut_ptr().cast(), entries.len() as u64 * 4, false);
        std::mem::ManuallyDrop::new(Memory {
            directory: (entries.as_mut_ptr(), directory),
            faults: (none(), std::ptr::null_mut(), 0),
            copies: Vec::new(),
            kinds: Vec::new(),
            gens: Vec::new(),
            epoch: 0,
            spare: Vec::new(),
            cool_numbers: Vec::new(),
            list_numbers: Vec::new(),
            cool_pages: Vec::new(),
            one_side: false,
            numbers: HashMap::new(),
            arenas: Vec::new(),
            pages: SweepMap::default(),
            windows: 0,
            packed: SweepMap::default(),
            free: Vec::new(),
            open: Default::default(),
            faulted: 0,
            fault_pages: Vec::new(),
            heaps: HashMap::new(),
            frame: 0,
            refused: Default::default(),
            stats: Stats::default(),
            spell: Spell::default(),
            life: Life::default(),
            #[cfg(feature = "diagnostics")]
            dump: Default::default(),
        })
    }

    #[test]
    fn numbers_are_given_again_only_after_cooling() {
        let mut spare = vec![];
        assert_eq!(numbering(&mut spare, 0), Some(0));
        assert_eq!(numbering(&mut spare, 7), Some(7));
        spare.push(3);
        assert_eq!(numbering(&mut spare, 7), Some(3));
        assert_eq!(numbering(&mut spare, COPIES as usize), None);
        // A number waits for lists while one begun by its release is not
        // executed, and no longer once the oldest left is a later one.
        assert!(lists_hold(7, 3) && lists_hold(7, 7));
        assert!(!lists_hold(7, 8) && !lists_hold(7, u64::MAX));
        // With no number left, one goes out regardless: the one whose
        // lists are the oldest, the first taken back of those; the rest
        // go on waiting.
        let mut waiting = vec![(4, 9, false), (2, 3, true), (6, 3, false), (1, 12, false)];
        assert_eq!(force_one(&mut waiting), Some(2));
        assert_eq!(waiting, vec![(4, 9, false), (6, 3, false), (1, 12, false)]);
        assert_eq!(force_one(&mut waiting), Some(6));
        assert_eq!(force_one(&mut waiting), Some(4));
        assert_eq!(force_one(&mut waiting), Some(1));
        assert_eq!(force_one(&mut waiting), None);
        spare.push(5);
        assert_eq!(numbering(&mut spare, COPIES as usize), Some(5));
    }

    /// `VICTORY_NUMBERS_WAIT_LISTS`: a number whose submissions have run and
    /// that waited for lists cools once more behind the submissions those
    /// lists made, and only then is spare; one that still waits when no
    /// number is left is given out regardless, counted.
    #[test]
    fn a_number_that_waited_for_lists_cools_again_before_it_is_spare() {
        let mut entries = vec![0u32; 64];
        let mut m = bare(&mut entries);
        // Waiting for the lists begun through number 7; none is out now.
        m.list_numbers.push((9, 7, false));
        if crate::list::oldest_begun_unsent() != u64::MAX {
            return; // (another test's list is out, with the rule on)
        }
        m.tend();
        assert!(m.list_numbers.is_empty());
        assert!(m.spare.is_empty(), "spare without cooling again");
        assert_eq!(m.cool_numbers.len(), 1);
        assert_eq!((m.cool_numbers[0].0, m.cool_numbers[0].2), (9, 0));
        m.cool_numbers[0].1.store(true, Ordering::Release);
        m.tend();
        assert_eq!(m.spare, vec![9]);
        assert_eq!(m.life.numbers_held, 0);
    }

    #[test]
    fn a_released_title_buffer_is_taken_back_and_its_entries_emptied() {
        // A directory over pages 0x1_0000.. (the test's entries stand for
        // them: page p is entry p - FIRST).
        const FIRST: u64 = 0x1_0000;
        let mut entries = vec![0u32; 64];
        let mut m = bare(&mut entries);
        // `entry` reads the directory from page 0: point it below.
        m.directory.0 = m.directory.0.wrapping_sub(FIRST as usize * 2);
        let start = FIRST * PAGE + 2 * PAGE;
        let mut data = vec![0u8; 3 * PAGE as usize];
        let copy = Shadow::unbacked(start, data.as_mut_ptr(), 3 * PAGE, false);
        let resource = 0x5151_0000usize;
        crate::shadow::register(resource, start, 3 * PAGE);
        assert!(!crate::shadow::still_held(&copy), "registered, but this copy is not the buffer's");
        let n = m.give(copy.clone(), Kind::Buffer).unwrap();
        for page in start / PAGE..start / PAGE + 3 {
            close(m.entry(page), n, page * PAGE - start);
        }
        assert_eq!(m.copy_of(start / PAGE + 1), Some(n));
        // The title released it (its copy is not held by the tables).
        crate::shadow::unregister(resource, start);
        let epoch = m.epoch;
        m.tend();
        assert!(m.copies[n].is_none());
        assert!(m.epoch > epoch);
        for page in start / PAGE..start / PAGE + 3 {
            assert_eq!(m.copy_of(page), None, "page {page:#x} still named");
        }
        assert_eq!(m.cool_numbers.len(), 1);
        assert_eq!(m.life.copies_back, 1);
        // Not given out again before the submissions that may read it ran.
        let other = Shadow::unbacked(start, data.as_mut_ptr(), 3 * PAGE, false);
        let k = m.give(other, Kind::Window).unwrap();
        assert_ne!(k, n);
        // Once they ran, it is.
        m.cool_numbers[0].1.store(true, Ordering::Release);
        m.tend();
        assert_eq!(m.spare, vec![n]);
        let again = Shadow::unbacked(start, data.as_mut_ptr(), 3 * PAGE, false);
        assert_eq!(m.give(again, Kind::Window), Some(n));
        assert_eq!(m.gens[n], 2);
        assert_eq!(m.life.numbers_reused, 1);
    }

    #[test]
    fn a_page_given_back_is_used_again_after_cooling() {
        const FIRST: u64 = 0x1_0000;
        let mut entries = vec![0u32; 64];
        let mut m = bare(&mut entries);
        m.directory.0 = m.directory.0.wrapping_sub(FIRST as usize * 2);
        let mut arena = vec![0u8; 2 * PAGE as usize];
        let at = arena.as_mut_ptr() as usize;
        let copy = Shadow::unbacked(at as u64, arena.as_mut_ptr(), 2 * PAGE, true);
        let n = m.give(copy, Kind::Arena).unwrap();
        let page = FIRST + 5;
        m.hold(page, at, n);
        assert_eq!(m.copy_of(page), Some(n));
        m.let_go(page);
        assert_eq!(m.copy_of(page), None);
        assert!(m.free.is_empty());
        m.tend();
        assert!(m.free.is_empty(), "used again before the submissions ran");
        m.cool_pages[0].2.store(true, Ordering::Release);
        m.tend();
        assert_eq!(m.free, vec![(n, at)]);
    }

    #[test]
    fn only_the_dwords_that_changed_go_up() {
        let mut title = [0u8; PIECE];
        let mut ours = vec![0u8; PIECE];
        assert!(merge_runs(&title, &mut ours).is_empty());
        // Two dwords side by side, one alone 8 bytes on (not joined: the
        // dword between may hold a store of the builder's), a byte of the
        // last dword.
        title[8..16].fill(1);
        title[24] = 2;
        title[PIECE - 1] = 3;
        assert_eq!(merge_runs(&title, &mut ours), vec![(8, 16), (24, 28), (PIECE - 4, PIECE)]);
        assert_eq!(ours, title);
        // A tail shorter than a dword.
        let (t, mut o) = ([9u8; 6], [0u8; 6]);
        assert_eq!(merge_runs(&t, &mut o), vec![(0, 6)]);
    }

    #[test]
    fn a_cooling_marker_turns_when_dropped() {
        let done = Arc::new(AtomicBool::new(false));
        drop(Cooling(done.clone()));
        assert!(done.load(Ordering::Acquire));
    }

    #[test]
    fn fault_report_order_keeps_repeated_admissions() {
        let mut pages = [42, 19, 42, 5, 19];
        assert_eq!(order_fault_reports(&mut pages), 3);
        assert_eq!(pages, [5, 19, 19, 42, 42]);
        assert_eq!(order_fault_reports(&mut []), 0);
    }

    #[test]
    fn swept_addresses_stay_unique_through_streaming_turnover() {
        let mut sweep = SweepMap::default();
        assert_eq!(sweep.next_key(), None);
        sweep.insert(10, "first");
        sweep.insert(20, "kept");
        sweep.insert(30, "last");
        assert_eq!(sweep.next_key(), Some(10));
        assert_eq!(sweep.remove(&20), Some("kept"));
        assert_eq!(sweep.next_key(), Some(30));
        for _ in 0..1024 {
            assert_eq!(sweep.remove(&10), Some("first"));
            sweep.insert(10, "first");
            assert_eq!(sweep.len(), 2);
            assert_eq!(sweep.next_key(), Some(30));
            assert_eq!(sweep.next_key(), Some(10));
        }
        sweep.insert(30, "replaced");
        assert_eq!(sweep.next_key(), Some(30));
        assert_eq!(sweep.remove(&30), Some("replaced"));
        assert_eq!(sweep.next_key(), Some(10));
        assert_eq!(sweep.remove(&10), Some("first"));
        assert_eq!(sweep.next_key(), None);
    }

    #[test]
    fn a_piece_takes_what_changed() {
        let mut title = [7u8; PIECE];
        let mut ours = vec![0u8; PIECE];
        assert_eq!(merge(&title, &mut ours, true), PIECE / 4);
        assert_eq!(ours, title);
        assert_eq!(merge(&title, &mut ours, false), 0);
        // A dword of it.
        title[41] = 8;
        assert_eq!(merge(&title, &mut ours, false), 1);
        assert_eq!(ours, title);
    }

    #[test]
    fn a_packed_structure_is_known_by_its_header() {
        let header = |version: u32, nodes: u32| u64::from(version) | u64::from(nodes) << 32;
        assert_eq!(packed_len(header(0x8102_0006, 0x9a1a)), Some(0x9a1b * 64));
        // Unpacked, a top level, another version, no size, too big.
        assert_eq!(packed_len(header(0x8002_0006, 0x9a1a)), None);
        assert_eq!(packed_len(header(0x0000_0006, 5)), None);
        assert_eq!(packed_len(header(0x8102_0007, 5)), None);
        assert_eq!(packed_len(header(0x8102_0006, 0)), None);
        assert_eq!(packed_len(header(0x8102_0006, 1 << 21)), None);
    }

    #[test]
    fn a_same_header_replacement_must_replay_the_whole_packed_source() {
        let mut first = [0u8; 128];
        first[..4].copy_from_slice(&0x8102_0006u32.to_le_bytes());
        first[4..8].copy_from_slice(&1u32.to_le_bytes());
        let mut second = first;
        second[75] = 1;
        assert_eq!(first[..8], second[..8]);

        let saved = Some(blake3::hash(&first));
        assert_eq!(packed_replacement(saved, 100, Some(true), || Some(blake3::hash(&second))), Some(true));
        // Another structure can dirty a page that this one shares.
        assert_eq!(packed_replacement(saved, 100, Some(true), || Some(blake3::hash(&first))), Some(false));
        // GPU-only writes never affect the guest packed source.
        assert_eq!(packed_replacement(saved, 100, Some(false), || panic!("clean guest source was read")), Some(false));
        assert_eq!(packed_replacement(saved, 0, None, || Some(blake3::hash(&second))), Some(true));
        assert_eq!(packed_replacement(saved, 100, Some(true), || None), None);
    }
}
