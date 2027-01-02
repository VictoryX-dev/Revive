//! The title's alias pool on the host: its resources' host copies share
//! memory where the title has them share physical pages.
//!
//! The title's render targets, the other textures its passes write and its
//! pass-lifetime buffers lie in one reservation, the alias pool, whose
//! address pages show few physical pages: resources whose passes do not
//! overlap are given the same pages.
//! A drive as a Series S had 1,739 MiB of addresses over 360 MiB of pages.
//! A host copy of memory of its own for each resource holds what the
//! addresses come to, not what the pages do: 1,072 MiB for the 530
//! resources used in one run, 1,645 for all 644.
//!
//! Here the pool's resources are placed in one heap, and two of them
//! overlap in it only if the title has them share a physical page. That
//! restriction is what makes the title's own records enough: the title
//! takes a resource into use by a barrier from the undefined layout, with
//! the discard flag or a clear behind it for a texture, and at that barrier
//! puts every resource that shares a page with it back to undefined
//! (`crate::barriers` passes them unchanged), which is what D3D12 asks of
//! resources that share memory. Two resources the title does not have
//! share get no such barriers between them, however far apart their passes
//! are, so they never overlap here. The title's pages cannot be followed
//! page by page: it gives a resource pages that are not next to each
//! other, and a placed resource is one range of its heap. So the layer
//! packs them itself under the restriction, which came to 387 MiB for
//! those 530 resources and 476 for the 644.
//!
//! **The members** are the title's objects at addresses in the pool
//! ([`member`], at `crate::resource` `create_at_address`; [`gone`] at their
//! end). The title places the pool and creates every object of it before
//! any is used, at start-up and again at a frame reset, where it frees the
//! reservation and takes a new one.
//!
//! **The layout** of a reservation is made at the first host copy asked
//! for in it ([`texture`], [`buffer`]): each member's size and alignment
//! from the device, the physical pages under it from `vx_hle`
//! (`crate::regions::pool_pages`), the members packed largest first at the
//! lowest offset where everything they would overlap shares a page with
//! them, and a heap of what that comes to. A host whose heaps hold one kind
//! of resource gets a heap for targets, one for other textures and one for
//! buffers. A member made after the layout, or whose description is not
//! the one laid out, gets memory of its own as before (counted).
//!
//! A placed resource holds its heap (private data), so a layout whose
//! reservation the title freed is dropped here and its heap goes with the
//! last resource in it.
//!
//! Sharing is for a card that has no room for a host copy each
//! (`crate::cardmem::share_pool`); with room, nothing here is used.
//!
//! Lock order: [`STATE`] is taken under a texture's own lock
//! (`crate::resource` `hosted`); a buffer's copy asks for its place with no
//! lock of `crate::shadow`'s held. Under it only the reservations' lock
//! (`crate::regions`) is taken, and `vx_hle`'s table of pages is
//! asked without waiting for it. A place is fixed per member and nothing
//! is reserved by asking: a copy made and let go unused (another thread's
//! was stored first) leaves nothing behind.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use parking_lot::{Mutex, MutexGuard};
use rustc_hash::FxHashMap;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_DATA_D3D12_OPTIONS, D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_HEAP_TIER_2, ID3D12Heap,
    ID3D12Resource,
};

const PAGE: usize = 64 << 10;

/// A title object at an address of the pool.
struct Member {
    /// The object (several may be made at one address; the last is the
    /// member).
    object: usize,
    /// The end of its title memory.
    end: usize,
    /// Its host copy's description (a buffer's: its bytes on 64 KiB), and
    /// the formats a texture's host copy is made castable to
    /// (`crate::formatviews::casts_for`).
    desc: D3D12_RESOURCE_DESC,
    casts: Box<[u32]>,
}

/// Where a member's host copy lies.
struct Place {
    heap: usize,
    offset: u64,
    desc: D3D12_RESOURCE_DESC,
}

/// A reservation's layout.
struct Layout {
    range: (usize, usize),
    /// Which placement of the pool it is of
    /// (`crate::regions::pool_placements`).
    placement: u64,
    heaps: Vec<ID3D12Heap>,
    places: FxHashMap<usize, Place>,
}

/// A layout the title replaced: it placed the pool again, or freed the
/// reservation. Nothing is placed in its heaps any more.
/// Ported from `larpcity/larp#6271` / `#6070` (GPL-3.0-or-later).
struct Replaced {
    placement: u64,
    /// Those not freed yet.
    heaps: Vec<ID3D12Heap>,
    /// The bytes of them all, as made; and since when it is replaced.
    bytes: u64,
    since: std::time::Instant,
    slots: usize,
    looks: u64,
    due: u64,
}

struct Ended {
    layout: Replaced,
    left: usize,
}

const LOOKS: u64 = 10;
const LOOK_AGAIN_MS: u64 = 1000;

/// Where [`presses`]: the time between the first [`LOOKS`] looks; the
/// look at which what still holds a replaced layout is said; and the last
/// that looks for view slots, past which only its references are counted.
const PRESS_MS: u64 = 100;
const PRESS_SAYS: u64 = 20;
const PRESS_LAST: u64 = 40;

/// Whether a replaced layout is looked at in quick succession and until it
/// is freed, and the textures the title released are let go of ahead of
/// their thread (`crate::descriptor::let_go_released_now`): on NVIDIA cards
/// of up to 12 GB (`crate::cardmem::tight_budget`) only, where the old layout
/// and the next do not fit together. Elsewhere the looks come further and
/// further apart and end at [`LOOKS`].
pub(crate) fn presses() -> bool {
    vx_shader::emit::host_nvidia() && crate::cardmem::tight_budget()
}

#[derive(Default)]
struct State {
    /// By address.
    members: BTreeMap<usize, Member>,
    layouts: Vec<Layout>,
    replaced: Vec<Replaced>,
    /// Reservations (with their placement) whose members each have memory
    /// of their own: no heap could be made, or the card has room. Not tried
    /// again.
    refused: Vec<(usize, usize, u64)>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for State {}

impl State {
    fn replace(&mut self, placement: u64, live: &[(usize, usize)]) {
        for l in self.layouts.extract_if(.., |l| l.placement < placement || !live.contains(&l.range)) {
            // SAFETY: plain queries of live heaps.
            let bytes = l.heaps.iter().map(|heap| unsafe { heap.GetDesc() }.SizeInBytes).sum();
            let since = std::time::Instant::now();
            self.replaced.push(Replaced { placement: l.placement, heaps: l.heaps, bytes, since, slots: 0, looks: 0, due: 0 });
        }
    }

    fn ended(&mut self, left: impl Fn(&Replaced) -> usize) -> Vec<Ended> {
        self.replaced.extract_if(.., |r| left(r) == 0).map(|layout| Ended { layout, left: 0 }).collect()
    }

    fn looked(
        &mut self,
        now: u64,
        slots: impl Fn(&Replaced) -> Option<usize>,
        left: impl Fn(&Replaced) -> usize,
        presses: bool,
    ) -> Vec<Ended> {
        for r in &mut self.replaced {
            if let Some(slots) = slots(r) {
                r.slots += slots;
                r.looks += 1;
                r.due = now
                    + match presses {
                        true if r.looks < LOOKS => PRESS_MS,
                        true => LOOK_AGAIN_MS,
                        false => LOOK_AGAIN_MS * r.looks,
                    };
            }
        }
        let mut ended = self.ended(&left);
        if presses {
            return ended;
        }
        ended.extend(self.replaced.extract_if(.., |r| r.looks >= LOOKS).map(|layout| Ended { left: left(&layout), layout }));
        ended
    }

    /// Takes out the heaps of replaced layouts that nothing is placed in any
    /// more, ahead of the layout's others, for the caller to drop.
    fn empty_heaps(&mut self) -> Vec<ID3D12Heap> {
        self.replaced.iter_mut().flat_map(|r| r.heaps.extract_if(.., |heap| placed_in(heap) == 0)).collect()
    }

    /// The heaps, by address, whose view slots are to be looked for at
    /// `now`. A layout looked for [`PRESS_LAST`] times is not any more: it is
    /// only asked again later whether it has ended.
    fn due(&mut self, now: u64) -> Vec<usize> {
        let mut heaps = Vec::new();
        for r in self.replaced.iter_mut().filter(|r| r.due <= now) {
            if r.looks >= PRESS_LAST {
                r.due = now + LOOK_AGAIN_MS;
            } else {
                heaps.extend(r.heaps.iter().map(raw));
            }
        }
        heaps
    }

    fn publish(&self) {
        OLDEST.store(self.layouts.iter().map(|l| l.placement).min().unwrap_or(u64::MAX), Relaxed);
        DUE.store(self.replaced.iter().map(|r| r.due).min().unwrap_or(u64::MAX), Relaxed);
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static OLDEST: AtomicU64 = AtomicU64::new(u64::MAX);
static DUE: AtomicU64 = AtomicU64::new(u64::MAX);
fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock()
}

// Since the start.
const LAID_OUT: usize = 0;
const PLACED_TEXTURES: usize = 1;
const PLACED_BUFFERS: usize = 2;
/// A host copy asked for at a pool address that the layout does not have
/// (made after it), and one whose description is not the one laid out.
const LATE: usize = 3;
const UNLIKE: usize = 4;
/// The pages could not be asked without waiting; a heap was refused; a
/// placement was refused (the caller then makes the copy on its own).
const BUSY: usize = 5;
const NO_HEAP: usize = 6;
const REFUSED: usize = 7;
const COUNTS: usize = 8;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// Of the layout made last: members, the bytes of a host copy each, the
/// heaps' bytes.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The title made `object`, of host description `desc`, at `[address,
/// end)` (a buffer's: its bytes on 64 KiB): a member, if the address is in
/// the pool.
/// `casts`: the formats a texture's host copy is made castable to.
pub(crate) fn member(object: usize, address: usize, end: usize, desc: D3D12_RESOURCE_DESC, casts: Box<[u32]>) {
    if crate::regions::pool_range_of(address).is_none() {
        return;
    }
    state().get_or_insert_with(State::default).members.insert(address, Member { object, end, desc, casts });
}

/// `object` at `address` ended.
pub(crate) fn gone(object: usize, address: usize) {
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    if s.members.get(&address).is_some_and(|m| m.object == object) {
        s.members.remove(&address);
    }
}

/// Where the host copy of the texture at `address`, of host description
/// `desc`, is placed: the heap and the offset. `None`: it is made with
/// memory of its own.
pub(crate) fn texture(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<(ID3D12Heap, u64)> {
    let found = place(address, desc);
    if found.is_some() {
        COUNT[PLACED_TEXTURES].fetch_add(1, Relaxed);
    }
    found
}

/// As [`texture`], for the host copy of the buffer at `address` of `size`
/// bytes (on 64 KiB).
pub(crate) fn buffer(address: usize, size: u64) -> Option<(ID3D12Heap, u64)> {
    let found = place(address, &buffer_desc(size));
    if found.is_some() {
        COUNT[PLACED_BUFFERS].fetch_add(1, Relaxed);
    }
    found
}

/// A placement the host refused: the caller made the copy on its own.
pub(crate) fn refused() {
    COUNT[REFUSED].fetch_add(1, Relaxed);
}

/// The private data under which a placed resource holds its heap ([`hold`]).
// {8E0B2F64-6C1D-4E57-9A33-51D0C7A4E2B9}
const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x8e0b2f64_6c1d_4e57_9a33_51d0c7a4e2b9);

/// Whether host resource `resource` was placed in a pool's heap ([`hold`]).
pub(crate) fn pooled(resource: &ID3D12Resource) -> bool {
    let mut size = 0u32;
    // SAFETY: a plain query on a live object; no data is asked for, only its size.
    let asked = unsafe { resource.GetPrivateData(&KEY, &mut size, None) };
    held(&asked, size)
}

/// The address of the heap `resource` was made to hold ([`hold`]), if any.
pub(crate) fn heap_of(resource: &ID3D12Resource) -> Option<usize> {
    let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut size = size_of_val(&raw) as u32;
    // SAFETY: a plain query on a live object into a pointer-sized buffer.
    unsafe { resource.GetPrivateData(&KEY, &mut size, Some((&raw mut raw).cast())) }.ok()?;
    if raw.is_null() {
        return None;
    }
    // SAFETY: `GetPrivateData` on an interface pointer adds a reference; drop it here.
    drop(unsafe { <ID3D12Heap as windows::core::Interface>::from_raw(raw) });
    Some(raw as usize)
}

/// The heaps, by address, of the layouts the title has replaced whose slots
/// are to be looked for at time `now` ([`Replaced`]).
pub(crate) fn replaced_due(now: u64) -> Option<Vec<usize>> {
    let placement = crate::regions::pool_placements();
    if OLDEST.load(Relaxed) >= placement && DUE.load(Relaxed) > now {
        return None;
    }
    let (ended, heaps) = {
        let mut g = state();
        let s = g.as_mut()?;
        s.replace(placement, &crate::regions::pool_ranges());
        let ended = s.ended(left);
        let empty = if presses() { s.empty_heaps() } else { Vec::new() };
        let heaps = s.due(now);
        s.publish();
        drop(g);
        drop(empty);
        (ended, heaps)
    };
    ended.into_iter().for_each(Ended::say);
    (!heaps.is_empty()).then_some(heaps)
}

/// `REVIVE_POOL_GO_FIRST` (default ON via `on_unless_off`): before the title
/// allocates replacement alias-pool heaps at a frame reset / resolution change,
/// settle in-flight GPU work, remake stale descriptor slots, drain landed lists
/// and the background reaper, and drop the retiring pool's heaps first so old
/// and new pools do not coexist and double peak VRAM (after VCRR / `xiaohu-ref`,
/// GPL-3.0-or-later).
pub(crate) fn go_first_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on_unless_off("REVIVE_POOL_GO_FIRST");
        tracing::info!(
            on,
            "alias pool: a replaced one leaves the card before the next is made (REVIVE_POOL_GO_FIRST)"
        );
        on
    })
}

/// Whether `REVIVE_POOL_GO_FIRST` should drain retiring pool resources before
/// the next alias pool is allocated: always when a shared alias-pool layout is
/// retiring, or when unshared render targets are retiring under VRAM pressure.
#[inline]
pub(crate) fn should_drain_before_new_pool(
    enabled: bool,
    has_replaced_layout: bool,
    vram_tight: bool,
) -> bool {
    enabled && (has_replaced_layout || vram_tight)
}

/// Whether there is an alias-pool layout the title may have replaced: two atomic loads.
#[inline]
pub(crate) fn may_have_replaced() -> bool {
    OLDEST.load(Relaxed) < crate::regions::pool_placements() || DUE.load(Relaxed) != u64::MAX
}

/// Lets go of every replaced layout that no resource is placed in any more,
/// immediately rather than waiting for the next `LOOK_AGAIN_MS` look. Returns
/// how many replaced layouts still have resources placed in them.
pub(crate) fn let_go_of_ended() -> usize {
    let (ended, still) = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return 0 };
        let ended = s.ended(left);
        let empty = if presses() { s.empty_heaps() } else { Vec::new() };
        s.publish();
        let still = s.replaced.len();
        drop(g);
        drop(empty);
        (ended, still)
    };
    ended.into_iter().for_each(Ended::say);
    still
}

pub(crate) fn replaced_looked(now: u64, heaps: &[usize], slots: &[usize]) {
    let of = |r: &Replaced| {
        let theirs = |heap: usize| r.heaps.iter().any(|own| raw(own) == heap);
        heaps.iter().zip(slots).filter(|&(&heap, _)| theirs(heap)).map(|(_, &n)| n).reduce(|a, b| a + b)
    };
    let presses = presses();
    let (ended, held, first) = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return };
        let ended = s.looked(now, of, left, presses);
        s.publish();
        let first: Vec<ID3D12Heap> = s
            .replaced
            .iter()
            .filter(|r| presses && r.looks == 1 && of(r).is_some())
            .flat_map(|r| r.heaps.iter().cloned())
            .collect();
        let held: Vec<_> = s
            .replaced
            .iter()
            .filter(|r| presses && r.looks == PRESS_SAYS && of(r).is_some())
            .map(|r| (r.placement, left(r), r.heaps.clone()))
            .collect();
        (ended, held, first)
    };
    ended.into_iter().for_each(Ended::say);
    // Before the title's next pool is made: if the two do not fit the card
    // together, Windows is to move this one out and not what is in use.
    go_out_first(&first);
    drop(first);
    for (placement, left, heaps) in held {
        say_held(placement, left, &heaps);
    }
}

/// The textures placed in a pool's heap, each with the heap's address, for
/// [`say_held`]: noted where [`presses`].
static PLACED: Mutex<Vec<(std::sync::Weak<crate::resource::HostTexture>, usize)>> = Mutex::new(Vec::new());

/// `copy`, a title texture's host copy, was placed in a pool's heap.
pub(crate) fn placed(copy: &std::sync::Arc<crate::resource::HostTexture>) {
    if !presses() {
        return;
    }
    let Some(heap) = heap_of(&copy.texture) else { return };
    let mut all = PLACED.lock();
    if all.len() == all.capacity() {
        all.retain(|(copy, _)| copy.strong_count() != 0);
    }
    all.push((std::sync::Arc::downgrade(copy), heap));
}

/// Has Windows move `heaps`, of replaced layouts, off the card before others.
/// Whether it was asked to.
fn go_out_first(heaps: &[ID3D12Heap]) -> bool {
    if heaps.is_empty() || !old_heaps_low() || crate::host::on_wine() {
        return false;
    }
    let Some(host) = crate::host::host() else { return false };
    for heap in heaps {
        crate::residency::set_heap(&host.device, heap, crate::residency::Priority::Low);
    }
    true
}

/// Says what still holds the replaced layout of `placement`. It is still
/// freed once nothing is placed in it.
fn say_held(placement: u64, left: usize, heaps: &[ID3D12Heap]) {
    let theirs: Vec<usize> = heaps.iter().map(raw).collect();
    let live: Vec<_> = PLACED
        .lock()
        .iter()
        .filter(|(_, heap)| theirs.contains(heap))
        .filter_map(|(copy, _)| copy.upgrade())
        .collect();
    let held: Vec<String> = live
        .iter()
        .take(32)
        .map(|copy| {
            // SAFETY: a plain query on a live resource.
            let d = unsafe { copy.texture.GetDesc() };
            // (Less the one `live` has.)
            let owners = std::sync::Arc::strong_count(copy).saturating_sub(1);
            let references = crate::host::references(&copy.texture);
            format!("{}x{} f{} ({owners} owners, {references} references)", d.Width, d.Height, d.Format.0)
        })
        .collect();
    tracing::info!(
        placement,
        left,
        textures_owned = live.len(),
        "alias pool: a replaced placement is still held, and is asked about until it is freed: {}",
        held.join(", ")
    );
    // (Theirs may have been the last but for these, and a submission may still read one.)
    crate::host::retire_release(0, live);
}

fn raw(heap: &ID3D12Heap) -> usize {
    windows::core::Interface::as_raw(heap) as usize
}

/// How many resources are placed in `heap`, which only its layout holds besides.
fn placed_in(heap: &ID3D12Heap) -> usize {
    crate::host::references(heap).saturating_sub(1) as usize
}

fn left(layout: &Replaced) -> usize {
    layout.heaps.iter().map(placed_in).sum()
}

impl Ended {
    fn say(self) {
        let Replaced { placement, heaps, bytes, since, slots, looks, .. } = self.layout;
        let demoted = self.left > 0 && go_out_first(&heaps);
        drop(heaps);
        tracing::info!(
            "alias pool: the title replaced its placement {placement}, {} MB shared: {slots} view slots let go of what they \
             showed there in {looks} look(s) over {} ms, {} resources are still placed in it: {}",
            bytes >> 20,
            since.elapsed().as_millis(),
            self.left,
            if self.left == 0 {
                "freed"
            } else if demoted {
                "not freed, they hold it; demoted to low residency priority, not looked at again"
            } else {
                "not freed, they hold it; not looked at again"
            },
        );
    }
}

fn held(asked: &windows::core::Result<()>, size: u32) -> bool {
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_MORE_DATA;
    size != 0 && asked.as_ref().map_or_else(|e| e.code() == DXGI_ERROR_MORE_DATA, |()| true)
}

#[cfg(test)]
mod held_tests {
    use super::held;
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_MORE_DATA, DXGI_ERROR_NOT_FOUND};

    #[test]
    fn found_by_either_answer_with_a_size() {
        assert!(held(&Ok(()), 8));
        assert!(held(&Err(DXGI_ERROR_MORE_DATA.into()), 8));
        assert!(!held(&Ok(()), 0));
        assert!(!held(&Err(DXGI_ERROR_MORE_DATA.into()), 0));
        assert!(!held(&Err(DXGI_ERROR_NOT_FOUND.into()), 0));
        assert!(!held(&Err(DXGI_ERROR_NOT_FOUND.into()), 8));
    }
}

#[cfg(test)]
mod replaced_tests {
    use super::*;

    const POOL: (usize, usize) = (0x1000_0000, 0x2000_0000);
    const ELSEWHERE: (usize, usize) = (0x5000_0000, 0x6000_0000);

    fn laid_out(layouts: &[((usize, usize), u64)]) -> State {
        let layout = |&(range, placement): &_| Layout { range, placement, heaps: Vec::new(), places: FxHashMap::default() };
        State { layouts: layouts.iter().map(layout).collect(), ..Default::default() }
    }

    fn placements(s: &State) -> (Vec<u64>, Vec<u64>) {
        (s.layouts.iter().map(|l| l.placement).collect(), s.replaced.iter().map(|r| r.placement).collect())
    }

    #[test]
    fn a_placement_of_the_same_range_replaces_the_layout_before_it() {
        let mut s = laid_out(&[(POOL, 1)]);
        s.replace(1, &[POOL]);
        assert_eq!(placements(&s), (vec![1], vec![]));
        s.replace(2, &[POOL]);
        assert_eq!(placements(&s), (vec![], vec![1]));

        let mut s = laid_out(&[(POOL, 2)]);
        s.replace(1, &[POOL]);
        assert_eq!(placements(&s), (vec![2], vec![]));
        s.replace(2, &[ELSEWHERE]);
        assert_eq!(placements(&s), (vec![], vec![2]));
    }

    #[test]
    fn a_replaced_layout_stays_until_nothing_is_placed_in_it() {
        let mut s = laid_out(&[(POOL, 1), (POOL, 2)]);
        s.replace(3, &[POOL]);
        let held = |r: &Replaced| if r.placement == 1 { 3 } else { 0 };
        let ended = s.ended(held);
        assert_eq!(ended.iter().map(|e| (e.layout.placement, e.left)).collect::<Vec<_>>(), [(2, 0)]);
        assert_eq!(placements(&s).1, [1]);

        assert!(s.looked(500, |_| Some(2), |_| 1, false).is_empty());
        assert_eq!((s.replaced[0].slots, s.replaced[0].looks, s.replaced[0].due), (2, 1, 500 + LOOK_AGAIN_MS));
        let ended = s.looked(1500, |_| Some(1), |_| 0, false);
        assert_eq!(ended.iter().map(|e| (e.left, e.layout.slots, e.layout.looks)).collect::<Vec<_>>(), [(0, 3, 2)]);
        assert_eq!(placements(&s).1, []);
    }

    #[test]
    fn looks_for_a_layout_still_in_use_end() {
        let mut s = laid_out(&[(POOL, 1), (POOL, 2)]);
        s.replace(3, &[POOL]);
        let of_first = |r: &Replaced| (r.placement == 1).then_some(0);
        let mut now = 0;
        for look in 1..LOOKS {
            assert!(s.looked(now, of_first, |_| 1, false).is_empty(), "look {look}");
            assert_eq!(s.replaced[0].due, now + look * LOOK_AGAIN_MS);
            now = s.replaced[0].due;
        }
        assert_eq!(now, 45_000);
        let ended = s.looked(now, of_first, |_| 1, false);
        assert_eq!(ended.iter().map(|e| (e.layout.placement, e.layout.looks, e.left)).collect::<Vec<_>>(), [(1, LOOKS, 1)]);
        assert_eq!(placements(&s).1, [2]);
        assert_eq!((s.replaced[0].looks, s.replaced[0].due), (0, 0));
    }

    #[test]
    fn pressed_looks_come_quickly_and_the_layout_is_asked_about_until_it_ends() {
        let mut s = laid_out(&[(POOL, 1)]);
        s.replace(2, &[POOL]);
        let mut now = 0;
        for look in 1..=PRESS_LAST {
            assert!(s.looked(now, |_| Some(0), |_| 1, true).is_empty(), "look {look}");
            let wait = if look < LOOKS { PRESS_MS } else { LOOK_AGAIN_MS };
            assert_eq!(s.replaced[0].due, now + wait, "look {look}");
            now = s.replaced[0].due;
        }
        // Past the last look only whether it ended is asked, a second apart.
        assert!(s.due(now).is_empty());
        assert_eq!((s.replaced[0].looks, s.replaced[0].due), (PRESS_LAST, now + LOOK_AGAIN_MS));
        assert!(s.ended(|_| 1).is_empty());
        assert_eq!(s.ended(|_| 0).len(), 1);
    }

    #[test]
    fn go_first_drains_for_replaced_layouts_or_tight_vram_when_enabled() {
        assert!(!should_drain_before_new_pool(false, false, false));
        assert!(!should_drain_before_new_pool(false, true, false));
        assert!(!should_drain_before_new_pool(false, false, true));
        assert!(!should_drain_before_new_pool(false, true, true));
        assert!(!should_drain_before_new_pool(true, false, false));
        assert!(should_drain_before_new_pool(true, true, false));
        assert!(should_drain_before_new_pool(true, false, true));
        assert!(should_drain_before_new_pool(true, true, true));
    }

    #[test]
    fn replaced_layout_freed_immediately_once_references_drop() {
        let mut s = laid_out(&[(POOL, 1)]);
        s.replace(2, &[POOL]);
        assert_eq!(placements(&s), (vec![], vec![1]));
        // While references remain, `ended` retains the layout.
        assert!(s.ended(|_| 2).is_empty());
        assert_eq!(placements(&s).1, [1]);
        // As soon as in-flight lists / descriptor slots / reaper drop refs to 0,
        // `ended` releases the layout before a replacement layout is created.
        let ended = s.ended(|_| 0);
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].layout.placement, 1);
        assert_eq!(ended[0].left, 0);
        assert!(s.replaced.is_empty());
    }
}

/// `resource`, placed in `heap`, holds it until the host destroys it.
/// `false` where it cannot be made to (said once): the caller lets the
/// resource go and makes the copy on its own.
pub(crate) fn hold(resource: &ID3D12Resource, heap: &ID3D12Heap) -> bool {
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own to the heap and releases it when it destroys the resource.
    match unsafe { resource.SetPrivateDataInterface(&KEY, heap) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(error = %e, "alias pool: a resource placed in its heap could not be made to hold the heap: made on its own (said once)"));
            false
        }
    }
}

/// The description of a host buffer of `size` bytes, as
/// `Host::uav_buffer_from` makes it.
pub(crate) fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_TEXTURE_LAYOUT_ROW_MAJOR};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

fn same(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    (a.Dimension, a.Width, a.Height, a.DepthOrArraySize, a.MipLevels, a.Format, a.SampleDesc.Count, a.SampleDesc.Quality, a.Flags)
        == (b.Dimension, b.Width, b.Height, b.DepthOrArraySize, b.MipLevels, b.Format, b.SampleDesc.Count, b.SampleDesc.Quality, b.Flags)
}

fn place(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<(ID3D12Heap, u64)> {
    let range = crate::regions::pool_range_of(address)?;
    if !crate::cardmem::share_pool() && !crate::cardmem::may_share_by_need() {
        return None;
    }
    let placement = crate::regions::pool_placements();
    let mut g = state();
    let need_layout = g
        .as_ref()?
        .layouts
        .iter()
        .all(|l| l.range != range || l.placement != placement);
    if need_layout {
        let mut live = crate::regions::pool_ranges();
        let ended = {
            let s = g.as_mut()?;
            s.replace(placement, &live);
            let ended = s.ended(left);
            s.publish();
            ended
        };
        if !ended.is_empty() {
            // Release ended old heaps outside `STATE` before `lay_out` allocates
            // replacement heaps so old and new pools do not coexist in VRAM.
            drop(g);
            ended.into_iter().for_each(Ended::say);
            live = crate::regions::pool_ranges();
            g = state();
        }
        let s = g.as_mut()?;
        if !s.layouts.iter().any(|l| l.range == range && l.placement == placement) {
            s.refused.retain(|r| r.2 == placement && live.contains(&(r.0, r.1)));
            if s.refused.contains(&(range.0, range.1, placement)) {
                return None;
            }
            match lay_out(&s.members, range, placement) {
                Ok(layout) => {
                    s.layouts.push(layout);
                    s.publish();
                }
                Err(Why::Busy) => {
                    COUNT[BUSY].fetch_add(1, Relaxed);
                    return None;
                }
                Err(why @ (Why::NoHeap | Why::Room)) => {
                    COUNT[NO_HEAP].fetch_add(u64::from(matches!(why, Why::NoHeap)), Relaxed);
                    s.refused.push((range.0, range.1, placement));
                    return None;
                }
            }
        }
    }
    let s = g.as_ref()?;
    let layout = s.layouts.iter().find(|l| l.range == range && l.placement == placement)?;
    let Some(place) = layout.places.get(&address) else {
        COUNT[LATE].fetch_add(1, Relaxed);
        return None;
    };
    if !same(&place.desc, desc) {
        COUNT[UNLIKE].fetch_add(1, Relaxed);
        return None;
    }
    Some((layout.heaps[place.heap].clone(), place.offset))
}

enum Why {
    Busy,
    NoHeap,
    /// The card has room for a host copy each.
    Room,
}

/// Which heap a resource of `desc` goes in on a host whose heaps hold one
/// kind: targets, other textures, buffers.
fn kind(desc: &D3D12_RESOURCE_DESC) -> usize {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        2
    } else if (desc.Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).0 != 0 {
        0
    } else {
        1
    }
}

/// `REVIVE_POOL_OVERLAP_LIMIT=0` (or `off`/`false`/`no`) lets alias-pool
/// members sharing any physical page overlap without bound, as before; on by
/// default (ported from `iamsandakelum/ravana` `354cb4b2`, GPL-3.0-or-later).
fn overlap_limit_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_on_unless_zero(std::env::var("REVIVE_POOL_OVERLAP_LIMIT").ok().as_deref()))
}

/// `REVIVE_POOL_PACKED_APART=0` (or `off`/`false`/`no`) allows packed float
/// (`R11G11B10_FLOAT`) alias-pool textures to share heap memory with other
/// members; on by default when VRAM budget has room (ported from
/// `iamsandakelum/ravana` `74e3ae83`, GPL-3.0-or-later).
fn packed_apart_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_on_unless_zero(std::env::var("REVIVE_POOL_PACKED_APART").ok().as_deref()))
}

fn parse_on_unless_zero(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// What a layout knows of each member to bound how far two overlap.
#[derive(Clone, Copy)]
struct PackItem {
    address: usize,
    bytes: u64,
    size: u64,
    alignment: u64,
    heap: usize,
    apart: bool,
}

/// `common` of a member's `bytes` of title memory scaled to its `size` on the
/// host (ported from `iamsandakelum/ravana` `354cb4b2`, GPL-3.0-or-later).
fn scaled(common: u64, bytes: u64, size: u64) -> u64 {
    if bytes == 0 {
        return 0;
    }
    ((u128::from(common.min(bytes)) * u128::from(size)) / u128::from(bytes)) as u64
}

/// Whether `desc` is a packed float texture (`DXGI_FORMAT_R11G11B10_FLOAT`),
/// which shares no heap memory with other members under `REVIVE_POOL_PACKED_APART`
/// while VRAM budget has room.
fn is_packed_float(desc: &D3D12_RESOURCE_DESC) -> bool {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R11G11B10_FLOAT;
    desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER && desc.Format == DXGI_FORMAT_R11G11B10_FLOAT
}

/// Maximum bytes two alias-pool members `a` and `b` may overlap in a shared heap.
fn allowed_overlap(
    a: &PackItem,
    desc_a: &D3D12_RESOURCE_DESC,
    b: &PackItem,
    desc_b: &D3D12_RESOURCE_DESC,
    common: u64,
    limit: bool,
) -> u64 {
    if common == 0 || a.apart || b.apart {
        return 0;
    }
    if is_shoreline_float_pair(desc_a, desc_b)
        && incompatible_float_alias((desc_a, a.bytes), (desc_b, b.bytes), common)
    {
        return 0;
    }
    if !limit {
        return u64::MAX;
    }
    scaled(common, a.bytes, a.size).min(scaled(common, b.bytes, b.size))
}

/// Default cap on a single placed alias-pool `ID3D12Heap` (512 MiB). On
/// Windows WDDM, a monolithic ~3 GiB `CreateHeap` succeeds with `S_OK` even
/// when contiguous GDDR6 is fragmented, silently spilling to system RAM and
/// collapsing frame rate. `REVIVE_ALIAS_HEAP_MAX_MB` overrides; `0` disables
/// splitting.
const DEFAULT_PLACED_HEAP_MAX_BYTES: u64 = 512 << 20;

/// The same on NVIDIA cards of up to 12 GB ([`presses`]): Windows moves whole
/// heaps between the card and system RAM, so on a full card each move is a
/// quarter as large, and less of what the frame draws to waits in RAM.
const SMALL_NVIDIA_PLACED_HEAP_MAX_BYTES: u64 = 128 << 20;

fn default_heap_max_bytes(small_nvidia: bool) -> u64 {
    if small_nvidia { SMALL_NVIDIA_PLACED_HEAP_MAX_BYTES } else { DEFAULT_PLACED_HEAP_MAX_BYTES }
}

fn parse_heap_max_bytes(raw: Option<&str>, default: u64) -> u64 {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return default;
    };
    if matches!(raw.to_ascii_lowercase().as_str(), "0" | "off" | "none" | "false") {
        return 0;
    }
    match raw.parse::<u64>() {
        Ok(mb) => mb.saturating_mul(1 << 20).max(PAGE as u64),
        Err(_) => default,
    }
}

fn alias_heap_max_bytes() -> u64 {
    static MAX: OnceLock<u64> = OnceLock::new();
    *MAX.get_or_init(|| {
        let default = default_heap_max_bytes(presses());
        let max = parse_heap_max_bytes(std::env::var("REVIVE_ALIAS_HEAP_MAX_MB").ok().as_deref(), default);
        tracing::info!(
            max_mb = max >> 20,
            "alias pool: placed heap split limit (REVIVE_ALIAS_HEAP_MAX_MB=0 disables splitting)"
        );
        max
    })
}

fn lowest_fit(
    there: &[(u64, u64, usize)],
    one: &PackItem,
    i: usize,
    allowed: &impl Fn(usize, usize) -> u64,
    blocking: &mut Vec<(u64, u64)>,
) -> u64 {
    blocking.clear();
    for &(from, to, j) in there {
        let other_size = to - from;
        let allowance = allowed(i, j);
        if allowance < one.size.min(other_size) {
            blocking.push((
                from.saturating_add(allowance).saturating_add(1).saturating_sub(one.size),
                to.saturating_sub(allowance),
            ));
        }
    }
    blocking.sort_unstable();
    let mut offset = 0u64;
    for &(first, free) in blocking.iter() {
        if free <= offset {
            continue;
        }
        if first > offset {
            break;
        }
        offset = free.next_multiple_of(one.alignment);
    }
    offset
}

fn heap_size_after(top: u64, align: u64, end: u64, item_align: u64) -> u64 {
    let new_top = top.max(end).max(PAGE as u64).next_multiple_of(PAGE as u64);
    let new_align = align.max(item_align).max(PAGE as u64);
    new_top.next_multiple_of(new_align)
}

/// Packs `items` into heaps of at most `max_heap_bytes` each (0 disables
/// splitting), preserving Tier-1 heap kind separation (`heap_kinds`), largest
/// first, selecting the existing heap of matching kind that minimizes
/// `proj_bytes.saturating_sub(cur_bytes)` (breaking early on zero-growth
/// aliasing co-location). Returns `(offsets, heap_of, placed, heap_kinds)`.
fn pack_items(
    items: &[PackItem],
    _heaps_n: usize,
    max_heap_bytes: u64,
    allowed: impl Fn(usize, usize) -> u64,
) -> (Vec<u64>, Vec<usize>, Vec<Vec<(u64, u64, usize)>>, Vec<usize>) {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(items[i].size), items[i].address));
    let mut placed: Vec<Vec<(u64, u64, usize)>> = Vec::new();
    let mut heap_kinds: Vec<usize> = Vec::new();
    let mut heap_tops: Vec<u64> = Vec::new();
    let mut heap_aligns: Vec<u64> = Vec::new();
    let mut offsets = vec![0u64; items.len()];
    let mut heap_of = vec![0usize; items.len()];
    let mut blocking: Vec<(u64, u64)> = Vec::new();
    for &i in &order {
        let one = &items[i];
        let mut chosen: Option<(usize, u64, u64)> = None;
        for h in 0..placed.len() {
            if heap_kinds[h] != one.heap {
                continue;
            }
            let offset = lowest_fit(&placed[h], one, i, &allowed, &mut blocking);
            let cur_bytes = heap_size_after(heap_tops[h], heap_aligns[h], 0, PAGE as u64);
            let proj_bytes = heap_size_after(heap_tops[h], heap_aligns[h], offset + one.size, one.alignment);
            let growth = proj_bytes.saturating_sub(cur_bytes);
            // Zero-growth aliasing co-location wins immediately.
            if growth == 0 {
                chosen = Some((h, offset, 0));
                break;
            }
            if (max_heap_bytes == 0 || proj_bytes <= max_heap_bytes)
                && chosen.is_none_or(|(_, _, best_growth)| growth < best_growth)
            {
                chosen = Some((h, offset, growth));
            }
        }
        let (h, offset) = match chosen {
            Some((h, offset, _)) => (h, offset),
            None => {
                let h = placed.len();
                placed.push(Vec::new());
                heap_kinds.push(one.heap);
                heap_tops.push(0);
                heap_aligns.push(PAGE as u64);
                (h, 0)
            }
        };
        let end = offset + one.size;
        heap_tops[h] = heap_tops[h].max(end);
        heap_aligns[h] = heap_aligns[h].max(one.alignment);
        offsets[i] = offset;
        heap_of[i] = h;
        placed[h].push((offset, end, i));
    }
    (offsets, heap_of, placed, heap_kinds)
}

/// Total heap bytes taken by `placed` (each heap's top rounded to PAGE and max member alignment).
fn placed_heap_bytes(items: &[PackItem], placed: &[Vec<(u64, u64, usize)>]) -> u64 {
    placed
        .iter()
        .map(|there| {
            let top = there
                .iter()
                .map(|p| p.1)
                .max()
                .unwrap_or(0)
                .max(PAGE as u64)
                .next_multiple_of(PAGE as u64);
            let alignment = there.iter().map(|p| items[p.2].alignment).max().unwrap_or(PAGE as u64);
            top.next_multiple_of(alignment)
        })
        .sum()
}

/// Packs `items`, keeping `apart` members isolated when `room` exceeds the extra
/// heap bytes isolation takes; otherwise falls back to packing them together
/// (ported from `iamsandakelum/ravana` `74e3ae83`, GPL-3.0-or-later).
fn pack_with_room(
    room: Option<u64>,
    items: &[PackItem],
    descs: &[D3D12_RESOURCE_DESC],
    shared_pages: &[u64],
    heaps_n: usize,
    max_heap_bytes: u64,
    limit: bool,
) -> (Vec<u64>, Vec<usize>, Vec<Vec<(u64, u64, usize)>>, Vec<usize>, usize, u64, bool) {
    let n = items.len();
    let apart_count = items.iter().filter(|it| it.apart).count();
    let run = |list: &[PackItem]| {
        pack_items(list, heaps_n, max_heap_bytes, |i, j| {
            let common = shared_pages[i * n + j].saturating_mul(PAGE as u64);
            allowed_overlap(&list[i], &descs[i], &list[j], &descs[j], common, limit)
        })
    };
    let (offsets, heap_of, placed, heap_kinds) = run(items);
    if apart_count == 0 {
        return (offsets, heap_of, placed, heap_kinds, 0, 0, false);
    }
    let together_items: Vec<PackItem> = items.iter().map(|&it| PackItem { apart: false, ..it }).collect();
    let (together_offsets, together_heap_of, together_placed, together_heap_kinds) = run(&together_items);
    let extra = placed_heap_bytes(items, &placed).saturating_sub(placed_heap_bytes(&together_items, &together_placed));
    let refused = room.is_none_or(|r| r <= extra);
    if refused {
        (together_offsets, together_heap_of, together_placed, together_heap_kinds, apart_count, extra, true)
    } else {
        (offsets, heap_of, placed, heap_kinds, apart_count, extra, false)
    }
}

fn parse_old_heaps_low(raw: Option<&str>) -> bool {
    parse_on_unless_zero(raw)
}

/// Demotes unfreed heaps from replaced alias-pool placements to WDDM
/// `Priority::Low` so live render targets stay in VRAM.
/// `REVIVE_ALIAS_OLD_HEAPS_LOW=0` disables; always skipped under Wine.
fn old_heaps_low() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_old_heaps_low(std::env::var("REVIVE_ALIAS_OLD_HEAPS_LOW").ok().as_deref());
        if !on {
            tracing::info!("alias pool: old replaced heaps keep their residency priority (REVIVE_ALIAS_OLD_HEAPS_LOW=0)");
        }
        on
    })
}

/// Whether the alias pool should pack all resource kinds into one Tier-2 heap.
/// On AMD RDNA GPUs we keep RT/DS targets, non-RT textures, and buffers in
/// three separate typed heaps (Tier-1 separation) so hardware DCC/HTILE
/// render-target metadata never aliases buffers or sampled textures.
#[inline]
fn use_single_heap(is_amd: bool, tier2: bool) -> bool {
    !is_amd && tier2
}

/// The layout of reservation `range`, the pool's `placement`th, for
/// `members` (module comment).
fn lay_out(members: &BTreeMap<usize, Member>, range: (usize, usize), placement: u64) -> Result<Layout, Why> {
    let host = crate::host::host().ok_or(Why::NoHeap)?;
    let pages = crate::regions::pool_pages(range.0, range.1).ok_or(Why::Busy)?;
    // (The pages come in address order.)
    let under = |from: usize, to: usize| {
        let first = pages.partition_point(|p| p.0 < from & !(PAGE - 1));
        pages[first..].iter().take_while(move |p| p.0 < to).map(|p| p.1)
    };
    struct One {
        address: usize,
        bytes: u64,
        desc: D3D12_RESOURCE_DESC,
        size: u64,
        alignment: u64,
        heap: usize,
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a structure of the size given.
    let tier2 = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32,
        )
    }
    .is_ok()
        && options.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0;
    let one_heap = use_single_heap(host.is_amd(), tier2);
    let mut ones: Vec<One> = Vec::new();
    let mut by_page: FxHashMap<[usize; 2], Vec<usize>> = FxHashMap::default();
    for (&address, m) in members.range(range.0..range.1) {
        // One the title gave no pages has no memory of the pool's.
        let mut any = false;
        for page in under(address, m.end) {
            by_page.entry(page).or_default().push(ones.len());
            any = true;
        }
        if !any {
            continue;
        }
        let (size, alignment) = if m.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            (m.desc.Width.next_multiple_of(PAGE as u64), PAGE as u64)
        } else {
            // SAFETY: a plain query on a live device.
            let info = unsafe { host.device.GetResourceAllocationInfo(0, &[m.desc]) };
            if info.SizeInBytes == u64::MAX || info.Alignment == 0 {
                by_page.values_mut().for_each(|v| v.retain(|&i| i != ones.len()));
                continue;
            }
            // What it takes made castable, where the host says: no less
            // than that.
            let castable = castable_info(host, &m.desc, &m.casts);
            (
                info.SizeInBytes.max(castable.map_or(0, |c| c.0)),
                info.Alignment.max(castable.map_or(0, |c| c.1)).max(PAGE as u64),
            )
        };
        ones.push(One {
            address,
            bytes: (m.end - address) as u64,
            desc: m.desc,
            size,
            alignment,
            heap: if one_heap { 0 } else { kind(&m.desc) },
        });
    }
    let own: u64 = ones.iter().map(|o| o.size).sum();
    let figures = crate::cardmem::figures();
    let budget = figures.map(|f| f.budget);
    let said = format!(
        "alias pool: {} members, {} MB with memory of their own each ({}% of the card's budget of {} MB)",
        ones.len(),
        own >> 20,
        (u128::from(own) * 100).checked_div(u128::from(budget.unwrap_or(0))).unwrap_or(0),
        budget.unwrap_or(0) >> 20,
    );
    let Some(why) = crate::cardmem::share_pool_of(own, figures) else {
        tracing::info!("{said}: not shared, the card has room for it");
        return Err(Why::Room);
    };
    let n = ones.len();
    let mut shared_pages = vec![0u64; n * n];
    for there in by_page.values() {
        for (a, &i) in there.iter().enumerate() {
            let row_i = i * n;
            for &j in &there[a + 1..] {
                shared_pages[row_i + j] += 1;
                shared_pages[j * n + i] += 1;
            }
        }
    }
    let limit = overlap_limit_on();
    let keep_packed_apart = packed_apart_on();
    let heaps_n = if one_heap { 1 } else { 3 };
    let items: Vec<PackItem> = ones
        .iter()
        .map(|o| PackItem {
            address: o.address,
            bytes: o.bytes,
            size: o.size,
            alignment: o.alignment,
            heap: o.heap,
            apart: keep_packed_apart && is_packed_float(&o.desc),
        })
        .collect();
    let descs: Vec<D3D12_RESOURCE_DESC> = ones.iter().map(|o| o.desc).collect();
    let room = crate::cardmem::figures().map(|f| f.budget.saturating_sub(f.used));
    let max_heap_bytes = alias_heap_max_bytes();
    let (offsets, heap_of, placed, heap_kinds, packed_apart_members, packed_apart_bytes, packed_apart_refused) =
        pack_with_room(room, &items, &descs, &shared_pages, heaps_n, max_heap_bytes, limit);
    let flags: [D3D12_HEAP_FLAGS; 3] = if one_heap {
        [D3D12_HEAP_FLAG_NONE; 3]
    } else {
        [D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS]
    };
    let mut heaps: Vec<ID3D12Heap> = Vec::new();
    let mut held = 0u64;
    let mut max_heap_held = 0u64;
    for (h, there) in placed.iter().enumerate() {
        let top = there.iter().map(|p| p.1).max().unwrap_or(0).max(PAGE as u64).next_multiple_of(PAGE as u64);
        let alignment = there.iter().map(|p| ones[p.2].alignment).max().unwrap_or(PAGE as u64);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: top.next_multiple_of(alignment),
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: alignment,
            Flags: flags[heap_kinds[h]],
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
        let Some(heap) = made.as_ref().ok().and(heap) else {
            tracing::warn!(
                error = ?made.err(),
                bytes = desc.SizeInBytes,
                "alias pool: no heap for its host copies: each gets memory of its own"
            );
            return Err(Why::NoHeap);
        };
        crate::hostmem::heap(crate::hostmem::Pool::AliasPool, &heap);
        crate::residency::set_heap(&host.device, &heap, crate::residency::Priority::Critical);
        crate::host::name(&heap, || format!("the alias pool {:#x}+{:#x}, heap {h}", range.0, range.1 - range.0));
        held += desc.SizeInBytes;
        max_heap_held = max_heap_held.max(desc.SizeInBytes);
        heaps.push(heap);
    }
    COUNT[LAID_OUT].fetch_add(1, Relaxed);
    LAST[0].store(ones.len() as u64, Relaxed);
    LAST[1].store(own, Relaxed);
    LAST[2].store(held, Relaxed);
    tracing::info!(
        overlap_limit = limit,
        packed_apart = packed_apart_members,
        packed_apart_mib = packed_apart_bytes >> 20,
        packed_apart_refused,
        max_heap_mb = max_heap_held >> 20,
        "{said}: shared in {} MB of {} heap(s) (largest {} MB), {why}",
        held >> 20,
        heaps.len(),
        max_heap_held >> 20,
    );
    let places = ones
        .iter()
        .enumerate()
        .map(|(i, o)| (o.address, Place { heap: heap_of[i], offset: offsets[i], desc: o.desc }))
        .collect();
    Ok(Layout { range, placement, heaps, places })
}

/// The size and alignment of a texture of `desc` made castable to `casts`,
/// where there are any and the host has the call that says.
fn castable_info(host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC, casts: &[u32]) -> Option<(u64, u64)> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_MIP_REGION, D3D12_RESOURCE_DESC1, ID3D12Device12};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::core::Interface;
    if casts.is_empty() {
        return None;
    }
    let device: ID3D12Device12 = host.device.cast().ok()?;
    let desc1 = D3D12_RESOURCE_DESC1 {
        Dimension: desc.Dimension,
        Alignment: desc.Alignment,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: desc.DepthOrArraySize,
        MipLevels: desc.MipLevels,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Layout: desc.Layout,
        Flags: desc.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };
    let formats: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
    let (count, list) = (formats.len() as u32, formats.as_ptr());
    // SAFETY: one description, its one list of `count` formats.
    let info = unsafe { device.GetResourceAllocationInfo3(0, 1, &desc1, Some(&count), Some(&list), None) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0).then_some((info.SizeInBytes, info.Alignment))
}

/// Quick format/dimension/flag check for the shoreline RGBA32F UAV and
/// R11G11B10_FLOAT RT+UAV pair (ported from LarpCity #443 / VODKA Wave 7).
fn is_shoreline_float_pair(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
    };
    let (storage, target) = match (a.Format, b.Format) {
        (DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_R11G11B10_FLOAT) => (a, b),
        (DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT) => (b, a),
        _ => return false,
    };
    storage.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && target.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && storage.Flags == D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        && target.Flags == (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
}

/// The shoreline pass writes an RGBA32F UAV and later samples it while a
/// packed-float render target aliases part of it on the console. Keep partially
/// overlapping pairs disjoint on D3D12 where their native tiled layouts differ.
fn incompatible_float_alias(
    (a, bytes_a): (&D3D12_RESOURCE_DESC, u64),
    (b, bytes_b): (&D3D12_RESOURCE_DESC, u64),
    common: u64,
) -> bool {
    if common >= bytes_a && common >= bytes_b {
        return false;
    }
    is_shoreline_float_pair(a, b)
}

#[cfg(test)]
mod shoreline_alias_tests {
    use super::incompatible_float_alias;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    #[test]
    fn shoreline_float_views_cannot_share_a_partial_allocation() {
        let storage = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let target = D3D12_RESOURCE_DESC {
            Format: DXGI_FORMAT_R11G11B10_FLOAT,
            Flags: storage.Flags | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..storage
        };
        let full = 4 << 20;
        let part = 960 << 10;
        assert!(incompatible_float_alias((&storage, full), (&target, part), part));
        assert!(incompatible_float_alias((&target, part), (&storage, full), part));
        assert!(!incompatible_float_alias((&storage, full), (&target, full), full));
        let mask = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R8_UNORM, ..target };
        assert!(!incompatible_float_alias((&storage, full), (&mask, part), part));
        let sampled = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_NONE, ..target };
        assert!(!incompatible_float_alias((&storage, full), (&sampled, part), part));
    }

    #[test]
    fn overlap_limit_bounds_partial_sharing_and_packed_apart_respects_room() {
        use super::{
            PAGE, PackItem, allowed_overlap, is_packed_float, pack_items, pack_with_room, parse_on_unless_zero, scaled,
        };

        const MIB: u64 = 1 << 20;
        assert!(parse_on_unless_zero(None));
        assert!(parse_on_unless_zero(Some("1")));
        assert!(!parse_on_unless_zero(Some("0")));
        assert!(!parse_on_unless_zero(Some("off")));

        assert_eq!(scaled(MIB, 4 * MIB, 4 * MIB), MIB);
        assert_eq!(scaled(MIB, 2 * MIB, 4 * MIB), 2 * MIB);
        assert_eq!(scaled(8 * MIB, 4 * MIB, 4 * MIB), 4 * MIB);
        assert_eq!(scaled(MIB, 0, 4 * MIB), 0);

        let r8 = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let packed = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R11G11B10_FLOAT, ..r8 };
        assert!(is_packed_float(&packed));
        assert!(!is_packed_float(&r8));

        // Partial sharing: 1 MiB shared out of 4 MiB each -> overlap capped at 1 MiB.
        let a = PackItem { address: 0, bytes: 4 * MIB, size: 4 * MIB, alignment: PAGE as u64, heap: 0, apart: false };
        let b = PackItem { address: 1, bytes: 4 * MIB, size: 4 * MIB, alignment: PAGE as u64, heap: 0, apart: false };
        assert_eq!(allowed_overlap(&a, &r8, &b, &r8, MIB, true), MIB);
        assert_eq!(allowed_overlap(&a, &r8, &b, &r8, MIB, false), u64::MAX);
        let (offsets, _, _, _) = pack_items(&[a, b], 1, 0, |i, j| {
            if i == j { 0 } else { allowed_overlap(&a, &r8, &b, &r8, MIB, true) }
        });
        assert_eq!(offsets, [0, 3 * MIB]);

        // Packed float member kept apart when room > extra, packed together when room <= extra or None.
        let c = PackItem { address: 0, bytes: 2 * MIB, size: 2 * MIB, alignment: PAGE as u64, heap: 0, apart: false };
        let d = PackItem { address: 1, bytes: 2 * MIB, size: 2 * MIB, alignment: PAGE as u64, heap: 0, apart: true };
        let pages = (2 * MIB) / PAGE as u64;
        let shared = vec![0, pages, pages, 0];
        let descs = [r8, packed];
        let (off_room, _, _, _, members, extra, refused) =
            pack_with_room(Some(64 * MIB), &[c, d], &descs, &shared, 1, 0, true);
        assert_eq!(off_room, [0, 2 * MIB]);
        assert_eq!((members, extra, refused), (1, 2 * MIB, false));

        for tight in [Some(2 * MIB), None] {
            let (off_tight, _, _, _, members, extra, refused) =
                pack_with_room(tight, &[c, d], &descs, &shared, 1, 0, true);
            assert_eq!(off_tight, [0, 0]);
            assert_eq!((members, extra, refused), (1, 2 * MIB, true));
        }

        // AMD keeps typed Tier-1 heap separation even on Tier-2 hardware.
        assert!(!super::use_single_heap(true, true));
        assert!(super::use_single_heap(false, true));
        assert!(!super::use_single_heap(false, false));
        assert!(super::parse_old_heaps_low(None));
        assert!(super::parse_old_heaps_low(Some("1")));
        assert!(!super::parse_old_heaps_low(Some("0")));
        assert!(!super::parse_old_heaps_low(Some("off")));
    }

    #[test]
    #[ignore = "benchmark: alias-pool 644-member VRAM footprint and layout packing speed"]
    fn bench_alias_pool_vram_and_layout_speed() {
        use std::time::Instant;
        use super::{PAGE, PackItem, allowed_overlap, pack_items, placed_heap_bytes};

        const MIB: u64 = 1 << 20;
        const MEMBERS: usize = 644;
        const PHYS_PAGES: usize = (360 * MIB / PAGE as u64) as usize;
        // Realistic 644-member alias pool modeled on the ~2.76 GiB / ~360 MiB physical pool.
        let mut items_tier2 = Vec::with_capacity(MEMBERS);
        let mut items_amd_sep = Vec::with_capacity(MEMBERS);
        let mut descs = Vec::with_capacity(MEMBERS);
        let mut by_page: Vec<Vec<usize>> = vec![Vec::new(); PHYS_PAGES];
        let mut rng: u64 = 0x517c_c1b7_2722_0a95;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let rt_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let buf_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut unshared_bytes = 0u64;
        for i in 0..MEMBERS {
            let kind = match i % 10 {
                0..=4 => 0usize, // RT/DS (50%)
                5..=7 => 1usize, // non-RT UAV textures (30%)
                _ => 2usize,     // pass buffers (20%)
            };
            let pages = match i % 8 {
                0 => 192, // 12 MiB
                1 => 128, // 8 MiB
                2 => 96,  // 6 MiB
                3..=4 => 64, // 4 MiB
                _ => 32,  // 2 MiB
            };
            let size = pages as u64 * PAGE as u64;
            unshared_bytes += size;
            // Assign non-overlapping pass window within the 360 MiB physical pool.
            let start_page = (next() as usize) % (PHYS_PAGES - pages);
            for p in start_page..start_page + pages {
                by_page[p].push(i);
            }
            descs.push(match kind {
                0 => rt_desc,
                1 => tex_desc,
                _ => buf_desc,
            });
            items_tier2.push(PackItem {
                address: i * 0x10_0000,
                bytes: size,
                size,
                alignment: PAGE as u64,
                heap: 0,
                apart: false,
            });
            items_amd_sep.push(PackItem {
                address: i * 0x10_0000,
                bytes: size,
                size,
                alignment: PAGE as u64,
                heap: kind,
                apart: false,
            });
        }

        // Baseline: Vec<Vec<u64>> + full O(k^2) nested loop.
        let t0 = Instant::now();
        let mut nested = vec![vec![0u64; MEMBERS]; MEMBERS];
        for there in &by_page {
            for &i in there {
                for &j in there {
                    if i != j {
                        nested[i][j] += 1;
                    }
                }
            }
        }
        let nested_ms = t0.elapsed().as_secs_f64() * 1e3;

        // Optimized: single flat Vec<u64> + upper-triangle symmetric accumulation.
        let t1 = Instant::now();
        let mut flat = vec![0u64; MEMBERS * MEMBERS];
        for there in &by_page {
            for (a, &i) in there.iter().enumerate() {
                let row_i = i * MEMBERS;
                for &j in &there[a + 1..] {
                    flat[row_i + j] += 1;
                    flat[j * MEMBERS + i] += 1;
                }
            }
        }
        let flat_ms = t1.elapsed().as_secs_f64() * 1e3;
        for i in 0..MEMBERS {
            for j in 0..MEMBERS {
                assert_eq!(flat[i * MEMBERS + j], nested[i][j]);
            }
        }

        let (_, _, placed_t2, _) = pack_items(&items_tier2, 1, 0, |i, j| {
            let common = flat[i * MEMBERS + j].saturating_mul(PAGE as u64);
            allowed_overlap(&items_tier2[i], &descs[i], &items_tier2[j], &descs[j], common, true)
        });
        let (_, _, placed_amd, _) = pack_items(&items_amd_sep, 3, 0, |i, j| {
            let common = flat[i * MEMBERS + j].saturating_mul(PAGE as u64);
            allowed_overlap(&items_amd_sep[i], &descs[i], &items_amd_sep[j], &descs[j], common, true)
        });
        let t2_mb = placed_heap_bytes(&items_tier2, &placed_t2) >> 20;
        let amd_mb = placed_heap_bytes(&items_amd_sep, &placed_amd) >> 20;
        let unshared_mb = unshared_bytes >> 20;
        println!(
            "alias_pool (644 members): unshared={unshared_mb} MiB | tier2_shared={t2_mb} MiB (-{} MiB) | \
             amd_3heap_safe={amd_mb} MiB (-{} MiB) | shared_pages matrix: nested={nested_ms:.2} ms -> flat={flat_ms:.2} ms ({:.2}x)",
            unshared_mb - t2_mb,
            unshared_mb - amd_mb,
            nested_ms / flat_ms
        );
    }

    #[test]
    fn split_placed_heaps_respect_cap_kinds_aliasing_minimum_growth_and_oversized() {
        use super::{PAGE, PackItem, default_heap_max_bytes, pack_items, parse_heap_max_bytes, placed_heap_bytes};
        const MIB: u64 = 1 << 20;

        assert_eq!(default_heap_max_bytes(false), 512 * MIB);
        assert_eq!(default_heap_max_bytes(true), 128 * MIB);
        for default in [512 * MIB, 128 * MIB] {
            assert_eq!(parse_heap_max_bytes(None, default), default);
            assert_eq!(parse_heap_max_bytes(Some("0"), default), 0);
            assert_eq!(parse_heap_max_bytes(Some("off"), default), 0);
            assert_eq!(parse_heap_max_bytes(Some("256"), default), 256 * MIB);
            assert_eq!(parse_heap_max_bytes(Some("bad"), default), default);
        }

        let item = |address, mb, heap| PackItem {
            address,
            bytes: mb * MIB,
            size: mb * MIB,
            alignment: PAGE as u64,
            heap,
            apart: false,
        };

        // 3 x 200 MiB non-overlapping items with 512 MiB cap -> 2 heaps (400 + 200 MiB).
        let items = [item(0, 200, 0), item(1, 200, 0), item(2, 200, 0)];
        let (_, heap_of, placed, kinds) = pack_items(&items, 1, 512 * MIB, |_, _| 0);
        assert_eq!(placed.len(), 2);
        assert_eq!(kinds, vec![0, 0]);
        assert_eq!(heap_of, vec![0, 0, 1]);

        // Zero disables splitting -> 1 heap of 600 MiB.
        let (_, _, placed_unsplit, _) = pack_items(&items, 1, 0, |_, _| 0);
        assert_eq!(placed_unsplit.len(), 1);

        // Tier-1 kind separation preserved.
        let mixed = [item(0, 128, 0), item(1, 128, 1), item(2, 128, 2)];
        let (_, _, placed_mixed, kinds_mixed) = pack_items(&mixed, 3, 512 * MIB, |_, _| 0);
        assert_eq!(placed_mixed.len(), 3);
        assert_eq!(kinds_mixed.len(), 3);
        assert!(kinds_mixed.contains(&0) && kinds_mixed.contains(&1) && kinds_mixed.contains(&2));

        // Zero-growth aliasing co-location keeps fully-shared member in the same heap even at cap.
        let alias = [item(0, 512, 0), item(1, 512, 0)];
        let (offs, h_alias, placed_alias, _) = pack_items(&alias, 1, 512 * MIB, |i, j| {
            if i == j { 0 } else { 512 * MIB }
        });
        assert_eq!(placed_alias.len(), 1);
        assert_eq!(h_alias, vec![0, 0]);
        assert_eq!(offs, vec![0, 0]);

        // Minimum-growth selection ([MED-B2]):
        // Item 0 (300 MiB) opens heap 0 (300 MiB); item 1 (250 MiB, disjoint from 0) exceeds 512 MiB
        // in heap 0 so it opens heap 1 (250 MiB). Item 2 (200 MiB) fits under 512 MiB in BOTH heaps:
        // - in heap 0 (disjoint): 300 -> 500 MiB (+200 MiB growth)
        // - in heap 1 (150 MiB overlap with item 1): 250 -> 300 MiB (+50 MiB growth)
        // Minimum-growth selection must place item 2 in heap 1 instead of latching heap 0.
        let min_growth = [item(0, 300, 0), item(1, 250, 0), item(2, 200, 0)];
        let (offs_mg, h_mg, placed_mg, _) = pack_items(&min_growth, 1, 512 * MIB, |i, j| {
            if (i == 1 && j == 2) || (i == 2 && j == 1) { 150 * MIB } else { 0 }
        });
        assert_eq!(h_mg, vec![0, 1, 1]);
        assert_eq!(offs_mg[2], 100 * MIB);
        assert_eq!(placed_heap_bytes(&min_growth, &placed_mg), 600 * MIB);

        // Oversized single member (> cap) still lands cleanly in its own heap.
        let huge = [item(0, 768, 0), item(1, 64, 0)];
        let (_, h_huge, placed_huge, _) = pack_items(&huge, 1, 512 * MIB, |_, _| 0);
        assert_eq!(placed_huge.len(), 2);
        assert_eq!(h_huge, vec![0, 1]);
    }
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    let members = state().as_ref().map_or(0, |s| s.members.len());
    tracing::debug!(
        "memory of the alias pool, shared on the host (on: {}): {members} title objects in it now; layouts made {}, the last \
         of {} members, {} MB with memory of its own each, {} MB in its heaps; host copies placed in a heap since the start: \
         {} textures, {} buffers; made with memory of their own: {} not in the layout (made after it), {} of another \
         description than laid out, {} whose placement the host refused (each expected 0); layouts put off because the \
         pages' table was busy {}, heaps refused {}",
        u8::from(crate::cardmem::share_pool()),
        c[LAID_OUT],
        LAST[0].load(Relaxed),
        LAST[1].load(Relaxed) >> 20,
        LAST[2].load(Relaxed) >> 20,
        c[PLACED_TEXTURES],
        c[PLACED_BUFFERS],
        c[LATE],
        c[UNLIKE],
        c[REFUSED],
        c[BUSY],
        c[NO_HEAP],
    );
}
