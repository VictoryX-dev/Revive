//! Streamed mip levels held on the card only, under handles.
//!
//! The title's mip streaming kept the address of a range of its memory in a
//! texture's memory field (+0x18) and in a job entry, read the levels' bytes
//! into that range and made its views at the address. Its functions that did
//! so are replaced whole (`apps/victory` `mips.rs`) and ask this module for a
//! handle where they asked the pager for a range: the levels' bytes pass
//! through a buffer of this module's for the time of their read, are detiled
//! into upload memory and copied into a host texture, and the title's views
//! of the texture are host views of the handle's texture.
//!
//! A mip handle is one range of the title's: a level set the title loads whole
//! into a range of its own ([`Kind::Whole`]: one handle per load), or a
//! texture's in-place memory from its first in-place residency to its
//! release ([`Kind::InPlace`]: the handle stays while the level set changes
//! under it, [`set_levels`]). A piece of a range is named by its offset from
//! the value the title's memory field held for the range; nothing is added
//! to a handle.
//!
//! Every function here may be called on any thread and takes no lock of the
//! title's; none calls into the title. The title's mip functions call them
//! on the stream tick's thread under `g_tex_mip_lock`, the view writers on
//! whatever thread makes or views a texture.
//!
//! **Handles.** Bit 62 ([`HANDLE`]), a generation of 16 bits and an index of
//! 24 bits (bits 24-39 and 0-23); the bits between are 0, as a view's
//! record carries the 40 below them where a placed view has its address
//! (`crate::descriptor` `MIP`). An index goes back to the end of a queue at
//! its handle's release and its generation moves on (never to 0), so a
//! handle used after its release names no record (counted), and generation
//! 0 names none ever: a value of another shape is recorded so.
//!
//! **Changes.** A handle's level set changes only through a change: the
//! hand-out's (the levels from `first`), or one [`set_levels`] opens. Each
//! has a host texture of its own (`crate::texevents::Hosted`, made by the
//! first that needs it) of the levels from its first on, and the new levels
//! (those the handle did not hold before it: all of a hand-out's). A read
//! of the change ([`read_into`]) gets a buffer of the read's size; when all
//! its bytes have landed, the levels of the change whose bytes lie whole in
//! it (by the class layout's offsets, slice after slice) are detiled into
//! upload memory and their uploads into the change's texture queued, on the
//! thread that landed the last bytes. A change is complete when it was
//! [`issued`] and all its buffers are detiled, and the changes of a handle
//! complete in the order they were opened (the first waits for none; a
//! later one for the one before): at completion the levels it keeps are
//! copied on the card from the texture the handle shows (the one before
//! it), its texture becomes the handle's (the registry's entry at the
//! handle, `crate::texevents::handle_shows`), and the slots showing the
//! handle are made again at the next drain, after its copies.
//!
//! A texture per change, where the console mapped pages into one range: a
//! host texture whose levels come and go in place would be a reserved
//! (tiled) one, which Direct3D 12 guarantees at this layer's floor only for
//! a single 2D texture (an array or cube with a full chain needs tier 4, a
//! volume tier 3; vkd3d-proton refuses the same). One path serves every
//! kind. The bytes are detiled on the CPU: detiling on the card would save
//! the CPU's second pass over them, not the buffer.
//!
//! **Completion.** A buffer's bytes land in pieces (a read is cut into
//! requests that finish on several workers in any order): each request
//! that names memory in a buffer says so when it ends ([`landed`], with the
//! bytes of its destination), and the buffer is complete when every byte of
//! it has landed. A byte two requests bring (requests that overlap, or one
//! said twice) counts once, and is said: the sizes said adding up to the
//! buffer's is no completion, as bytes no request has written yet would be
//! detiled. The storage queue writes a request's status entry after that
//! call, so a change is complete, and its copies queued, before the title's
//! poll can see its reads done.
//!
//! **Order.** The uploads, card copies and exchanges are one list in the
//! order they were queued (`Host::texture_send`, ahead of the submission's
//! lists): a change's uploads come before its completion, which comes after
//! the completion of the change before it, so a card copy follows its
//! source's uploads. Until the drain that sends a new texture's copies, a
//! making of a slot showing the handle finds the texture before it
//! (`crate::texevents::handle_shows`), whose copies are ahead of every list
//! sent since; a slot made again is held on its old texture until the
//! new one's copies run before every list that can read it
//! (`crate::texevents::hold`).
//!
//! **Locks.** One lock over the handles and their buffers, taken before the
//! registry's and the upload queue's, never under either. The detiling runs
//! with no lock; what it made is queued under the handles' lock, with the
//! completion that may follow.
//!
//! **Release.** The record goes, and the entry with it
//! (`crate::texevents::handle_released`): the slots showing its texture keep
//! it until their lists have finished (`crate::texevents::linger`), and the
//! texture is retired when no list, slot or queued copy holds it
//! (`crate::host::retire`). Buffers of a released handle are kept until
//! their bytes have landed, and dropped then.
//!
//! A buffer's memory is not dropped with the buffer: what holds it is the
//! buffer (until every byte has landed) and each storage request that names
//! memory in it, from the request's enqueue, where its destination is asked
//! ([`destination`], a [`Hold`]), to its end ([`landed`], or the request
//! dropped unrun). It is freed with the last of them, so a request still to
//! start or still writing never writes memory that is gone, whatever the
//! bytes said landed; and while a request holds it no other buffer is made
//! at its address, so a request's end names its own buffer.
//!
//! **Kept textures.** A mip handle's texture is named by its content
//! ([`Name`]): the hash of its mip file's path (the file record's +36), the
//! texinfo's index in that file, and the first title level it holds; what
//! names the bytes of a level set for the whole run.
//! Not the file's index or the texinfo's address (reused
//! after an unregister), not the texture's key alone (two files may hold
//! it). The name has no kind: a level's texels on the card are the same
//! whichever read brought them, whole or in place, shifted or not (the
//! host texture of a description and first level is one shape,
//! `crate::texevents::handle_shape`; the kind and `shifted` change only
//! where the read's bytes lie, which the detiling undoes). That is a
//! premise, checked by `VICTORYX_KEPT_CHECK` ([`kept_check`]).
//!
//! The store ([`Store`], under the handles' lock) indexes every complete
//! such texture on the card by its name, with its users: the handles that
//! show it and the open changes that took it. A texture enters it when a
//! change that made it completes with every piece of its levels in it (its
//! own reads and the card copies of the levels it keeps, from a texture
//! that was whole too); one of a name whose texture a handle shows already
//! is shown, not indexed, and retired as before. A texture whose users are
//! gone is kept (the kept side): where it was retired before, at its
//! handle's release and when a completed change puts another texture in
//! its place. One the host never made is not kept; one the title's CPU
//! reads (`cpu_read`) is never named. Loaded handles have no name.
//!
//! Where a change is opened ([`hand_out`], [`set_levels`]) the store is
//! asked for the name at the change's first level. Found (shown, or kept:
//! the kept one goes back to the shown side), the change takes that
//! texture as a user: no buffer, no read, no detiling, no upload, no card
//! copy, and it is complete when it is [`issued`] (in its turn among the
//! handle's changes, as a drop in place is). The front end asks
//! ([`wants_reads`]) and makes no storage read for such a change; the
//! job's stamp, lists and the pool's count stay the title's. Not found, the
//! change is as before.
//!
//! The order that makes a found texture safe to show: a texture is in the
//! store only once the change that made it completed, and that change
//! queued every op that writes the texture (its uploads, the card copies
//! into it) before its own exchange, under the queue's lock; nothing writes
//! a texture after that. The found change's exchange is queued after them,
//! so the drain sends the texture's copies (if they are still queued: a
//! texture shown, or kept, before its first drain) ahead of the exchange
//! and of the slots it makes again; the texture's `sent` is its first
//! drain's, kept (`crate::texevents::Hosted::set_sent`), so a slot made
//! to show a texture drained long ago is not held, and one drained in the
//! same submission is held until that submission's lists are behind it, as
//! any new texture. A texture shown by two handles is two registry entries
//! of one `Hosted` (`crate::texevents::handle_shows`): the `Arc` is the
//! card resource and its drain state, shared; what is per entry (its
//! slots, their holds and lingers) is the registry's, by handle.
//!
//! **The limit.** The kept textures are a cache of the card's budget
//! (`crate::cardmem`): they may hold what the target leaves. While the
//! card's use is far under the target nothing is dropped, and the host
//! textures' heaps grow as they fill (`crate::texheap`). Near it they stop
//! growing, and the kept side is dropped least recently kept first (with
//! `VICTORYX_TEX_KEEP_HOT`, the ones never taken back before the ones taken
//! back: [`KeepHot`]; the same bytes go either way) until
//! the heaps' free space is the budget's reserve and what the use is past
//! the target less the reserve: `free >= use + reserve - target`, so that
//! what is in use and not free space fits under the target with the
//! reserve, which the next textures take. With the use past the target
//! from other pools that asks for more free space than the reserve, down
//! to nothing kept: a heap all of whose textures went is given back to the
//! system by the allocator. The measure is the heaps' free space and not
//! the system's figure alone, because a dropped texture's piece goes back
//! to its heap and the heap stays while a texture is in it: the memory in
//! use does not fall at once, and dropping while it is above a limit
//! emptied the store (in a driven run with a limit of 15 GB, 3.4 GB of kept
//! textures went in six seconds with the use unchanged, and nothing was
//! kept after). Looked
//! at once a frame, where a texture is kept or a submission is sent
//! ([`submission`]); the bytes dropped count as free until their textures
//! can have gone. Nothing a user holds is dropped. The title's pool count never holds a kept texture: the release
//! counts as before.
//!
//! **Loaded handles.** A third kind beside the two above: a loaded
//! texture's (one whose place constructor is `tex_init_loaded_q`, replaced
//! whole in the front end), from its place to its release. Its bytes come
//! with its resource's physical chunk, read into the arena before the place,
//! so the handle is handed out with them ([`hand_out_loaded`]): they are
//! detiled there, on the placing thread, by the full layout of the
//! description, its upload queued with the handle's exchange, and the handle
//! is complete at once and never changes its level set (the mip handles'
//! calls refuse it, counted). Its views are the handle's as for the other
//! kinds. Its texture rests in the shader-read and copy-source states
//! (`crate::texevents::Hosted::for_loaded`): a view and a copy out of it
//! both read it there with no move.
//!
//! The handle lives while the texture's memory field or a resource object
//! of the layer's names it: the field by the front end's word
//! ([`field_names`]: once `tex_create_d3d_resource` returned, and at the
//! replaced `tex_release`), an object from its making at the handle
//! ([`object_asked`], `crate::resource` `at_handle`: its texture is the
//! handle's, which a list moves for a use its resting state does not hold
//! and back before it closes, `HostList::own_use`) to its last Release
//! ([`object_gone`]). One that nothing names when the field is first said
//! is released there, counted.
//!
//! A CPU reader's image of a level ([`level_image`]) is made when it
//! asks, since which textures are read is known only then: from the
//! upload memory while the upload has not gone to the queue, else by a copy
//! on the card into a read-back buffer that the asking thread waits for. A
//! texture with an object is refused there (said): its state between lists
//! is the title's lists' to change.
//!
//! The arena pages that hold nothing but loaded textures' bytes are given
//! up at the end of the place ([`placed_pages`], `crate::streamed::placed`):
//! the ranges handed out on the placing thread are noted until then.
//!
//! **Premises.** What the design takes from the title and could be wrong is
//! counted and said once per kind in every build, with the counts in the
//! periodic line ([`line`]): a handle not known, or used after its release;
//! a view or object of another description than the handle's; bytes
//! landing past a buffer, at a handle, or twice in a buffer (requests that
//! overlap); a buffer never completed (a view naming levels whose
//! reads have not landed, a release with reads still to land, a read that
//! failed); a level's place in the layout disagreeing with a read's or a
//! loaded texture's bytes or size; a read with no change open; a handle of
//! one kind used as the other; an object at a loaded handle in a layout
//! that writes, or mapped; a texture view or object in a resource's chunk
//! of the streaming arena;
//! a CPU reader's texture with an object; a level not read back; pages the
//! system would not take back; of the kept textures: a mip texture with no
//! name; a name found with another description than the change's (the name
//! does not name one texture); a read made for a change answered from the
//! store; levels detiled again that differ from what filled the found
//! texture (`VICTORYX_KEPT_CHECK`); no budget reported for the card.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};

use parking_lot::{Condvar, Mutex, RwLock};
use rustc_hash::FxHashMap;
use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;
use crate::texevents::{Hosted, Shape};

/// The bit every handle has set and no address has.
pub const HANDLE: u64 = 1 << 62;

/// Whether `value`, read where the title keeps a texture's memory, is a
/// handle (of this module's making or not: [`view`] and the others count one
/// they do not know).
pub const fn is_handle(value: u64) -> bool {
    value & HANDLE != 0
}

/// Bits of a handle's index, and of its generation above it.
const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;
/// The bits of a handle a view's record carries (`crate::descriptor`).
pub(crate) const RECORD_BITS: u32 = INDEX_BITS + GENERATION_BITS;
const RECORD_MASK: u64 = (1 << RECORD_BITS) - 1;

fn handle_of(index: u32, generation: u16) -> u64 {
    HANDLE | u64::from(generation) << INDEX_BITS | u64::from(index)
}

/// The index and generation of `value`, if it has a handle's shape.
fn parts(value: u64) -> Option<(u32, u16)> {
    if !is_handle(value) || value & !(HANDLE | RECORD_MASK) != 0 {
        return None;
    }
    Some(((value & ((1 << INDEX_BITS) - 1)) as u32, (value >> INDEX_BITS) as u16))
}

/// The bits a view's record carries for `value` (a handle where a view's
/// address was): a value of another shape is recorded with generation 0,
/// which no handle has.
pub(crate) fn to_record(value: u64) -> u64 {
    match parts(value) {
        Some(_) => value & RECORD_MASK,
        None => value & ((1 << INDEX_BITS) - 1),
    }
}

/// The handle a view's record names by [`to_record`]'s bits.
pub(crate) fn from_record(bits: u64) -> u64 {
    HANDLE | bits & RECORD_MASK
}

/// What a handle stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A level set read whole into a range of its own (the title's fresh
    /// range): the levels from `first` on, laid out from offset 0.
    Whole,
    /// A texture's in-place memory: every level at its place in the full
    /// layout, per slice, of which the levels from `first` on are resident.
    InPlace,
}

/// A range the title asks for.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub kind: Kind,
    /// The title's texinfo (its address: a name for the diagnostics).
    pub texinfo: usize,
    /// The class's key (the class table entry's first qword).
    pub class: u64,
    /// The console description of the class's full texture, as the title's
    /// `tex_desc_to_d3d_desc_thunk(class + 8, bind 8, allow_swizzle 1)`
    /// writes it and as the title's views of the texture carry it.
    pub desc: [u32; 14],
    /// The first title level (of `desc`'s levels) the range will hold when
    /// its reads have landed.
    pub first: u32,
    /// The bytes the title asked its allocator for.
    pub size: u64,
    /// The title's CPU reads this texture's finest level
    /// ([`cpu_image`]): a plain image of level 0 is kept when it is detiled.
    pub cpu_read: bool,
    /// A whole range whose bytes are the image of the description shifted
    /// to start at `first` (width and height halved `first` times, `first`
    /// levels fewer), not a prefix of the full description's image: the
    /// title's cube view of a whole range (`desc_rewrite_texture_srv_mip_range`
    /// 0x144ECC6C6), whose faces lie one such image apart.
    pub shifted: bool,
    /// What names its content but the first level ([`Name`]); none where
    /// the front end found no file record for the texinfo.
    pub content: Option<Content>,
}

/// A mip texture's content but its first level: the hash of its mip file's
/// path (the file record's +36) and the texinfo's index in that file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Content {
    pub path: u32,
    pub index: u32,
}

/// What names a mip handle's texture: its content and the first title level
/// it holds (module comment, "Kept textures").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Name {
    path: u32,
    index: u32,
    first: u32,
}

/// With [`kept_check`]: a hash of the detiled bytes of each (level, slice)
/// piece of a texture, with the kind and `shifted` of the handle whose read
/// brought it.
type Hashes = BTreeMap<(u32, u32), (u64, Kind, bool)>;

/// A change of a handle's level set ([`hand_out`], [`set_levels`]).
struct Change {
    /// Its number in the handle's changes.
    id: u64,
    /// The first title level the handle holds once it is complete.
    first: u32,
    /// The title levels it brings, `[from, to)`: those the handle did not
    /// hold before it (none for a drop).
    new: (u32, u32),
    /// The texture of its levels; none where the layout library does not
    /// know the description, or the host makes no such texture.
    shape: Option<Arc<Shape>>,
    hosted: Option<Arc<Hosted>>,
    /// Its buffers not yet landed and detiled.
    open: u32,
    issued: bool,
    /// The new levels' pieces detiled from its buffers, (level, slice).
    done: BTreeSet<(u32, u32)>,
    /// The name of its texture, if the handle's content has one.
    name: Option<Name>,
    /// Its texture was found in the store ([`Store::find`]): the change is
    /// one of its users and reads nothing (but with [`kept_check`]); with
    /// the texture's hashes.
    found: bool,
    found_hashes: Option<Arc<Hashes>>,
    /// With [`kept_check`]: the hashes of the pieces its reads brought.
    hashes: Hashes,
}

/// A handle's record.
struct Record {
    range: Range,
    /// `range.desc` as the views' descriptions are compared
    /// (`crate::resource::placed_desc_key`).
    key: [u32; 14],
    /// The texture the handle shows (the registry's entry at the handle):
    /// its first title level, shape and texture. None before the first
    /// change is complete.
    shown: Option<(u32, Arc<Shape>, Arc<Hosted>)>,
    /// The name under which the store has the texture shown, if it is the
    /// store's (the handle is one of its users); whether it holds every
    /// piece of its levels; with [`kept_check`], its pieces' hashes.
    shown_name: Option<Name>,
    shown_whole: bool,
    shown_hashes: Option<Arc<Hashes>>,
    /// The first level of the last change opened.
    target: u32,
    /// Changes not complete, oldest first.
    changes: VecDeque<Change>,
    next_change: u64,
    /// With `range.cpu_read`: level 0's slices detiled so far, and the
    /// image once they all are.
    cpu_slices: BTreeMap<u32, Vec<u8>>,
    cpu_image: Option<CpuImage>,
    /// A loaded handle's own ([`hand_out_loaded`]); none for a mip handle.
    /// A loaded handle's `range` is its texture as one load: the texture
    /// object for the texinfo, no class, kind [`Kind::Whole`] from level 0,
    /// its bytes' size; it has no changes, and shows its one texture from
    /// its hand-out on.
    loaded: Option<Box<Loading>>,
}

/// A transient buffer: the destination of one read of a handle.
struct Buffer {
    handle: u64,
    /// The change it was asked for; none: its bytes are dropped (a handle
    /// not known, or with no change open).
    change: Option<u64>,
    /// Its place in the range's image (from the value of the memory field).
    offset: u64,
    /// Its bytes: the map's reference, given up when every byte has landed
    /// (module comment, "Release").
    memory: Arc<Memory>,
    /// The pieces said landed ([`landed`]): disjoint ranges from its start,
    /// start to end, those that meet or touch joined; the bytes they cover;
    /// whether a request into it failed.
    landed: BTreeMap<usize, usize>,
    covered: usize,
    failed: bool,
    /// With [`kept_check`], a read of a change answered from the store:
    /// what its bytes are compared with.
    check: Option<Box<Check>>,
}

/// A transient buffer's bytes, freed with the last reference to them: the
/// map's, and one per storage request that names memory in them, from the
/// request's enqueue to its end ([`Hold`]).
///
/// With [`read_pool`] active (`VICTORYX_MIPS_READ_POOL`: auto-enabled on
/// `> 16 GiB` RAM hosts, `=1` forced on, `=0` off) the bytes are a block of
/// a power-of-two size class taken back from an earlier buffer where one is
/// idle, and given back at the end; when off, zeroed bytes of their own,
/// freed at the end.
struct Memory {
    at: *mut u8,
    len: usize,
    /// The block's bytes: its class's for a pooled one ([`read_pool`]), else
    /// `len`.
    cap: usize,
    pooled: bool,
}

// SAFETY: plain heap memory, written by the storage workers through their
// requests' destinations (each request its own bytes) and read by the
// detiling once every byte has landed.
unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

impl Memory {
    /// `len` zeroed bytes.
    fn zeroed(len: usize) -> Arc<Memory> {
        if let Some(memory) = read_pool::take(len) {
            return Arc::new(memory);
        }
        let at = Box::into_raw(vec![0u8; len].into_boxed_slice()).cast::<u8>();
        Arc::new(Memory { at, len, cap: len, pooled: false })
    }

    /// The bytes, to read.
    ///
    /// # Safety
    /// Every byte has landed: no request writes them but one that brings
    /// bytes already landed again (said, [`OUTSIDE`]).
    unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: `zeroed`'s allocation, live while `self` is; the caller's.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        if self.pooled {
            read_pool::give(self.at, self.len, self.cap);
            return;
        }
        // SAFETY: the box `zeroed` made, freed only here.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.at, self.len)) });
    }
}

/// `VICTORYX_MIPS_READ_POOL` (unset or `auto`: enabled on `> 16 GiB` RAM hosts;
/// `=1` / `on`: forced on; `=0` / `off`: disabled): the blocks of mip handles'
/// transient read buffers are kept when a buffer ends, by power-of-two size class from
/// 4 KiB, up to 128 MiB of them idle, and the next buffer of the class takes
/// one. A fresh buffer is fresh pages from the system, each faulted in and
/// zeroed by the kernel on the first write of a storage worker (about 16,000
/// faults for 64 MiB), which delays the texture's arrival; a kept block's
/// pages are in already. Blocks idle for [`IDLE`] are freed
/// ([`trim`], from [`submission`]).
///
/// Every idle block is all zeros, so a taken one is handed out as it is: a
/// storage request writes only the bytes it produces (a stream that ends
/// short of its destination, a plain read smaller than it), and the rest
/// must read as zeros, as a fresh buffer's do. A block is cleared over its
/// buffer's length when it is given back ([`give`]), on the thread that
/// drops the buffer's last reference (the landing storage worker or the
/// detile), never on the title's thread that asks for the buffer
/// ([`read_into`]): clearing tens of MiB there would put on a title
/// thread the very cost the pool exists to keep off it. Bytes past the
/// length were never written (a new block is zeroed, and no request names
/// memory outside its buffer, [`destination`]). (VODKA's form needs
/// no clearing because its storage queue writes the tails as zeros.) So what
/// is detiled is the same either way; only where the bytes come from
/// changes. A failed read is never detiled ([`landed`]). Off on `<= 16 GiB`
/// hosts unless forced on (`=1`): a buffer of its own, as before. Read once.
///
/// Ported from `skuza-oss/vodka` (`mips.rs` read pool, at `da4549a`,
/// GPL-3.0-or-later).
mod read_pool {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::{Duration, Instant};

    use parking_lot::Mutex;

    use super::Memory;

    /// The smallest class: 4 KiB.
    const MIN_SHIFT: u32 = 12;
    /// Classes up to 128 MiB; a larger buffer has bytes of its own.
    const CLASSES: usize = 16;
    /// The most bytes kept idle.
    const MOST: usize = 128 << 20;
    /// A block idle this long is freed.
    const IDLE: Duration = Duration::from_secs(10);

    struct Pool {
        /// By class: the idle blocks' addresses and since when they are idle.
        idle: [Vec<(usize, Instant)>; CLASSES],
        bytes: usize,
    }

    static POOL: Mutex<Pool> = Mutex::new(Pool { idle: [const { Vec::new() }; CLASSES], bytes: 0 });
    /// Buffers that took a kept block, and those that found none.
    pub(super) static TAKEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

    pub(super) fn enabled_for(value: Option<&str>, total_phys: Option<u64>) -> bool {
        let auto = || total_phys.is_some_and(|total| total > super::SMALL_HOST_RAM_BYTES);
        let Some(raw) = value else {
            return auto();
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
            return auto();
        }
        if let Some(explicit) = vx_core::switch::on_off(trimmed) {
            return explicit;
        }
        tracing::warn!(
            value = raw,
            "VICTORYX_MIPS_READ_POOL: unknown value, falling back to auto (> 16 GiB RAM)"
        );
        auto()
    }

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let value = std::env::var("VICTORYX_MIPS_READ_POOL").ok();
            let total_phys = super::host_memory_status().map(|(total, _, _)| total);
            let on = enabled_for(value.as_deref(), total_phys);
            if on {
                tracing::info!("mips: transient read buffers kept for reuse (VICTORYX_MIPS_READ_POOL)");
            }
            on
        })
    }

    /// The class of a buffer of `len` bytes, and its block's size; none past
    /// the largest class.
    pub(super) fn class_of(len: usize) -> Option<(usize, usize)> {
        let cap = len.max(1).checked_next_power_of_two()?.max(1 << MIN_SHIFT);
        let class = (cap.trailing_zeros() - MIN_SHIFT) as usize;
        (class < CLASSES).then_some((class, cap))
    }

    /// `len` zeroed bytes from the pool: a kept block (zeroed when it was
    /// given back, [`give`]), or a new one of the class; none with the pool
    /// off or past its classes.
    pub(super) fn take(len: usize) -> Option<Memory> {
        if !on() {
            return None;
        }
        pooled(len)
    }

    /// [`take`] with the pool on.
    pub(super) fn pooled(len: usize) -> Option<Memory> {
        let (class, cap) = class_of(len)?;
        let kept = {
            let mut pool = POOL.lock();
            let kept = pool.idle[class].pop();
            if kept.is_some() {
                pool.bytes -= cap;
            }
            kept
        };
        let at = match kept {
            Some((at, _)) => {
                TAKEN[0].fetch_add(1, Relaxed);
                // No clearing here, on the title's thread: the block is all
                // zeros already ([`give`]). The buffer owns it from here.
                at as *mut u8
            }
            None => {
                TAKEN[1].fetch_add(1, Relaxed);
                Box::into_raw(vec![0u8; cap].into_boxed_slice()).cast::<u8>()
            }
        };
        Some(Memory { at, len, cap, pooled: true })
    }

    /// A pooled buffer's block of `cap` bytes, of which the buffer's `len`
    /// may have been written, given back: cleared over `len` and kept while
    /// the pool holds less than [`MOST`], else freed uncleared. Runs where
    /// the buffer's last reference goes (a storage worker or the detile),
    /// so the clearing stays off the title's threads ([`take`] hands a kept
    /// block out as it is). The room is taken under the pool's lock, the
    /// clearing done outside it, so no taker waits on a clearing.
    pub(super) fn give(at: *mut u8, len: usize, cap: usize) {
        let Some((class, _)) = class_of(cap) else {
            free(at, cap);
            return;
        };
        let room = {
            let mut pool = POOL.lock();
            let room = pool.bytes + cap <= MOST;
            if room {
                pool.bytes += cap;
            }
            room
        };
        if !room {
            free(at, cap);
            return;
        }
        // SAFETY: the block's `cap >= len` bytes, owned here until pushed.
        unsafe { std::ptr::write_bytes(at, 0, len.min(cap)) };
        POOL.lock().idle[class].push((at as usize, Instant::now()));
    }

    /// Frees the blocks idle for [`IDLE`] or longer (after the pool's lock).
    pub(super) fn trim() {
        if !on() {
            return;
        }
        let mut old = Vec::new();
        {
            let mut pool = POOL.lock();
            let mut freed = 0;
            for (class, idle) in pool.idle.iter_mut().enumerate() {
                let cap = 1usize << (class as u32 + MIN_SHIFT);
                idle.retain(|&(at, since)| {
                    let keep = since.elapsed() < IDLE;
                    if !keep {
                        old.push((at, cap));
                        freed += cap;
                    }
                    keep
                });
            }
            pool.bytes -= freed;
        }
        for (at, cap) in old {
            free(at as *mut u8, cap);
        }
    }

    fn free(at: *mut u8, cap: usize) {
        // SAFETY: a block of `cap` bytes `take` made as a boxed slice, owned
        // by the caller and freed only here.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(at, cap)) });
    }
}

/// What a storage request whose destination lies in a transient buffer
/// holds, from its enqueue ([`destination`]) to its end ([`landed`], or the
/// request dropped unrun): the buffer's memory, and the bytes of it the
/// request writes, `[from, from + len)` from its start.
pub struct Hold {
    memory: Arc<Memory>,
    from: usize,
    len: usize,
}

/// A read made only for [`kept_check`]: the found texture and what filled
/// it, and what the read brings had the change not been found.
struct Check {
    name: Name,
    key: [u32; 14],
    kind: Kind,
    shifted: bool,
    first: u32,
    new: (u32, u32),
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    expected: Option<Arc<Hashes>>,
}

/// An index of handles: its next handle's generation and its record.
struct Slot {
    generation: u16,
    record: Option<Record>,
}

#[derive(Default)]
struct Mips {
    slots: Vec<Slot>,
    free: VecDeque<u32>,
    /// By the address of their bytes.
    buffers: BTreeMap<usize, Buffer>,
    store: Store,
}

static MIPS: RwLock<Option<Mips>> = RwLock::new(None);
/// Lock-free mirror of `MIPS.store.kept_bytes` for frame-thread and worker checks
/// (ported from `skuza-oss/vodka` `8ae22b0`, GPL-3.0-or-later).
static KEPT_BYTES: AtomicU64 = AtomicU64::new(0);

fn sync_kept_bytes(m: &Mips) {
    KEPT_BYTES.store(m.store.kept_bytes, Relaxed);
}

fn with_mips<R>(f: impl FnOnce(&mut Mips) -> R) -> R {
    let mut g = MIPS.write();
    let m = g.get_or_insert_with(Mips::default);
    let r = f(m);
    sync_kept_bytes(m);
    let evicted = std::mem::take(&mut m.store.evicted);
    drop(g);
    // Drop evicted D3D12 textures outside the global MIPS write lock so
    // COM/D3D12MA teardown never stalls streaming workers or title threads.
    drop(evicted);
    r
}

fn with_mips_read<R>(f: impl FnOnce(Option<&Mips>) -> R) -> R {
    let g = MIPS.read();
    f(g.as_ref())
}

/// Buffers registered and not landed: with none, a request's destination
/// is title memory, with no look at the map ([`destination`]).
static BUFFERS: AtomicU64 = AtomicU64::new(0);

/// What a drain puts on the queue for the handles (`Host::texture_send`),
/// in the order queued.
pub(crate) enum Op {
    /// Detiled levels into a change's texture: per subresource, the
    /// footprint of its bytes in `buffer`.
    Upload { into: Arc<Hosted>, buffer: ID3D12Resource, copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> },
    /// Raw tiled bytes detiled by compute into a copy-ready footprint.
    GpuUpload { into: Arc<Hosted>, subresource: u32, prepared: crate::detile_gpu::Prepared },
    /// Levels a change keeps, from the texture the handle showed into the
    /// change's: (source subresource, destination subresource).
    Copy { from: Arc<Hosted>, into: Arc<Hosted>, subresources: Vec<(u32, u32)> },
    /// `hosted` is the handle's texture from now on: the copies before
    /// this go ahead of the submission whose drain has it, and the slots
    /// showing the handle are made again after them.
    Shows { handle: u64, hosted: Arc<Hosted> },
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Op {}

static OPS: Mutex<Vec<Op>> = Mutex::new(Vec::new());

fn queue(ops: impl IntoIterator<Item = Op>) {
    OPS.lock().extend(ops);
}

/// What waits for the submission about to start, in order.
pub(crate) fn take() -> Vec<Op> {
    std::mem::take(&mut *OPS.lock())
}

/// The record of `handle`, or the premise its use breaks: not of a
/// handle's shape or never handed out ([`UNKNOWN`]), released ([`STALE`]).
fn record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record_in(&mut m.slots, handle)
}

fn record_ref(m: &Mips, handle: u64) -> Result<&Record, usize> {
    let (index, generation) = parts(handle).ok_or(UNKNOWN)?;
    let slot = m.slots.get(index as usize).ok_or(UNKNOWN)?;
    if generation == 0 {
        return Err(UNKNOWN);
    }
    if slot.generation != generation {
        return Err(STALE);
    }
    slot.record.as_ref().ok_or(STALE)
}

fn mip_record_ref(m: &Mips, handle: u64) -> Result<&Record, usize> {
    record_ref(m, handle).and_then(|r| if r.loaded.is_some() { Err(OTHER_KIND) } else { Ok(r) })
}

/// [`record`], in the handles' slots alone (beside the store).
fn record_in(slots: &mut [Slot], handle: u64) -> Result<&mut Record, usize> {
    let (index, generation) = parts(handle).ok_or(UNKNOWN)?;
    let slot = slots.get_mut(index as usize).ok_or(UNKNOWN)?;
    if generation == 0 {
        return Err(UNKNOWN);
    }
    if slot.generation != generation {
        return Err(STALE);
    }
    slot.record.as_mut().ok_or(STALE)
}

/// Opens a change of `r` to the levels from `first` on, bringing `new`:
/// with the store's texture of its name if it has one (no read), else a
/// texture of its own.
fn open_change(store: &mut Store, r: &mut Record, first: u32, new: (u32, u32)) {
    let shape = crate::texevents::handle_shape(&r.key, first);
    let name = r.range.content.filter(|_| !r.range.cpu_read).map(|c| Name { path: c.path, index: c.index, first });
    let found = match (&shape, name) {
        (Some(_), Some(name)) => store.find(name, &r.key, r.range.texinfo),
        _ => None,
    };
    let (hosted, found, found_hashes) = match found {
        Some((hosted, hashes)) => (Some(hosted), true, hashes),
        None => (shape.as_deref().and_then(Hosted::for_handle), false, None),
    };
    if shape.is_none() {
        premise(PLACE, || {
            format!(
                "the layout library knows no console layout of texinfo {:#x}'s description (class {:#x}): its levels \
                 are not uploaded",
                r.range.texinfo, r.range.class
            )
        });
    }
    let id = r.next_change;
    r.next_change += 1;
    r.target = first;
    r.changes.push_back(Change {
        id,
        first,
        new,
        shape,
        hosted,
        open: 0,
        issued: false,
        done: BTreeSet::new(),
        name,
        found,
        found_hashes,
        hashes: Hashes::new(),
    });
}

/// The levels of `r`'s description.
fn levels_of(r: &Record) -> u32 {
    crate::texevents::handle_shape(&r.key, 0).map_or(0, |s| s.layout().desc.mips)
}

/// A handle for `range`, with a host texture of its levels being filled: the
/// change is open until [`issued`]. Never 0.
pub fn hand_out(range: &Range) -> u64 {
    add(if range.kind == Kind::Whole { HANDED_WHOLE } else { HANDED_IN_PLACE }, 1);
    let key = crate::resource::placed_desc_key(&range.desc);
    if range.content.is_none() && !range.cpu_read {
        let texinfo = range.texinfo;
        premise(KEPT_UNNAMED, || format!("texinfo {texinfo:#x} handed out with no name: its textures are not kept"));
    }
    let mut record = Record {
        range: *range,
        key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: range.first,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: None,
    };
    let mips = levels_of(&record);
    with_mips(|m| {
        open_change(&mut m.store, &mut record, range.first, (range.first, mips.max(range.first)));
        insert(m, record)
    })
}

/// `record` under a handle of its own: [`HANDLE`] (no record's) when every
/// index is in use.
fn insert(m: &mut Mips, record: Record) -> u64 {
    let index = match m.free.pop_front() {
        Some(i) => i,
        None if m.slots.len() < 1 << INDEX_BITS => {
            m.slots.push(Slot { generation: 1, record: None });
            m.slots.len() as u32 - 1
        }
        None => {
            premise(UNKNOWN, || "every handle index is in use: a handle of no record is handed out".into());
            let_go(&mut m.store, &record);
            return HANDLE;
        }
    };
    let slot = &mut m.slots[index as usize];
    slot.record = Some(record);
    handle_of(index, slot.generation)
}

/// The record of a mip handle, or the premise its use breaks ([`record`]'s,
/// or [`OTHER_KIND`] for a loaded handle).
fn mip_record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record(m, handle).and_then(|r| if r.loaded.is_some() { Err(OTHER_KIND) } else { Ok(r) })
}

/// `handle`'s record goes and its index is free: a handle used from now on
/// names no record. Its registry entry leaves with it
/// (`crate::texevents::handle_released`, under the handles' lock: a change
/// that completes on a worker finds the record gone, and shows nothing at
/// the handle again).
fn free(m: &mut Mips, handle: u64) {
    let Some((index, _)) = parts(handle) else { return };
    let Some(slot) = m.slots.get_mut(index as usize) else { return };
    slot.record = None;
    slot.generation = slot.generation.wrapping_add(1).max(1);
    m.free.push_back(index);
    crate::texevents::handle_released(handle);
}

/// The in-place handle's level set becomes the levels from `first` on
/// (fewer than it holds: a growth, whose new levels' reads follow; more: a
/// drop, with no read). The change is open until [`issued`]; the handle
/// shows its levels as before until the change is complete. A change may be
/// opened while an earlier one of the handle still waits for its reads: they
/// complete in the order they were opened.
pub fn set_levels(handle: u64, first: u32) {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            return premise(kind, || format!("set_levels({handle:#x}, {first})"));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        let before = r.target;
        add(if first < before { GROWN } else { SHRUNK }, 1);
        open_change(&mut m.store, r, first, (first, before.max(first)));
    });
}

/// Whether the front end makes the storage reads of the handle's open
/// change: not for one whose texture was found in the store (but with
/// [`kept_check`], which reads it to compare). A handle not known reads, as
/// before ([`read_into`] counts it).
pub fn wants_reads(handle: u64) -> bool {
    with_mips_read(|m| match m.map(|m| mip_record_ref(m, handle)) {
        Some(Ok(r)) => kept_check() || !r.changes.back().is_some_and(|c| !c.issued && c.found),
        _ => true,
    })
}

/// The front end made no read of `len` bytes for a change answered from
/// the store (counted).
pub fn not_read(len: u64) {
    add(READS_SAVED, 1);
    add(READ_BYTES_SAVED, len);
}

/// The destination of one read of the handle's open change: real memory of
/// `len` bytes, for the bytes the title's memory held from `offset` (from
/// the value of the memory field) on. The title's read is issued with this
/// address; the bytes that land in it are this module's. Never null: for a
/// handle not known, or with no open change, the bytes are dropped when they
/// have landed (counted, said once).
pub fn read_into(handle: u64, offset: u64, len: u64) -> *mut u8 {
    if len == 0 {
        return std::ptr::NonNull::<u8>::dangling().as_ptr();
    }
    add(READS, 1);
    add(READ_BYTES, len);
    // Allocate and zero-fill outside `MIPS` so large 16-64 MiB transient
    // buffers never stall dstorage workers or the render thread.
    let memory = Memory::zeroed(len as usize);
    let at = memory.at;
    with_mips(|m| {
        let mut check = None;
        let change = match mip_record(m, handle) {
            Err(kind) => {
                premise(kind, || format!("read_into({handle:#x}, {offset:#x}, {len:#x})"));
                None
            }
            Ok(r) => {
                if offset.saturating_add(len) > r.range.size {
                    let size = r.range.size;
                    premise(PLACE, || {
                        format!("a read {offset:#x}+{len:#x} of handle {handle:#x} runs past its range of {size:#x} bytes")
                    });
                }
                let (key, kind, shifted) = (r.key, r.range.kind, r.range.shifted);
                match r.changes.back_mut().filter(|c| !c.issued) {
                    // A change answered from the store: read only for the
                    // check, which the change does not wait for.
                    Some(c) if c.found => {
                        if let (true, Some(name), Some(shape), Some(hosted)) =
                            (kept_check(), c.name, c.shape.clone(), c.hosted.clone())
                        {
                            check = Some(Box::new(Check {
                                name,
                                key,
                                kind,
                                shifted,
                                first: c.first,
                                new: c.new,
                                shape,
                                hosted,
                                expected: c.found_hashes.clone(),
                            }));
                        } else {
                            premise(KEPT_READ, || {
                                format!("read_into({handle:#x}, {offset:#x}, {len:#x}) of a change answered from the store")
                            });
                        }
                        None
                    }
                    Some(c) => {
                        c.open += 1;
                        Some(c.id)
                    }
                    None => {
                        premise(NO_CHANGE, || format!("read_into({handle:#x}, {offset:#x}, {len:#x}) with no change open"));
                        None
                    }
                }
            }
        };
        m.buffers.insert(
            at as usize,
            Buffer { handle, change, offset, memory, landed: BTreeMap::new(), covered: 0, failed: false, check },
        );
        BUFFERS.fetch_add(1, Relaxed);
        at
    })
}

/// Every read of the handle's open change has been asked for
/// ([`read_into`]): the change is complete when they have all landed, at
/// once if there is none.
pub fn issued(handle: u64) {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            return premise(kind, || format!("issued({handle:#x})"));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        match r.changes.iter_mut().rev().find(|c| !c.issued) {
            Some(c) => c.issued = true,
            None => return premise(NO_CHANGE, || format!("issued({handle:#x}) with no change open")),
        }
        advance(&mut m.store, handle, r);
    });
}

/// Whether a read into the handle is still to land (the title's question
/// before it releases or drops: `tex_mip_release_ready_q`,
/// `tex_mip_drop_ready_q` are true when this is false).
pub fn reads_pending(handle: u64) -> bool {
    with_mips_read(|m| match m.map_or(Err(UNKNOWN), |m| mip_record_ref(m, handle)) {
        Ok(r) => r.changes.iter().any(|c| c.open > 0),
        Err(kind) => {
            premise(kind, || format!("reads_pending({handle:#x})"));
            false
        }
    })
}

/// The handle is the title's no longer. Its texture is freed when no
/// submission in flight can read it and no slot shows it.
pub fn release(handle: u64) {
    with_mips(|m| {
        let pending = match mip_record(m, handle) {
            Ok(r) => r.changes.iter().any(|c| c.open > 0),
            Err(kind) => return premise(kind, || format!("release({handle:#x})")),
        };
        if pending {
            premise(UNLANDED, || format!("handle {handle:#x} released with reads still to land (dropped as they land)"));
        }
        add(RELEASED, 1);
        if let Ok(r) = record_in(&mut m.slots, handle) {
            let_go(&mut m.store, r);
        }
        free(m, handle);
    });
}

/// The store's textures `r` uses (its found changes', the one it shows) are
/// let go: those no other user holds are kept ([`Store::release`]).
fn let_go(store: &mut Store, r: &Record) {
    for c in r.changes.iter().filter(|c| c.found) {
        if let (Some(name), Some(hosted)) = (c.name, &c.hosted) {
            store.release(name, hosted);
        }
    }
    if let (Some(name), Some((_, _, hosted))) = (r.shown_name, &r.shown) {
        store.release(name, hosted);
    }
}

/// The title's view write for a texture whose memory field is a handle: the
/// arguments of the console's device method 0x230 as the title's view writer
/// built them (`resource` the texture's description, `desc` the view's, with
/// the handle where the address was: words 10 and 11), and the slot. The
/// slot is made at the next submission after the texture's copies; a handle
/// with no texture yet, or not known, gets a null slot.
///
/// # Safety
/// `resource` and `desc` are readable for the call; `slot` is a descriptor
/// slot the title owns, or 0.
pub unsafe extern "system" fn view(resource: *const [u32; 14], desc: *const [u32; 16], slot: u64) {
    if resource.is_null() || desc.is_null() {
        premise(UNKNOWN, || "a view of a handle with no description".into());
        return;
    }
    // SAFETY: the caller's descriptions.
    let (resource, desc) = unsafe { (resource.read_unaligned(), desc.read_unaligned()) };
    view_of(&resource, &desc, slot, false);
}

/// [`view`], also for device method 0x230 called with a handle
/// (`via_device`: a view writer the front end does not replace; counted).
pub(crate) fn view_of(resource: &[u32; 14], desc: &[u32; 16], slot: u64, via_device: bool) {
    let _zone = vx_tracy::zone_fine!("mips: a view of a handle");
    let handle = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    add(if via_device { VIEWS_DEVICE } else { VIEWS }, 1);
    let first = crate::resource::first_mip(desc);
    with_mips_read(|m| match m.map_or(Err(UNKNOWN), |m| record_ref(m, handle)) {
        Err(kind) => premise(kind, || format!("a view of {handle:#x} at slot {slot:#x}")),
        Ok(r) => {
            if crate::resource::placed_desc_key(resource) != r.key {
                let (texinfo, class) = (r.range.texinfo, r.range.class);
                premise(OTHER_DESC, || {
                    format!(
                        "a view of handle {handle:#x} (texinfo {texinfo:#x}, class {class:#x}) with description \
                         {resource:x?}, not the handle's {:x?}",
                        r.key
                    )
                });
            }
            // Levels below those shown that a change still on its way
            // brings: the title swapped them in before their reads landed.
            if let Some((shown, ..)) = r.shown
                && first < shown
                && r.changes.iter().any(|c| c.first <= first)
            {
                premise(UNLANDED, || {
                    format!("a view of handle {handle:#x} from level {first}, whose reads have not all landed (shown from {shown})")
                });
            }
        }
    });
    if slot != 0 {
        crate::descriptor::write_mip_view(slot, View::Placed(false, *resource, *desc));
    }
}


/// Where a storage request's destination `[at, at + len)` lies.
pub enum Destination {
    /// In title memory (none of this module's).
    Title,
    /// Inside a transient buffer ([`read_into`]): written there, in the
    /// memory the hold keeps until the request has ended ([`landed`]).
    Buffer(Hold),
    /// At a handle, or partly inside a buffer: no memory to write (counted,
    /// said once).
    Refused,
}

/// Where the storage queue writes a request's bytes, asked when the request
/// is enqueued and kept with it to its end (`vx_hle` dstorage
/// `enqueue_request`, `into_destination`, [`landed`]): from then on the
/// request names the memory, so a buffer's memory is held from then on.
pub fn destination(at: usize, len: usize) -> Destination {
    if is_handle(at as u64) {
        premise(OUTSIDE, || format!("a read names {at:#x}+{len:#x}: a handle, as its destination"));
        return Destination::Refused;
    }
    if BUFFERS.load(Relaxed) == 0 {
        return Destination::Title;
    }
    let end = at.saturating_add(len);
    let found = with_mips_read(|m| {
        let Some(m) = m else {
            return Some(Destination::Title);
        };
        let before = m.buffers.range(..=at).next_back().filter(|&(&a, b)| a + b.memory.len > at);
        let after = m.buffers.range(at..end).next().filter(|&(&a, _)| a > at);
        match (before, after) {
            (Some((&a, b)), None) if end <= a + b.memory.len => {
                Some(Destination::Buffer(Hold { memory: b.memory.clone(), from: at - a, len }))
            }
            (None, None) => Some(Destination::Title),
            _ => None,
        }
    });
    found.unwrap_or_else(|| {
        premise(OUTSIDE, || format!("a read into {at:#x}+{len:#x} runs past a mip handle's buffer"));
        Destination::Refused
    })
}

/// Adds `[from, to)` to `landed` (a buffer's pieces landed: disjoint ranges,
/// start to end), joined with those it meets or touches: the bytes it adds
/// to those covered, and whether it meets bytes already landed.
fn cover(landed: &mut BTreeMap<usize, usize>, from: usize, to: usize) -> (usize, bool) {
    let joined: Vec<(usize, usize)> =
        landed.range(..=to).rev().take_while(|&(_, &end)| end >= from).map(|(&s, &e)| (s, e)).collect();
    let (mut start, mut end, mut before, mut twice) = (from, to, 0, false);
    for (s, e) in joined {
        landed.remove(&s);
        twice |= s < to && e > from;
        before += e - s;
        start = start.min(s);
        end = end.max(e);
    }
    landed.insert(start, end);
    (end - start - before, twice)
}

/// A storage request into `into` ended, `ok` or failed (`vx_hle`
/// dstorage, on the worker, before the status entry after it is written).
/// If that lies in a transient buffer, the bytes it names are landed; the
/// buffer whose every byte has then landed is detiled here and its uploads
/// queued, and the changes this completes are completed here. The request's
/// hold on the buffer's memory goes at the end.
pub fn landed(into: Destination, ok: bool) {
    let Destination::Buffer(hold) = into else { return };
    if hold.len == 0 {
        return;
    }
    // The buffer, once all its bytes have landed, with what its change
    // needs for the detiling (or, a read for the check, the found texture).
    enum Work {
        Change { id: u64, shape: Arc<Shape>, hosted: Arc<Hosted>, new: (u32, u32), cpu: bool, image: Image, origin: (Kind, bool) },
        Check(Box<Check>, Image),
    }
    type Image = Option<(Option<vx_formats::texture::Layout>, u32)>;
    let complete = with_mips(|m| {
        // The hold keeps the memory, so no other buffer starts at its
        // address: the entry there, if any, is the hold's buffer. None: every
        // byte of it had landed before, all this request's among them.
        let start = hold.memory.at as usize;
        let (from, len) = (hold.from, hold.len);
        let Some(b) = m.buffers.get_mut(&start) else {
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of a buffer at {start:#x} landed after all its bytes had")
            });
            return None;
        };
        let size = b.memory.len;
        if from + len > size {
            // (Not by `destination`, which refuses it: its bytes are not
            // counted.)
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} runs past it")
            });
            return None;
        }
        let (added, twice) = cover(&mut b.landed, from, from + len);
        b.covered += added;
        b.failed |= !ok;
        if twice {
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!(
                    "a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} brings bytes \
                     that had landed (requests that overlap): counted once"
                )
            });
        }
        if b.covered < size {
            return None;
        }
        let mut b = m.buffers.remove(&start)?;
        BUFFERS.fetch_sub(1, Relaxed);
        let handle = b.handle;
        if b.failed {
            premise(UNLANDED, || format!("a read into handle {handle:#x}'s buffer failed: its levels are not uploaded"));
        }
        // A read for the check alone: compared whether the handle lives or
        // not, with no change to wait for it.
        if let Some(check) = b.check.take() {
            if b.failed {
                return None;
            }
            let image = (check.shifted && check.first > 0).then(|| (shifted_layout(&check.key, check.first), check.first));
            return Some((b, Work::Check(check, image)));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return None };
        let id = b.change?;
        let cpu = r.range.cpu_read;
        let origin = (r.range.kind, r.range.shifted);
        let c = r.changes.iter_mut().find(|c| c.id == id)?;
        if let (Some(shape), Some(hosted), false) = (c.shape.clone(), c.hosted.clone(), b.failed) {
            let image = (r.range.shifted && c.first > 0).then(|| (shifted_layout(&r.key, c.first), c.first));
            return Some((b, Work::Change { id, shape, hosted, new: c.new, cpu, image, origin }));
        }
        // (Nothing to detile: the change goes on without it.)
        c.open -= 1;
        advance(&mut m.store, handle, r);
        None
    });
    let Some((b, work)) = complete else { return };
    let handle = b.handle;
    let shifted_image = |image: Image| match image {
        Some((Some(layout), first)) => Some((layout, first)),
        Some((None, first)) => {
            premise(PLACE, || {
                format!(
                    "the layout library knows no console layout of handle {handle:#x}'s description shifted to level \
                     {first}: its read is detiled by the full one"
                )
            });
            None
        }
        None => None,
    };
    // SAFETY: every byte of it has landed.
    let bytes = unsafe { b.memory.bytes() };
    let (id, d, shape, new, origin) = match work {
        Work::Check(check, image) => {
            let image = shifted_image(image);
            let d = detile(&check.shape, &check.hosted, check.new, b.offset, bytes, false, image.as_ref(), DETILED_BYTES, true, false);
            // (Its upload is not queued: the found texture stays as it is.)
            compare(&check, handle, &d.hashes);
            return;
        }
        Work::Change { id, shape, hosted, new, cpu, image, origin } => {
            let image = shifted_image(image);
            let d = detile(&shape, &hosted, new, b.offset, bytes, cpu, image.as_ref(), DETILED_BYTES, kept_check(), true);
            (id, d, shape, new, origin)
        }
    };
    if d.misplaced {
        let (offset, size) = (b.offset, b.memory.len);
        premise(PLACE, || {
            format!(
                "a read {offset:#x}+{size:#x} of handle {handle:#x} does not hold whole the levels {}..{} it brings where \
                 the layout puts them (size {:#x}, slice size {:#x}, {} slices, {:?}, thick {}, {} samples): what it \
                 does not hold whole is not uploaded",
                new.0,
                new.1,
                shape.layout().size,
                shape.layout().slice_size,
                shape.layout().slices,
                shape.layout().desc.dimension,
                shape.layout().thick,
                shape.layout().desc.samples,
            )
        });
    }
    // The buffer goes here, its bytes in upload memory: the map's reference
    // to its memory with it, which the memory outlives while a request still
    // holds it.
    drop(b);
    with_mips(|m| {
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        // Queued under the handles' lock, before a completion it allows.
        if let Some(upload) = d.upload {
            queue([upload]);
        }
        queue(d.gpu);
        for (slice, image) in d.cpu {
            r.cpu_slices.insert(slice, image);
        }
        if r.range.cpu_read && r.cpu_image.is_none() {
            r.cpu_image = cpu_image_of(r, &shape);
        }
        let Some(c) = r.changes.iter_mut().find(|c| c.id == id) else { return };
        c.done.extend(d.done);
        c.hashes.extend(d.hashes.into_iter().map(|(piece, hash)| (piece, (hash, origin.0, origin.1))));
        c.open -= 1;
        advance(&mut m.store, handle, r);
    });
}

/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`.
const PLACEMENT: u64 = 512;

/// What a buffer's detiling made.
struct Detiled {
    upload: Option<Op>,
    gpu: Vec<Op>,
    /// The upload memory's mapping, from the start of its buffer (the
    /// footprints' offsets are from there): null with no upload.
    base: *const u8,
    /// The pieces detiled, (level, slice).
    done: Vec<(u32, u32)>,
    /// A level the change brings lies partly in the buffer, or none whole.
    misplaced: bool,
    /// Level 0's slices as plain images, for [`cpu_image`].
    cpu: Vec<(u32, Vec<u8>)>,
    /// Asked for ([`kept_check`]): a hash of each piece detiled, (level,
    /// slice).
    hashes: Vec<((u32, u32), u64)>,
}

/// A hash of a piece detiled into upload memory at `data` (its footprint's
/// offset from there): the bytes of its rows, not the rows' padding.
///
/// # Safety
/// `data` holds the footprint.
unsafe fn piece_hash(data: *const u8, f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT, rows: u32, row_bytes: u64) -> u64 {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    let (rows, pitch) = (rows as usize, f.Footprint.RowPitch as usize);
    for row in 0..f.Footprint.Depth as usize * rows {
        // SAFETY: the caller's.
        h.update(unsafe { std::slice::from_raw_parts(data.add(f.Offset as usize + row * pitch), row_bytes as usize) });
    }
    h.digest()
}

/// The console layout of the description `key` shifted to start at level
/// `first`, as the title shifts it (`desc_rewrite_texture_srv_mip_range`
/// 0x144ECC6C6: the width and the height shifted right by `first`, `first`
/// levels fewer).
fn shifted_layout(key: &[u32; 14], first: u32) -> Option<vx_formats::texture::Layout> {
    let mut k = *key;
    let width = ((u64::from(k[5]) << 32) | u64::from(k[4])) >> (first & 0x3F);
    k[4] = width as u32;
    k[5] = (width >> 32) as u32;
    k[6] >>= first & 0x1F;
    let levels = ((k[7] >> 16) as u16).wrapping_sub(first as u16);
    k[7] = (k[7] & 0xFFFF) | (u32::from(levels) << 16);
    crate::resource::placed_layout(&k)
}

/// Where the layout puts level `level` of slice `slice` in the range's
/// image: `[start, end)`.
fn place(layout: &vx_formats::texture::Layout, level: u32, slice: u32) -> (u64, u64) {
    let m = &layout.mips[level as usize];
    let start = u64::from(slice) * layout.slice_size + m.offset;
    let extent = match m.tail {
        Some(_) => layout.alignment,
        None => u64::from(m.pitch) * u64::from(m.rows) * u64::from(layout.desc.element_bytes),
    };
    (start, start + extent)
}

/// The subresource of `hosted` (of `shape`) that holds title level `level`
/// of slice `slice`, if it holds it.
fn subresource(shape: &Shape, hosted: &Hosted, level: u32, slice: u32) -> Option<u32> {
    let (base, held) = shape.levels();
    if level < held.max(base) {
        return None;
    }
    let d = hosted.desc();
    let mips = u32::from(d.MipLevels).max(1);
    let slices = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    (level - base < mips && slice < slices).then_some(slice * mips + level - base)
}

/// Upper bound on cached `(D3D12_RESOURCE_DESC, subresource)` footprint entries.
const FOOTPRINT_CACHE_CAP: usize = 16_384;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FootprintKey {
    dimension: i32,
    width: u64,
    height: u32,
    depth_or_array: u16,
    mip_levels: u16,
    format: i32,
    sample_count: u32,
    sample_quality: u32,
    layout: i32,
    flags: i32,
    sub: u32,
}

impl FootprintKey {
    #[inline]
    fn new(d: &D3D12_RESOURCE_DESC, sub: u32) -> Self {
        Self {
            dimension: d.Dimension.0,
            width: d.Width,
            height: d.Height,
            depth_or_array: d.DepthOrArraySize,
            mip_levels: d.MipLevels,
            format: d.Format.0,
            sample_count: d.SampleDesc.Count,
            sample_quality: d.SampleDesc.Quality,
            layout: d.Layout.0,
            flags: d.Flags.0,
            sub,
        }
    }
}

type CachedFootprint = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64);

struct FootprintCache {
    map: RwLock<FxHashMap<FootprintKey, CachedFootprint>>,
}

impl FootprintCache {
    fn new() -> Self {
        Self {
            map: RwLock::new(FxHashMap::default()),
        }
    }

    fn get_or_query(&self, device: &ID3D12Device, d: &D3D12_RESOURCE_DESC, sub: u32) -> Option<CachedFootprint> {
        let key = FootprintKey::new(d, sub);
        if let Some(&cached) = self.map.read().get(&key) {
            return Some(cached);
        }
        let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let (mut rows, mut row_bytes, mut bytes) = (0u32, 0u64, 0u64);
        // SAFETY: outputs for one subresource.
        unsafe {
            device.GetCopyableFootprints(
                d,
                sub,
                1,
                0,
                Some(&mut fp),
                Some(&mut rows),
                Some(&mut row_bytes),
                Some(&mut bytes),
            );
        }
        if bytes == u64::MAX || bytes == 0 {
            return None;
        }
        let entry = (fp, rows, row_bytes, bytes);
        let mut map = self.map.write();
        if map.len() < FOOTPRINT_CACHE_CAP {
            map.insert(key, entry);
        }
        Some(entry)
    }
}

static FOOTPRINT_CACHE: std::sync::OnceLock<FootprintCache> = std::sync::OnceLock::new();

/// The footprint of subresource `sub` of a texture of description `d`, its
/// rows, the bytes of a row with no padding, and its bytes (cached per
/// `(desc, sub)` to eliminate repeated COM `GetCopyableFootprints` calls).
fn footprint(d: &D3D12_RESOURCE_DESC, sub: u32) -> Option<CachedFootprint> {
    let host = crate::host::host()?;
    FOOTPRINT_CACHE.get_or_init(FootprintCache::new).get_or_query(&host.device, d, sub)
}

/// `layout` with the levels `pieces` names of slice `slice` placed where they
/// lie in a buffer that holds the range's image from `offset`, `len` bytes:
/// one slice of the buffer's size, those levels at their offsets in it (the
/// others at 0, never detiled from it). Its detiling of a level reads the
/// level's bytes where the full layout's would read them in the image.
fn relocated(
    layout: &vx_formats::texture::Layout,
    slice: u32,
    offset: u64,
    len: u64,
    pieces: &[(u32, u32)],
    shift: u32,
) -> vx_formats::texture::Layout {
    let mut r = layout.clone();
    r.slices = 1;
    r.slice_size = len;
    r.size = len;
    for (level, m) in r.mips.iter_mut().enumerate() {
        m.offset = if pieces.contains(&(level as u32 + shift, slice)) { place(layout, level as u32, slice).0 - offset } else { 0 };
    }
    r
}

/// Level 0 of slice `part.slice` of `layout` detiled once from `tiled` into
/// a plain image with tight rows (element rows: block rows for block
/// compression), which the title's CPU reads ([`Detiled::cpu`]), and that
/// image's rows copied into `upload` (the part's footprint, from its start)
/// at the footprint's pitch. Before, level 0 of a CPU-readable texture was
/// detiled twice from the tiled bytes: into the upload, then again into the
/// image; the copy writes the same row bytes the second walk would.
///
/// None, with nothing written, where the image does not stand for the
/// footprint: a volume, several samples, a footprint of more than one
/// depth slice or other rows than the level's, a row of another size, a
/// pitch below it, or an upload shorter than the last row's end (the
/// footprint need not hold padding after the last row). None too if the
/// detiling fails; the caller then detiles the part as before.
///
/// Ported from skuza-oss/vodka 3377e4e (GPL-3.0-or-later), adapted from
/// EmanuelErnesto's larp-more-better/larp-more-better#219 (9e8c02b,
/// GPL-3.0-or-later).
fn cpu_mip0(
    layout: &vx_formats::texture::Layout,
    tiled: &[u8],
    part: &crate::texture::Part,
    row_bytes: u64,
    upload: &mut [u8],
) -> Option<Vec<u8>> {
    let m = layout.mips.first()?;
    let f = part.footprint.Footprint;
    let pitch = f.RowPitch as usize;
    let row = m.width as usize * layout.desc.element_bytes as usize;
    if layout.desc.dimension == vx_formats::texture::Dimension::Tex3d
        || layout.desc.samples != 1
        || f.Depth != 1
        || part.rows != m.height
        || m.height == 0
        || row_bytes != row as u64
        || pitch < row
    {
        return None;
    }
    let rows = m.height as usize;
    let span = (rows - 1).checked_mul(pitch)?.checked_add(row)?;
    let upload = upload.get_mut(..span)?;
    let len = row.checked_mul(rows)?;
    let mut image = vec![0; len];
    layout.detile(tiled, 0, part.slice, &mut image, row, len).ok()?;
    if pitch == row {
        upload.copy_from_slice(&image);
    } else {
        for (out, src) in upload.chunks_mut(pitch).zip(image.chunks_exact(row)) {
            out[..row].copy_from_slice(src);
        }
    }
    Some(image)
}

/// Detiles the levels of `new` whose bytes lie whole in a buffer holding the
/// range's image from `offset` (`bytes`) into upload memory, as uploads into
/// `hosted`, of `shape`. A buffer that holds the whole image is detiled by
/// the layout as it is, whatever its kind (a volume's one level set, read
/// whole). A buffer that holds a part of it is cut by the levels' places,
/// for which the layout's slices must be the title's: one after the other,
/// every level of a slice in it (not 3D, thick or several samples).
///
/// `image`: the layout the range's bytes are in and the title level its
/// level 0 is, where that is not the texture's own ([`Range::shifted`]).
/// The bytes detiled are counted in `count`. With `hashes`, each piece
/// detiled is hashed ([`Detiled::hashes`]).
#[allow(clippy::too_many_arguments)]
fn detile(
    shape: &Shape,
    hosted: &Arc<Hosted>,
    new: (u32, u32),
    offset: u64,
    bytes: &[u8],
    cpu: bool,
    image: Option<&(vx_formats::texture::Layout, u32)>,
    count: usize,
    hashes: bool,
    gpu: bool,
) -> Detiled {
    let _zone = vx_tracy::zone!("mips: detile a read");
    let mut d = Detiled {
        upload: None,
        gpu: Vec::new(),
        base: std::ptr::null(),
        done: Vec::new(),
        misplaced: false,
        cpu: Vec::new(),
        hashes: Vec::new(),
    };
    let (layout, shift) = match image {
        Some((layout, shift)) => (layout, *shift),
        None => (shape.layout(), 0),
    };
    let three_d = layout.desc.dimension == vx_formats::texture::Dimension::Tex3d;
    let len = bytes.len() as u64;
    let end = offset + len;
    let whole = offset == 0 && len >= layout.size;
    if !whole && (layout.thick || three_d || layout.desc.samples != 1) {
        d.misplaced = true;
        return d;
    }
    let slices = if three_d { 1 } else { layout.slices };
    let mut pieces = Vec::new();
    for level in new.0.max(shift)..new.1.min(layout.desc.mips + shift) {
        for slice in 0..slices {
            if whole {
                pieces.push((level, slice));
                continue;
            }
            let (a, b) = place(layout, level - shift, slice);
            if a >= offset && b <= end {
                pieces.push((level, slice));
            } else if a < end && b > offset {
                d.misplaced = true;
            }
        }
    }
    if pieces.is_empty() {
        d.misplaced = true;
        return d;
    }
    // Each piece's footprint in the upload memory, from its start.
    let mut parts = Vec::with_capacity(pieces.len());
    let mut total = 0u64;
    for &(level, slice) in &pieces {
        let Some(sub) = subresource(shape, hosted, level, slice) else {
            d.misplaced = true;
            continue;
        };
        let Some((mut f, rows, row_bytes, n)) = footprint(hosted.desc(), sub) else {
            d.misplaced = true;
            continue;
        };
        let Some(aligned) = total.checked_next_multiple_of(PLACEMENT) else {
            d.misplaced = true;
            continue;
        };
        // Ensure padded last-row coverage and reject overflow (`larpcity/larp#6796`).
        let slice_bytes = u64::from(f.Footprint.RowPitch)
            .checked_mul(u64::from(rows))
            .and_then(|v| v.checked_mul(u64::from(f.Footprint.Depth.max(1))))
            .unwrap_or(n)
            .max(n);
        let Some(next_total) = aligned.checked_add(slice_bytes) else {
            d.misplaced = true;
            continue;
        };
        f.Offset = aligned;
        total = next_total;
        parts.push((level, slice, sub, f, rows, row_bytes, n));
    }
    if parts.is_empty() {
        return d;
    }
    // Materialize the host texture on the worker thread (outside `MIPS`) so
    // D3D12MA placement + CreatePlacedResource don't stall the render thread
    // in `Host::mips_send`. If the host cannot allocate VRAM for it, skip
    // allocating upload memory and detiling bytes that would be discarded.
    if hosted.texture(crate::texevents::Maker::Thread).is_none() {
        return d;
    }
    // Loaded textures retain CPU pointers into their upload buffer. Streamed
    // changes need those pointers only for CPU reads or kept-texture hashes.
    // Every other eligible piece is detiled by compute instead; a piece whose
    // GPU preparation declines (kill-switch, no pass, no scratch) stays here
    // and is detiled by the CPU as before.
    let mut cpu_parts = Vec::new();
    for (level, slice, sub, f, rows, row_bytes, n) in parts {
        let source = (|| {
            if !gpu || cpu || hashes {
                return None;
            }
            let m = &layout.mips[(level - shift) as usize];
            if rows != m.height
                || row_bytes != u64::from(m.width) * u64::from(layout.desc.element_bytes)
                || f.Footprint.Depth != 1
            {
                return None;
            }
            let (start, end) = place(layout, level - shift, slice);
            let start = usize::try_from(start.checked_sub(offset)?).ok()?;
            let end = usize::try_from(end.checked_sub(offset)?).ok()?;
            let source = bytes.get(start..end)?;
            crate::detile_gpu::prepare(layout, level - shift, source, f, n)
        })();
        if let Some(prepared) = source {
            d.done.push((level, slice));
            add(count, u64::from(f.Footprint.RowPitch) * u64::from(rows) * u64::from(f.Footprint.Depth));
            d.gpu.push(Op::GpuUpload { into: hosted.clone(), subresource: sub, prepared });
        } else {
            cpu_parts.push((level, slice, sub, f, rows, row_bytes, n));
        }
    }
    if cpu_parts.is_empty() {
        return d;
    }
    total = 0;
    for p in &mut cpu_parts {
        let Some(aligned) = total.checked_next_multiple_of(PLACEMENT) else {
            d.misplaced = true;
            return d;
        };
        let slice_bytes = u64::from(p.3.Footprint.RowPitch)
            .checked_mul(u64::from(p.4))
            .and_then(|v| v.checked_mul(u64::from(p.3.Footprint.Depth.max(1))))
            .unwrap_or(p.6)
            .max(p.6);
        let Some(next_total) = aligned.checked_add(slice_bytes) else {
            d.misplaced = true;
            return d;
        };
        p.3.Offset = aligned;
        total = next_total;
    }
    let Some((buffer, at, data)) = crate::texevents::upload_memory(total) else {
        add(NO_UPLOAD, 1);
        return d;
    };
    let mut copies = Vec::with_capacity(cpu_parts.len());
    let slices: BTreeSet<u32> = cpu_parts.iter().map(|p| p.1).collect();
    for slice in slices {
        // (The title's slice in the layout as it is; the one slice of a
        // relocated one.)
        // Whole reads already use the full layout. Borrow it instead of
        // cloning its mip metadata once per array/cube slice.
        let relocated_layout;
        let (r, in_layout) = if whole {
            (layout, slice)
        } else {
            relocated_layout = relocated(layout, slice, offset, len, &pieces, shift);
            (&relocated_layout, 0)
        };
        let these: Vec<&(u32, u32, u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64)> =
            cpu_parts.iter().filter(|p| p.1 == slice).collect();
        // Level 0 of a CPU-readable texture: detiled once, into the plain
        // image the title reads, and copied from it into the upload
        // ([`cpu_mip0`]); the other parts (and level 0 where that does not
        // apply) are detiled into the upload as before.
        let mut cpu_image = None;
        let mut detile_parts = Vec::with_capacity(these.len());
        for &&(level, _, _, footprint, rows, row_bytes, n) in &these {
            let part = crate::texture::Part { mip: level - shift, slice: in_layout, footprint, rows };
            if cpu && level == 0 && shift == 0 {
                // SAFETY: the upload memory holds `n` bytes at this part's
                // offset (at least, see `total`), which no other part's
                // footprint overlaps.
                let upload = unsafe { std::slice::from_raw_parts_mut(data.add(footprint.Offset as usize), n as usize) };
                cpu_image = cpu_mip0(r, bytes, &part, row_bytes, upload);
                if cpu_image.is_some() {
                    continue;
                }
            }
            detile_parts.push(part);
        }
        if !detile_parts.is_empty() && !crate::texture::detile_into(r, bytes, data, &detile_parts) {
            add(NOT_DETILED, 1);
            continue;
        }
        for &&(level, slice, sub, f, rows, row_bytes, _) in &these {
            d.done.push((level, slice));
            if hashes {
                // SAFETY: the upload memory holds the footprint, written by
                // the detiling just now.
                d.hashes.push(((level, slice), unsafe { piece_hash(data, &f, rows, row_bytes) }));
            }
            add(count, u64::from(f.Footprint.RowPitch) * u64::from(rows) * u64::from(f.Footprint.Depth));
            let mut f = f;
            f.Offset += at;
            copies.push((sub, f));
        }
        // The title's CPU reads level 0: a plain image of it, tight rows;
        // given only now that every part of the slice was detiled, as before.
        if let Some(image) = cpu_image {
            d.cpu.push((slice, image));
        } else if cpu && these.iter().any(|p| p.0 == 0) {
            let m = &layout.mips[0];
            let row_bytes = m.width as usize * layout.desc.element_bytes as usize;
            let mut image = vec![0u8; row_bytes * m.height as usize];
            let slice_bytes = image.len();
            if r.detile(bytes, 0, in_layout, &mut image, row_bytes, slice_bytes).is_ok() {
                d.cpu.push((slice, image));
            }
        }
    }
    if !copies.is_empty() {
        d.upload = Some(Op::Upload { into: hosted.clone(), buffer, copies });
        d.base = data.wrapping_sub(at as usize).cast_const();
    }
    d
}

/// The plain image of level 0 of `r` (of `shape`'s layout), once each of its
/// slices was detiled.
fn cpu_image_of(r: &mut Record, shape: &Shape) -> Option<CpuImage> {
    let layout = shape.layout();
    if (r.cpu_slices.len() as u32) < layout.slices {
        return None;
    }
    let m = layout.mips.first()?;
    let slices = std::mem::take(&mut r.cpu_slices);
    let bytes: Vec<u8> = slices.into_values().flatten().collect();
    Some(CpuImage {
        bytes: bytes.into(),
        width: layout.desc.width,
        height: layout.desc.height,
        depth: layout.slices,
        row_bytes: m.width * layout.desc.element_bytes,
        rows: m.height,
    })
}

/// Completes `r`'s changes that are complete, oldest first: each only once
/// the one before it is.
fn advance(store: &mut Store, handle: u64, r: &mut Record) {
    while r.changes.front().is_some_and(|c| c.issued && c.open == 0) {
        let Some(c) = r.changes.pop_front() else { break };
        complete(store, handle, r, c);
    }
}

/// `VICTORYX_WHOLE_LEVELS_STAY=0` (or `off`/`false`/`no`) lets a streaming mip
/// change with missing pieces replace a complete texture, as before; on by
/// default (ported from `iamsandakelum/ravana` `9606f6d8`, GPL-3.0-or-later).
fn whole_levels_stay() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_whole_levels_stay(std::env::var("VICTORYX_WHOLE_LEVELS_STAY").ok().as_deref()))
}

fn parse_whole_levels_stay(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether an incomplete change leaves a complete shown texture untouched.
#[inline]
fn stays_back(whole: bool, shown_whole: bool, stay_enabled: bool) -> bool {
    !whole && shown_whole && stay_enabled
}

/// The change `c` of `handle` is complete: the levels it keeps are copied on
/// the card from the texture the handle shows into its own, which the
/// handle shows from now on, and the drain makes the slots showing the
/// handle again after those copies. Its texture enters the store if it
/// holds every piece of its levels; the texture shown before is let go
/// ([`Store::release`]). A change found in the store shows its texture with
/// no copy (module comment, "Kept textures": the order).
fn complete(store: &mut Store, handle: u64, r: &mut Record, c: Change) {
    let (Some(shape), Some(hosted)) = (c.shape, c.hosted) else { return };
    if c.found {
        let Some(name) = c.name else { return };
        // The texture it shows already: the change's hold is let go.
        if r.shown.as_ref().is_some_and(|(_, _, h)| Arc::ptr_eq(h, &hosted)) {
            store.release(name, &hosted);
            return;
        }
        exchange(handle, r, c.first, shape.clone(), hosted.clone(), Vec::new());
        if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
            store.release(old_name, old);
        }
        r.shown = Some((c.first, shape, hosted));
        (r.shown_name, r.shown_whole, r.shown_hashes) = (Some(name), true, c.found_hashes);
        return;
    }
    let layout = shape.layout();
    let slices = if layout.desc.dimension == vx_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
    let missing = (c.new.0..c.new.1.min(layout.desc.mips))
        .flat_map(|level| (0..slices).map(move |slice| (level, slice)))
        .filter(|p| !c.done.contains(p))
        .count();
    if missing > 0 {
        premise(PLACE, || {
            format!(
                "handle {handle:#x}: {missing} of the (level, slice) pieces of levels {}..{} it brings were in no read \
                 whole: not uploaded",
                c.new.0, c.new.1
            )
        });
    }
    // The levels it holds already, with nothing brought: no change.
    if c.new.0 == c.new.1 && r.shown.as_ref().is_some_and(|(first, ..)| *first == c.first) {
        return;
    }
    // Whether it will hold every piece of its levels, and their hashes.
    let mut whole = missing == 0;
    let mut hashes = c.hashes;
    let mut ops = Vec::new();
    let mut card_copies = 0u64;
    let mut card_bytes = 0u64;
    let kept: Vec<u32> = (c.first..layout.desc.mips).filter(|l| !(c.new.0..c.new.1).contains(l)).collect();
    if !kept.is_empty() {
        match &r.shown {
            Some((_, old_shape, old)) => {
                whole &= r.shown_whole;
                let mut subresources = Vec::new();
                let mut lacking = 0;
                #[cfg_attr(not(feature = "diagnostics"), allow(unused_mut))]
                let mut bytes = 0;
                for &level in &kept {
                    for slice in 0..slices {
                        match (subresource(old_shape, old, level, slice), subresource(&shape, &hosted, level, slice)) {
                            (Some(from), Some(to)) => {
                                subresources.push((from, to));
                                #[cfg(feature = "diagnostics")]
                                {
                                    bytes += footprint(hosted.desc(), to).map_or(0, |f| f.3);
                                }
                                if let Some(&h) = r.shown_hashes.as_ref().and_then(|h| h.get(&(level, slice))) {
                                    hashes.insert((level, slice), h);
                                }
                            }
                            _ => lacking += 1,
                        }
                    }
                }
                if lacking > 0 {
                    whole = false;
                    premise(PLACE, || format!("handle {handle:#x}: {lacking} pieces of the levels it keeps are not in its texture"));
                }
                card_copies = subresources.len() as u64;
                card_bytes = bytes;
                if !subresources.is_empty() {
                    ops.push(Op::Copy { from: old.clone(), into: hosted.clone(), subresources });
                }
            }
            None => {
                whole = false;
                premise(PLACE, || {
                    format!("handle {handle:#x} keeps levels {kept:?} it never held (its first change brought none): not uploaded")
                });
            }
        }
    }
    if stays_back(whole, r.shown_whole, whole_levels_stay()) {
        add(KEPT_BACK, 1);
        return;
    }
    if card_copies > 0 {
        add(CARD_COPIES, card_copies);
        add(CARD_BYTES, card_bytes);
    }
    exchange(handle, r, c.first, shape.clone(), hosted.clone(), ops);
    let hashes = kept_check().then(|| Arc::new(hashes));
    let indexed = match c.name {
        Some(name) if whole => store.enter(name, r.key, &hosted, hashes.clone()).then_some(name),
        _ => None,
    };
    if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
        store.release(old_name, old);
    }
    r.shown = Some((c.first, shape, hosted));
    (r.shown_name, r.shown_whole, r.shown_hashes) = (indexed, whole, hashes);
}

/// `hosted` (of `shape`, from title level `first`) is `handle`'s texture
/// from now on, after `ops`: the registry's entry and the ops under the
/// queue's lock, so a drain takes both or neither (its making of the
/// handle's slots finds the new entry). A texture no drain has sent waits
/// behind the handle's entry until the drain that takes these ops has
/// sent them (`crate::texevents::handle_shows`, `handle_sent`): that drain
/// finds it waiting, as the registry has it before the ops are queued.
fn exchange(handle: u64, r: &Record, first: u32, shape: Arc<Shape>, hosted: Arc<Hosted>, mut ops: Vec<Op>) {
    ops.push(Op::Shows { handle, hosted: hosted.clone() });
    add(EXCHANGED, 1);
    let mut queued = OPS.lock();
    crate::texevents::handle_shows(handle, r.key, first, shape, hosted);
    queued.extend(ops);
}

/// A plain image of a texture's level ([`cpu_image`]: level 0;
/// [`level_image`]: the level asked for): tight rows (of blocks for a
/// block-compressed format), slices in order.
#[derive(Clone, Debug)]
pub struct CpuImage {
    pub bytes: std::sync::Arc<[u8]>,
    /// The level's width and height in texels, and its depth (a volume's)
    /// or slices.
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// The bytes of one row (of blocks) in `bytes`, and the rows of a slice.
    pub row_bytes: u32,
    pub rows: u32,
}

/// The plain image of level 0 kept for a handle handed out with
/// [`Range::cpu_read`]; none while level 0 has not been detiled for it.
pub fn cpu_image(handle: u64) -> Option<CpuImage> {
    with_mips_read(|m| match m.map_or(Err(UNKNOWN), |m| mip_record_ref(m, handle)) {
        Ok(r) => r.cpu_image.clone(),
        Err(kind) => {
            premise(kind, || format!("cpu_image({handle:#x})"));
            None
        }
    })
}

// ---------------------------------------------------------------------------
// Kept textures (module comment).

/// Frames after a drop when its bytes are taken to be free space of the
/// heaps by the allocator's own count: the slots that showed the texture keep it for up to
/// `crate::texevents`' two frames of linger, and its memory goes when the
/// submissions running at the drop have finished (`crate::host::retire`).
const GOING_FRAMES: u64 = 3;

/// A texture of the store.
struct Stored {
    hosted: Arc<Hosted>,
    /// The description it is of: a name found with another is not taken.
    key: [u32; 14],
    /// The handles that show it and the open changes that took it; none:
    /// kept, at `since` in [`Store::kept`], of `bytes`.
    users: u32,
    since: u64,
    bytes: u64,
    /// The frame it was last kept at, and how often it was taken back from
    /// the kept side ([`KeepHot`]).
    kept_frame: u64,
    reuses: u32,
    /// With [`kept_check`]: its pieces' hashes.
    hashes: Option<Arc<Hashes>>,
}

/// Every complete mip texture on the card by its name (module comment,
/// "Kept textures"). Under the handles' lock.
#[derive(Default)]
struct Store {
    by_name: FxHashMap<Name, Stored>,
    /// The kept side, least recently kept first: by when, the name.
    kept: BTreeMap<u64, Name>,
    tick: u64,
    kept_bytes: u64,
    /// Bytes dropped that the system may count still: submissions started
    /// and the frame at the drop, the bytes.
    going: VecDeque<(u64, u64, u64)>,
    /// The frame of the last look at the card's memory ([`Store::trim`]).
    looked: Option<u64>,
    /// The kept-side ceiling at that look (zero without a budget).
    limit: u64,
    /// Evicted textures deferred to drop outside the global `MIPS` write lock.
    evicted: Vec<Arc<Hosted>>,
}

impl Store {
    /// The texture of `name` for a change of a handle of description `key`
    /// (texinfo `texinfo`, for the premise), now one of its users, with its
    /// hashes; none: not on the card (counted).
    fn find(&mut self, name: Name, key: &[u32; 14], texinfo: usize) -> Option<(Arc<Hosted>, Option<Arc<Hashes>>)> {
        let Some(s) = self.by_name.get_mut(&name) else {
            add(NOT_FOUND, 1);
            return None;
        };
        if s.key != *key {
            let other = s.key;
            premise(KEPT_OTHER_DESC, || {
                format!("{name:?} (texinfo {texinfo:#x}) asked for with description {key:x?}; the store's is of {other:x?}")
            });
            add(NOT_FOUND, 1);
            return None;
        }
        if s.hosted.unmade() {
            add(NOT_FOUND, 1);
            return None;
        }
        if s.users == 0 {
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            KEPT_NONEMPTY.store(!self.kept.is_empty(), Relaxed);
            add(FROM_KEPT, 1);
            if keep_hot().is_some() && s.since >= HOT_BIT {
                add(KEPT_HOT_REUSED, 1);
            }
            s.reuses = s.reuses.saturating_add(1);
        } else {
            add(FROM_SHOWN, 1);
        }
        s.users += 1;
        Some((s.hosted.clone(), s.hashes.clone()))
    }

    /// `hosted`, a complete texture of `name` that a handle shows from now
    /// on, made by a change that was not found: the store's, with that
    /// handle its user, unless a texture of the name has users already (it
    /// was read again while another was on its way: shown, not indexed). A
    /// kept one of the name is dropped for it.
    fn enter(&mut self, name: Name, key: [u32; 14], hosted: &Arc<Hosted>, hashes: Option<Arc<Hashes>>) -> bool {
        if let Some(s) = self.by_name.get(&name) {
            if s.users > 0 {
                add(NOT_INDEXED, 1);
                return false;
            }
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            KEPT_NONEMPTY.store(!self.kept.is_empty(), Relaxed);
            add(SUPERSEDED, 1);
        }
        let stored = Stored { hosted: hosted.clone(), key, users: 1, since: 0, bytes: 0, kept_frame: 0, reuses: 0, hashes };
        self.by_name.insert(name, stored);
        true
    }

    /// One user of `name`'s texture `hosted` lets it go (a handle released,
    /// another texture shown in its place, a found change discarded). With
    /// none left it is kept, if the host made it; else it leaves the store.
    fn release(&mut self, name: Name, hosted: &Arc<Hosted>) {
        let Some(s) = self.by_name.get_mut(&name).filter(|s| Arc::ptr_eq(&s.hosted, hosted)) else { return };
        s.users = s.users.saturating_sub(1);
        if s.users > 0 {
            return;
        }
        let Some(bytes) = s.hosted.bytes() else {
            self.by_name.remove(&name);
            return;
        };
        self.keep(name, bytes, keep_hot().is_some(), crate::frame::current());
        self.trim();
    }

    /// `name`'s texture, of `bytes` on the card and with no users left, goes
    /// to the kept side at `frame` (not trimmed here). With `hot`
    /// (`VICTORYX_TEX_KEEP_HOT`, [`KeepHot`]) one taken back before is kept
    /// on the hot side of the keys, dropped after the others.
    fn keep(&mut self, name: Name, bytes: u64, hot: bool, frame: u64) {
        let Some(s) = self.by_name.get_mut(&name) else { return };
        self.tick += 1;
        let since = if hot && s.reuses > 0 { self.tick | HOT_BIT } else { self.tick };
        (s.since, s.bytes, s.kept_frame) = (since, bytes, frame);
        self.kept.insert(since, name);
        self.kept_bytes += bytes;
        KEPT_NONEMPTY.store(true, Relaxed);
        add(KEPT_ENTERED, 1);
    }

    /// Drops kept textures in [`Store::drop_next`]'s order (least recently
    /// kept first unless `VICTORYX_TEX_KEEP_HOT`), until the host
    /// textures' heaps have the free space the card's budget asks for
    /// (module comment, "The limit"; the bytes dropped whose textures may
    /// not have gone yet count as free). With no budget reported, nothing
    /// is kept. The card is queried once a frame. The ceiling is enforced
    /// at every keep because a frame can release tens of textures.
    fn trim(&mut self) {
        if self.kept.is_empty() {
            KEPT_NONEMPTY.store(false, Relaxed);
            return;
        }
        let frame = crate::frame::current();
        if self.looked == Some(frame) {
            self.trim_to_limit(frame);
            LAST_TRIM_FRAME.store(frame, Relaxed);
            KEPT_NONEMPTY.store(!self.kept.is_empty(), Relaxed);
            return;
        }
        self.looked = Some(frame);
        let finished = crate::host::finished();
        self.going.retain(|&(started, at, _)| finished < started || frame < at + GOING_FRAMES);
        let Some(f) = crate::cardmem::figures() else {
            premise(KEPT_NO_BUDGET, || {
                "the system reports no budget for the card's memory: nothing is kept, or up to VICTORYX_KEPT_MIPS_MB if set"
                    .into()
            });
            let cap = kept_cap();
            self.limit = kept_limit(None, cap.explicit, cap.ceiling);
            self.trim_to_limit(frame);
            LAST_TRIM_FRAME.store(frame, Relaxed);
            KEPT_NONEMPTY.store(!self.kept.is_empty(), Relaxed);
            return;
        };
        let cap = kept_cap();
        // Level-4 over-budget pressure (`skuza-oss/vodka` `60e4ffd` #1905/#1377):
        // drop all unpinned kept textures immediately unless explicitly overridden.
        self.limit = if f.over_budget() && cap.explicit.is_none() {
            0
        } else {
            kept_limit(Some(f.target()), cap.explicit, cap.ceiling)
        };
        self.trim_to_limit(frame);
        let going: u64 = self.going.iter().map(|g| g.2).sum();
        let asked = f.used.saturating_add(f.reserve()).saturating_sub(f.target());
        if asked != 0
            && let Some(mut free) = counted_free_for(f.used > f.target(), going, crate::texheap::bytes())
        {
            while free < asked {
                let Some(bytes) = self.drop_next(frame, keep_hot()) else { break };
                free += bytes;
            }
        }
        LAST_TRIM_FRAME.store(frame, Relaxed);
        KEPT_NONEMPTY.store(!self.kept.is_empty(), Relaxed);
    }

    fn trim_to_limit(&mut self, frame: u64) {
        while self.limit == 0 || self.kept_bytes > self.limit {
            if self.drop_next(frame, keep_hot()).is_none() {
                break;
            }
        }
    }

    /// Coalesces retirement-point byte totals sharing `(started, frame)` so
    /// `trim` does not scan thousands of duplicate tuples per frame
    /// (adapted from `skuza-oss/vodka` `a99e7d9`, GPL-3.0-or-later).
    fn note_drop(&mut self, started: u64, frame: u64, bytes: u64) {
        if let Some((last, at, total)) = self.going.back_mut()
            && *last == started
            && *at == frame
            && let Some(sum) = total.checked_add(bytes)
        {
            *total = sum;
            return;
        }
        self.going.push_back((started, frame, bytes));
    }

    /// The next kept texture leaves the store (counted): its bytes, none
    /// with nothing kept. The least recently kept one; with `hot`
    /// (`VICTORYX_TEX_KEEP_HOT`, [`KeepHot`]) in [`victim`]'s order, which
    /// drops the ones never taken back before the ones taken back (the bytes
    /// kept are the same either way: only which textures go changes). Its
    /// `Arc<Hosted>` is pushed to `self.evicted` so D3D12 COM teardown runs
    /// outside the `MIPS` write lock.
    fn drop_next(&mut self, frame: u64, hot: Option<KeepHot>) -> Option<u64> {
        let name = match hot {
            Some(hot) => {
                let by_name = &self.by_name;
                let (since, recent) =
                    victim(&self.kept, |n| by_name.get(n).map(|s| s.kept_frame), frame, KEEP_HOT_COLD_FRAMES, hot.frames)?;
                if since >= HOT_BIT {
                    add(KEPT_HOT_DROPPED, 1);
                } else if recent && self.kept.range(HOT_BIT..).next().is_some() {
                    add(KEPT_COLD_FOR_HOT, 1);
                }
                self.kept.remove(&since)?
            }
            None => self.kept.pop_first()?.1,
        };
        let s = self.by_name.remove(&name)?;
        self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
        KEPT_NONEMPTY.store(!self.kept.is_empty(), Relaxed);
        self.note_drop(crate::host::started(), frame, s.bytes);
        add(DROPPED, 1);
        add(DROPPED_BYTES, s.bytes);
        crate::cardmem::add(crate::cardmem::KEPT_DROPPED, 1);
        crate::cardmem::add(crate::cardmem::KEPT_DROPPED_BYTES, s.bytes);
        let bytes = s.bytes;
        self.evicted.push(s.hosted);
        Some(bytes)
    }
}

/// Counts bytes already freed toward [`Store::trim`]'s reserve ask: when live
/// VRAM usage exceeds `target()` (`over_target`), fragmented suballocator holes
/// inside existing texture heaps do not return memory to WDDM and are ignored
/// (`0`), counting only in-flight `going` drops so kept mips actually evict.
#[inline]
fn counted_free_for(over_target: bool, going: u64, texheap_bytes: Option<[u64; 2]>) -> Option<u64> {
    let free = if over_target {
        0
    } else {
        let [heaps, taken] = texheap_bytes?;
        heaps.saturating_sub(taken)
    };
    Some(free.saturating_add(going))
}

/// `VICTORYX_TEX_KEEP_HOT` ([`KeepHot`]): the keys of [`Store::kept`] at or
/// over this are of textures taken back at least once (hot), under it of
/// the others (cold); each side in the order they were kept. The tick never
/// reaches it. Ported from victory-bogdy V2.7.0 (ByBogdy; `BOGDY_TEX_KEEP_HOT`,
/// V2.6.0), GPL-3.0-only.
const HOT_BIT: u64 = 1 << 63;

/// `VICTORYX_TEX_KEEP_HOT`: how long a cold (never taken back) kept texture
/// counts as recent, in title frames (600: 10 s at 60 fps, longer at fewer
/// frames a second, as in victory-bogdy): a recent cold one is dropped
/// before a hot one only once no older texture of either side is left
/// ([`victim`]). victory-bogdy's default for its `BOGDY_TEX_KEEP_RECENT` hold,
/// here used for the order only (no bytes are held for it).
const KEEP_HOT_COLD_FRAMES: u64 = 10 * 60;

/// [`KeepHot`]'s default time for a taken-back texture, in seconds.
const KEEP_HOT_SECS: u64 = 60;

/// `VICTORYX_TEX_KEEP_HOT` (off by default): the trims of the kept mip
/// textures (module comment, "Kept textures") drop one never taken back from
/// the kept side before one taken back (kept up to 3600 title frames ago: 60 s
/// at 60 fps, longer at fewer frames a second), so the textures
/// the title asks for again and again are not read and decoded again each
/// time. The bytes kept, the limit and the reserve trims are unchanged: only
/// which textures go. The same texture bytes are drawn either way, so the
/// picture is exactly the same.
/// `1`/`on`/`true`/`yes`/`order`: on, 60 s at 60 fps for a taken-back texture.
/// `<seconds>` (1-600): on, with that many times 60 frames. Unset, empty,
/// `0`/`off`/`false`/`no` or anything else: off, the least recently kept
/// first.
///
/// Ported from victory-bogdy V2.7.0 (ByBogdy; `BOGDY_TEX_KEEP_HOT`, V2.6.0),
/// GPL-3.0-only: its order of drops ([`victim`]) and the marking of
/// taken-back textures. Its steps of the VRAM guard and its byte hold
/// (`BOGDY_TEX_KEEP_RECENT`) are not ported: this runtime has neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KeepHot {
    /// A texture taken back goes after the cold ones while kept less than
    /// this many title frames ago (counted as 60 a second, as victory-bogdy
    /// does: at 30-40 fps the time is 1.5 to 2 times as long).
    frames: u64,
}

fn parse_keep_hot(value: Option<&str>) -> Option<KeepHot> {
    let on = |secs: u64| Some(KeepHot { frames: secs.min(600) * 60 });
    match value?.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" | "order" => on(KEEP_HOT_SECS),
        n => match n.parse::<u64>() {
            Ok(0) | Err(_) => None,
            Ok(secs) => on(secs),
        },
    }
}

fn keep_hot() -> Option<KeepHot> {
    static HOT: OnceLock<Option<KeepHot>> = OnceLock::new();
    *HOT.get_or_init(|| {
        let value = std::env::var("VICTORYX_TEX_KEEP_HOT").ok();
        let hot = parse_keep_hot(value.as_deref());
        if let Some(h) = hot {
            tracing::info!(
                hot_frames = h.frames,
                "kept mip textures: the ones taken back are dropped last, the bytes kept unchanged \
                 (VICTORYX_TEX_KEEP_HOT)"
            );
        } else if value.is_some() {
            tracing::info!("kept mip textures: least recently kept dropped first (VICTORYX_TEX_KEEP_HOT off)");
        }
        hot
    })
}

/// `VICTORYX_TEX_KEEP_HOT` ([`KeepHot`]): the key of the kept texture to drop
/// next, and whether it was kept less than `recent_frames` ago. Keys under
/// [`HOT_BIT`] are cold, the rest hot; `kept_at` gives the frame a texture
/// was kept at. In this order: the oldest cold one kept `recent_frames` ago
/// or more, the oldest hot one kept `hot_frames` ago or more, the oldest cold
/// one, the oldest hot one. Ported from victory-bogdy V2.7.0 (ByBogdy;
/// `BOGDY_TEX_KEEP_HOT`, V2.6.0), GPL-3.0-only.
fn victim<V>(
    kept: &BTreeMap<u64, V>,
    kept_at: impl Fn(&V) -> Option<u64>,
    frame: u64,
    recent_frames: u64,
    hot_frames: u64,
) -> Option<(u64, bool)> {
    let age = |(since, v): (&u64, &V)| (*since, kept_at(v).map_or(u64::MAX, |at| frame.saturating_sub(at)));
    let cold = kept.range(..HOT_BIT).next().map(age);
    let hot = kept.range(HOT_BIT..).next().map(age);
    let hot_frames = hot_frames.max(recent_frames);
    let (since, age) = match (cold, hot) {
        (Some(c), _) if c.1 >= recent_frames => c,
        (_, Some(h)) if h.1 >= hot_frames => h,
        (Some(c), _) => c,
        (None, Some(h)) => h,
        (None, None) => return None,
    };
    Some((since, age < recent_frames))
}

#[cfg(test)]
mod keep_hot_tests {
    use super::*;

    /// The store's own steps: a texture taken back from the kept side counts
    /// as taken back, its next keep puts it on the hot side, the trim then
    /// drops the cold one first, and the kept bytes follow every step. With
    /// the switch off a taken-back texture is kept on the cold side as before.
    #[test]
    fn taken_back_texture_is_kept_hot_and_dropped_last() {
        let key = [3, 0, 0, 0, 64, 0, 64, 0x10001, 28, 1, 0, 1, 0, 0];
        let hot = Some(KeepHot { frames: 3600 });
        let (a, b) = (Name { path: 1, index: 0, first: 0 }, Name { path: 2, index: 0, first: 0 });
        let mut store = Store::default();
        // As `release` does once the last user is gone (the bytes are given
        // here: these textures are described, not made on a card).
        let let_go = |store: &mut Store, name: Name, hot: bool, frame: u64| {
            let s = store.by_name.get_mut(&name).unwrap();
            s.users -= 1;
            assert_eq!(s.users, 0);
            store.keep(name, 100, hot, frame);
        };
        for name in [a, b] {
            let hosted = crate::texevents::Hosted::described_handle(&key).unwrap();
            assert!(store.enter(name, key, &hosted, None));
            let_go(&mut store, name, true, 0);
        }
        assert!(store.kept.keys().all(|&k| k < HOT_BIT));
        assert_eq!(store.kept_bytes, 200);

        // Taken back: off the kept side, counted.
        assert!(store.find(a, &key, 0).is_some());
        assert_eq!(store.by_name[&a].reuses, 1);
        assert_eq!(store.by_name[&a].users, 1);
        assert_eq!(store.kept.len(), 1);
        assert_eq!(store.kept_bytes, 100);

        // Kept again with the switch on: on the hot side, under its own key.
        let_go(&mut store, a, true, 100);
        let since = store.by_name[&a].since;
        assert!(since >= HOT_BIT);
        assert_eq!(store.kept.get(&since), Some(&a));
        assert_eq!(store.kept_bytes, 200);

        // Both old enough: the cold one goes first though it was kept first
        // and the hot one later, then the hot one; nothing is lost.
        assert_eq!(store.drop_next(10_000, hot), Some(100));
        assert!(!store.by_name.contains_key(&b));
        assert!(store.by_name.contains_key(&a));
        assert_eq!(store.drop_next(10_000, hot), Some(100));
        assert_eq!(store.drop_next(10_000, hot), None);
        assert!(store.by_name.is_empty() && store.kept.is_empty());
        assert_eq!(store.kept_bytes, 0);
        assert_eq!(store.evicted.len(), 2);

        // Switch off: a taken-back texture is kept on the cold side, and the
        // least recently kept goes first.
        let mut store = Store::default();
        for name in [a, b] {
            let hosted = crate::texevents::Hosted::described_handle(&key).unwrap();
            assert!(store.enter(name, key, &hosted, None));
            let_go(&mut store, name, false, 0);
        }
        assert!(store.find(a, &key, 0).is_some());
        let_go(&mut store, a, false, 100);
        assert!(store.by_name[&a].since < HOT_BIT);
        assert_eq!(store.drop_next(10_000, None), Some(100));
        assert!(!store.by_name.contains_key(&b));
    }

    // Adapted from victory-bogdy V2.7.0's `keep_hot_tests` (GPL-3.0-only).
    #[test]
    fn keep_hot_is_off_unless_asked_for() {
        let default = Some(KeepHot { frames: 3600 });
        for v in [None, Some(""), Some("0"), Some("00"), Some("off"), Some(" OFF "), Some("false"), Some("no"), Some("x")] {
            assert_eq!(parse_keep_hot(v), None, "{v:?}");
        }
        for v in ["1", "on", " ON ", "true", "yes", "order"] {
            assert_eq!(parse_keep_hot(Some(v)), default, "{v:?}");
        }
        assert_eq!(parse_keep_hot(Some("30")), Some(KeepHot { frames: 1800 }));
        assert_eq!(parse_keep_hot(Some("9999")), Some(KeepHot { frames: 600 * 60 }));
    }

    /// The drop order: an old cold one, a stale hot one, any cold one, any hot one.
    #[test]
    fn victim_drops_cold_before_hot_and_ages_both() {
        let mut kept: BTreeMap<u64, u64> = BTreeMap::new();
        // key -> frame kept at.
        kept.insert(1, 900);
        kept.insert(2, 990);
        kept.insert(HOT_BIT | 3, 100);
        kept.insert(HOT_BIT | 4, 950);
        let at = |f: &u64| Some(*f);
        // At frame 1000, recent 50, hot 600: the cold one kept 100 frames ago.
        assert_eq!(victim(&kept, at, 1000, 50, 600), Some((1, false)));
        kept.remove(&1);
        // The cold one left is recent (10 frames); the hot one kept 900 ago is stale.
        assert_eq!(victim(&kept, at, 1000, 50, 600), Some((HOT_BIT | 3, false)));
        kept.remove(&(HOT_BIT | 3));
        // A recent cold one goes before a fresh hot one.
        assert_eq!(victim(&kept, at, 1000, 50, 600), Some((2, true)));
        kept.remove(&2);
        assert_eq!(victim(&kept, at, 1000, 50, 600), Some((HOT_BIT | 4, false)));
        kept.remove(&(HOT_BIT | 4));
        assert_eq!(victim(&kept, at, 1000, 50, 600), None);
    }

    #[test]
    fn victim_with_no_recent_window_drops_every_cold_one_first() {
        let mut kept: BTreeMap<u64, u64> = BTreeMap::new();
        kept.insert(HOT_BIT | 1, 0);
        kept.insert(2, 999);
        // No recent window: every cold one goes before any hot one, even a stale hot one.
        assert_eq!(victim(&kept, |f| Some(*f), 1000, 0, 600), Some((2, false)));
        // The windows used here: a stale hot one (3600+ frames) before a recent cold one (under 600).
        let mut kept: BTreeMap<u64, u64> = BTreeMap::new();
        kept.insert(HOT_BIT | 1, 1000);
        kept.insert(2, 4900);
        assert_eq!(victim(&kept, |f| Some(*f), 5000, KEEP_HOT_COLD_FRAMES, 3600), Some((HOT_BIT | 1, false)));
        // A hot one kept under 3600 frames ago stays: the recent cold one goes.
        kept.insert(HOT_BIT | 1, 2000);
        assert_eq!(victim(&kept, |f| Some(*f), 5000, KEEP_HOT_COLD_FRAMES, 3600), Some((2, true)));
    }

    #[test]
    fn hot_keys_sort_after_every_cold_key_in_kept_order() {
        let mut kept = BTreeMap::new();
        for (tick, hot) in [(1u64, true), (2, false), (3, true), (4, false)] {
            kept.insert(if hot { tick | HOT_BIT } else { tick }, tick);
        }
        let order: Vec<u64> = kept.values().copied().collect();
        assert_eq!(order, [2, 4, 1, 3]);
        // An unknown kept frame counts as old.
        let mut one = BTreeMap::new();
        one.insert(5u64, ());
        assert_eq!(victim(&one, |_| None, 10, KEEP_HOT_COLD_FRAMES, 3600), Some((5, false)));
    }
}

/// An explicit launch limit (`cap`) replaces the target-based limit, with a
/// budget for the card's memory (`target`) or without one (then nothing is
/// kept unless the limit asks for it). A `ceiling` (the UMA default) only
/// lowers what the target gives: it never raises it, and never keeps
/// anything without a budget.
fn kept_limit(target: Option<u64>, cap: Option<u64>, ceiling: Option<u64>) -> u64 {
    match (cap, target) {
        (Some(cap), _) => cap,
        (None, Some(target)) => {
            let limit = (target / 24).clamp(128 << 20, 512 << 20);
            ceiling.map_or(limit, |c| limit.min(c))
        }
        (None, None) => 0,
    }
}

/// The explicit cap and the ceiling [`kept_limit`] takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KeptCap {
    explicit: Option<u64>,
    ceiling: Option<u64>,
}

/// `VICTORYX_KEPT_MIPS_MB=<n>`: an optional override of [`kept_limit`], in MiB.
/// On a UMA host (`crate::host::uma_opt`) with no number given there is
/// instead a ceiling of [`DEFAULT_UMA_KEPT_MIPS_MB`] (shared memory the PC
/// needs too); `none`, `off` or `unlimited` remove it. Ported from
/// neon-agi/tequila `3b383a4` (GPL-3.0-or-later), as a ceiling rather than a
/// replacement of the target-based limit.
///
/// Before the host exists `uma_opt()` cannot say, so nothing is decided or
/// cached until it does.
/// Queries `(total_phys, avail_phys, avail_commit)` via `GlobalMemoryStatusEx`.
#[cfg(windows)]
fn host_memory_status() -> Option<(u64, u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `dwLength` matches the writable `MEMORYSTATUSEX` output struct.
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
        Some((status.ullTotalPhys, status.ullAvailPhys, status.ullAvailPageFile))
    } else {
        None
    }
}

#[cfg(not(windows))]
fn host_memory_status() -> Option<(u64, u64, u64)> {
    None
}

fn small_host_ram() -> bool {
    static SMALL: OnceLock<bool> = OnceLock::new();
    *SMALL.get_or_init(|| host_memory_status().is_some_and(|(total, _, _)| total <= SMALL_HOST_RAM_BYTES))
}

const SMALL_HOST_RAM_BYTES: u64 = 16 << 30;
const DEFAULT_SMALL_RAM_KEPT_MIPS_MB: u64 = 256;
const PAGER_RECLAIM_HEADROOM_BYTES: u64 = 6 << 30;

fn kept_cap() -> KeptCap {
    static CAP: OnceLock<KeptCap> = OnceLock::new();
    if let Some(&cap) = CAP.get() {
        return cap;
    }
    if crate::host::host_if_initialized().is_none() {
        return effective_kept_cap(std::env::var("VICTORYX_KEPT_MIPS_MB").ok().as_deref(), false, small_host_ram());
    }
    *CAP.get_or_init(|| {
        let uma = crate::host::uma_opt();
        let small_ram = small_host_ram();
        let cap = effective_kept_cap(std::env::var("VICTORYX_KEPT_MIPS_MB").ok().as_deref(), uma, small_ram);
        if let Some(bytes) = cap.explicit {
            tracing::info!(mb = bytes >> 20, "kept mip levels: no more than this kept (VICTORYX_KEPT_MIPS_MB)");
        } else if let Some(bytes) = cap.ceiling {
            tracing::info!(
                mb = bytes >> 20,
                reason = if small_ram { "<= 16 GiB RAM ceiling" } else { "UMA ceiling" },
                "kept mip levels: no more than this kept"
            );
        }
        cap
    })
}

fn parse_kept_cap(value: Option<&str>) -> Option<u64> {
    let mb: u64 = value?.trim().parse().ok()?;
    Some(mb.min(1 << 20) << 20)
}

/// The kept-mips cap for `value` (`VICTORYX_KEPT_MIPS_MB`): its megabytes as
/// the explicit cap; none for `none` / `off` / `unlimited`; else a ceiling of
/// [`DEFAULT_SMALL_RAM_KEPT_MIPS_MB`] on `<= 16 GiB` RAM hosts or
/// [`DEFAULT_UMA_KEPT_MIPS_MB`] on UMA hosts. Ported from neon-agi/tequila
/// `3b383a4` (GPL-3.0-or-later) with `<= 16 GiB` host RAM awareness.
fn effective_kept_cap(value: Option<&str>, uma: bool, small_ram: bool) -> KeptCap {
    let none = KeptCap { explicit: None, ceiling: None };
    if let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.eq_ignore_ascii_case("none") || raw.eq_ignore_ascii_case("off") || raw.eq_ignore_ascii_case("unlimited") {
            return none;
        }
        if let Some(cap) = parse_kept_cap(Some(raw)) {
            return KeptCap { explicit: Some(cap), ceiling: None };
        }
    }
    let ceiling = match (uma, small_ram) {
        (true, true) => Some((DEFAULT_UMA_KEPT_MIPS_MB.min(DEFAULT_SMALL_RAM_KEPT_MIPS_MB)) << 20),
        (false, true) => Some(DEFAULT_SMALL_RAM_KEPT_MIPS_MB << 20),
        (true, false) => Some(DEFAULT_UMA_KEPT_MIPS_MB << 20),
        (false, false) => None,
    };
    KeptCap { explicit: None, ceiling }
}

/// The kept-mips ceiling on a UMA host, in MiB. [`kept_limit`]'s
/// target-based limit is already at most 512 MiB, so today this changes
/// nothing; it is an explicit safety cap should that limit grow.
const DEFAULT_UMA_KEPT_MIPS_MB: u64 = 512;

#[cfg(test)]
mod kept_cap_tests {
    use super::{KeptCap, effective_kept_cap, kept_limit, parse_kept_cap};

    #[test]
    fn the_mip_ceiling_scales_with_the_target_and_honours_explicit_limits() {
        assert_eq!(kept_limit(Some(0), None, None), 128 << 20);
        assert_eq!(kept_limit(Some(7680 << 20), None, None), 320 << 20);
        assert_eq!(kept_limit(Some(u64::MAX), None, None), 512 << 20);
        assert_eq!(kept_limit(Some(7680 << 20), Some(0), None), 0);
        assert_eq!(kept_limit(Some(7680 << 20), Some(1024 << 20), None), 1024 << 20);
    }

    #[test]
    fn with_no_card_budget_only_an_explicit_limit_keeps_anything() {
        assert_eq!(kept_limit(None, None, None), 0);
        // VICTORYX_KEPT_MIPS_MB still takes precedence (#2470 item 7).
        assert_eq!(kept_limit(None, Some(256 << 20), None), 256 << 20);
        assert_eq!(kept_limit(None, Some(0), None), 0);
    }

    #[test]
    fn the_cap_is_megabytes_and_unset_or_unreadable_is_no_cap() {
        assert_eq!(parse_kept_cap(None), None);
        assert_eq!(parse_kept_cap(Some("")), None);
        assert_eq!(parse_kept_cap(Some("lots")), None);
        assert_eq!(parse_kept_cap(Some("-1")), None);
        assert_eq!(parse_kept_cap(Some(" 512 ")), Some(512 << 20));
        assert_eq!(parse_kept_cap(Some("0")), Some(0));
        // Never overflows.
        assert_eq!(parse_kept_cap(Some("18446744073709551615")), Some(1 << 40));
    }

    #[test]
    fn uma_default_is_a_ceiling_and_keywords_lift_it() {
        let uma_ceiling = KeptCap { explicit: None, ceiling: Some(512 << 20) };
        let small_ram_ceiling = KeptCap { explicit: None, ceiling: Some(256 << 20) };
        let none = KeptCap { explicit: None, ceiling: None };
        let explicit = |mb: u64| KeptCap { explicit: Some(mb << 20), ceiling: None };
        assert_eq!(effective_kept_cap(None, true, false), uma_ceiling);
        assert_eq!(effective_kept_cap(None, false, false), none);
        assert_eq!(effective_kept_cap(None, false, true), small_ram_ceiling);
        assert_eq!(effective_kept_cap(None, true, true), small_ram_ceiling);
        assert_eq!(effective_kept_cap(Some(""), true, false), uma_ceiling);
        assert_eq!(effective_kept_cap(Some("lots"), true, false), uma_ceiling);
        assert_eq!(effective_kept_cap(Some("none"), true, true), none);
        assert_eq!(effective_kept_cap(Some(" Off "), true, true), none);
        assert_eq!(effective_kept_cap(Some("UNLIMITED"), true, true), none);
        assert_eq!(effective_kept_cap(Some("256"), true, false), explicit(256));
        assert_eq!(effective_kept_cap(Some("256"), false, false), explicit(256));
        assert_eq!(effective_kept_cap(Some("512"), false, true), explicit(512));
        assert_eq!(effective_kept_cap(Some("0"), true, true), explicit(0));
    }

    #[test]
    fn the_uma_ceiling_only_lowers_the_limit() {
        let c = Some(512 << 20);
        // A 4 GiB target gives (4 GiB / 24) = ~170 MiB: kept, not raised to 512.
        assert_eq!(kept_limit(Some(4 << 30), None, c), (4u64 << 30) / 24);
        assert_eq!(kept_limit(Some(4 << 30), None, c), kept_limit(Some(4 << 30), None, None));
        // No figures: nothing kept, as today.
        assert_eq!(kept_limit(None, None, c), 0);
        assert_eq!(kept_limit(Some(u64::MAX), None, c), 512 << 20);
        // A smaller ceiling does lower it.
        assert_eq!(kept_limit(Some(u64::MAX), None, Some(256 << 20)), 256 << 20);
        // An explicit number replaces the limit outright.
        assert_eq!(kept_limit(Some(4 << 30), Some(1024 << 20), c), 1024 << 20);
    }
}
/// The bytes of the kept textures (`crate::hostmem`'s line), read lock-free.
pub(crate) fn kept_bytes() -> u64 {
    KEPT_BYTES.load(Relaxed)
}

/// Lock-free fast-path guards for [`submission`] so the render thread avoids
/// acquiring the global `MIPS` lock when `Store::kept` is empty or has already
/// been trimmed on the current frame.
static KEPT_NONEMPTY: AtomicBool = AtomicBool::new(false);
static LAST_TRIM_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static LAST_ARENA_TRIM_MS: AtomicU64 = AtomicU64::new(0);

/// Non-blocking trim helper: skips the frame if a streaming worker holds `MIPS`
/// rather than stalling the submission thread (ported from `skuza-oss/vodka` `8ae22b0`).
fn try_trim(mips: &RwLock<Option<Mips>>, last: &AtomicU64, frame: u64) -> bool {
    if last.load(Relaxed) == frame {
        return false;
    }
    let Some(mut guard) = mips.try_write() else {
        return false;
    };
    if last.swap(frame, Relaxed) == frame {
        return false;
    }
    let evicted = if let Some(m) = guard.as_mut() {
        m.store.trim();
        if std::ptr::eq(mips, &MIPS) {
            sync_kept_bytes(m);
        }
        std::mem::take(&mut m.store.evicted)
    } else {
        Vec::new()
    };
    drop(guard);
    drop(evicted);
    true
}

/// The store's look at the card's memory once a submission
/// (`Host::mips_send`), plus periodic idle-arena trimming for GPU detile
/// scratch and upload staging pools.
pub(crate) fn submission() {
    let now = crate::host::now_ms();
    let last_trim = LAST_ARENA_TRIM_MS.load(Relaxed);
    if now.saturating_sub(last_trim) >= 1000
        && LAST_ARENA_TRIM_MS
            .compare_exchange(last_trim, now, Relaxed, Relaxed)
            .is_ok()
    {
        crate::detile_gpu::trim_idle();
        crate::texevents::trim_uploads(now);
        read_pool::trim();
        if host_memory_status().is_some_and(|(_, _, commit)| commit < PAGER_RECLAIM_HEADROOM_BYTES) {
            crate::pager::reclaim_kept();
        }
    }
    if !KEPT_NONEMPTY.load(Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    let _ = try_trim(&MIPS, &LAST_TRIM_FRAME, frame);
}

/// Diagnostics builds with `VICTORYX_KEPT_CHECK=1` (read once): a change
/// answered from the store is still read and detiled as before, and the
/// hash of each piece it detiles is compared with the hash of what filled
/// the found texture there ([`Stored::hashes`], made at its fill and
/// carried through the card copies of the levels a change keeps). The
/// found texture is the one shown all the same.
fn kept_check() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORYX_KEPT_CHECK").is_some_and(|v| v == "1"))
    }
    #[cfg(not(feature = "diagnostics"))]
    false
}

/// How many differences [`compare`] says, each with its piece.
const DIFFERENCES_SAID: u64 = 8;
static DIFFERENCES: AtomicU64 = AtomicU64::new(0);

/// The pieces a read for the check detiled (`hashes`) against what filled
/// the found texture: counted compared and different, the first few said.
fn compare(check: &Check, handle: u64, hashes: &[((u32, u32), u64)]) {
    for &((level, slice), hash) in hashes {
        let Some(&(expected, kind, shifted)) = check.expected.as_ref().and_then(|e| e.get(&(level, slice))) else {
            add(CHECK_UNCOMPARED, 1);
            continue;
        };
        add(CHECK_COMPARED, 1);
        if expected == hash {
            continue;
        }
        add(CHECK_DIFFERENT, 1);
        let what = || {
            format!(
                "{:?}: level {level} slice {slice} read by handle {handle:#x} ({:?}, shifted {}) differs from what filled \
                 the found texture there (read by a handle {kind:?}, shifted {shifted})",
                check.name, check.kind, check.shifted
            )
        };
        if DIFFERENCES.fetch_add(1, Relaxed) < DIFFERENCES_SAID {
            tracing::debug!("kept mip textures: the check: {}", what());
        }
        premise(KEPT_DIFFERENT, what);
    }
}

// ---------------------------------------------------------------------------
// Loaded handles.

/// A loaded texture at its place (`tex_init_loaded_q`, replaced whole in
/// the front end): what [`hand_out_loaded`] takes.
#[derive(Clone, Copy, Debug)]
pub struct Loaded {
    /// The title's texture object (its address: a name for the
    /// diagnostics).
    pub texture: usize,
    /// The console description as it stands when the title creates the
    /// texture's resource (the level count cut to what its bytes hold).
    pub desc: [u32; 14],
    /// The texture's bytes in title memory, whole there (a resource's
    /// chunks are read before its place), and their size.
    pub memory: usize,
    pub size: u64,
    /// Maximum prefix the title's CPU row reader can address for this width.
    pub row_prefix_len: usize,
}

/// A loaded handle's own part of its record.
struct Loading {
    /// The texture's memory field names the handle ([`field_names`]), and
    /// whether the front end has said so once (before that the handle lives
    /// whatever names it: the title is creating its resource).
    field: bool,
    told: bool,
    /// The layer's resource objects at the handle that live
    /// (`crate::resource` `at_handle`).
    objects: u32,
    /// Original bytes, including tile padding that no GPU readback can supply.
    /// Discarded when a resource object can start changing the texture.
    row_prefix: Option<Arc<[u8]>>,
    /// Its upload while the drain has not sent it ([`sent`]): where
    /// [`level_image`] reads its levels; and whether the drain has sent its
    /// upload and exchange (its texture is in its resting state from then).
    unsent: Option<Unsent>,
    sent: bool,
    /// Pending async detile completion barrier; [`level_image`] waits here
    /// outside the `MIPS` lock before reading upload or card bytes.
    landing: Option<Arc<Landing>>,
}

/// Completion barrier for a queued loaded-texture detile job.
/// Readers wait outside the global `MIPS` lock.
#[derive(Default)]
struct Landing {
    done: Mutex<bool>,
    woke: Condvar,
}

impl Landing {
    fn finish(&self) {
        *self.done.lock() = true;
        self.woke.notify_all();
    }

    fn wait(&self) {
        let mut done = self.done.lock();
        while !*done {
            self.woke.wait(&mut done);
        }
    }
}

const LOADED_QUEUE_CAP: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Given {
    Full,
    Stopped,
}

/// Keep streaming worker pools to two workers each on `<= 8C/16T` hosts so
/// texture/detile pools do not oversubscribe 8 physical cores (adapted from
/// `skuza-oss/vodka` `24c529a` + `3ab56a9`, GPL-3.0-or-later).
pub(crate) fn pool_workers(logical: usize) -> usize {
    if logical <= 16 { 2 } else { (logical / 6).clamp(3, 4) }
}

struct WorkQueue<T> {
    capacity: usize,
    state: Mutex<QueueState<T>>,
    ready: Condvar,
}

struct QueueState<T> {
    jobs: VecDeque<T>,
    closed: bool,
}

impl<T> WorkQueue<T> {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            state: Mutex::new(QueueState { jobs: VecDeque::new(), closed: false }),
            ready: Condvar::new(),
        }
    }

    /// Non-blocking enqueue: returns the job immediately if full or closed so
    /// callers can run work inline without blocking or dropping it.
    fn try_push(&self, job: T) -> Result<(), (Given, T)> {
        let mut state = self.state.lock();
        if state.closed {
            return Err((Given::Stopped, job));
        }
        if state.jobs.len() >= self.capacity {
            return Err((Given::Full, job));
        }
        state.jobs.push_back(job);
        drop(state);
        self.ready.notify_one();
        Ok(())
    }

    fn pop(&self) -> Option<T> {
        let mut state = self.state.lock();
        while state.jobs.is_empty() && !state.closed {
            self.ready.wait(&mut state);
        }
        state.jobs.pop_front()
    }

    fn close(&self) {
        self.state.lock().closed = true;
        self.ready.notify_all();
    }
}

/// Bounded worker pool handle. Dropping it closes the queue and wakes all
/// parked workers so queued work drains cleanly.
struct Workers<T> {
    queue: Arc<WorkQueue<T>>,
}

impl<T> Drop for Workers<T> {
    fn drop(&mut self) {
        self.queue.close();
    }
}

impl<T: Send + 'static> Workers<T> {
    fn start(name: &'static str, capacity: usize, work: fn(T)) -> Option<Self> {
        let logical = std::thread::available_parallelism().map_or(1, |n| n.get());
        let queue = Arc::new(WorkQueue::new(capacity));
        let mut started = false;
        for i in 0..pool_workers(logical) {
            let jobs = queue.clone();
            let label = format!("{name}-{i}");
            let builder = std::thread::Builder::new().name(label.clone());
            let run = move || {
                while let Some(job) = jobs.pop() {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(job))).is_err() {
                        tracing::error!("{label}: work panicked, continuing with next job");
                    }
                }
            };
            match builder.spawn(run) {
                Ok(_) => started = true,
                Err(error) => tracing::warn!(%error, i, "{name}: worker unavailable"),
            }
        }
        started.then_some(Self { queue })
    }
}

/// Staged loaded-texture snapshots may use at most an eighth of the measured
/// free RAM or commit headroom, whichever is lower, up to 256 MiB.
const STAGED_MAX: u64 = 256 << 20;
const STAGED_CAP_REFRESH_MS: u64 = 250;
static STAGED: AtomicUsize = AtomicUsize::new(0);

fn staged_cap_from(mem: Option<(u64, u64, u64)>) -> usize {
    mem.map_or(0, |(_, avail_phys, avail_commit)| (avail_phys.min(avail_commit) / 8).min(STAGED_MAX) as usize)
}

/// Lock-free 250 ms cache for `staged_cap_from(host_memory_status())` so
/// placing loaded textures does not issue a `GlobalMemoryStatusEx` Win32
/// syscall per texture (matching `pager::cached_warm_cap`).
struct StagedCapCache {
    /// `0` until the first reading is published; thereafter `sampled_at_ms + 1`.
    sampled_at: AtomicU64,
    cap: AtomicUsize,
}

impl StagedCapCache {
    const fn new() -> Self {
        Self {
            sampled_at: AtomicU64::new(0),
            cap: AtomicUsize::new(0),
        }
    }

    fn get(&self, now_ms: u64, mut sample: impl FnMut() -> usize) -> usize {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};
        let at = self.sampled_at.load(Acquire);
        if at == 0 {
            let cap = sample();
            self.cap.store(cap, Release);
            self.sampled_at.store(now_ms.saturating_add(1), Release);
            return cap;
        }
        if now_ms.saturating_sub(at - 1) < STAGED_CAP_REFRESH_MS {
            return self.cap.load(Acquire);
        }
        if self
            .sampled_at
            .compare_exchange(at, now_ms.saturating_add(1), AcqRel, Acquire)
            .is_ok()
        {
            let cap = sample();
            self.cap.store(cap, Release);
            return cap;
        }
        self.cap.load(Acquire)
    }
}

static STAGED_CAP_CACHE: StagedCapCache = StagedCapCache::new();

fn cached_staged_cap() -> usize {
    STAGED_CAP_CACHE.get(crate::host::now_ms(), || staged_cap_from(host_memory_status()))
}

fn async_loaded_detile() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("VICTORYX_ASYNC_LOADED_DETILE")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

struct Snapshot(Vec<u8>);

impl Snapshot {
    fn reserve(bytes: &[u8]) -> Option<Self> {
        Self::reserve_with_cap(bytes, cached_staged_cap())
    }

    fn reserve_with_cap(bytes: &[u8], cap: usize) -> Option<Self> {
        STAGED
            .fetch_update(Relaxed, Relaxed, |used| used.checked_add(bytes.len()).filter(|&next| next <= cap))
            .ok()?;
        let mut snapshot = Vec::new();
        if snapshot.try_reserve_exact(bytes.len()).is_err() {
            STAGED.fetch_sub(bytes.len(), Relaxed);
            return None;
        }
        snapshot.extend_from_slice(bytes);
        Some(Self(snapshot))
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        let len = self.0.len();
        drop(std::mem::take(&mut self.0));
        STAGED.fetch_sub(len, Relaxed);
    }
}

struct LoadedDetile {
    texture: usize,
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    snapshot: Snapshot,
    landing: Arc<Landing>,
}

fn send_loaded_detile(handle: u64, job: LoadedDetile) -> Result<(), LoadedDetile> {
    static WORKERS: OnceLock<Option<Workers<(u64, LoadedDetile)>>> = OnceLock::new();
    let workers = WORKERS.get_or_init(|| {
        Workers::start("vx-detile", LOADED_QUEUE_CAP, |(handle, job)| run_loaded_detile(handle, job))
    });
    match workers {
        Some(workers) => workers.queue.try_push((handle, job)).map_err(|(_, (_, job))| job),
        None => Err(job),
    }
}

fn run_loaded_detile(handle: u64, job: LoadedDetile) {
    let finished = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if with_mips_read(|m| m.is_some_and(|m| record_ref(m, handle).is_ok())) {
            let (upload, unsent) = loaded_detile(job.texture, &job.shape, &job.hosted, &job.snapshot.0);
            publish_loaded_detile(handle, &job, upload, unsent);
        }
    }));
    if finished.is_err() {
        tracing::warn!(handle, "mips: loaded texture detiling panicked");
        publish_loaded_detile(handle, &job, None, None);
    }
    // Published (or given up): no longer counted as unlanded.
    job.hosted.set_unlanded(false);
    job.landing.finish();
}

fn publish_loaded_detile(handle: u64, job: &LoadedDetile, upload: Option<Op>, unsent: Option<Unsent>) {
    with_mips(|m| {
        if let Ok(r) = record(m, handle)
            && let Some(loading) = r.loaded.as_mut()
            // Only the job that owns this landing may publish, even if a
            // released handle's generation wrapped while it was queued.
            && loading.landing.as_ref().is_some_and(|landing| Arc::ptr_eq(landing, &job.landing))
        {
            loading.unsent = unsent;
            loading.landing = None;
            queue(upload.into_iter().chain([Op::Shows { handle, hosted: job.hosted.clone() }]));
        }
    });
}

fn loaded_detile(texture: usize, shape: &Arc<Shape>, hosted: &Arc<Hosted>, bytes: &[u8]) -> (Option<Op>, Option<Unsent>) {
    let layout = shape.layout();
    let mips = layout.desc.mips;
    let d = detile(shape, hosted, (0, mips), 0, bytes, false, None, LOADED_BYTES, false, false);
    let slices = if layout.desc.dimension == vx_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
    let missing = ((mips * slices) as usize).saturating_sub(d.done.len());
    if d.misplaced || missing > 0 {
        premise(PLACE, || {
            format!(
                "loaded texture {texture:#x}: {missing} of its (level, slice) pieces are not in its {:#x} bytes \
                 where the layout puts them (size {:#x}): not uploaded",
                bytes.len(),
                layout.size
            )
        });
    }
    let unsent = match &d.upload {
        Some(Op::Upload { buffer, copies, .. }) => {
            Some(Unsent { _buffer: buffer.clone(), base: d.base, copies: copies.clone() })
        }
        _ => None,
    };
    (d.upload, unsent)
}

/// A loaded handle's upload memory, kept until its upload is on the queue.
struct Unsent {
    /// Keeps the memory mapped.
    _buffer: ID3D12Resource,
    /// The mapping's start: the footprints' offsets are from there.
    base: *const u8,
    copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
}
// SAFETY: the mapping of a live upload buffer the card only reads; bytes are
// immutable after detile and only read while the handles' lock keeps `_buffer`
// alive (drop requires the write lock in `sent()`).
unsafe impl Send for Unsent {}
unsafe impl Sync for Unsent {}

thread_local! {
    /// The loaded textures handed out on this thread since its last place
    /// ended ([`placed_pages`]): handle, memory, bytes.
    static NOTES: std::cell::RefCell<Vec<(u64, usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A handle for loaded texture `l`, its texture complete at once: the bytes
/// at `l.memory` are detiled here, on the calling thread, into upload
/// memory by the full layout of `l.desc` (the levels and places the texture
/// events take for the description, `crate::texevents::handle_shape`), and
/// their upload is queued for the next submission's drain; the handle shows
/// that texture from now on, and its level set never changes. The texture
/// rests in the shader-read and copy-source states
/// (`crate::texevents::Hosted::for_loaded`). Its range is noted for this
/// thread's place ([`placed_pages`]). Never 0.
pub fn hand_out_loaded(l: &Loaded) -> u64 {
    let _zone = vx_tracy::zone!("mips: a loaded texture handed out");
    add(LOADED_HANDED, 1);
    let key = crate::resource::placed_desc_key(&l.desc);
    let shape = crate::texevents::handle_shape(&key, 0);
    let hosted = shape.as_deref().and_then(Hosted::for_loaded);
    let texture = l.texture;
    let bytes: &[u8] = if l.memory == 0 || l.size == 0 {
        &[]
    } else {
        // SAFETY: the title's storage read filled this range before placement.
        unsafe { std::slice::from_raw_parts(l.memory as *const u8, l.size as usize) }
    };
    let prefix_len = l.row_prefix_len.min(bytes.len());
    let row_prefix = (prefix_len != 0).then(|| Arc::from(&bytes[..prefix_len]));
    let range = Range {
        kind: Kind::Whole,
        texinfo: l.texture,
        class: 0,
        desc: l.desc,
        first: 0,
        size: l.size,
        cpu_read: false,
        shifted: false,
        content: None,
    };
    let mut record = Record {
        range,
        key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: 0,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: Some(Box::new(Loading {
            field: false,
            told: false,
            objects: 0,
            row_prefix,
            unsent: None,
            sent: false,
            landing: None,
        })),
    };
    let mut job = None;
    let mut upload = None;
    let has_bytes = !bytes.is_empty();
    if let (Some(shape), Some(hosted)) = (&shape, &hosted)
        && has_bytes
    {
        let loading = record.loaded.as_mut().expect("new loaded record");
        record.shown = Some((0, shape.clone(), hosted.clone()));
        if async_loaded_detile()
            && let Some(snapshot) = Snapshot::reserve(bytes)
        {
            let landing = Arc::new(Landing::default());
            loading.landing = Some(landing.clone());
            hosted.set_unlanded(true);
            job = Some(LoadedDetile { texture, shape: shape.clone(), hosted: hosted.clone(), snapshot, landing });
        } else {
            (upload, loading.unsent) = loaded_detile(texture, shape, hosted, bytes);
        }
    } else {
        premise(PLACE, || {
            format!(
                "the layout library knows no console layout of loaded texture {texture:#x}'s description, or it has \
                 no bytes: it is not uploaded"
            )
        });
    }
    let handle = with_mips(|m| {
        let handle = insert(m, record);
        if handle == HANDLE {
            return handle;
        }
        // The entry and the ops under the queue's lock, as at a change's
        // completion: a drain takes both or neither.
        if has_bytes
            && let (Some(shape), Some(hosted)) = (&shape, &hosted)
        {
            if job.is_some() {
                crate::texevents::handle_shows(handle, key, 0, shape.clone(), hosted.clone());
            } else {
                let mut queued = OPS.lock();
                crate::texevents::handle_shows(handle, key, 0, shape.clone(), hosted.clone());
                queued.extend(upload.into_iter().chain([Op::Shows { handle, hosted: hosted.clone() }]));
            }
        }
        handle
    });
    if handle != HANDLE {
        if let Some(job) = job
            && let Err(job) = send_loaded_detile(handle, job)
        {
            run_loaded_detile(handle, job);
        }
        NOTES.with(|n| n.borrow_mut().push((handle, l.memory, l.size as usize)));
    }
    handle
}

/// Whether `handle` is a loaded handle that lives.
pub fn is_loaded(handle: u64) -> bool {
    with_mips_read(|m| m.is_some_and(|m| record_ref(m, handle).is_ok_and(|r| r.loaded.is_some())))
}

/// Whether the texture's memory field names loaded handle `handle`: true
/// when `tex_create_d3d_resource` has returned and kept it there, false
/// when it has not (it kept 0, or took a committed way) and from the
/// replaced `tex_release`. The handle is released when neither the field
/// nor an object of the layer's names it any more; one that nothing names
/// when the front end first says is counted. Idempotent; a handle of the
/// other kind, or one not known, is left alone.
pub fn field_names(handle: u64, names: bool) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        let Some(l) = r.loaded.as_mut() else { return };
        let first = !l.told;
        l.told = true;
        l.field = names;
        if l.field || l.objects > 0 {
            return;
        }
        if first {
            add(UNNAMED, 1);
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

/// The answer to an object asked for at a handle (`crate::resource`
/// `create_at_address`, device method 0x428).
pub(crate) enum AtHandle {
    /// A mip handle, or one not known: success with no object, as before.
    Mip,
    /// A loaded handle: an object whose texture is this one, in this
    /// resting state (a host resource state).
    Loaded(ID3D12Resource, u32),
    /// Refused (said).
    Refused,
}

/// An object of description `words` in initial layout `layout` (the title's
/// barrier layout) asked for at `handle`. At a loaded handle the object
/// names the handle from here until [`object_gone`] (also when its texture
/// cannot be made: then it is gone here).
pub(crate) fn object_asked(handle: u64, words: &[u32; 14], layout: u32) -> AtHandle {
    let hosted = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                add(OBJECTS_ASKED, 1);
                premise(kind, || format!("a resource object asked for at {handle:#x}"));
                return Err(AtHandle::Mip);
            }
        };
        if r.loaded.is_none() {
            add(OBJECTS_ASKED, 1);
            return Err(AtHandle::Mip);
        }
        let texinfo = r.range.texinfo;
        // The description's layout word (11) names how the memory at the
        // address is tiled. The title leaves it 0 where the place named
        // one, in the place's own tracked path (`tex_create_d3d_resource`,
        // its description made with no swizzle allowed, 0x14193E066) and in
        // the promotion of a placed texture
        // (`tex_ensure_d3d_resource_at_address` 0x1456F7FC0): the object is
        // of the same texels, which the handle's texture holds detiled, so
        // a 0 there is the handle's own.
        let mut asked = crate::resource::placed_desc_key(words);
        if asked[11] == 0 {
            asked[11] = r.key[11];
        }
        if asked != r.key {
            premise(OTHER_DESC, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) with description \
                     {words:x?}, not the handle's {:x?}: refused",
                    r.key
                )
            });
            return Err(AtHandle::Refused);
        }
        // The layouts that write: render target, unordered access, depth
        // write, copy and resolve destination, and the queue-specific
        // unordered access and copy destination ones.
        const WRITES: [u32; 9] = [2, 3, 4, 8, 10, 20, 23, 26, 29];
        if WRITES.contains(&layout) {
            premise(LAYOUT, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) in layout {layout}, \
                     which writes"
                )
            });
        }
        let Some((_, _, hosted)) = r.shown.clone() else {
            premise(PLACE, || format!("a resource object asked for at loaded handle {handle:#x}, which has no texture: refused"));
            return Err(AtHandle::Refused);
        };
        if let Some(l) = r.loaded.as_mut() {
            l.objects += 1;
        }
        Ok(hosted)
    });
    let hosted = match hosted {
        Ok(hosted) => hosted,
        Err(answer) => return answer,
    };
    // Made outside the handles' lock (the object names the handle already,
    // so it lives meanwhile).
    match hosted.texture(crate::texevents::Maker::Slot) {
        Some(texture) => {
            // The reference acquired above pins the record. Invalidate before
            // publishing the object, even if it starts in a read-only layout.
            with_mips(|m| {
                if let Ok(r) = record(m, handle)
                    && let Some(l) = r.loaded.as_mut()
                {
                    l.row_prefix = None;
                }
            });
            if hosted.unlanded() {
                note_unlanded(UNLANDED_OBJECT);
            }
            add(OBJECTS_MADE, 1);
            hosted.mark_published();
            AtHandle::Loaded(texture.clone(), hosted.rest().0 as u32)
        }
        None => {
            premise(PLACE, || format!("a resource object asked for at loaded handle {handle:#x}, whose texture the host did not make: refused"));
            object_gone(handle);
            AtHandle::Refused
        }
    }
}

/// The layer's object at loaded handle `handle` is gone (the title's last
/// Release landed, or the object was refused): it names the handle no
/// more.
pub(crate) fn object_gone(handle: u64) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        let Some(l) = r.loaded.as_mut() else { return };
        l.objects = l.objects.saturating_sub(1);
        if !l.told || l.field || l.objects > 0 {
            return;
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

/// The title mapped the layer's object at loaded handle `handle`: it is
/// given the handle, which faults where it is used as an address.
pub(crate) fn object_mapped(handle: u64) {
    premise(MAPPED, || format!("the resource object at loaded handle {handle:#x} was mapped: given the handle"));
}

/// A texture view (`view`) or object of the title's, of description `desc`,
/// at `address` in the streaming arena. A resource's texture there is a
/// loaded texture, at its handle; the title's kind-3 external allocations
/// are in the arena too and hold textures of their own at their address
/// (the video planes, the composed sets, the render targets made in them),
/// which no place
/// covers. So the premise is broken by a texture in a resource's physical
/// chunk: one already placed (a streamed final range,
/// `crate::streamed::placed`), or one this thread's place is making, which
/// is known only at its end ([`placed_arena_textures`]): the texture is
/// noted for this thread until then.
pub(crate) fn arena_texture(address: u64, view: bool, desc: &[u32; 14]) {
    if crate::finals::in_class(crate::finals::Class::Streamed, address as usize) {
        in_chunk(address, view, desc);
        return;
    }
    ARENA_NOTES.with(|n| {
        let mut n = n.borrow_mut();
        if n.len() == ARENA_NOTED {
            n.pop_front();
        }
        n.push_back((address, view, *desc));
    });
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's physical chunks): the arena textures noted on this thread
/// since its last place that lie in one of them break the premise; the
/// notes go, whatever they were.
pub(crate) fn placed_arena_textures(chunks: &[(usize, usize)]) {
    let notes = ARENA_NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    for (address, view, desc) in notes {
        let at = address as usize;
        if chunks.iter().any(|&(c, n)| at >= c && at - c < n) {
            in_chunk(address, view, &desc);
        }
    }
}

/// A texture of the title's in a resource's chunk ([`arena_texture`]).
/// Beside the premise's count, each kind and description is said the first
/// time it is seen, so a run names what the title makes there (the first
/// [`ARENA_SAID`] of them).
fn in_chunk(address: u64, view: bool, desc: &[u32; 14]) {
    let kind = if view { "view" } else { "object" };
    premise(ARENA, || format!("a texture {kind} at {address:#x}, in a resource's chunk, of description {desc:x?}"));
    let mut seen = ARENA_SEEN.lock();
    if seen.len() < ARENA_SAID && seen.insert((view, *desc)) {
        tracing::debug!(
            "mip handles: a texture {kind} in a resource's chunk of a description not seen there before \
             (number {} of at most {ARENA_SAID} said): at {address:#x}, description {desc:x?}",
            seen.len()
        );
    }
}

/// How many distinct textures in a resource's chunk [`in_chunk`] says.
const ARENA_SAID: usize = 64;
static ARENA_SEEN: Mutex<BTreeSet<(bool, [u32; 14])>> = Mutex::new(BTreeSet::new());

/// The arena textures a thread notes at most until its next place ends:
/// the oldest go first (a thread that never places, a view writer, holds
/// no more).
const ARENA_NOTED: usize = 256;

thread_local! {
    /// The arena textures not in a placed chunk made on this thread since
    /// its last place ended ([`arena_texture`]): address, view, description.
    static ARENA_NOTES: std::cell::RefCell<VecDeque<(u64, bool, [u32; 14])>> =
        const { std::cell::RefCell::new(VecDeque::new()) };
}

/// The drain sent the uploads queued ahead of `handle`'s exchange
/// (`Host::mips_send`, after its list is on the graphics queue): a loaded
/// handle's levels are read on the card from here on ([`level_image`]),
/// and its upload memory goes.
pub(crate) fn sent(handle: u64) {
    with_mips(|m| mark_sent(m, handle));
}

/// [`sent`] for every handle of one drain, under one take of the MIPS write
/// lock: a streaming burst sends many handles per submission, and a take
/// per handle (each with its kept-bytes sync) made the submit thread queue
/// behind the storage workers that many times. The marks land a few
/// microseconds later than one by one, within the same drain; a reader of
/// a level meanwhile still reads the upload memory, which stays until the
/// mark ([`level_image`]).
///
/// After `skuza-oss/vodka` `c4a948a` (GPL-3.0-or-later), which defers the
/// marks instead; batching keeps their order.
pub(crate) fn sent_all(handles: &[u64]) {
    if handles.is_empty() {
        return;
    }
    with_mips(|m| {
        for &handle in handles {
            mark_sent(m, handle);
        }
    });
}

/// `VICTORYX_MIPS_SENT_BATCH`: [`sent_all`] at the drain (default), or `0`
/// for one [`sent`] per handle as before. Read once.
pub(crate) fn sent_batched() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let off = std::env::var("VICTORYX_MIPS_SENT_BATCH")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        if off {
            tracing::info!("mips: sent handles marked one by one (VICTORYX_MIPS_SENT_BATCH=0)");
        }
        !off
    })
}

fn mark_sent(m: &mut Mips, handle: u64) {
    if let Ok(r) = record(m, handle)
        && let Some(l) = r.loaded.as_mut()
    {
        l.unsent = None;
        l.sent = true;
    }
}

/// A reader's plain image of title level `level` of loaded handle
/// `handle`'s texture: tight rows (of blocks), slices in order. From its
/// upload memory while the drain has not sent its upload; else copied on
/// the card into a read-back buffer by a list of the layer's own on the
/// graphics queue, behind the upload, with a fence of its own, which this
/// thread waits for (`Host::read_now`). The texture is in its resting
/// state, which a copy reads, as no list moves a texture with no object.
/// None, with the premise said: not a live loaded handle, a texture with a
/// resource object (its state is the title's lists'), a level not held.
pub fn level_image(handle: u64, level: u32) -> Option<CpuImage> {
    let _zone = vx_tracy::zone!("mips: a loaded level's image");
    enum Got {
        Wait(Arc<Landing>),
        Image(CpuImage),
        Card(Arc<Hosted>, Plan),
    }
    let got = loop {
        let step = with_mips(|m| {
            let r = match record(m, handle) {
                Ok(r) => r,
                Err(kind) => {
                    premise(kind, || format!("level_image({handle:#x}, {level})"));
                    return None;
                }
            };
            let texinfo = r.range.texinfo;
            let Some(l) = r.loaded.as_ref() else {
                premise(OTHER_KIND, || format!("level_image({handle:#x}, {level}) of a mip handle"));
                return None;
            };
            if l.objects > 0 {
                premise(READ_OBJECT, || {
                    format!("level {level} of loaded texture {texinfo:#x} (handle {handle:#x}) asked for: it has a resource object")
                });
                return None;
            }
            if let Some(landing) = l.landing.clone() {
                return Some(Got::Wait(landing));
            }
            let Some((_, shape, hosted)) = r.shown.clone() else {
                premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it has no texture"));
                return None;
            };
            let Some(plan) = plan(&shape, &hosted, level) else {
                premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it does not hold it"));
                return None;
            };
            match &l.unsent {
                Some(u) => {
                    // Each piece where the detiling put it.
                    let mut at = Vec::with_capacity(plan.parts.len());
                    for &(sub, _) in &plan.parts {
                        let Some(&(_, f)) = u.copies.iter().find(|c| c.0 == sub) else {
                            premise(NOT_READ, || {
                                format!("level {level} of loaded handle {handle:#x} asked for: subresource {sub} was not detiled")
                            });
                            return None;
                        };
                        at.push((sub, f));
                    }
                    // SAFETY: the upload memory's mapping holds each footprint
                    // (the buffer is kept under the lock held here).
                    let bytes = unsafe { tight_upload(u.base, &at, plan.rows, plan.row_bytes) };
                    add(IMAGES_UPLOAD, 1);
                    Some(Got::Image(plan.image(bytes)))
                }
                None if l.sent => Some(Got::Card(hosted, plan)),
                None => {
                    premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it had no upload memory"));
                    None
                }
            }
        })?;
        match step {
            Got::Wait(landing) => landing.wait(),
            other => break other,
        }
    };
    let (hosted, plan) = match got {
        Got::Image(image) => return Some(image),
        Got::Card(hosted, plan) => (hosted, plan),
        Got::Wait(_) => unreachable!("loop exits only on Image or Card"),
    };
    let began = std::time::Instant::now();
    let read = crate::host::host()
        .zip(hosted.made())
        .and_then(|(host, texture)| host.read_now(texture, &plan.parts, plan.total));
    add(WAIT_US, began.elapsed().as_micros() as u64);
    let Some(bytes) = read else {
        premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} could not be read back from the card"));
        return None;
    };
    add(IMAGES_CARD, 1);
    // SAFETY: the read-back buffer's bytes hold each footprint.
    let bytes = unsafe { tight(bytes.as_ptr(), &plan.parts, plan.rows, plan.row_bytes) };
    Some(plan.image(bytes))
}

/// Share the original row prefix if it covers the request (or the entire
/// placement, for a short texture). A resource object permanently invalidates
/// this snapshot even after its last Release. Readers keep their own reference.
pub fn placed_row_prefix(handle: u64, len: usize) -> Option<Arc<[u8]>> {
    with_mips_read(|m| {
        let r = record_ref(m?, handle).ok()?;
        let bytes = r.loaded.as_ref()?.row_prefix.as_ref()?;
        (bytes.len() >= len.min(r.range.size as usize)).then(|| bytes.clone())
    })
}

/// The first `len` bytes of loaded handle `handle`'s memory as the title
/// placed them (fewer where the texture is smaller), for title code that
/// reads a texture's memory itself, with no layout object (`apps/victory`
/// `mips.rs` `rows_from_memory`): the plain images ([`level_image`]) of the
/// levels that begin there, each put back by the layout the bytes came in
/// (`vx_formats::texture::Layout::tile`). What the layout leaves
/// between levels is zero. None, with the premise said: not a live loaded
/// handle, a level's image not to be had, a layout with no address for an
/// element.
pub fn memory_start(handle: u64, len: usize) -> Option<Vec<u8>> {
    let _zone = vx_tracy::zone!("mips: a loaded texture's memory rebuilt");
    let layout = with_mips_read(|m| match m.map(|m| record_ref(m, handle)) {
        Some(Ok(r)) if r.loaded.is_some() => r.shown.as_ref().map(|(_, shape, _)| shape.layout().clone()),
        _ => None,
    });
    let Some(layout) = layout else {
        premise(NOT_READ, || format!("the memory of loaded handle {handle:#x} asked for: it has no texture"));
        return None;
    };
    let len = len.min(layout.size as usize);
    let three_d = layout.desc.dimension == vx_formats::texture::Dimension::Tex3d;
    let slices = if three_d { 1 } else { layout.slices };
    let mut tiled = vec![0u8; layout.size as usize];
    for level in 0..layout.desc.mips.min(layout.mips.len() as u32) {
        let mut image = None;
        for slice in 0..slices {
            if place(&layout, level, slice).0 >= len as u64 {
                continue;
            }
            if image.is_none() {
                image = Some(level_image(handle, level)?);
            }
            let i = image.as_ref()?;
            let slice_bytes = i.row_bytes as usize * i.rows as usize;
            let rows = if three_d { i.bytes.get(..) } else { i.bytes.get(slice as usize * slice_bytes..) };
            let put = rows.map(|rows| layout.tile(&mut tiled, level, slice, rows, i.row_bytes as usize, slice_bytes));
            if !matches!(put, Some(Ok(()))) {
                premise(NOT_READ, || {
                    format!("the memory of loaded handle {handle:#x} asked for: level {level} of slice {slice} is not put back by its layout ({put:?})")
                });
                return None;
            }
        }
    }
    tiled.truncate(len);
    Some(tiled)
}

/// A level's subresources, one per slice, and their footprints packed in a
/// read-back buffer of `total` bytes; the rows of each depth slice of a
/// subresource and the bytes of a row with no padding; the level's size.
struct Plan {
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    total: u64,
    rows: u32,
    row_bytes: u32,
    width: u32,
    height: u32,
    depth: u32,
}

impl Plan {
    fn image(&self, bytes: Vec<u8>) -> CpuImage {
        CpuImage {
            bytes: bytes.into(),
            width: self.width,
            height: self.height,
            depth: self.depth,
            row_bytes: self.row_bytes,
            rows: self.rows,
        }
    }
}

/// The [`Plan`] of title level `level` of `hosted` (of `shape`).
fn plan(shape: &Shape, hosted: &Hosted, level: u32) -> Option<Plan> {
    let host = crate::host::host()?;
    let d = hosted.desc();
    let three_d = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let slices = if three_d { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    let (base, _) = shape.levels();
    let mut parts = Vec::with_capacity(slices as usize);
    let (mut total, mut rows, mut row_bytes) = (0u64, 0u32, 0u64);
    for slice in 0..slices {
        let sub = subresource(shape, hosted, level, slice)?;
        let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0u64;
        total = total.next_multiple_of(PLACEMENT);
        // SAFETY: outputs for one subresource.
        unsafe {
            host.device.GetCopyableFootprints(d, sub, 1, total, Some(&mut f), Some(&mut rows), Some(&mut row_bytes), Some(&mut bytes));
        }
        if bytes == u64::MAX || bytes == 0 {
            return None;
        }
        total += bytes;
        parts.push((sub, f));
    }
    let host_level = level.checked_sub(base)?;
    let depth = if three_d { (u32::from(d.DepthOrArraySize) >> host_level).max(1) } else { slices };
    Some(Plan {
        parts,
        total,
        rows,
        row_bytes: u32::try_from(row_bytes).ok()?,
        width: u32::try_from((d.Width >> host_level).max(1)).ok()?,
        height: (d.Height >> host_level).max(1),
        depth,
    })
}

/// Packs unsent rows directly from the write-combined upload mapping using
/// AVX2 streaming loads (`MOVNTDQA`) when aligned (ported from
/// `larpcity/larp` #6555, GPL-3.0-or-later).
///
/// # Safety
/// `base` holds every footprint in `parts`, the rows are immutable for the
/// duration of the read, and the upload producer's writes are ordered before
/// this call.
unsafe fn tight_upload(
    base: *const u8,
    parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    rows: u32,
    row_bytes: u32,
) -> Vec<u8> {
    #[cfg(target_arch = "x86_64")]
    if row_bytes >= 32
        && std::arch::is_x86_feature_detected!("avx2")
        && parts.iter().all(|(_, f)| {
            base.wrapping_add(f.Offset as usize).addr().is_multiple_of(32)
                && f.Footprint.RowPitch.is_multiple_of(32)
        })
    {
        // SAFETY: AVX2 is available and every row starts on a 32-byte boundary.
        return unsafe { tight_upload_avx2(base, parts, rows, row_bytes) };
    }
    // SAFETY: the caller guarantees every footprint is mapped and immutable.
    unsafe { tight(base, parts, rows, row_bytes) }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn tight_upload_avx2(
    base: *const u8,
    parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    rows: u32,
    row_bytes: u32,
) -> Vec<u8> {
    use std::arch::x86_64::{_mm_mfence, _mm256_storeu_si256, _mm256_stream_load_si256};

    let (rows, row_bytes) = (rows as usize, row_bytes as usize);
    let capacity = parts
        .iter()
        .map(|(_, f)| f.Footprint.Depth as usize * rows * row_bytes)
        .sum();
    let mut out = Vec::with_capacity(capacity);

    // SAFETY: the MIPS lock hand-off orders the producer's writes; MFENCE
    // drains pending write-combined stores before MOVNTDQA reads them.
    // Each aligned vector stays within its row; the scalar tail completes it.
    unsafe {
        _mm_mfence();
        for (_, f) in parts {
            let pitch = f.Footprint.RowPitch as usize;
            for row in 0..f.Footprint.Depth as usize * rows {
                let src = base.add(f.Offset as usize + row * pitch);
                let end = row_bytes - row_bytes % 32;
                let dst = out.spare_capacity_mut().as_mut_ptr().cast::<u8>();
                for at in (0..end).step_by(32) {
                    _mm256_storeu_si256(
                        dst.add(at).cast(),
                        _mm256_stream_load_si256(src.add(at).cast()),
                    );
                }
                std::ptr::copy_nonoverlapping(src.add(end), dst.add(end), row_bytes - end);
                out.set_len(out.len() + row_bytes);
            }
        }
        _mm_mfence();
    }
    out
}

/// The pieces `parts` (footprints from `base`) as one plain image: per
/// piece, per depth slice, `rows` rows of `row_bytes`.
///
/// # Safety
/// `base` holds every footprint.
unsafe fn tight(base: *const u8, parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)], rows: u32, row_bytes: u32) -> Vec<u8> {
    let (rows, row_bytes) = (rows as usize, row_bytes as usize);
    let mut out = Vec::with_capacity(parts.iter().map(|(_, f)| f.Footprint.Depth as usize * rows * row_bytes).sum());
    for (_, f) in parts {
        let pitch = f.Footprint.RowPitch as usize;
        for row in 0..f.Footprint.Depth as usize * rows {
            // SAFETY: the caller's.
            let from = unsafe { std::slice::from_raw_parts(base.add(f.Offset as usize + row * pitch), row_bytes) };
            out.extend_from_slice(from);
        }
    }
    out
}

#[cfg(test)]
mod upload_row_tests {
    use super::*;

    #[test]
    fn upload_rows_keep_slice_order_and_exclude_padding() {
        #[repr(align(32))]
        struct Mapped([u8; 512]);
        let mapped = Mapped(std::array::from_fn(|i| (i ^ (i >> 4)) as u8));
        for (offset, pitch) in [(32, 96), (33, 96), (32, 97)] {
            let footprint = |at| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: at as u64,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    RowPitch: pitch as u32,
                    Depth: 2,
                    ..Default::default()
                },
                ..Default::default()
            };
            let parts = [(5, footprint(256 + offset)), (1, footprint(offset))];
            for width in [31, 32, 49, 64, 81] {
                // SAFETY: both footprints hold two rows wholly inside the mapping.
                let got = unsafe { tight_upload(mapped.0.as_ptr(), &parts, 1, width) };
                let expected: Vec<_> = [
                    256 + offset,
                    256 + offset + pitch,
                    offset,
                    offset + pitch,
                ]
                .into_iter()
                .flat_map(|at| {
                    let at = at as usize;
                    mapped.0[at..at + width as usize].iter().copied()
                })
                .collect();
                assert_eq!(
                    got,
                    expected,
                    "offset={offset}, pitch={pitch}, width={width}"
                );

                #[cfg(target_arch = "x86_64")]
                if offset == 32
                    && pitch == 96
                    && width == 81
                    && std::arch::is_x86_feature_detected!("avx2")
                {
                    // SAFETY: the CPU supports AVX2 and the mapped rows are 32-byte aligned.
                    let avx2 = unsafe { tight_upload_avx2(mapped.0.as_ptr(), &parts, 1, width) };
                    assert_eq!(avx2, expected);
                }
            }
        }
    }

    #[test]
    #[ignore = "microbenchmark: real D3D12 UPLOAD (WC) readback tight vs tight_upload"]
    fn bench_tight_upload_vs_scalar_wc() {
        use std::hint::black_box;
        use std::time::Instant;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_STATE_GENERIC_READ,
            D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12CreateDevice, ID3D12Device, ID3D12Resource,
        };
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap() };
        let device = device.unwrap();
        let total = 4u64 << 20;
        let hp = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: total,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut res: Option<ID3D12Resource> = None;
        unsafe {
            device
                .CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut res)
                .unwrap();
        }
        let res = res.unwrap();
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        unsafe { res.Map(0, None, Some(&mut ptr)).unwrap() };
        let base = ptr.cast::<u8>();
        unsafe { std::ptr::write_bytes(base, 0x5A, total as usize) };
        for (label, rows, row_bytes, pitch) in [
            ("256x256 BC7 (64 KiB)", 64u32, 1024u32, 1024u32),
            ("1024x1024 BC7 (1 MiB)", 256, 4096, 4096),
            ("1024x1024 RGBA8 (4 MiB)", 1024, 4096, 4096),
        ] {
            let parts = [(
                0u32,
                D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: pitch, Depth: 1, ..Default::default() },
                },
            )];
            let iters = if rows * row_bytes >= 1 << 20 { 30 } else { 200 };
            let mut old_us = Vec::with_capacity(iters);
            let mut new_us = Vec::with_capacity(iters);
            for i in 0..iters {
                if i % 2 == 0 {
                    let t0 = Instant::now();
                    let a = unsafe { tight(black_box(base), &parts, rows, row_bytes) };
                    old_us.push(t0.elapsed().as_secs_f64() * 1e6);
                    black_box(a);
                    let t1 = Instant::now();
                    let b = unsafe { tight_upload(black_box(base), &parts, rows, row_bytes) };
                    new_us.push(t1.elapsed().as_secs_f64() * 1e6);
                    black_box(b);
                } else {
                    let t1 = Instant::now();
                    let b = unsafe { tight_upload(black_box(base), &parts, rows, row_bytes) };
                    new_us.push(t1.elapsed().as_secs_f64() * 1e6);
                    black_box(b);
                    let t0 = Instant::now();
                    let a = unsafe { tight(black_box(base), &parts, rows, row_bytes) };
                    old_us.push(t0.elapsed().as_secs_f64() * 1e6);
                    black_box(a);
                }
            }
            old_us.sort_by(|a, b| a.total_cmp(b));
            new_us.sort_by(|a, b| a.total_cmp(b));
            let om = old_us[old_us.len() / 2];
            let nm = new_us[new_us.len() / 2];
            println!("{label:<24}: scalar={om:>8.1} us | avx2_nt={nm:>8.1} us | speedup={:.2}x", om / nm);
        }
        unsafe { res.Unmap(0, None) };
    }
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's chunks, title addresses and bytes): the 4 KiB pages of the
/// streaming arena that lie wholly inside the ranges of the loaded
/// textures handed out on this thread since its last place, ranges that
/// touch taken as one, sorted and apart. A range is taken only while its
/// handle lives and when it lies inside one of the chunks and the arena;
/// the thread's notes go here whatever they were.
pub(crate) fn placed_pages(chunks: &[(usize, usize)]) -> Vec<(usize, usize)> {
    const SMALL: usize = 4096;
    let notes = NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    if notes.is_empty() {
        return Vec::new();
    }
    let live: Vec<bool> = with_mips_read(|m| {
        notes
            .iter()
            .map(|&(h, ..)| m.is_some_and(|m| record_ref(m, h).is_ok_and(|r| r.loaded.is_some())))
            .collect()
    });
    let mut ranges = Vec::with_capacity(notes.len());
    for (&(_, at, len), live) in notes.iter().zip(live) {
        if !crate::pager::in_arena(at, len.max(1)) {
            add(OUTSIDE_ARENA, 1);
            add(OUTSIDE_BYTES, len as u64);
            continue;
        }
        if !live || !chunks.iter().any(|&(c, n)| at >= c && at + len <= c + n) {
            add(NOTES_UNUSED, 1);
            continue;
        }
        ranges.push((at, at + len));
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    let noted: usize = merged.iter().map(|&(a, b)| b - a).sum();
    let pages: Vec<(usize, usize)> = merged
        .into_iter()
        .filter_map(|(a, b)| {
            let (a, b) = (a.next_multiple_of(SMALL), b / SMALL * SMALL);
            (a < b).then_some((a, b))
        })
        .collect();
    let given: usize = pages.iter().map(|&(a, b)| b - a).sum();
    add(SHARED_BYTES, (noted - given) as u64);
    pages
}

/// Bytes of loaded textures' pages given up since the start ([`given_up`]),
/// in every build.
static GIVEN_UP: AtomicU64 = AtomicU64::new(0);

/// The pages [`placed_pages`] gave were given up to the system: `discarded`
/// bytes by `DiscardVirtualMemory`, `reset` by `MEM_RESET`, `refused` by
/// neither (said once).
pub(crate) fn given_up(discarded: u64, reset: u64, refused: u64) {
    GIVEN_UP.fetch_add(discarded + reset, Relaxed);
    add(DISCARDED_BYTES, discarded);
    add(RESET_BYTES, reset);
    if refused > 0 {
        premise(NOT_GIVEN, || format!("{refused:#x} bytes of loaded textures' pages the system would not take back"));
    }
}

/// [`GIVEN_UP`].
pub(crate) fn given_up_bytes() -> u64 {
    GIVEN_UP.load(Relaxed)
}

/// The premises ([`premise`]): a handle not known (not of a handle's
/// shape, or never handed out); used after its release; a view or object
/// of another description than the handle's; bytes landing past a
/// buffer, at a handle, or twice in a buffer (requests that overlap); a
/// buffer never completed; a level's place in the layout disagreeing with a read
/// or a loaded texture's bytes; a read or issue with no change open; a
/// handle of one kind used as the other; an object at a loaded handle in a
/// layout that writes; a loaded handle's object mapped; a texture view or
/// object in the streaming arena; a CPU reader's texture with an object; a
/// level not read back; pages the system would not take back; of the kept
/// textures (module comment): a mip texture with no name; a name found
/// with another description; a read of a change answered from the store; a
/// piece detiled again that differs from what filled the found texture; no
/// budget reported for the card.
const UNKNOWN: usize = 0;
const STALE: usize = 1;
const OTHER_DESC: usize = 2;
const OUTSIDE: usize = 3;
const UNLANDED: usize = 4;
const PLACE: usize = 5;
const NO_CHANGE: usize = 6;
const OTHER_KIND: usize = 7;
const LAYOUT: usize = 8;
const MAPPED: usize = 9;
const ARENA: usize = 10;
const READ_OBJECT: usize = 11;
const NOT_READ: usize = 12;
const NOT_GIVEN: usize = 13;
const KEPT_UNNAMED: usize = 14;
const KEPT_OTHER_DESC: usize = 15;
const KEPT_READ: usize = 16;
const KEPT_DIFFERENT: usize = 17;
const KEPT_NO_BUDGET: usize = 18;
const PREMISES: usize = 19;
const PREMISE_NAMES: [&str; PREMISES] = [
    "a handle not known",
    "a handle used after its release",
    "a view or an object of another description than the handle's",
    "bytes landing past a transient buffer, at a handle, or twice in a buffer",
    "a buffer never completed (a view of levels whose reads have not landed, a release with reads to land, a failed read)",
    "a level's place in the layout disagreeing with a read's or a loaded texture's bytes or size",
    "a read or an issue with no change open",
    "a handle of one kind used as the other (a mip handle's call with a loaded handle, or the reverse)",
    "a resource object at a loaded handle asked for in a layout that writes",
    "a loaded handle's resource object mapped",
    "a texture view or object in a resource's chunk of the streaming arena (must be none: loaded textures are at their handles)",
    "a CPU reader's loaded texture with a resource object (its state is the title's lists')",
    "a loaded texture's level not read back",
    "loaded textures' pages the system would not take back",
    "a mip texture with no name (no file record for its texinfo, or the texinfo before its file's table): never kept",
    "a name found in the store with another description than the change's (the name does not name one texture)",
    "a read made for a change answered from the store",
    "a piece of a found texture detiled again differs from what filled it (VICTORYX_KEPT_CHECK; expected 0)",
    "no budget reported for the card's memory (nothing is kept)",
];
/// Since the start, in every build.
static WRONG: [AtomicU64; PREMISES] = [const { AtomicU64::new(0) }; PREMISES];

/// A premise of the design found wrong: counted, said once per kind (with
/// `what`), in every build.
fn premise(kind: usize, what: impl FnOnce() -> String) {
    if WRONG[kind].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            "mip handles: a premise is wrong: {}: {} (said once; counted in the line \"mip handles: premises\")",
            PREMISE_NAMES[kind],
            what()
        );
    }
}

// Per-frame counts (diagnostics builds).
const HANDED_WHOLE: usize = 0;
const HANDED_IN_PLACE: usize = 1;
const GROWN: usize = 2;
const SHRUNK: usize = 3;
const RELEASED: usize = 4;
const READS: usize = 5;
const READ_BYTES: usize = 6;
const DETILED_BYTES: usize = 7;
const CARD_COPIES: usize = 8;
const CARD_BYTES: usize = 9;
const VIEWS: usize = 10;
const VIEWS_DEVICE: usize = 11;
const EXCHANGED: usize = 12;
const SLOTS_REMADE: usize = 13;
const OBJECTS_ASKED: usize = 14;
const NO_UPLOAD: usize = 15;
const NOT_DETILED: usize = 16;
const LOADED_HANDED: usize = 17;
const LOADED_RELEASED: usize = 18;
const LOADED_BYTES: usize = 19;
const UNNAMED: usize = 20;
const OBJECTS_MADE: usize = 21;
const IMAGES_UPLOAD: usize = 22;
const IMAGES_CARD: usize = 23;
const WAIT_US: usize = 24;
const DISCARDED_BYTES: usize = 25;
const RESET_BYTES: usize = 26;
const SHARED_BYTES: usize = 27;
const OUTSIDE_ARENA: usize = 28;
const OUTSIDE_BYTES: usize = 29;
const NOTES_UNUSED: usize = 30;
const FROM_SHOWN: usize = 31;
const FROM_KEPT: usize = 32;
const NOT_FOUND: usize = 33;
const READS_SAVED: usize = 34;
const READ_BYTES_SAVED: usize = 35;
const KEPT_ENTERED: usize = 36;
const DROPPED: usize = 37;
const DROPPED_BYTES: usize = 38;
const SUPERSEDED: usize = 39;
const NOT_INDEXED: usize = 40;
const CHECK_COMPARED: usize = 41;
const CHECK_DIFFERENT: usize = 42;
const CHECK_UNCOMPARED: usize = 43;
const KEPT_BACK: usize = 44;
/// `VICTORYX_TEX_KEEP_HOT` ([`KeepHot`]): kept textures taken back from the hot
/// side, hot ones dropped, and cold ones kept under 10 s ago dropped while hot
/// ones stay.
const KEPT_HOT_REUSED: usize = 45;
const KEPT_HOT_DROPPED: usize = 46;
const KEPT_COLD_FOR_HOT: usize = 47;
const COUNTS: usize = 48;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

/// The drain made `n` slots showing a handle again (`Host::texture_send`).
pub(crate) fn remade(n: u64) {
    add(SLOTS_REMADE, n);
}

/// Slots ([`UNLANDED_SLOT`]) and resource objects ([`UNLANDED_OBJECT`]) made
/// of a loaded texture while a detile worker still held its bytes
/// (`texevents::Hosted::unlanded`), since the last line. Such a view may read
/// the heap piece's previous texels until the drain copies the levels: a
/// frame of a wrong texture at an area change, if it happens at all. Counted
/// in every build, said by [`line`] when not 0, to decide whether waiting for
/// those detiles before the drain is worth it (VODKA `7fc23cf`'s land-needed
/// step). No behaviour change.
static UNLANDED_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
pub(crate) const UNLANDED_SLOT: usize = 0;
pub(crate) const UNLANDED_OBJECT: usize = 1;

/// Counts one of [`UNLANDED_VIEWS`].
pub(crate) fn note_unlanded(what: usize) {
    UNLANDED_VIEWS[what].fetch_add(1, Relaxed);
}

/// The periodic line, beside the allocator's (`crate::host`): in a
/// diagnostics build the handles' counts per frame; in every build the
/// premises found wrong since the start, when one of the counts moved since
/// the line last said them.
pub(crate) fn line(frames: f64) {
    let unlanded = UNLANDED_VIEWS.each_ref().map(|n| n.swap(0, Relaxed));
    if unlanded.iter().any(|&n| n > 0) {
        tracing::info!(
            "loaded textures shown while a detile worker held their bytes: {} title slots and {} resource objects \
             made of them since the last line (UNLANDED_VIEWS)",
            unlanded[UNLANDED_SLOT],
            unlanded[UNLANDED_OBJECT],
        );
    }
    #[cfg(feature = "diagnostics")]
    {
        let c: [f64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64 / frames);
        let mb = |i: usize| c[i] / 1e6;
        if c.iter().any(|&n| n > 0.0) {
            let (live, buffers) = with_mips_read(|m| {
                m.map_or((0, 0), |m| (m.slots.iter().filter(|s| s.record.is_some()).count(), m.buffers.len()))
            });
            tracing::debug!(
                "mip handles per frame: handed out {:.2} whole, {:.2} in place; level sets grown {:.2}, shrunk {:.2}; \
                 released {:.2}; reads into transient buffers {:.2}, {:.2} MB; detiled {:.2} MB (reads with no upload \
                 memory {:.2}, slices not detiled {:.2}); card copies {:.1} subresources, {:.2} MB; views of handles \
                 {:.1}, through device 0x230 {:.2}; textures exchanged {:.2}, kept back (incomplete) {:.2}, slots made again {:.1}; resource \
                 objects asked for at a handle {:.2}; now {live} handles, {buffers} buffers waiting for bytes",
                c[HANDED_WHOLE],
                c[HANDED_IN_PLACE],
                c[GROWN],
                c[SHRUNK],
                c[RELEASED],
                c[READS],
                mb(READ_BYTES),
                mb(DETILED_BYTES),
                c[NO_UPLOAD],
                c[NOT_DETILED],
                c[CARD_COPIES],
                mb(CARD_BYTES),
                c[VIEWS],
                c[VIEWS_DEVICE],
                c[EXCHANGED],
                c[KEPT_BACK],
                c[SLOTS_REMADE],
                c[OBJECTS_ASKED],
            );
            let images = c[IMAGES_CARD].max(f64::MIN_POSITIVE);
            tracing::debug!(
                "loaded handles per frame: handed out {:.2}, released {:.2} ({:.2} named by nothing when made); detiled at the place {:.2} MB; resource objects made at a handle {:.2}; level images from upload memory {:.2}, read back from the card {:.2} (waited {:.3} ms each); pages given up {:.3} MB (discarded {:.3}, reset {:.3}); texture bytes on shared pages {:.3} MB; textures outside the arena {:.2} ({:.3} MB); noted textures not taken (released, or outside the place's chunks) {:.2}",
                c[LOADED_HANDED],
                c[LOADED_RELEASED],
                c[UNNAMED],
                mb(LOADED_BYTES),
                c[OBJECTS_MADE],
                c[IMAGES_UPLOAD],
                c[IMAGES_CARD],
                c[WAIT_US] / 1e3 / images,
                mb(DISCARDED_BYTES) + mb(RESET_BYTES),
                mb(DISCARDED_BYTES),
                mb(RESET_BYTES),
                mb(SHARED_BYTES),
                c[OUTSIDE_ARENA],
                mb(OUTSIDE_BYTES),
                c[NOTES_UNUSED],
            );
        }
        let (kept, kept_bytes, stored) = with_mips_read(|m| {
            m.map_or((0, 0, 0), |m| (m.store.kept.len(), m.store.kept_bytes, m.store.by_name.len()))
        });
        let found = [FROM_SHOWN, FROM_KEPT, NOT_FOUND, KEPT_ENTERED, DROPPED, CHECK_COMPARED, CHECK_UNCOMPARED];
        if kept > 0 || found.iter().any(|&i| c[i] > 0.0) {
            let card = crate::cardmem::figures().map_or("not reported".to_owned(), |f| {
                let heaps = crate::texheap::bytes().map_or(String::new(), |[heaps, taken]| {
                    format!(
                        "; the host textures' heaps: {} MB, {} MB of them free ({} MB asked free by the budget now)",
                        heaps >> 20,
                        heaps.saturating_sub(taken) >> 20,
                        (f.used + f.reserve()).saturating_sub(f.target()) >> 20
                    )
                });
                format!(
                    "{} MB in use against a target of {} MB (a budget of {} MB, the reserve {} MB){heaps}",
                    f.used >> 20,
                    f.target() >> 20,
                    f.budget >> 20,
                    f.reserve() >> 20
                )
            });
            tracing::debug!(
                "kept mip textures per frame: changes answered from a shown texture {:.2}, from a kept one {:.2}, not \
                 found {:.2}; reads not made {:.2}, {:.2} MB; textures kept {:.2}, dropped for the limit {:.2} ({:.2} \
                 MB), kept ones replaced by a new texture of their name {:.2}, new textures of a name shown elsewhere \
                 (not indexed) {:.2}; the check: pieces compared {:.1}, different {:.2} (expected 0), with nothing to \
                 compare {:.1}; now {kept} kept textures, {:.1} MB, {} shown; the card: {card}",
                c[FROM_SHOWN],
                c[FROM_KEPT],
                c[NOT_FOUND],
                c[READS_SAVED],
                mb(READ_BYTES_SAVED),
                c[KEPT_ENTERED],
                c[DROPPED],
                mb(DROPPED_BYTES),
                c[SUPERSEDED],
                c[NOT_INDEXED],
                c[CHECK_COMPARED],
                c[CHECK_DIFFERENT],
                c[CHECK_UNCOMPARED],
                kept_bytes as f64 / 1e6,
                stored - kept,
            );
            if keep_hot().is_some() {
                let hot = with_mips_read(|m| m.map_or(0, |m| m.store.kept.range(HOT_BIT..).count()));
                tracing::debug!(
                    "kept mip textures taken back before (VICTORYX_TEX_KEEP_HOT) per frame: taken back again {:.2}, \
                     dropped {:.2}; cold ones kept under 10 s ago dropped while these stay {:.2}; now {hot} of the \
                     {kept} kept",
                    c[KEPT_HOT_REUSED],
                    c[KEPT_HOT_DROPPED],
                    c[KEPT_COLD_FOR_HOT],
                );
            }
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = frames;
    // Said when a count moved since the line last said them: the counts
    // only rise, so their sum tells.
    static SAID: AtomicU64 = AtomicU64::new(0);
    let wrong: [u64; PREMISES] = std::array::from_fn(|i| WRONG[i].load(Relaxed));
    let sum: u64 = wrong.iter().sum();
    if sum != SAID.swap(sum, Relaxed) {
        let all: Vec<String> =
            wrong.iter().zip(PREMISE_NAMES).filter(|(n, _)| **n > 0).map(|(n, name)| format!("{name} {n}")).collect();
        tracing::warn!("mip handles: premises found wrong since the start (each said once): {}", all.join("; "));
    }
}

#[cfg(test)]
mod work_queue_tests {
    use super::{GOING_FRAMES, Given, STAGED, Snapshot, Store, WorkQueue, Workers, pool_workers, staged_cap_from};
    use std::sync::{Arc, Barrier, mpsc};
    use std::sync::atomic::Ordering::Relaxed;
    use std::time::Duration;

    #[test]
    fn dropped_mips_share_only_matching_retirement_points() {
        let mut store = Store::default();
        for _ in 0..1024 {
            store.note_drop(7, 10, 64);
        }
        store.note_drop(8, 10, 32);
        store.note_drop(8, 11, 16);
        assert_eq!(store.going.len(), 3);
        for (finished, frame, expected) in [(6, 14, 65584), (7, 13, 48), (8, 13, 16), (8, 14, 0)] {
            let pending: u64 = store
                .going
                .iter()
                .filter(|&&(started, at, _)| finished < started || frame < at + GOING_FRAMES)
                .map(|entry| entry.2)
                .sum();
            assert_eq!(pending, expected);
        }
    }

    #[test]
    fn pool_sizing_caps_small_and_large_hosts() {
        for n in [1, 4, 8, 10, 12, 14, 16] {
            assert_eq!(pool_workers(n), 2);
        }
        assert_eq!(pool_workers(18), 3);
        assert_eq!(pool_workers(24), 4);
        assert_eq!(pool_workers(64), 4);
    }

    #[test]
    fn full_queue_returns_job_and_shutdown_drains_in_order() {
        let q = WorkQueue::new(2);
        q.try_push(10).unwrap();
        q.try_push(20).unwrap();
        assert_eq!(q.try_push(30), Err((Given::Full, 30)));
        assert_eq!(q.pop(), Some(10));
        q.try_push(30).unwrap();
        q.close();
        assert_eq!(q.try_push(40), Err((Given::Stopped, 40)));
        assert_eq!(q.pop(), Some(20));
        assert_eq!(q.pop(), Some(30));
        assert_eq!(q.pop(), None);
    }

    #[test]
    fn dropping_producer_wakes_all_idle_consumers() {
        let workers = Workers { queue: Arc::new(WorkQueue::<usize>::new(1)) };
        let (done, completed) = mpsc::channel();
        let start = Arc::new(Barrier::new(5));
        let mut threads = Vec::new();
        for _ in 0..4 {
            let (q, start, done) = (workers.queue.clone(), start.clone(), done.clone());
            threads.push(std::thread::spawn(move || {
                start.wait();
                done.send(q.pop()).unwrap();
            }));
        }
        start.wait();
        drop(workers);
        for _ in 0..4 {
            assert_eq!(completed.recv_timeout(Duration::from_secs(5)), Ok(None));
        }
        for thread in threads {
            thread.join().unwrap();
        }
    }

    #[test]
    fn workers_can_run_two_jobs_before_either_finishes() {
        type Job = (mpsc::Sender<std::thread::ThreadId>, mpsc::Receiver<()>);
        let workers = Workers::start("test-mips", 2, |(started, release): Job| {
            started.send(std::thread::current().id()).unwrap();
            let _ = release.recv_timeout(Duration::from_secs(5));
        })
        .unwrap();
        let (started, active) = mpsc::channel();
        let (first, wait_first) = mpsc::channel();
        let (second, wait_second) = mpsc::channel();
        workers.queue.try_push((started.clone(), wait_first)).unwrap();
        workers.queue.try_push((started, wait_second)).unwrap();
        let id1 = active.recv_timeout(Duration::from_secs(5)).unwrap();
        let id2 = active.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_ne!(id1, id2);
        let _ = first.send(());
        let _ = second.send(());
    }

    #[test]
    fn snapshot_respects_cap_and_releases_budget_on_drop() {
        assert_eq!(staged_cap_from(None), 0);
        assert_eq!(staged_cap_from(Some((32 << 30, 16 << 30, 8 << 30))), 256 << 20);
        assert_eq!(staged_cap_from(Some((16 << 30, 800 << 20, 400 << 20))), 50 << 20);
        let before = STAGED.load(Relaxed);
        let s1 = Snapshot::reserve_with_cap(&[1u8; 64], before + 100).expect("within cap");
        assert!(Snapshot::reserve_with_cap(&[2u8; 64], before + 100).is_none());
        drop(s1);
        assert_eq!(STAGED.load(Relaxed), before);
    }

    #[test]
    fn staged_cap_cache_refreshes_only_every_250ms() {
        let cache = super::StagedCapCache::new();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let mut next_val = 128usize << 20;
        let mut query = |now_ms: u64, val: usize| {
            next_val = val;
            cache.get(now_ms, || {
                calls.fetch_add(1, Relaxed);
                next_val
            })
        };

        // Initial cold sample at t=0.
        assert_eq!(query(0, 128 << 20), 128 << 20);
        assert_eq!(calls.load(Relaxed), 1);

        // Within 250 ms window: returns cached cap without re-sampling.
        assert_eq!(query(0, 64 << 20), 128 << 20);
        assert_eq!(query(100, 64 << 20), 128 << 20);
        assert_eq!(query(249, 64 << 20), 128 << 20);
        assert_eq!(calls.load(Relaxed), 1);

        // At t=250 ms: refreshes once and caches the new cap for the next 250 ms.
        assert_eq!(query(250, 64 << 20), 64 << 20);
        assert_eq!(calls.load(Relaxed), 2);
        assert_eq!(query(499, 32 << 20), 64 << 20);
        assert_eq!(calls.load(Relaxed), 2);

        // At t=500 ms: refreshes again.
        assert_eq!(query(500, 32 << 20), 32 << 20);
        assert_eq!(calls.load(Relaxed), 3);
    }
}

#[cfg(test)]
mod whole_levels_stay_tests {
    use super::{parse_whole_levels_stay, stays_back};

    #[test]
    fn incomplete_change_leaves_complete_shown_texture_when_enabled() {
        assert!(parse_whole_levels_stay(None));
        assert!(parse_whole_levels_stay(Some("1")));
        assert!(!parse_whole_levels_stay(Some("0")));
        assert!(!parse_whole_levels_stay(Some("off")));
        assert!(!parse_whole_levels_stay(Some("FALSE")));

        assert!(stays_back(false, true, true));
        assert!(!stays_back(false, true, false));
        assert!(!stays_back(false, false, true));
        assert!(!stays_back(true, true, true));
        assert!(!stays_back(true, false, true));
    }

    #[test]
    fn footprint_cache_key_matches_direct_d3d12_footprints() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12CreateDevice, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESOURCE_DESC,
            D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE, D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ID3D12Device,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_BC7_UNORM, DXGI_SAMPLE_DESC};

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: standard D3D12 device creation.
        let Ok(()) = (unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }) else {
            return;
        };
        let device = device.unwrap();
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: 1024,
            Height: 1024,
            DepthOrArraySize: 1,
            MipLevels: 11,
            Format: DXGI_FORMAT_BC7_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let cache = super::FootprintCache::new();
        for sub in 0..11u32 {
            let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let (mut rows, mut row_bytes, mut bytes) = (0u32, 0u64, 0u64);
            // SAFETY: valid device and resource desc.
            unsafe {
                device.GetCopyableFootprints(
                    &desc,
                    sub,
                    1,
                    0,
                    Some(&mut fp),
                    Some(&mut rows),
                    Some(&mut row_bytes),
                    Some(&mut bytes),
                );
            }
            let first = cache.get_or_query(&device, &desc, sub).expect("first query");
            let second = cache.get_or_query(&device, &desc, sub).expect("cached query");
            for got in [first, second] {
                assert_eq!(got.0.Footprint.RowPitch, fp.Footprint.RowPitch);
                assert_eq!(got.0.Footprint.Width, fp.Footprint.Width);
                assert_eq!(got.0.Footprint.Height, fp.Footprint.Height);
                assert_eq!(got.1, rows);
                assert_eq!(got.2, row_bytes);
                assert_eq!(got.3, bytes);
            }
        }
    }

    #[test]
    #[ignore = "benchmark: mips FootprintCache vs GetCopyableFootprints + 4-thread RwLock vs Mutex"]
    fn bench_mips_footprint_cache_and_rwlock() {
        use std::sync::{Arc, Barrier};
        use std::time::Instant;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12CreateDevice, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESOURCE_DESC,
            D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE, D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ID3D12Device,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_BC1_UNORM, DXGI_FORMAT_BC5_UNORM, DXGI_FORMAT_BC7_UNORM, DXGI_SAMPLE_DESC,
        };

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: standard D3D12 device creation.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.expect("D3D12 device");
        let device = device.unwrap();

        let descs = [
            (2048u64, 2048u32, 12u16, DXGI_FORMAT_BC7_UNORM),
            (1024, 1024, 11, DXGI_FORMAT_BC7_UNORM),
            (1024, 1024, 11, DXGI_FORMAT_BC1_UNORM),
            (512, 512, 10, DXGI_FORMAT_BC5_UNORM),
        ]
        .map(|(w, h, m, f)| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: w,
            Height: h,
            DepthOrArraySize: 1,
            MipLevels: m,
            Format: f,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        });

        const ITERS: usize = 100_000;
        let t_direct = Instant::now();
        let mut s0 = 0u64;
        for i in 0..ITERS {
            let d = &descs[i & 3];
            let sub = (i % 8) as u32;
            let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let (mut rows, mut row_bytes, mut bytes) = (0u32, 0u64, 0u64);
            // SAFETY: valid device and resource desc.
            unsafe {
                device.GetCopyableFootprints(
                    d,
                    sub,
                    1,
                    0,
                    Some(&mut fp),
                    Some(&mut rows),
                    Some(&mut row_bytes),
                    Some(&mut bytes),
                );
            }
            s0 = s0.wrapping_add(bytes);
        }
        let direct_ms = t_direct.elapsed().as_secs_f64() * 1e3;

        let cache = super::FootprintCache::new();
        for d in &descs {
            for sub in 0..8u32 {
                let _ = cache.get_or_query(&device, d, sub);
            }
        }
        let t_cached = Instant::now();
        let mut s1 = 0u64;
        for i in 0..ITERS {
            let d = &descs[i & 3];
            let sub = (i % 8) as u32;
            let (_, _, _, bytes) = cache.get_or_query(&device, d, sub).unwrap();
            s1 = s1.wrapping_add(bytes);
        }
        let cached_ms = t_cached.elapsed().as_secs_f64() * 1e3;
        std::hint::black_box((s0, s1));
        eprintln!(
            "mips GetCopyableFootprints ({ITERS} queries): direct={direct_ms:.2} ms | \
             FootprintCache={cached_ms:.2} ms ({:.2}x)",
            direct_ms / cached_ms
        );

        // 4-thread read concurrency: std::sync::Mutex vs parking_lot::RwLock.
        const THREADS: usize = 4;
        const READS: usize = 250_000;
        let table: Vec<u64> = (0..4096).map(|i| i as u64 * 0x1000).collect();
        let m_std = Arc::new(std::sync::Mutex::new(table.clone()));
        let rw_pl = Arc::new(parking_lot::RwLock::new(table));

        let b1 = Arc::new(Barrier::new(THREADS));
        let t1 = Instant::now();
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let m = m_std.clone();
                let b = b1.clone();
                s.spawn(move || {
                    b.wait();
                    let mut acc = 0u64;
                    for i in 0..READS {
                        let g = m.lock().unwrap();
                        acc = acc.wrapping_add(g[(i + t) & 4095]);
                    }
                    std::hint::black_box(acc);
                });
            }
        });
        let mutex_ms = t1.elapsed().as_secs_f64() * 1e3;

        let b2 = Arc::new(Barrier::new(THREADS));
        let t2 = Instant::now();
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let rw = rw_pl.clone();
                let b = b2.clone();
                s.spawn(move || {
                    b.wait();
                    let mut acc = 0u64;
                    for i in 0..READS {
                        let g = rw.read();
                        acc = acc.wrapping_add(g[(i + t) & 4095]);
                    }
                    std::hint::black_box(acc);
                });
            }
        });
        let rwlock_ms = t2.elapsed().as_secs_f64() * 1e3;
        eprintln!(
            "mips state readers ({THREADS}t x {READS}): std::Mutex={mutex_ms:.2} ms | \
             parking_lot::RwLock={rwlock_ms:.2} ms ({:.2}x)",
            mutex_ms / rwlock_ms
        );
    }
}

#[cfg(test)]
mod cpu_mip_tests {
    use super::*;
    use vx_formats::texture::{Desc, Dimension, Layout, Swizzle};

    fn layout(block: u32, element_bytes: u32, dimension: Dimension) -> Layout {
        Layout::new(&Desc {
            dimension,
            width: 67,
            height: 19,
            depth: 3,
            mips: 2,
            element_bytes,
            block,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        })
        .unwrap()
    }

    fn part(slice: u32, rows: u32, pitch: u32) -> crate::texture::Part {
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        footprint.Footprint.RowPitch = pitch;
        footprint.Footprint.Depth = 1;
        crate::texture::Part { mip: 0, slice, footprint, rows }
    }

    /// Level 0 detiled once gives the upload and the CPU image the two
    /// detilings before gave: of a whole image and of a relocated slice,
    /// tight and padded pitches, plain and block-compressed elements.
    #[test]
    fn one_detiling_matches_the_two_before() {
        for (block, element_bytes) in [(1, 4), (4, 8), (4, 16)] {
            let layout = layout(block, element_bytes, Dimension::Tex2d);
            let m = layout.mips[0];
            let row = (m.width * element_bytes) as usize;
            let len = row * m.height as usize;
            let image: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let mut tiled = vec![0; layout.size as usize];
            layout.tile(&mut tiled, 0, 2, &image, row, len).unwrap();
            let (start, end) = place(&layout, 0, 2);
            let moved = relocated(&layout, 2, start, end - start, &[(0, 2)], 0);
            let bytes = &tiled[start as usize..end as usize];
            for (r, src, slice) in [(&layout, tiled.as_slice(), 2), (&moved, bytes, 0)] {
                for pitch in [row, row.next_multiple_of(256)] {
                    let span = pitch * (m.height as usize - 1) + row;
                    let p = part(slice, m.height, pitch as u32);
                    // Before: the part detiled into the upload, then level 0
                    // detiled again into the image.
                    let mut before = vec![0xcd_u8; pitch * m.height as usize];
                    assert!(crate::texture::detile_into(r, src, before.as_mut_ptr(), std::slice::from_ref(&p)));
                    let mut old_image = vec![0; len];
                    r.detile(src, 0, slice, &mut old_image, row, len).unwrap();

                    let mut upload = vec![0xcd_u8; pitch * m.height as usize];
                    let cpu = cpu_mip0(r, src, &p, row as u64, &mut upload[..span]).unwrap();
                    assert_eq!(cpu, old_image);
                    assert_eq!(cpu, image);
                    assert_eq!(upload, before);
                }
            }
        }
    }

    /// Where the image does not stand for the footprint, nothing is written
    /// and the part is left to the detiling as before.
    #[test]
    fn other_footprints_are_left_to_the_detiling_before() {
        let r = layout(1, 4, Dimension::Tex2d);
        let volume = layout(1, 4, Dimension::Tex3d);
        let tiled = vec![0; r.size.max(volume.size) as usize];
        let mut upload = vec![0xcd_u8; 512 * 19];
        let mut p = part(0, 19, 512);
        // Too few tiled bytes: the detiling fails.
        assert!(cpu_mip0(&r, &[], &p, 268, &mut upload).is_none());
        // A row of another size.
        assert!(cpu_mip0(&r, &tiled, &p, 267, &mut upload).is_none());
        // An upload that ends before the last row does.
        assert!(cpu_mip0(&r, &tiled, &p, 268, &mut upload[..512 * 18 + 267]).is_none());
        assert!(cpu_mip0(&volume, &tiled, &p, 268, &mut upload).is_none());
        // A pitch below the row.
        assert!(cpu_mip0(&r, &tiled, &part(0, 19, 267), 268, &mut upload).is_none());
        // Other rows than the level's.
        assert!(cpu_mip0(&r, &tiled, &part(0, 18, 512), 268, &mut upload).is_none());
        p.footprint.Footprint.Depth = 2;
        assert!(cpu_mip0(&r, &tiled, &p, 268, &mut upload).is_none());
        assert!(upload.iter().all(|&b| b == 0xcd));
    }
}

#[cfg(test)]
mod read_pool_tests {
    use super::read_pool::{class_of, pooled};

    #[test]
    fn classes_are_powers_of_two_from_4k_to_128m() {
        assert_eq!(class_of(0), Some((0, 4096)));
        assert_eq!(class_of(1), Some((0, 4096)));
        assert_eq!(class_of(4096), Some((0, 4096)));
        assert_eq!(class_of(4097), Some((1, 8192)));
        assert_eq!(class_of(64 << 20), Some((14, 64 << 20)));
        assert_eq!(class_of(128 << 20), Some((15, 128 << 20)));
        assert_eq!(class_of((128 << 20) + 1), None);
        assert_eq!(class_of(usize::MAX), None);
    }

    /// A block given back and taken again reads as zeros over the new
    /// buffer's length, whatever the last one left in it: a request that
    /// writes short of its destination leaves zeros there, as in a fresh
    /// buffer.
    #[test]
    fn a_reused_block_reads_as_zeros() {
        // A class no other test takes (the pool is the process's).
        let len = (3 << 20) + 5;
        let first = pooled(len).expect("pooled");
        assert_eq!(first.cap, 4 << 20);
        // SAFETY: the buffer's own bytes, written before any reader (all a
        // request can write: no request names memory past its length).
        unsafe { std::ptr::write_bytes(first.at, 0xab, first.len) };
        let at = first.at;
        drop(first);
        let again = pooled(len - 100).expect("pooled");
        assert_eq!(again.at, at, "the block kept is taken again");
        // SAFETY: as above; every byte of the buffer is its own.
        assert!(unsafe { again.bytes() }.iter().all(|&b| b == 0));
        assert_eq!(again.len, len - 100);
        assert!(whole_block_is_zero(&again));
    }

    /// Every byte of `memory`'s block, past its length too.
    fn whole_block_is_zero(memory: &super::Memory) -> bool {
        // SAFETY: the block's `cap` bytes, owned by `memory`, no writer.
        unsafe { std::slice::from_raw_parts(memory.at, memory.cap) }.iter().all(|&b| b == 0)
    }

    /// A block written over a larger length, taken by a smaller buffer and
    /// then by a larger one again, reads as zeros over every byte each time:
    /// a giving back clears what its buffer could have written, and a
    /// taking clears nothing (it runs on the title's thread).
    #[test]
    fn a_block_reused_smaller_then_larger_reads_as_zeros() {
        // A class no other test takes (the pool is the process's): 8 MiB.
        let (large, small) = ((8 << 20) - 3, (4 << 20) + 1);
        let first = pooled(large).expect("pooled");
        assert_eq!(first.cap, 8 << 20);
        assert!(whole_block_is_zero(&first), "a new block is zeroed");
        let at = first.at;
        // SAFETY: the buffer's own bytes, written before any reader.
        unsafe { std::ptr::write_bytes(first.at, 0xab, first.len) };
        drop(first);

        let second = pooled(small).expect("pooled");
        assert_eq!(second.at, at, "the block kept is taken again");
        assert!(whole_block_is_zero(&second));
        // SAFETY: as above.
        unsafe { std::ptr::write_bytes(second.at, 0xcd, second.len) };
        drop(second);

        let third = pooled(large).expect("pooled");
        assert_eq!(third.at, at, "the block kept is taken again");
        assert_eq!(third.len, large);
        assert!(whole_block_is_zero(&third));
        // SAFETY: as above.
        unsafe { std::ptr::write_bytes(third.at, 0xef, third.len) };
        drop(third);

        let fourth = pooled(small).expect("pooled");
        assert_eq!(fourth.at, at);
        assert!(whole_block_is_zero(&fourth));
    }

    #[test]
    fn over_target_trim_ignores_fragmented_texheap_holes() {
        use super::counted_free_for;
        const MIB: u64 = 1 << 20;
        // Over target: holes (512 MiB) do NOT count; only in-flight drops (64 MiB) do.
        assert_eq!(counted_free_for(true, 64 * MIB, Some([2048 * MIB, 1536 * MIB])), Some(64 * MIB));
        assert_eq!(counted_free_for(true, 0, None), Some(0));
        // Under target: holes count alongside in-flight drops to avoid needless thrashing.
        assert_eq!(counted_free_for(false, 64 * MIB, Some([2048 * MIB, 1536 * MIB])), Some(576 * MIB));
        assert_eq!(counted_free_for(false, 64 * MIB, None), None);
    }

    #[test]
    fn read_pool_auto_enables_above_16gib_and_respects_explicit_overrides() {
        use super::SMALL_HOST_RAM_BYTES;
        use super::read_pool::enabled_for;

        // Unset or "auto" (or blank): enabled strictly above 16 GiB physical RAM.
        for auto_val in [None, Some(""), Some("  "), Some("auto"), Some(" AUTO ")] {
            assert!(!enabled_for(auto_val, None), "{auto_val:?} with unknown RAM");
            assert!(!enabled_for(auto_val, Some(8 << 30)), "{auto_val:?} on 8 GiB");
            assert!(
                !enabled_for(auto_val, Some(15_800_000_000)),
                "{auto_val:?} on 16 GiB host (~15.8 GiB reported)"
            );
            assert!(
                !enabled_for(auto_val, Some(SMALL_HOST_RAM_BYTES)),
                "{auto_val:?} at exact 16 GiB boundary"
            );
            assert!(
                enabled_for(auto_val, Some(SMALL_HOST_RAM_BYTES + 1)),
                "{auto_val:?} above 16 GiB"
            );
            assert!(enabled_for(auto_val, Some(32 << 30)), "{auto_val:?} on 32 GiB");
        }

        // Explicit off disables even on 64 GiB hosts.
        for off_val in ["0", "off", " OFF ", "false", "no"] {
            assert!(!enabled_for(Some(off_val), Some(64 << 30)), "{off_val:?}");
        }

        // Explicit on forces on even on <= 16 GiB or unknown-RAM hosts.
        for on_val in ["1", "on", " ON ", "true", "yes"] {
            assert!(enabled_for(Some(on_val), Some(8 << 30)), "{on_val:?}");
            assert!(enabled_for(Some(on_val), None), "{on_val:?}");
        }
    }
}
