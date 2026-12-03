//! Textures shaders write that the title's own code then reads on the CPU.
//! On the console the CPU and the GPU share memory, so what a compute pass
//! stores into a texture is in title memory for the CPU to read. Here it stays
//! in the texture's host copy. The title's ocean is one: its wave passes write
//! a 256x256 height map (R32_FLOAT) and a displacement map (R32G32_FLOAT), and
//! its CPU code samples both, which is what boats float on; it read memory
//! nothing had written (run rw1, `VICTORY_READ_WATCH=1`: about 30 places in
//! the title read those two kinds), and boats sank.
//!
//! For textures of the kinds in `VICTORY_TEXTURE_BACK` (comma-separated
//! `<width>x<height>f<format>`; unset or `1`: the four water formats found by
//! the upstream trace; `0`: none), a list in which shaders write one copies it
//! into a read-back buffer of ours when it closes, and once the list has run
//! the texels are tiled into the texture's title memory in the console's
//! layout, as the console's GPU would have left them.
//!
//! shortcut: by kind, not by texture: textures of those kinds the title never
//! reads are copied back too (about a megabyte per such list). The copy shows
//! what the list's last write left; a title read in between sees the frame
//! before, as it would before the console's GPU has run.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use crate::object::This;

/// The kinds copied back: (width, height, format).
fn kinds() -> &'static [(u64, u32, u32)] {
    static KINDS: OnceLock<Vec<(u64, u32, u32)>> = OnceLock::new();
    KINDS.get_or_init(|| {
        const DEFAULT: &str = "256x256f41,256x256f16,64x64f16,128x128f36";
        let list = match std::env::var("VICTORY_TEXTURE_BACK").as_deref() {
            Ok("1") | Err(_) => DEFAULT.to_owned(),
            Ok(spec) => spec.to_owned(),
        };
        let kinds: Vec<(u64, u32, u32)> = list
            .split(',')
            .filter_map(|k| {
                let (size, format) = k.trim().split_once('f')?;
                let (w, h) = size.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?, format.parse().ok()?))
            })
            .collect();
        if !kinds.is_empty() {
            tracing::info!(?kinds, "textures of these kinds that shaders write are copied back into title memory (VICTORY_TEXTURE_BACK)");
        }
        kinds
    })
}

/// Whether title texture `resource` is of a kind copied back.
pub(crate) fn wanted(resource: This) -> bool {
    let kinds = kinds();
    !kinds.is_empty()
        && crate::resource::texture_kind(resource).is_some_and(|k| kinds.contains(&k))
}

/// An outstanding write to a specific allocation. Mapping and resource
/// changes invalidate only the writes that could touch the replaced memory.
struct Ticket {
    owner: usize,
    at: usize,
    end: usize,
    valid: AtomicBool,
}

static TICKETS: Mutex<Vec<Weak<Ticket>>> = Mutex::new(Vec::new());
static TRACKING: AtomicBool = AtomicBool::new(false);

fn track(owner: usize, at: usize, end: usize) -> Arc<Ticket> {
    let ticket = Arc::new(Ticket { owner, at, end, valid: AtomicBool::new(true) });
    let mut tickets = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    tickets.retain(|weak| weak.strong_count() != 0);
    tickets.push(Arc::downgrade(&ticket));
    TRACKING.store(true, Ordering::Relaxed);
    ticket
}

fn invalidate(matches: impl Fn(&Ticket) -> bool) -> usize {
    if !TRACKING.load(Ordering::Relaxed) {
        return 0;
    }
    let mut tickets = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    let looked = tickets.len();
    tickets.retain(|weak| {
        let Some(ticket) = weak.upgrade() else { return false };
        if matches(&ticket) {
            ticket.valid.store(false, Ordering::Release);
        }
        true
    });
    looked
}

pub(crate) fn released(owner: usize) {
    invalidate(|ticket| ticket.owner == owner);
}

pub(crate) fn replaced(at: usize) {
    invalidate(|ticket| ticket.at == at);
}

pub(crate) fn remapped(at: usize, len: usize) {
    let end = at.saturating_add(len);
    let looked = invalidate(|ticket| at < ticket.end && ticket.at < end);
    crate::spikes::count(crate::spikes::k::OURS_TICKETS, looked as u64);
}

pub(crate) struct Target {
    pub(crate) copy: Arc<crate::resource::HostTexture>,
    layout: victory_formats::texture::Layout,
    ticket: Arc<Ticket>,
}

impl Target {
    pub(crate) fn new(resource: This) -> Option<Self> {
        // Keep the host copy independently of the title's resource lifetime.
        let copy = crate::resource::host_copy(resource)?;
        // The texture's own memory held still, looked up again with it held
        // (a change of its mapping in between asks for it again, holding all).
        let (_, at, size) = crate::resource::title_texture(resource)?;
        let mut _mapping = crate::watch::title_memory_reading_in(crate::spikes::reader::TEXBACK_TARGET, at, size);
        let (mut layout, mut at_now, mut size_now) = crate::resource::title_texture(resource)?;
        if (at_now, size_now) != (at, size) {
            drop(_mapping);
            _mapping = crate::watch::title_memory_reading_as(crate::spikes::reader::TEXBACK_TARGET);
            (layout, at_now, size_now) = crate::resource::title_texture(resource)?;
        }
        let (at, size) = (at_now, size_now);
        let end = at.checked_add(size).filter(|&end| at != 0 && end > at)?;
        let ticket = track(resource as usize, at, end);
        Some(Self { copy, layout, ticket })
    }

    pub(crate) fn owner(&self) -> usize { self.ticket.owner }

    /// Whether the ticket is still valid: the texture's memory has not been
    /// reused or remapped since it was registered.
    pub(crate) fn fresh(&self) -> bool { self.ticket.valid.load(Ordering::Acquire) }
}

/// What a list does with a texture its shaders write again
/// (`crate::host::HostList::texture_written`), given whether it has a
/// read-back registered for the texture and whether that one's ticket is
/// still valid ([`Target::fresh`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Again {
    /// Registered and valid: nothing to do.
    Keep,
    /// Registered, but its ticket went stale (the title reused or remapped
    /// the memory the texture tiles into): registered anew, or the
    /// read-back would be dropped as one of memory the texture no longer
    /// holds, and the title would read what was there before.
    Renew,
    /// Not registered yet.
    Add,
}

/// [`Again`] for a texture with a registered read-back (`Some(fresh)`) or
/// none. `VICTORY_BACK_RENEW=0`: a stale one is kept, as before.
///
/// Ported from ProjectLeonida/mandy 89a08ac2 (there from aki-gta6/aki-runtime
/// d9d1341, their port of fxceless/victory-fork 86d446b, pull request 1376),
/// GPL-3.0.
pub(crate) fn again(registered: Option<bool>, renew: bool) -> Again {
    match registered {
        None => Again::Add,
        Some(false) if renew => Again::Renew,
        Some(_) => Again::Keep,
    }
}

/// The readback resources and the allocation the pixels belong to.
pub(crate) struct Back {
    buffer: ID3D12Resource,
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    mips: u32,
    layout: victory_formats::texture::Layout,
    ticket: Arc<Ticket>,
}

impl Back {
    /// Its buffer, for the pool of read-back buffers once the list that
    /// holds it was reset (`crate::host::give_read_backs`).
    pub(crate) fn into_buffer(self) -> ID3D12Resource {
        self.buffer
    }

    pub(crate) fn range(&self) -> (usize, usize) {
        (self.ticket.at, self.ticket.end)
    }
}

/// Records a host copy from a texture already in COPY_SOURCE.
pub(crate) fn record(list: &ID3D12GraphicsCommandList, target: Target) -> Option<Back> {
    if !target.ticket.valid.load(Ordering::Acquire) {
        return None;
    }
    let host = crate::host::host()?;
    let texture = &target.copy.texture;
    // SAFETY: a live texture kept through the command list's state tracking.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels.max(1));
    let subresources = mips * u32::from(desc.DepthOrArraySize.max(1));
    let n = subresources as usize;
    let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); n];
    let mut rows = vec![0u32; n];
    let mut total = 0u64;
    // SAFETY: out arrays of `n` entries.
    unsafe {
        host.device.GetCopyableFootprints(
            &desc,
            0,
            subresources,
            0,
            Some(footprints.as_mut_ptr()),
            Some(rows.as_mut_ptr()),
            None,
            Some(&mut total),
        )
    };
    // The last footprint's advertised extent can omit row-end padding.
    // The tiler reads a pitched slice, so the mapped buffer must include it.
    for (footprint, &rows) in footprints.iter().zip(&rows) {
        let format = footprint.Footprint;
        let pitched = u64::from(format.RowPitch)
            .checked_mul(u64::from(rows))?
            .checked_mul(u64::from(format.Depth))?;
        total = total.max(footprint.Offset.checked_add(pitched)?);
    }
    let buffer = host.read_back_pooled(total)?;
    for (i, footprint) in footprints.iter().enumerate() {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(&buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
        };
        // SAFETY: an open list; the texture is in the copy-source state.
        unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
    Some(Back { buffer, footprints, rows, mips, layout: target.layout, ticket: target.ticket })
}

/// Whether a texture copied back holds the runtime's changes of mapping off
/// only while it writes title memory (`VICTORY_TEXBACK_BRIEF`; on, `0`: for
/// the whole copy, as before).
///
/// Run of 2026-11-28 02:33 (`VICTORY_SPIKES`), a frame of 719 ms: one
/// texture of 256 KiB took 631 ms to copy back, and the title's
/// `XMemMapPhysicalPages` waited 604 ms for it to let go of the mapping
/// (`title_memory_reading`); the title's other reads and the copies back
/// behind it waited too, and so did every fence the landing sets after
/// them. Held for the whole copy were the read of the allocation's title
/// memory (which the system may have to page in, with 2.4 GB free), its
/// tiling, the opening of its guards (the guards' lock, which the title's
/// write faults hold) and the write. None of that needs the mapping to hold
/// still but the write: the reads go through the kernel or a copy that
/// takes the fault, and a page away fails them.
///
/// Now title memory is read, the texels tiled into it and its guards opened
/// first; the mapping is held for the write alone. If the runtime changed
/// a mapping meanwhile (`watch::changes`), or the read failed (a page away
/// for a change), it is all done again holding the mapping, as before. With
/// the mapping held the allocation is read once more: if anything wrote it
/// since the first read, the texels are tiled into it as it is then, so no
/// write between the two is put back (the patched face of 2026-11-28 03:13).
fn brief() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXBACK_BRIEF").is_none_or(|v| v != "0"))
}

/// Copies back since the start, and those skipped for their allocation
/// changing.
static COPIED: AtomicU64 = AtomicU64::new(0);
static STALE: AtomicU64 = AtomicU64::new(0);

fn skipped() {
    let skipped = STALE.fetch_add(1, Ordering::Relaxed) + 1;
    if skipped.is_power_of_two() {
        tracing::info!(skipped, "skipping texture readbacks whose title allocation changed");
    }
}

/// Each landing is synchronous on its caller. Reuse the temporary storage
/// for stock-sized textures. Each snapshot is overwritten before use.
/// A large custom readback or recursive call uses transient buffers.
#[derive(Default)]
struct Scratch {
    tiled: Vec<u8>,
    read: Vec<u8>,
    now: Vec<u8>,
}

const SCRATCH_LIMIT: usize = 512 << 10;

thread_local! {
    static LAND_SCRATCH: RefCell<Scratch> = RefCell::new(Scratch::default());
}

fn with_scratch(size: usize, mut land: impl FnMut(&mut Scratch) -> bool) -> bool {
    if size <= SCRATCH_LIMIT
        && let Ok(Some(done)) = LAND_SCRATCH.try_with(|cell| {
            cell.try_borrow_mut().ok().map(|mut scratch| land(&mut scratch))
        })
    {
        return done;
    }
    land(&mut Scratch::default())
}

/// A successful read overwrites the whole slice. Preserve its initialized
/// capacity and avoid geometric overshoot of the stock-size cache limit.
fn scratch_bytes(buffer: &mut Vec<u8>, size: usize) -> &mut [u8] {
    if size > buffer.len() {
        buffer.reserve_exact(size - buffer.len());
        buffer.resize(size, 0);
    }
    &mut buffer[..size]
}

/// The texels of `back` tiled into `tiled` (the allocation's title bytes);
/// false if the buffer could not be mapped or the layout cannot be tiled.
/// Since the start: readbacks that could not be tiled into title memory
/// ([`tile`]; the warning is said once).
static TILE_FAILED: AtomicU64 = AtomicU64::new(0);

fn tile(back: &Back, tiled: &mut [u8]) -> bool {
    let mut data = std::ptr::null_mut();
    // SAFETY: our read-back buffer, written by the list that has run.
    unsafe {
        if back.buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() {
            return false;
        }
    }
    for (i, (footprint, &rows)) in back.footprints.iter().zip(&back.rows).enumerate() {
        let (mip, slice) = (i as u32 % back.mips, i as u32 / back.mips);
        let f = footprint.Footprint;
        let pitch = f.RowPitch as usize;
        let len = pitch * rows as usize * f.Depth as usize;
        // SAFETY: the subresource's part of the mapped buffer.
        let linear = unsafe { std::slice::from_raw_parts(data.cast::<u8>().add(footprint.Offset as usize), len) };
        if let Err(e) = back.layout.tile(tiled, mip, slice, linear, pitch, pitch * rows as usize) {
            TILE_FAILED.fetch_add(1, Ordering::Relaxed);
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(?e, mip, slice, "a texture copied back could not be tiled"));
            // SAFETY: mapped above.
            unsafe { back.buffer.Unmap(0, None) };
            return false;
        }
    }
    // SAFETY: mapped above.
    unsafe { back.buffer.Unmap(0, None) };
    true
}

/// Once the list has run, tile its texels back into the same title allocation.
pub(crate) fn land(back: &Back) {
    let started = std::time::Instant::now();
    let (at, end) = back.range();
    let size = end - at;
    let _stall = crate::stall::enter(crate::stall::what::TEXBACK, at as u64, size as u64);
    let done = with_scratch(size, |scratch| {
        if brief() { land_brief(back, scratch) } else { land_held(back, &mut scratch.tiled) }
    });
    if !done {
        return;
    }
    crate::xfer::record(
        crate::xfer::Path::TexBack,
        crate::xfer::Work {
            calls: 1,
            ranges: 1,
            considered: size as u64,
            copied: size as u64,
            pages: size.div_ceil(4096) as u64,
            ns: started.elapsed().as_nanos() as u64,
            ..Default::default()
        },
    );
    let copied = COPIED.fetch_add(1, Ordering::Relaxed) + 1;
    if copied == 1 || copied.is_multiple_of(128) {
        tracing::info!(
            copied,
            bytes = size,
            done_again_held = BRIEF_AGAIN.load(Ordering::Relaxed),
            changed_since_read = BRIEF_RETILED.load(Ordering::Relaxed),
            not_tiled = TILE_FAILED.load(Ordering::Relaxed),
            "texture readback landed"
        );
    }
}

/// [`land`] holding the mapping throughout; whether title memory was written.
fn land_held(back: &Back, buffer: &mut Vec<u8>) -> bool {
    let (at, end) = back.range();
    let size = end - at;
    let _mapping = crate::watch::title_memory_reading_in(crate::spikes::reader::TEXBACK, at, size);
    let (began, cpu) = (crate::spikes::now(), crate::spikes::cpu_now());
    let _ticket_guard = crate::spikes::lock(&TICKETS, crate::spikes::k::LOCK_TICKETS);
    if !back.ticket.valid.load(Ordering::Acquire) {
        skipped();
        return false;
    }
    let tiled = scratch_bytes(buffer, size);
    // Keep title bytes the subresources do not cover.
    if !crate::host::read_into(at as *const u8, tiled) || !tile(back, tiled) {
        return false;
    }
    // (The whole allocation goes back, the bytes between the texels too, as
    // they were read above: noted whole.)
    let copying = crate::spikes::now();
    crate::host::copy_into_title(crate::writes::Writer::TexBack, at as *mut u8, tiled.as_ptr(), size);
    crate::spikes::since(crate::spikes::k::TEXBACK_COPY, copying, || (at as u64, size as u64));
    crate::spikes::since(crate::spikes::k::TEXBACK_WRITE, began, || (at as u64, size as u64));
    crate::spikes::cpu_since(crate::spikes::k::TEXBACK_HELD_CPU, cpu);
    true
}

/// [`land`] with the mapping held only for the write ([`brief`]).
fn land_brief(back: &Back, scratch: &mut Scratch) -> bool {
    if !back.ticket.valid.load(Ordering::Acquire) {
        skipped();
        return false;
    }
    let (at, end) = back.range();
    let size = end - at;
    let reading = crate::spikes::now();
    // A change of mapping under way (odd) may have the pages away.
    let since = crate::watch::changes();
    let tiled = scratch_bytes(&mut scratch.tiled, size);
    if !since.is_multiple_of(2) || !crate::host::read_into(at as *const u8, tiled) {
        return land_held(back, &mut scratch.tiled);
    }
    // What title memory held when it was read: compared again at the write.
    let read = scratch_bytes(&mut scratch.read, size);
    read.copy_from_slice(tiled);
    if !tile(back, tiled) {
        return false;
    }
    let now = scratch_bytes(&mut scratch.now, size);
    // The guards' lock is taken here, not with the mapping held: the write
    // below finds the blocks open (unless a refresh guarded one again since).
    crate::watch::writing(at, size);
    crate::spikes::since(crate::spikes::k::TEXBACK_READ, reading, || (at as u64, size as u64));
    {
        let _mapping = crate::watch::title_memory_reading_in(crate::spikes::reader::TEXBACK, at, size);
        // Timed once the mapping is held: the wait for it is the read's
        // wait for a change of mapping. (Run 2026-11-28 03:41 said 145 ms
        // "held" for this part, which a bench of it takes 8.5 us for: that
        // was the wait for a change, timed with it.)
        let (writing, cpu) = (crate::spikes::now(), crate::spikes::cpu_now());
        let _ticket_guard = crate::spikes::lock(&TICKETS, crate::spikes::k::LOCK_TICKETS);
        if !back.ticket.valid.load(Ordering::Acquire) {
            skipped();
            return false;
        }
        // Title memory read again with the mapping held: anything written
        // into the allocation since the read above (the title, a landing of
        // what shaders wrote, an upload) would otherwise go back to what was
        // read. The owner's run of 2026-11-28 03:13 showed a face in patches
        // of its texture as it was before. As before the switch, then, the
        // texels go into the allocation as it is at the write; the read and
        // tiling outside the mapping stay for the usual case, nothing new.
        if crate::watch::changes() == since && crate::host::read_into(at as *const u8, now) {
            let Some((out, retiled)) = brief_out(read, tiled, now, |into| tile(back, into)) else {
                return false;
            };
            if retiled {
                BRIEF_RETILED.fetch_add(1, Ordering::Relaxed);
            }
            let copying = crate::spikes::now();
            crate::host::copy_into_title(crate::writes::Writer::TexBack, at as *mut u8, out.as_ptr(), size);
            crate::spikes::since(crate::spikes::k::TEXBACK_COPY, copying, || (at as u64, size as u64));
            crate::spikes::since(crate::spikes::k::TEXBACK_WRITE, writing, || (at as u64, size as u64));
            crate::spikes::cpu_since(crate::spikes::k::TEXBACK_HELD_CPU, cpu);
            return true;
        }
    }
    // The runtime changed a mapping between the read and now: what was read
    // between the texels may be another page's. All again, held.
    BRIEF_AGAIN.fetch_add(1, Ordering::Relaxed);
    land_held(back, &mut scratch.tiled)
}

/// What [`land_brief`] writes back: `tiled` (the texels tiled into the
/// allocation as `read` saw it) while title memory still holds what was
/// read (`now`); otherwise the texels tiled again into `now`, so that what
/// anything wrote there since the read stays. `None` if they cannot be
/// tiled. The second value: whether they were tiled again.
fn brief_out<'a>(read: &[u8], tiled: &'a [u8], now: &'a mut [u8], retile: impl FnOnce(&mut [u8]) -> bool) -> Option<(&'a [u8], bool)> {
    if now == read {
        return Some((tiled, false));
    }
    retile(now).then_some((now, true))
}

/// Copies back done again holding the mapping, a change of mapping having
/// come between their read and their write ([`land_brief`]).
static BRIEF_AGAIN: AtomicU64 = AtomicU64::new(0);

/// Copies back whose allocation changed between the read and the write
/// (no change of mapping): tiled again into what title memory held at the
/// write ([`land_brief`]).
static BRIEF_RETILED: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
mod tests {
    use super::*;

    /// The texels of a copy back: bytes 16..32 and 64..80 of a 128-byte
    /// allocation; the rest is the title's own (between the texels).
    fn texels(into: &mut [u8]) -> bool {
        into[16..32].fill(0xAA);
        into[64..80].fill(0xBB);
        true
    }

    /// A list that writes a texture again registers its read-back anew only
    /// when the one it has went stale.
    #[test]
    fn a_stale_readback_is_registered_again() {
        assert_eq!(again(None, true), Again::Add);
        assert_eq!(again(Some(true), true), Again::Keep);
        assert_eq!(again(Some(false), true), Again::Renew);
        // The switch off: a stale one stays, as before.
        assert_eq!(again(Some(false), false), Again::Keep);
        assert_eq!(again(None, false), Again::Add);
        // What makes one stale: its memory mapped anew.
        let ticket = track(95, 0x9000, 0xa000);
        assert!(ticket.valid.load(Ordering::Acquire));
        remapped(0x9800, 0x100);
        assert!(!ticket.valid.load(Ordering::Acquire));
    }

    #[test]
    fn a_title_write_between_the_read_and_the_write_back_stays() {
        let read: Vec<u8> = (0..128u8).collect();
        let mut tiled = read.clone();
        texels(&mut tiled);
        // Nothing wrote the allocation meanwhile: what was tiled goes back.
        let mut unchanged = read.clone();
        let (out, again) = brief_out(&read, &tiled, &mut unchanged, |_| panic!("tiled again")).unwrap();
        assert_eq!(out, tiled);
        assert!(!again);
        // The title wrote bytes of its own in the same block, between the
        // texels, after the read: they stay, and the texels are there too.
        let mut now = read.clone();
        now[0..4].copy_from_slice(&[9, 9, 9, 9]);
        now[100] = 0xEE;
        let mut retiled = now.clone();
        let (out, again) = brief_out(&read, &tiled, &mut retiled, texels).unwrap();
        assert!(again);
        assert_eq!(&out[0..4], &[9, 9, 9, 9]);
        assert_eq!(out[100], 0xEE);
        assert!(out[16..32].iter().all(|&b| b == 0xAA) && out[64..80].iter().all(|&b| b == 0xBB));
        // Every other byte is as title memory held it at the write.
        for (i, (&o, &n)) in out.iter().zip(&now).enumerate() {
            if !(16..32).contains(&i) && !(64..80).contains(&i) {
                assert_eq!(o, n, "byte {i}");
            }
        }
        // Texels that cannot be tiled again: nothing is written.
        assert!(brief_out(&read, &tiled, &mut now, |_| false).is_none());
    }

    #[test]
    fn stock_readback_scratch_is_reused_without_growing_for_large_or_nested_calls() {
        assert!(with_scratch(SCRATCH_LIMIT, |scratch| {
            assert!(scratch_bytes(&mut scratch.tiled, SCRATCH_LIMIT).iter().all(|&byte| byte == 0));
            assert!(with_scratch(32, |nested| {
                assert!(nested.tiled.is_empty());
                scratch_bytes(&mut nested.tiled, 32).fill(1);
                true
            }));
            assert!(scratch.tiled.iter().all(|&byte| byte == 0));
            true
        }));
        assert!(with_scratch(SCRATCH_LIMIT + 1, |scratch| {
            assert!(scratch.tiled.is_empty());
            scratch_bytes(&mut scratch.tiled, SCRATCH_LIMIT + 1).fill(1);
            true
        }));
        assert!(with_scratch(32, |scratch| {
            let ptr = scratch.tiled.as_ptr();
            assert_eq!(scratch.tiled.len(), SCRATCH_LIMIT);
            assert_eq!(scratch_bytes(&mut scratch.tiled, 32).as_ptr(), ptr);
            assert!(scratch.tiled.iter().all(|&byte| byte == 0));
            true
        }));
    }

    /// What the brief copy back does with the mapping held, for a 256 KiB
    /// allocation (the size of most in the run of 2026-11-28 03:13): read
    /// it again, compare, write it (ignored: a measurement).
    #[test]
    #[ignore]
    fn the_held_part_of_a_brief_copy_back_is_short() {
        const SIZE: usize = 256 << 10;
        let mut title: Vec<u8> = (0..SIZE).map(|i| (i * 7) as u8).collect();
        let read = title.clone();
        let mut tiled = read.clone();
        tiled[1000..2000].fill(1);
        let mut best = std::time::Duration::MAX;
        for _ in 0..200 {
            let t = std::time::Instant::now();
            let mut now = vec![0u8; SIZE];
            assert!(crate::host::read_into(title.as_ptr(), &mut now));
            let (out, _) = brief_out(&read, &tiled, &mut now, |_| unreachable!()).unwrap();
            title.copy_from_slice(out);
            best = best.min(t.elapsed());
            title.copy_from_slice(&read);
        }
        println!("held part of a 256 KiB brief copy back: {:.1} us at best", best.as_secs_f64() * 1e6);
    }

    #[test]
    fn only_readbacks_for_changed_allocations_are_invalidated() {
        let first = track(91, 0x1000, 0x2000);
        let next = track(92, 0x2000, 0x3000);
        let far = track(93, 0x4000, 0x5000);

        remapped(0x0f00, 0x200);
        assert!(!first.valid.load(Ordering::Acquire));
        assert!(next.valid.load(Ordering::Acquire));
        replaced(0x2000);
        assert!(!next.valid.load(Ordering::Acquire));
        assert!(far.valid.load(Ordering::Acquire));

        released(93);
        assert!(!far.valid.load(Ordering::Acquire));
        assert!(track(94, 0x2000, 0x3000).valid.load(Ordering::Acquire));
    }
}
