//! Fixtures for texture levels the card writes (a copy or a resolve into a
//! title texture) against uploads of the same texture from title memory.
//! Generated resources only: title memory of our own filled with one byte
//! (`TITLE`, `TITLE2` once written again), and the card's write of another
//! (`CARD`). Every subresource of the host copy is read back and judged
//! whole.
//!
//! - The submission-order race: a list records an upload of a texture, a
//!   second list then records a copy into it, and the second is submitted
//!   first. The first list's prelude runs after the copy and must not put
//!   title memory over what the copy wrote. Through our recording of the
//!   copy and through the title's own `CopyResource`, `CopyTextureRegion`
//!   and `ResolveSubresource` of `crate::list`.
//! - Mixed ownership: the card writes some subresources; what the others
//!   get depends on `VICTORY_CARD_LEVELS` (`1`: nothing more from title
//!   memory; `2`: title memory; `3`: title memory for the levels a later
//!   view showed, a texture grown on the card, and nothing for a bake
//!   target). Also over 64 subresources (an array).
//! - An upload on the copy queue ahead of the lists that has not run when
//!   the copy is recorded (`VICTORY_UPLOAD_AHEAD=1`).
//! - A host copy the card wrote is not replaced by one of more levels.
//!
//! Run each in a process of its own on the card (`--include-ignored --exact`):
//! they share the runtime's tables. With `VICTORY_CARD_LEVELS=0` (the whole
//! texture marked at the record, as before) the race fixtures fail.

use anyhow::{Context, Result, ensure};
use windows::Win32::Graphics::Direct3D12::*;
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

use crate::host::{Host, HostList, host};
use crate::object::This;

/// Every byte of the title's memory of the texture.
const TITLE: u8 = 0x5a;
/// Every byte of the title's memory of the texture once written again.
const TITLE2: u8 = 0x3c;
/// Every byte the card's copy writes.
const CARD: u8 = 0xc3;
const COPY_DEST: u32 = 0x400;
const COPY_SOURCE: u32 = 0x800;

/// Title memory of our own, released with the fixture.
struct Backing(*mut u8);

impl Drop for Backing {
    fn drop(&mut self) {
        // SAFETY: allocated by `VirtualAlloc` below.
        unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
    }
}

const TEXTURE2D: u32 = 3;
const RGBA8: u32 = 28;

/// The description words of a 2D RGBA8 texture.
fn desc(side: u32, layers: u32, levels: u32) -> [u32; 14] {
    [TEXTURE2D, 0, 0, 0, side, 0, side, levels << 16 | layers, RGBA8, 1, 0, 0, 0, 0]
}

/// A title texture of description `desc` placed in memory of ours filled
/// with `fill` (no host copy made yet), and the memory's bytes.
fn placed(desc: &[u32; 14], fill: u8) -> Result<(This, Backing, usize)> {
    adapter();
    let bytes = usize::try_from(crate::resource::placed_bytes(desc).context("size of the title texture")?)?;
    // SAFETY: a private committed allocation, released by `Backing`.
    let at = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
    ensure!(!at.is_null(), "title memory for the fixture");
    let backing = Backing(at);
    // SAFETY: `bytes` bytes of ours.
    unsafe { at.write_bytes(fill, bytes) };
    let this = crate::resource::texture_at(at as u64, desc).context("the title texture")?;
    Ok((this, backing, bytes))
}

/// The title writes its memory of a texture again, every byte `fill`.
fn rewrite(backing: &Backing, bytes: usize, fill: u8) {
    // SAFETY: `bytes` bytes of ours.
    unsafe { backing.0.write_bytes(fill, bytes) };
}

/// A 2D RGBA8 title texture of `levels` levels and `layers` layers placed in
/// memory of ours filled with [`TITLE`], and its host copy made.
fn title_texture(side: u32, layers: u32, levels: u32) -> Result<(This, Backing)> {
    let (this, backing, _) = placed(&desc(side, layers, levels), TITLE)?;
    let copy = crate::resource::host_copy(this).context("its host copy")?;
    // SAFETY: a live texture.
    let d = unsafe { copy.texture.GetDesc() };
    ensure!(
        copy.base == 0 && u32::from(d.MipLevels) == levels && u32::from(d.DepthOrArraySize) == layers,
        "a host copy of every level and layer: {d:?}"
    );
    Ok((this, backing))
}

/// Says once which adapter the host device is on.
fn adapter() {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        let Some(gpu) = host() else { return };
        // SAFETY: plain queries.
        let desc = unsafe {
            CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter1>(gpu.device.GetAdapterLuid()))
                .and_then(|a| a.GetDesc1())
        };
        if let Ok(d) = desc {
            let name = String::from_utf16_lossy(&d.Description);
            eprintln!("FIXTURE adapter {:?}: vendor {:#x}, device {:#x}", name.trim_end_matches('\0'), d.VendorId, d.DeviceId);
        }
    });
}

/// The host copy's subresources (of its only plane) and their footprints.
fn footprints(gpu: &Host, texture: &ID3D12Resource) -> (Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>, Vec<u32>, u64) {
    // SAFETY: a live texture.
    let d = unsafe { texture.GetDesc() };
    let count = u32::from(d.MipLevels) * u32::from(d.DepthOrArraySize);
    let mut feet = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
    let mut rows = vec![0u32; count as usize];
    let mut total = 0;
    // SAFETY: outputs for `count` subresources.
    unsafe { gpu.device.GetCopyableFootprints(&d, 0, count, 0, Some(feet.as_mut_ptr()), Some(rows.as_mut_ptr()), None, Some(&mut total)) };
    (feet, rows, total)
}

/// Records into `list` the card's write of [`CARD`] into `subs` of the host
/// copy of `this` (from an upload buffer the list keeps).
fn write_on_card(gpu: &Host, list: &HostList, this: This, subs: &[u32]) -> Result<()> {
    let to = crate::resource::host_resource(this).context("host copy")?;
    let (feet, _, total) = footprints(gpu, to);
    let (buffer, data) = gpu.upload_buffer(total).context("the card's bytes")?;
    // SAFETY: `total` mapped bytes.
    unsafe { data.write_bytes(CARD, total as usize) };
    list.keep(&buffer);
    for &sub in subs {
        let location_to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(to) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(&buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: feet[sub as usize] },
        };
        // SAFETY: an open list with the texture in the copy destination state.
        unsafe { list.list.CopyTextureRegion(&location_to, 0, 0, 0, &from, None) };
    }
    Ok(())
}

/// A `CopyResource` into `this` as `crate::list` records one: its
/// bookkeeping, then the copy (here every subresource from our bytes).
fn copy_resource(gpu: &Host, list: &HostList, this: This) -> Result<()> {
    let to = crate::resource::host_resource(this).context("host copy")?;
    crate::texture::card_writes(list, this, to, None);
    crate::texture::card_copied(list, this, None);
    crate::list::ensure_state(list, this, COPY_DEST);
    let (feet, _, _) = footprints(gpu, to);
    write_on_card(gpu, list, this, &(0..feet.len() as u32).collect::<Vec<_>>())
}

/// A `CopyTextureRegion` into subresource `sub` of `this` as `crate::list`
/// records one (default `VICTORY_COPY_OVER_TITLE`): the first copy into a
/// texture no list used writes zeros first, or uploads the title's bytes
/// first if it was used or staged; then the bookkeeping, then the copy.
fn copy_region(gpu: &Host, list: &HostList, this: This, sub: u32) -> Result<()> {
    let to = crate::resource::host_resource(this).context("host copy")?;
    if crate::texture::title_written(to) && !crate::texture::host_wrote(this as usize) {
        if !list.used(this as usize) && !crate::texture::is_staged(this) {
            crate::list::ensure_state(list, this, COPY_DEST);
            let _ = list.first_use(this as usize);
            crate::texture::zeros(list, gpu, to);
        } else {
            crate::texture::upload(list, this, to);
        }
        if list.used(this as usize) {
            crate::list::ensure_state(list, this, COPY_SOURCE);
        }
    }
    crate::texture::card_writes(list, this, to, Some(sub));
    crate::texture::card_copied(list, this, Some(sub));
    crate::list::ensure_state(list, this, COPY_DEST);
    write_on_card(gpu, list, this, &[sub])
}

/// A list of ours as the title has it (`crate::list`), released with the
/// fixture.
struct TitleList {
    list: This,
    allocator: This,
}

impl TitleList {
    fn new() -> Self {
        let (list, allocator) = crate::list::test_list();
        Self { list, allocator }
    }

    /// Its host list.
    fn host(&self) -> Result<&HostList> {
        crate::list::host_list(self.list).context("the title list's host list")
    }
}

impl Drop for TitleList {
    fn drop(&mut self) {
        crate::list::entry::release(self.list);
        crate::list::entry::release(self.allocator);
    }
}

/// The bytes of every subresource of `this`'s host copy, read back: for
/// each, whether every byte of its rows is [`TITLE`] (`T`), [`TITLE2`]
/// (`N`), [`CARD`] (`C`), or none of them (`?`).
fn read_back(gpu: &Host, this: This) -> Result<Vec<char>> {
    let list = gpu.new_list()?;
    let texture = crate::resource::host_resource(this).context("host copy")?;
    let (feet, rows, total) = footprints(gpu, texture);
    let buffer = gpu.read_back_buffer(total).context("read-back buffer")?;
    list.keep(&buffer);
    crate::list::ensure_state(&list, this, COPY_SOURCE);
    for (sub, foot) in feet.iter().enumerate() {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(&buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *foot },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub as u32 },
        };
        // SAFETY: an open list with the texture in the copy source state.
        unsafe { list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
    list.close();
    gpu.execute(&[&list]);
    let mut data = std::ptr::null_mut();
    // SAFETY: the submission has run; the buffer holds `total` bytes.
    unsafe { buffer.Map(0, None, Some(&mut data)) }?;
    // SAFETY: as above.
    let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), total as usize) };
    let judged = feet
        .iter()
        .zip(&rows)
        .map(|(foot, &rows)| {
            let f = foot.Footprint;
            let row = (f.Width * 4) as usize;
            let all = |b: u8| {
                (0..rows as usize * f.Depth as usize).all(|r| {
                    let at = foot.Offset as usize + r * f.RowPitch as usize;
                    bytes[at..at + row].iter().all(|&x| x == b)
                })
            };
            if all(CARD) {
                'C'
            } else if all(TITLE) {
                'T'
            } else if all(TITLE2) {
                'N'
            } else {
                '?'
            }
        })
        .collect();
    // SAFETY: mapped above.
    unsafe { buffer.Unmap(0, None) };
    Ok(judged)
}

fn shown(judged: &[char]) -> String {
    judged.iter().collect()
}

/// The race: list A records an upload of the texture (its first: the host
/// copy has never had the title's bytes), list B then records a
/// `CopyResource` into it. B is submitted first, A after it (`together`:
/// both in one submission, B's list first). A's upload is recorded on A's
/// prelude, which runs after B's copy: every subresource must hold the
/// card's bytes.
fn race(together: bool) -> Result<()> {
    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD unset");
    let gpu = host().context("D3D12 host unavailable")?;
    let (this, _backing) = title_texture(64, 1, 4)?;
    let a = gpu.new_list()?;
    crate::texture::upload(&a, this, crate::resource::host_resource(this).context("host copy")?);
    ensure!(crate::texture::is_staged(this), "A recorded an upload");
    let b = gpu.new_list()?;
    copy_resource(gpu, &b, this)?;
    a.close();
    b.close();
    if together {
        gpu.execute(&[&b, &a]);
    } else {
        gpu.execute(&[&b]);
        gpu.execute(&[&a]);
    }
    let judged = read_back(gpu, this)?;
    eprintln!("RACE together={together}: subresources (C card, T title, ? neither): {}", shown(&judged));
    ensure!(
        judged.iter().all(|&c| c == 'C'),
        "an upload recorded before the card's copy and submitted after it put title memory over the copy: {}",
        shown(&judged)
    );
    Ok(())
}

#[test]
#[ignore = "GPU fixture: a process of its own"]
fn an_upload_submitted_after_a_card_copy_keeps_the_copy() -> Result<()> {
    race(false)
}

#[test]
#[ignore = "GPU fixture: a process of its own"]
fn an_upload_after_a_card_copy_in_one_submission_keeps_the_copy() -> Result<()> {
    race(true)
}

/// Mixed ownership: list B copies into `copied` subresources of a texture
/// (`CopyTextureRegion`, the first of them writing zeros under it as
/// `crate::list` does), and is submitted. List A, recorded and submitted
/// after it, samples the texture: the copied subresources hold the card's
/// bytes; every other one the title's with `VICTORY_CARD_LEVELS=2`, and the
/// zeros (none of the title's bytes) otherwise.
fn mixed(side: u32, layers: u32, levels: u32, copied: &[u32]) -> Result<()> {
    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD unset");
    let gpu = host().context("D3D12 host unavailable")?;
    let (this, _backing) = title_texture(side, layers, levels)?;
    let b = gpu.new_list()?;
    for &sub in copied {
        copy_region(gpu, &b, this, sub)?;
    }
    b.close();
    gpu.execute(&[&b]);
    let a = gpu.new_list()?;
    crate::texture::upload(&a, this, crate::resource::host_resource(this).context("host copy")?);
    a.close();
    gpu.execute(&[&a]);
    let judged = read_back(gpu, this)?;
    // `2`: the others from title memory; `1` and `0`: none (the zeros the
    // first copy wrote under itself stay).
    let mode = crate::texture::levels::mode();
    let other = if mode == 2 { 'T' } else { '?' };
    let wanted: Vec<char> = (0..levels * layers).map(|s| if copied.contains(&s) { 'C' } else { other }).collect();
    eprintln!(
        "MIXED {side}x{side} layers={layers} levels={levels} VICTORY_CARD_LEVELS mode {mode}: got {} wanted {}",
        shown(&judged),
        shown(&wanted)
    );
    ensure!(judged == wanted, "copied subresources the card's, the others the title's: got {}, wanted {}", shown(&judged), shown(&wanted));
    Ok(())
}

#[test]
#[ignore = "GPU fixture: a process of its own"]
fn card_copied_levels_and_title_levels_in_one_texture() -> Result<()> {
    // The small levels copied on the card, the large ones from memory.
    mixed(64, 1, 4, &[2, 3])
}

#[test]
#[ignore = "GPU fixture: a process of its own"]
fn card_copied_subresources_of_an_array_past_64() -> Result<()> {
    // 9 layers of 8 levels: 72 subresources. Layer 8 copied whole
    // (subresources 64-71), and level 5 of layer 0.
    mixed(128, 9, 8, &[5, 64, 65, 66, 67, 68, 69, 70, 71])
}

/// The counts of uploads of textures the card wrote in part now: at their
/// submission ([`crate::texture::levels::PARTLY`]: left out with no view,
/// left out although a view showed the levels, brought up without one),
/// when asked for while recorded ([`crate::texture::levels::ASKED`]: with
/// no view, with one), and records of views begun again by the title's card
/// write ([`crate::resource::SHOWN_RESTARTED`]: widened, not widened).
fn partly() -> [u64; 7] {
    use std::sync::atomic::Ordering::Relaxed;
    let [a, b, c] = crate::texture::levels::PARTLY.each_ref().map(|n| n.load(Relaxed));
    let [d, e] = crate::texture::levels::ASKED.each_ref().map(|n| n.load(Relaxed));
    let [f, g] = crate::resource::SHOWN_RESTARTED.each_ref().map(|n| n.load(Relaxed));
    [a, b, c, d, e, f, g]
}

/// [`partly`] since `before`.
fn partly_since(before: [u64; 7]) -> [u64; 7] {
    let now = partly();
    std::array::from_fn(|i| now[i] - before[i])
}

/// The words of a 2D shader resource view of an RGBA8 texture of `levels`
/// levels from level `first` to its last.
fn srv_words(levels: u32, first: u32) -> [u32; 10] {
    const TEXTURE2D_VIEW: u32 = 4;
    const MAPPING: u32 = 0x1688;
    [RGBA8, TEXTURE2D_VIEW, MAPPING, 0, first, levels - first, 0, 0, 0, 0]
}

/// The title writes a view of its texture `this` (`levels` levels) from
/// level `first` to its last, through the device method
/// (`descriptor::create_srv`, where the levels a title's view shows are
/// noted), into a descriptor heap of its own.
fn title_view(this: This, levels: u32, first: u32) -> Result<()> {
    let heap = crate::descriptor::TestHeap::new(1).context("a descriptor heap")?;
    crate::descriptor::create_srv(std::ptr::null(), this, &srv_words(levels, first), heap.handle(0).context("its slot")?);
    Ok(())
}

/// The view of the memory at `backing` placed with the description `words`
/// (device method 0x230), from level `first`, as the runtime resolves it
/// when a draw reads a slot that holds it (`descriptor::host::placed_texture`,
/// `draw::readable`): no title write.
fn resolved_by_a_draw(backing: &Backing, words: &[u32; 14], first: u32) -> Result<()> {
    let address = backing.0 as u64;
    let mut view = [0u32; 16];
    view[..10].copy_from_slice(&srv_words(words[7] >> 16, first));
    (view[10], view[11]) = (address as u32, (address >> 32) as u32);
    let made = crate::descriptor::host::placed_texture(&crate::descriptor::View::Placed(false, *words, view));
    ensure!(made.is_some(), "the placed view of level {first} did not resolve");
    Ok(())
}

/// A texture the title grows on the card, placed at `backing` (title memory
/// zeros, its host copy of every level made): levels 2 and 3 copied in on
/// the card, a view from level 2 and a list that samples it; then the large
/// levels streamed into title memory ([`TITLE2`]), the view written again
/// from level 0 (the reload) and a list that samples it.
fn grow(gpu: &Host, this: This, backing: &Backing, bytes: usize, words: &[u32; 14]) -> Result<()> {
    let b = gpu.new_list()?;
    for sub in [2, 3] {
        copy_region(gpu, &b, this, sub)?;
    }
    b.close();
    gpu.execute(&[&b]);
    title_view(this, words[7] >> 16, 2)?;
    // (The runtime's own want of every level, as `texture::alias` makes, is
    // no view of the title's.)
    crate::resource::want_level(this, 0);
    ensure!(crate::texture::levels::widened(this as usize).is_none(), "the runtime's own want counted as the title's view");
    let a = gpu.new_list()?;
    crate::texture::upload_from(&a, this, 2);
    a.close();
    gpu.execute(&[&a]);
    rewrite(backing, bytes, TITLE2);
    title_view(this, words[7] >> 16, 0)?;
    let a = gpu.new_list()?;
    crate::texture::upload_from(&a, this, 0);
    a.close();
    gpu.execute(&[&a]);
    Ok(())
}

/// A texture the title grows on the card ([`grow`], the shoreline's C2).
/// `1` (and `0`): the large levels keep the zeros the first copy wrote
/// under itself; `3` and `2`: the streamed bytes.
#[test]
#[ignore = "GPU fixture: a process of its own"]
fn a_texture_grown_on_the_card_gets_its_streamed_levels() -> Result<()> {
    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD unset");
    let gpu = host().context("D3D12 host unavailable")?;
    let words = desc(64, 1, 4);
    let (this, backing, bytes) = placed(&words, 0)?;
    let copy = crate::resource::host_copy(this).context("its host copy")?;
    ensure!(copy.base == 0, "a host copy of every level (base {})", copy.base);
    let before = partly();
    grow(gpu, this, &backing, bytes, &words)?;
    let judged = read_back(gpu, this)?;
    let counted = partly_since(before);
    let mode = crate::texture::levels::mode();
    let wanted = if matches!(mode, 2 | 3) { "NNCC" } else { "??CC" };
    eprintln!(
        "GROWN VICTORY_CARD_LEVELS mode {mode}: got {} wanted {wanted}; at the submission left out (no view, a view) and brought up without one, asked for and left out (no view, a view), restarted: {counted:?}",
        shown(&judged)
    );
    ensure!(shown(&judged) == wanted, "got {}, wanted {wanted}", shown(&judged));
    if mode == 1 && crate::texture::levels::notes_views() {
        ensure!(counted[1] + counted[4] >= 1, "the levels the reload showed not counted as left out although shown");
    }
    if mode == 3 {
        ensure!(counted[1] == 0 && counted[4] == 0, "something left out that the reload showed");
    }
    Ok(())
}

/// The reuse of the review of 63b9282 (M2): a texture grown on the card
/// ([`grow`]) and then, at the same place and description (the runtime's one
/// texture for both), a bake target whose title memory is another
/// texture's ([`TITLE`]): copied into at level 0, viewed whole and then from
/// level 1. The grown texture's views are no evidence for it: `3` brings
/// nothing from title memory (level 1 keeps what it held), `2` the foreign
/// bytes.
#[test]
#[ignore = "GPU fixture: a process of its own"]
fn a_bake_target_where_a_grown_texture_was_keeps_out_title_memory() -> Result<()> {
    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD unset");
    let gpu = host().context("D3D12 host unavailable")?;
    let words = desc(64, 1, 4);
    let (this, backing, bytes) = placed(&words, 0)?;
    crate::resource::host_copy(this).context("its host copy")?;
    grow(gpu, this, &backing, bytes, &words)?;
    let grown = shown(&read_back(gpu, this)?);
    // The bake target now holds the place.
    rewrite(&backing, bytes, TITLE);
    let before = partly();
    let b = gpu.new_list()?;
    copy_region(gpu, &b, this, 0)?;
    b.close();
    gpu.execute(&[&b]);
    title_view(this, 4, 0)?;
    title_view(this, 4, 1)?;
    let a = gpu.new_list()?;
    crate::texture::upload_from(&a, this, 0);
    a.close();
    gpu.execute(&[&a]);
    let judged = read_back(gpu, this)?;
    let counted = partly_since(before);
    let mode = crate::texture::levels::mode();
    let wanted = match mode {
        2 => "CTCC",
        3 => "CNCC",
        _ => "C?CC",
    };
    eprintln!(
        "REUSED VICTORY_CARD_LEVELS mode {mode}: grown {grown}, then the bake target: got {} wanted {wanted}; counts since the bake {counted:?}",
        shown(&judged)
    );
    ensure!(shown(&judged) == wanted, "got {}, wanted {wanted}", shown(&judged));
    if crate::texture::levels::notes_views() {
        ensure!(counted[5] == 1, "the widened record of views not begun again by the bake's copy");
    }
    Ok(())
}

/// A texture that lived at a place narrow only (levels 2 and 3 copied in on
/// the card, viewed from level 2), then the same texture streamed back into
/// the same place, the same resource (the shoreline's reload): its small
/// levels copied in again, its narrow view written, the large levels
/// streamed into title memory ([`TITLE2`]), its view written again from
/// level 0, a list that samples it. `copy_first`: the copy recorded before
/// the narrow view (the evidence holds: `3` brings the streamed bytes up),
/// else after it (the copy begins the record again and the narrow view is
/// lost: `3` leaves the large levels out, as `1`). Either way the copy
/// begins once again a record that had not widened.
fn reload(copy_first: bool) -> Result<()> {
    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD unset");
    let gpu = host().context("D3D12 host unavailable")?;
    let words = desc(64, 1, 4);
    let (this, backing, bytes) = placed(&words, 0)?;
    crate::resource::host_copy(this).context("its host copy")?;
    let copy_small = || -> Result<()> {
        let b = gpu.new_list()?;
        for sub in [2, 3] {
            copy_region(gpu, &b, this, sub)?;
        }
        b.close();
        gpu.execute(&[&b]);
        Ok(())
    };
    // Its first life: narrow only.
    copy_small()?;
    title_view(this, 4, 2)?;
    let before = partly();
    // The reload.
    if copy_first {
        copy_small()?;
        title_view(this, 4, 2)?;
    } else {
        title_view(this, 4, 2)?;
        copy_small()?;
    }
    rewrite(&backing, bytes, TITLE2);
    title_view(this, 4, 0)?;
    let a = gpu.new_list()?;
    crate::texture::upload_from(&a, this, 0);
    a.close();
    gpu.execute(&[&a]);
    let judged = read_back(gpu, this)?;
    let counted = partly_since(before);
    let mode = crate::texture::levels::mode();
    let wanted = match mode {
        2 => "NNCC",
        3 if copy_first => "NNCC",
        _ => "??CC",
    };
    eprintln!(
        "RELOAD {} VICTORY_CARD_LEVELS mode {mode}: got {} wanted {wanted}; counts since the reload {counted:?}",
        if copy_first { "copy, narrow view, wide view" } else { "narrow view, copy, wide view" },
        shown(&judged)
    );
    ensure!(shown(&judged) == wanted, "got {}, wanted {wanted}", shown(&judged));
    if crate::texture::levels::notes_views() {
        ensure!(counted[5] == 0 && counted[6] == 1, "begun again: widened {}, narrow {} (wanted 0 and 1)", counted[5], counted[6]);
    }
    Ok(())
}

/// [`reload`], the copy recorded before the narrow view.
#[test]
#[ignore = "GPU fixture: a process of its own"]
fn a_texture_reloaded_copy_first_gets_its_streamed_levels() -> Result<()> {
    reload(true)
}

/// [`reload`], the narrow view written before the copy.
#[test]
#[ignore = "GPU fixture: a process of its own"]
fn a_texture_reloaded_view_first_loses_its_evidence() -> Result<()> {
    reload(false)
}

/// The re-review of f12c0dd (N2 and N1): a texture viewed narrow only at a
/// place (levels 2 and 3 copied in, a view from level 2, never grown), then
/// a bake target in the same resource whose title memory is another
/// texture's ([`TITLE`]): copied into at level 0; then the old narrow
/// view, still in a slot, resolved again by a draw (placed, through
/// `descriptor::host::placed_texture`); then the bake target's views, whole
/// and from level 1. Nothing widens: `3` brings nothing from title memory,
/// `2` the foreign bytes.
#[test]
#[ignore = "GPU fixture: a process of its own"]
fn a_bake_target_where_a_narrow_texture_was_keeps_out_title_memory() -> Result<()> {
    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD unset");
    let gpu = host().context("D3D12 host unavailable")?;
    let words = desc(64, 1, 4);
    let (this, backing, bytes) = placed(&words, 0)?;
    crate::resource::host_copy(this).context("its host copy")?;
    let b = gpu.new_list()?;
    for sub in [2, 3] {
        copy_region(gpu, &b, this, sub)?;
    }
    b.close();
    gpu.execute(&[&b]);
    title_view(this, 4, 2)?;
    // The bake target now holds the place.
    rewrite(&backing, bytes, TITLE);
    let before = partly();
    let b = gpu.new_list()?;
    copy_region(gpu, &b, this, 0)?;
    b.close();
    gpu.execute(&[&b]);
    resolved_by_a_draw(&backing, &words, 2)?;
    title_view(this, 4, 0)?;
    title_view(this, 4, 1)?;
    let widened = crate::texture::levels::widened(this as usize);
    let a = gpu.new_list()?;
    crate::texture::upload_from(&a, this, 0);
    a.close();
    gpu.execute(&[&a]);
    let judged = read_back(gpu, this)?;
    let counted = partly_since(before);
    let mode = crate::texture::levels::mode();
    let wanted = if mode == 2 { "CTCC" } else { "C?CC" };
    eprintln!(
        "NARROW VICTORY_CARD_LEVELS mode {mode}: got {} wanted {wanted}; widened after the bake's views {widened:?}; counts since the bake {counted:?}",
        shown(&judged)
    );
    ensure!(shown(&judged) == wanted, "got {}, wanted {wanted}", shown(&judged));
    ensure!(widened.is_none(), "the bake target's levels counted as shown: {widened:?}");
    if crate::texture::levels::notes_views() {
        ensure!(counted[6] == 1, "the narrow record not begun again by the bake's copy");
    }
    Ok(())
}

/// The recorded bad case (`crate::list` `copy_texture_region`: the bake
/// atlas over a face, the specks on a forehead): the title copies into
/// level 0 of a texture whose title memory under the other levels is
/// another texture's ([`TITLE`]) and is never written for this one; it is
/// then viewed whole, and again from level 1, and sampled. `1` and `3`: the
/// other levels left out (the zeros the copy wrote under itself); `2`: the
/// foreign bytes.
#[test]
#[ignore = "GPU fixture: a process of its own"]
fn a_bake_target_keeps_out_what_title_memory_holds_under_it() -> Result<()> {
    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD unset");
    let gpu = host().context("D3D12 host unavailable")?;
    // (Its title memory is kept until the end.)
    let (this, _backing) = title_texture(64, 1, 4)?;
    let before = partly();
    let b = gpu.new_list()?;
    copy_region(gpu, &b, this, 0)?;
    b.close();
    gpu.execute(&[&b]);
    title_view(this, 4, 0)?;
    title_view(this, 4, 1)?;
    let a = gpu.new_list()?;
    crate::texture::upload_from(&a, this, 0);
    a.close();
    gpu.execute(&[&a]);
    let judged = read_back(gpu, this)?;
    let counted = partly_since(before);
    let mode = crate::texture::levels::mode();
    let wanted = if mode == 2 { "CTTT" } else { "C???" };
    eprintln!(
        "BAKED VICTORY_CARD_LEVELS mode {mode}: got {} wanted {wanted}; counts {counted:?}",
        shown(&judged)
    );
    ensure!(shown(&judged) == wanted, "got {}, wanted {wanted}", shown(&judged));
    match mode {
        1 | 3 => ensure!(counted[0] + counted[3] >= 1 && counted[1] + counted[4] == 0, "not counted as left out with no view"),
        2 => ensure!(counted[2] >= 1, "not counted as brought up without a view"),
        _ => {}
    }
    Ok(())
}

/// The review of 63b9282 (M1): an upload recorded for a title texture that
/// the card then writes and the title releases before the upload's list is
/// submitted. At the submission
/// nothing reads the texture through the pointer the upload names: the
/// record of its views is read only for a texture whose card record is
/// found, under that record's lock, and the release took it out first.
#[test]
#[ignore = "GPU fixture: a process of its own"]
fn an_upload_of_a_texture_released_before_its_submission_reads_nothing_of_it() -> Result<()> {
    use windows::core::Interface;

    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD unset");
    let gpu = host().context("D3D12 host unavailable")?;
    adapter();
    // A committed texture: one the title can release.
    let d = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 64,
        Height: 64,
        DepthOrArraySize: 1,
        MipLevels: 4,
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
    let iid = ID3D12Resource::IID;
    let iid = crate::object::guid(iid.data1, iid.data2, iid.data3, iid.data4);
    let mut this = std::ptr::null();
    let hr = crate::resource::create_committed(
        std::ptr::null(),
        (&raw const props).cast(),
        0,
        (&raw const d).cast(),
        0,
        std::ptr::null(),
        &iid,
        &mut this,
    );
    ensure!(hr == 0 && !this.is_null(), "a committed title texture: {hr:#x}");
    crate::resource::host_copy(this).context("its host copy")?;
    // The upload recorded first (nothing wrote the texture yet), then a
    // copy into it on the card submitted before the upload's list (so that
    // it has a card record), then the title's release, then the submission.
    let a = gpu.new_list()?;
    crate::texture::upload_from(&a, this, 0);
    a.close();
    let staged = crate::texture::is_staged(this);
    let b = gpu.new_list()?;
    copy_region(gpu, &b, this, 3)?;
    b.close();
    gpu.execute(&[&b]);
    // The title's release, its last reference.
    let left = crate::object::slot::<extern "system" fn(This) -> u32>(this, 0x10)(this);
    let released = left == 0 && !crate::texture::is_staged(this);
    let reads = crate::resource::shown_reads();
    gpu.execute(&[&a]);
    let reads = crate::resource::shown_reads() - reads;
    let mode = crate::texture::levels::mode();
    eprintln!(
        "RELEASED VICTORY_CARD_LEVELS mode {mode}: staged at the record {staged}; released (references left {left}) {released}; reads of its record of views at the submission {reads}"
    );
    ensure!(released, "the texture was not released before the submission: the case was not made");
    ensure!(reads == 0, "the submission read the released texture's record of views {reads} times");
    Ok(())
}

/// The cost where a title's view is written, by hand (`--ignored
/// --nocapture`, a process of its own, in each `VICTORY_CARD_LEVELS` mode):
/// views of 256 textures with host copies, from level 0, 1, 2 and 3 in
/// turn, written into 1024 slots of a descriptor heap through
/// `descriptor::create_srv` now (which notes the levels shown,
/// `resource::note_shown_if_live` where `texture::levels::notes_views`)
/// and as it wrote them at 64fb69a (the record alone, the same signature),
/// in rounds in turn of the same views and slots, with a second series of
/// the old method for the spread from run to run. Nanoseconds a view, the
/// median, fastest and slowest of 9 rounds each. (The runtime's resolving of views,
/// `descriptor::host::placed_texture`, is 64fb69a's again.)
#[test]
#[ignore = "timing on the card's host; run by hand with --nocapture"]
fn views_written_per_second() -> Result<()> {
    const TEXTURES: usize = 256;
    const SLOTS: u32 = 1024;
    const VIEWS: usize = 1 << 20;
    host().context("D3D12 host unavailable")?;
    let words = desc(64, 1, 4);
    let mut kept = Vec::new();
    let mut textures = Vec::new();
    for _ in 0..TEXTURES {
        let (this, backing, _) = placed(&words, TITLE)?;
        crate::resource::host_copy(this).context("its host copy")?;
        kept.push(backing);
        textures.push(this);
    }
    let views: Vec<(This, [u32; 10])> =
        textures.iter().flat_map(|&this| (0..4).map(move |first| (this, srv_words(4, first)))).collect();
    let heap = crate::descriptor::TestHeap::new(SLOTS).context("a descriptor heap")?;
    let slots: Vec<u64> = (0..SLOTS).map(|i| heap.handle(i).context("a slot")).collect::<Result<_>>()?;
    // (The same views and slots through the method as it is now, and as it
    // was at 64fb69a, `create_srv_as_before`, the same signature.)
    let time = |method: extern "system" fn(This, This, *const [u32; 10], u64)| {
        let start = std::time::Instant::now();
        for i in 0..VIEWS {
            let (this, desc) = &views[i % views.len()];
            method(std::ptr::null(), *this, desc, slots[i % slots.len()]);
        }
        start.elapsed()
    };
    let (now, before): (extern "system" fn(This, This, *const [u32; 10], u64), extern "system" fn(This, This, *const [u32; 10], u64)) =
        (crate::descriptor::create_srv, crate::descriptor::create_srv_as_before);
    // (A round of each first, unmeasured.)
    time(now);
    time(before);
    // Rounds in turn: now, as before, and as before again (the spread from
    // run to run of one and the same code).
    const ROUNDS: usize = 9;
    let (mut a, mut b, mut c) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..ROUNDS {
        a.push(time(now));
        b.push(time(before));
        c.push(time(before));
    }
    let ns = |d: &std::time::Duration| d.as_nanos() as f64 / VIEWS as f64;
    let spread = |mut v: Vec<std::time::Duration>| {
        v.sort();
        (ns(&v[ROUNDS / 2]), ns(&v[0]), ns(&v[ROUNDS - 1]))
    };
    let ((am, al, ah), (bm, bl, bh), (cm, cl, ch)) = (spread(a), spread(b), spread(c));
    eprintln!(
        "VIEWS VICTORY_CARD_LEVELS mode {} (notes views {}): ns a view written, median (fastest, slowest) of {ROUNDS} rounds: now {am:.2} ({al:.2}, {ah:.2}); as at 64fb69a {bm:.2} ({bl:.2}, {bh:.2}), again {cm:.2} ({cl:.2}, {ch:.2}); now against 64fb69a {:+.1} %, 64fb69a against itself {:+.1} %; views a second now {:.2} M, as at 64fb69a {:.2} M",
        crate::texture::levels::mode(),
        crate::texture::levels::notes_views(),
        (am / bm - 1.0) * 100.0,
        (cm / bm - 1.0) * 100.0,
        1e3 / am,
        1e3 / bm,
    );
    drop(heap);
    drop(kept);
    Ok(())
}

/// How the race of [`race`] is recorded through the title's own methods
/// (`crate::list`): which one writes the texture on the card.
#[derive(Clone, Copy, Debug)]
enum Entry {
    /// `CopyResource` from a texture whose title memory holds [`CARD`].
    Resource,
    /// `CopyTextureRegion` of subresource 2 from such a texture, by index;
    /// the title writes its memory of the destination again before list A
    /// is submitted.
    Region,
    /// `ResolveSubresource` from a 4-sample render target.
    Resolve,
}

/// The race through the title's methods: list A (ours) records an upload of
/// the texture; the title's list B then copies or resolves into it with
/// `entry`; B is submitted, then A.
fn race_through(entry: Entry) -> Result<()> {
    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD unset");
    let gpu = host().context("D3D12 host unavailable")?;
    let levels = if matches!(entry, Entry::Resolve) { 1 } else { 4 };
    let (this, backing, bytes) = placed(&desc(64, 1, levels), TITLE)?;
    crate::resource::host_copy(this).context("its host copy")?;
    let a = gpu.new_list()?;
    crate::texture::upload(&a, this, crate::resource::host_resource(this).context("host copy")?);
    ensure!(crate::texture::is_staged(this), "A recorded an upload");
    let title = TitleList::new();
    let b = title.host()?;
    let _source = match entry {
        Entry::Resource | Entry::Region => {
            let (source, backing, _) = placed(&desc(64, 1, 4), CARD)?;
            crate::resource::host_copy(source).context("the source's host copy")?;
            if matches!(entry, Entry::Resource) {
                crate::list::entry::copy_resource(title.list, this, source);
            } else {
                crate::list::entry::copy_subresource(title.list, this, 2, source, 2);
            }
            backing
        }
        Entry::Resolve => {
            const RENDER_TARGET: u32 = 1;
            let mut words = desc(64, 1, 1);
            words[9] = 4;
            words[12] = RENDER_TARGET;
            let (source, backing, _) = placed(&words, TITLE).context("a 4-sample render target")?;
            let made = crate::resource::host_copy(source).context("the render target's host copy")?;
            // SAFETY: a live texture.
            let samples = unsafe { made.texture.GetDesc() }.SampleDesc.Count;
            ensure!(samples == 4, "a host render target of 4 samples, not {samples}");
            crate::list::entry::resolve(title.list, this, 0, source, 0, RGBA8);
            backing
        }
    };
    b.close();
    a.close();
    gpu.execute(&[b]);
    if matches!(entry, Entry::Region) {
        rewrite(&backing, bytes, TITLE2);
    }
    gpu.execute(&[&a]);
    let judged = read_back(gpu, this)?;
    let mode = crate::texture::levels::mode();
    let wanted: &[&str] = match entry {
        Entry::Resource => &["CCCC"],
        // `2`: the others the title's new bytes; `1`: none of them.
        Entry::Region if mode == 2 => &["NNCN"],
        Entry::Region => &["TTCT"],
        // What the 4 samples held, resolved: anything but the title's.
        Entry::Resolve => &["C", "?", "N"],
    };
    eprintln!(
        "ENTRY {entry:?} VICTORY_CARD_LEVELS mode {mode}: subresources (C card, T title, N title written again, ? neither): {}",
        shown(&judged)
    );
    ensure!(
        wanted.contains(&shown(&judged).as_str()),
        "{entry:?}: an upload recorded before the card's write and submitted after it: got {}, wanted one of {wanted:?}",
        shown(&judged)
    );
    Ok(())
}

#[test]
#[ignore = "GPU fixture: a process of its own"]
fn a_titles_copy_resource_keeps_its_copy_from_an_earlier_upload() -> Result<()> {
    race_through(Entry::Resource)
}

#[test]
#[ignore = "GPU fixture: a process of its own"]
fn a_titles_copy_region_keeps_its_subresource_from_an_earlier_upload() -> Result<()> {
    race_through(Entry::Region)
}

#[test]
#[ignore = "GPU fixture: a process of its own"]
fn a_titles_resolve_keeps_its_result_from_an_earlier_upload() -> Result<()> {
    race_through(Entry::Resolve)
}

/// An upload of the texture on the copy queue ahead of the lists is taken
/// (not run yet) when list B records a copy into it; B is submitted, then
/// the upload goes its way. It must not land over the copy, and the copy's
/// recording must not wait for it (before: up to a second, then the upload
/// landed all the same). Run with `VICTORY_UPLOAD_AHEAD=1`.
#[test]
#[ignore = "GPU fixture: a process of its own, VICTORY_UPLOAD_AHEAD=1"]
fn a_copy_over_an_upload_ahead_not_yet_run_keeps_the_copy() -> Result<()> {
    use crate::texture::ahead;
    ensure!(ahead::on(), "run with VICTORY_UPLOAD_AHEAD=1");
    let gpu = host().context("D3D12 host unavailable")?;
    let (this, _backing) = title_texture(64, 1, 4)?;
    let copy = crate::resource::made_copy(this).context("its host copy")?;
    ensure!(crate::pool::fresh(&copy.texture), "a fresh host copy, which the copy queue takes");
    let Some(ahead::Taken::New(job)) = ahead::take(this, 0, u64::MAX) else {
        anyhow::bail!("the copy queue did not take the upload");
    };
    let (told, heard) = std::sync::mpsc::channel();
    job.then(move |result| told.send(result).unwrap_or(()));
    let b = gpu.new_list()?;
    let recording = std::time::Instant::now();
    copy_resource(gpu, &b, this)?;
    let recorded = recording.elapsed();
    b.close();
    gpu.execute(&[&b]);
    ahead::send(&job);
    let result = heard.recv_timeout(std::time::Duration::from_secs(20)).context("the upload ahead finished")?;
    let judged = read_back(gpu, this)?;
    eprintln!(
        "AHEAD VICTORY_CARD_LEVELS mode {}: the copy recorded in {:.3} ms; the upload ahead {result:?}; subresources: {}",
        crate::texture::levels::mode(),
        recorded.as_secs_f64() * 1e3,
        shown(&judged)
    );
    ensure!(judged.iter().all(|&c| c == 'C'), "the upload ahead landed over the copy: {}", shown(&judged));
    ensure!(recorded < std::time::Duration::from_millis(100), "the copy's recording waited {recorded:?}");
    Ok(())
}

/// An upload ahead a worker has taken (and given its fence value) but not
/// recorded yet when a copy into the texture is recorded and submitted: the
/// copy's queue waits for the upload's fence on the card, so the copy lands
/// after it. The worker is held for 300 ms past the submission; without the
/// wait the copy ran meanwhile and the upload landed over it.
#[test]
#[ignore = "GPU fixture: a process of its own, VICTORY_UPLOAD_AHEAD=1"]
fn a_copy_over_an_upload_ahead_a_worker_has_taken_waits_for_it_on_the_card() -> Result<()> {
    use crate::texture::ahead;
    ensure!(ahead::on(), "run with VICTORY_UPLOAD_AHEAD=1");
    let gpu = host().context("D3D12 host unavailable")?;
    let (this, _backing) = title_texture(64, 1, 4)?;
    let copy = crate::resource::made_copy(this).context("its host copy")?;
    ensure!(crate::pool::fresh(&copy.texture), "a fresh host copy, which the copy queue takes");
    let Some(ahead::Taken::New(job)) = ahead::take(this, 0, u64::MAX) else {
        anyhow::bail!("the copy queue did not take the upload");
    };
    let (told, heard) = std::sync::mpsc::channel();
    job.then(move |result| told.send(result).unwrap_or(()));
    ahead::hold(true);
    ahead::send(&job);
    let asked = std::time::Instant::now();
    while !ahead::taken(&job) {
        if asked.elapsed() > std::time::Duration::from_secs(5) {
            ahead::hold(false);
            anyhow::bail!("no worker took the upload");
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let b = gpu.new_list()?;
    let recording = std::time::Instant::now();
    copy_resource(gpu, &b, this)?;
    let recorded = recording.elapsed();
    b.close();
    let letting_go = std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(300));
        crate::texture::ahead::hold(false);
    });
    let submitting = std::time::Instant::now();
    gpu.execute(&[&b]);
    let submitted = submitting.elapsed();
    letting_go.join().map_err(|_| anyhow::anyhow!("the releasing thread panicked"))?;
    let result = heard.recv_timeout(std::time::Duration::from_secs(20)).context("the upload ahead finished")?;
    let judged = read_back(gpu, this)?;
    eprintln!(
        "AHEAD TAKEN VICTORY_CARD_LEVELS mode {}: the copy recorded in {:.3} ms, submitted in {:.3} ms; the upload ahead {result:?}; subresources: {}",
        crate::texture::levels::mode(),
        recorded.as_secs_f64() * 1e3,
        submitted.as_secs_f64() * 1e3,
        shown(&judged)
    );
    ensure!(judged.iter().all(|&c| c == 'C'), "the upload ahead landed over the copy: {}", shown(&judged));
    ensure!(recorded < std::time::Duration::from_millis(100), "the copy's recording waited {recorded:?}");
    Ok(())
}

/// A host copy made from fewer levels for want of room, which the card then
/// writes: the growth sweep takes it off its list without charging its
/// growth (it is never made anew from more levels, [`want_level`]), where
/// it charged it and remade its slots every sweep, and stayed listed.
///
/// [`want_level`]: crate::resource::want_level
#[test]
#[ignore = "GPU fixture: a process of its own"]
fn a_capped_copy_the_card_wrote_leaves_the_growth_list() -> Result<()> {
    use std::sync::atomic::Ordering::Relaxed;
    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD unset");
    ensure!(crate::resource::held_only(), "run with the held levels on (the default)");
    let gpu = host().context("D3D12 host unavailable")?;
    let (this, _backing, _) = placed(&desc(256, 1, 9), TITLE)?;
    crate::resource::want_level(this, 3);
    let before = crate::resource::host_copy(this).context("its host copy")?;
    ensure!(before.base > 0, "a host copy from a later level (base {})", before.base);
    let b = gpu.new_list()?;
    copy_resource(gpu, &b, this)?;
    b.close();
    gpu.execute(&[&b]);
    crate::resource::mark_capped(this, 0);
    let taken_off = crate::resource::CARD_KEPT[1].load(Relaxed);
    const BUDGET: u64 = 1 << 30;
    // (The fixture hands the copy to each sweep itself; the growth list
    // would not hand it again once taken off, so it is counted after the
    // first.)
    let mut charged = vec![BUDGET - crate::resource::grow_listed(vec![this as usize], BUDGET, false)];
    let listed = crate::resource::capped_listed(this);
    let taken_off = crate::resource::CARD_KEPT[1].load(Relaxed) - taken_off;
    charged.push(BUDGET - crate::resource::grow_listed(vec![this as usize], BUDGET, false));
    let kept = crate::resource::made_copy(this).is_some_and(|after| std::sync::Arc::ptr_eq(&after, &before));
    eprintln!(
        "CAPPED VICTORY_CARD_LEVELS mode {}: base {}; two sweeps charged {charged:?} bytes; still listed {listed}; taken off for the card {taken_off}; copy kept {kept}",
        crate::texture::levels::mode(),
        before.base
    );
    if crate::texture::levels::on() {
        ensure!(charged == [0, 0] && !listed && taken_off == 1, "the card-written copy still takes the growth budget");
    } else {
        ensure!(charged.iter().all(|&c| c > 0) && listed, "VICTORY_CARD_LEVELS=0: listed and charged, as before");
    }
    Ok(())
}

/// A host copy made from level 3 on (a view showed no more), which the card
/// then writes whole: a later view of level 0 does not replace it with one
/// of more levels made from title memory, which would lose the card's bytes
/// and shift the subresources `crate::texture::levels` keeps.
#[test]
#[ignore = "GPU fixture: a process of its own"]
fn a_card_written_host_copy_is_not_replaced_by_one_of_more_levels() -> Result<()> {
    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD unset");
    ensure!(crate::resource::held_only(), "run with the held levels on (the default)");
    let gpu = host().context("D3D12 host unavailable")?;
    let (this, _backing, _) = placed(&desc(256, 1, 9), TITLE)?;
    crate::resource::want_level(this, 3);
    let before = crate::resource::host_copy(this).context("its host copy")?;
    ensure!(before.base > 0, "a host copy from a later level (base {})", before.base);
    let b = gpu.new_list()?;
    copy_resource(gpu, &b, this)?;
    b.close();
    gpu.execute(&[&b]);
    crate::resource::want_level(this, 0);
    let after = crate::resource::made_copy(this);
    let kept = after.as_ref().is_some_and(|after| std::sync::Arc::ptr_eq(after, &before));
    let judged = read_back(gpu, this)?;
    eprintln!(
        "REPLACED VICTORY_CARD_LEVELS mode {}: base {} kept {kept}; subresources of the copy now: {}",
        crate::texture::levels::mode(),
        before.base,
        shown(&judged)
    );
    ensure!(kept, "the card-written host copy was replaced");
    ensure!(judged.iter().all(|&c| c == 'C'), "the card's bytes: {}", shown(&judged));
    Ok(())
}

/// What card-written textures cost in staging buffers and title memory read
/// (printed, for `VICTORY_CARD_LEVELS` 0, 1 and 2), on a generated load:
///
/// - 32 textures of 128x128, 4 levels, each copied into at levels 2 and 3
///   and sampled in the same list (the first frame), then sampled again in
///   3 submissions with their title memory written before each;
/// - 32 more sampled in a list before a copy into them is recorded in
///   another, submitted first (the race): what the sampling list's
///   refreshes read.
#[test]
#[ignore = "GPU fixture: a process of its own"]
#[cfg(feature = "diagnostics")]
fn card_written_textures_staging_and_title_reads() -> Result<()> {
    use std::sync::atomic::Ordering::Relaxed;
    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD unset");
    let gpu = host().context("D3D12 host unavailable")?;
    const N: usize = 32;
    let read = || crate::host::PREPARING[3].load(Relaxed);
    let staged = || crate::texture::memory();
    let mut textures = Vec::new();
    for _ in 0..N {
        let (this, backing, bytes) = placed(&desc(128, 1, 4), TITLE)?;
        crate::resource::host_copy(this).context("its host copy")?;
        textures.push((this, backing, bytes));
    }
    let (s0, r0) = (staged(), read());
    let first = gpu.new_list()?;
    for (this, ..) in &textures {
        copy_region(gpu, &first, *this, 2)?;
        copy_region(gpu, &first, *this, 3)?;
        crate::texture::upload(&first, *this, crate::resource::host_resource(*this).context("host copy")?);
    }
    first.close();
    gpu.execute(&[&first]);
    let (s1, r1) = (staged(), read());
    for round in 0..3 {
        let fill = if round % 2 == 0 { TITLE2 } else { TITLE };
        textures.iter().for_each(|(_, backing, bytes)| rewrite(backing, *bytes, fill));
        let later = gpu.new_list()?;
        for (this, ..) in &textures {
            crate::texture::upload(&later, *this, crate::resource::host_resource(*this).context("host copy")?);
        }
        later.close();
        gpu.execute(&[&later]);
    }
    let (s2, r2) = (staged(), read());
    let mut raced = Vec::new();
    for _ in 0..N {
        let (this, backing, _) = placed(&desc(128, 1, 4), TITLE)?;
        crate::resource::host_copy(this).context("its host copy")?;
        raced.push((this, backing));
    }
    let a = gpu.new_list()?;
    let b = gpu.new_list()?;
    for (this, _) in &raced {
        crate::texture::upload(&a, *this, crate::resource::host_resource(*this).context("host copy")?);
        copy_resource(gpu, &b, *this)?;
    }
    a.close();
    b.close();
    gpu.execute(&[&b]);
    let r3 = read();
    gpu.execute(&[&a]);
    let (s4, r4) = (staged(), read());
    let mib = |b: u64| b as f64 / f64::from(1 << 20);
    eprintln!(
        "LOAD VICTORY_CARD_LEVELS mode {}: staging buffers alive {} -> {} after the first frame ({:.2} MiB) -> {} after 3 more ({:.2} MiB) -> {} after the race ({:.2} MiB); \
         title memory read by texture refreshes: first frame {:.2} MiB, 3 more {:.2} MiB, the race's sampling list {:.2} MiB",
        crate::texture::levels::mode(),
        s0[0],
        s1[0],
        mib(s1[1]),
        s2[0],
        mib(s2[1]),
        s4[0],
        mib(s4[1]),
        mib(r1 - r0),
        mib(r2 - r1),
        mib(r4 - r3),
    );
    Ok(())
}
