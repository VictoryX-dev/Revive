//! Buffers of streamed memory on the card: pieces of the layer's own
//! buffers, named by addresses of the layer's.
//!
//! **What the title does.** A buffer object (`rage_gpu_buffer`) holds its
//! CPU memory at +0x18 and the address the GPU reads at +0x38 (for bind & 4
//! a constant-view record made from it). The title's `gbuf_create_resource`
//! is the one writer of both for the buffers it creates and those placed in
//! a streamed resource; on the console the two are the same bytes. The
//! streaming allocator's arena (`crate::pager`) holds the system copy of
//! every streamed buffer: the bytes the loader read, final from the place
//! to the release (`crate::streamed`), and a vertex copy's bytes, written
//! at each of its fills.
//!
//! **What is done with it.** The front end replaces `gbuf_create_resource`
//! (`apps/victory` `pieces.rs`): a buffer whose memory lies in the arena
//! gets a piece here ([`make`]), its +0x18 stays the system copy and its
//! +0x38 is the piece's address, and the title's readers of +0x38 as a GPU
//! address (the root view setters, the ray-tracing geometry, its views and
//! resource objects, made from it by the title's own callers) name the
//! piece. Its readers of +0x18 as one are rewritten to read +0x38.
//!
//! - **The address.** A range the front end reserves beside the arena at
//!   start-up, by the same call, and never backs with memory ([`open`]): a
//!   piece's address is a number under the title's 40 bits, held wherever
//!   the title and the layer hold a title address (views, records, the
//!   raw-view directory), told apart by a range test ([`holds`]), and a CPU
//!   access through one faults at once. Each [`LARGE`] bytes of the range
//!   is a slot: a large buffer's, or one of an own buffer's.
//! - **The buffers.** Large buffers: buffers on the card of [`LARGE`]
//!   bytes (one raw-view section, `crate::memory`), which shaders may write
//!   (the compute graph's constants are written by programs), made as they
//!   are needed; pieces take their first [`LARGE`] - [`TAIL`] bytes, so a
//!   read rounded up past a piece at the end (a constant view's size to
//!   256, the packed indices' estimate) stays inside the buffer. A piece
//!   over half of one gets a committed buffer of its own, of its size and
//!   the tail.
//! - **A large buffer's memory** is where its pieces lie. The buffer is a
//!   reserved one (`crate::sparse`, class `Geometry`), its memory mapped in
//!   chunks of [`CHUNK`]: a piece holds the chunks it lies on from its
//!   making until its space is free again, and a chunk no piece holds is
//!   unmapped after the reserved buffers' idle time. So the card holds the
//!   pieces' bytes on [`CHUNK`], not [`LARGE`] bytes a buffer: a drive as a
//!   Series S had 611 MB of pieces in four large buffers, 1,024 MB. Pieces
//!   are placed first fit, which keeps them low and the chunks few. Where
//!   the host cannot do it (`crate::sparse` has from which tier and why)
//!   the buffer is committed whole.
//! - **A piece** is a range of one: on 256 bytes (a constant view's
//!   alignment), its length the buffer's count times stride rounded up to
//!   256. Free space per large buffer: a first-fit list in 256-byte units.
//! - **Bytes up.** At the making the system copy's bytes are read into
//!   upload memory on the making thread (a placed buffer's are final then);
//!   a vertex copy's go up again at each fill ([`filled`]). The copies go
//!   to the copy queue ahead of the next host submission, which runs behind
//!   them (`Host::pieces_send`, [`take`]). Upload bytes waiting are bounded
//!   ([`MOST`]): a making past the bound waits for a submission to take
//!   them, at most a second. The table's lock protects the table: upload
//!   memory is made with no lock held and installed under the lock
//!   afterwards ([`upload`]).
//! - **A piece lives as long as its buffer object.** It is made where the
//!   title makes the object's resource (`gbuf_create_resource`) and
//!   released where the title ends it: `gbuf_release`, which every buffer
//!   class's destructor reaches while the object has memory or a resource,
//!   and which the title also calls on an object it will make again
//!   ([`ended`], told by the front end's detour). Some placed objects the
//!   title never ends: their headers are file data in a chunk, gone when
//!   the chunk is used again.
//!   Those are released
//!   with the system copy: every piece whose system range meets memory the
//!   streaming allocator takes back, a block or a small page's slots
//!   (`crate::pager`, [`released`]), whatever the memory was handed out
//!   for. A released piece's space, and an own buffer's slots, are free
//!   again once the host submissions started before the release have
//!   finished. The title releases memory and waits for no GPU work, and
//!   nothing of its ties a release to the lists that name the buffer:
//!   a list it recorded before a release and sends after the rest reads
//!   what the space holds by then, as the console's card reads memory the
//!   title has freed.
//! - **Several buffer objects over the same bytes.** The title makes more
//!   than one buffer object over one range, or over a part of another's (a
//!   geometry's vertex buffer and its meshlet descriptors' buffers; the
//!   instance lists of map data, each a part of the data another object
//!   holds). Each object has a piece of its own, with the bytes as they
//!   are at its making: nothing is concluded from two objects' addresses
//!   meeting, as nothing tells whether the earlier one is still the
//!   title's. The title's CPU code writes no placed buffer's bytes after
//!   the load, so the copies are equal; a program's write through one
//!   object is not seen through another (the compute graph's constants,
//!   the one place the title does that, name their source's piece:
//!   [`alias_source`]). The makings over bytes a live piece has are
//!   counted, with those bytes.
//! - **Found** by address (a bind; the layer's reads, [`system`]), by
//!   system range (the release, the fills) and by buffer object (the
//!   compute graph's constants, [`alias_source`]).
//!
//! **A bind.** Each large or own buffer has one host copy object
//! (`Shadow::pieces`), owned (the card's memory is the only holder) and
//! never refreshed; `crate::shadow` `found` answers an address in the range
//! with it ([`answer`]) before anything else, so every path that reaches
//! the card through a title address serves pieces with no change. Shader
//! writes declared into one mark the piece ([`gpu_written`]): it is the
//! GPU's from then on, and nothing is copied back.
//!
//! **Where the layer itself reads or writes memory at an address it was
//! given**, a piece's address is not memory. A read goes to the piece's
//! system copy ([`readable`]), counted when a program was declared to
//! write the piece; a write is refused and counted ([`refused`]); none is
//! expected. A copy to or from a piece is made on the card (`crate::list`
//! `copy_owned`).
//!
//! Diagnostics builds count it in the frame lines ([`report`]), with the
//! title's premises the design rests on.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::shadow::Shadow;

/// A large buffer's bytes, and a slot of the address range.
pub(crate) const LARGE: u64 = 256 << 20;
/// The bytes at the end of every buffer no piece takes.
const TAIL: u64 = 1 << 20;
/// A piece's alignment and unit.
const UNIT: u64 = 256;
/// The units of a large buffer pieces may take.
const UNITS: u32 = ((LARGE - TAIL) / UNIT) as u32;
/// A piece over this many bytes gets a buffer of its own.
const OWN: u64 = LARGE / 2;
/// The bytes of a large buffer that get their memory together: 2 MiB on a tight
/// card (`crate::heaps::geometry_tight`), else 4 MiB; `VICTORYX_GEOMETRY_CHUNK_MB`
/// (`1`, `2`, or `4`) overrides. Latched once per run.
const CHUNK: u64 = 4 << 20;
const TIGHT_CHUNK: u64 = 2 << 20;

fn parse_geometry_chunk(raw: Option<&str>, tight: bool) -> u64 {
    match raw.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(mb @ (1 | 2 | 4)) => mb << 20,
        _ if tight => TIGHT_CHUNK,
        _ => CHUNK,
    }
}

pub(crate) fn geometry_sizing() -> (u64, bool) {
    static SIZING: std::sync::OnceLock<(u64, bool)> = std::sync::OnceLock::new();
    *SIZING.get_or_init(|| {
        let tight = crate::heaps::geometry_tight();
        let chunk = parse_geometry_chunk(std::env::var("VICTORYX_GEOMETRY_CHUNK_MB").ok().as_deref(), tight);
        tracing::info!(
            chunk_mb = chunk >> 20,
            tight,
            "streamed geometry: tile chunk size chosen (VICTORYX_GEOMETRY_CHUNK_MB=1|2|4 overrides)"
        );
        (chunk, tight)
    })
}
/// Upload memory is cut from buffers of this size; a request over
/// [`OWN_UPLOAD`] gets a buffer of its own.
const UPLOAD: u64 = 32 << 20;
/// [`UPLOAD`] on a UMA host (ported from neon-agi/tequila `3b383a4`,
/// GPL-3.0-or-later).
const UPLOAD_UMA: u64 = 16 << 20;

/// The bytes of an upload buffer on a UMA host or not.
fn upload_bytes(uma: bool) -> u64 {
    if uma { UPLOAD_UMA } else { UPLOAD }
}
const OWN_UPLOAD: u64 = 8 << 20;
/// The most upload bytes that wait for a submission before a making waits.
const MOST: u64 = 256 << 20;
/// The arena's bytes one entry of the index by system copy stands for.
const REACH: usize = 1 << 16;

/// The reserved range: start and length (0 before [`open`]).
static RANGE: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The address range `[base, base + len)` was reserved for pieces (by the
/// front end, beside the arena, before the title runs).
pub fn open(base: usize, len: usize) {
    let slots = len as u64 / LARGE;
    RANGE[0].store(base as u64, Relaxed);
    RANGE[1].store(slots * LARGE, Relaxed);
    *SHADOWS.write().unwrap_or_else(|e| e.into_inner()) = vec![None; slots as usize];
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{:#x}", slots * LARGE),
        slots,
        "pieces: buffers of streamed memory are named by addresses in this range"
    );
}

/// The address range could not be reserved: no buffer gets a piece (said).
pub fn not_reserved(len: usize) {
    tracing::warn!(
        len = format_args!("{len:#x}"),
        "pieces: their address range could not be reserved; streamed buffers are served from title memory"
    );
}

/// Whether `[at, at + len)` starts in the range of pieces' addresses.
#[inline]
pub fn holds(at: u64, len: u64) -> bool {
    let _ = len;
    let (base, size) = (RANGE[0].load(Relaxed), RANGE[1].load(Relaxed));
    at.wrapping_sub(base) < size
}

/// The classes of buffer objects a piece is counted by: the vtables of a
/// buffer placed in a streamed resource (`gbuf_place_from_resource`) and of
/// a vertex buffer (`gbuf_vertex_buffer_create`; in the arena, a vertex
/// copy's). Set by the front end before the title runs.
static CLASSES: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

pub fn classes(placed: usize, vertex: usize) {
    CLASSES[0].store(placed, Relaxed);
    CLASSES[1].store(vertex, Relaxed);
}

/// A piece's kind, by its buffer object's class; for the report only.
/// The class of placed buffers is also that of the title's plain buffer
/// objects whose bind has no vertex, index or constant bit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Placed = 0,
    VertexCopy = 1,
    Other = 2,
}

#[cfg(feature = "diagnostics")]
const KINDS: [&str; 3] = ["placed", "vertex copy", "other"];

fn kind_of(vtable: usize) -> Kind {
    if vtable != 0 && vtable == CLASSES[0].load(Relaxed) {
        Kind::Placed
    } else if vtable != 0 && vtable == CLASSES[1].load(Relaxed) {
        Kind::VertexCopy
    } else {
        Kind::Other
    }
}

/// Inline cache capacity per [`Piece`] for slice BLAKE3 digests (`(sub_offset, len) -> [u8; 32]`).
const PIECE_DIGEST_SLOTS: usize = 4;

/// Chunk size for in-place `safecopy` hashing in [`immutable_slice_blake3`].
const SLICE_HASH_CHUNK: usize = 64 << 10;

/// Proof token naming an immutable byte subrange `[sub_offset, sub_offset + len)` inside a
/// single live, unwritten [`Kind::Placed`] piece at a specific [`Piece::fill_gen`] epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PieceToken {
    pub piece_id: u64,
    pub sub_offset: u64,
    pub len: u64,
    pub fill_gen: u64,
}

#[derive(Clone, Copy)]
struct CachedSliceDigest {
    sub_offset: u64,
    len: u64,
    digest: [u8; 32],
}

struct Piece {
    /// Which making this is (a copy queued for an older one is dropped).
    id: u64,
    /// The slot of its buffer, its offset there and its bytes (on 256).
    slot: u32,
    offset: u64,
    len: u64,
    /// The system copy: the buffer object's memory, and the bytes it uses
    /// (count x stride).
    system: usize,
    used: usize,
    object: usize,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    bind: u16,
    kind: Kind,
    /// A program was declared to write it.
    written: bool,
    /// Incremented on every [`filled`] mutation meeting this piece's system range so any
    /// prior [`PieceToken`] is invalidated immediately.
    fill_gen: u64,
    /// Small inline ring cache of BLAKE3 digests for sub-slices of this piece.
    digests: [Option<CachedSliceDigest>; PIECE_DIGEST_SLOTS],
    digest_next: u8,
    /// The chunks of its buffer it lies on, where the buffer is a reserved
    /// one: they keep their memory while this is held.
    span: Option<crate::sparse::Span>,
    /// A bind was answered from it (diagnostics).
    #[cfg(feature = "diagnostics")]
    bound: bool,
}

impl Piece {
    fn meets(&self, a: usize, b: usize) -> bool {
        self.system < b && a < self.system + self.used.max(1)
    }

    #[inline]
    fn is_immutable_placed(&self) -> bool {
        self.kind == Kind::Placed && !self.written
    }

    #[inline]
    fn cached_digest(&self, sub_offset: u64, len: u64) -> Option<[u8; 32]> {
        self.digests
            .iter()
            .flatten()
            .find_map(|e| (e.sub_offset == sub_offset && e.len == len).then_some(e.digest))
    }

    #[inline]
    fn store_digest(&mut self, sub_offset: u64, len: u64, digest: [u8; 32]) {
        if let Some(slot) = self
            .digests
            .iter_mut()
            .flatten()
            .find(|e| e.sub_offset == sub_offset && e.len == len)
        {
            slot.digest = digest;
            return;
        }
        let idx = usize::from(self.digest_next) % PIECE_DIGEST_SLOTS;
        self.digests[idx] = Some(CachedSliceDigest { sub_offset, len, digest });
        self.digest_next = ((idx + 1) % PIECE_DIGEST_SLOTS) as u8;
    }

    #[inline]
    fn clear_digests(&mut self) {
        self.digests = [None; PIECE_DIGEST_SLOTS];
        self.digest_next = 0;
    }
}

mod free_units;
use free_units::FreeUnits;

/// A buffer of pieces: a large one (its free units) or one of its own.
struct Buffer {
    resource: ID3D12Resource,
    /// The slots it takes.
    slots: u32,
    free: Option<FreeUnits>,
    /// A large buffer that is a reserved one: its memory follows its
    /// pieces' spans.
    sparse: Option<Arc<crate::sparse::Sparse>>,
}

/// What waits for the submissions started at a release to finish.
enum Rest {
    /// Units of a large buffer, with the chunks the piece held: a list
    /// started before the release may still read them.
    Units(u32, u32, u32, Option<crate::sparse::Span>),
    /// An own buffer's slots.
    Own(u32),
}

struct Upload {
    buffer: ID3D12Resource,
    data: *mut u8,
    used: u64,
}

/// Objects removed from `State` during [`State::settle`] to be dropped
/// after releasing `STATE` (and offloaded to `vx-reaper` on the submit path).
#[allow(dead_code)]
enum SettledDrop {
    Span(crate::sparse::Span),
    Buffer(Buffer),
}
// SAFETY: `ID3D12Resource`, `Sparse`, and `Span` are free-threaded / Send.
unsafe impl Send for SettledDrop {}

#[derive(Default)]
struct State {
    /// By first slot.
    buffers: BTreeMap<u32, Buffer>,
    /// Slots taken, by any buffer.
    taken: Vec<bool>,
    /// By address.
    pieces: BTreeMap<u64, Piece>,
    /// By unique monotonic [`Piece::id`] (`id -> address`) for O(1) [`PieceToken`] revalidation.
    by_id: crate::host::FastMap<u64, u64>,
    /// By each [`REACH`] bytes of the arena its system copy meets (pieces'
    /// system ranges may meet each other's).
    by_system: crate::host::FastMap<usize, Vec<u64>>,
    /// A buffer object's piece.
    by_object: crate::host::FastMap<usize, u64>,
    resting: VecDeque<(u64, Rest)>,
    /// Copies waiting for the next submission, and their bytes.
    copies: Vec<crate::host::CopyUp>,
    bytes: u64,
    upload: Option<Upload>,
    next_id: u64,
    large_made: u64,
    own_made: u64,
}
// SAFETY: D3D12 objects are free-threaded; the upload mapping is written
// only by the thread that cut its range.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Lock-free mirrors of `State::copies` non-empty and the earliest
/// `State::resting` submission number so [`take`] skips `STATE` when idle.
static HAS_COPIES: AtomicBool = AtomicBool::new(false);
static NEXT_REST: AtomicU64 = AtomicU64::new(u64::MAX);
/// Signalled when a submission took what waited.
static DRAINED: Condvar = Condvar::new();

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The host copy object of each slot (an own buffer's in each of its
/// slots), read at every bind without the state's lock.
static SHADOWS: RwLock<Vec<Option<Arc<Shadow>>>> = RwLock::new(Vec::new());

fn slot_of(address: u64) -> u32 {
    ((address - RANGE[0].load(Relaxed)) / LARGE) as u32
}

fn slot_address(slot: u32) -> u64 {
    RANGE[0].load(Relaxed) + u64::from(slot) * LARGE
}

impl State {
    /// The piece holding `address`.
    fn at(&self, address: u64) -> Option<(&u64, &Piece)> {
        self.pieces.range(..=address).next_back().filter(|(a, p)| address < **a + p.len.max(UNIT))
    }

    /// Live pieces whose system range meets `[a, b)`, by address.
    fn meeting(&self, a: usize, b: usize) -> Vec<u64> {
        let mut found = Vec::new();
        for part in a / REACH..=(b.max(a + 1) - 1) / REACH {
            let Some(there) = self.by_system.get(&part) else { continue };
            found.extend(there.iter().copied().filter(|address| self.pieces.get(address).is_some_and(|p| p.meets(a, b))));
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    /// What waited for submissions that have now finished is free again.
    /// Returns detached buffers/spans so the caller drops them outside `STATE`.
    fn settle(&mut self) -> Vec<SettledDrop> {
        let finished = crate::host::submissions().1;
        let mut dropped = Vec::new();
        while self.resting.front().is_some_and(|r| r.0 <= finished) {
            let Some((_, rest)) = self.resting.pop_front() else { break };
            add(SETTLED, 1);
            match rest {
                Rest::Units(slot, first, n, span) => {
                    if let Some(free) = self.buffers.get_mut(&slot).and_then(|b| b.free.as_mut()) {
                        free.give(first, n);
                    }
                    if let Some(span) = span {
                        dropped.push(SettledDrop::Span(span));
                    }
                }
                Rest::Own(slot) => {
                    if let Some(b) = self.buffers.remove(&slot) {
                        let mut shadows = SHADOWS.write().unwrap_or_else(|e| e.into_inner());
                        for s in slot..slot + b.slots {
                            self.taken[s as usize] = false;
                            if let Some(e) = shadows.get_mut(s as usize) {
                                *e = None;
                            }
                        }
                        // Views staged there answer no more.
                        let start = slot_address(slot);
                        crate::descriptor::stage::changed(start, start + u64::from(b.slots) * LARGE);
                        // Lists not yet run that still hold the host copy
                        // keep the buffer; drop outside `STATE`.
                        dropped.push(SettledDrop::Buffer(b));
                    }
                }
            }
        }
        NEXT_REST.store(self.resting.front().map_or(u64::MAX, |r| r.0), Ordering::Release);
        dropped
    }

    /// The first run of `n` free slots.
    fn free_slots(&self, n: u32) -> Option<u32> {
        let mut run = 0;
        for (i, &t) in self.taken.iter().enumerate() {
            run = if t { 0 } else { run + 1 };
            if run == n {
                return Some(i as u32 + 1 - n);
            }
        }
        None
    }

    /// A buffer of `slots` slots, `size` bytes, its host copy over its
    /// slots' addresses; `large` with all its units free.
    fn new_buffer(&mut self, slots: u32, size: u64, large: bool) -> Option<u32> {
        if self.taken.is_empty() {
            self.taken = vec![false; (RANGE[1].load(Relaxed) / LARGE) as usize];
        }
        let Some(slot) = self.free_slots(slots) else {
            add(NO_SLOT, 1);
            said_once(&SAID_SLOTS, "pieces: their address range is full; buffers made from now on are served from title memory (said once; counted)");
            return None;
        };
        let host = crate::host::host()?;
        // A large buffer is a reserved one where the host can (module
        // comment): in the common state, as a committed one is.
        let sparse = if large {
            let sparse = crate::sparse::Sparse::new(
                size,
                geometry_sizing().0,
                windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COMMON,
                crate::sparse::Class::Geometry,
            );
            if sparse.is_none() {
                crate::sparse::whole(crate::sparse::Class::Geometry);
            }
            sparse
        } else {
            None
        };
        let resource = match &sparse {
            Some(s) => {
                crate::host::note_buffer("streamed geometry's pieces, reserved", s.resource(), size);
                Some(s.resource().clone())
            }
            None => host.uav_buffer(crate::hostmem::Pool::Geometry, size),
        };
        let Some(resource) = resource else {
            add(NO_BUFFER, 1);
            said_once(&SAID_BUFFER, "pieces: no buffer on the card for more pieces; buffers made from now on are served from title memory (said once; counted)");
            return None;
        };
        let start = slot_address(slot);
        crate::host::name(&resource, || {
            format!("pieces {start:#x}+{size:#x}, {}", if large { "large" } else { "a piece's own" })
        });
        let shadow = Arc::new(Shadow::pieces(resource.clone(), start, size));
        {
            let mut shadows = SHADOWS.write().unwrap_or_else(|e| e.into_inner());
            for s in slot..slot + slots {
                self.taken[s as usize] = true;
                if let Some(e) = shadows.get_mut(s as usize) {
                    *e = Some(shadow.clone());
                }
            }
            crate::descriptor::stage::changed(start, start + u64::from(slots) * LARGE);
        }
        let free = large.then(|| FreeUnits::new(UNITS));
        self.buffers.insert(slot, Buffer { resource, slots, free, sparse });
        if large {
            self.large_made += 1;
            add(LARGE_MADE, 1);
        } else {
            self.own_made += 1;
            add(OWN_MADE, 1);
        }
        Some(slot)
    }

    /// Room for a piece of `len` bytes: its slot and offset, and the chunks
    /// it holds of a reserved buffer. `None` too (counted with no buffer)
    /// where the card has no memory for a chunk it needs.
    fn room(&mut self, len: u64) -> Option<(u32, u64, Option<crate::sparse::Span>)> {
        if len > OWN {
            let size = (len + TAIL).next_multiple_of(1 << 16);
            let slot = self.new_buffer(size.div_ceil(LARGE) as u32, size, false)?;
            return Some((slot, 0, None));
        }
        let n = (len / UNIT) as u32;
        let mut found = None;
        for (&slot, b) in &mut self.buffers {
            let Some(free) = b.free.as_mut() else { continue };
            if let Some(first) = free.take(n) {
                found = Some((slot, first));
                break;
            }
        }
        let (slot, first) = match found {
            Some(found) => found,
            None => {
                let slot = self.new_buffer(1, LARGE, true)?;
                let free = self.buffers.get_mut(&slot)?.free.as_mut()?;
                (slot, free.take(n)?)
            }
        };
        let offset = u64::from(first) * UNIT;
        let b = self.buffers.get_mut(&slot)?;
        let span = match &b.sparse {
            Some(sparse) => match sparse.span(offset, len) {
                Some(span) => Some(span),
                None => {
                    if let Some(free) = b.free.as_mut() {
                        free.give(first, n);
                    }
                    add(NO_BUFFER, 1);
                    return None;
                }
            },
            None => None,
        };
        Some((slot, offset, span))
    }

    /// The piece at `address` is released: its space rests until the
    /// submissions started now have finished, and the staged views' entries
    /// of the views the title made of it end
    /// (`crate::descriptor::stage::left`).
    fn release(&mut self, address: u64) {
        let Some(p) = self.pieces.remove(&address) else { return };
        self.by_id.remove(&p.id);
        crate::descriptor::stage::left(address, address + p.len.max(1));
        for part in p.system / REACH..=(p.system + p.used.max(1) - 1) / REACH {
            if let Some(there) = self.by_system.get_mut(&part) {
                there.retain(|&a| a != address);
                if there.is_empty() {
                    self.by_system.remove(&part);
                }
            }
        }
        if self.by_object.get(&p.object) == Some(&address) {
            self.by_object.remove(&p.object);
        }
        let started = crate::host::submissions().0;
        let own = self.buffers.get(&p.slot).is_some_and(|b| b.free.is_none());
        let rest = if own { Rest::Own(p.slot) } else { Rest::Units(p.slot, (p.offset / UNIT) as u32, (p.len / UNIT) as u32, p.span) };
        self.resting.push_back((started, rest));
        NEXT_REST.store(self.resting.front().map_or(u64::MAX, |r| r.0), Ordering::Release);
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_piece(
        &mut self,
        address: u64,
        slot: u32,
        offset: u64,
        plen: u64,
        system: usize,
        len: usize,
        object: usize,
        bind: u16,
        kind: Kind,
        span: Option<crate::sparse::Span>,
    ) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.pieces.insert(
            address,
            Piece {
                id,
                slot,
                offset,
                len: plen,
                system,
                used: len,
                object,
                bind,
                kind,
                written: false,
                fill_gen: 0,
                digests: [None; PIECE_DIGEST_SLOTS],
                digest_next: 0,
                span,
                #[cfg(feature = "diagnostics")]
                bound: false,
            },
        );
        self.by_id.insert(id, address);
        for part in system / REACH..=(system + len.max(1) - 1) / REACH {
            self.by_system.entry(part).or_default().push(address);
        }
        self.by_object.insert(object, address);
        id
    }

    /// Resolves `[at, at + len)` to `(PieceToken, system_addr)` iff the entire byte range lies
    /// strictly inside `[piece_addr, piece_addr + piece.used)` of a single live, unwritten
    /// [`Kind::Placed`] piece.
    fn immutable_token_at(&self, at: u64, len: u64) -> Option<(PieceToken, u64)> {
        if len == 0 {
            return None;
        }
        let _ = at.checked_add(len)?;
        let (piece_addr, p) = self.at(at)?;
        if !p.is_immutable_placed() {
            return None;
        }
        let sub_offset = at - *piece_addr;
        let end = sub_offset.checked_add(len)?;
        if end > p.used as u64 {
            return None;
        }
        let sys_at = (p.system as u64).checked_add(sub_offset)?;
        Some((
            PieceToken {
                piece_id: p.id,
                sub_offset,
                len,
                fill_gen: p.fill_gen,
            },
            sys_at,
        ))
    }

    /// O(1) validation that `tok` still names the same live, unwritten, un-refilled
    /// [`Kind::Placed`] piece.
    #[inline]
    fn is_token_valid(&self, tok: PieceToken) -> bool {
        if tok.len == 0 {
            return false;
        }
        let Some(&addr) = self.by_id.get(&tok.piece_id) else {
            return false;
        };
        let Some(p) = self.pieces.get(&addr) else {
            return false;
        };
        p.id == tok.piece_id
            && p.is_immutable_placed()
            && p.fill_gen == tok.fill_gen
            && tok.sub_offset.checked_add(tok.len).is_some_and(|end| end <= p.used as u64)
    }

    /// `len` bytes of upload memory, cut from the current upload buffer, or
    /// what must be made first. `made`, memory made for an earlier `Want`
    /// of the same `len`: a buffer of its own is taken; an upload buffer
    /// replaces the current one only if that still lacks room. What is not
    /// used any more (the made buffer, or the one it replaced) is handed
    /// back, to be let go after the lock.
    fn cut(&mut self, len: u64, made: Option<Made>) -> Result<(Cut, Option<Made>), Want> {
        if len > OWN_UPLOAD {
            return match made {
                Some(Made::Own(buffer, data)) => Ok(((buffer, 0, data), None)),
                _ => Err(Want::Own(len)),
            };
        }
        let len16 = len.next_multiple_of(16);
        let spare = if self.upload.as_ref().is_none_or(|a| a.used + len16 > upload_bytes(crate::host::uma_opt())) {
            match made {
                Some(Made::Upload(a)) => self.upload.replace(a).map(Made::Upload),
                _ => return Err(Want::Upload),
            }
        } else {
            made
        };
        let a = self.upload.as_mut().ok_or(Want::Upload)?;
        let at = a.used;
        a.used += len16;
        // SAFETY: inside the upload buffer's mapping ([`upload_bytes`]).
        Ok(((a.buffer.clone(), at, unsafe { a.data.add(at as usize) }), spare))
    }
}

/// Upload memory a cut lacks ([`State::cut`]): a buffer of its own of that
/// many bytes, or a new upload buffer.
enum Want {
    Own(u64),
    Upload,
}

/// Upload memory made for a [`Want`], with no lock held ([`make_upload`]).
enum Made {
    Own(ID3D12Resource, *mut u8),
    Upload(Upload),
}

/// A cut of upload memory: the buffer, the offset in it, where the CPU
/// writes the bytes.
type Cut = (ID3D12Resource, u64, *mut u8);

/// The upload memory `want` asks for. Called with no lock held: a creation
/// is a driver call.
fn make_upload(want: Want) -> Option<Made> {
    let host = crate::host::host()?;
    Some(match want {
        Want::Own(len) => {
            let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, len)?;
            Made::Own(buffer, data)
        }
        Want::Upload => {
            let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, upload_bytes(crate::host::uma_opt()))?;
            crate::host::name(&buffer, || "the pieces' upload memory".into());
            Made::Upload(Upload { buffer, data, used: 0 })
        }
    })
}

/// `len` bytes of upload memory: the buffer, the offset in it, where the
/// CPU writes them. `STATE` protects the table only: memory to be made (a
/// new upload buffer, or a buffer of its own over [`OWN_UPLOAD`]) is made
/// with the lock let go ([`make_upload`]), so that a submission's [`take`]
/// is not held up by a creation; then the lock is taken again and the cut
/// made with the new memory, which replaces the current buffer only if that
/// still lacks room (another cut may have made one meanwhile; the spare is
/// let go after the lock).
fn upload(len: u64) -> Option<Cut> {
    let want = {
        let mut g = state();
        match g.get_or_insert_with(State::default).cut(len, None) {
            Ok((cut, _)) => return Some(cut),
            Err(want) => want,
        }
    };
    let made = make_upload(want)?;
    let mut g = state();
    let (cut, spare) = g.get_or_insert_with(State::default).cut(len, Some(made)).ok()?;
    drop(g);
    drop(spare);
    Some(cut)
}

static SAID_SLOTS: std::sync::Once = std::sync::Once::new();
static SAID_BUFFER: std::sync::Once = std::sync::Once::new();
static SAID_UPLOAD: std::sync::Once = std::sync::Once::new();

fn said_once(once: &'static std::sync::Once, text: &'static str) {
    once.call_once(|| tracing::warn!("{text}"));
}

/// The title creates buffer object `object` (its vtable `vtable`, bind
/// `bind`) over `len` bytes of memory at `system` (`gbuf_create_resource`,
/// replaced by the front end). Memory in the arena gets a piece: its
/// address, which the object's +0x38 holds from now on, its bytes as they
/// are now on their way up. None for memory outside the arena, and
/// (counted) when the card or the range has no room: the buffer is then
/// served from title memory as any other.
pub fn make(object: usize, vtable: usize, system: usize, len: usize, bind: u16) -> Option<u64> {
    if RANGE[1].load(Relaxed) == 0 {
        return None;
    }
    if !crate::pager::in_arena(system, len.max(1)) {
        // The object was made before, over memory in the arena, and not
        // ended since: that piece is not its any more.
        if let Some(s) = state().as_mut()
            && let Some(old) = s.by_object.get(&object).copied()
        {
            s.release(old);
            add(REMADE, 1);
        }
        return None;
    }
    let _zone = vx_tracy::zone!("pieces: made");
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    let kind = kind_of(vtable);
    let plen = (len as u64).max(1).next_multiple_of(UNIT);
    let settled_drop;
    let (address, id) = {
        let mut g = state();
        let s = g.get_or_insert_with(State::default);
        settled_drop = s.settle();
        // The same object made again with no end between: its piece is
        // not the title's any more.
        if let Some(&old) = s.by_object.get(&object) {
            s.release(old);
            add(REMADE, 1);
        }
        let meeting = s.meeting(system, system + len.max(1));
        let over = !meeting.is_empty();
        if over {
            add(OVER_LIVE, 1);
            let twice: usize = meeting
                .iter()
                .filter_map(|a| s.pieces.get(a))
                .map(|p| (system + len).min(p.system + p.used).saturating_sub(system.max(p.system)))
                .max()
                .unwrap_or(0);
            add(OVER_BYTES, twice as u64);
            #[cfg(feature = "diagnostics")]
            for old in &meeting {
                if let Some(p) = s.pieces.get(old) {
                    made_over(*old, p, s.next_id, object, vtable, system, len, bind);
                }
            }
        }
        let Some((slot, offset, span)) = s.room(plen) else {
            add(REFUSED, 1);
            return None;
        };
        let address = slot_address(slot) + offset;
        let id = s.insert_piece(address, slot, offset, plen, system, len, object, bind, kind, span);
        (address, id)
    };
    if !settled_drop.is_empty() {
        crate::host::reap_now(0, settled_drop);
    }
    add(MADE + kind as usize, 1);
    #[cfg(feature = "diagnostics")]
    made_bind(bind, kind, vtable);
    go_up(address, id, system, len, 0);
    add(MADE_BYTES, len as u64);
    #[cfg(feature = "diagnostics")]
    add(MADE_US, began.elapsed().as_micros() as u64);
    Some(address)
}

/// The piece made at `address` was not used after all (the title's
/// creation failed after it): released at once.
pub fn unmade(address: u64) {
    let mut g = state();
    if let Some(s) = g.as_mut() {
        s.release(address);
    }
}

/// The title ends buffer object `object`, whose memory is at `system`
/// (`gbuf_release`, before it runs): its piece is released. An object in
/// the arena with no piece is counted (one refused a piece, or one over a
/// piece's address: the compute graph's).
pub fn ended(object: usize, system: usize) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    match s.by_object.get(&object).copied() {
        Some(address) => {
            s.release(address);
            add(ENDED, 1);
        }
        None if crate::pager::in_arena(system, 1) => add(ENDED_NO_PIECE, 1),
        None => {}
    }
}

/// `len` bytes of the system copy at `system` go up to `at` bytes into the
/// piece `id` at `address`, queued for the next submission; dropped if the
/// piece is gone by then.
fn go_up(address: u64, id: u64, system: usize, len: usize, at: u64) {
    if len == 0 {
        return;
    }
    wait_for_room(len as u64);
    let upload = upload(len as u64);
    let Some((buffer, offset, data)) = upload else {
        add(NO_UPLOAD, 1);
        said_once(&SAID_UPLOAD, "pieces: no upload memory; a piece's bytes did not go up (said once; counted)");
        release_room(len as u64);
        return;
    };
    // SAFETY: the upload memory cut for these `len` bytes.
    let into = unsafe { std::slice::from_raw_parts_mut(data, len) };
    if !crate::host::read_title(system as *const u8, into) {
        add(UNREADABLE, 1);
    }
    let mut g = state();
    let s = g.get_or_insert_with(State::default);
    let Some(to) = s.pieces.get(&address).filter(|p| p.id == id).and_then(|p| Some((s.buffers.get(&p.slot)?.resource.clone(), p.offset)))
    else {
        s.bytes = s.bytes.saturating_sub(len as u64);
        return;
    };
    let (to, offset_in) = to;
    s.copies.push(crate::host::CopyUp {
        class: crate::host::CopyClass::Pieces,
        to,
        from: buffer,
        offset,
        at: offset_in + at,
        len: len as u64,
    });
    HAS_COPIES.store(true, Ordering::Release);
}

/// Waits, if upload bytes over the bound wait for a submission, until one
/// took them (at most a second, counted); then counts `len` with them.
fn wait_for_room(len: u64) {
    let mut g = state();
    let busy = |g: &Option<State>| g.as_ref().is_some_and(|s| s.bytes > 0 && s.bytes + len > MOST);
    if busy(&g) {
        add(WAITS, 1);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while busy(&g) {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                add(WAIT_TIMEOUTS, 1);
                break;
            }
            g = DRAINED.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    g.get_or_insert_with(State::default).bytes += len;
}

fn release_room(len: u64) {
    if let Some(s) = state().as_mut() {
        s.bytes = s.bytes.saturating_sub(len);
    }
}

/// The copies waiting for the submission about to start (`Host::pieces_send`,
/// ahead of its lists).
pub(crate) fn take() -> Vec<crate::host::CopyUp> {
    if !HAS_COPIES.load(Ordering::Acquire)
        && NEXT_REST.load(Ordering::Acquire) > crate::host::submissions().1
    {
        return Vec::new();
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return Vec::new() };
    let settled_drop = s.settle();
    let copies = std::mem::take(&mut s.copies);
    HAS_COPIES.store(false, Ordering::Release);
    let had = s.bytes;
    s.bytes = 0;
    drop(g);
    if !settled_drop.is_empty() {
        crate::host::reap_now(0, settled_drop);
    }
    if had != 0 {
        DRAINED.notify_all();
    }
    copies
}

/// The title finished writing a vertex copy whose vertex buffer uses `len`
/// bytes at `system` (`crate::streamed::filled`): those bytes of its pieces
/// go up again.
pub(crate) fn filled(system: usize, len: usize) {
    if RANGE[1].load(Relaxed) == 0 || len == 0 {
        return;
    }
    let found: Vec<(u64, u64, usize, usize, u64)> = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return };
        let (a, b) = (system, system + len);
        let meeting = s.meeting(a, b);
        meeting
            .into_iter()
            .filter_map(|address| {
                let p = s.pieces.get_mut(&address)?;
                p.fill_gen = p.fill_gen.wrapping_add(1);
                p.clear_digests();
                #[cfg(feature = "diagnostics")]
                if p.bound {
                    add(FILLED_BOUND, 1);
                    p.bound = false;
                }
                let from = a.max(p.system);
                let to = b.min(p.system + p.used);
                (to > from).then(|| (address, p.id, from, to - from, (from - p.system) as u64))
            })
            .collect()
    };
    if found.is_empty() {
        add(FILLS_NO_PIECE, 1);
    }
    for (address, id, from, n, at) in found {
        go_up(address, id, from, n, at);
        add(FILLS, 1);
        add(FILL_BYTES, n as u64);
    }
}

/// The streaming allocator takes the memory `[system, system + len)` back
/// (`crate::pager`): the pieces whose system copies meet it are released.
pub(crate) fn released(system: usize, len: usize) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    for address in s.meeting(system, system + len.max(1)) {
        s.release(address);
        add(RELEASED, 1);
    }
}

/// The host copy object of the buffer that holds `address`, a piece's
/// address (`crate::shadow` `found`, before anything else); None outside the
/// range or in a slot with no buffer.
#[track_caller]
pub(crate) fn answer(address: u64) -> Option<Arc<Shadow>> {
    if !holds(address, 1) {
        return None;
    }
    let shadow = SHADOWS.read().unwrap_or_else(|e| e.into_inner()).get(slot_of(address) as usize)?.clone();
    #[cfg(feature = "diagnostics")]
    {
        ANSWERED.note(std::panic::Location::caller(), 1);
        if let Some(s) = state().as_mut()
            && let Some(address) = s.at(address).map(|(a, _)| *a)
            && let Some(p) = s.pieces.get_mut(&address)
        {
            p.bound = true;
        }
    }
    shadow
}

/// Diagnostics: an address of the arena reached the card with no piece
/// behind it (`crate::shadow` `found`): answered as any title memory, and
/// counted with its asker.
#[cfg(feature = "diagnostics")]
pub(crate) fn arena_asked(address: u64, at: &'static std::panic::Location<'static>) {
    ARENA_ASKERS.note(at, 1);
    let mut first = FIRST_ARENA.lock().unwrap_or_else(|e| e.into_inner());
    if first.len() < 8 && !first.contains(&(address >> 16)) {
        first.push(address >> 16);
    }
}

/// The system copy of piece address `address`: where the CPU finds the
/// bytes the piece was made from. None for an address with no live piece.
pub fn system(address: u64) -> Option<u64> {
    if !holds(address, 1) {
        return None;
    }
    let g = state();
    let (a, p) = g.as_ref()?.at(address)?;
    Some(p.system as u64 + (address - a))
}

/// Who reads at an address it was given ([`readable`]).
#[derive(Clone, Copy)]
pub(crate) enum Reader {
    /// A fill of constants or of a list's scratch memory (`HostList::defer_fill`).
    Fill = 0,
    /// A table's constant view off 256 bytes inside a piece (`crate::draw`).
    Constants = 1,
    /// Rectangle expansion (`crate::draw`).
    Rects = 2,
    /// The ray-tracing input's vertex header (`crate::rt`).
    Header = 3,
    /// The packed indices of format 53 (`crate::bvh`).
    PackedIndices = 4,
    /// A `Map` of a resource object at a piece (`crate::resource`).
    Map = 5,
}

#[cfg(feature = "diagnostics")]
const READERS: [&str; 6] = ["fills", "constant views", "rectangles", "vertex headers", "packed indices", "maps"];

/// Where the layer reads `[at, at + len)` (an address it was given): a
/// piece's system copy for a piece's address (counted by reader, and apart
/// where a program was declared to write the piece: its bytes on the card
/// are not the system copy's), else `at`.
pub(crate) fn readable(at: u64, len: u64, reader: Reader) -> u64 {
    if !holds(at, len) {
        return at;
    }
    let g = state();
    let Some((a, p)) = g.as_ref().and_then(|s| s.at(at)) else {
        add(READ_NO_PIECE, 1);
        return at;
    };
    add(READS + reader as usize, 1);
    if p.written {
        add(READS_WRITTEN + reader as usize, 1);
    }
    p.system as u64 + (at - a)
}

/// [`readable`] for a piece no program was declared to write: None for
/// the address of one that was (its bytes on the card are not the system
/// copy's).
pub(crate) fn readable_unwritten(at: u64, len: u64, reader: Reader) -> Option<u64> {
    if !holds(at, len) {
        return Some(at);
    }
    let g = state();
    let Some((a, p)) = g.as_ref().and_then(|s| s.at(at)) else {
        add(READ_NO_PIECE, 1);
        return Some(at);
    };
    if p.written {
        return None;
    }
    add(READS + reader as usize, 1);
    Some(p.system as u64 + (at - a))
}

/// Returns an immutable [`PieceToken`] iff `[at, at + len)` lies completely within `[addr, addr + used)`
/// of a single live, unwritten [`Kind::Placed`] piece.
pub(crate) fn immutable_token(at: u64, len: u64) -> Option<PieceToken> {
    if len == 0 || !holds(at, len) {
        return None;
    }
    let g = state();
    g.as_ref()?.immutable_token_at(at, len).map(|(tok, _)| tok)
}

/// Checks in O(1) whether `tok` still names the same live, unwritten, un-refilled
/// [`Kind::Placed`] piece.
pub(crate) fn token_still_valid(tok: PieceToken) -> bool {
    if RANGE[1].load(Relaxed) == 0 || tok.len == 0 {
        return false;
    }
    let g = state();
    g.as_ref().is_some_and(|s| s.is_token_valid(tok))
}

/// Checks in one `STATE` lock acquisition whether every token in `toks` is still valid.
pub(crate) fn tokens_still_valid(toks: &[PieceToken]) -> bool {
    match toks {
        [] => true,
        [only] => token_still_valid(*only),
        many => {
            if RANGE[1].load(Relaxed) == 0 {
                return false;
            }
            let g = state();
            let Some(s) = g.as_ref() else { return false };
            many.iter().all(|&tok| s.is_token_valid(tok))
        }
    }
}

/// Resolves the live system-copy address of `tok` by its exact `piece_id` (`None` if invalidated).
pub(crate) fn token_system(tok: PieceToken) -> Option<u64> {
    if RANGE[1].load(Relaxed) == 0 || tok.len == 0 {
        return None;
    }
    let g = state();
    let s = g.as_ref()?;
    if !s.is_token_valid(tok) {
        return None;
    }
    let addr = *s.by_id.get(&tok.piece_id)?;
    let p = s.pieces.get(&addr)?;
    (p.system as u64).checked_add(tok.sub_offset)
}

/// Returns the `piece_id` of the live piece holding `at` (if any), regardless of kind.
pub(crate) fn live_id_at(at: u64) -> Option<u64> {
    if !holds(at, 1) {
        return None;
    }
    let g = state();
    g.as_ref()?.at(at).map(|(_, p)| p.id)
}

/// Clamps [`crate::bvh::packed_indices`]'s conservative `+ 256 + 4` tail estimate to the
/// exact uploaded byte count (`used`) of the piece holding `ib` when `ib` lies inside a piece
/// whose data ends within that 260-byte tail slack.
pub(crate) fn clamp_packed_len(ib: u64, packed_est: u64) -> u64 {
    const PACKED_TAIL_SLACK: u64 = 256 + 4;
    if packed_est == 0 || !holds(ib, 1) {
        return packed_est;
    }
    let g = state();
    let Some((piece_addr, p)) = g.as_ref().and_then(|s| s.at(ib)) else {
        return packed_est;
    };
    let sub_offset = ib - *piece_addr;
    let rem = (p.used as u64).saturating_sub(sub_offset);
    if rem >= 12 && packed_est > rem && packed_est - rem <= PACKED_TAIL_SLACK {
        rem
    } else {
        packed_est
    }
}

/// Computes (or serves from the 4-entry inline cache on [`Piece`]) the 32-byte BLAKE3 digest
/// of `[at, at + len)` directly from the live Window-A mapping via [`crate::safecopy::copy_known`]
/// without `VirtualQuery` kernel transitions, returning `(digest, PieceToken)` iff `[at, at + len)`
/// lies inside a single live, unwritten [`Kind::Placed`] piece throughout the read.
pub(crate) fn immutable_slice_blake3(at: u64, len: u64) -> Option<([u8; 32], PieceToken)> {
    if len == 0 || !holds(at, len) {
        return None;
    }
    let (tok, sys_at) = {
        let g = state();
        let s = g.as_ref()?;
        let (tok, sys_at) = s.immutable_token_at(at, len)?;
        let addr = *s.by_id.get(&tok.piece_id)?;
        let p = s.pieces.get(&addr)?;
        if let Some(cached) = p.cached_digest(tok.sub_offset, tok.len) {
            add(READS + Reader::Header as usize, 1);
            return Some((cached, tok));
        }
        (tok, sys_at)
    };
    thread_local! {
        static SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let digest = SCRATCH.with(|cell| -> Option<[u8; 32]> {
        let mut borrow = cell.try_borrow_mut().ok();
        let mut fallback;
        let buf: &mut Vec<u8> = match borrow.as_deref_mut() {
            Some(b) => b,
            None => {
                fallback = Vec::new();
                &mut fallback
            }
        };
        let chunk_cap = (len as usize).min(SLICE_HASH_CHUNK);
        if buf.len() < chunk_cap {
            buf.resize(chunk_cap, 0);
        }
        let mut hasher = blake3::Hasher::new();
        let mut done = 0u64;
        while done < len {
            let n = (len - done).min(SLICE_HASH_CHUNK as u64) as usize;
            let src = (sys_at + done) as *const u8;
            if !crate::safecopy::copy_known(src, buf.as_mut_ptr(), n)
                && !crate::host::read_into(src, &mut buf[..n])
            {
                return None;
            }
            hasher.update(&buf[..n]);
            done += n as u64;
        }
        Some(*hasher.finalize().as_bytes())
    })?;
    let mut g = state();
    let s = g.as_mut()?;
    if !s.is_token_valid(tok) {
        return None;
    }
    let addr = *s.by_id.get(&tok.piece_id)?;
    let p = s.pieces.get_mut(&addr)?;
    p.store_digest(tok.sub_offset, tok.len, digest);
    add(READS + Reader::Header as usize, 1);
    Some((digest, tok))
}

/// Shaders were declared to write `[address, address + len)`, piece
/// addresses (`Shadow::gpu_writes`): the piece is the GPU's from now on.
/// Counted by asker, kind and bind.
#[track_caller]
pub(crate) fn gpu_written(address: u64, len: u64) {
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    let Some(a) = s.at(address).map(|(a, _)| *a) else {
        add(WRITES_NO_PIECE, 1);
        return;
    };
    let end = address.saturating_add(len.max(1));
    for (_, other) in s.pieces.range_mut((std::ops::Bound::Excluded(a), std::ops::Bound::Excluded(end))) {
        other.written = true;
        other.clear_digests();
    }
    let Some(p) = s.pieces.get_mut(&a) else { return };
    p.written = true;
    p.clear_digests();
    #[cfg(feature = "diagnostics")]
    {
        WRITERS.note(std::panic::Location::caller(), 1);
        add(WRITES + p.kind as usize, 1);
        add(WRITE_BYTES, len);
        let bind = p.bind;
        drop(g);
        let mut binds = WRITE_BINDS.lock().unwrap_or_else(|e| e.into_inner());
        *binds.entry(bind).or_default() += 1;
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = len;
}

/// A write the layer would make itself at a piece's address.
#[derive(Clone, Copy)]
pub(crate) enum Refused {
    /// The ray-tracing post-build size (`crate::rt`).
    PostBuild = 0,
    /// A list's write of a value (`crate::list` `defer_write_on`).
    ListWrite = 1,
    /// A title copy made in memory, to or from a piece (`crate::host`
    /// `copy_mapped`).
    TitleCopy = 2,
}

const REFUSALS: [&str; 3] = ["post-build sizes", "list writes", "title copies in memory"];

/// A write at a piece's address is refused: counted, the first of each
/// kind said.
pub(crate) fn refused(what: Refused, at: u64, len: u64) {
    add(REFUSED_WRITES + what as usize, 1);
    static SAID: [std::sync::Once; 3] = [const { std::sync::Once::new() }; 3];
    SAID[what as usize].call_once(|| {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            len,
            "pieces: a write of the layer's own at a piece's address is refused ({}; said once per kind, counted)",
            REFUSALS[what as usize]
        )
    });
}

/// A write of ours into title memory the layer makes for the card's work.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
pub(crate) enum Ours {
    /// A list's bottom-of-pipe write (`crate::queue`).
    BottomOfPipe = 0,
    /// A title copy carried out in memory (`crate::host` `copy_mapped`).
    TitleCopy = 1,
}

/// Diagnostics: a write of ours into `[at, at + len)` that meets a live
/// piece's system copy is counted (none expected: the piece does not see
/// it).
#[cfg(feature = "diagnostics")]
pub(crate) fn ours(at: usize, len: usize, kind: Ours) {
    if RANGE[1].load(Relaxed) == 0 || !crate::pager::in_arena(at, len.max(1)) {
        return;
    }
    let meets = state().as_ref().is_some_and(|s| !s.meeting(at, at + len.max(1)).is_empty());
    if meets {
        add(OURS + kind as usize, 1);
    }
}

/// The compute graph's source object `object` (`gbuf_uav_alias_slot_create_q`,
/// replaced by the front end) asks for `size` bytes over its buffer: its
/// piece's address, the memory the title's new buffer is made at. None
/// (counted) for a source with no piece; a size past the piece's end is
/// counted and the piece's address given.
pub fn alias_source(object: usize, size: u64) -> Option<u64> {
    if RANGE[1].load(Relaxed) == 0 {
        return None;
    }
    let g = state();
    let s = g.as_ref()?;
    let Some(&address) = s.by_object.get(&object) else {
        add(ALIAS_NO_PIECE, 1);
        return None;
    };
    if s.at(address).is_some_and(|(a, p)| address - a + size > p.len) {
        add(ALIAS_PAST_END, 1);
    }
    Some(address)
}

/// Diagnostics: the ray-tracing input reads the 32 bytes before the vertex
/// buffer at `vb` from `header` (`crate::rt`): counted when `vb` is a
/// piece's and the header lies outside that piece (the format's header is
/// shorter than the input reads).
pub(crate) fn header(header: u64, vb: u64) {
    if !holds(vb, 1) {
        return;
    }
    let g = state();
    let Some(s) = g.as_ref() else { return };
    let same = match (s.at(header), s.at(vb)) {
        (Some((a, _)), Some((b, _))) => a == b,
        _ => false,
    };
    if !same {
        add(HEADER_OUTSIDE, 1);
    }
}

// ---- counts (diagnostics) ----

mod at {
    pub(super) const MADE: usize = 0; // by kind, 3
    pub(super) const MADE_BYTES: usize = 3;
    #[cfg(feature = "diagnostics")]
    pub(super) const MADE_US: usize = 4;
    pub(super) const OVER_LIVE: usize = 5;
    pub(super) const REFUSED: usize = 6;
    pub(super) const NO_SLOT: usize = 7;
    pub(super) const NO_BUFFER: usize = 8;
    pub(super) const LARGE_MADE: usize = 9;
    pub(super) const OWN_MADE: usize = 10;
    pub(super) const RELEASED: usize = 11;
    pub(super) const SETTLED: usize = 12;
    pub(super) const FILLS: usize = 13;
    pub(super) const FILL_BYTES: usize = 14;
    pub(super) const FILLS_NO_PIECE: usize = 15;
    #[cfg(feature = "diagnostics")]
    pub(super) const FILLED_BOUND: usize = 16;
    pub(super) const NO_UPLOAD: usize = 17;
    pub(super) const UNREADABLE: usize = 18;
    pub(super) const WAITS: usize = 19;
    pub(super) const WAIT_TIMEOUTS: usize = 20;
    pub(super) const READS: usize = 21; // by reader, 6
    pub(super) const READS_WRITTEN: usize = 27; // by reader, 6
    pub(super) const READ_NO_PIECE: usize = 33;
    #[cfg(feature = "diagnostics")]
    pub(super) const WRITES: usize = 34; // by kind, 3
    #[cfg(feature = "diagnostics")]
    pub(super) const WRITE_BYTES: usize = 37;
    pub(super) const WRITES_NO_PIECE: usize = 38;
    pub(super) const REFUSED_WRITES: usize = 39; // by kind, 3
    #[cfg(feature = "diagnostics")]
    pub(super) const OURS: usize = 42; // by kind, 2
    pub(super) const ALIAS_NO_PIECE: usize = 44;
    pub(super) const ALIAS_PAST_END: usize = 45;
    pub(super) const HEADER_OUTSIDE: usize = 46;
    #[cfg(feature = "diagnostics")]
    pub(super) const VERTEX_CONSTANT: usize = 47;
    pub(super) const UPLOADED: usize = 48;
    pub(super) const UPLOADED_BYTES: usize = 49;
    pub(super) const REMADE: usize = 50;
    pub(super) const OVER_BYTES: usize = 51;
    pub(super) const ENDED: usize = 52;
    pub(super) const ENDED_NO_PIECE: usize = 53;
    pub(super) const COPY_WAITS: usize = 54;
    pub(super) const RECTS_GONE: usize = 55;
    pub(super) const COUNTS: usize = 56;
}
use at::*;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

/// The copy queue was told to wait for tile mappings of the pieces'
/// buffers before a submission's copies (`Host::copies_behind_tiles`).
pub(crate) fn copies_waited() {
    add(COPY_WAITS, 1);
}

/// The rectangle expansion found a piece's system copy gone at submission
/// (`crate::draw`): its vertices were zeroed.
pub(crate) fn rects_gone() {
    add(RECTS_GONE, 1);
}

/// The copies a submission sent up (`Host::pieces_send`).
pub(crate) fn sent(copies: &[crate::host::CopyUp]) {
    add(UPLOADED, copies.len() as u64);
    add(UPLOADED_BYTES, copies.iter().map(|c| c.len).sum());
}

/// Counts by where in our code they were asked: the place (a `&'static
/// Location` as an address, 0 while free) and its count. No lock.
#[cfg(feature = "diagnostics")]
struct Askers([(AtomicUsize, AtomicU64); 32]);

#[cfg(feature = "diagnostics")]
impl Askers {
    const fn new() -> Askers {
        Askers([const { (AtomicUsize::new(0), AtomicU64::new(0)) }; 32])
    }

    fn note(&self, at: &'static std::panic::Location<'static>, n: u64) {
        let key = std::ptr::from_ref(at) as usize;
        for slot in &self.0 {
            let held = slot.0.load(Relaxed);
            let ours = held == key
                || (held == 0 && slot.0.compare_exchange(0, key, Relaxed, Relaxed).map_or_else(|now| now == key, |_| true));
            if ours {
                slot.1.fetch_add(n, Relaxed);
                return;
            }
        }
    }

    /// The counts since the last take, largest first, as "where n".
    fn take(&self, frames: f64) -> (f64, String) {
        let mut v: Vec<(String, u64)> = self
            .0
            .iter()
            .filter_map(|slot| {
                let (key, n) = (slot.0.load(Relaxed), slot.1.swap(0, Relaxed));
                // SAFETY: a key is the address of the `&'static Location` it was stored from.
                (key != 0 && n > 0).then(|| (unsafe { &*(key as *const std::panic::Location<'static>) }.to_string(), n))
            })
            .collect();
        v.sort_by(|x, y| y.1.cmp(&x.1));
        let all = v.iter().map(|a| a.1).sum::<u64>() as f64 / frames;
        let named = v.iter().take(8).map(|(at, n)| format!("{at} {:.1}", *n as f64 / frames)).collect::<Vec<_>>().join(", ");
        (all, named)
    }
}

#[cfg(feature = "diagnostics")]
static ANSWERED: Askers = Askers::new();
#[cfg(feature = "diagnostics")]
static ARENA_ASKERS: Askers = Askers::new();
#[cfg(feature = "diagnostics")]
static WRITERS: Askers = Askers::new();
/// The first 64 KiB blocks of the arena asked for with no piece since the
/// last line.
#[cfg(feature = "diagnostics")]
static FIRST_ARENA: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// Pieces made by bind bit, since the last line.
#[cfg(feature = "diagnostics")]
static BIND_BITS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
/// Shader writes declared by the piece's bind, since the last line.
#[cfg(feature = "diagnostics")]
static WRITE_BINDS: Mutex<BTreeMap<u16, u64>> = Mutex::new(BTreeMap::new());
/// The classes of the pieces of kind "other" seen, each named once.
#[cfg(feature = "diagnostics")]
static OTHER_CLASSES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Diagnostics, since the start: buffer objects made over bytes of a live
/// piece, by whether the bytes are the first object's exactly or only meet
/// them, and by whether the first object's header is still as it was made.
#[cfg(feature = "diagnostics")]
static OVER: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The first of them, named.
#[cfg(feature = "diagnostics")]
static OVER_NAMED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Diagnostics: buffer object `object` is made over bytes of the live
/// piece `old` at `address`: counted by what the two are, the first 24
/// named with the title's chain at the second making. A live piece's
/// object was not ended by the title (`ended`); whether it is still there
/// is read from its header: its memory (+0x18) the piece's system copy
/// and, unless it is a constant buffer (whose +0x38 is a view record), its
/// +0x38 the piece's address. A header that changed is a placed object
/// whose chunk was used again with no end.
#[cfg(feature = "diagnostics")]
#[allow(clippy::too_many_arguments)]
fn made_over(address: u64, old: &Piece, made: u64, object: usize, vtable: usize, system: usize, len: usize, bind: u16) {
    let word = |at: usize| {
        let mut held = [0u8; 8];
        crate::host::read_title((old.object + at) as *const u8, &mut held).then(|| u64::from_le_bytes(held))
    };
    let as_made = word(0x18) == Some(old.system as u64) && (old.bind & 4 != 0 || word(0x38) == Some(address));
    let same_bytes = old.system == system && old.used == len;
    let case = usize::from(!same_bytes) * 2 + usize::from(!as_made);
    OVER[case].fetch_add(1, Relaxed);
    static NAMED: AtomicU64 = AtomicU64::new(0);
    if NAMED.fetch_add(1, Relaxed) < 24 {
        OVER_NAMED.lock().unwrap_or_else(|e| e.into_inner()).push(format!(
            "first: object {:#x} {:?} bind {:#x} memory {:#x}+{:#x} made {} makings ago, its header {}; second: \
             object {object:#x} {:?} bind {bind:#x} memory {system:#x}+{len:#x}; by {}",
            old.object,
            old.kind,
            old.bind,
            old.system,
            old.used,
            made.saturating_sub(old.id),
            if as_made { "as it was made" } else { "changed" },
            kind_of(vtable),
            crate::writers::chain_text(&crate::writers::title_chain()),
        ));
    }
}

/// Diagnostics: a piece made with bind `bind`: counted by bit; one with a
/// vertex or index bit and the constant-buffer bit (its +0x38 a record,
/// which the rewritten loads would bind as an address) is named once; a
/// class of kind "other" is named once.
#[cfg(feature = "diagnostics")]
fn made_bind(bind: u16, kind: Kind, vtable: usize) {
    for (bit, n) in BIND_BITS.iter().enumerate() {
        if bind >> bit & 1 != 0 {
            n.fetch_add(1, Relaxed);
        }
    }
    if bind & 3 != 0 && bind & 4 != 0 {
        add(VERTEX_CONSTANT, 1);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                bind = format_args!("{bind:#x}"),
                vtable = format_args!("{vtable:#x}"),
                "pieces: a buffer with a vertex or index bind and the constant-buffer bit has a piece; its +0x38 is a \
                 view record, which the root view loads take for an address (said once; counted)"
            )
        });
    }
    if kind == Kind::Other {
        let mut seen = OTHER_CLASSES.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.contains(&vtable) {
            seen.push(vtable);
            tracing::debug!(
                vtable = format_args!("{vtable:#x}"),
                bind = format_args!("{bind:#x}"),
                "pieces: a piece of a buffer object of another class than placed buffers and vertex buffers (said once \
                 per class)"
            );
        }
    }
}

/// The frame lines (diagnostics), with the range open.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let c: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let per = |i: usize| c[i] as f64 / frames;
    let mb = |i: usize| c[i] as f64 / 1e6 / frames;
    let (live, live_bytes, large, own, resting, waiting) = state().as_ref().map_or((0, 0, 0, 0, 0, 0), |s| {
        (
            s.pieces.len(),
            s.pieces.values().map(|p| p.len).sum::<u64>(),
            s.buffers.values().filter(|b| b.free.is_some()).count(),
            s.buffers.values().filter(|b| b.free.is_none()).count(),
            s.resting.len(),
            s.bytes,
        )
    });
    tracing::debug!(
        "  pieces per frame: made {:.2} placed, {:.2} vertex copies, {:.2} other ({:.2} MB, {:.2} ms on the making \
         threads); vertex copies' fills {:.2} ({:.3} MB), fills with no piece {:.2}; copies sent up {:.2} ({:.2} MB); \
         released by the allocator {:.2}, at their object's end {:.2} (ends of objects in the arena with no piece \
         {:.2}), at their object's making again {:.2}; spaces free again once the submissions started at their \
         release finished {:.2}; buffer objects made over bytes a live piece has {:.2} ({:.3} MB of such bytes); large \
         buffers made {:.3}, own buffers made {:.3}; now \
         {live} pieces ({} MB), {large} large buffers, {own} own buffers, {resting} spaces waiting, {:.1} MB up \
         waiting; refused (served from title memory) {}: no slot {}, no buffer {}; upload memory refused {}, reads \
         not all there {}, waits for upload memory {:.2} ({:.2} gave up after 1 s)",
        per(MADE),
        per(MADE + 1),
        per(MADE + 2),
        mb(MADE_BYTES),
        c[MADE_US] as f64 / 1e3 / frames,
        per(FILLS),
        mb(FILL_BYTES),
        per(FILLS_NO_PIECE),
        per(UPLOADED),
        mb(UPLOADED_BYTES),
        per(RELEASED),
        per(ENDED),
        per(ENDED_NO_PIECE),
        per(REMADE),
        per(SETTLED),
        per(OVER_LIVE),
        mb(OVER_BYTES),
        per(LARGE_MADE),
        per(OWN_MADE),
        live_bytes >> 20,
        waiting as f64 / 1e6,
        c[REFUSED],
        c[NO_SLOT],
        c[NO_BUFFER],
        c[NO_UPLOAD],
        c[UNREADABLE],
        per(WAITS),
        per(WAIT_TIMEOUTS),
    );
    let n = crate::sparse::counts(crate::sparse::Class::Geometry);
    let mib = |b: u64| b as f64 / (1 << 20) as f64;
    // What the live pieces would hold with memory in steps of each size:
    // the steps any piece lies on (the pieces are in address order).
    const STEPS: [u64; 4] = [64 << 10, 256 << 10, 1 << 20, 4 << 20];
    let on_steps: [u64; 4] = state().as_ref().map_or([0; 4], |s| {
        let mut held = [0u64; 4];
        let mut next = [0u64; 4];
        for (&address, p) in &s.pieces {
            for (i, step) in STEPS.iter().enumerate() {
                let first = (address / step).max(next[i]);
                let end = (address + p.len).div_ceil(*step);
                if end > first {
                    held[i] += (end - first) * step;
                    next[i] = end;
                }
            }
        }
        held
    });
    tracing::debug!(
        "  pieces, the large buffers as reserved buffers with memory where pieces lie (tiled resources tier {}; from \
         tier 2): {} alive ({:.0} MB reserved, {:.1} MB with memory in {} chunks mapped); per frame: chunks mapped \
         {:.2}, unmapped {:.2}, the copy queue told to wait for mappings {:.2}; since the start: pieces refused for \
         want of a chunk's memory {} (expected 0), large buffers made whole instead {}; the live pieces lie on {:.0} \
         MB in steps of 64 KiB, {:.0} of 256 KiB, {:.0} of 1 MiB, {:.0} of 4 MiB (own buffers with them)",
        n.tier,
        n.buffers,
        mib(n.reserved),
        mib(n.held),
        n.mapped,
        n.maps as f64 / frames,
        n.unmaps as f64 / frames,
        per(COPY_WAITS),
        n.refused,
        n.whole,
        mib(on_steps[0]),
        mib(on_steps[1]),
        mib(on_steps[2]),
        mib(on_steps[3]),
    );
    let (answered, answerers) = ANSWERED.take(frames);
    let (arena, arena_askers) = ARENA_ASKERS.take(frames);
    let first: Vec<u64> = std::mem::take(&mut *FIRST_ARENA.lock().unwrap_or_else(|e| e.into_inner()));
    tracing::debug!(
        "  pieces per frame, lookups answered from pieces {answered:.0} ({answerers}; a bind kept by a draw's memo or \
         a staged view asks once); arena addresses with no piece \
         answered as title memory {arena:.1} ({arena_askers}; the first blocks: {})",
        first.iter().map(|b| format!("{:#x}", b << 16)).collect::<Vec<_>>().join(", "),
    );
    let (writes, writers) = WRITERS.take(frames);
    let binds: BTreeMap<u16, u64> = std::mem::take(&mut *WRITE_BINDS.lock().unwrap_or_else(|e| e.into_inner()));
    tracing::debug!(
        "  pieces per frame, shader writes declared into pieces {writes:.2} ({writers}; {:.2} MB), by kind {}, by bind \
         {}; into the range with no piece {:.2}",
        mb(WRITE_BYTES),
        KINDS.iter().enumerate().map(|(i, k)| format!("{k} {:.2}", per(WRITES + i))).collect::<Vec<_>>().join(", "),
        binds.iter().map(|(b, n)| format!("{b:#x} {:.2}", *n as f64 / frames)).collect::<Vec<_>>().join(", "),
        per(WRITES_NO_PIECE),
    );
    tracing::debug!(
        "  pieces per frame, the layer's reads at a piece's address, from its system copy: {}; of pieces a program was \
         declared to write (the card's bytes differ): {}; at an address of the range with no piece {:.2}; rectangles \
         whose system copy was gone at submission (not drawn) {:.2}; writes of ours refused (expected 0): {}; \
         writes of ours into a live piece's system copy (expected 0): bottom-of-pipe \
         {:.2}, title copies {:.2}",
        READERS.iter().enumerate().map(|(i, r)| format!("{r} {:.2}", per(READS + i))).collect::<Vec<_>>().join(", "),
        READERS
            .iter()
            .enumerate()
            .map(|(i, r)| format!("{r} {:.2}", per(READS_WRITTEN + i)))
            .collect::<Vec<_>>()
            .join(", "),
        per(READ_NO_PIECE),
        per(RECTS_GONE),
        REFUSALS.iter().enumerate().map(|(i, r)| format!("{r} {:.2}", per(REFUSED_WRITES + i))).collect::<Vec<_>>().join(", "),
        per(OURS),
        per(OURS + 1),
    );
    let bits: Vec<String> = BIND_BITS
        .iter()
        .enumerate()
        .filter_map(|(bit, n)| {
            let n = n.swap(0, Relaxed);
            (n > 0).then(|| format!("{:#x} {:.2}", 1u32 << bit, n as f64 / frames))
        })
        .collect();
    tracing::debug!(
        "  pieces per frame, the title's premises: pieces made by bind bit {}; with a vertex or index bit and the \
         constant-buffer bit {:.2} (expected 0); vertex copies filled again after a lookup answered from them {:.2} (expected 0); \
         ray-tracing vertex headers outside the vertex buffer's piece {:.2}; compute graph sources with no piece \
         {:.2}, asking past their piece's end {:.2}",
        if bits.is_empty() { "none".to_owned() } else { bits.join(", ") },
        per(VERTEX_CONSTANT),
        per(FILLED_BOUND),
        per(HEADER_OUTSIDE),
        per(ALIAS_NO_PIECE),
        per(ALIAS_PAST_END),
    );
    let over: Vec<u64> = OVER.iter().map(|n| n.load(Relaxed)).collect();
    if over.iter().any(|&n| n > 0) {
        tracing::debug!(
            "  pieces, buffer objects made over bytes of a live piece since the start: over the same bytes, the first \
             object's header as it was made {}, changed {}; over other bytes that meet them, as it was made {}, \
             changed {}",
            over[0],
            over[1],
            over[2],
            over[3],
        );
        for line in std::mem::take(&mut *OVER_NAMED.lock().unwrap_or_else(|e| e.into_inner())).iter() {
            tracing::debug!("  pieces, a buffer object made over bytes of a live piece: {line}");
        }
    }
}

#[cfg(test)]
mod uma_size_tests {
    use super::*;

    #[test]
    fn the_upload_buffer_is_smaller_on_uma_only() {
        assert_eq!(upload_bytes(true), 16 << 20);
        assert_eq!(upload_bytes(false), 32 << 20);
        assert!(OWN_UPLOAD <= upload_bytes(true) / 2);
    }

    #[test]
    fn geometry_chunk_sizing_respects_tight_budget_and_overrides() {
        assert_eq!(parse_geometry_chunk(None, false), 4 << 20);
        assert_eq!(parse_geometry_chunk(None, true), 2 << 20);
        assert_eq!(parse_geometry_chunk(Some("1"), false), 1 << 20);
        assert_eq!(parse_geometry_chunk(Some("2"), false), 2 << 20);
        assert_eq!(parse_geometry_chunk(Some("4"), true), 4 << 20);
        assert_eq!(parse_geometry_chunk(Some("8"), false), 4 << 20);
        assert_eq!(parse_geometry_chunk(Some("invalid"), true), 2 << 20);
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());
    const TEST_BASE: u64 = 0x6D00_0000_0000;
    const TEST_SLOTS: u64 = 4;

    /// Serialized RAII test scope that opens a synthetic pieces address range without requiring
    /// a live D3D12 [`crate::host::Host`], registers real [`Piece`] records in [`STATE`], and
    /// restores all global state on drop.
    pub(crate) struct TestPiecesScope {
        _guard: std::sync::MutexGuard<'static, ()>,
        prev_range: [u64; 2],
        prev_classes: [usize; 2],
        cursor_offset: u64,
        inserted: Vec<u64>,
    }

    impl TestPiecesScope {
        pub(crate) fn new() -> Self {
            let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let prev_range = [RANGE[0].load(Relaxed), RANGE[1].load(Relaxed)];
            let prev_classes = [CLASSES[0].load(Relaxed), CLASSES[1].load(Relaxed)];
            RANGE[0].store(TEST_BASE, Relaxed);
            RANGE[1].store(TEST_SLOTS * LARGE, Relaxed);
            CLASSES[0].store(0x1111_0000, Relaxed);
            CLASSES[1].store(0x2222_0000, Relaxed);
            Self {
                _guard: guard,
                prev_range,
                prev_classes,
                cursor_offset: UNIT,
                inserted: Vec::new(),
            }
        }

        fn insert_with_kind(&mut self, object: usize, system: usize, len: usize, kind: Kind) -> u64 {
            let plen = (len as u64).max(1).next_multiple_of(UNIT);
            let offset = self.cursor_offset;
            self.cursor_offset += plen + UNIT;
            let address = slot_address(0) + offset;
            self.insert_at_offset(0, offset, object, system, len, kind);
            address
        }

        pub(super) fn insert_at_offset(
            &mut self,
            slot: u32,
            offset: u64,
            object: usize,
            system: usize,
            len: usize,
            kind: Kind,
        ) -> u64 {
            let plen = (len as u64).max(1).next_multiple_of(UNIT);
            let address = slot_address(slot) + offset;
            let mut g = state();
            let s = g.get_or_insert_with(State::default);
            if let Some(&old) = s.by_object.get(&object) {
                s.release(old);
            }
            if s.pieces.contains_key(&address) {
                s.release(address);
            }
            s.insert_piece(address, slot, offset, plen, system, len, object, 0x3, kind, None);
            self.inserted.push(address);
            address
        }

        pub(crate) fn add_placed(&mut self, object: usize, system: usize, len: usize) -> u64 {
            self.insert_with_kind(object, system, len, Kind::Placed)
        }

        pub(crate) fn add_placed_at_offset(
            &mut self,
            slot: u32,
            offset: u64,
            object: usize,
            system: usize,
            len: usize,
        ) -> u64 {
            self.insert_at_offset(slot, offset, object, system, len, Kind::Placed)
        }

        pub(crate) fn add_vertex_copy(&mut self, object: usize, system: usize, len: usize) -> u64 {
            self.insert_with_kind(object, system, len, Kind::VertexCopy)
        }

        pub(crate) fn add_other(&mut self, object: usize, system: usize, len: usize) -> u64 {
            self.insert_with_kind(object, system, len, Kind::Other)
        }
    }

    impl Drop for TestPiecesScope {
        fn drop(&mut self) {
            if let Some(s) = state().as_mut() {
                for addr in self.inserted.drain(..) {
                    s.release(addr);
                }
                s.resting.clear();
            }
            NEXT_REST.store(u64::MAX, Ordering::Release);
            RANGE[0].store(self.prev_range[0], Relaxed);
            RANGE[1].store(self.prev_range[1], Relaxed);
            CLASSES[0].store(self.prev_classes[0], Relaxed);
            CLASSES[1].store(self.prev_classes[1], Relaxed);
        }
    }
}

#[cfg(test)]
mod piece_token_tests {
    use super::test_support::TestPiecesScope;
    use super::*;

    #[test]
    fn immutable_token_accepts_only_in_bounds_unwritten_placed_pieces() {
        let mut scope = TestPiecesScope::new();
        let data_a = vec![0x42u8; 600];
        let data_b = vec![0x99u8; 512];
        let data_vc = vec![0x77u8; 512];
        let data_other = vec![0x33u8; 512];

        let placed_a = scope.add_placed(0xA001, data_a.as_ptr() as usize, data_a.len());
        let placed_b = scope.add_placed(0xA002, data_b.as_ptr() as usize, data_b.len());
        let vcopy = scope.add_vertex_copy(0xA003, data_vc.as_ptr() as usize, data_vc.len());
        let other = scope.add_other(0xA004, data_other.as_ptr() as usize, data_other.len());

        // Full and sub-slice ranges inside `placed_a` succeed.
        let tok_full = immutable_token(placed_a, 600).expect("full placed piece");
        assert_eq!(tok_full.sub_offset, 0);
        assert_eq!(tok_full.len, 600);
        assert_eq!(tok_full.fill_gen, 0);
        assert!(token_still_valid(tok_full));

        let tok_sub = immutable_token(placed_a + 32, 568).expect("sub-slice up to exact used");
        assert_eq!(tok_sub.piece_id, tok_full.piece_id);
        assert_eq!(tok_sub.sub_offset, 32);
        assert_eq!(tok_sub.len, 568);
        assert!(tokens_still_valid(&[tok_full, tok_sub]));

        // Zero length, past `used` (even if within 256-byte rounded `plen = 768`), or spanning two pieces must fail.
        assert!(immutable_token(placed_a, 0).is_none());
        assert!(immutable_token(placed_a, 601).is_none());
        assert!(immutable_token(placed_a + 32, 569).is_none());
        assert!(immutable_token(placed_a, (placed_b - placed_a) + 64).is_none());
        assert!(immutable_token(0x1234_0000, 64).is_none());

        // `Kind::VertexCopy` and `Kind::Other` are strictly rejected.
        assert!(immutable_token(vcopy, 128).is_none());
        assert!(immutable_token(other, 128).is_none());
    }

    #[test]
    fn release_ended_filled_gpu_written_and_same_slot_recreation_invalidate_tokens() {
        let mut scope = TestPiecesScope::new();
        let buf1 = vec![0x11u8; 512];
        let buf2 = vec![0x22u8; 512];
        let buf3 = vec![0x33u8; 512];
        let buf4 = vec![0x44u8; 512];

        // 1. `gpu_written` immediately invalidates existing tokens and refuses new ones.
        let p1 = scope.add_placed(0xB001, buf1.as_ptr() as usize, buf1.len());
        let t1 = immutable_token(p1, 256).unwrap();
        assert!(token_still_valid(t1));
        gpu_written(p1 + 64, 32);
        assert!(!token_still_valid(t1));
        assert!(immutable_token(p1, 256).is_none());
        assert!(immutable_slice_blake3(p1, 256).is_none());

        // 2. `filled` meeting a placed piece bumps `fill_gen`, invalidating prior tokens & cached digests.
        let p2 = scope.add_placed(0xB002, buf2.as_ptr() as usize, buf2.len());
        let (d2_before, t2) = immutable_slice_blake3(p2, 256).unwrap();
        assert_eq!(d2_before, *blake3::hash(&buf2[..256]).as_bytes());
        assert!(token_still_valid(t2));
        filled(buf2.as_ptr() as usize + 16, 64);
        assert!(!token_still_valid(t2));
        let t2_after = immutable_token(p2, 256).unwrap();
        assert_ne!(t2, t2_after);
        assert_eq!(t2_after.fill_gen, t2.fill_gen + 1);

        // 3. `ended` / `released` / `unmade` immediately invalidate tokens.
        let p3 = scope.add_placed(0xB003, buf3.as_ptr() as usize, buf3.len());
        let t3 = immutable_token(p3, 512).unwrap();
        ended(0xB003, buf3.as_ptr() as usize);
        assert!(!token_still_valid(t3));
        assert!(immutable_token(p3, 512).is_none());

        let p4 = scope.add_placed(0xB004, buf4.as_ptr() as usize, buf4.len());
        let t4 = immutable_token(p4, 512).unwrap();
        released(buf4.as_ptr() as usize, buf4.len());
        assert!(!token_still_valid(t4));

        // 4. Re-creating a placed piece at the exact same piece slot/offset gets a new `piece_id`
        //    and does NOT revive the old token.
        let p_slot = scope.insert_at_offset(1, 512, 0xB005, buf1.as_ptr() as usize, buf1.len(), Kind::Placed);
        let t_old = immutable_token(p_slot, 512).unwrap();
        unmade(p_slot);
        assert!(!token_still_valid(t_old));
        let p_slot_reused =
            scope.insert_at_offset(1, 512, 0xB006, buf1.as_ptr() as usize, buf1.len(), Kind::Placed);
        assert_eq!(p_slot, p_slot_reused);
        let t_new = immutable_token(p_slot_reused, 512).unwrap();
        assert_ne!(t_old.piece_id, t_new.piece_id);
        assert!(!token_still_valid(t_old));
        assert!(token_still_valid(t_new));
    }

    #[test]
    fn immutable_slice_blake3_matches_reference_and_serves_cached_digests_without_rereading() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc,
            VirtualFree, VirtualProtect,
        };

        let mut scope = TestPiecesScope::new();
        // Multi-chunk buffer (> 64 KiB `SLICE_HASH_CHUNK`) to exercise chunked `safecopy` hashing.
        let len = 150_000usize;
        // SAFETY: test-owned committed VirtualAlloc region, freed before return.
        let mem = unsafe {
            VirtualAlloc(std::ptr::null(), len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
        }
        .cast::<u8>();
        assert!(!mem.is_null());
        // SAFETY: `mem` is valid and writable for `len` bytes.
        let slice = unsafe { std::slice::from_raw_parts_mut(mem, len) };
        for (i, b) in slice.iter_mut().enumerate() {
            *b = ((i * 131 + 17) & 0xFF) as u8;
        }
        let expected_full = *blake3::hash(slice).as_bytes();
        let expected_sub = *blake3::hash(&slice[1024..1024 + 4096]).as_bytes();

        let addr = scope.add_placed(0xC001, mem as usize, len);
        let (d_full, tok_full) = immutable_slice_blake3(addr, len as u64).unwrap();
        assert_eq!(d_full, expected_full);
        let (d_sub, tok_sub) = immutable_slice_blake3(addr + 1024, 4096).unwrap();
        assert_eq!(d_sub, expected_sub);

        // Protect the backing memory `PAGE_NOACCESS` to prove cache hits do NOT touch memory again,
        // while an uncached `(sub_offset, len)` cleanly fails `safecopy` + `read_into` without faulting.
        let mut old_prot = 0u32;
        // SAFETY: `mem` is our `VirtualAlloc` region of `len` bytes.
        assert_ne!(unsafe { VirtualProtect(mem.cast(), len, PAGE_NOACCESS, &mut old_prot) }, 0);

        let (d_full_cached, tok_full_2) = immutable_slice_blake3(addr, len as u64).unwrap();
        assert_eq!(d_full_cached, expected_full);
        assert_eq!(tok_full_2, tok_full);
        let (d_sub_cached, tok_sub_2) = immutable_slice_blake3(addr + 1024, 4096).unwrap();
        assert_eq!(d_sub_cached, expected_sub);
        assert_eq!(tok_sub_2, tok_sub);
        // Uncached sub-range cannot be read while `PAGE_NOACCESS` and returns `None` cleanly.
        assert!(immutable_slice_blake3(addr + 64, 512).is_none());

        // Restore `PAGE_READWRITE` and test 4-slot ring eviction + recomputation.
        // SAFETY: `mem` is our `VirtualAlloc` region.
        assert_ne!(unsafe { VirtualProtect(mem.cast(), len, PAGE_READWRITE, &mut old_prot) }, 0);
        for k in 0..6u64 {
            let off = (k * 128) as usize;
            let (d, _) = immutable_slice_blake3(addr + off as u64, 256).unwrap();
            assert_eq!(d, *blake3::hash(&slice[off..off + 256]).as_bytes());
        }

        // SAFETY: releases the test's `VirtualAlloc` allocation.
        unsafe {
            VirtualFree(mem.cast(), 0, MEM_RELEASE);
        }
    }

    #[test]
    fn clamp_packed_len_trims_only_format_53_tail_slack_inside_piece() {
        let mut scope = TestPiecesScope::new();
        let raw = [0xABu8; 178];
        let p = scope.add_placed(0xD001, raw.as_ptr() as usize, raw.len());
        // Packed estimate 368 (overshoots `used = 178` by 190 <= 260) clamps to exact `178`.
        assert_eq!(clamp_packed_len(p, 368), 178);
        assert!(immutable_token(p, clamp_packed_len(p, 368)).is_some());
        // Estimate larger than `used + 260` is NOT clamped so out-of-bounds descriptors still fail.
        assert_eq!(clamp_packed_len(p, 178 + 261), 178 + 261);
        // Estimate already `<= used` stays as-is.
        assert_eq!(clamp_packed_len(p, 120), 120);
    }
}
