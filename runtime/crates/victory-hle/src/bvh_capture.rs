//! Opt-in diagnostics for the title executable's calls into its mapped BVH builder.
//! The regular title loader still owns the DLL, its dependencies, and attachment.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use victory_loader::{ImportResolver, Provenance, Resolution};
use victory_pe::ImportSymbol;
use windows_sys::Win32::Foundation::{GetLastError, SetLastError};

const DLL: &str = "XboxBvhBuilder.dll";
const CTOR: &str = "??0XboxBvhBuilder@@QEAA@PEAUID3D12Device11@@_N@Z";
const DTOR: &str = "??1XboxBvhBuilder@@QEAA@XZ";
const BUILD: &str = "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList6@@IPEBUD3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2@@@Z";
const COPY: &str = "?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@_K1W4D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE@@@Z";
const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@QEAAXPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS@@PEBUD3D12XBOX_XDXR_STREAM_DESC@@PEAUD3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO@@@Z";
const REHYDRATE: &str = "?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAJPEAUID3D12GraphicsCommandList8@@IPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@PEB_K@Z";
const MORTON: &str = "?Set64BitMortonCodes@XboxBvhBuilder@@QEAAX_N@Z";

#[derive(Clone, Copy)]
enum Operation {
    Construct,
    Destruct,
    Build,
    Copy,
    Prebuild,
    Rehydrate,
    Morton,
}

static TARGETS: [OnceLock<usize>; 7] = [const { OnceLock::new() }; 7];
static CALLS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

impl Operation {
    fn name(self) -> &'static str {
        match self {
            Self::Construct => "construct",
            Self::Destruct => "destruct",
            Self::Build => "build_batched",
            Self::Copy => "copy",
            Self::Prebuild => "prebuild",
            Self::Rehydrate => "rehydrate_batched",
            Self::Morton => "set_64bit_morton",
        }
    }

    fn target(self) -> usize {
        *TARGETS[self as usize]
            .get()
            .expect("the resolver installs the original before returning a wrapper")
    }

    fn complete(self, count: Option<u32>, mode: Option<u32>, result: Option<i32>) {
        let calls = CALLS[self as usize]
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        if calls.is_power_of_two() {
            // SAFETY: these APIs access only the calling thread's last error.
            let error = unsafe { GetLastError() };
            tracing::info!(
                operation = self.name(),
                calls,
                ?count,
                ?mode,
                ?result,
                "console BVH builder call"
            );
            unsafe { SetLastError(error) };
        }
    }
}

/// Whether to observe main-executable imports into the title's BVH builder
/// (`VICTORY_BVH_CALL_CAPTURE=1`; `=2` also follows each build and copy and
/// logs the anomalous ones; `=3` logs every one).
pub fn enabled() -> bool {
    std::env::var_os("VICTORY_BVH_CALL_CAPTURE").is_some_and(|value| matches!(value.to_str(), Some("1" | "2" | "3")))
}

/// `VICTORY_BVH_CALL_CAPTURE=2` (or `3`): each batched build and each copy is
/// followed, with an operation id, the frame and the command list:
///
/// - per structure built: where it goes, its level and element count, the
///   update source, every post-build information request (destination,
///   type), the structure's generation (how often that destination was
///   built), and the slot its compacted size goes to (the request of type
///   [`COMPACTED_SIZE`], wherever it stands in the list);
/// - when a slot that held one structure's compacted size is given to
///   another: both, with their operations ("slot reused");
/// - per copy: its source's generation and compacted-size slot, who owns that
///   slot now (if another structure took it since, the size there is not the
///   source's), and what title memory holds there now; and for the copy
///   before it in the same list and frame, the room the title made for it
///   (the distance to this destination).
///
/// At `2` only the anomalies are logged, each with the source's history
/// (its last builds, slot changes and copies, [`HISTORY`]): a compaction copy
/// given less room than its slot held at the title's call while the slot was
/// still its own ("ROOM"), a copy whose slot was taken ("TAKEN"), a slot
/// given to two structures of one batch. `3` logs every build and copy as
/// well. The memory trace (`VICTORY_BVH_TRACE`) asks for a structure's
/// history through [`history_of`] when it finds an anomaly of its own.
///
/// Bounded: once [`DETAIL_LINES`] lines are out nothing more is parsed, locked
/// or read; the tracking keeps at most [`TRACKED`] structures and slots (both
/// are emptied, and that said, when it would hold more). Guest memory is read
/// through `ReadProcessMemory`, so a description that points nowhere is a
/// failed read, said, not a fault.
fn detail() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_BVH_CALL_CAPTURE").is_some_and(|value| value == "2" || value == "3");
        #[cfg(feature = "diagnostics")]
        if on {
            victory_gpu::set_bvh_history(history_of);
        }
        on
    })
}

/// `VICTORY_BVH_CALL_CAPTURE=3`: every build and copy logged too.
fn every() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_CALL_CAPTURE").is_some_and(|value| value == "3"))
}

const DETAIL_LINES: u64 = 20_000;
static DETAIL_SAID: AtomicU64 = AtomicU64::new(0);
/// Operations of the builder, numbered in the order they were called.
static OPERATION: AtomicU64 = AtomicU64::new(0);

/// Whether more may be said: checked before any diagnostic work.
fn detail_room() -> bool {
    detail() && DETAIL_SAID.load(Ordering::Relaxed) < DETAIL_LINES
}

fn say(text: impl FnOnce() -> String) {
    if DETAIL_SAID.fetch_add(1, Ordering::Relaxed) < DETAIL_LINES {
        tracing::info!("bvh call: {}", text());
    }
}

/// [`say`] for a line that is not an anomaly: only with `=3`.
fn say_every(text: impl FnOnce() -> String) {
    if every() {
        say(text);
    }
}

/// A multiple of 256 at least `v`: how the title rounds the room it makes for
/// a compacted structure (the destinations of one list's copies, run of
/// 2026-11-30 15:58).
fn rounded(v: u64) -> u64 {
    v.saturating_add(0xFF) & !0xFF
}

/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_TYPE`: the
/// compacted size (`..._COMPACTED_SIZE`, 0); the others are tools
/// visualization (1), serialization (2) and current size (3).
const COMPACTED_SIZE: u32 = 0;
/// Structures and slots tracked at most.
const TRACKED: usize = 1 << 16;
/// Events kept of each structure's history.
const HISTORY: usize = 8;
/// Destinations further apart than this are not one allocation after
/// another.
const ROOM_MOST: u64 = 64 << 20;
/// Post-build requests of one structure read at most.
const POSTBUILD_MOST: u32 = 8;

/// Of the title's `D3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2`
/// (0x50 bytes; layout as the reference preview's native runtime gives it):
/// the destination, the inputs' type (0 top level, 1 bottom level) and
/// element count, the update source, and its post-build information
/// requests (destination, type; 0x10 bytes each).
#[derive(Debug, Clone, PartialEq)]
struct Built {
    dest: u64,
    level: u32,
    elements: u32,
    source: u64,
    postbuild: Vec<(u64, u32)>,
    /// Requests named but not readable.
    unread: u32,
}

/// `len` bytes of this process's memory at `at`, if all of them can be read.
fn read_guest(at: usize, into: &mut [u8]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if at == 0 {
        return false;
    }
    let mut done = 0;
    // SAFETY: Windows checks the source range (a page that is not there fails
    // the call); `into` is writable for its length.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const _, into.as_mut_ptr().cast(), into.len(), &mut done) } != 0;
    ok && done == into.len()
}

fn word<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    bytes[at..at + N].try_into().expect("inside the description")
}

/// The description at `at`, read defensively; none if it cannot be read.
fn read_built(at: usize) -> Option<Built> {
    let mut desc = [0u8; 0x50];
    if !read_guest(at, &mut desc) {
        return None;
    }
    let count = u32::from_le_bytes(word(&desc, 0x30));
    let entries = u64::from_le_bytes(word(&desc, 0x38)) as usize;
    let mut built = Built {
        dest: u64::from_le_bytes(word(&desc, 0x00)),
        level: u32::from_le_bytes(word(&desc, 0x08)),
        elements: u32::from_le_bytes(word(&desc, 0x10)),
        source: u64::from_le_bytes(word(&desc, 0x20)),
        postbuild: Vec::new(),
        unread: 0,
    };
    for i in 0..count.min(POSTBUILD_MOST) as usize {
        let mut entry = [0u8; 0x10];
        if entries != 0 && read_guest(entries + i * 0x10, &mut entry) {
            built.postbuild.push((u64::from_le_bytes(word(&entry, 0)), u32::from_le_bytes(word(&entry, 8))));
        } else {
            built.unread += 1;
        }
    }
    built.unread += count.saturating_sub(POSTBUILD_MOST);
    Some(built)
}

/// What is known of a structure built: how often its destination was built,
/// the operation of the last build and the slot that build put its compacted
/// size in (none: it asked for none).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Structure {
    generation: u64,
    operation: u64,
    compacted: Option<u64>,
}

/// Who a slot's compacted size is for: the structure, its generation, the
/// operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Owner {
    structure: u64,
    generation: u64,
    operation: u64,
}

/// What a copy's source is known as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Source {
    /// The source's address.
    at: u64,
    structure: Option<Structure>,
    /// The slot's owner now, if the source has a slot.
    owner: Option<Owner>,
}

impl Source {
    /// Whether the slot of the source's compacted size was given to another
    /// structure (or a later build) since.
    fn slot_taken(&self) -> bool {
        // Another structure, or a later build of this one. (The structures of
        // one batched build share its operation and are often all generation
        // 1: the owner's address tells them apart.)
        match (self.structure, self.owner) {
            (Some(s), Some(o)) => {
                s.compacted.is_some() && (o.structure != self.at || o.generation != s.generation || o.operation != s.operation)
            }
            _ => false,
        }
    }
}

/// One thing that happened to a structure, for its history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    /// Built by an operation: frame, list, generation, compacted-size slot.
    Built { operation: u64, frame: u64, list: usize, generation: u64, slot: Option<u64> },
    /// Its slot given to another structure.
    SlotTaken { operation: u64, frame: u64, by: u64 },
    /// Copied (as the source): frame, mode, destination, the slot's value at
    /// the call.
    Copied { operation: u64, frame: u64, mode: u32, to: u64, held: Option<u64> },
}

/// The last compaction copy of a list: to find the room the title made for
/// it when the next one comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LastCopy {
    operation: u64,
    frame: u64,
    from: u64,
    to: u64,
    /// The slot's value at the call, when the slot was still the source's.
    own: Option<u64>,
}

/// The structures and slots seen, bounded ([`TRACKED`]).
#[derive(Default)]
struct Tracker {
    structures: std::collections::HashMap<u64, Structure>,
    slots: std::collections::HashMap<u64, Owner>,
    history: std::collections::HashMap<u64, std::collections::VecDeque<Event>>,
    last_copy: std::collections::HashMap<usize, LastCopy>,
    /// Times the tracking was emptied for room.
    resets: u64,
}

impl Tracker {
    /// A build of `built` by `operation`: the structure's new generation and,
    /// if its compacted-size slot belonged to another structure, that owner.
    fn build(&mut self, built: &Built, operation: u64) -> (Structure, Option<Owner>) {
        if self.structures.len() >= TRACKED || self.slots.len() >= TRACKED || self.history.len() >= TRACKED {
            self.structures.clear();
            self.slots.clear();
            self.history.clear();
            self.last_copy.clear();
            self.resets += 1;
        }
        let compacted = built.postbuild.iter().find(|p| p.1 == COMPACTED_SIZE).map(|p| p.0);
        let generation = self.structures.get(&built.dest).map_or(1, |s| s.generation + 1);
        let structure = Structure { generation, operation, compacted };
        // A rebuild without a compacted-size request has no slot: the earlier
        // one is not this build's.
        self.structures.insert(built.dest, structure);
        let mut previous = None;
        if let Some(slot) = compacted {
            let owner = Owner { structure: built.dest, generation, operation };
            previous = self.slots.insert(slot, owner).filter(|o| o.structure != built.dest);
        }
        (structure, previous)
    }

    fn remember(&mut self, structure: u64, event: Event) {
        let events = self.history.entry(structure).or_default();
        if events.len() >= HISTORY {
            events.pop_front();
        }
        events.push_back(event);
    }

    /// A structure's history, oldest first.
    fn history(&self, structure: u64) -> String {
        use std::fmt::Write;
        let Some(events) = self.history.get(&structure).filter(|e| !e.is_empty()) else {
            return "(no history: not seen since the tracking began or was emptied)".to_string();
        };
        let mut text = String::new();
        for e in events {
            let _ = match *e {
                Event::Built { operation, frame, list, generation, slot } => {
                    write!(text, "[op {operation} frame {frame} list {list:#x}: built, gen {generation}, slot {slot:x?}] ")
                }
                Event::SlotTaken { operation, frame, by } => write!(text, "[op {operation} frame {frame}: its slot taken by {by:#x}] "),
                Event::Copied { operation, frame, mode, to, held } => {
                    write!(text, "[op {operation} frame {frame}: copied (mode {mode}) to {to:#x}, slot held {held:x?}] ")
                }
            };
        }
        text.trim_end().to_string()
    }

    /// A copy by `list`: the copy of the same list before it, if both are
    /// compaction copies in the same frame, with the room the title made for
    /// the first (the distance to this destination). Another kind of copy
    /// between them ends the run (its place need not come from the same
    /// allocator).
    fn copied(&mut self, list: usize, now: LastCopy, compaction: bool) -> Option<(LastCopy, u64)> {
        if !compaction {
            self.last_copy.remove(&list);
            return None;
        }
        let before = self.last_copy.insert(list, now).filter(|b| b.frame == now.frame)?;
        let room = now.to.checked_sub(before.to).filter(|&r| r > 0 && r <= ROOM_MOST)?;
        Some((before, room))
    }

    /// What is known of a copy's source.
    fn source(&self, src: u64) -> Source {
        let structure = self.structures.get(&src).copied();
        let owner = structure.and_then(|s| s.compacted).and_then(|slot| self.slots.get(&slot).copied());
        Source { at: src, structure, owner }
    }
}

static TRACKER: std::sync::Mutex<Option<Tracker>> = std::sync::Mutex::new(None);

/// A structure's history ([`Tracker::history`]), for the memory trace.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
fn history_of(structure: u64) -> String {
    match TRACKER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(t) => t.history(structure),
        None => "(no history)".to_string(),
    }
}

fn build_detail(list: *const c_void, count: u32, descs: *const c_void) {
    if !detail_room() {
        return;
    }
    let frame = victory_gpu::frames_begun();
    let operation = OPERATION.fetch_add(1, Ordering::Relaxed) + 1;
    let list = list as usize;
    if descs.is_null() || count == 0 || count > 1024 {
        say(|| format!("op {operation} frame {frame} list {list:#x} build of {count} at {:#x}: not read", descs as usize));
        return;
    }
    let mut tracker = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    let tracker = tracker.get_or_insert_with(Tracker::default);
    let resets = tracker.resets;
    for i in 0..count as usize {
        let at = descs as usize + i * 0x50;
        let Some(built) = read_built(at) else {
            say(|| format!("op {operation} frame {frame} list {list:#x} build {i}/{count}: description at {at:#x} not readable"));
            continue;
        };
        let (structure, previous) = tracker.build(&built, operation);
        tracker.remember(
            built.dest,
            Event::Built { operation, frame, list, generation: structure.generation, slot: structure.compacted },
        );
        say_every(|| {
            format!(
                "op {operation} frame {frame} list {list:#x} build {i}/{count}: to {:#x} gen {} level {} elements {} from {:#x}, post-build {:x?}{}, compacted-size slot {:x?}",
                built.dest,
                structure.generation,
                built.level,
                built.elements,
                built.source,
                built.postbuild,
                if built.unread > 0 { format!(" ({} not readable)", built.unread) } else { String::new() },
                structure.compacted
            )
        });
        if let (Some(slot), Some(owner)) = (structure.compacted, previous) {
            tracker.remember(owner.structure, Event::SlotTaken { operation, frame, by: built.dest });
            // Within one batch (one operation) the first's size is lost
            // whatever the timing: an anomaly. Across batches: the title's
            // ring of slots, normal.
            let within = owner.operation == operation;
            let line = || {
                format!(
                    "op {operation} frame {frame} slot reused{}: {slot:#x} held the compacted size of {:#x} gen {} (op {}), now of {:#x} gen {}",
                    if within { " WITHIN ONE BATCH" } else { "" },
                    owner.structure,
                    owner.generation,
                    owner.operation,
                    built.dest,
                    structure.generation
                )
            };
            if within {
                say(line);
            } else {
                say_every(line);
            }
        }
    }
    if tracker.resets != resets {
        say(|| format!("tracking emptied for room ({} times): earlier structures and slots are not known", tracker.resets));
    }
}

fn copy_detail(list: *const c_void, dest: u64, src: u64, mode: u32) {
    if !detail_room() {
        return;
    }
    let frame = victory_gpu::frames_begun();
    let operation = OPERATION.fetch_add(1, Ordering::Relaxed) + 1;
    let list = list as usize;
    let mut tracker = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    let tracker = tracker.get_or_insert_with(Tracker::default);
    let source = tracker.source(src);
    let slot = source.structure.and_then(|s| s.compacted);
    let held = slot.and_then(|at| {
        let mut b = [0u8; 8];
        read_guest(at as usize, &mut b).then(|| u64::from_le_bytes(b))
    });
    let taken = source.slot_taken();
    tracker.remember(src, Event::Copied { operation, frame, mode, to: dest, held });
    // Mode 1: compaction.
    let now = LastCopy { operation, frame, from: src, to: dest, own: held.filter(|_| !taken) };
    let before = tracker.copied(list, now, mode == 1);
    let line = || {
        format!(
            "op {operation} frame {frame} list {list:#x} copy mode {mode}: {src:#x} to {dest:#x}; source {:?}, its slot {slot:x?} owned now by {:x?}{}, holding {held:x?}",
            source.structure,
            source.owner,
            if taken { " (TAKEN by another build since)" } else { "" }
        )
    };
    if taken {
        say(|| format!("{}; history: {}", line(), tracker.history(src)));
    } else {
        say_every(line);
    }
    // The copy before this one in the list: the title made `room` for it,
    // and its slot (still its own) held `own` at its call. Less room than
    // that: it writes into this one's place, and both were placed by one
    // list in one frame, so both are live.
    if let Some((b, room)) = before
        && let Some(own) = b.own
        && room < rounded(own)
    {
        say(|| {
            format!(
                "op {} frame {frame} list {list:#x}: ROOM: copy of {:#x} to {:#x} was given {room:#x} bytes (to the next destination, op {operation}), its slot held {own:#x} at the call: {:#x} bytes written into the next copy's place; history: {}",
                b.operation,
                b.from,
                b.to,
                rounded(own) - room,
                tracker.history(b.from)
            )
        });
    }
}

/// Observe imports whose real exports have been resolved by the title loader.
/// Use only when binding the main executable, whose DLLs remain mapped through
/// the title's execution.
pub struct WithBvhCapture<'a> {
    pub inner: &'a dyn ImportResolver,
}

impl ImportResolver for WithBvhCapture<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let found = self.inner.resolve(dll, symbol);
        if !dll.eq_ignore_ascii_case(DLL) {
            return found;
        }
        let ImportSymbol::Name { name, .. } = symbol else {
            return found;
        };
        let Resolution::Found {
            address,
            provenance: Provenance::Title,
        } = found
        else {
            return found;
        };
        let (operation, wrapper) = match name.as_str() {
            CTOR => (Operation::Construct, construct as *const () as usize),
            DTOR => (Operation::Destruct, destruct as *const () as usize),
            BUILD => (Operation::Build, build as *const () as usize),
            COPY => (Operation::Copy, copy as *const () as usize),
            PREBUILD => (Operation::Prebuild, prebuild as *const () as usize),
            REHYDRATE => (Operation::Rehydrate, rehydrate as *const () as usize),
            MORTON => (Operation::Morton, morton as *const () as usize),
            _ => return found,
        };
        if address == 0
            || address == wrapper
            || *TARGETS[operation as usize].get_or_init(|| address) != address
        {
            return found;
        }
        Resolution::Found {
            address: wrapper,
            provenance: Provenance::Title,
        }
    }
}

extern "system" fn construct(this: *mut c_void, device: *mut c_void, flag: u8) -> *mut c_void {
    type Real = unsafe extern "system" fn(*mut c_void, *mut c_void, u8) -> *mut c_void;
    let op = Operation::Construct;
    // SAFETY: the resolver matched the exact C++ export signature.
    let result = unsafe { std::mem::transmute::<usize, Real>(op.target())(this, device, flag) };
    op.complete(None, Some(u32::from(flag)), None);
    result
}

extern "system" fn destruct(this: *mut c_void) {
    type Real = unsafe extern "system" fn(*mut c_void);
    let op = Operation::Destruct;
    // SAFETY: the resolver matched the exact C++ export signature.
    unsafe { std::mem::transmute::<usize, Real>(op.target())(this) };
    op.complete(None, None, None);
}

extern "system" fn build(this: *mut c_void, list: *const c_void, count: u32, descs: *const c_void) {
    type Real = unsafe extern "system" fn(*mut c_void, *const c_void, u32, *const c_void);
    let op = Operation::Build;
    if detail() {
        build_detail(list, count, descs);
    }
    // SAFETY: the resolver matched the exact C++ export signature.
    unsafe { std::mem::transmute::<usize, Real>(op.target())(this, list, count, descs) };
    op.complete(Some(count), None, None);
}

extern "system" fn copy(this: *mut c_void, list: *const c_void, dest: u64, src: u64, mode: u32) {
    type Real = unsafe extern "system" fn(*mut c_void, *const c_void, u64, u64, u32);
    let op = Operation::Copy;
    if detail() {
        copy_detail(list, dest, src, mode);
    }
    // SAFETY: the resolver matched the exact C++ export signature.
    unsafe { std::mem::transmute::<usize, Real>(op.target())(this, list, dest, src, mode) };
    op.complete(None, Some(mode), None);
}

extern "system" fn prebuild(
    this: *mut c_void,
    inputs: *const c_void,
    stream: *const c_void,
    out: *mut c_void,
) {
    type Real = unsafe extern "system" fn(*mut c_void, *const c_void, *const c_void, *mut c_void);
    let op = Operation::Prebuild;
    // SAFETY: the resolver matched the exact C++ export signature.
    unsafe { std::mem::transmute::<usize, Real>(op.target())(this, inputs, stream, out) };
    op.complete(None, None, None);
}

extern "system" fn rehydrate(
    this: *mut c_void,
    list: *const c_void,
    count: u32,
    descs: *const c_void,
    sizes: *const u64,
) -> i32 {
    type Real = unsafe extern "system" fn(
        *mut c_void,
        *const c_void,
        u32,
        *const c_void,
        *const u64,
    ) -> i32;
    let op = Operation::Rehydrate;
    // SAFETY: the resolver matched the exact C++ export signature.
    let result =
        unsafe { std::mem::transmute::<usize, Real>(op.target())(this, list, count, descs, sizes) };
    op.complete(Some(count), None, Some(result));
    result
}

extern "system" fn morton(this: *mut c_void, enable: u8) {
    type Real = unsafe extern "system" fn(*mut c_void, u8);
    let op = Operation::Morton;
    // SAFETY: the resolver matched the exact C++ export signature.
    unsafe { std::mem::transmute::<usize, Real>(op.target())(this, enable) };
    op.complete(None, Some(u32::from(enable)), None);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(Resolution);

    impl ImportResolver for Fixed {
        fn resolve(&self, _: &str, _: &ImportSymbol) -> Resolution {
            self.0
        }
    }

    fn symbol(name: &str) -> ImportSymbol {
        ImportSymbol::Name {
            hint: 0,
            name: name.into(),
        }
    }

    fn description(dest: u64, level: u32, postbuild: &[(u64, u32)]) -> (Vec<u8>, Vec<u8>) {
        let mut entries = vec![0u8; postbuild.len() * 0x10];
        for (i, (at, kind)) in postbuild.iter().enumerate() {
            entries[i * 0x10..i * 0x10 + 8].copy_from_slice(&at.to_le_bytes());
            entries[i * 0x10 + 8..i * 0x10 + 12].copy_from_slice(&kind.to_le_bytes());
        }
        let mut desc = vec![0u8; 0x50];
        desc[..8].copy_from_slice(&dest.to_le_bytes());
        desc[8..12].copy_from_slice(&level.to_le_bytes());
        desc[0x10..0x14].copy_from_slice(&3u32.to_le_bytes());
        desc[0x20..0x28].copy_from_slice(&0x1234u64.to_le_bytes());
        desc[0x30..0x34].copy_from_slice(&(postbuild.len() as u32).to_le_bytes());
        let ptr = if postbuild.is_empty() { 0 } else { entries.as_ptr() as u64 };
        desc[0x38..0x40].copy_from_slice(&ptr.to_le_bytes());
        (desc, entries)
    }

    fn built(dest: u64, postbuild: &[(u64, u32)]) -> Built {
        Built { dest, level: 1, elements: 3, source: 0, postbuild: postbuild.to_vec(), unread: 0 }
    }

    #[test]
    fn a_batched_build_description_is_read_by_its_layout() {
        // Two requests, the compacted size second.
        let (desc, _entries) = description(0x96fd_14800, 1, &[(0x95f3_ed980, 3), (0x95f3_ed988, COMPACTED_SIZE)]);
        let built = read_built(desc.as_ptr() as usize).unwrap();
        assert_eq!(
            built,
            Built {
                dest: 0x96fd_14800,
                level: 1,
                elements: 3,
                source: 0x1234,
                postbuild: vec![(0x95f3_ed980, 3), (0x95f3_ed988, COMPACTED_SIZE)],
                unread: 0
            }
        );
        // No requests: no pointer read.
        let (desc, _entries) = description(0x1000, 0, &[]);
        assert_eq!(read_built(desc.as_ptr() as usize).unwrap().postbuild, vec![]);
    }

    #[test]
    fn unreadable_descriptions_and_requests_are_counted_not_dereferenced() {
        assert!(read_built(0).is_none());
        assert!(read_built(0x10).is_none());
        let (mut desc, _entries) = description(0x2000, 1, &[(0x10, COMPACTED_SIZE)]);
        // The requests' pointer leads nowhere.
        desc[0x38..0x40].copy_from_slice(&0x10u64.to_le_bytes());
        let built = read_built(desc.as_ptr() as usize).unwrap();
        assert_eq!((built.postbuild.len(), built.unread), (0, 1));
        // Past the most read.
        desc[0x30..0x34].copy_from_slice(&100u32.to_le_bytes());
        assert_eq!(read_built(desc.as_ptr() as usize).unwrap().unread, 100);
    }

    #[test]
    fn the_compacted_size_slot_is_chosen_by_type() {
        let mut t = Tracker::default();
        let (s, _) = t.build(&built(0xA000, &[(0x10, 3), (0x18, 1), (0x20, COMPACTED_SIZE)]), 1);
        assert_eq!(s.compacted, Some(0x20));
        let (s, _) = t.build(&built(0xB000, &[(0x28, 2)]), 2);
        assert_eq!(s.compacted, None);
    }

    #[test]
    fn a_reused_destination_is_a_new_generation_and_a_build_without_the_size_drops_its_slot() {
        let mut t = Tracker::default();
        let (first, _) = t.build(&built(0xA000, &[(0x20, COMPACTED_SIZE)]), 1);
        let (second, _) = t.build(&built(0xA000, &[(0x30, COMPACTED_SIZE)]), 2);
        assert_eq!((first.generation, second.generation), (1, 2));
        assert_eq!(t.source(0xA000).structure.unwrap().compacted, Some(0x30));
        let (third, _) = t.build(&built(0xA000, &[]), 3);
        assert_eq!((third.generation, third.compacted), (3, None));
        let source = t.source(0xA000);
        assert_eq!((source.structure.unwrap().compacted, source.owner, source.slot_taken()), (None, None, false));
    }

    #[test]
    fn a_reused_slot_names_the_structure_that_held_it() {
        let mut t = Tracker::default();
        t.build(&built(0xA000, &[(0x20, COMPACTED_SIZE)]), 1);
        assert_eq!(t.source(0xA000).slot_taken(), false);
        // Another structure's size goes to the same slot (two lists asking
        // into the same slots in one frame, run 2026-11-30 12:40).
        let (_, previous) = t.build(&built(0xB000, &[(0x20, COMPACTED_SIZE)]), 2);
        assert_eq!(previous, Some(Owner { structure: 0xA000, generation: 1, operation: 1 }));
        // A copy of the first now reads the second's size.
        let source = t.source(0xA000);
        assert!(source.slot_taken());
        assert_eq!(source.owner.unwrap().structure, 0xB000);
        // The same structure built again into its own slot is not a reuse
        // by another, but its earlier generation's copy sees it taken.
        let (_, previous) = t.build(&built(0xB000, &[(0x20, COMPACTED_SIZE)]), 3);
        assert_eq!(previous, None);
        assert!(!t.source(0xB000).slot_taken());
    }

    #[test]
    fn a_slot_taken_within_one_batch_is_seen() {
        // Two structures of one batched build (one operation, both generation
        // 1) given the same slot: the first's size is not in it.
        let mut t = Tracker::default();
        t.build(&built(0xA000, &[(0x20, COMPACTED_SIZE)]), 7);
        let (_, previous) = t.build(&built(0xB000, &[(0x20, COMPACTED_SIZE)]), 7);
        assert_eq!(previous.map(|o| o.structure), Some(0xA000));
        assert!(t.source(0xA000).slot_taken());
        assert!(!t.source(0xB000).slot_taken());
    }

    #[test]
    fn the_room_of_a_copy_is_the_distance_to_the_next_in_its_list_and_frame() {
        let mut t = Tracker::default();
        let first = LastCopy { operation: 1, frame: 5, from: 0xA000, to: 0x10_0000, own: Some(0x4400) };
        assert_eq!(t.copied(7, first, true), None);
        // Another list in between does not count.
        assert_eq!(t.copied(8, LastCopy { to: 0x90_0000, ..first }, true), None);
        let second = LastCopy { operation: 2, frame: 5, from: 0xB000, to: 0x10_3b00, own: Some(0x100) };
        assert_eq!(t.copied(7, second, true), Some((first, 0x3b00)));
        assert!(0x3b00 < rounded(0x4400));
        // The next frame, or after a copy that is not a compaction: no room.
        assert_eq!(t.copied(7, LastCopy { frame: 6, to: 0x10_4000, ..second }, true), None);
        assert_eq!(t.copied(7, LastCopy { frame: 6, to: 0x10_5000, ..second }, false), None);
        assert_eq!(t.copied(7, LastCopy { frame: 6, to: 0x10_6000, ..second }, true), None);
        // Backwards or far apart: not one allocation after another.
        t.copied(9, LastCopy { to: 0x20_0000, ..first }, true);
        assert_eq!(t.copied(9, LastCopy { to: 0x10_0000, ..first }, true), None);
        t.copied(10, first, true);
        assert_eq!(t.copied(10, LastCopy { to: first.to + ROOM_MOST + 1, ..first }, true), None);
        assert_eq!((rounded(0x5180), rounded(0x3b00)), (0x5200, 0x3b00));
    }

    #[test]
    fn a_structures_history_names_its_builds_slot_and_copies() {
        let mut t = Tracker::default();
        assert!(t.history(0xA000).starts_with("(no history"));
        for i in 0..HISTORY as u64 + 2 {
            t.remember(0xA000, Event::Built { operation: i, frame: i, list: 1, generation: i + 1, slot: Some(0x20) });
        }
        t.remember(0xA000, Event::SlotTaken { operation: 98, frame: 9, by: 0xB000 });
        t.remember(0xA000, Event::Copied { operation: 99, frame: 9, mode: 1, to: 0xF000, held: Some(0x1300) });
        let h = t.history(0xA000);
        assert_eq!(h.matches('[').count(), HISTORY);
        assert!(h.contains("[op 98 frame 9: its slot taken by 0xb000]"), "{h}");
        assert!(h.ends_with("[op 99 frame 9: copied (mode 1) to 0xf000, slot held Some(1300)]"), "{h}");
    }

    #[test]
    fn the_tracking_is_bounded() {
        let mut t = Tracker::default();
        for i in 0..TRACKED as u64 + 1 {
            t.build(&built(0x1_0000 + i * 256, &[(0x10_0000 + i * 8, COMPACTED_SIZE)]), i + 1);
        }
        assert_eq!(t.resets, 1);
        assert!(t.structures.len() <= TRACKED && t.slots.len() <= TRACKED);
    }

    #[test]
    fn leaves_missing_host_unknown_and_unrelated_imports_alone() {
        let host = Resolution::Found {
            address: 9,
            provenance: Provenance::Host,
        };
        let title = Resolution::Found {
            address: 9,
            provenance: Provenance::Title,
        };
        for (found, dll, name) in [
            (Resolution::Missing, DLL, CTOR),
            (host, DLL, CTOR),
            (title, DLL, "UnknownBuilderExport"),
            (title, "Other.dll", CTOR),
        ] {
            let wrapping = WithBvhCapture {
                inner: &Fixed(found),
            };
            assert_eq!(wrapping.resolve(dll, &symbol(name)), found);
        }
    }

    #[test]
    fn rehydrate_forwards_arguments_result_and_last_error() {
        static ARGS: OnceLock<[usize; 5]> = OnceLock::new();

        extern "system" fn real(
            this: *mut c_void,
            list: *const c_void,
            count: u32,
            descs: *const c_void,
            sizes: *const u64,
        ) -> i32 {
            let _ = ARGS.set([
                this as usize,
                list as usize,
                count as usize,
                descs as usize,
                sizes as usize,
            ]);
            // SAFETY: this touches only this thread's last error.
            unsafe { SetLastError(37) };
            -87
        }

        let address = real as *const () as usize;
        let title = Resolution::Found {
            address,
            provenance: Provenance::Title,
        };
        let wrapping = WithBvhCapture {
            inner: &Fixed(title),
        };
        let wrapped = Resolution::Found {
            address: rehydrate as *const () as usize,
            provenance: Provenance::Title,
        };
        assert_ne!(wrapped, title);
        assert_eq!(
            wrapping.resolve("xboxbvhbuilder.dll", &symbol(REHYDRATE)),
            wrapped
        );
        assert_eq!(rehydrate(1 as _, 2 as _, 3, 4 as _, 5 as _), -87);
        // SAFETY: this reads only this thread's own last error.
        assert_eq!(unsafe { GetLastError() }, 37);
        assert_eq!(ARGS.get(), Some(&[1, 2, 3, 4, 5]));
        assert_eq!(
            CALLS[Operation::Rehydrate as usize].load(Ordering::Relaxed),
            1
        );
    }
}
