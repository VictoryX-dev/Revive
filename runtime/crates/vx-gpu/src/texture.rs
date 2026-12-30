//! Host copies of the title's textures beside the statements that fill
//! them (`crate::texevents`, `crate::mips`): what the host GPU writes into
//! them by a copy or resolve ([`host_written`]), the copy that brings a
//! view the title placed in another format up to date with the texture the
//! host writes in its memory ([`alias`]), and the detiling the statements
//! use ([`detile_into`]).
//!
//! A texture the title fills gets its bytes only at a statement of the
//! title's or a copy on the card; until the first, its host copy holds
//! zeros. Nothing reads title memory at a use. Diagnostics count a use of
//! such a texture that neither has reached ([`used`]).

use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

use crate::host::{HostList, host};
use crate::object::This;

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// The buffer a texture the host writes is copied through into the texture
/// of a view the title placed in its memory in another format
/// ([`alias`]): every level of every layer as each of the two formats lays
/// it out for a copy (the same bytes: the texels are as wide), the written
/// texture's layout first.
struct Through {
    buffer: ID3D12Resource,
    parts: Vec<(
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    )>,
}

/// The most levels times layers [`alias`] copies (a cube of nine levels).
const ALIAS_PARTS: u32 = 54;

// SAFETY: a device-local buffer only lists record copies with.
unsafe impl Send for Through {}
// SAFETY: as above.
unsafe impl Sync for Through {}

/// How [`alias`] copies into one placed view's texture, decided at its
/// first copy from a texture of the format written ([`planned`]).
struct Plan {
    /// The formats written and read (the host's) the plan was made for.
    formats: [i32; 2],
    /// Whether the two textures are alike but for the format.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    alike: bool,
    /// The buffer it goes through; `None`: one `CopyResource`, the two
    /// formats of one copy family ([`alias_direct`]).
    through: Option<Through>,
}

/// The copy plans of [`alias`], by the placed view's texture.
static THROUGH: Mutex<Option<crate::host::FastMap<usize, Arc<Plan>>>> = Mutex::new(None);

/// The plan kept for the placed view's texture `placed`, if it was made for
/// `formats` (written, read). A placed view's texture lives for the run,
/// but the title may release the written texture in its memory and make one
/// of another format there: the old plan's footprints (or its direct copy)
/// name the old format, and a copy by them is not a valid one.
fn planned(map: &crate::host::FastMap<usize, Arc<Plan>>, placed: usize, formats: [i32; 2]) -> Option<Arc<Plan>> {
    map.get(&placed).filter(|plan| plan.formats == formats).cloned()
}

/// `REVIVE_ALIAS_DIRECT=1` (default off): a placed view's texture alike
/// to the written one but for a format of the same copy family
/// ([`copy_family`]) is brought up to date by one `CopyResource`, not two
/// copies through a buffer. The same bits either way; it saves the buffer
/// and half the bytes moved. Off until the diagnostics count of alias
/// copies by format pair (`format views` line) shows such pairs and a
/// capture compare is done. After skuza-oss/vodka fb9c548
/// (GPL-3.0-or-later).
fn alias_direct() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on("REVIVE_ALIAS_DIRECT");
        if on {
            tracing::info!("alias copies: textures of one copy family copied directly (REVIVE_ALIAS_DIRECT=1)");
        }
        on
    })
}

/// The family of formats `CopyResource` copies between as the same bits
/// (one typeless format and its typed ones); `None` for a format left to the
/// copy through a buffer. Depth formats are left out: a copy between a
/// depth and a colour texture is not one the debug layer was seen to take
/// on this driver.
fn copy_family(format: DXGI_FORMAT) -> Option<u8> {
    use windows::Win32::Graphics::Dxgi::Common::*;
    const FAMILIES: &[&[DXGI_FORMAT]] = &[
        &[DXGI_FORMAT_R32G32B32A32_TYPELESS, DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_R32G32B32A32_UINT, DXGI_FORMAT_R32G32B32A32_SINT],
        &[DXGI_FORMAT_R32G32B32_TYPELESS, DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_R32G32B32_UINT, DXGI_FORMAT_R32G32B32_SINT],
        &[
            DXGI_FORMAT_R16G16B16A16_TYPELESS,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R16G16B16A16_UNORM,
            DXGI_FORMAT_R16G16B16A16_UINT,
            DXGI_FORMAT_R16G16B16A16_SNORM,
            DXGI_FORMAT_R16G16B16A16_SINT,
        ],
        &[DXGI_FORMAT_R32G32_TYPELESS, DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32G32_UINT, DXGI_FORMAT_R32G32_SINT],
        &[DXGI_FORMAT_R10G10B10A2_TYPELESS, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R10G10B10A2_UINT],
        &[
            DXGI_FORMAT_R8G8B8A8_TYPELESS,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            DXGI_FORMAT_R8G8B8A8_UINT,
            DXGI_FORMAT_R8G8B8A8_SNORM,
            DXGI_FORMAT_R8G8B8A8_SINT,
        ],
        &[
            DXGI_FORMAT_R16G16_TYPELESS,
            DXGI_FORMAT_R16G16_FLOAT,
            DXGI_FORMAT_R16G16_UNORM,
            DXGI_FORMAT_R16G16_UINT,
            DXGI_FORMAT_R16G16_SNORM,
            DXGI_FORMAT_R16G16_SINT,
        ],
        &[DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32_SINT],
        &[DXGI_FORMAT_R8G8_TYPELESS, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8G8_UINT, DXGI_FORMAT_R8G8_SNORM, DXGI_FORMAT_R8G8_SINT],
        &[
            DXGI_FORMAT_R16_TYPELESS,
            DXGI_FORMAT_R16_FLOAT,
            DXGI_FORMAT_R16_UNORM,
            DXGI_FORMAT_R16_UINT,
            DXGI_FORMAT_R16_SNORM,
            DXGI_FORMAT_R16_SINT,
        ],
        &[DXGI_FORMAT_R8_TYPELESS, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8_UINT, DXGI_FORMAT_R8_SNORM, DXGI_FORMAT_R8_SINT],
        &[DXGI_FORMAT_B8G8R8A8_TYPELESS, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB],
        &[DXGI_FORMAT_BC1_TYPELESS, DXGI_FORMAT_BC1_UNORM, DXGI_FORMAT_BC1_UNORM_SRGB],
        &[DXGI_FORMAT_BC2_TYPELESS, DXGI_FORMAT_BC2_UNORM, DXGI_FORMAT_BC2_UNORM_SRGB],
        &[DXGI_FORMAT_BC3_TYPELESS, DXGI_FORMAT_BC3_UNORM, DXGI_FORMAT_BC3_UNORM_SRGB],
        &[DXGI_FORMAT_BC4_TYPELESS, DXGI_FORMAT_BC4_UNORM, DXGI_FORMAT_BC4_SNORM],
        &[DXGI_FORMAT_BC5_TYPELESS, DXGI_FORMAT_BC5_UNORM, DXGI_FORMAT_BC5_SNORM],
        &[DXGI_FORMAT_BC6H_TYPELESS, DXGI_FORMAT_BC6H_UF16, DXGI_FORMAT_BC6H_SF16],
        &[DXGI_FORMAT_BC7_TYPELESS, DXGI_FORMAT_BC7_UNORM, DXGI_FORMAT_BC7_UNORM_SRGB],
    ];
    FAMILIES.iter().position(|f| f.contains(&format)).map(|i| i as u8)
}

/// Whether two textures are alike but for their format: dimension, size,
/// levels, layers, samples and layout.
fn alike_but_format(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    (a.Dimension, a.Width, a.Height, a.DepthOrArraySize, a.MipLevels, a.Layout)
        == (b.Dimension, b.Width, b.Height, b.DepthOrArraySize, b.MipLevels, b.Layout)
        && (a.SampleDesc.Count, a.SampleDesc.Quality) == (b.SampleDesc.Count, b.SampleDesc.Quality)
}

/// Whether `CopyResource` copies `a` into `b` as the same bits ([`copy_family`]).
fn copied_directly(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    alike_but_format(a, b) && copy_family(a.Format).is_some_and(|f| copy_family(b.Format) == Some(f))
}

/// Diagnostics: alias copies since the last report, by (format written,
/// format read, alike but for the format, of one copy family), the first 16
/// pairs.
#[cfg(feature = "diagnostics")]
static ALIAS_PAIRS: Mutex<Vec<((i32, i32, bool, bool), u64)>> = Mutex::new(Vec::new());

/// Diagnostics: an alias copy by `plan` ([`ALIAS_PAIRS`]).
#[cfg(feature = "diagnostics")]
fn alias_counted(plan: &Plan) {
    let [a, b] = plan.formats;
    let family = copy_family(DXGI_FORMAT(a)).is_some_and(|f| copy_family(DXGI_FORMAT(b)) == Some(f));
    let key = (a, b, plan.alike, family);
    let mut pairs = ALIAS_PAIRS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = pairs.iter_mut().find(|e| e.0 == key) {
        e.1 += 1;
    } else if pairs.len() < 16 {
        pairs.push((key, 1));
    }
}

/// Diagnostics, for the `format views` line: the alias copies per frame by
/// format pair since the last call, `written->read`, with `alike` when the
/// textures are alike but for the format and `family` when the formats are
/// of one copy family (what `REVIVE_ALIAS_DIRECT` copies directly).
#[cfg(feature = "diagnostics")]
pub(crate) fn alias_pairs(frames: f64) -> String {
    let pairs = std::mem::take(&mut *ALIAS_PAIRS.lock().unwrap_or_else(|e| e.into_inner()));
    if pairs.is_empty() {
        return "none".into();
    }
    let said: Vec<String> = pairs
        .iter()
        .map(|((a, b, alike, family), n)| {
            format!(
                "{a}->{b}{}{} {:.2}",
                if *alike { " alike" } else { "" },
                if *family { " family" } else { "" },
                *n as f64 / frames.max(1.0)
            )
        })
        .collect();
    said.join(", ")
}

/// Brackets `write`, the copies into a placed view's texture ([`alias`]),
/// with two texture barriers on it, recorded by `record`: shader reads
/// before the copy's write (even the list's first copy can follow a read of
/// the view in an earlier list of the same submission), and the write
/// before later shader reads in this list. The texture stays in the common
/// layout, all subresources. Ported from skuza-oss/vodka 613d1d9
/// (GPL-3.0-or-later), after recompdev/tequila 49973e7.
fn alias_writes(mut record: impl FnMut(D3D12_TEXTURE_BARRIER), write: impl FnOnce()) {
    let barrier = |sync: [D3D12_BARRIER_SYNC; 2], access: [D3D12_BARRIER_ACCESS; 2]| D3D12_TEXTURE_BARRIER {
        SyncBefore: sync[0],
        SyncAfter: sync[1],
        AccessBefore: access[0],
        AccessAfter: access[1],
        LayoutBefore: D3D12_BARRIER_LAYOUT_COMMON,
        LayoutAfter: D3D12_BARRIER_LAYOUT_COMMON,
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
        ..Default::default()
    };
    let (shading, copy) = (D3D12_BARRIER_SYNC_ALL_SHADING, D3D12_BARRIER_SYNC_COPY);
    let (read, dest) = (D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_COPY_DEST);
    record(barrier([shading, copy], [read, dest]));
    write();
    record(barrier([copy, shading], [dest, read]));
}

/// `REVIVE_ALIAS_COPY_BARRIERS` (default on; `0` leaves them out, as
/// before): [`alias_writes`] around the copies into a placed view's texture.
/// A switch only in case a driver's debug layer finds the texture in
/// another layout than common.
fn alias_copy_barriers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let off = matches!(
            vx_core::switch::word("REVIVE_ALIAS_COPY_BARRIERS", &["0", "1", "off", "on"]),
            Some("0" | "off")
        );
        if off {
            tracing::info!("alias copies: no barriers on the view's texture (REVIVE_ALIAS_COPY_BARRIERS=0)");
        }
        !off
    })
}

/// Brings `placed`, the texture of a view the title placed in the memory
/// of `source` in another format (`crate::resource::alias_of`), up to date
/// with what the host wrote to `source`: the texels of every level and
/// layer are copied as they are, through a buffer or directly. Recorded
/// the first time the list reads the view and again after a write to either
/// texture, even if a different view read the same source in the meantime.
/// False if the copy cannot be made: the view shows what `placed`'s own
/// host copy holds.
pub(crate) fn alias(list: &HostList, placed: This, source: This) -> bool {
    const COPY_DEST: u32 = 0x400;
    const COPY_SOURCE: u32 = 0x800;
    let (Some(placed_copy), Some(source_copy)) = (
        crate::resource::host_copy(placed),
        crate::resource::host_copy(source),
    ) else {
        return false;
    };
    if list.alias_current(&placed_copy, &source_copy) {
        return true;
    }
    let (to, from) = (&placed_copy.texture, &source_copy.texture);
    let Some(host) = host() else { return false };
    // SAFETY: live textures.
    let (of_from, of_to) = unsafe { (from.GetDesc(), to.GetDesc()) };
    let formats = [of_from.Format.0, of_to.Format.0];
    let plan = {
        let mut map = THROUGH.lock().unwrap_or_else(|e| e.into_inner());
        let map = map.get_or_insert_with(Default::default);
        match planned(map, placed as usize, formats) {
            Some(plan) => plan,
            None => 'made: {
                let alike = alike_but_format(&of_from, &of_to);
                if alias_direct() && copied_directly(&of_from, &of_to) {
                    tracing::debug!(
                        view = ?placed,
                        texture = ?source,
                        written_as = of_from.Format.0,
                        read_as = of_to.Format.0,
                        "alias copies: a view placed in the memory of a texture the host writes, in another format of \
                         its copy family, is read from that texture by one direct copy (REVIVE_ALIAS_DIRECT)"
                    );
                    let plan = Arc::new(Plan { formats, alike, through: None });
                    map.insert(placed as usize, plan.clone());
                    break 'made plan;
                }
                // Levels times layers (a volume's slices are one part).
                let count = |d: &D3D12_RESOURCE_DESC| {
                    let layers = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
                        1
                    } else {
                        u32::from(d.DepthOrArraySize)
                    };
                    u32::from(d.MipLevels) * layers
                };
                let parts = count(&of_from);
                if parts == 0 || parts > ALIAS_PARTS || parts != count(&of_to) {
                    return false;
                }
                let mut rows = [(); 2]
                    .map(|()| vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); parts as usize]);
                let mut bytes = [0u64; 2];
                // SAFETY: plain queries; the out pointers are ours and
                // hold `parts` layouts each.
                unsafe {
                    host.device.GetCopyableFootprints(
                        &of_from,
                        0,
                        parts,
                        0,
                        Some(rows[0].as_mut_ptr()),
                        None,
                        None,
                        Some(&mut bytes[0]),
                    );
                    host.device.GetCopyableFootprints(
                        &of_to,
                        0,
                        parts,
                        0,
                        Some(rows[1].as_mut_ptr()),
                        None,
                        None,
                        Some(&mut bytes[1]),
                    );
                }
                let footprints_match = rows[0].iter().zip(&rows[1]).all(|(a, b)| {
                    let (fa, fb) = (a.Footprint, b.Footprint);
                    a.Offset == b.Offset
                        && (fa.Width, fa.Height, fa.Depth, fa.RowPitch)
                            == (fb.Width, fb.Height, fb.Depth, fb.RowPitch)
                });
                if bytes[0] == 0 || bytes[0] != bytes[1] || !footprints_match {
                    return false;
                }
                let Some(buffer) = host.uav_buffer(crate::hostmem::Pool::Textures, bytes[0]) else {
                    return false;
                };
                crate::host::name(&buffer, || {
                    format!(
                        "alias copy {}x{} f{} to f{}",
                        of_from.Width, of_from.Height, of_from.Format.0, of_to.Format.0
                    )
                });
                tracing::debug!(
                    view = ?placed,
                    texture = ?source,
                    width = of_from.Width,
                    height = of_from.Height,
                    parts,
                    written_as = of_from.Format.0,
                    read_as = of_to.Format.0,
                    "alias copies: a view placed in the memory of a texture the host writes, in another format, is read from that texture by a copy on the host"
                );
                let [of_written, of_read] = rows;
                let through = Through { buffer, parts: of_written.into_iter().zip(of_read).collect() };
                let plan = Arc::new(Plan { formats, alike, through: Some(through) });
                map.insert(placed as usize, plan.clone());
                plan
            }
        }
    };
    let keep_srv = crate::barriers::keep_srv_layout();
    // Bracket `source` to `LAYOUT_COPY_SOURCE` around the read when
    // `REVIVE_KEEP_SRV_LAYOUT=1` preserves `LAYOUT_SHADER_RESOURCE`. A failed
    // bracket leaves the view stale so the next draw can retry.
    let Some((to_copy, back_from_copy, source_is_dsr)) =
        crate::barriers::bracket_in_list(list, &source_copy, crate::barriers::ACCESS_COPY_SOURCE)
    else {
        return false;
    };
    // The copy stands where the title reads the view: the source in
    // a layout shaders read it in, which holds a copy's read
    // (`crate::barriers`); the view's own texture is one the title does
    // not track, in the common layout, which holds the copy's write.
    const DEPTH_READ: u32 = 0x20;
    const SHADER_READ: u32 = 0x40 | 0x80;
    let state = if keep_srv && source_copy.rest().is_none() {
        if source_is_dsr { DEPTH_READ } else { SHADER_READ }
    } else {
        COPY_SOURCE
    };
    list.uses(source, &source_copy, state);
    list.uses(placed, &placed_copy, COPY_DEST);
    crate::formatviews::add(crate::formatviews::N::Copies, 1);
    #[cfg(feature = "diagnostics")]
    alias_counted(&plan);
    // The view's texture: the title does not track it, so nothing else
    // orders its reads around the copy (`REVIVE_ALIAS_COPY_BARRIERS=0`:
    // as before, the copy's write implicitly promoted).
    let record = |mut barrier: D3D12_TEXTURE_BARRIER| {
        // SAFETY: a borrowed pointer to the live destination, for the call;
        // the field never releases it.
        barrier.pResource = unsafe { std::mem::transmute_copy(to) };
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &barrier },
        };
        // SAFETY: an open list; the group and its barrier live for the call.
        unsafe { list.list7.Barrier(&[group]) };
    };
    let Some(through) = plan.through.as_ref() else {
        // One copy family (`REVIVE_ALIAS_DIRECT`): the same bits by one
        // copy, between the source's bracket as the staged copy has it.
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("direct alias copy of {source:?} into {placed:?}"));
        list.mark_work();
        crate::barriers::record_textures7(&list.list7, &to_copy);
        // SAFETY: an open list; live textures alike but for formats of one
        // copy family, the source in a layout a copy reads.
        let copy = || unsafe { list.list.CopyResource(to, from) };
        if alias_copy_barriers() {
            alias_writes(record, copy);
        } else {
            copy();
        }
        crate::barriers::record_textures7(&list.list7, &back_from_copy);
        list.alias_copied(&placed_copy, &source_copy);
        return true;
    };
    let part = |texture: &ID3D12Resource, index: usize| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index as u32,
        },
    };
    let rows = |row: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(&through.buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: *row,
        },
    };
    let (common, read, written) = (
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("alias copy of {source:?} into {placed:?}"));
    // The timing run's slowest programs: what this copy moves.
    #[cfg(feature = "diagnostics")]
    if crate::host::timing_run()
        && let Some(key) = crate::copystat::where_wanted("alias copy")
    {
        let side = |t: &ID3D12Resource| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!(
                "{}x{}x{} mips {} f{} {}",
                d.Width,
                d.Height,
                d.DepthOrArraySize,
                d.MipLevels,
                d.Format.0,
                crate::host::heap_kind(t)
            )
        };
        // SAFETY: a live buffer.
        let bytes = unsafe { through.buffer.GetDesc() }.Width;
        crate::copystat::where_note(
            key,
            format!(
                "from {source:?} ({}) through a buffer of {bytes:#x} bytes ({}) into {placed:?} ({}): two texture copies \
                 of {} parts",
                side(from),
                crate::host::heap_kind(&through.buffer),
                side(to),
                through.parts.len(),
            ),
        );
    }
    list.mark_work();
    // SAFETY: an open list and live resources; the buffer is as big as
    // the footprints and rests in the common state between copies.
    unsafe {
        crate::barriers::record_textures7(&list.list7, &to_copy);
        list.list
            .ResourceBarrier(&[crate::host::transition(&through.buffer, common, written)]);
        for (index, (of_written, _)) in through.parts.iter().enumerate() {
            list.list
                .CopyTextureRegion(&rows(of_written), 0, 0, 0, &part(from, index), None);
        }
        crate::barriers::record_textures7(&list.list7, &back_from_copy);
        list.list
            .ResourceBarrier(&[crate::host::transition(&through.buffer, written, read)]);
    }
    let copies = || {
        // SAFETY: an open list and live resources; the buffer is readable
        // and each footprint is that of the texture's subresource.
        unsafe {
            for (index, (_, of_read)) in through.parts.iter().enumerate() {
                list.list
                    .CopyTextureRegion(&part(to, index), 0, 0, 0, &rows(of_read), None);
            }
        }
    };
    if alias_copy_barriers() {
        alias_writes(record, copies);
    } else {
        copies();
    }
    // SAFETY: an open list; the buffer back to its resting state.
    unsafe {
        list.list
            .ResourceBarrier(&[crate::host::transition(&through.buffer, read, common)]);
    }
    list.keep(&through.buffer);
    list.alias_copied(&placed_copy, &source_copy);
    true
}

/// A host copy or resolve writes `resource`: its contents are on the host,
/// not in title memory, which stays as it was (a flag on the resource,
/// `crate::resource::host_wrote`).
pub(crate) fn host_written(resource: This) {
    let new = crate::resource::note_host_written(resource);
    // Diagnostics: where its title memory is, for placed views
    // the title reads that memory through ([`placed_in_host_written`]).
    if new && let Some((at, desc)) = crate::resource::texture_memory(resource) {
        // SAFETY: 56 bytes in the description's layout.
        let words = unsafe { std::ptr::from_ref(&desc).cast::<[u32; 14]>().read_unaligned() };
        let bytes = crate::resource::placed_bytes(&words).unwrap_or(0);
        if !at.is_null() && bytes > 0 {
            HOST_WRITTEN_AT
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(at as u64, (bytes, words[4], words[6], words[7], words[8], resource as usize));
        }
    }
}

/// The title memory of textures the host copied into, by address: bytes
/// and description words 4, 6, 7 and 8 (width, height, layers and levels,
/// format).
static HOST_WRITTEN_AT: Mutex<std::collections::BTreeMap<u64, (u64, u32, u32, u32, u32, usize)>> =
    Mutex::new(std::collections::BTreeMap::new());

/// A texture the title placed at `address` (description words `desc`) was
/// made: says so (the first 200) if it lies in the memory of a texture the host
/// copied into ([`host_written`]). Its own host copy is not where the copy
/// wrote: the copied texels are on the card in the other texture, and only
/// [`alias`] brings them to this view.
pub(crate) fn placed_in_host_written(address: u64, desc: &[u32; 14]) {
    let hit = {
        let map = HOST_WRITTEN_AT.lock().unwrap_or_else(|e| e.into_inner());
        map.range(..=address)
            .next_back()
            .filter(|(at, d)| address < **at + d.0)
            .map(|(at, d)| (*at, *d))
    };
    if let Some((at, (bytes, width, height, layers_levels, format, _))) = hit {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 200 {
            tracing::debug!(
                view_address = format_args!("{address:#x}"),
                view_offset = address - at,
                view_width = desc[4],
                view_height = desc[6],
                view_layers_levels = format_args!("{:#x}", desc[7]),
                view_format = desc[8],
                copied_address = format_args!("{at:#x}"),
                copied_bytes = bytes,
                copied_width = width,
                copied_height = height,
                copied_layers_levels = format_args!("{layers_levels:#x}"),
                copied_format = format,
                "placed textures: a view lies in the memory of a texture the host copied into: its own host copy holds none of what the copy wrote (the first 200)"
            );
        }
    }
}

/// Whether the host GPU wrote `resource` by a copy or resolve
/// ([`host_written`]): its host copy cannot be made again from title
/// memory. `resource` is a live resource.
pub(crate) fn host_wrote(resource: usize) -> bool {
    crate::resource::host_wrote(resource as This)
}

/// The title released a resource.
pub(crate) fn forget(resource: usize) {
    // Its memory may be given to other textures now (one run: most of the
    // lines of `placed_in_host_written` were views in memory a released
    // texture had held).
    HOST_WRITTEN_AT.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, d| d.5 != resource);
    let mut through = THROUGH.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(through) = through.as_mut() {
        through.remove(&resource);
    }
}

/// Diagnostics, since the last line and since the start: uses of a texture
/// the title fills whose host copy no statement fed and no list wrote
/// ([`used`]).
#[cfg(feature = "diagnostics")]
static UNFED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Diagnostics: a use of title texture `resource`, one the title fills
/// ([`title_written`]): a table's read, a copy's source, the upscaler's
/// input (not the making of a slot). A host copy the title's events feed is
/// counted by them (`crate::texevents::serves`, with its check); one no
/// statement fed and no list wrote holds zeros, and is counted here and
/// named once per description (the first 64): what it is, how it came to
/// be and whether the title's events reach it
/// (`crate::resource::describe_at`). A kind named here in the world is a
/// kind of texture with no statement.
#[cfg(feature = "diagnostics")]
pub(crate) fn used(resource: This) {
    if crate::texevents::serves(resource) || crate::resource::host_wrote(resource) {
        return;
    }
    for n in &UNFED {
        n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    let (width, height, slices, levels, format) = desc.brief();
    let shape = format!("{width}x{height}x{slices}, {levels} levels, format {format}");
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.len() >= 64 || seen.contains(&shape) {
            return;
        }
        seen.push(shape.clone());
    }
    tracing::debug!(
        frame = crate::frame::current(),
        address = format_args!("{:#x}", memory as usize),
        texture = %crate::resource::describe_at(memory as u64, Some(resource)),
        "a texture used before any statement of the title's or copy on the card reached it, of a description not \
         named yet: {shape}"
    );
}

/// Diagnostics: the line of [`used`], per frame since the last.
#[cfg(feature = "diagnostics")]
pub(crate) fn unfed_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "  textures used before any statement of the title's or copy on the card reached them (a table's read, a \
         copy's source, the upscaler's input; their host copies hold zeros) per frame: {:.2}, since the start {}",
        UNFED[0].swap(0, Relaxed) as f64 / frames,
        UNFED[1].load(Relaxed),
    );
}

/// Whether a host texture's contents are the title's to state (it fills
/// them itself): a texture the host GPU does not render to or write.
#[cfg(feature = "diagnostics")]
pub(crate) fn title_written(texture: &ID3D12Resource) -> bool {
    const TARGET_DEPTH_UNORDERED: i32 = 0x7;
    // SAFETY: a live resource.
    unsafe { texture.GetDesc() }.Flags.0 & TARGET_DEPTH_UNORDERED == 0
}

/// One subresource to detile into upload memory: the title's level and
/// array slice, and where its rows go (the footprint's offset is from
/// `data`) with their count.
pub(crate) struct Part {
    pub(crate) mip: u32,
    pub(crate) slice: u32,
    pub(crate) footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    pub(crate) rows: u32,
}

/// Detiles the subresources `parts` of a texture laid out as `layout` from
/// `tiled` (its memory from the start, at least as far as the levels named
/// reach) into upload memory at `data`. False if one could not be detiled
/// (said once).
pub(crate) fn detile_into(layout: &vx_formats::texture::Layout, tiled: &[u8], data: *mut u8, parts: &[Part]) -> bool {
    let _zone = vx_tracy::zone!("texture: detile");
    for p in parts {
        let f = p.footprint.Footprint;
        let pitch = f.RowPitch as usize;
        let len = pitch * p.rows as usize * f.Depth as usize;
        // SAFETY: the caller's upload memory holds every part's footprint.
        let linear = unsafe { std::slice::from_raw_parts_mut(data.add(p.footprint.Offset as usize), len) };
        if let Err(e) = layout.detile(tiled, p.mip, p.slice, linear, pitch, pitch * p.rows as usize) {
            once!(?e, mip = p.mip, slice = p.slice, desc = ?layout.desc, "texture of a title event not detiled");
            return false;
        }
    }
    true
}

/// Whether `[at, at + len)` is committed memory (streamed textures may be
/// unmapped until their pages arrive).
pub(crate) fn committed(at: *const u8, len: usize) -> bool {
    if len == 0 {
        return true;
    }
    let (there, of) = readable(at as usize, len, true);
    there == of
}

// The two questions above and below are not put to `VirtualQuery`, which
// answers with the length of the run of pages in the same state, found by
// walking the page tables to the run's end: 8.8 ms for one question in the
// title's 1.1 GB block (round 6). Asked three or more times for each of
// 3,000 textures a frame, the walks took 208-264 ms a frame, and
// the submitting thread's write-watch askings waited behind them (one run:
// 8-22 askings a frame of 6-21 ms each, 46-172 ms).

/// Of the kernel's pages that hold `[at, at + len)` (`len > 0`): how many
/// can be read, and how many there are; with `all`, it stops at the first
/// that cannot. One question to the kernel for up to 256 pages at once
/// (`QueryWorkingSetEx`: the state of each page asked about, no walk); a
/// page not in the working set may still be there (never touched, or
/// trimmed), and a one-byte read through the kernel says.
/// A page that is committed and may not be read counts as not there, which
/// is what the callers ask for: they read or write the memory next.
fn readable(at: usize, len: usize, all: bool) -> (usize, usize) {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    const KERNEL_PAGE: usize = 4096;
    let (first, last) = (at / KERNEL_PAGE, at.saturating_add(len - 1) / KERNEL_PAGE);
    let of = last - first + 1;
    let mut there = 0;
    // SAFETY: plain data.
    let mut info: [PSAPI_WORKING_SET_EX_INFORMATION; 256] = unsafe { std::mem::zeroed() };
    let mut page = first;
    while page <= last {
        let n = (last - page + 1).min(info.len());
        for (i, entry) in info[..n].iter_mut().enumerate() {
            entry.VirtualAddress = ((page + i) * KERNEL_PAGE) as *mut _;
        }
        // SAFETY: `n` entries of the size given; our own process.
        let asked = unsafe {
            K32QueryWorkingSetEx(
                GetCurrentProcess(),
                info.as_mut_ptr().cast(),
                (n * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
            )
        } != 0;
        for (i, entry) in info[..n].iter().enumerate() {
            // Bit 0 of the answer: the page is in the working set.
            // SAFETY: plain data the query filled in.
            let valid = asked && unsafe { entry.VirtualAttributes.Flags } & 1 != 0;
            let mut byte = [0u8];
            if valid || crate::host::read_into(((page + i) * KERNEL_PAGE) as *const u8, &mut byte) {
                there += 1;
            } else if all {
                return (there, of);
            }
        }
        page += n;
    }
    (there, of)
}

/// How many bytes of `[at, at + len)` are committed memory: all of a
/// texture that is there, some of one streaming in (its smaller mips lie
/// at the start of its memory, and their pages are mapped first), none of
/// one not there. With neither the first nor the last page committed the
/// answer is none without a look at the pages between (two queries).
#[cfg(feature = "diagnostics")]
pub(crate) fn mapped_bytes(at: *const u8, len: usize) -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if len == 0 {
        return 0;
    }
    let start = at as usize;
    let end = start.saturating_add(len);
    if !committed(at, 1) && !committed((end - 1) as *const u8, 1) {
        return 0;
    }
    // By 64 KiB block, one page asked of each: the title's memory is
    // mapped in blocks of that size (the console's page), and the
    // answer is a measure of how much of a texture has arrived, not a
    // promise that every byte can be read. By page, a texture half there
    // cost a failed kernel read for each of its missing pages at each
    // asking: 1,663 textures "uploaded in part", asked every frame, took
    // 90-160 ms a frame.
    const BLOCK: usize = 64 << 10;
    const KERNEL_PAGE: usize = 4096;
    let last_byte = start.saturating_add(len - 1);
    let (first, last) = (start / BLOCK, last_byte / BLOCK);
    // SAFETY: plain data.
    let mut info: [PSAPI_WORKING_SET_EX_INFORMATION; 256] = unsafe { std::mem::zeroed() };
    let mut there = 0u64;
    let mut block = first;
    while block <= last {
        let n = (last - block + 1).min(info.len());
        for (i, entry) in info[..n].iter_mut().enumerate() {
            let lo = ((block + i) * BLOCK).max(start);
            entry.VirtualAddress = (lo & !(KERNEL_PAGE - 1)) as *mut _;
        }
        // SAFETY: `n` entries of the size given; our own process.
        let asked = unsafe {
            K32QueryWorkingSetEx(
                GetCurrentProcess(),
                info.as_mut_ptr().cast(),
                (n * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
            )
        } != 0;
        for (i, entry) in info[..n].iter().enumerate() {
            let base = (block + i) * BLOCK;
            let lo = base.max(start);
            let hi = base.saturating_add(BLOCK).min(end);
            let probe = (lo & !(KERNEL_PAGE - 1)) as *const u8;
            // SAFETY: plain data the query filled in.
            let valid = asked && unsafe { entry.VirtualAttributes.Flags } & 1 != 0;
            let mut byte = [0u8];
            if valid || crate::host::read_into(probe, &mut byte) {
                there += (hi - lo) as u64;
            }
        }
        block += n;
    }
    there
}

#[cfg(test)]
mod alias_tests {
    use super::alias_writes;
    use windows::Win32::Graphics::Direct3D12::*;

    /// One barrier before the copies (shader reads, then the copy's write)
    /// and one after (the write, then shader reads), on every subresource,
    /// in the common layout, however many parts are copied. After
    /// skuza-oss/vodka 613d1d9 (GPL-3.0-or-later).
    #[test]
    fn alias_copies_are_bracketed_by_war_and_raw_barriers_in_common() {
        for parts in [1, 6] {
            let writes = std::cell::Cell::new(0);
            let mut seen = Vec::new();
            alias_writes(
                |b| {
                    assert_eq!([b.LayoutBefore, b.LayoutAfter], [D3D12_BARRIER_LAYOUT_COMMON; 2]);
                    assert_eq!(b.Subresources.IndexOrFirstMipLevel, u32::MAX);
                    assert_eq!(b.Flags, D3D12_TEXTURE_BARRIER_FLAG_NONE);
                    seen.push((writes.get(), b.SyncBefore, b.SyncAfter, b.AccessBefore, b.AccessAfter));
                },
                || writes.set(writes.get() + parts),
            );
            let (shading, copy) = (D3D12_BARRIER_SYNC_ALL_SHADING, D3D12_BARRIER_SYNC_COPY);
            let (read, dest) = (D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_COPY_DEST);
            assert_eq!(seen, [(0, shading, copy, read, dest), (parts, copy, shading, dest, read)]);
        }
    }

    /// A placed view's texture outlives the written texture in its memory:
    /// when one of another format (of the same texel width) takes its place,
    /// the plan made for the first is not used for the second.
    #[test]
    fn a_copy_plan_serves_only_the_formats_it_was_made_for() {
        use super::{Plan, planned};
        use std::sync::Arc;
        use windows::Win32::Graphics::Dxgi::Common::*;
        let view = DXGI_FORMAT_R9G9B9E5_SHAREDEXP.0;
        let (first, second) = (DXGI_FORMAT_R32_UINT.0, DXGI_FORMAT_R11G11B10_FLOAT.0);
        let plan = |written| Arc::new(Plan { formats: [written, view], alike: true, through: None });
        let mut map = crate::host::FastMap::default();
        let kept = plan(first);
        map.insert(1usize, kept.clone());
        assert!(planned(&map, 1, [first, view]).is_some_and(|p| Arc::ptr_eq(&p, &kept)));
        assert!(planned(&map, 1, [second, view]).is_none(), "the written texture was replaced");
        assert!(planned(&map, 1, [first, second]).is_none(), "another format read");
        assert!(planned(&map, 2, [first, view]).is_none(), "another view");
        // The plan made for the new texture takes the old one's place.
        map.insert(1, plan(second));
        assert!(planned(&map, 1, [second, view]).is_some());
        assert!(planned(&map, 1, [first, view]).is_none());
    }

    /// `REVIVE_ALIAS_DIRECT`: only textures alike but for formats of one
    /// copy family are copied directly; depth formats and other families
    /// (the title's R32_UINT written and R9G9B9E5 read) stay staged.
    #[test]
    fn direct_alias_copies_need_one_family_and_the_same_shape() {
        use super::{copied_directly, copy_family};
        use windows::Win32::Graphics::Dxgi::Common::*;
        let desc = |format| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 2560,
            Height: 1440,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let (unorm, srgb) = (desc(DXGI_FORMAT_R8G8B8A8_UNORM), desc(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB));
        assert!(copied_directly(&unorm, &srgb));
        assert!(copied_directly(&desc(DXGI_FORMAT_R32_UINT), &desc(DXGI_FORMAT_R32_FLOAT)));
        assert!(!copied_directly(&desc(DXGI_FORMAT_R32_UINT), &desc(DXGI_FORMAT_R9G9B9E5_SHAREDEXP)));
        assert!(!copied_directly(&unorm, &desc(DXGI_FORMAT_B8G8R8A8_UNORM)));
        assert!(!copied_directly(&desc(DXGI_FORMAT_D32_FLOAT), &desc(DXGI_FORMAT_R32_FLOAT)));
        assert!(!copied_directly(&desc(DXGI_FORMAT_D16_UNORM), &desc(DXGI_FORMAT_R16_UNORM)));
        assert_eq!(copy_family(DXGI_FORMAT_D32_FLOAT), None);
        // Another shape: not one copy.
        assert!(!copied_directly(&unorm, &D3D12_RESOURCE_DESC { MipLevels: 2, ..srgb }));
        assert!(!copied_directly(&unorm, &D3D12_RESOURCE_DESC { Height: 720, ..srgb }));
    }
}
