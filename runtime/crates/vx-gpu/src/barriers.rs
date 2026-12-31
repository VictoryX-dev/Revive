//! The title's barrier groups and the layer's own waits on host lists.
//!
//! The title records its orderings as barrier groups only (`BarrierX`,
//! `crate::list` `barrier_groups`): PC `D3D12_BARRIER_GROUP`s of buffer and
//! texture barriers, the values PC sync, access and layout constants.
//! Each call goes to the host as one `Barrier` call: its buffer
//! entries as global barriers, one per entry with its four values
//! unchanged (those that order nothing on the host, SyncBefore or
//! SyncAfter NONE, are dropped), and its texture entries as texture
//! barriers on the host textures ([`Read::texture`]). A buffer barrier's
//! resource has no host counterpart: a title buffer's bytes are served by
//! whichever host buffer holds their address (its host copy,
//! `crate::shadow`; the graphics heap's one buffer, `crate::heapfeed`; a
//! piece's buffer, `crate::pieces`), so no one host
//! resource stands for it. The layer's own waits become global barriers
//! that name what follows them ([`Wait`]).
//!
//! # Textures
//!
//! A title texture's host texture is in the layout the title's records
//! state, subresource by subresource, at every point of the order in which
//! the lists are submitted. The title makes that true by itself: it creates
//! the texture with its initial layout (the host texture is made in it,
//! `crate::resource` `hosted`, at its first use or at the first barrier
//! that names it, so that none is recorded without it), records a barrier
//! wherever a use needs another layout, and states a list's first use of a
//! texture in a list of its own that it submits ahead.
//! The layer changes no title texture's
//! layout for a use that mirrors a title command (a draw's targets, a
//! table's views, a copy, a clear, a resolve): the title recorded the
//! layout each needs. A host texture named by enhanced barriers is named by
//! no legacy `ResourceBarrier` (the specification allows the two on one
//! texture only through the common state): a legacy transition of the
//! title's is recorded as the texture barrier it stands for
//! ([`title_transition`]), its other legacy barriers of a texture name no
//! resource (`crate::list` `host_barrier`). The layer's own textures (a
//! depth texture's twins, an object at a loaded handle,
//! `crate::resource::HostTexture::rest`) keep legacy states, and an entry
//! of the title's that names one is not passed.
//!
//! An entry is translated by itself, so the layout before one entry is the
//! layout after the entry before it without the layer keeping any
//! ([`side`]):
//! - SHADER_RESOURCE becomes GENERIC_READ, and an access SHADER_RESOURCE
//!   in a read layout also has COPY_SOURCE, its sync COPY: a texture the
//!   title's shaders read is one the layer's copies read too (frame
//!   generation's copies of the upscaler's inputs, a cast view's copy, the
//!   diagnostics pass recorder), with no barrier of the layer's. A list
//!   cannot bracket such a read unless this list itself transitioned every
//!   subresource: otherwise it does not know the layout a texture has at its
//!   start. Under opt-in `REVIVE_KEEP_SRV_LAYOUT=1`, `SHADER_RESOURCE` is
//!   preserved and in-list copies (including the pass recorder) bracket only
//!   when the layout is known from the list's own entries, skipping/refusing
//!   the copy otherwise; any other unbracketed layer reader is not covered.
//! - Layout 31, the back buffer handed to the display (state 22), becomes
//!   the common layout with any access: the layer reads the frame from it
//!   there (`crate::host` `present`).
//! - UNORDERED_ACCESS on a depth texture becomes the common layout with
//!   any access. The host gives a depth texture no unordered access: the
//!   shaders write its colour twin (`crate::resource::Twin`), and the
//!   common layout holds the reads and writes of the copies between the
//!   two, which stand at these entries: behind one that enters the layout
//!   the depth texture is copied to the twin, ahead of one that leaves it
//!   the twin to the depth texture ([`Read::twins`]). The entry's sync
//!   and access are also passed as a global barrier, which orders the
//!   twin's writes and reads: the texture barrier does not name the twin.
//! - Everything else, the subresource range and the flags, is the title's.
//!
//! What the layer records of its own on a title texture outside these: at
//! a submission, ahead of or behind its lists (uploads, the copy back of
//! written textures, the capture, the present), bracketed from and to the
//! layout each subresource has there ([`bracket`]), which each list's
//! entries are applied to when the list is submitted
//! (`crate::host::HostList::layouts_submitted`).
//!
//! An indirect record is ordered before its fetch by the title's barriers
//! alone, passed through, wherever they stand on the one host queue, and by
//! its waits for memory values, which need no barrier: the write a queue
//! waits for ends its `ExecuteCommandLists` call
//! (`crate::host::Host::send_groups`), the waiter's list is sent after it,
//! and D3D12 finishes and flushes a call's work at its completion
//! (DirectX-Specs `D3D12EnhancedBarriers.md`). The layer also orders the
//! clamp's scratch ([`Wait::ClampAfter`]) and the distant windows' visibility
//! and indirect arguments ([`Wait::WindowVisibility`], [`Wait::WindowMask`]).
//!
//! With diagnostics each call and each wait of the layer's own is a line of
//! the frame dump's ops file, and the diagnostics report counts them.

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_GROUP, D3D12_BARRIER_GROUP_0, D3D12_BARRIER_TYPE_BUFFER, D3D12_BARRIER_TYPE_GLOBAL,
    D3D12_BARRIER_TYPE_TEXTURE, D3D12_BUFFER_BARRIER, D3D12_GLOBAL_BARRIER, D3D12_RESOURCE_DIMENSION,
    D3D12_TEXTURE_BARRIER, ID3D12DescriptorHeap, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7,
    ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;

// D3D12_BARRIER_SYNC bits.
pub(crate) const SYNC_NONE: u32 = 0;
pub(crate) const SYNC_ALL: u32 = 0x1;
const SYNC_DRAW: u32 = 0x2;
const SYNC_VERTEX_SHADING: u32 = 0x8;
const SYNC_PIXEL_SHADING: u32 = 0x10;
const SYNC_DEPTH_STENCIL: u32 = 0x20;
const SYNC_RENDER_TARGET: u32 = 0x40;
const SYNC_COMPUTE_SHADING: u32 = 0x80;
const SYNC_RAYTRACING: u32 = 0x100;
pub(crate) const SYNC_COPY: u32 = 0x200;
const SYNC_RESOLVE: u32 = 0x400;
pub(crate) const SYNC_EXECUTE_INDIRECT: u32 = 0x800;
pub(crate) const SYNC_ALL_SHADING: u32 = 0x1000;
const SYNC_CLEAR_UAV: u32 = 0x8000;
const SYNC_SPLIT: u32 = 0x8000_0000;
const SYNC_SHADING_STAGES: u32 = SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING | SYNC_RAYTRACING;
// D3D12_BARRIER_ACCESS bits.
pub(crate) const ACCESS_COMMON: u32 = 0;
const ACCESS_CONSTANT_BUFFER: u32 = 0x2;
const ACCESS_RENDER_TARGET: u32 = 0x8;
pub(crate) const ACCESS_UNORDERED_ACCESS: u32 = 0x10;
const ACCESS_DEPTH_STENCIL_WRITE: u32 = 0x20;
const ACCESS_DEPTH_STENCIL_READ: u32 = 0x40;
pub(crate) const ACCESS_SHADER_RESOURCE: u32 = 0x80;
pub(crate) const ACCESS_INDIRECT_ARGUMENT: u32 = 0x200;
pub(crate) const ACCESS_COPY_DEST: u32 = 0x400;
pub(crate) const ACCESS_COPY_SOURCE: u32 = 0x800;
const ACCESS_RESOLVE_DEST: u32 = 0x1000;
const ACCESS_RESOLVE_SOURCE: u32 = 0x2000;
const ACCESS_NO_ACCESS: u32 = 0x8000_0000;
// D3D12_BARRIER_LAYOUT values; 31 is the console's for a back buffer handed
// to the display.
pub(crate) const LAYOUT_UNDEFINED: u32 = u32::MAX;
pub(crate) const LAYOUT_COMMON: u32 = 0;
const LAYOUT_GENERIC_READ: u32 = 1;
const LAYOUT_RENDER_TARGET: u32 = 2;
pub(crate) const LAYOUT_UNORDERED_ACCESS: u32 = 3;
const LAYOUT_DEPTH_STENCIL_WRITE: u32 = 4;
const LAYOUT_DEPTH_STENCIL_READ: u32 = 5;
pub(crate) const LAYOUT_SHADER_RESOURCE: u32 = 6;
pub(crate) const LAYOUT_COPY_SOURCE: u32 = 7;
pub(crate) const LAYOUT_COPY_DEST: u32 = 8;
const LAYOUT_RESOLVE_SOURCE: u32 = 9;
const LAYOUT_RESOLVE_DEST: u32 = 10;
const LAYOUT_SHADING_RATE_SOURCE: u32 = 11;
const LAYOUT_DIRECT_GENERIC_READ: u32 = 19;
const LAYOUT_DIRECT_UNORDERED_ACCESS: u32 = 20;
const LAYOUT_DIRECT_SHADER_RESOURCE: u32 = 21;
const LAYOUT_DIRECT_COPY_SOURCE: u32 = 22;
const LAYOUT_DIRECT_COPY_DEST: u32 = 23;
const LAYOUT_DISPLAYED: u32 = 31;

/// The sync bits the title's sync mapping gives (`gctx_state_code_to_barrier_sync`
/// 0x144E3A780; the title's global barrier ORs pending ones): ALL,
/// INDEX_INPUT, VERTEX_SHADING, PIXEL_SHADING, DEPTH_STENCIL, RENDER_TARGET,
/// COMPUTE_SHADING, COPY, RESOLVE, EXECUTE_INDIRECT, ALL_SHADING.
const SYNC_IMAGE: u32 = 0x1 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000;
/// The access bits its access mapping gives (`gctx_state_code_to_barrier_access`
/// 0x144E3A820); NO_ACCESS only alone.
const ACCESS_IMAGE: u32 =
    0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000 | 0x2000 | 0x10000;

/// The accesses each texture layout allows, for the layouts no other
/// contains (the specification's "Layout Access Compatibility", a direct
/// queue's): COMMON (SHADER_RESOURCE, COPY_DEST, COPY_SOURCE,
/// UNORDERED_ACCESS), GENERIC_READ (SHADER_RESOURCE, COPY_SOURCE,
/// DEPTH_STENCIL_READ, RESOLVE_SOURCE, SHADING_RATE_SOURCE), RENDER_TARGET,
/// DEPTH_STENCIL_WRITE (with DEPTH_STENCIL_READ), RESOLVE_DEST. The other
/// access bits are a buffer's, which has no layout.
const LAYOUTS: [u32; 5] = [0x80 | 0x400 | 0x800 | 0x10, 0x80 | 0x800 | 0x40 | 0x2000 | 0x10000, 0x8, 0x20 | 0x40, 0x1000];

// D3D12_BARRIER_SYNC bits legal on a D3D12_COMMAND_LIST_TYPE_COMPUTE command list
// (DirectX-Specs D3D12EnhancedBarriers.md): ALL, COMPUTE_SHADING, RAYTRACING, COPY,
// EXECUTE_INDIRECT, CLEAR_UAV, BUILD_RTAS, COPY_RTAS, EMIT_RTAS_POSTBUILD_INFO, SPLIT.
const SYNC_COMPUTE_LEGAL: u32 = SYNC_ALL
    | SYNC_COMPUTE_SHADING
    | SYNC_RAYTRACING
    | SYNC_COPY
    | SYNC_EXECUTE_INDIRECT
    | SYNC_CLEAR_UAV
    | 0x4000
    | 0x80_0000
    | 0x100_0000
    | 0x8000_0000;
// D3D12_BARRIER_ACCESS bits legal on a D3D12_COMMAND_LIST_TYPE_COMPUTE command list:
// CONSTANT_BUFFER, UNORDERED_ACCESS, SHADER_RESOURCE, INDIRECT_ARGUMENT, COPY_DEST,
// COPY_SOURCE, RTAS_READ, RTAS_WRITE.
const ACCESS_COMPUTE_LEGAL: u32 = 0x2
    | ACCESS_UNORDERED_ACCESS
    | ACCESS_SHADER_RESOURCE
    | ACCESS_INDIRECT_ARGUMENT
    | ACCESS_COPY_DEST
    | ACCESS_COPY_SOURCE
    | 0x4000
    | 0x8000;

/// Sanitizes a `D3D12_BARRIER_SYNC` bitmask for a `D3D12_COMMAND_LIST_TYPE_COMPUTE`
/// command list, mapping `SYNC_ALL_SHADING` to `COMPUTE_SHADING | RAYTRACING` and
/// stripping graphics-only stages (falling back to `SYNC_ALL` if all bits were graphics-only).
#[inline]
pub(crate) fn sanitize_compute_sync(sync: u32) -> u32 {
    if sync == SYNC_NONE {
        return SYNC_NONE;
    }
    if sync & SYNC_ALL != 0 {
        return SYNC_ALL;
    }
    let mut s = sync;
    if s & SYNC_ALL_SHADING != 0 {
        s = (s & !SYNC_ALL_SHADING) | SYNC_COMPUTE_SHADING | SYNC_RAYTRACING;
    }
    let legal = s & SYNC_COMPUTE_LEGAL;
    if legal == 0 { SYNC_ALL } else { legal }
}

/// Sanitizes a `D3D12_BARRIER_ACCESS` bitmask for a `D3D12_COMMAND_LIST_TYPE_COMPUTE`
/// command list, stripping graphics-only accesses (falling back to `ACCESS_COMMON`
/// if all bits were graphics-only).
#[inline]
pub(crate) fn sanitize_compute_access(access: u32) -> u32 {
    if access == ACCESS_COMMON || access == ACCESS_NO_ACCESS {
        return access;
    }
    let legal = access & ACCESS_COMPUTE_LEGAL;
    if legal == 0 { ACCESS_COMMON } else { legal }
}

/// Sanitizes a `D3D12_BARRIER_LAYOUT` value for a `D3D12_COMMAND_LIST_TYPE_COMPUTE`
/// command list (mapping direct-only and graphics-only layouts to legal compute layouts).
#[inline]
pub(crate) fn sanitize_compute_layout(layout: u32) -> u32 {
    match layout {
        LAYOUT_UNDEFINED
        | LAYOUT_COMMON
        | LAYOUT_GENERIC_READ
        | LAYOUT_UNORDERED_ACCESS
        | LAYOUT_SHADER_RESOURCE
        | LAYOUT_COPY_SOURCE
        | LAYOUT_COPY_DEST
        | 24..=29 => layout,
        LAYOUT_DIRECT_GENERIC_READ => LAYOUT_GENERIC_READ,
        LAYOUT_DIRECT_UNORDERED_ACCESS => LAYOUT_UNORDERED_ACCESS,
        LAYOUT_DIRECT_SHADER_RESOURCE => LAYOUT_SHADER_RESOURCE,
        LAYOUT_DIRECT_COPY_SOURCE => LAYOUT_COPY_SOURCE,
        LAYOUT_DIRECT_COPY_DEST => LAYOUT_COPY_DEST,
        _ => LAYOUT_COMMON,
    }
}

/// Sanitizes a global barrier for a `D3D12_COMMAND_LIST_TYPE_COMPUTE` command list.
#[inline]
fn sanitize_compute_global(mut g: Global) -> Global {
    g.sync = [sanitize_compute_sync(g.sync[0]), sanitize_compute_sync(g.sync[1])];
    g.access = [sanitize_compute_access(g.access[0]), sanitize_compute_access(g.access[1])];
    if !g.global_takes() {
        g.access = [ACCESS_COMMON, ACCESS_COMMON];
    }
    g
}

/// Sanitizes texture barriers in place for a `D3D12_COMMAND_LIST_TYPE_COMPUTE`
/// command list.
pub(crate) fn sanitize_compute_textures(textures: &mut [Texture]) {
    for t in textures {
        t.sync = [sanitize_compute_sync(t.sync[0]), sanitize_compute_sync(t.sync[1])];
        t.layout = [sanitize_compute_layout(t.layout[0]), sanitize_compute_layout(t.layout[1])];
        t.access = [
            if t.sync[0] == SYNC_NONE || t.layout[0] == LAYOUT_UNDEFINED {
                ACCESS_NO_ACCESS
            } else {
                sanitize_compute_access(t.access[0])
            },
            if t.sync[1] == SYNC_NONE || t.layout[1] == LAYOUT_UNDEFINED {
                ACCESS_NO_ACCESS
            } else {
                sanitize_compute_access(t.access[1])
            },
        ];
    }
}

/// The most groups a title call has (its batch holds 256), and records of
/// one kind (1,024).
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

const GROUP_TEXTURE: u32 = 1;
const GROUP_BUFFER: u32 = 2;

/// `D3D12_BARRIER_GROUP` as the title builds it.
#[repr(C)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}

/// `D3D12_BUFFER_BARRIER`.
#[repr(C)]
struct BufferRecord {
    sync: [u32; 2],
    access: [u32; 2],
    resource: usize,
    offset: u64,
    size: u64,
}

/// `D3D12_TEXTURE_BARRIER`, with its `D3D12_BARRIER_SUBRESOURCE_RANGE`
/// (first mip, mips, first slice, slices, first plane, planes).
#[repr(C)]
struct TextureRecord {
    sync: [u32; 2],
    access: [u32; 2],
    layout: [u32; 2],
    resource: usize,
    sub: [u32; 6],
    flags: u32,
    _pad: u32,
}
/// A texture barrier's first mip level when it names every subresource.
const ALL_SUBRESOURCES: u32 = u32::MAX;
const _: () = assert!(size_of::<Group>() == 16);
const _: () = assert!(size_of::<BufferRecord>() == 40);
const _: () = assert!(size_of::<TextureRecord>() == 64);
const _: () = assert!(size_of::<Global>() == size_of::<D3D12_GLOBAL_BARRIER>());
const _: () = assert!(size_of::<Buffer>() == size_of::<D3D12_BUFFER_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<D3D12_TEXTURE_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<TextureRecord>());

/// `D3D12_TEXTURE_BARRIER_FLAG_DISCARD`.
const BARRIER_FLAG_DISCARD: u32 = 1;

/// A buffer barrier on a host buffer (`D3D12_BUFFER_BARRIER`'s layout):
/// sync and access before and after, the buffer (borrowed: whoever records
/// the barrier holds it), offset and size (`0` and `u64::MAX` for whole buffer).
#[repr(C)]
#[derive(Clone, Copy)]
struct Buffer {
    sync: [u32; 2],
    access: [u32; 2],
    resource: *mut core::ffi::c_void,
    offset: u64,
    size: u64,
}

/// A texture barrier on a host texture (`D3D12_TEXTURE_BARRIER`'s layout):
/// sync, access and layout before and after, the texture (borrowed: whoever
/// records the barrier holds it), the subresource range (an index with no
/// mip count, all of them for `u32::MAX`; or first mip, mips, first slice,
/// slices, first plane, planes) and the flags (1: discard).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Texture {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
    pub(crate) layout: [u32; 2],
    resource: *mut core::ffi::c_void,
    pub(crate) sub: [u32; 6],
    flags: u32,
}

impl Texture {
    fn ordering_boundary(&self) -> bool {
        self.flags != 0
            || self.layout.contains(&LAYOUT_UNDEFINED)
            || self.access.contains(&ACCESS_NO_ACCESS)
            || self.sync.iter().any(|s| s & SYNC_SPLIT != 0)
    }
}

/// Every subresource of a texture, as a barrier's range.
pub(crate) const WHOLE: [u32; 6] = [ALL_SUBRESOURCES, 0, 0, 0, 0, 0];

/// The title layouts in which the title writes a texture (target,
/// unordered access, depth write, copy and resolve destination, including
/// queue-specific variants): a list whose entry takes a texture to one names it
/// as written for the order between the host queues
/// (`crate::host::HostList::stated`).
fn written_layout(layout: u32) -> bool {
    matches!(layout, 2 | 3 | 4 | 8 | 10 | 20 | 23 | 26 | 29)
}

/// Whether `REVIVE_KEEP_SRV_LAYOUT=1` is enabled (opt-in, default off).
/// When on, `LAYOUT_SHADER_RESOURCE` is preserved instead of widened to
/// `LAYOUT_GENERIC_READ | ACCESS_COPY_SOURCE`, keeping DCC/HTILE intact on
/// RDNA while in-list layer copies bracket explicitly via [`bracket_in_list`]
/// when the texture's layout is known from the command list's own entries
/// (in-list copies whose source was transitioned in an earlier list are skipped).
/// Ported from `VGLALALA/vodka-rdna` `098203d` (GPL-3.0-or-later).
pub(crate) fn keep_srv_layout() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("REVIVE_KEEP_SRV_LAYOUT")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

/// One side of a title texture entry on the host: the layout, access and
/// sync of the title's `(layout, access, sync)`. By default
/// `LAYOUT_SHADER_RESOURCE` widens to `LAYOUT_GENERIC_READ | ACCESS_COPY_SOURCE`;
/// when `REVIVE_KEEP_SRV_LAYOUT=1` is set, the title's exact layout is kept
/// (preserving GPU DCC/HTILE compression) and in-list layer copy readers
/// bracket explicitly via [`bracket_in_list`] (`larpcity/larp` #5502).
fn side(layout: u32, access: u32, sync: u32, depth_unordered: bool) -> (u32, u32, u32) {
    side_with(layout, access, sync, depth_unordered, keep_srv_layout())
}

fn side_with(
    layout: u32,
    access: u32,
    sync: u32,
    depth_unordered: bool,
    keep_srv: bool,
) -> (u32, u32, u32) {
    // (ALL names every stage: no other bit goes with it. NONE goes with no
    // access.)
    let with_copy = |sync: u32| if sync & SYNC_ALL != 0 || sync == SYNC_NONE { sync } else { sync | SYNC_COPY };
    match layout {
        LAYOUT_DISPLAYED => (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL),
        LAYOUT_UNORDERED_ACCESS if depth_unordered => {
            if access == ACCESS_NO_ACCESS {
                (LAYOUT_COMMON, access, sync)
            } else {
                (LAYOUT_COMMON, ACCESS_COMMON, with_copy(sync))
            }
        }
        LAYOUT_SHADER_RESOURCE | LAYOUT_GENERIC_READ | LAYOUT_DIRECT_GENERIC_READ if !keep_srv => {
            let layout = if layout == LAYOUT_SHADER_RESOURCE { LAYOUT_GENERIC_READ } else { layout };
            if access != ACCESS_NO_ACCESS && access & ACCESS_SHADER_RESOURCE != 0 {
                (layout, access | ACCESS_COPY_SOURCE, with_copy(sync))
            } else {
                (layout, access, sync)
            }
        }
        _ => (layout, access, sync),
    }
}

/// The layout a title texture's host texture is made in for the layout the
/// title creates it with ([`side`]'s; a texture the title creates in no
/// layout, a member of its alias pool, in the common one: the first
/// barrier that names it leaves UNDEFINED, which any layout may be left
/// as).
pub(crate) fn made_in(layout: u32, depth_unordered: bool) -> u32 {
    match side(layout, ACCESS_COMMON, SYNC_ALL, depth_unordered).0 {
        LAYOUT_UNDEFINED => LAYOUT_COMMON,
        layout => layout,
    }
}

/// A legacy resource state the title creates a texture in, as the layout
/// the enhanced barriers specification gives a texture created in it.
pub(crate) fn state_layout(state: u32) -> u32 {
    match crate::host::texture_state(state) {
        0 => LAYOUT_COMMON,
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        0x20 => LAYOUT_DEPTH_STENCIL_READ,
        0x40 | 0x80 | 0xc0 => LAYOUT_SHADER_RESOURCE,
        0x400 => LAYOUT_COPY_DEST,
        0x800 => LAYOUT_COPY_SOURCE,
        0x1000 => LAYOUT_RESOLVE_DEST,
        0x2000 => LAYOUT_RESOLVE_SOURCE,
        0x100_0000 => LAYOUT_SHADING_RATE_SOURCE,
        // Several read states together: with the depth read, the direct
        // queue's (every host queue is one), which holds it.
        state if state & 0x20 != 0 => LAYOUT_DIRECT_GENERIC_READ,
        _ => LAYOUT_GENERIC_READ,
    }
}

/// Shader and copy accesses allowed by a texture layout on its owning queue.
/// Only queue-specific COMMON layouts permit UAVs on ordinary textures.
fn texture_access_mask(layout: u32) -> u32 {
    const COMMON: u32 = ACCESS_SHADER_RESOURCE | ACCESS_COPY_DEST | ACCESS_COPY_SOURCE;
    match layout {
        LAYOUT_COMMON => COMMON,
        18 | 24 => COMMON | ACCESS_UNORDERED_ACCESS,
        LAYOUT_GENERIC_READ | 19 | 25 => ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
        LAYOUT_UNORDERED_ACCESS | 20 | 26 => ACCESS_UNORDERED_ACCESS,
        LAYOUT_SHADER_RESOURCE | 21 | 27 => ACCESS_SHADER_RESOURCE,
        LAYOUT_COPY_SOURCE | 22 | 28 => ACCESS_COPY_SOURCE,
        LAYOUT_COPY_DEST | 23 | 29 => ACCESS_COPY_DEST,
        _ => 0,
    }
}

/// Whether a texture in host layout `layout` may be used with `access`
/// (one of COPY_SOURCE, COPY_DEST, SHADER_RESOURCE, UNORDERED_ACCESS) with no
/// change of layout, by the specification's table of the accesses each layout
/// is compatible with.
pub(crate) fn holds(layout: u32, access: u32) -> bool {
    access != ACCESS_COMMON && texture_access_mask(layout) & access == access
}

/// The texture barriers that take host texture `texture` of a title
/// texture, at a submission (ahead of or behind its lists: the layouts it
/// has are those of the lists submitted, `HostTexture::layouts`), to a
/// layout in which a list of the layer's may use it with `access`
/// ([`ACCESS_COPY_SOURCE`], [`ACCESS_COPY_DEST`] or, for a shader of the
/// layer's that reads it, [`ACCESS_SHADER_RESOURCE`]), and those that take
/// it back: none for a subresource whose layout holds the access. One in
/// no layout (the title's last barrier left it UNDEFINED) is taken from
/// and back to UNDEFINED with no access, as the specification asks.
pub(crate) fn bracket(
    texture: &crate::resource::HostTexture,
    access: u32,
) -> (smallvec::SmallVec<[Texture; 4]>, smallvec::SmallVec<[Texture; 4]>) {
    let mut there = smallvec::SmallVec::new();
    let mut back = smallvec::SmallVec::new();
    for (sub, layout) in texture.layouts() {
        if holds(layout, access) {
            continue;
        }
        let [to, from] = around_resource(texture.texture.as_raw(), sub, layout, access, true);
        there.push(to);
        back.push(from);
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}

fn readback_pair(resource: *mut core::ffi::c_void, layout: u32) -> Option<[Texture; 2]> {
    bracket_range(resource, [0; 6], layout, ACCESS_COPY_SOURCE, true)
}

/// The texture-buffer copy reads flattened subresource zero only.
pub(crate) fn bracket_readback(
    texture: &crate::resource::HostTexture,
) -> (smallvec::SmallVec<[Texture; 4]>, smallvec::SmallVec<[Texture; 4]>) {
    let Some(layout) = texture.layout_of(0) else {
        return bracket(texture, ACCESS_COPY_SOURCE);
    };

    let mut there = smallvec::SmallVec::new();
    let mut back = smallvec::SmallVec::new();

    if let Some([to, from]) = readback_pair(texture.texture.as_raw(), layout) {
        there.push(to);
        back.push(from);
    }

    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);

    (there, back)
}

/// Whether scoped bracket & copy barriers are enabled (`REVIVE_SCOPED_BARRIERS`,
/// default ON; `=0` falls back to `SYNC_ALL / ACCESS_COMMON`). Runtime-only
/// switch (excluded from pipeline manifest identity).
/// Ported from `skuza-oss/vodka` `8ae22b0` (GPL-3.0-or-later).
pub(crate) fn scoped_barriers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_enabled_by_default("REVIVE_SCOPED_BARRIERS"))
}

/// Appends Direct-queue bracket transitions for `texture` directly into
/// caller-owned buffers (avoiding per-texture temporary `SmallVec` overhead in
/// batched upload paths like `Host::object_send`).
pub(crate) fn append_bracket(
    texture: &crate::resource::HostTexture,
    access: u32,
    there: &mut Vec<Texture>,
    back: &mut Vec<Texture>,
) {
    #[cfg(feature = "diagnostics")]
    let start = there.len();
    for (sub, layout) in texture.layouts() {
        if let Some([to, from]) = bracket_range(texture.texture.as_raw(), sub, layout, access, true) {
            there.push(to);
            back.push(from);
        }
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, (there.len() - start) as u64);
}

fn bracket_range(
    resource: *mut core::ffi::c_void,
    sub: [u32; 6],
    layout: u32,
    access: u32,
    direct: bool,
) -> Option<[Texture; 2]> {
    (!holds(layout, access)).then(|| around_resource(resource, sub, layout, access, direct))
}

/// Coalesced uploads use a global copy wait. Actual scoped layout returns need
/// their own `ExecuteCommandLists` boundary because the next title `SyncBefore`
/// is unknown, even if it appears on a different command list.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn can_prepend_upload(back: &[Texture], scoped: bool) -> bool {
    !scoped || back.is_empty()
}

/// Narrow `(sync, access)` resting scope for `layout` when `scoped` is true;
/// falls back to `(SYNC_ALL, ACCESS_COMMON)` when `!scoped` (except
/// `LAYOUT_UNDEFINED`, which always uses `(SYNC_NONE, ACCESS_NO_ACCESS)`).
fn resting_scope(layout: u32, scoped: bool) -> (u32, u32) {
    if layout == LAYOUT_UNDEFINED {
        return (SYNC_NONE, ACCESS_NO_ACCESS);
    }
    if !scoped {
        return (SYNC_ALL, ACCESS_COMMON);
    }
    layout_sync_access(layout)
}

/// Narrow `(sync, access)` pair matching what a texture in `layout` can hold,
/// avoiding full-pipe `SYNC_ALL / ACCESS_COMMON` flushes for specific layouts
/// (including Direct- and Compute-queue-specific layouts `20..=23` and `26..=29`).
fn layout_sync_access(layout: u32) -> (u32, u32) {
    match layout {
        LAYOUT_UNDEFINED => (SYNC_NONE, ACCESS_NO_ACCESS),
        LAYOUT_RENDER_TARGET => (SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET),
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS | 26 => {
            (SYNC_ALL_SHADING | SYNC_CLEAR_UAV, ACCESS_UNORDERED_ACCESS)
        }
        LAYOUT_DEPTH_STENCIL_WRITE => (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_WRITE | ACCESS_DEPTH_STENCIL_READ),
        LAYOUT_DEPTH_STENCIL_READ => (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_READ),
        LAYOUT_SHADER_RESOURCE | LAYOUT_DIRECT_SHADER_RESOURCE | 27 => (SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE),
        LAYOUT_COPY_SOURCE | LAYOUT_DIRECT_COPY_SOURCE | 28 => (SYNC_COPY, ACCESS_COPY_SOURCE),
        LAYOUT_COPY_DEST | LAYOUT_DIRECT_COPY_DEST | 29 => (SYNC_COPY, ACCESS_COPY_DEST),
        LAYOUT_RESOLVE_SOURCE => (SYNC_RESOLVE, ACCESS_RESOLVE_SOURCE),
        LAYOUT_RESOLVE_DEST => (SYNC_RESOLVE, ACCESS_RESOLVE_DEST),
        _ => (SYNC_ALL, ACCESS_COMMON),
    }
}

/// The two barriers that take the subresources `sub` of `texture` from
/// `layout` to the layout of `access` ([`ACCESS_COPY_SOURCE`],
/// [`ACCESS_COPY_DEST`] or [`ACCESS_SHADER_RESOURCE`]) and back.
pub(crate) fn around(texture: &ID3D12Resource, sub: [u32; 6], layout: u32, access: u32) -> [Texture; 2] {
    around_resource(texture.as_raw(), sub, layout, access, false)
}

/// Like [`around`], using `DIRECT_QUEUE_*` target layouts when `direct` is true
/// so Direct-queue copies/reads keep RDNA 4 DCC/HTILE compression intact
/// without forcing cross-queue SDMA decompression.
fn around_resource(
    resource: *mut core::ffi::c_void,
    sub: [u32; 6],
    layout: u32,
    access: u32,
    direct: bool,
) -> [Texture; 2] {
    let (to, used) = match (access, direct) {
        (ACCESS_COPY_DEST, true) => (LAYOUT_DIRECT_COPY_DEST, SYNC_COPY),
        (ACCESS_COPY_DEST, false) => (LAYOUT_COPY_DEST, SYNC_COPY),
        (ACCESS_SHADER_RESOURCE, true) => (LAYOUT_DIRECT_SHADER_RESOURCE, SYNC_ALL_SHADING),
        (ACCESS_SHADER_RESOURCE, false) => (LAYOUT_SHADER_RESOURCE, SYNC_ALL_SHADING),
        (_, true) => (LAYOUT_DIRECT_COPY_SOURCE, SYNC_COPY),
        (_, false) => (LAYOUT_COPY_SOURCE, SYNC_COPY),
    };
    let (sync, held) = resting_scope(layout, scoped_barriers());
    // A layout alone doesn't tell us the preceding barrier's SyncAfter; the
    // incoming sync must cover it even when the resting access is narrow.
    let before = if layout == LAYOUT_UNDEFINED { SYNC_NONE } else { SYNC_ALL };
    [
        Texture { sync: [before, used], access: [held, access], layout: [layout, to], resource, sub, flags: 0 },
        Texture { sync: [used, sync], access: [access, held], layout: [to, layout], resource, sub, flags: 0 },
    ]
}

/// Whether a barrier subresource range `sub` covers flattened `subresource`
/// of a texture with `shape = [mips, slices, planes]` (ported from
/// `larpcity/larp#2259`, GPL-3.0-or-later).
pub(crate) fn subresource_in_range(shape: [u32; 3], sub: [u32; 6], subresource: u32) -> bool {
    let [mips, slices, planes] = shape;
    let Some(total) = mips.checked_mul(slices).and_then(|n| n.checked_mul(planes)) else {
        return false;
    };
    if subresource >= total {
        return false;
    }
    if sub[1] == 0 {
        return sub[0] == ALL_SUBRESOURCES || sub[0] == subresource;
    }
    let plane_stride = mips * slices;
    let plane = subresource / plane_stride;
    let rem = subresource % plane_stride;
    let slice = rem / mips;
    let mip = rem % mips;
    let mip_end = sub[0].saturating_add(sub[1]).min(mips);
    let slice_end = sub[2].saturating_add(sub[3].max(1)).min(slices);
    let plane_end = sub[4].saturating_add(sub[5].max(1)).min(planes);
    mip >= sub[0] && mip < mip_end && slice >= sub[2] && slice < slice_end && plane >= sub[4] && plane < plane_end
}

/// Resolves the host layout of flattened `subresource` from `initial` (the
/// submitted layout) plus `entries` recorded in the current command list in
/// order, returning `Some((layout, from_in_list))` or `None` if `subresource`
/// is out of range for `shape`.
pub(crate) fn resolve_subresource_layout_sourced(
    shape: [u32; 3],
    initial: u32,
    entries: impl IntoIterator<Item = ([u32; 6], u32)>,
    subresource: u32,
) -> Option<(u32, bool)> {
    let [mips, slices, planes] = shape;
    let total = mips.checked_mul(slices)?.checked_mul(planes)?;
    if subresource >= total {
        return None;
    }
    let mut layout = initial;
    let mut from_in_list = false;
    for (sub, stated) in entries {
        if subresource_in_range(shape, sub, subresource) {
            layout = stated;
            from_in_list = true;
        }
    }
    Some((layout, from_in_list))
}

/// Resolves the host layout of flattened `subresource` (`None` if out of range).
#[cfg(test)]
pub(crate) fn resolve_subresource_layout(
    shape: [u32; 3],
    initial: u32,
    entries: impl IntoIterator<Item = ([u32; 6], u32)>,
    subresource: u32,
) -> Option<u32> {
    resolve_subresource_layout_sourced(shape, initial, entries, subresource).map(|(layout, _)| layout)
}

/// Whether a title-issued GPU copy (`CopyResource` / `CopyTextureRegion` /
/// `read_back`) reading a title-managed texture in `layout` needs a temporary
/// `layout -> LAYOUT_COPY_SOURCE -> layout` bracket.
///
/// PR #110 kept `LAYOUT_SHADER_RESOURCE` intact (preserving RDNA 4 DCC/HTILE
/// instead of promoting it to `LAYOUT_GENERIC_READ | ACCESS_COPY_SOURCE`), so
/// any title copy out of `LAYOUT_SHADER_RESOURCE` (or any non-copy-source
/// layout explicitly entered earlier in the same command list) must bracket to
/// `LAYOUT_COPY_SOURCE` to guarantee D3D12 legality and DCC decompression.
/// Copies whose source is already in `COPY_SOURCE` / `GENERIC_READ` / `COMMON`
/// take zero barriers.
pub(crate) fn needs_title_copy_bracket(layout: u32, from_in_list: bool) -> bool {
    layout != LAYOUT_UNDEFINED
        && !holds(layout, ACCESS_COPY_SOURCE)
        && (layout == LAYOUT_SHADER_RESOURCE || layout == 21 || from_in_list)
}

/// Brackets a title-issued GPU copy reading `texture` (`subresource = Some(i)`
/// for `CopyTextureRegion` / `read_back`, `None` for whole-texture
/// `CopyResource`) to `LAYOUT_COPY_SOURCE` and back whenever the source layout
/// does not hold `ACCESS_COPY_SOURCE` (e.g. `LAYOUT_SHADER_RESOURCE` after DCC
/// preservation or an in-list write layout). Returns empty vectors for
/// layer-owned textures (`rest().is_some()`) and for textures already in a
/// copy-source-compatible layout.
pub(crate) fn bracket_title_copy(
    list: &HostList,
    texture: &crate::resource::HostTexture,
    subresource: Option<u32>,
) -> (smallvec::SmallVec<[Texture; 4]>, smallvec::SmallVec<[Texture; 4]>) {
    list.flush_pending_twin_ins();
    list.flush_pending_barriers();
    if texture.rest().is_some() {
        return (smallvec::SmallVec::new(), smallvec::SmallVec::new());
    }
    let mut there = smallvec::SmallVec::new();
    let mut back = smallvec::SmallVec::new();
    let direct = !list.is_compute();
    match subresource {
        Some(sub) => {
            if let Some((layout, from_in_list)) = list.layout_of_now_sourced(texture, sub)
                && needs_title_copy_bracket(layout, from_in_list)
            {
                let [to, from] = around_resource(
                    texture.texture.as_raw(),
                    [sub, 0, 0, 0, 0, 0],
                    layout,
                    ACCESS_COPY_SOURCE,
                    direct,
                );
                there.push(to);
                back.push(from);
            }
        }
        None => {
            for (sub, layout, from_in_list) in list.layouts_now_sourced(texture) {
                if needs_title_copy_bracket(layout, from_in_list) {
                    let [to, from] =
                        around_resource(texture.texture.as_raw(), sub, layout, ACCESS_COPY_SOURCE, direct);
                    there.push(to);
                    back.push(from);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}

/// The texture barriers that bracket an in-list layer read/copy on `texture`
/// inside a title command list `list` (`dlssfg::dispatched` or `texture::alias`)
/// when `REVIVE_KEEP_SRV_LAYOUT=1` preserves `LAYOUT_SHADER_RESOURCE`
/// (`larpcity/larp` #5502 / `VGLALALA/vodka-rdna` `098203d`, GPL-3.0-or-later).
///
/// Returns `Some((there, back, depth_read))` where `depth_read` is true when
/// any subresource is in `LAYOUT_DEPTH_STENCIL_READ`. Returns `None` when
/// `REVIVE_KEEP_SRV_LAYOUT=1` is active and this command list has not
/// established the layout of every subresource of `texture` — callers must
/// skip the copy rather than emit a guessed `LayoutBefore`.
pub(crate) fn bracket_in_list(
    list: &HostList,
    texture: &crate::resource::HostTexture,
    access: u32,
) -> Option<(Vec<Texture>, Vec<Texture>, bool)> {
    list.flush_pending_barriers();
    if !keep_srv_layout() || texture.rest().is_some() {
        return Some((Vec::new(), Vec::new(), false));
    }
    let layouts = list.layouts_for_read_copy(texture)?;
    let mut there = Vec::new();
    let mut back = Vec::new();
    let mut depth_read = false;
    let direct = !list.is_compute();
    for (sub, layout) in layouts {
        if layout == LAYOUT_DEPTH_STENCIL_READ {
            depth_read = true;
        }
        if holds(layout, access) {
            continue;
        }
        let [to, from] = around_resource(texture.texture.as_raw(), sub, layout, access, direct);
        there.push(to);
        back.push(from);
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    Some((there, back, depth_read))
}

/// Diagnostics (pass recorder, which records its copies directly into the
/// title list): the two barriers around a copy out of the first
/// subresource of title texture `texture` where a command of the title's
/// in the list just used it with legacy state `last`
/// (`crate::host::HostList::last_use`), by the layout that use needs: a
/// target's, an unordered access view's, a written depth plane's. None
/// where the layout holds the copy's read: any use that reads the texture
/// through a shader's view ([`side`]), and unordered access to a depth
/// texture, which is its twin's.
#[cfg(feature = "diagnostics")]
pub(crate) fn read_first(texture: &ID3D12Resource, last: u32, depth: bool) -> Option<[Texture; 2]> {
    let layout = match last {
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 if !depth => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        _ => return None,
    };
    Some(around(texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE))
}

/// Like [`read_first`], also bracketing subresource 0 from its exact in-list
/// layout when `REVIVE_KEEP_SRV_LAYOUT=1` keeps it in a non-copy-source read
/// layout.
///
/// Returns `Some(Some(pair))` when a bracket is needed, `Some(None)` when no
/// bracket is needed, and `None` when `REVIVE_KEEP_SRV_LAYOUT=1` is active and
/// subresource 0's layout is not known from `list` (caller must refuse/skip
/// the copy rather than copy without a valid barrier).
#[cfg(feature = "diagnostics")]
pub(crate) fn read_first_in_list(
    list: &HostList,
    texture: &crate::resource::HostTexture,
    last: u32,
    depth: bool,
) -> Option<Option<[Texture; 2]>> {
    list.flush_pending_barriers();
    if let Some(pair) = read_first(&texture.texture, last, depth) {
        return Some(Some(pair));
    }
    if !keep_srv_layout() || texture.rest().is_some() {
        return Some(None);
    }
    let layouts = list.layouts_for_read_copy(texture)?;
    let layout = layouts
        .into_iter()
        .find_map(|(sub, layout)| (sub == WHOLE || sub == [0, 0, 0, 0, 0, 0]).then_some(layout))?;
    if holds(layout, ACCESS_COPY_SOURCE) {
        return Some(None);
    }
    Some(Some(around(&texture.texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE)))
}

/// One `Barrier` call of the texture barriers `barriers` into `list`, a
/// list of the layer's own (nothing for none).
pub(crate) fn record_textures(list: &ID3D12GraphicsCommandList, barriers: &[Texture]) {
    if barriers.is_empty() {
        return;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => record(&list7, &[], barriers),
        Err(e) => crate::host::fail(format_args!("a host list is no ID3D12GraphicsCommandList7 ({e})")),
    }
}

/// Like [`record_textures`], using an already-held `ID3D12GraphicsCommandList7`
/// to avoid a COM `QueryInterface` per call.
pub(crate) fn record_textures7(list7: &ID3D12GraphicsCommandList7, barriers: &[Texture]) {
    if !barriers.is_empty() {
        record(list7, &[], barriers);
    }
}

/// The barriers that take the whole of a depth texture from the common
/// layout to DEPTH_STENCIL_WRITE and back: around the pass that draws a
/// depth plane's twin into the plane (`crate::host::HostList::twin_out`),
/// where an entry takes the whole texture out of UNORDERED_ACCESS.
pub(crate) fn depth_written(texture: &crate::resource::HostTexture) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.texture.as_raw();
    let (common, write) = (LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE);
    [
        Texture {
            sync: [SYNC_ALL, SYNC_DEPTH_STENCIL],
            access: [ACCESS_COMMON, ACCESS_DEPTH_STENCIL_WRITE],
            layout: [common, write],
            resource,
            sub: WHOLE,
            flags: 0,
        },
        Texture {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
            layout: [write, common],
            resource,
            sub: WHOLE,
            flags: 0,
        },
    ]
}

/// A global barrier: sync before and after, access before and after
/// (`D3D12_GLOBAL_BARRIER`'s layout).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Global {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
}

/// What a group of an unknown type or an entry with a value outside the
/// title's mappings becomes: everything before, everything after.
pub(crate) const FULL: Global = Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] };


// Xiaohu's native NVIDIA workaround for weak title barriers ahead of command-processor reads.
static FULL_AHEAD_OF_COPIES: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(crate) fn init_full_ahead_of_copies(native_nvidia: bool) {
    FULL_AHEAD_OF_COPIES.store(native_nvidia && !cfg!(test), std::sync::atomic::Ordering::Relaxed);
}

/// Buffer records have already been translated to globals. A texture can
/// contribute an unspecified access, but its own copy sync does not trigger a
/// buffer wait. Keep texture transitions and split halves as recorded.
fn needs_full_ahead_of_copies(globals: &[Global], textures: &[Texture]) -> bool {
    if globals.contains(&FULL) {
        return false;
    }
    let mut weak = textures.iter().any(|t| {
        t.access == FULL.access && !t.sync.iter().any(|sync| sync & SYNC_SPLIT != 0)
    });
    let mut late = false;
    for &g in globals.iter().filter(|&&g| !has_split(g)) {
        let to_copy = g.sync[1] & (SYNC_ALL | SYNC_COPY) == SYNC_COPY;
        weak |= g.access == FULL.access || (to_copy && g.access[1] == ACCESS_COMMON);
        late |= g.sync[1] & (SYNC_ALL | SYNC_COPY | SYNC_EXECUTE_INDIRECT) != 0;
    }
    weak && late
}

impl Global {
    /// Whether what follows it reads indirect arguments behind it: SyncAfter
    /// covers execute-indirect and AccessAfter names indirect arguments or
    /// any access (the test vkd3d-proton makes,
    /// `d3d12_barrier_invalidates_indirect_arguments`).
    pub(crate) fn orders_indirect(&self) -> bool {
        self.sync[1] & (SYNC_ALL | SYNC_EXECUTE_INDIRECT) != 0
            && (self.access[1] == ACCESS_COMMON || self.access[1] & ACCESS_INDIRECT_ARGUMENT != 0)
    }

    /// Whether D3D12 takes its access pair in a global barrier. A global
    /// barrier changes no texture's layout, so it "may not be used in
    /// transitions that otherwise would require a layout change"
    /// (Microsoft's D3D12EnhancedBarriers.md, "Global Barriers"; the debug
    /// layer's id 1331, and the list does not close): the accesses a
    /// texture can be given, before and after together, must be ones a
    /// single layout allows ([`LAYOUTS`]; that this is the runtime's test
    /// is read from its two refusals, DEPTH_STENCIL_WRITE to
    /// SHADER_RESOURCE and the rule for COMMON, not from the
    /// specification). Any access before (COMMON) goes with any after
    /// alone, and NO_ACCESS is no global barrier's.
    fn global_takes(&self) -> bool {
        let [before, after] = self.access;
        if before == ACCESS_COMMON || after == ACCESS_COMMON {
            return after == ACCESS_COMMON && before != ACCESS_NO_ACCESS;
        }
        if (before & ACCESS_NO_ACCESS) != 0 || (after & ACCESS_NO_ACCESS) != 0 {
            return false;
        }
        let textures = (before | after) & LAYOUTS.iter().fold(0, |all, l| all | l);
        LAYOUTS.iter().any(|layout| textures & !layout == 0)
    }

    /// Whether its values are in the image of the title's mappings.
    fn known(&self) -> bool {
        let access = |a: u32| a == ACCESS_NO_ACCESS || a & !ACCESS_IMAGE == 0;
        self.sync.iter().all(|&s| s & !SYNC_IMAGE == 0) && self.access.iter().all(|&a| access(a))
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn text(&self) -> String {
        format!(
            "sync {}>{} access {}>{}",
            sync_name(self.sync[0]),
            sync_name(self.sync[1]),
            access_name(self.access[0]),
            access_name(self.access[1])
        )
    }
}

#[cfg(feature = "diagnostics")]
const SYNC_NAMES: [(u32, &str); 19] = [
    (0x1, "ALL"),
    (0x2, "DRAW"),
    (0x4, "INDEX_INPUT"),
    (0x8, "VERTEX_SHADING"),
    (0x10, "PIXEL_SHADING"),
    (0x20, "DEPTH_STENCIL"),
    (0x40, "RENDER_TARGET"),
    (0x80, "COMPUTE_SHADING"),
    (0x100, "RAYTRACING"),
    (0x200, "COPY"),
    (0x400, "RESOLVE"),
    (0x800, "EXECUTE_INDIRECT"),
    (0x1000, "ALL_SHADING"),
    (0x2000, "NON_PIXEL_SHADING"),
    (0x4000, "EMIT_RTAS_POSTBUILD_INFO"),
    (0x8000, "CLEAR_UAV"),
    (0x80_0000, "BUILD_RTAS"),
    (0x100_0000, "COPY_RTAS"),
    (0x8000_0000, "SPLIT"),
];

#[cfg(feature = "diagnostics")]
const ACCESS_NAMES: [(u32, &str); 18] = [
    (0x1, "VERTEX_BUFFER"),
    (0x2, "CONSTANT_BUFFER"),
    (0x4, "INDEX_BUFFER"),
    (0x8, "RENDER_TARGET"),
    (0x10, "UNORDERED_ACCESS"),
    (0x20, "DEPTH_STENCIL_WRITE"),
    (0x40, "DEPTH_STENCIL_READ"),
    (0x80, "SHADER_RESOURCE"),
    (0x100, "STREAM_OUTPUT"),
    (0x200, "INDIRECT_ARGUMENT"),
    (0x400, "COPY_DEST"),
    (0x800, "COPY_SOURCE"),
    (0x1000, "RESOLVE_DEST"),
    (0x2000, "RESOLVE_SOURCE"),
    (0x4000, "RTAS_READ"),
    (0x8000, "RTAS_WRITE"),
    (0x1_0000, "SHADING_RATE_SOURCE"),
    (0x8000_0000, "NO_ACCESS"),
];

/// The names of the bits of `value`, joined by `|`; bits without a name in
/// hex; `zero` for none.
#[cfg(feature = "diagnostics")]
fn bit_names(value: u32, names: &[(u32, &str)], zero: &str) -> String {
    if value == 0 {
        return zero.to_owned();
    }
    let mut text = String::new();
    let mut left = value;
    for &(bit, name) in names {
        if value & bit != 0 {
            if !text.is_empty() {
                text.push('|');
            }
            text.push_str(name);
            left &= !bit;
        }
    }
    if left != 0 {
        if !text.is_empty() {
            text.push('|');
        }
        text.push_str(&format!("{left:#x}"));
    }
    text
}

#[cfg(feature = "diagnostics")]
fn sync_name(sync: u32) -> String {
    bit_names(sync, &SYNC_NAMES, "NONE")
}

#[cfg(feature = "diagnostics")]
fn access_name(access: u32) -> String {
    bit_names(access, &ACCESS_NAMES, "COMMON")
}

#[cfg(feature = "diagnostics")]
fn layout_name(layout: u32) -> String {
    if layout == u32::MAX { "UNDEFINED".to_owned() } else { layout.to_string() }
}

/// What a title call states, read.
#[derive(Default)]
pub(crate) struct Read {
    /// Entries kept, as global barriers, in the title's order.
    pub(crate) kept: Vec<Global>,
    /// Entries dropped: SyncBefore NONE; SyncAfter NONE (SyncBefore not).
    pub(crate) dropped: [u32; 2],
    /// Whether a kept entry orders execute-indirect after it
    /// ([`Global::orders_indirect`]).
    pub(crate) orders_indirect: bool,
    /// Kept entries given the clamp's read ([`Read::widen`]).
    widened: u32,
    /// Kept entries given any access ([`Read::host_access`]).
    any_access: u32,
    /// The call's texture entries as barriers on the host textures, in the
    /// title's order ([`Read::texture`]), and the host textures they
    /// borrow.
    textures: Vec<Texture>,
    copies: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    /// What each of `textures` says of its texture to the list
    /// (`crate::host::HostList::stated`): its place in `copies`, and
    /// whether the entry goes to a layout the title writes it in.
    says: Vec<(usize, bool)>,
    /// The entries that take a depth texture with a colour twin into
    /// UNORDERED_ACCESS (true) or out of it: the texture's place in
    /// `copies`, its twin and the entry's subresource range. The twin is
    /// given what the depth texture holds behind the first kind, the depth
    /// texture what the twin holds ahead of the second (not where the
    /// other layout is UNDEFINED: nothing is held).
    twins: Vec<(bool, usize, std::sync::Arc<crate::resource::Twin>, [u32; 6])>,
    /// Pure shader UAV dependencies on the legacy colour and optional plane twin
    /// (emitted as targeted resource UAV barriers instead of a full global stall).
    twin_waits: Vec<std::sync::Arc<crate::resource::Twin>>,
    /// Whole planar UAV windows entered without a twin_in (discard).
    planar_starts: Vec<usize>,
    /// Texture entries whose texture has no host texture (the host refused
    /// it): not passed.
    refused: u32,
    /// The places in `textures` of the entries whose texture is
    /// [`Taken::Cleared`]: each is recorded first as a barrier to
    /// RENDER_TARGET, its subresources cleared to zero, then taken on to the
    /// layout the title named ([`title_groups`]).
    /// Ported from `larpcity/larp#6026` / `#6271` (GPL-3.0-or-later).
    zeroed: Vec<usize>,
    /// As `zeroed`, of those that are [`Taken::Copied`]: recorded as the
    /// title states them, the zeros copied in behind ([`copied_batch`]).
    copied: Vec<usize>,
    /// Depth+unordered texture entries left undefined by a non-zeroed
    /// `LAYOUT_UNDEFINED` / `BARRIER_FLAG_DISCARD` barrier into a non-UAV layout.
    undef_depths: Vec<(usize, [u32; 6])>,
    /// The call is on a direct list, the only kind a target can be cleared on.
    direct: bool,
    /// Diagnostics: what the call's texture entries that name a whole
    /// texture state of its layout, one entry a texture in the title's
    /// order: the resource and the layout its last entry goes to; and the
    /// textures of the entries that name a range ([`stated`]).
    #[cfg(feature = "diagnostics")]
    told: Vec<(usize, u32)>,
    #[cfg(feature = "diagnostics")]
    ranged_named: Vec<usize>,
}

/// The groups of a title call `(count, groups)`, read into `read` (emptied
/// first). A group of an unknown type or with a record count outside
/// 1..=1024, a call of more than 256 groups, and an entry with a value
/// outside the title's mappings, become [`FULL`] (counted).
pub(crate) fn read(count: u32, groups: *const u8, read: &mut Read) {
    read.kept.clear();
    read.dropped = [0; 2];
    read.orders_indirect = false;
    read.widened = 0;
    read.any_access = 0;
    read.textures.clear();
    read.copies.clear();
    read.says.clear();
    read.twins.clear();
    read.twin_waits.clear();
    read.planar_starts.clear();
    read.refused = 0;
    read.zeroed.clear();
    read.copied.clear();
    read.undef_depths.clear();
    #[cfg(feature = "diagnostics")]
    {
        read.told.clear();
        read.ranged_named.clear();
    }
    if groups.is_null() || count > MOST_GROUPS {
        #[cfg(feature = "diagnostics")]
        stats::add(stats::UNKNOWN_GROUPS, 1);
        read.keep(FULL);
    } else {
        // SAFETY: the title passes `count` groups.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        #[cfg(feature = "diagnostics")]
        let mut pairs = stats::PAIRS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let pairs = pairs.get_or_insert_with(Default::default);
        #[cfg(feature = "diagnostics")]
        let mut objects = stats::OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let objects = objects.get_or_insert_with(Default::default);
        for group in groups {
            if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
                #[cfg(feature = "diagnostics")]
                stats::add(stats::UNKNOWN_GROUPS, 1);
                read.keep(FULL);
                continue;
            }
            match group.kind {
                GROUP_BUFFER => {
                    // SAFETY: the group holds `count` buffer barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::BUFFER_ENTRIES, u64::from(group.count));
                    for r in records {
                        let g = Global { sync: r.sync, access: r.access };
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(g).or_insert(0) += 1;
                            *objects.entry(r.resource).or_insert(0) += 1;
                        }
                        read.take(g);
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: the group holds `count` texture barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::TEXTURE_ENTRIES, u64::from(group.count));
                    for r in records {
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(Global { sync: r.sync, access: r.access }).or_insert(0) += 1;
                            if r.sub[1] != 0 || r.sub[0] != ALL_SUBRESOURCES {
                                read.ranged_named.push(r.resource);
                            } else if let Some(t) = read.told.iter_mut().find(|t| t.0 == r.resource) {
                                t.1 = r.layout[1];
                            } else {
                                read.told.push((r.resource, r.layout[1]));
                            }
                        }
                        read.texture(r);
                    }
                }
                _ => {
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::UNKNOWN_GROUPS, 1);
                    read.keep(FULL);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        stats::add(stats::PASSED, read.kept.len() as u64);
        stats::add(stats::DROPPED_BEFORE, u64::from(read.dropped[0]));
        stats::add(stats::DROPPED_AFTER, u64::from(read.dropped[1]));
        stats::add(stats::CALLS, 1);
        stats::add(stats::TEXTURES_PASSED, read.textures.len() as u64);
        stats::add(stats::TEXTURES_REFUSED, u64::from(read.refused));
        if read.kept.is_empty() && read.textures.is_empty() {
            stats::add(stats::EMPTY_CALLS, 1);
        }
        if read.orders_indirect {
            stats::add(stats::CALLS_ORDERING_INDIRECT, 1);
        }
    }
}

impl Read {
    /// The kept entries that order execute-indirect after them also order
    /// the clamp's read of the record, a compute shader's (`crate::indirect`)
    /// that stands between them and the fetch: SyncAfter EXECUTE_INDIRECT gets
    /// COMPUTE_SHADING, AccessAfter INDIRECT_ARGUMENT gets SHADER_RESOURCE.
    /// (vkd3d-proton's mapping of the two has both already; D3D12 does not
    /// promise it.)
    fn widen(&mut self) {
        for g in &mut self.kept {
            let before = *g;
            if g.sync[1] & SYNC_EXECUTE_INDIRECT != 0 {
                g.sync[1] |= SYNC_COMPUTE_SHADING;
            }
            if g.access[1] & ACCESS_INDIRECT_ARGUMENT != 0 {
                g.access[1] |= ACCESS_SHADER_RESOURCE;
            }
            self.widened += u32::from(*g != before);
        }
    }

    /// The kept entries whose access pair D3D12 refuses in a global barrier
    /// ([`Global::global_takes`]: the title states them of one buffer)
    /// keep their syncs, which order, and name any access before and
    /// after.
    fn host_access(&mut self) {
        for g in &mut self.kept {
            if !g.global_takes() {
                g.access = [ACCESS_COMMON, ACCESS_COMMON];
                self.any_access += 1;
            }
        }
        #[cfg(feature = "diagnostics")]
        stats::add(stats::ANY_ACCESS, u64::from(self.any_access));
    }

    /// Deduplicates identical `(sync, access)` global barriers, merges
    /// compatible barriers with identical `sync` pairs, and drops any barrier
    /// strictly subsumed by a broader barrier in the same `Barrier` call
    /// while preserving split-barrier halves (`SYNC_SPLIT`).
    fn dedup_global(&mut self) {
        dedup_globals(&mut self.kept);
    }

    /// One texture entry of a group, as a barrier on the texture's host
    /// texture (made now if it is not: the module's notes), with what it
    /// says to the list and to the texture's twin.
    fn texture(&mut self, r: &TextureRecord) {
        use windows::core::Interface;
        let resource = r.resource as crate::object::This;
        let Some((copy, twin)) = (!resource.is_null()).then(|| crate::resource::host_side(resource)).flatten() else {
            self.refused += 1;
            return;
        };
        // A texture of the layer's own (an object at a loaded handle,
        // `crate::resource::HostTexture::rest`): its uses move it.
        if copy.rest().is_some() {
            return;
        }
        let depth_unordered = crate::resource::depth_and_unordered(resource);
        let [before, after] = [0, 1].map(|i| side(r.layout[i], r.access[i], r.sync[i], depth_unordered));
        let at = match self.copies.iter().position(|c| std::sync::Arc::ptr_eq(c, &copy)) {
            Some(at) => at,
            None => {
                self.copies.push(copy.clone());
                self.copies.len() - 1
            }
        };
        if let Some(twin) = twin {
            let [from, to] = r.layout;
            let (emit_global, twin_copy) = twin_barrier_actions(from, to, r.flags);
            if emit_global && pure_twin_wait(r) {
                self.twin_waits.push(twin.clone());
            } else if emit_global {
                // The shaders' unordered access is the twin's, a texture the
                // entry does not name: its sync and access also as a global
                // barrier when entering, leaving, or staying in a twin layout.
                self.take(Global { sync: r.sync, access: r.access });
            }
            if twin.has_plane()
                && r.sub == WHOLE
                && matches!(
                    to,
                    LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS | 26
                )
                && (from == LAYOUT_UNDEFINED || r.flags & BARRIER_FLAG_DISCARD != 0)
                && crate::resource::twin_defer_out()
            {
                self.planar_starts.push(at);
            }
            if let Some(to_colour) = twin_copy {
                self.twins.push((to_colour, at, twin, r.sub));
            }
        }
        let mut zeros = false;
        let mut skipped_pool_discard = false;
        // (Only an entry out of the undefined layout takes a texture into
        // use: the others cost no query of the resource.)
        if self.direct && r.layout[0] == LAYOUT_UNDEFINED && r.layout[1] != LAYOUT_UNDEFINED && copy.pooled() {
            // SAFETY: a plain query on a live resource.
            let desc = unsafe { copy.texture.GetDesc() };
            if is_smoke_volume_uav_discard(&desc, r.layout, r.flags, r.sub) && smoke_clear_skipped() {
                note_taken(Taken::Written);
                skipped_pool_discard = true;
            } else if let Some(taken) = taken(r.layout, r.flags, desc.Flags, desc.Format.0 as u32, desc.SampleDesc.Count) {
                note_taken(taken);
                let list = match taken {
                    Taken::Cleared => Some(&mut self.zeroed),
                    Taken::Copied => Some(&mut self.copied),
                    _ => None,
                };
                zeros = list.is_some();
                list.into_iter().for_each(|list| list.push(self.textures.len()));
            }
        }
        if depth_unordered
            && !zeros
            && (r.layout[0] == LAYOUT_UNDEFINED
                || (r.flags & BARRIER_FLAG_DISCARD) != 0
                || (!copy.pooled() && r.layout[1] == LAYOUT_UNDEFINED))
            && !matches!(r.layout[1], LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS | 26)
        {
            self.undef_depths.push((at, r.sub));
        }
        let scoped = scoped_texture_sync();
        let [mut before_sync, after_sync] = texture_sync(
            before.2,
            after.2,
            before.0,
            after.0,
            depth_unordered,
            title_sync_none(),
            scoped,
        );
        let mut flags = r.flags;
        if skipped_pool_discard {
            preserve_skipped_discard_transition(r.layout, &mut before_sync, &mut flags);
        }
        self.textures.push(Texture {
            sync: [before_sync, after_sync],
            access: [
                texture_access(before.1, before.2, before_sync, before.0, scoped),
                texture_access(after.1, after.2, after_sync, after.0, scoped),
            ],
            layout: [before.0, after.0],
            resource: copy.texture.as_raw(),
            sub: r.sub,
            flags,
        });
        self.says.push((at, zeros || written_layout(r.layout[1])));
    }

    fn keep(&mut self, g: Global) {
        self.orders_indirect |= g.orders_indirect();
        self.kept.push(g);
    }

    /// One entry of a group: kept, dropped, or made [`FULL`].
    fn take(&mut self, g: Global) {
        if !g.known() {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::UNKNOWN_VALUES, 1);
            self.keep(FULL);
        } else if g.sync[0] == SYNC_NONE {
            self.dropped[0] += 1;
        } else if g.sync[1] == SYNC_NONE {
            self.dropped[1] += 1;
        } else {
            self.keep(g);
        }
    }
}

/// The ops line of a title call `(count, groups)` that [`read`] read into
/// `read`: each entry in the title's order, then what was kept, and what the
/// host was given (`recorded`).
#[cfg(feature = "diagnostics")]
pub(crate) fn describe(count: u32, groups: *const u8, read: &Read, recorded: &str) -> String {
    let mut text = String::from("title barriers:");
    if groups.is_null() || count > MOST_GROUPS {
        text.push_str(&format!(" {count} groups at {groups:?}: not read"));
    } else {
        // SAFETY: as in `read`.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        let mut first = true;
        for group in groups {
            let mut entry = |s: String| {
                text.push_str(if first { " " } else { "; " });
                text.push_str(&s);
                first = false;
            };
            match group.kind {
                _ if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS => {
                    entry(format!("group of type {} with {} records: not read", group.kind, group.count))
                }
                GROUP_BUFFER => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    for r in records {
                        let range = if (r.offset, r.size) == (0, u64::MAX) {
                            String::new()
                        } else {
                            format!(" range {:#x}+{:#x}", r.offset, r.size)
                        };
                        entry(format!(
                            "buffer {:#x}{range} {}",
                            r.resource,
                            Global { sync: r.sync, access: r.access }.text()
                        ));
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    for r in records {
                        let s = r.sub;
                        entry(format!(
                            "texture {:#x} sub {}+{} {}+{} plane {}+{} {} layout {}>{} flags {:#x}",
                            r.resource,
                            s[0],
                            s[1],
                            s[2],
                            s[3],
                            s[4],
                            s[5],
                            Global { sync: r.sync, access: r.access }.text(),
                            layout_name(r.layout[0]),
                            layout_name(r.layout[1]),
                            r.flags
                        ));
                    }
                }
                kind => entry(format!("group of unknown type {kind} with {} records", group.count)),
            }
        }
    }
    let widened = if read.widened > 0 {
        format!(" ({} given COMPUTE_SHADING / SHADER_RESOURCE for the clamp's read)", read.widened)
    } else {
        String::new()
    };
    let widened = if read.any_access > 0 {
        format!("{widened} ({} given any access: pairs no global barrier takes)", read.any_access)
    } else {
        widened
    };
    text.push_str(&format!(
        " -> {} global{widened}, {} dropped (SyncBefore NONE {}, SyncAfter NONE {}){}; {recorded}",
        read.kept.len(),
        read.dropped[0] + read.dropped[1],
        read.dropped[0],
        read.dropped[1],
        if read.orders_indirect { ", orders execute-indirect" } else { "" },
    ));
    text
}

/// A wait of the layer's own: what follows it, and why.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    /// After a dispatch of `CS_DistanceWindowEmissivesCulling`
    /// (`REVIVE_NIGHT_WINDOW_BARRIER`): its visibility list and draw
    /// arguments ordered before later work on this queue. Ported from
    /// victory-bogdy V2.7.0 (GPL-3.0-only), `BOGDY_AMD_NIGHT_BARRIER`, after the
    /// community's PR #72 to victory-bogdy.
    WindowVisibility,
    /// Before the distant windows' indirect draw, order the culling writes
    /// against both the argument fetch and the shader reads. Adapted from
    /// skuza-oss/vodka ae22008 (#4360, BUZZARDGTA and Obuk0, GPL-3.0-or-later).
    WindowMask,
    /// Before the clamp's dispatch when an earlier shader in the same list
    /// ran with no intervening indirect-ordering barrier (`crate::indirect`).
    ClampBefore,
    /// After the clamp's dispatch, before the executions read its scratch
    /// (`crate::indirect`).
    ClampAfter,
    /// Before a copy on the card (`crate::list` `copy_owned`, the texture
    /// and buffer copies of memory the GPU owns).
    CopyBefore,
    /// Between the two copies through a list buffer of `copy_owned`.
    CopyBetween,
    /// After a copy on the card.
    CopyAfter,
    /// Before the byte dump's copies (`REVIVE_DUMP_DRAW_BYTES`).
    #[cfg(feature = "diagnostics")]
    Dump,
}

impl Wait {
    /// The wait after a compute dispatch of the program `hash`, when the
    /// night window barrier is `on`: after `CS_DistanceWindowEmissivesCulling`
    /// (`a1f6cdf8874960a9`), its compute UAV writes ordered before later work.
    /// Ported from victory-bogdy V2.7.0 (GPL-3.0-only), `BOGDY_AMD_NIGHT_BARRIER`.
    pub(crate) fn after_compute(hash: &str, on: bool) -> Option<Self> {
        (on && hash == WINDOW_VISIBILITY_SHADER).then_some(Self::WindowVisibility)
    }

    /// The global barrier it is: from the accesses that may have written
    /// what follows reads, to the access that follows.
    /// - After the window visibility dispatch: its compute writes before;
    ///   anything after (draws and execute-indirect included).
    /// - Before the distant window draw, ALL_SHADING also covers a compute
    ///   pass expanding the indirect rectangle arguments.
    /// - After the clamp: its compute writes before; the fetch after.
    /// - Before a copy: earlier accesses, including copies and uploads
    ///   recorded outside this helper; the copy after, named by its sync.
    /// - Between the two copies through a list buffer: the first copy's
    ///   read of a range the second writes.
    /// - After a copy: its reads and writes before; anything after.
    /// - Before the dump's copies: anything before; the copies after.
    ///
    /// A global barrier whose access before is any (COMMON) has any after:
    /// D3D12 refuses another (the list does not close; vkd3d-proton takes
    /// it), so such a wait names what follows by its sync.
    fn global(self) -> Global {
        match self {
            Wait::WindowVisibility => {
                Global { sync: [SYNC_COMPUTE_SHADING, SYNC_ALL], access: [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON] }
            }
            Wait::WindowMask => Global {
                sync: [
                    SYNC_COMPUTE_SHADING,
                    SYNC_EXECUTE_INDIRECT | SYNC_ALL_SHADING,
                ],
                access: [
                    ACCESS_UNORDERED_ACCESS,
                    ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE,
                ],
            },
            Wait::ClampBefore => Global {
                sync: [SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            },
            Wait::ClampAfter => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            },
            Wait::CopyBefore => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
            Wait::CopyBetween => Global { sync: [SYNC_COPY, SYNC_COPY], access: [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST] },
            Wait::CopyAfter => Global { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON] },
            #[cfg(feature = "diagnostics")]
            Wait::Dump => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
        }
    }

    #[cfg(feature = "diagnostics")]
    fn name(self) -> &'static str {
        match self {
            Wait::WindowVisibility => "after the window visibility dispatch",
            Wait::WindowMask => "before a distant window draw",
            Wait::ClampBefore => "before a clamp",
            Wait::ClampAfter => "after a clamp",
            Wait::CopyBefore => "before a copy on the card",
            Wait::CopyBetween => "between the copies through a list buffer",
            Wait::CopyAfter => "after a copy on the card",
            Wait::Dump => "before the dump's copies of the draw above",
        }
    }

    #[cfg(feature = "diagnostics")]
    fn site(self) -> usize {
        match self {
            Wait::WindowVisibility => stats::SITE_WINDOW_VISIBILITY,
            Wait::WindowMask => stats::SITE_WINDOW_MASK,
            Wait::ClampBefore => stats::SITE_CLAMP_BEFORE,
            Wait::ClampAfter => stats::SITE_CLAMP_AFTER,
            Wait::CopyBefore => stats::SITE_COPY_BEFORE,
            Wait::CopyBetween => stats::SITE_COPY_BETWEEN,
            Wait::CopyAfter => stats::SITE_COPY_AFTER,
            Wait::Dump => stats::SITE_DUMP,
        }
    }
}

/// The program `CS_DistanceWindowEmissivesCulling`: it writes the visibility
/// list and draw arguments of the lit windows by UAV. Building windows and
/// lights flickered at night on RDNA 4 cards in victory-bogdy (its issues
/// #49, #50, #51, #62, #135); the missing ordering is the diagnosis of the
/// community's PR #72 to victory-bogdy, not shown by a capture. (The same hash
/// is in vx-shader's `by_hash::stripped_gone` list, which changes only how
/// the program is lowered, not its ordering.) Ported from victory-bogdy
/// V2.7.0 (GPL-3.0-only), `BOGDY_AMD_NIGHT_BARRIER`.
const WINDOW_VISIBILITY_SHADER: &str = "a1f6cdf8874960a9";

/// The switch of [`night_window_barrier_on`].
pub(crate) const NIGHT_WINDOW_BARRIER_VAR: &str = "REVIVE_NIGHT_WINDOW_BARRIER";

/// Both window waits default on and accept `0`/`off`/`false`/`no` independently.
fn night_window_barrier_for(value: Option<&str>) -> bool {
    !value
        .map(str::trim)
        .is_some_and(|v| ["0", "off", "false", "no"].iter().any(|off| v.eq_ignore_ascii_case(off)))
}

/// Read only for `PS_DistantWindowEmissivesDeferred` indirect draws.
#[cold]
pub(crate) fn window_fence_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var("REVIVE_WINDOW_FENCE").ok();
        let on = night_window_barrier_for(value.as_deref());
        tracing::info!(
            on,
            "distant windows: barrier before indirect draws (REVIVE_WINDOW_FENCE)"
        );
        on
    })
}

/// `REVIVE_NIGHT_WINDOW_BARRIER` (on by default; `0`/`off`/`false`/`no` =
/// no wait): a global barrier after each dispatch of
/// [`WINDOW_VISIBILITY_SHADER`], so its writes are ordered before the draws
/// and executions that read them. Ordering only, so exact: it can only bring
/// the picture closer to the console's. On every vendor (victory-bogdy turns it
/// on on AMD only, where the flicker was reported; the ordering is what D3D12
/// asks for on any card). Read once; runtime-only. Ported from victory-bogdy
/// V2.7.0 (GPL-3.0-only), `BOGDY_AMD_NIGHT_BARRIER`, after the community's PR #72.
pub(crate) fn night_window_barrier_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var(NIGHT_WINDOW_BARRIER_VAR).ok();
        let on = night_window_barrier_for(value.as_deref());
        tracing::info!(
            on,
            asked = value.is_some(),
            "night window barrier: a global barrier after each window visibility dispatch \
             (REVIVE_NIGHT_WINDOW_BARRIER; on by default, 0 = off)"
        );
        on
    })
}

/// Records the wait `wait` of the layer's own into `list`: its global
/// barrier ([`Wait::global`]).
pub(crate) fn wait(list: &HostList, wait: Wait) {
    #[cfg(feature = "diagnostics")]
    {
        let line = || format!("wait (ours, {}): global {}", wait.name(), wait.global().text());
        if wait == Wait::Dump {
            // (Not the dump's draw's number for what follows.)
            crate::capture::keep_last_op(|| list.note_op(line));
        } else {
            list.note_op(line);
        }
        recorded(list, wait.site());
    }
    #[cfg(feature = "diagnostics")]
    crate::passes::by(wait.site());
    list.mark_work();
    if wait == Wait::ClampBefore {
        list.clear_shader_since_indirect_wait();
    }
    let g = if list.is_compute() { sanitize_compute_global(wait.global()) } else { wait.global() };
    record(&list.list7, &[g], &[]);
}

/// The title's compute program that sums the auto-exposure histograms: 15 groups
/// adding with atomics into two 1024-byte buffers (256 bins each).
pub(crate) const EXPOSURE_SUMS: &str = "214cae4f6e1ef745";

/// The program dispatched right before [`EXPOSURE_SUMS`] (one group), which
/// clears the two histogram buffers [`EXPOSURE_SUMS`] accumulates into. Named
/// for reference; the wait stands ahead of [`EXPOSURE_SUMS`] so it holds across
/// list boundaries too.
#[allow(dead_code)]
pub(crate) const EXPOSURE_CLEARS: &str = "d511f57ab09c0a90";

/// Flat (non-depth) auto-exposure sum and meter compute programs, which share
/// the same missing UAV ordering.
const EXPOSURE_SUMS_FLAT: &str = "bf7d40e70aecfd3f";
const EXPOSURE_METERS_FLAT: &str = "647d1f745d5a8a3a";

/// The title's compute program that meters exposure from the histogram sums.
pub(crate) const EXPOSURE_METERS: &str = "e622b718b6d9b057";

fn sums_exposure(hash: &str) -> bool {
    hash.eq_ignore_ascii_case(EXPOSURE_SUMS) || hash.eq_ignore_ascii_case(EXPOSURE_SUMS_FLAT)
}

fn meters_exposure(hash: &str) -> bool {
    hash.eq_ignore_ascii_case(EXPOSURE_METERS) || hash.eq_ignore_ascii_case(EXPOSURE_METERS_FLAT)
}

/// Whether [`exposure_wait`] may emit a barrier ahead of compute program `hash`.
pub(crate) fn weighs_exposure(hash: &str) -> bool {
    sums_exposure(hash) || meters_exposure(hash)
}

/// Test-only helper (`REVIVE_TEST_EXPOSURE_EMPTY=<seconds>`): alternates full
/// and empty stretches by dropping [`EXPOSURE_SUMS`] so histograms remain empty
/// as when [`EXPOSURE_CLEARS`] races [`EXPOSURE_SUMS`].
pub(crate) fn sums_left_out(hash: &str) -> bool {
    static SECONDS: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    static FIRST: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static WAS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Some(seconds) = *SECONDS.get_or_init(|| {
        let seconds = std::env::var("REVIVE_TEST_EXPOSURE_EMPTY")
            .ok()?
            .trim()
            .parse()
            .ok()
            .filter(|s| *s > 0)?;
        tracing::warn!(
            seconds,
            "exposure: its sums are left out by turns, a TEST (REVIVE_TEST_EXPOSURE_EMPTY)"
        );
        Some(seconds)
    }) else {
        return false;
    };
    if !sums_exposure(hash) {
        return false;
    }
    let empty = empty_stretch(
        FIRST.get_or_init(std::time::Instant::now).elapsed().as_secs(),
        seconds,
    );
    if WAS.swap(empty, std::sync::atomic::Ordering::Relaxed) != empty {
        tracing::info!(
            frame = crate::frame::current(),
            empty,
            "exposure: the test's histograms"
        );
    }
    empty
}

fn empty_stretch(since_first: u64, seconds: u64) -> bool {
    since_first / seconds.max(1) % 2 == 1
}

/// Compute-stage UAV barrier ordering [`EXPOSURE_CLEARS`] before [`EXPOSURE_SUMS`]
/// and [`EXPOSURE_SUMS`] before [`EXPOSURE_METERS`] without stalling graphics,
/// copies, or indirect argument fetches.
pub(crate) const EXPOSURE_WAIT: Global = Global {
    sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
    access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
};

/// Wider flush ahead of [`EXPOSURE_SUMS`] / [`EXPOSURE_METERS`] on non-Xe-HPG
/// Windows Intel GPUs (or when `REVIVE_EXPOSURE_WAIT=1` forces the wide form).
pub(crate) const EXPOSURE_FLUSH: Global = Global {
    sync: [SYNC_ALL, SYNC_COMPUTE_SHADING],
    access: [ACCESS_COMMON, ACCESS_COMMON],
};

/// `REVIVE_EXPOSURE_WAIT`: `1` forces the wide flush on any card, `0` disables,
/// unset chooses per host ([`exposure_waits`] / [`exposure_flushes`]).
fn exposure_wait_asked() -> Option<bool> {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| vx_core::switch::word("REVIVE_EXPOSURE_WAIT", &["0", "1"]).map(|w| w == "1"))
}

fn exposure_waits(asked: Option<bool>, intel: bool, hash: &str) -> bool {
    asked.unwrap_or(true) && (sums_exposure(hash) || (asked.is_none() && !intel && meters_exposure(hash)))
}

fn exposure_flushes(asked: Option<bool>, intel_windows: bool, hash: &str) -> bool {
    asked.unwrap_or(intel_windows) && weighs_exposure(hash)
}

fn exposure_barriers(asked: Option<bool>, flushes: bool, waits: bool, hash: &str) -> &'static [Global] {
    match (
        exposure_flushes(asked, flushes, hash),
        exposure_waits(asked, waits, hash),
    ) {
        (true, true) => &[EXPOSURE_FLUSH, EXPOSURE_WAIT],
        (true, false) => &[EXPOSURE_FLUSH],
        (false, true) => &[EXPOSURE_WAIT],
        (false, false) => &[],
    }
}

/// Records the required exposure ordering barrier(s) ahead of compute program
/// `hash` on `list`.
///
/// The title dispatches [`EXPOSURE_CLEARS`] and then [`EXPOSURE_SUMS`] on the
/// same two histogram buffers with no barrier or pipeline sync between them, and
/// transitions into [`EXPOSURE_METERS`] naming SRV reads only while reading via
/// UAV. On RDNA 4 (RX 9060 XT / RX 9070 XT) and Intel Arc B580, overlapping or
/// unordered execution leaves 0 counted samples so auto-exposure pegs at its
/// maximum EV limit ("white world" after bright flashes or scene cuts).
pub(crate) fn exposure_wait(list: &HostList, hash: &str) {
    let barriers = exposure_barriers(
        exposure_wait_asked(),
        crate::host::is_intel_exposure_flush(),
        crate::host::is_intel_vendor(),
        hash,
    );
    if barriers.is_empty() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    {
        let first = barriers[0];
        list.note_op(|| {
            format!(
                "wait (ours, before an exposure dispatch): global {}",
                first.text()
            )
        });
        other_barrier(list);
    }
    list.mark_barrier_work();
    if list.is_compute() {
        let mut buf = [FULL; 2];
        for (dst, &g) in buf.iter_mut().zip(barriers) {
            *dst = sanitize_compute_global(g);
        }
        record(&list.list7, &buf[..barriers.len()], &[]);
    } else {
        record(&list.list7, barriers, &[]);
    }
}

/// Whether an environment flag that defaults to enabled has not been turned off.
fn env_enabled_by_default(name: &str) -> bool {
    !std::env::var(name)
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether sync mask `sup` covers every stage in `sub`.
#[inline]
fn sync_covers(sup: u32, sub: u32) -> bool {
    if sup & SYNC_ALL != 0 {
        return true;
    }
    let expanded = if sup & SYNC_ALL_SHADING != 0 { sup | SYNC_SHADING_STAGES } else { sup };
    let sub_expanded = if sub & SYNC_ALL_SHADING != 0 { sub | SYNC_SHADING_STAGES } else { sub };
    sub_expanded & !expanded == 0
}

/// Whether access mask `sup` covers every cache access in `sub`.
#[inline]
fn access_covers(sup: u32, sub: u32) -> bool {
    if sup == ACCESS_COMMON {
        return true;
    }
    sub != ACCESS_COMMON && (sub & !sup == 0)
}

/// Whether global barrier `sup` subsumes `sub` (synchronizing all stages and
/// flushing/invalidating all caches that `sub` does).
#[inline]
fn global_subsumes(sup: Global, sub: Global) -> bool {
    sync_covers(sup.sync[0], sub.sync[0])
        && sync_covers(sup.sync[1], sub.sync[1])
        && access_covers(sup.access[0], sub.access[0])
        && access_covers(sup.access[1], sub.access[1])
}

/// Whether a global barrier is a split-barrier half (`SYNC_SPLIT`).
#[inline]
fn has_split(g: Global) -> bool {
    (g.sync[0] | g.sync[1]) & SYNC_SPLIT != 0
}

/// Deduplicates identical `(sync, access)` global barriers, merges compatible
/// barriers with identical `sync` pairs, and drops any barrier subsumed by a
/// broader barrier in the same `Barrier` call (keeping the earliest entry when
/// two barriers mutually cover each other) while preserving split-barrier halves.
fn dedup_globals(kept: &mut Vec<Global>) {
    if kept.len() <= 1 {
        return;
    }
    if kept.contains(&FULL) {
        // `FULL` covers every non-split entry; split halves keep their
        // pairing beside it.
        kept.retain(|&g| has_split(g));
        kept.insert(0, FULL);
        return;
    }
    // Pass 1: exact dedup + same-sync compatible access union.
    let mut write = 0usize;
    for read in 0..kept.len() {
        let g = kept[read];
        if has_split(g) {
            kept[write] = g;
            write += 1;
            continue;
        }
        let mut merged = false;
        for prev in &mut kept[..write] {
            if has_split(*prev) {
                continue;
            }
            if *prev == g {
                merged = true;
                break;
            }
            if prev.sync == g.sync {
                let a0 = if prev.access[0] == ACCESS_COMMON || g.access[0] == ACCESS_COMMON {
                    ACCESS_COMMON
                } else {
                    prev.access[0] | g.access[0]
                };
                let a1 = if prev.access[1] == ACCESS_COMMON || g.access[1] == ACCESS_COMMON {
                    ACCESS_COMMON
                } else {
                    prev.access[1] | g.access[1]
                };
                let candidate = Global { sync: prev.sync, access: [a0, a1] };
                if candidate.global_takes() {
                    *prev = candidate;
                    merged = true;
                    break;
                }
            }
        }
        if !merged {
            kept[write] = g;
            write += 1;
        }
    }
    kept.truncate(write);
    if kept.len() <= 1 {
        return;
    }
    // Pass 2: drop barriers covered on both sync and both access slots by
    // another kept barrier (mutually equivalent entries keep the earliest).
    let mut out = 0usize;
    let len = kept.len();
    for i in 0..len {
        let g = kept[i];
        if has_split(g) {
            kept[out] = g;
            out += 1;
            continue;
        }
        let covered = (0..len).any(|j| {
            let other = kept[j];
            j != i && !has_split(other) && global_subsumes(other, g) && !(i < j && global_subsumes(g, other))
        });
        if !covered {
            kept[out] = g;
            out += 1;
        }
    }
    kept.truncate(out);
}

/// Joins consecutive subresource rectangles along one axis (mip or slice) when
/// all sync, access, layout, plane, and flag properties are identical. Flat
/// indices (including `WHOLE`) require the resource shape and are never merged.
/// Adapted from Whiskey v0.1.1 / `skuza-oss/vodka` (GPL-3.0-or-later).
fn adjacent_transition(a: &Texture, b: &Texture) -> Option<Texture> {
    if a.resource != b.resource
        || a.sync != b.sync
        || a.layout != b.layout
        || a.access != b.access
        || a.ordering_boundary()
        || b.flags != 0
        || a.sub[4..] != b.sub[4..]
        || a.sub[5] == 0
    {
        return None;
    }
    let mut joined = *a;
    let mut extended = false;
    for i in [0, 2] {
        let (x, n, y, m) = (a.sub[i], a.sub[i + 1], b.sub[i], b.sub[i + 1]);
        if n == 0 || m == 0 {
            return None;
        }
        if (x, n) == (y, m) {
            continue;
        }
        if extended || x.checked_add(n)? != y {
            return None;
        }
        y.checked_add(m)?;
        joined.sub[i + 1] = n.checked_add(m)?;
        extended = true;
    }
    extended.then_some(joined)
}

/// Compacts runs of adjacent identical subresource transitions into single
/// subresource-range barriers (`REVIVE_TRANSITION_RUNS`, default ON).
fn transition_runs(textures: &[Texture], enabled: bool) -> std::borrow::Cow<'_, [Texture]> {
    use std::borrow::Cow;
    if !enabled {
        return Cow::Borrowed(textures);
    }
    let Some(start) = textures.windows(2).position(|w| adjacent_transition(&w[0], &w[1]).is_some()) else {
        return Cow::Borrowed(textures);
    };
    let mut runs = Vec::with_capacity(textures.len());
    runs.extend_from_slice(&textures[..=start]);
    for &texture in &textures[start + 1..] {
        let mut next = texture;
        // Two complete mip runs can themselves form one slice run.
        while let Some(joined) = runs.last().and_then(|tail| adjacent_transition(tail, &next)) {
            runs.pop();
            next = joined;
        }
        runs.push(next);
    }
    Cow::Owned(runs)
}

/// One `Barrier` call of the global barriers `globals` and the texture
/// barriers `textures` (nothing if both are empty), a group of each kind
/// there is. Adjacent identical subresource transitions are compacted via
/// `transition_runs` (`REVIVE_TRANSITION_RUNS`, default ON).
fn record(list7: &ID3D12GraphicsCommandList7, globals: &[Global], textures: &[Texture]) {
    if globals.is_empty() && textures.is_empty() {
        return;
    }
    static RUNS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let enabled = textures.len() > 1 && *RUNS.get_or_init(|| env_enabled_by_default("REVIVE_TRANSITION_RUNS"));
    let runs = transition_runs(textures, enabled);
    let textures = runs.as_ref();
    let mut groups = [D3D12_BARRIER_GROUP::default(), D3D12_BARRIER_GROUP::default()];
    let mut count = 0;
    if !globals.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: globals.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: globals.as_ptr().cast() },
        };
        count += 1;
    }
    if !textures.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr().cast() },
        };
        count += 1;
    }
    // SAFETY: an open list; `Global` has `D3D12_GLOBAL_BARRIER`'s layout
    // and `Texture` `D3D12_TEXTURE_BARRIER`'s, the barriers outlive the
    // call, and the textures they borrow are held by the caller.
    unsafe { list7.Barrier(&groups[..count]) };
}

/// One `Barrier` call of enhanced buffer barriers `barriers` on `list`.
fn record_buffers(list: &HostList, barriers: &[Buffer]) {
    if barriers.is_empty() {
        return;
    }
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_BUFFER,
        NumBarriers: barriers.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: barriers.as_ptr().cast() },
    };
    // SAFETY: `list.list7` is open, `Buffer` matches `D3D12_BUFFER_BARRIER`,
    // and every borrowed buffer pointer is kept alive by the caller.
    unsafe { list.list7.Barrier(&[group]) };
}

/// Builds scoped enhanced buffer barriers before copying a GPU shadow into the
/// list's private `card_constants` slab (`HostList::card_constants_at`),
/// strictly avoiding `SYNC_ALL` / `ACCESS_COMMON`.
/// Ported from `skuza-oss/vodka` (v0.7.4 `17b0a51` + `7e11294`, GPL-3.0-or-later).
fn card_copy_barriers_before(
    compute: bool,
    src: Option<*mut core::ffi::c_void>,
    dst: *mut core::ffi::c_void,
    dst_was_readable: bool,
) -> ([Buffer; 2], usize) {
    let shader_sync = if compute { SYNC_COMPUTE_SHADING } else { SYNC_ALL_SHADING };
    // Graphics root/table descriptors with DATA_STATIC_WHILE_SET_AT_EXECUTE
    // require SYNC_DRAW on direct lists in addition to shader stages.
    let dst_read_sync = if compute { SYNC_COMPUTE_SHADING } else { SYNC_DRAW | SYNC_ALL_SHADING };
    // Scope source waits strictly to GPU buffer writers (UAV shaders, ClearUAV,
    // prior copies) — never SYNC_ALL / ACCESS_COMMON, which drains graphics
    // RTV/DSV/OM/RT stages and flushes unrelated caches.
    let writer_sync = shader_sync | SYNC_CLEAR_UAV | SYNC_COPY;
    let writer_access = ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST;
    let mut barriers = [Buffer {
        sync: [0, 0],
        access: [0, 0],
        resource: std::ptr::null_mut(),
        offset: 0,
        size: u64::MAX,
    }; 2];
    let mut count = 0;
    if dst_was_readable {
        barriers[count] = Buffer {
            sync: [dst_read_sync, SYNC_COPY],
            access: [ACCESS_CONSTANT_BUFFER | ACCESS_SHADER_RESOURCE, ACCESS_COPY_DEST],
            resource: dst,
            offset: 0,
            size: u64::MAX,
        };
        count += 1;
    }
    if let Some(src) = src {
        barriers[count] = Buffer {
            sync: [writer_sync, SYNC_COPY],
            access: [writer_access, ACCESS_COPY_SOURCE],
            resource: src,
            offset: 0,
            size: u64::MAX,
        };
        count += 1;
    }
    (barriers, count)
}

/// Builds scoped enhanced buffer barriers after copying into the list's private
/// `card_constants` slab: makes the slab readable as CBV/SRV and adds a WAR
/// barrier on `src` strictly for subsequent GPU buffer writers.
/// Ported from `skuza-oss/vodka` (v0.7.4 `17b0a51` + `7e11294`, GPL-3.0-or-later).
fn card_copy_barriers_after(
    compute: bool,
    src: Option<*mut core::ffi::c_void>,
    dst: *mut core::ffi::c_void,
) -> ([Buffer; 2], usize) {
    let shader_sync = if compute { SYNC_COMPUTE_SHADING } else { SYNC_ALL_SHADING };
    let dst_read_sync = if compute { SYNC_COMPUTE_SHADING } else { SYNC_DRAW | SYNC_ALL_SHADING };
    let writer_sync = shader_sync | SYNC_CLEAR_UAV | SYNC_COPY;
    let writer_access = ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST;
    let mut barriers = [Buffer {
        sync: [SYNC_COPY, dst_read_sync],
        access: [ACCESS_COPY_DEST, ACCESS_CONSTANT_BUFFER | ACCESS_SHADER_RESOURCE],
        resource: dst,
        offset: 0,
        size: u64::MAX,
    }; 2];
    let mut count = 1;
    if let Some(src) = src {
        barriers[count] = Buffer {
            sync: [SYNC_COPY, writer_sync],
            access: [ACCESS_COPY_SOURCE, writer_access],
            resource: src,
            offset: 0,
            size: u64::MAX,
        };
        count += 1;
    }
    (barriers, count)
}

/// Scoped enhanced buffer barriers before copying a GPU shadow into the list's
/// private `card_constants` slab (`HostList::card_constants_at`).
pub(crate) fn card_copy_before(
    list: &HostList,
    src: Option<&ID3D12Resource>,
    dst: &ID3D12Resource,
    dst_was_readable: bool,
) {
    list.flush_pending_barriers();
    let (barriers, count) = card_copy_barriers_before(
        list.is_compute(),
        src.map(Interface::as_raw),
        dst.as_raw(),
        dst_was_readable,
    );
    if count > 0 {
        record_buffers(list, &barriers[..count]);
    }
}

/// Scoped enhanced buffer barriers after copying into the list's private
/// `card_constants` slab: makes the slab readable as a CBV/SRV and orders
/// subsequent GPU buffer writes after the copy read.
pub(crate) fn card_copy_after(list: &HostList, src: Option<&ID3D12Resource>, dst: &ID3D12Resource) {
    let (barriers, count) = card_copy_barriers_after(list.is_compute(), src.map(Interface::as_raw), dst.as_raw());
    record_buffers(list, &barriers[..count]);
}

/// Finalized barriers from one or more consecutive title barrier calls on a
/// single command list (`REVIVE_COALESCE_LIST_BARRIERS`, default ON).
/// Ported from `skuza-oss/vodka` (`60e4ffd`, GPL-3.0-or-later).
#[derive(Clone, Default)]
pub(crate) struct Batch {
    globals: Vec<Global>,
    textures: Vec<Texture>,
}

// SAFETY: the raw `ID3D12Resource` pointers in `textures` are kept alive by
// the owning `HostList`'s layout table (`HostList::stated`) until submission.
unsafe impl Send for Batch {}

/// Whether consecutive independent title barrier calls on a command list are
/// coalesced into a single `ID3D12GraphicsCommandList7::Barrier` call
/// (`REVIVE_COALESCE_LIST_BARRIERS`, default ON).
pub(crate) fn coalesce_list_barriers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_enabled_by_default("REVIVE_COALESCE_LIST_BARRIERS"))
}

pub(crate) fn subresources_overlap(a: [u32; 6], b: [u32; 6]) -> bool {
    if a[1] == 0 || b[1] == 0 {
        // Never guess the flattened index of a mip/slice/plane rectangle.
        return a[1] != b[1] || a[0] == ALL_SUBRESOURCES || b[0] == ALL_SUBRESOURCES || a[0] == b[0];
    }
    // A malformed range offers no proof of disjointness.
    let valid = |r: [u32; 6]| [0, 2, 4].into_iter().all(|i| r[i + 1] != 0 && r[i].checked_add(r[i + 1]).is_some());
    !valid(a) || !valid(b) || [0, 2, 4].into_iter().all(|i| a[i] < b[i] + b[i + 1] && b[i] < a[i] + a[i + 1])
}

fn ordering_boundary(globals: &[Global], textures: &[Texture]) -> bool {
    globals.iter().any(|&g| g == FULL || has_split(g) || g.access.contains(&ACCESS_NO_ACCESS))
        || textures.iter().any(Texture::ordering_boundary)
}

impl Batch {
    pub(crate) fn new(globals: &[Global], textures: &[Texture]) -> Self {
        Self { globals: globals.to_vec(), textures: textures.to_vec() }
    }

    #[cfg(test)]
    pub(crate) fn globals(&self) -> &[Global] {
        &self.globals
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.globals.is_empty() && self.textures.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.globals.clear();
        self.textures.clear();
        // Do not retain an exceptional run spanning many groups on every
        // pooled command list. Keep up to one full group per kind.
        if self.globals.capacity() > MOST_RECORDS as usize {
            self.globals = Vec::new();
        }
        if self.textures.capacity() > MOST_RECORDS as usize {
            self.textures = Vec::new();
        }
    }

    /// Attempts to merge `(globals, textures)` into this pending batch.
    /// A failed merge leaves `self` intact so the caller can flush `self`
    /// first. Never reorders a later global barrier ahead of an earlier
    /// texture transition (`record` emits the global group first).
    pub(crate) fn try_merge(&mut self, globals: &[Global], textures: &[Texture]) -> bool {
        if globals.is_empty() && textures.is_empty() {
            return true;
        }
        if !self.is_empty() {
            if self.full() && globals == [FULL] && textures.is_empty() {
                return true;
            }
            if (!self.textures.is_empty() && !globals.is_empty())
                || ordering_boundary(&self.globals, &self.textures)
                || ordering_boundary(globals, textures)
                || textures.iter().any(|b| {
                    self.textures.iter().any(|a| a.resource == b.resource && subresources_overlap(a.sub, b.sub))
                })
            {
                return false;
            }
        }
        if !globals.is_empty() {
            let had_globals = !self.globals.is_empty();
            self.globals.extend_from_slice(globals);
            if had_globals {
                dedup_globals(&mut self.globals);
            }
        }
        self.textures.extend_from_slice(textures);
        true
    }

    pub(crate) fn full(&self) -> bool {
        self.textures.is_empty() && self.globals == [FULL]
    }

    pub(crate) fn record(&self, list: &ID3D12GraphicsCommandList7) {
        if !self.is_empty() {
            record(list, &self.globals, &self.textures);
        }
    }
}

fn coalesce_batches(batches: &[Batch], enabled: bool, mut emit: impl FnMut(&Batch)) {
    if !enabled || batches.len() < 2 {
        for batch in batches.iter().filter(|b| !b.is_empty()) {
            emit(batch);
        }
        return;
    }
    let mut pending = Batch::default();
    for batch in batches.iter().filter(|b| !b.is_empty()) {
        if !pending.try_merge(&batch.globals, &batch.textures) {
            emit(&pending);
            pending.clear();
            pending.try_merge(&batch.globals, &batch.textures);
        }
    }
    if !pending.is_empty() {
        emit(&pending);
    }
}

/// Title barrier calls taken out of a list that held nothing else
/// (`REVIVE_FOLD_PRELUDES`, `crate::host` `HostList::folded_barriers`),
/// recorded into a list of ours in their order, coalesced as the title list
/// itself coalesces them ([`coalesce_list_barriers`]). Ported from
/// `skuza-oss/vodka` (`record_batches`, GPL-3.0-or-later).
pub(crate) fn record_batches(list: &ID3D12GraphicsCommandList7, batches: &[Batch]) {
    coalesce_batches(batches, coalesce_list_barriers(), |batch| batch.record(list));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TwinExit {
    Flush,
    Discard,
    Resume,
}

fn next_twin_exit(sub: [u32; 6], t: &Texture, into: bool) -> TwinExit {
    if t.sync.iter().any(|sync| sync & SYNC_SPLIT != 0) {
        return TwinExit::Flush;
    }
    if (t.sub == WHOLE || t.sub == sub)
        && (t.flags & BARRIER_FLAG_DISCARD != 0 || t.layout.contains(&LAYOUT_UNDEFINED))
    {
        return TwinExit::Discard;
    }
    if into && t.sub == sub && t.flags == 0 {
        return TwinExit::Resume;
    }
    TwinExit::Flush
}

impl Read {
    /// Resolve in front of this call, before even diagnostic timestamps.
    /// Require one unambiguous transition on the same resource. Consume
    /// the matching input only when the old twin is still authoritative.
    fn next_twin_exit(&mut self, p: &crate::host::PendingTwinOut) -> TwinExit {
        let Some(at) = self
            .copies
            .iter()
            .position(|c| std::sync::Arc::ptr_eq(c, &p.depth))
        else {
            return TwinExit::Flush;
        };
        let mut transitions = self
            .textures
            .iter()
            .zip(&self.says)
            .filter(|(_, (a, _))| *a == at);
        let Some((t, _)) = transitions.next() else {
            return TwinExit::Flush;
        };
        if transitions.next().is_some() {
            return TwinExit::Flush;
        }
        let input = self.twins.iter().position(|(into, a, twin, sub)| {
            *into && *a == at && std::sync::Arc::ptr_eq(twin, &p.twin) && *sub == p.sub
        });
        let action = next_twin_exit(p.sub, t, input.is_some());
        if action == TwinExit::Resume {
            self.twins
                .remove(input.expect("resume requires a matching input"));
        }
        action
    }

    /// Keep the original enhanced barrier batch intact. Never move a
    /// writeback across a split, aliasing boundary, zero fill, UAV wait or
    /// another twin's input. In particular no guessed layout is needed.
    fn can_defer_twin_outs(&self) -> bool {
        !self.twins.is_empty()
            && crate::resource::twin_defer_out()
            && self.twin_waits.is_empty()
            && self.zeroed.is_empty()
            && self.copied.is_empty()
            && !self.kept.iter().copied().any(has_split)
            && !self.textures.iter().any(Texture::ordering_boundary)
            && self.twins.iter().all(|(into, at, twin, sub)| {
                if *into || (twin.has_plane() && *sub != WHOLE) {
                    return false;
                }
                let mut entries = self
                    .textures
                    .iter()
                    .zip(&self.says)
                    .filter(|(_, (a, _))| a == at);
                let Some((t, _)) = entries.next() else {
                    return false;
                };
                entries.next().is_none()
                    && t.layout[0] == LAYOUT_COMMON
                    && matches!(
                        t.layout[1],
                        LAYOUT_COMMON
                            | LAYOUT_GENERIC_READ
                            | LAYOUT_SHADER_RESOURCE
                            | LAYOUT_DEPTH_STENCIL_READ
                            // The transition alone does not write depth. The next
                            // full clear can discard the exit before its batch.
                            | LAYOUT_DEPTH_STENCIL_WRITE
                            | LAYOUT_DIRECT_GENERIC_READ
                            | LAYOUT_DIRECT_SHADER_RESOURCE
                    )
            })
    }
}

/// A title call `(count, groups)` on `list`: read, and recorded as one
/// `Barrier` call of its buffer entries as global barriers (those
/// ordering execute-indirect widened for the clamp's read,
/// [`Read::widen`]) and its texture entries as texture barriers (nothing
/// when no entry is left), with the copies of depth textures' twins ahead
/// of and behind it ([`Read::twins`]). The list is told what the entries
/// say of each texture (`HostList::stated`). Whether an entry orders
/// execute-indirect after it.
pub(crate) fn title_groups(list: &HostList, count: u32, groups: *const u8) -> bool {
    thread_local! {
        static READ: std::cell::RefCell<Read> = Default::default();
    }
    READ.with_borrow_mut(|read| {
        // SAFETY: a plain query on a live list.
        read.direct = unsafe { list.list7.GetType() }
            == windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_LIST_TYPE_DIRECT;
        self::read(count, groups, read);
        list.resolve_pending_twin_outs(|p| read.next_twin_exit(p));
        read.widen();
        read.host_access();
        if list.is_compute() {
            for g in &mut read.kept {
                *g = sanitize_compute_global(*g);
            }
            sanitize_compute_textures(&mut read.textures);
        }
        if FULL_AHEAD_OF_COPIES.load(std::sync::atomic::Ordering::Relaxed)
            && needs_full_ahead_of_copies(&read.kept, &read.textures)
        {
            read.keep(FULL);
        }
        read.dedup_global();
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            let recorded = if read.kept.is_empty() && read.textures.is_empty() {
                "nothing recorded".to_owned()
            } else {
                format!(
                    "one Barrier call of {} global and {} texture barriers ({} twins given their depth textures, {} depth textures their twins)",
                    read.kept.len(),
                    read.textures.len(),
                    read.twins.iter().filter(|t| t.0).count(),
                    read.twins.iter().filter(|t| !t.0).count(),
                )
            };
            describe(count, groups, read, &recorded)
        });
        #[cfg(feature = "diagnostics")]
        stated(list, read);
        for (texture, &(at, says)) in read.textures.iter().zip(&read.says) {
            list.stated(&read.copies[at], texture.sub, texture.layout[1], says);
        }
        let has_side_commands =
            !read.twins.is_empty() || !read.twin_waits.is_empty() || !read.zeroed.is_empty() || !read.copied.is_empty();
        if has_side_commands {
            // Barriers only: a twin copy recorded behind the queued ones
            // still has only barriers behind it (`HostList::twin_out`).
            list.flush_title_barriers();
        }
        if list.has_pending_twin_ins() {
            let mut pooled_discard = false;
            for (t, &(at, _)) in read.textures.iter().zip(&read.says) {
                let copy = &read.copies[at];
                if t.layout.contains(&LAYOUT_UNDEFINED) || t.flags & BARRIER_FLAG_DISCARD != 0 {
                    list.cancel_pending_twin_in_for_discard(copy.id(), t.sub);
                }
                if (t.flags != 0 || t.layout.contains(&LAYOUT_UNDEFINED)) && copy.pooled() {
                    pooled_discard = true;
                }
            }
            if pooled_discard {
                list.flush_pending_twin_ins_pooled();
            }
            for twin in &read.twin_waits {
                list.flush_pending_twin_ins_for_twin(twin.colour.id());
            }
            for (t, &(at, _)) in read.textures.iter().zip(&read.says) {
                let is_out = read.twins.iter().any(|(into, a, _, sub)| !*into && *a == at && *sub == t.sub);
                if !is_out {
                    list.flush_pending_twin_ins_for(read.copies[at].id(), t.sub);
                }
            }
        }
        // An open query may end while its state lock is held. A late
        // plane pass would re-enter that lock via query::outside.
        let defer = read.can_defer_twin_outs() && !list.queries().open();
        let mut pending = Vec::new();
        for (_, at, twin, sub) in read.twins.iter().filter(|t| !t.0) {
            if defer {
                if let Some(mut out) = list.prepare_twin_out(&read.copies[*at], twin, *sub) {
                    out.end_sync = read.textures.iter().zip(&read.says).any(|(t, (a, says))| {
                        a == at && ends_twin_sync(t.layout, t.flags, *says)
                    });
                    pending.push(out);
                }
            } else {
                list.twin_out(&read.copies[*at], twin, *sub);
            }
        }
        // A discard, or a texture taken out of the undefined layout (the
        // alias pool's zeros, a texture sharing memory taken into use),
        // may change what a texture holds without a command: no twin copy
        // recorded ahead of this call is taken as still holding
        // (`REVIVE_TWIN_TRIM`). The copies back above went first.
        if read.textures.iter().any(|t| t.flags != 0 || t.layout.contains(&LAYOUT_UNDEFINED)) {
            list.twin_repeat_clear();
            list.forget_planar_twins();
        }
        let sync_live = list.twin_sync_live();
        let pred_live = crate::resource::twin_predicate();
        if sync_live || pred_live || list.has_twin_undefined() {
            const DEPTH_STENCIL: u32 = 0x2;
            for (t, &(at, says)) in read.textures.iter().zip(&read.says) {
                let copy = &read.copies[at];
                let into = read.twins.iter().any(|(into, a, _, sub)| *into && *a == at && *sub == t.sub);
                if !into
                    && (sync_live || copy.flags() & DEPTH_STENCIL != 0)
                    && ends_twin_sync(t.layout, t.flags, says)
                {
                    list.twin_depth_written(copy, t.sub);
                }
                if says && copy.flags() & DEPTH_STENCIL != 0 {
                    list.twin_clear_undefined(copy, t.sub);
                }
                if (t.flags != 0 || t.layout.contains(&LAYOUT_UNDEFINED)) && copy.pooled() {
                    list.twin_pool_taken();
                }
            }
        }
        if crate::resource::twin_overwrite_skip() && !read.undef_depths.is_empty() {
            for &(at, sub) in &read.undef_depths {
                list.twin_mark_undefined(&read.copies[at], sub);
            }
        }
        if !read.twin_waits.is_empty() {
            list.mark_barrier_work();
            for twin in &read.twin_waits {
                list.holds_twin(twin);
            }
            // SAFETY: `list.list` is open and `list.holds_twin` keeps every twin alive.
            unsafe {
                crate::host::uav_barriers_for(
                    &list.list,
                    read.twin_waits.iter().flat_map(|twin| {
                        std::iter::once(&twin.colour.texture).chain(twin.plane().map(|plane| &plane.texture))
                    }),
                );
            }
        }
        if has_side_commands || !(read.kept.is_empty() && read.textures.is_empty()) {
            list.bump_indirect_epoch();
        }
        if !(read.kept.is_empty() && read.textures.is_empty()) {
            #[cfg(feature = "diagnostics")]
            crate::passes::by(stats::SITE_TITLE);
            if !has_side_commands && coalesce_list_barriers() {
                // Kept for a fold into the submission's prelude while the
                // list holds nothing else (`REVIVE_FOLD_PRELUDES`).
                list.note_barriers(&read.kept, &read.textures);
                list.queue_barriers(&read.kept, &read.textures);
            } else if read.zeroed.is_empty() && read.copied.is_empty() {
                // Barriers only (`HostList::mark_barrier_work`).
                list.mark_barrier_work();
                if pending.is_empty() {
                    record(&list.list7, &read.kept, &read.textures);
                } else {
                    list.defer_twin_outs(pending, Batch::new(&read.kept, &read.textures));
                }
            } else {
                list.mark_work();
                zero_textures(list, read);
            }
            #[cfg(feature = "diagnostics")]
            recorded(list, stats::SITE_TITLE);
        }
        for &at in &read.planar_starts {
            list.begin_planar_twin(read.copies[at].id(), Default::default());
        }
        for (_, at, twin, sub) in read.twins.iter().filter(|t| t.0) {
            list.twin_in(&read.copies[*at], twin, *sub);
        }
        if !read.kept.is_empty() {
            list.note_list_barrier(read.orders_indirect);
        }
        // (The list holds the textures from here: `HostList::stated`.)
        read.textures.clear();
        read.copies.clear();
        read.twins.clear();
        read.twin_waits.clear();
        read.orders_indirect
    })
}

/// A legacy transition of the title's (`ResourceBarrier`) of title texture
/// `resource` from state `before` to `after`, of one subresource or all
/// (`u32::MAX`): the texture barrier between the layouts the specification
/// gives the two states, with every access either holds, recorded as a
/// title entry is ([`title_groups`]). A title texture is driven by
/// enhanced barriers alone.
pub(crate) fn list_transition(
    list: &HostList,
    resource: usize,
    subresource: u32,
    before: u32,
    after: u32,
) {
    let record = TextureRecord {
        sync: [SYNC_ALL, SYNC_ALL],
        access: [ACCESS_COMMON, ACCESS_COMMON],
        layout: [state_layout(before), state_layout(after)],
        resource,
        sub: [subresource, 0, 0, 0, 0, 0],
        flags: 0,
        _pad: 0,
    };
    let group = Group {
        kind: GROUP_TEXTURE,
        count: 1,
        records: std::ptr::from_ref(&record).cast(),
    };
    title_groups(list, 1, std::ptr::from_ref(&group).cast());
}

/// External callers may hand the raw list to an SDK without `mark_work`.
/// Only the title list recorder can use the normal deferred barrier path.
pub(crate) fn title_transition(
    list: &HostList,
    resource: usize,
    subresource: u32,
    before: u32,
    after: u32,
) {
    list_transition(list, resource, subresource, before, after);
    list.flush_pending_twin_ins();
    list.flush_pending_barriers();
}

#[cfg(test)]
pub(crate) fn test_depth_transition(
    list: &HostList,
    resource: usize,
    layout: [u32; 2],
    discard: bool,
) {
    let record = TextureRecord {
        sync: [SYNC_ALL, SYNC_ALL],
        access: layout.map(|l| {
            if l == LAYOUT_UNDEFINED {
                ACCESS_NO_ACCESS
            } else {
                ACCESS_COMMON
            }
        }),
        layout,
        resource,
        sub: WHOLE,
        flags: u32::from(discard),
        _pad: 0,
    };
    let group = Group {
        kind: GROUP_TEXTURE,
        count: 1,
        records: std::ptr::from_ref(&record).cast(),
    };
    title_groups(list, 1, std::ptr::from_ref(&group).cast());
}

/// The title's wait for earlier work (pipeline sync 0x420) on `list`: a
/// global barrier ALL / COMMON to ALL / COMMON.
pub(crate) fn sync_wait(list: &HostList) {
    #[cfg(feature = "diagnostics")]
    crate::passes::by(stats::SITE_SYNC);
    list.note_list_barrier(true);
    if coalesce_list_barriers() {
        list.note_barriers(&[FULL], &[]);
        list.queue_barriers(&[FULL], &[]);
    } else {
        list.mark_work();
        record(&list.list7, &[FULL], &[]);
    }
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_SYNC);
}

/// The title's wait for earlier work as [`sync_wait`] records it, into
/// `list`, a list of ours; the error of its cast to
/// `ID3D12GraphicsCommandList7` if that fails (the host device's lists
/// have the interface, `crate::host` `enhanced_barriers`).
pub(crate) fn sync_on(list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
    record(&list.cast()?, &[FULL], &[]);
    Ok(())
}

/// Global barrier recorded at the start of a hoisted indirect-clamp pre-list,
/// ordering earlier shader UAV writes and prelude buffer copies before the
/// clamp compute shader's SRV reads.
pub(crate) fn clamp_before_on(
    list: &ID3D12GraphicsCommandList,
    compute: bool,
) -> windows::core::Result<()> {
    let g = Global {
        sync: [SYNC_ALL_SHADING | SYNC_COPY, SYNC_COMPUTE_SHADING],
        access: [ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
    };
    let g = if compute { sanitize_compute_global(g) } else { g };
    record(&list.cast()?, &[g], &[]);
    Ok(())
}

/// Global barrier recorded at the end of a hoisted indirect-clamp pre-list,
/// ordering the clamp compute shader's scratch writes before `ExecuteIndirect`.
pub(crate) fn clamp_after_on(list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
    record(&list.cast()?, &[Wait::ClampAfter.global()], &[]);
    Ok(())
}

/// What `crate::barriers` keeps of a host list's draws and barrier calls
/// (`crate::host::HostList::barrier_marks`), for the list numbered `id`
/// ([`HostList::id`]): taken anew when the number is not the list's now.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Marks {
    id: u64,
    /// A key of the target set of the list's last draw, and the barrier
    /// calls recorded since ([`drawn`]).
    targets: u64,
    since_draw: u32,
    /// Barrier calls of any kind recorded into the list ([`recorded`],
    /// [`other_barrier`]).
    calls: u64,
    /// The title's barrier calls ordering execute-indirect after them, and
    /// its syncs 0x420 ([`title_ordered_indirect`]).
    ordering: u64,
    /// The layout the title's barriers in this list last stated of each
    /// texture they named ([`stated`]): of the whole texture, or none where
    /// its last entry named a range of subresources.
    stated: std::collections::HashMap<usize, Option<u32>>,
    /// The uses in this list of textures no barrier of the list had named,
    /// each its texture, the host state the use needs and the use's place
    /// in the code: counted when the list is submitted ([`submitted`]).
    pending: Vec<(usize, u32, (&'static str, u32))>,
}

#[cfg(feature = "diagnostics")]
fn marks(list: &HostList) -> std::sync::MutexGuard<'_, Marks> {
    let mut marks = list.barrier_marks();
    let id = list.id();
    if marks.id != id {
        *marks = Marks { id, ..Default::default() };
    }
    marks
}

/// Diagnostics: the layouts a title call states of its textures are kept
/// for the list ([`Marks::stated`]), for [`used`] and
/// [`submitted`]. (A texture a call names both whole and by a range counts
/// as named by the range: the call's order between the two is not kept.)
#[cfg(feature = "diagnostics")]
fn stated(list: &HostList, read: &Read) {
    if read.told.is_empty() && read.ranged_named.is_empty() {
        return;
    }
    let mut marks = marks(list);
    for &(resource, after) in &read.told {
        marks.stated.insert(resource, Some(after));
    }
    for &resource in &read.ranged_named {
        marks.stated.insert(resource, None);
    }
}

/// The host states a texture in layout `layout` (a `D3D12_BARRIER_LAYOUT`)
/// may be used in, by the enhanced barriers specification's table of the
/// accesses each layout is compatible with: shader reads 0x40 | 0x80, depth
/// read 0x20 and write 0x10, render target 0x4, unordered access 0x8, copy
/// destination 0x400 and source 0x800, resolve destination 0x1000 and
/// source 0x2000; as the host has the title's layout ([`side`]). A layout
/// not in the table holds none.
#[cfg(feature = "diagnostics")]
fn layout_holds(layout: u32) -> u32 {
    const SHADER: u32 = 0x40 | 0x80;
    match layout {
        // COMMON; GENERIC_READ.
        0 => SHADER | 0x400 | 0x800,
        1 => SHADER | 0x800,
        // RENDER_TARGET, UNORDERED_ACCESS, DEPTH_STENCIL_WRITE and _READ,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST, RESOLVE_SOURCE and _DEST.
        2 => 0x4,
        3 => 0x8,
        4 => 0x10 | 0x20,
        5 => 0x20,
        // SHADER_RESOURCE widens to GENERIC_READ + COPY_SOURCE by default;
        // with REVIVE_KEEP_SRV_LAYOUT=1 it keeps DCC/HTILE intact and brackets
        // layer copies explicitly via `bracket` / `bracket_in_list`.
        6 => if keep_srv_layout() { SHADER } else { SHADER | 0x800 },
        7 => 0x800,
        8 => 0x400,
        9 => 0x2000,
        10 => 0x1000,
        // The back buffer handed to the display: the common layout on the
        // host ([`side`]).
        31 => SHADER | 0x400 | 0x800,
        // Queue-specific layouts (Direct 18..=23, Compute 24..=29). Only direct
        // generic read also holds depth reads and resolve source.
        18 | 24 => SHADER | 0x400 | 0x800 | 0x8,
        19 => SHADER | 0x800 | 0x20 | 0x2000,
        25 => SHADER | 0x800,
        20 | 26 => 0x8,
        21 | 27 => SHADER,
        22 | 28 => 0x800,
        23 | 29 => 0x400,
        _ => 0,
    }
}

/// Diagnostics: a command of the title's in `list` uses title texture
/// `resource` in a way that needs host state `wanted` (the legacy state of
/// the use: a target, a depth target read or written, a shader's read or
/// unordered access, a copy's or resolve's side), at `at` in the code.
/// Counted by what the title's own barriers said of the texture
/// ([`stats::Moved`]): the layer records no layout change for the use, so
/// the layout the title states must hold it. With a barrier of the texture
/// in the list already, by that; else when the list is submitted
/// ([`submitted`]), by the barriers of the lists submitted before it: the
/// title states a list's first use of a texture in a list of its own,
/// recorded when the lists are submitted and submitted ahead of them
/// (`gctx_barrier_record_transition`'s first uses).
#[cfg(feature = "diagnostics")]
pub(crate) fn used(list: &HostList, resource: usize, wanted: u32, at: &'static std::panic::Location<'static>) {
    use stats::Moved;
    let site = (at.file(), at.line());
    let said = {
        let mut marks = marks(list);
        let Some(&said) = marks.stated.get(&resource) else {
            marks.pending.push((resource, wanted, site));
            return;
        };
        said
    };
    count_move(said, wanted, site, [Moved::Stated, Moved::Other, Moved::Ranged]);
}

/// Diagnostics: `list` is submitted, in the title's order. Its uses of
/// textures no barrier of its own had named ([`used`]) are counted
/// by what the lists submitted before it said, and what its own barriers
/// say is kept for the lists after it ([`stats::NAMED`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn submitted(list: &HostList) {
    use stats::Moved;
    let (pending, stated) = {
        let mut marks = marks(list);
        let stated: Vec<(usize, Option<u32>)> = marks.stated.iter().map(|(&r, &s)| (r, s)).collect();
        (std::mem::take(&mut marks.pending), stated)
    };
    if pending.is_empty() && stated.is_empty() {
        return;
    }
    let said: Vec<Option<Option<u32>>> = {
        let mut named = stats::NAMED.lock().unwrap_or_else(|e| e.into_inner());
        let named = named.get_or_insert_with(Default::default);
        let said = pending.iter().map(|p| named.get(&p.0).copied()).collect();
        named.extend(stated);
        said
    };
    for (&(_, wanted, site), said) in pending.iter().zip(said) {
        match said {
            Some(said) => count_move(said, wanted, site, [Moved::EarlierStated, Moved::EarlierOther, Moved::EarlierRanged]),
            None => count_move(None, wanted, site, [Moved::Never; 3]),
        }
    }
}

/// One use counted ([`stats::MOVED`]): `said`, the layout
/// the title's last barrier left the whole texture in (none: it named a
/// range), holds host state `wanted`, does not, or is none, as `classes`.
#[cfg(feature = "diagnostics")]
fn count_move(said: Option<u32>, wanted: u32, site: (&'static str, u32), classes: [stats::Moved; 3]) {
    // (The common state, no bit: held by the common layouts alone.)
    let holds = |layout: u32| {
        if wanted == 0 { matches!(layout, 0 | 18 | 24) } else { layout_holds(layout) & wanted == wanted }
    };
    let class = match said {
        Some(layout) if holds(layout) => classes[0],
        Some(layout) => {
            let mut other = stats::MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner());
            *other.get_or_insert_with(Default::default).entry((layout, wanted)).or_insert(0) += 1;
            classes[1]
        }
        None => classes[2],
    };
    let mut moved = stats::MOVED.lock().unwrap_or_else(|e| e.into_inner());
    moved.get_or_insert_with(Default::default).entry(site).or_insert([0; 7])[class as usize] += 1;
}

/// A host barrier call of site `site` was recorded into `list`.
#[cfg(feature = "diagnostics")]
pub(crate) fn recorded(list: &HostList, site: usize) {
    stats::add(site, 1);
    let mut marks = marks(list);
    marks.since_draw += 1;
    marks.calls += 1;
}

/// A barrier call of no site above was recorded into `list` (the title's
/// legacy barriers): for [`epochs`] only.
#[cfg(feature = "diagnostics")]
pub(crate) fn other_barrier(list: &HostList) {
    marks(list).calls += 1;
}

/// A title barrier call with an entry ordering execute-indirect after it,
/// or a sync 0x420, was recorded into `list`: for [`epochs`].
#[cfg(feature = "diagnostics")]
pub(crate) fn title_ordered_indirect(list: &HostList) {
    marks(list).ordering += 1;
}

/// The barrier calls of any kind recorded into `list` so far, and the
/// title's calls ordering execute-indirect ([`Marks`]): what
/// `crate::draw::State`'s count of unordered views compares.
#[cfg(feature = "diagnostics")]
pub(crate) fn epochs(list: &HostList) -> (u64, u64) {
    let marks = marks(list);
    (marks.calls, marks.ordering)
}

/// A draw into the target set `targets` (a key of its handles) is
/// recorded into `list`: the barrier calls recorded since the list's last
/// draw into the same set are counted (each may end a render pass that
/// the draws could have shared).
#[cfg(feature = "diagnostics")]
pub(crate) fn drawn(list: &HostList, targets: u64) {
    let mut marks = marks(list);
    if marks.targets == targets {
        stats::add(stats::BETWEEN_DRAWS, u64::from(marks.since_draw));
    }
    marks.targets = targets;
    marks.since_draw = 0;
}

/// What orders the record of an indirect execution of the title's own
/// record on the host (counted).
#[cfg(feature = "diagnostics")]
pub(crate) enum Execution {
    /// Unclamped, the record in an unordered access range bound earlier in
    /// its host list; whether a title barrier ordering execute-indirect
    /// stands after the last such bind.
    Bound(bool),
    /// Unclamped, the record bound as a UAV nowhere earlier in its host
    /// list (written in another list, or not by a shader).
    Elsewhere,
    /// Clamped (the clamp reads the record in a shader).
    Clamped,
}

/// An indirect execution of the title's record, `first` of its host list.
#[cfg(feature = "diagnostics")]
pub(crate) fn execution(e: Execution, first: bool) {
    stats::add(
        match e {
            Execution::Bound(true) => stats::INDIRECT_BOUND_ORDERED,
            Execution::Bound(false) => stats::INDIRECT_BOUND_OPEN,
            Execution::Elsewhere => stats::INDIRECT_ELSEWHERE,
            Execution::Clamped => stats::INDIRECT_CLAMPED,
        },
        1,
    );
    if first {
        stats::add(stats::INDIRECT_FIRST, 1);
    }
}

/// A command binding an unordered access view that a command which may
/// store bound earlier in its host list, with no barrier call between
/// (`indirect`: an indirect execution), counted.
#[cfg(feature = "diagnostics")]
pub(crate) fn unordered(indirect: bool) {
    stats::add(if indirect { stats::UNORDERED_INDIRECT } else { stats::UNORDERED_OTHER }, 1);
}

/// A pipeline sync of the title's: vt+0x418 (`cache`, a cache write-back
/// or invalidate) or vt+0x420 (a wait for earlier work), counted and noted.
#[cfg(feature = "diagnostics")]
pub(crate) fn sync_seen(list: &HostList, cache: bool, flags: u32, control: u32, recorded: &str) {
    stats::add(if cache { stats::SYNC_418 } else { stats::SYNC_420 }, 1);
    list.note_op(|| {
        format!(
            "pipeline sync {} flags {flags:#x} control {control:#x}: {recorded}",
            if cache { "0x418 (caches)" } else { "0x420 (wait for earlier work)" }
        )
    });
}

#[cfg(feature = "diagnostics")]
pub(crate) mod stats {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::Global;

    pub(crate) const CALLS: usize = 0;
    pub(crate) const BUFFER_ENTRIES: usize = 1;
    pub(crate) const TEXTURE_ENTRIES: usize = 2;
    pub(crate) const PASSED: usize = 3;
    pub(crate) const DROPPED_BEFORE: usize = 4;
    pub(crate) const DROPPED_AFTER: usize = 5;
    pub(crate) const EMPTY_CALLS: usize = 6;
    pub(crate) const UNKNOWN_GROUPS: usize = 7;
    pub(crate) const UNKNOWN_VALUES: usize = 8;
    pub(crate) const CALLS_ORDERING_INDIRECT: usize = 9;
    pub(crate) const INDIRECT_FIRST: usize = 10;
    pub(crate) const INDIRECT_BOUND_ORDERED: usize = 11;
    pub(crate) const INDIRECT_BOUND_OPEN: usize = 12;
    pub(crate) const INDIRECT_ELSEWHERE: usize = 13;
    pub(crate) const INDIRECT_CLAMPED: usize = 14;
    pub(crate) const SITE_TITLE: usize = 15;
    pub(crate) const SITE_COPY_BEFORE: usize = 16;
    pub(crate) const SITE_COPY_BETWEEN: usize = 17;
    pub(crate) const SITE_COPY_AFTER: usize = 18;
    pub(crate) const SITE_DUMP: usize = 19;
    pub(crate) const SITE_SYNC: usize = 20;
    pub(crate) const BETWEEN_DRAWS: usize = 21;
    pub(crate) const SYNC_418: usize = 22;
    pub(crate) const SYNC_420: usize = 23;
    pub(crate) const SITE_CLAMP_AFTER: usize = 24;
    pub(crate) const UNORDERED_INDIRECT: usize = 25;
    pub(crate) const UNORDERED_OTHER: usize = 26;
    pub(crate) const ANY_ACCESS: usize = 27;
    pub(crate) const TEXTURES_PASSED: usize = 28;
    pub(crate) const TEXTURES_REFUSED: usize = 29;
    pub(crate) const BRACKETS: usize = 30;
    pub(crate) const TWINS_IN: usize = 31;
    pub(crate) const TWINS_OUT: usize = 32;
    pub(crate) const TWINS_NOT: usize = 33;
    pub(crate) const SITE_WINDOW_VISIBILITY: usize = 34;
    pub(crate) const SITE_WINDOW_MASK: usize = 35;
    pub(crate) const SITE_CLAMP_BEFORE: usize = 36;
    const COUNTERS: usize = 37;

    static COUNT: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];
    /// Entries by their four values (all read, kept or not).
    pub(crate) static PAIRS: Mutex<Option<HashMap<Global, u64>>> = Mutex::new(None);
    /// Buffer entries by the object they name.
    pub(crate) static OBJECTS: Mutex<Option<HashMap<usize, u64>>> = Mutex::new(None);

    pub(crate) fn add(c: usize, n: u64) {
        COUNT[c].fetch_add(n, Relaxed);
    }

    /// What the title's barriers said of a texture a command of the
    /// title's uses (`super::used`). The last one in the same list: left the
    /// whole texture in a layout that holds the use; in one that does not;
    /// named a range of its subresources. With none in the list yet, the
    /// last one of the lists submitted before it (`super::submitted`), the
    /// same three. Or no barrier of the title's in a list submitted before
    /// named the texture.
    #[derive(Clone, Copy)]
    pub(crate) enum Moved {
        Stated = 0,
        Other = 1,
        Ranged = 2,
        EarlierStated = 3,
        EarlierOther = 4,
        EarlierRanged = 5,
        Never = 6,
    }
    /// The uses by their place in the code and [`Moved`].
    pub(crate) static MOVED: Mutex<Option<HashMap<(&'static str, u32), [u64; 7]>>> = Mutex::new(None);
    /// Those of [`Moved::Other`] and [`Moved::EarlierOther`] by the
    /// title's layout and the host state the use needs.
    pub(crate) static MOVED_OTHER: Mutex<Option<HashMap<(u32, u32), u64>>> = Mutex::new(None);
    /// The textures a title barrier named in a list submitted so far, each
    /// with the layout the last one left the whole of it in (none: it named
    /// a range), in the order of submission. By the resource object's
    /// address: one made again at an address has what was said of the one
    /// before.
    pub(crate) static NAMED: Mutex<Option<HashMap<usize, Option<u32>>>> = Mutex::new(None);

    /// The barrier lines of the diagnostics report, per frame.
    pub(crate) fn report(frames: f64) {
        let c: Vec<f64> = COUNT.iter().map(|a| a.swap(0, Relaxed) as f64 / frames).collect();
        let pairs = PAIRS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut objects: Vec<(usize, u64)> = objects.into_iter().collect();
        objects.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let most = objects.first().map_or_else(
            || "none".to_owned(),
            |&(object, n)| {
                let size = crate::resource::buffer_bytes(object as crate::object::This)
                    .map_or_else(|| "not a title buffer now".to_owned(), |(_, size)| format!("{size:#x} bytes"));
                format!("{:.1} name the most-named object {object:#x} ({size})", n as f64 / frames)
            },
        );
        let others: u64 = objects.iter().skip(1).map(|&(_, n)| n).sum();
        tracing::debug!(
            "  title barriers per frame: {:.1} calls ({:.1} with nothing passed to the host, {:.1} with an entry \
             ordering execute-indirect after it); entries {:.1} buffer, {:.1} texture; of the buffer entries {:.1} \
             kept as global barriers ({:.1} of them given any access, their pair being none a global barrier takes), \
             dropped {:.1} with SyncBefore NONE and {:.1} with SyncAfter NONE; of the texture entries {:.1} passed as \
             texture barriers on their host textures and {:.1} not (the host refused the texture; must be 0); {:.1} \
             groups of an unknown type or count and {:.1} entries with a value outside the title's mappings, each \
             made a full barrier; of the buffer entries {most}, {:.1} name {} other objects",
            c[CALLS],
            c[EMPTY_CALLS],
            c[CALLS_ORDERING_INDIRECT],
            c[BUFFER_ENTRIES],
            c[TEXTURE_ENTRIES],
            c[PASSED],
            c[ANY_ACCESS],
            c[DROPPED_BEFORE],
            c[DROPPED_AFTER],
            c[TEXTURES_PASSED],
            c[TEXTURES_REFUSED],
            c[UNKNOWN_GROUPS],
            c[UNKNOWN_VALUES],
            others as f64 / frames,
            objects.len().saturating_sub(1),
        );
        tracing::debug!(
            "  the layer's own on title textures per frame: {:.1} subresource ranges taken to a copy layout and back at \
             a submission (uploads, the copy back, the capture, the present); at the title's barriers of depth \
             textures with a colour twin, {:.1} twins given what the depth texture holds (entering UNORDERED_ACCESS) \
             and {:.1} depth textures what the twin holds (leaving it), {:.1} not given (a range of a depth texture \
             with a stencil plane; must be 0)",
            c[BRACKETS],
            c[TWINS_IN],
            c[TWINS_OUT],
            c[TWINS_NOT],
        );
        {
            let moved = MOVED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let other = MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let mut sites: Vec<((&'static str, u32), [u64; 7])> = moved.into_iter().collect();
            sites.sort_by_key(|(_, n)| std::cmp::Reverse(n.iter().sum::<u64>()));
            let mut all = [0u64; 7];
            for (_, n) in &sites {
                for (a, n) in all.iter_mut().zip(n) {
                    *a += n;
                }
            }
            let per = |n: u64| n as f64 / frames;
            let row = |n: &[u64; 7]| {
                let n: Vec<String> = n.iter().map(|&n| format!("{:.1}", per(n))).collect();
                n.join(" / ")
            };
            let by_site: Vec<String> = sites
                .iter()
                .take(16)
                .map(|((file, line), n)| format!("{}:{line} {}", file.rsplit(['/', '\\']).next().unwrap_or(file), row(n)))
                .collect();
            let mut other: Vec<((u32, u32), u64)> = other.into_iter().collect();
            other.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
            let other: Vec<String> = other
                .iter()
                .take(8)
                .map(|((layout, wanted), n)| {
                    format!("layout {} for state {wanted:#x} {:.1}", super::layout_name(*layout), per(*n))
                })
                .collect();
            tracing::debug!(
                "  uses of title textures by the title's commands per frame (once a list and texture and kind of use), by \
                 what the title's barriers said of the texture (its last one in the same list left the whole texture \
                 in a layout that holds the use / in one that does not / named a range of it / none in the list yet, \
                 and the last one of the lists submitted before it left it in a layout that holds the use / in one \
                 that does not / named a range of it / no title barrier submitted before named it: a texture the \
                 title does not track, in the common layout): {} in all; by the use's place in the code: {}; those \
                 in a layout that does not hold the use (must be none): {}",
                row(&all),
                by_site.join("; "),
                if other.is_empty() { "none".to_owned() } else { other.join(", ") },
            );
        }
        let mut pairs: Vec<(Global, u64)> = pairs.into_iter().collect();
        pairs.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let all = pairs.len();
        let top: Vec<String> =
            pairs.iter().take(10).map(|(g, n)| format!("{} {:.1}", g.text(), *n as f64 / frames)).collect();
        tracing::debug!(
            "  title barrier entries per frame by their values, the ten most frequent of {all}: {}",
            top.join(", ")
        );
        tracing::debug!(
            "  indirect executions of the title's own record per frame, by what orders the record: {:.1} unclamped \
             with the record in a UAV range bound earlier in its host list, {:.1} of them with a title barrier \
             ordering execute-indirect after the last such bind and {:.1} with none; {:.1} unclamped with the record \
             bound as a UAV nowhere earlier in its host list (written in another list or not by a shader: the dump's \
             scan places them); {:.1} clamped; {:.1} the first of their host list",
            c[INDIRECT_BOUND_ORDERED] + c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_BOUND_ORDERED],
            c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_ELSEWHERE],
            c[INDIRECT_CLAMPED],
            c[INDIRECT_FIRST],
        );
        tracing::debug!(
            "  commands per frame binding an unordered access view that a command which may store bound earlier in \
             the same host list, with no barrier call between: {:.1} indirect executions, {:.1} draws and dispatches \
             (views: textures by resource, buffers by title range, root views by address and set size, a table \
             entry's first view; views a program picks from the heap by index are not seen)",
            c[UNORDERED_INDIRECT],
            c[UNORDERED_OTHER],
        );
        tracing::debug!(
            "  host barrier calls per frame by site: {:.1} for the title's groups, {:.1} before, {:.1} between and \
             {:.1} after copies on the card, {:.1} before the dump's copies, {:.1} for pipeline syncs, {:.1} before and \
             {:.1} after a clamp, {:.1} after the window visibility dispatch, {:.1} before distant window draws; {:.1} of these between \
             two draws of one target set in a host list (an upper bound on the render passes they end); pipeline \
             syncs seen: {:.1} 0x420, {:.1} 0x418",
            c[SITE_TITLE],
            c[SITE_COPY_BEFORE],
            c[SITE_COPY_BETWEEN],
            c[SITE_COPY_AFTER],
            c[SITE_DUMP],
            c[SITE_SYNC],
            c[SITE_CLAMP_BEFORE],
            c[SITE_CLAMP_AFTER],
            c[SITE_WINDOW_VISIBILITY],
            c[SITE_WINDOW_MASK],
            c[BETWEEN_DRAWS],
            c[SYNC_420],
            c[SYNC_418],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_before_and_after_waits_are_legal_on_direct_and_compute_lists() {
        for w in [Wait::ClampBefore, Wait::ClampAfter] {
            let direct = w.global();
            assert!(direct.global_takes(), "direct global_takes failed for {direct:?}");
            let compute = sanitize_compute_global(direct);
            assert!(compute.global_takes(), "compute global_takes failed for {compute:?}");
            assert_eq!(compute.sync[0] & !SYNC_COMPUTE_LEGAL, 0);
            assert_eq!(compute.sync[1] & !SYNC_COMPUTE_LEGAL, 0);
        }
    }

    #[test]
    fn only_read_layouts_keep_a_twin_in_step() {
        assert!(!ends_twin_sync([LAYOUT_COMMON, LAYOUT_GENERIC_READ], 0, false));
        assert!(!ends_twin_sync([LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_READ], 0, false));
        for to in [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_COPY_DEST, LAYOUT_RESOLVE_DEST] {
            assert!(ends_twin_sync([LAYOUT_COMMON, to], 0, written_layout(to)));
        }
        for to in [LAYOUT_COMMON, 18, 24] {
            assert!(ends_twin_sync([LAYOUT_GENERIC_READ, to], 0, false));
        }
        assert!(ends_twin_sync([LAYOUT_UNDEFINED, LAYOUT_GENERIC_READ], 0, false));
        assert!(ends_twin_sync([LAYOUT_GENERIC_READ, LAYOUT_GENERIC_READ], 1, false));
    }

    #[test]
    fn readback_brackets_only_flattened_subresource_zero() {
        let pair = readback_pair(std::ptr::null_mut(), LAYOUT_UNORDERED_ACCESS)
            .expect("UAV needs a copy-source layout");

        for b in &pair {
            assert_eq!(b.sub, [0; 6]);
            assert!(subresource_in_range([5, 3, 1], b.sub, 0));
            assert!(!subresource_in_range([5, 3, 1], b.sub, 1));
            assert!(!subresource_in_range([5, 3, 1], b.sub, 5));
        }

        assert_eq!(pair[0].layout, [LAYOUT_UNORDERED_ACCESS, LAYOUT_DIRECT_COPY_SOURCE]);
        assert_eq!(pair[1].layout, [LAYOUT_DIRECT_COPY_SOURCE, LAYOUT_UNORDERED_ACCESS]);

        assert!(readback_pair(std::ptr::null_mut(), LAYOUT_COPY_SOURCE).is_none());
    }

    #[test]
    fn readback_bracket_preserves_compute_legal_layouts() {
        let mut pair = readback_pair(std::ptr::null_mut(), LAYOUT_UNORDERED_ACCESS).unwrap();

        sanitize_compute_textures(&mut pair);

        assert_eq!(pair[0].layout, [LAYOUT_UNORDERED_ACCESS, LAYOUT_COPY_SOURCE]);
        assert_eq!(pair[1].layout, [LAYOUT_COPY_SOURCE, LAYOUT_UNORDERED_ACCESS]);
        assert_eq!(pair[0].sub, [0; 6]);
        assert_eq!(pair[1].sub, [0; 6]);
    }

    // Ported from victory-bogdy V2.7.0 (GPL-3.0-only), BOGDY_AMD_NIGHT_BARRIER's tests.
    #[test]
    fn should_order_the_window_visibility_writes_only_when_the_night_window_barrier_is_on() {
        let wait = Wait::after_compute("a1f6cdf8874960a9", true);
        assert!(wait == Some(Wait::WindowVisibility));
        let order = Wait::WindowVisibility.global();
        assert!(order.global_takes() && order.orders_indirect());
        assert_eq!(order.sync, [SYNC_COMPUTE_SHADING, SYNC_ALL]);
        assert_eq!(order.access, [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON]);
        // Valid as it is on a compute list too.
        assert!(sanitize_compute_global(order) == order);
        // Off: no wait; another program: no wait.
        assert!(Wait::after_compute("a1f6cdf8874960a9", false).is_none());
        assert!(Wait::after_compute("577248728544d74b", true).is_none());
        assert!(Wait::after_compute("A1F6CDF8874960A9", true).is_none(), "the hash is logged lowercase");
    }

    #[test]
    fn window_mask_wait_covers_indirect_and_shader_reads() {
        use windows::Win32::Graphics::Direct3D12::*;

        let order = Wait::WindowMask.global();
        assert!(order.orders_indirect() && order.global_takes());
        let readers = D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0 | D3D12_BARRIER_SYNC_ALL_SHADING.0;
        assert_eq!(
            order.sync,
            [D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32, readers as u32]
        );
        let reads =
            D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT.0 | D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0;
        assert_eq!(
            order.access,
            [D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0 as u32, reads as u32]
        );
    }

    #[test]
    fn should_keep_the_night_window_barrier_on_unless_turned_off() {
        assert!(night_window_barrier_for(None));
        for v in ["1", "on", " ON ", "true", "yes", "", "2"] {
            assert!(night_window_barrier_for(Some(v)), "{v:?}");
        }
        for v in ["0", "off", " OFF ", "false", "FALSE", "no"] {
            assert!(!night_window_barrier_for(Some(v)), "{v:?}");
        }
    }

    #[test]
    fn copy_source_holds_only_compatible_layouts() {
        for layout in [LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_COPY_SOURCE, LAYOUT_DIRECT_GENERIC_READ] {
            assert!(holds(layout, ACCESS_COPY_SOURCE), "layout {layout} should allow COPY_SOURCE");
        }
        for layout in [
            LAYOUT_RENDER_TARGET,
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_COPY_DEST,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_UNDEFINED,
        ] {
            assert!(!holds(layout, ACCESS_COPY_SOURCE), "layout {layout} must be bracketed before COPY_SOURCE");
        }
    }

    #[test]
    fn multi_subresource_nonzero_mip_and_slice_layouts_require_copy_source_bracket() {
        // 3 mips * 2 array slices * 1 plane = 6 subresources.
        let shape = [3, 2, 1];
        // Subresource index = mip + slice * mips.
        // Start in LAYOUT_COMMON, then transition mip 2 slice 0 (idx 2) to RENDER_TARGET,
        // and slice 1 all mips (idx 3..=5) via range barrier to SHADER_RESOURCE.
        let entries = [
            ([2, 0, 0, 0, 0, 0], LAYOUT_RENDER_TARGET),
            ([0, 3, 1, 1, 0, 1], LAYOUT_SHADER_RESOURCE),
            ([1, 1, 1, 1, 0, 1], LAYOUT_UNORDERED_ACCESS),
        ];
        assert_eq!(resolve_subresource_layout_sourced(shape, LAYOUT_COMMON, entries, 0), Some((LAYOUT_COMMON, false)));
        assert_eq!(resolve_subresource_layout_sourced(shape, LAYOUT_COMMON, entries, 2), Some((LAYOUT_RENDER_TARGET, true)));
        assert_eq!(resolve_subresource_layout_sourced(shape, LAYOUT_COMMON, entries, 3), Some((LAYOUT_SHADER_RESOURCE, true)));
        assert_eq!(resolve_subresource_layout_sourced(shape, LAYOUT_COMMON, entries, 4), Some((LAYOUT_UNORDERED_ACCESS, true)));
        assert_eq!(resolve_subresource_layout_sourced(shape, LAYOUT_COMMON, entries, 5), Some((LAYOUT_SHADER_RESOURCE, true)));
        assert_eq!(resolve_subresource_layout_sourced(shape, LAYOUT_COMMON, entries, 6), None);
        assert_eq!(resolve_subresource_layout_sourced(shape, LAYOUT_COMMON, entries, u32::MAX), None);
    }

    #[test]
    fn title_copy_brackets_shader_resource_and_in_list_write_layouts_only() {
        // Layouts already compatible with COPY_SOURCE never emit brackets.
        for layout in [LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_COPY_SOURCE, LAYOUT_DIRECT_GENERIC_READ] {
            assert!(!needs_title_copy_bracket(layout, false));
            assert!(!needs_title_copy_bracket(layout, true));
        }
        // SHADER_RESOURCE (and DIRECT_SHADER_RESOURCE = 21) always bracket even from submitted state
        // because PR #110 preserves DCC instead of promoting SHADER_RESOURCE to GENERIC_READ.
        for layout in [LAYOUT_SHADER_RESOURCE, 21] {
            assert!(needs_title_copy_bracket(layout, false));
            assert!(needs_title_copy_bracket(layout, true));
        }
        // Write layouts bracket when explicitly entered in the current command list,
        // but do not guess from stale submitted state when in_list has no barrier.
        for layout in [LAYOUT_RENDER_TARGET, LAYOUT_UNORDERED_ACCESS, LAYOUT_COPY_DEST] {
            assert!(!needs_title_copy_bracket(layout, false));
            assert!(needs_title_copy_bracket(layout, true));
        }
        // UNDEFINED is never guessed as a title copy bracket.
        assert!(!needs_title_copy_bracket(LAYOUT_UNDEFINED, false));
        assert!(!needs_title_copy_bracket(LAYOUT_UNDEFINED, true));
    }

    #[test]
    #[ignore = "hardware D3D12 Debug Layer validation"]
    fn copy_dcc_barriers_validate_on_hardware_with_debug_layer() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
        use windows::core::Interface;

        // Enable the D3D12 Debug Layer before creating the test device.
        let mut debug: Option<ID3D12Debug> = None;
        // SAFETY: standard D3D12 debug interface query.
        if unsafe { D3D12GetDebugInterface(&mut debug) }.is_err() {
            eprintln!("D3D12 Debug Layer unavailable on this machine; skipping");
            return;
        }
        if let Some(d) = debug {
            unsafe { d.EnableDebugLayer() };
        }

        let mut device: Option<ID3D12Device10> = None;
        // SAFETY: create default hardware D3D12Device10 for Enhanced Barriers validation.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.unwrap();
        let device = device.unwrap();
        let info_queue: Option<ID3D12InfoQueue> = device.cast().ok();
        if let Some(iq) = &info_queue {
            unsafe { iq.ClearStoredMessages() };
        }

        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList7 = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .unwrap();

            // Multi-mip, multi-slice RGBA8 render target + UAV texture (3 mips x 2 slices = 6 subresources).
            let tex_desc = D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 64,
                Height: 64,
                DepthOrArraySize: 2,
                MipLevels: 3,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let clear = [64.0 / 255.0, 128.0 / 255.0, 192.0 / 255.0, 1.0];
            let opt_clear = D3D12_CLEAR_VALUE {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Anonymous: D3D12_CLEAR_VALUE_0 { Color: clear },
            };
            let default_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let mut src_tex: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource3(
                    &default_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &tex_desc,
                    D3D12_BARRIER_LAYOUT_COMMON,
                    Some(&opt_clear),
                    None,
                    None,
                    &mut src_tex,
                )
                .unwrap();
            let src_tex = src_tex.unwrap();

            let mut dst_tex: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource3(
                    &default_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &tex_desc,
                    D3D12_BARRIER_LAYOUT_COPY_DEST,
                    Some(&opt_clear),
                    None,
                    None,
                    &mut dst_tex,
                )
                .unwrap();
            let dst_tex = dst_tex.unwrap();

            // Readback buffer big enough for mip 0 (64x64x4 = 16 KiB, row pitch 256).
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total_bytes = 0u64;
            device.GetCopyableFootprints1(&tex_desc, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total_bytes));
            let rb_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let rb_desc = D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: total_bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut rb_buf: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource3(
                    &rb_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &rb_desc,
                    D3D12_BARRIER_LAYOUT_UNDEFINED,
                    None,
                    None,
                    None,
                    &mut rb_buf,
                )
                .unwrap();
            let rb_buf = rb_buf.unwrap();

            // RTV heap to clear mip 0 slice 0 and mip 2 slice 0 (subresource 2) — triggers RDNA4 fast-clear/DCC.
            let rtv_heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 2,
                    ..Default::default()
                })
                .unwrap();
            let rtv_step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            let rtv0 = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            let rtv2 = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv0.ptr + rtv_step };
            for (mip, handle) in [(0u32, rtv0), (2u32, rtv2)] {
                let rtv = D3D12_RENDER_TARGET_VIEW_DESC {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2DARRAY,
                    Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                        Texture2DArray: D3D12_TEX2D_ARRAY_RTV {
                            MipSlice: mip,
                            FirstArraySlice: 0,
                            ArraySize: 1,
                            PlaneSlice: 0,
                        },
                    },
                };
                device.CreateRenderTargetView(&src_tex, Some(&rtv), handle);
            }

            // Transition whole texture COMMON -> RENDER_TARGET and clear with a distinct non-black color.
            let to_rt = Texture {
                sync: [SYNC_NONE, SYNC_RENDER_TARGET],
                access: [ACCESS_NO_ACCESS, ACCESS_RENDER_TARGET],
                layout: [LAYOUT_COMMON, LAYOUT_RENDER_TARGET],
                resource: src_tex.as_raw(),
                sub: WHOLE,
                flags: 0,
            };
            record_textures7(&list, &[to_rt]);
            list.ClearRenderTargetView(rtv0, &clear, None);
            list.ClearRenderTargetView(rtv2, &clear, None);

            // 1) Copy subresource 2 directly from RENDER_TARGET using our `around` bracket (like copy_into_block).
            let [to_copy2, back_rt2] = around(&src_tex, [2, 0, 0, 0, 0, 0], LAYOUT_RENDER_TARGET, ACCESS_COPY_SOURCE);
            record_textures7(&list, &[to_copy2]);
            let dst_sub2 = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&dst_tex),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 2 },
            };
            let src_sub2 = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&src_tex),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 2 },
            };
            list.CopyTextureRegion(&dst_sub2, 0, 0, 0, &src_sub2, None);
            record_textures7(&list, &[back_rt2]);

            // 2) Transition whole texture RENDER_TARGET -> SHADER_RESOURCE (DCC stays compressed on RDNA4!),
            // then copy subresource 0 into readback buffer using our `around` bracket (like bracket_title_copy).
            let to_sr = Texture {
                sync: [SYNC_RENDER_TARGET, SYNC_ALL_SHADING],
                access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
                layout: [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
                resource: src_tex.as_raw(),
                sub: WHOLE,
                flags: 0,
            };
            record_textures7(&list, &[to_sr]);
            let [to_copy0, back_sr0] = around(&src_tex, [0, 0, 0, 0, 0, 0], LAYOUT_SHADER_RESOURCE, ACCESS_COPY_SOURCE);
            record_textures7(&list, &[to_copy0]);
            let dst_rb = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&rb_buf),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            let src_sub0 = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&src_tex),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&dst_rb, 0, 0, 0, &src_sub0, None);
            record_textures7(&list, &[back_sr0]);

            // 3) CopyResource across whole texture from SHADER_RESOURCE using `around(..., WHOLE, ...)`.
            let [to_copy_all, back_sr_all] = around(&src_tex, WHOLE, LAYOUT_SHADER_RESOURCE, ACCESS_COPY_SOURCE);
            record_textures7(&list, &[to_copy_all]);
            list.CopyResource(&dst_tex, &src_tex);
            record_textures7(&list, &[back_sr_all]);

            list.Close().unwrap();
            let base: ID3D12CommandList = list.cast().unwrap();
            queue.ExecuteCommandLists(&[Some(base)]);
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::hint::spin_loop();
            }

            // Verify every single readback pixel in mip 0 matches the exact clear color (no DCC black tiles!).
            let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            rb_buf.Map(0, None, Some(&mut ptr)).unwrap();
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), total_bytes as usize);
            let pitch = footprint.Footprint.RowPitch as usize;
            for y in 0..64usize {
                for x in 0..64usize {
                    let off = y * pitch + x * 4;
                    let px = &bytes[off..off + 4];
                    assert_eq!(px, &[64, 128, 192, 255], "DCC/copy mismatch at ({x}, {y}): got {px:?}");
                }
            }
            rb_buf.Unmap(0, None);

            assert!(device.GetDeviceRemovedReason().is_ok(), "device removed during copy barrier test");
            if let Some(iq) = &info_queue {
                let count = iq.GetNumStoredMessages();
                let mut errors = Vec::new();
                for i in 0..count {
                    let mut len = 0usize;
                    let _ = iq.GetMessage(i, None, &mut len);
                    let mut buf = vec![0u8; len];
                    if iq.GetMessage(i, Some(buf.as_mut_ptr().cast()), &mut len).is_ok() {
                        let msg = &*(buf.as_ptr().cast::<D3D12_MESSAGE>());
                        if matches!(
                            msg.Severity,
                            D3D12_MESSAGE_SEVERITY_CORRUPTION
                                | D3D12_MESSAGE_SEVERITY_ERROR
                                | D3D12_MESSAGE_SEVERITY_WARNING
                        ) {
                            let text = std::ffi::CStr::from_ptr(msg.pDescription.cast()).to_string_lossy().into_owned();
                            errors.push(format!("[{:?} id={}] {text}", msg.Severity, msg.ID.0));
                        }
                    }
                }
                assert!(errors.is_empty(), "D3D12 Debug Layer reported issues:\n{}", errors.join("\n"));
            }
        }
    }

    #[test]
    fn shader_resource_layout_preserves_dcc_when_opted_in_and_keeps_defaults() {
        const SYNC_PIXEL_SHADING: u32 = 0x10;
        // Default (`keep_srv = false`) widens SHADER_RESOURCE to GENERIC_READ | ACCESS_COPY_SOURCE.
        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING, false, false),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_PIXEL_SHADING | SYNC_COPY),
        );
        // Opt-in (`keep_srv = true`) preserves SHADER_RESOURCE for DCC/HTILE compression.
        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING, false, true),
            (LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING),
        );
        assert_eq!(
            side_with(LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING, false, true),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING),
        );
        assert_eq!(
            side_with(LAYOUT_DIRECT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING, false, true),
            (LAYOUT_DIRECT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING),
        );
        assert_eq!(
            side_with(LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING, true, true),
            (LAYOUT_COMMON, ACCESS_COMMON, SYNC_COMPUTE_SHADING | SYNC_COPY),
        );
        // `keep_srv_layout()` defaults to false when REVIVE_KEEP_SRV_LAYOUT is unset.
        if std::env::var_os("REVIVE_KEEP_SRV_LAYOUT").is_none() {
            assert!(!keep_srv_layout());
        }
        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(layout_holds(21), 0x40 | 0x80);
            if !keep_srv_layout() {
                assert_eq!(layout_holds(6), 0x40 | 0x80 | 0x800);
            }
        }
    }

    #[test]
    fn dedup_global_removes_duplicates_and_subsumes_under_full() {
        let a = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let b = Global {
            sync: [SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
        };
        let mut r = Read {
            kept: vec![a, b, a, a, b],
            ..Default::default()
        };
        r.dedup_global();
        assert_eq!(r.kept, vec![a, b]);

        r.kept = vec![a, FULL, b];
        r.dedup_global();
        assert_eq!(r.kept, vec![FULL]);

        // Same-sync barriers merge compatible accesses into a single barrier.
        let c = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        r.kept = vec![a, c];
        r.dedup_global();
        assert_eq!(
            r.kept,
            vec![Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE | ACCESS_INDIRECT_ARGUMENT],
            }]
        );

        // Narrower shading stage barrier is subsumed by SYNC_ALL_SHADING covering the same accesses.
        let broader = Global {
            sync: [SYNC_ALL_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        r.kept = vec![a, broader];
        r.dedup_global();
        assert_eq!(r.kept, vec![broader]);
    }

    #[test]
    fn around_uses_narrow_layout_sync_and_access() {
        assert_eq!(resting_scope(LAYOUT_UNDEFINED, true), (SYNC_NONE, ACCESS_NO_ACCESS));
        assert_eq!(resting_scope(LAYOUT_UNDEFINED, false), (SYNC_NONE, ACCESS_NO_ACCESS));
        assert_eq!(resting_scope(LAYOUT_RENDER_TARGET, true), (SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET));
        assert_eq!(resting_scope(LAYOUT_RENDER_TARGET, false), (SYNC_ALL, ACCESS_COMMON));
        assert_eq!(
            resting_scope(LAYOUT_UNORDERED_ACCESS, true),
            (SYNC_ALL_SHADING | SYNC_CLEAR_UAV, ACCESS_UNORDERED_ACCESS)
        );
        assert_eq!(
            resting_scope(LAYOUT_DEPTH_STENCIL_WRITE, true),
            (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_WRITE | ACCESS_DEPTH_STENCIL_READ)
        );
        assert_eq!(resting_scope(LAYOUT_COMMON, true), (SYNC_ALL, ACCESS_COMMON));

        // Incoming bracket barrier covers unknown prior SyncAfter with SYNC_ALL while
        // outgoing barrier restores the narrow resting scope.
        let [to, back] = around_resource(
            std::ptr::without_provenance_mut(1),
            WHOLE,
            LAYOUT_RENDER_TARGET,
            ACCESS_COPY_SOURCE,
            true,
        );
        assert_eq!(to.sync, [SYNC_ALL, SYNC_COPY]);
        assert_eq!(back.sync, [SYNC_COPY, SYNC_RENDER_TARGET]);
        assert!(!can_prepend_upload(&[back], true));
        assert!(can_prepend_upload(&[back], false));
        assert!(can_prepend_upload(&[], true));

        // Batch::clear reuses normal capacity and shrinks exceptional spikes (> MOST_RECORDS).
        let mut batch = Batch::new(&[FULL], &[transition(0, 0)]);
        let cap = (batch.globals.capacity(), batch.textures.capacity());
        batch.clear();
        assert!(batch.is_empty());
        assert_eq!((batch.globals.capacity(), batch.textures.capacity()), cap);
        batch.globals.reserve(MOST_RECORDS as usize + 1);
        batch.textures.reserve(MOST_RECORDS as usize + 1);
        batch.clear();
        assert_eq!((batch.globals.capacity(), batch.textures.capacity()), (0, 0));
    }

    #[test]
    fn compute_barrier_sanitization_strips_graphics_stages_and_layouts() {
        assert_eq!(sanitize_compute_sync(SYNC_ALL_SHADING), SYNC_COMPUTE_SHADING | SYNC_RAYTRACING);
        assert_eq!(sanitize_compute_sync(SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING), SYNC_COMPUTE_SHADING);
        assert_eq!(sanitize_compute_sync(SYNC_RENDER_TARGET), SYNC_ALL);
        assert_eq!(sanitize_compute_sync(SYNC_NONE), SYNC_NONE);

        assert_eq!(sanitize_compute_access(ACCESS_RENDER_TARGET), ACCESS_COMMON);
        assert_eq!(
            sanitize_compute_access(ACCESS_UNORDERED_ACCESS | ACCESS_RENDER_TARGET),
            ACCESS_UNORDERED_ACCESS
        );
        assert_eq!(sanitize_compute_layout(LAYOUT_DIRECT_GENERIC_READ), LAYOUT_GENERIC_READ);
        assert_eq!(sanitize_compute_layout(LAYOUT_DIRECT_UNORDERED_ACCESS), LAYOUT_UNORDERED_ACCESS);
        assert_eq!(sanitize_compute_layout(LAYOUT_DIRECT_SHADER_RESOURCE), LAYOUT_SHADER_RESOURCE);
        assert_eq!(sanitize_compute_layout(LAYOUT_DIRECT_COPY_SOURCE), LAYOUT_COPY_SOURCE);
        assert_eq!(sanitize_compute_layout(LAYOUT_DIRECT_COPY_DEST), LAYOUT_COPY_DEST);
        assert_eq!(sanitize_compute_layout(LAYOUT_RENDER_TARGET), LAYOUT_COMMON);
        assert_eq!(sanitize_compute_layout(LAYOUT_UNORDERED_ACCESS), LAYOUT_UNORDERED_ACCESS);

        // `bracket()` calls `around_resource(..., direct=true)` emitting
        // Direct-queue layouts (`21`/`22`/`23`); sanitizing them for compute
        // lists (`copyback.rs` on `last.is_compute()`) must preserve exact
        // compute-legal layouts instead of collapsing to `LAYOUT_COMMON`.
        for (access, direct_layout, compute_layout) in [
            (ACCESS_COPY_SOURCE, LAYOUT_DIRECT_COPY_SOURCE, LAYOUT_COPY_SOURCE),
            (ACCESS_COPY_DEST, LAYOUT_DIRECT_COPY_DEST, LAYOUT_COPY_DEST),
            (ACCESS_SHADER_RESOURCE, LAYOUT_DIRECT_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE),
        ] {
            let mut pair = around_resource(std::ptr::null_mut(), WHOLE, LAYOUT_UNORDERED_ACCESS, access, true);
            assert_eq!(pair[0].layout, [LAYOUT_UNORDERED_ACCESS, direct_layout]);
            assert_eq!(pair[1].layout, [direct_layout, LAYOUT_UNORDERED_ACCESS]);
            sanitize_compute_textures(&mut pair);
            assert_eq!(pair[0].layout, [LAYOUT_UNORDERED_ACCESS, compute_layout]);
            assert_eq!(pair[1].layout, [compute_layout, LAYOUT_UNORDERED_ACCESS]);
        }
    }

    #[test]
    #[ignore = "hardware async compute validation"]
    fn hardware_compute_queue_sanitized_barriers_and_dispatch_succeed() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_QUEUE_DESC, D3D12_FENCE_FLAG_NONE,
            D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT,
            D3D12_HEAP_TYPE_READBACK, D3D12_QUERY_HEAP_DESC, D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
            D3D12_QUERY_TYPE_TIMESTAMP, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
            D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12CreateDevice,
            ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue, ID3D12Device,
            ID3D12Fence, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7, ID3D12QueryHeap,
            ID3D12Resource,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
        };
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
        use windows::core::Interface;

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: standard D3D12 device creation.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.unwrap();
        let device = device.unwrap();

        // SAFETY: creating hardware compute queue, allocator, list, fence, and resources.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                    ..Default::default()
                })
                .unwrap();
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &alloc, None).unwrap();
            let list7: ID3D12GraphicsCommandList7 = list.cast().unwrap();

            let mut tex: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: 64,
                        Height: 64,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut tex,
                )
                .unwrap();
            let tex = tex.unwrap();

            let mut ts_buf: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_UNKNOWN,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut ts_buf,
                )
                .unwrap();
            let ts_buf = ts_buf.unwrap();

            let mut qheap: Option<ID3D12QueryHeap> = None;
            device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC {
                        Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                        Count: 2,
                        NodeMask: 0,
                    },
                    &mut qheap,
                )
                .unwrap();
            let qheap = qheap.unwrap();

            let g = sanitize_compute_global(Global {
                sync: [SYNC_ALL_SHADING, SYNC_ALL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            });
            let mut tb = around(&tex, WHOLE, LAYOUT_COMMON, ACCESS_COPY_SOURCE);
            sanitize_compute_textures(&mut tb);

            list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            record(&list7, &[g], &[tb[0]]);
            record(&list7, &[], &[tb[1]]);
            list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            list.ResolveQueryData(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &ts_buf, 0);
            list.Close().unwrap();

            let cl: ID3D12CommandList = list.cast().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            queue.ExecuteCommandLists(&[Some(cl)]);
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, event).unwrap();
            assert_eq!(WaitForSingleObject(event, INFINITE), windows::Win32::Foundation::WAIT_OBJECT_0);
            assert_eq!(fence.GetCompletedValue(), 1);
            let _ = windows::Win32::Foundation::CloseHandle(event);
            println!("Hardware D3D12_COMMAND_LIST_TYPE_COMPUTE queue + sanitized enhanced barriers + timestamps: OK");
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_wave1b_com_and_barriers() {
        use std::hint::black_box;
        use std::time::Instant;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_DESCRIPTOR_HEAP_DESC,
            D3D12_DESCRIPTOR_HEAP_FLAG_NONE, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, D3D12_HEAP_FLAG_NONE,
            D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC,
            D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12CreateDevice, ID3D12CommandAllocator,
            ID3D12CommandList, ID3D12DescriptorHeap, ID3D12Device, ID3D12GraphicsCommandList,
            ID3D12GraphicsCommandList6, ID3D12GraphicsCommandList7, ID3D12Resource,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
        };
        use windows::core::Interface;

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: standard D3D12 device creation for benchmark.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.unwrap();
        let device = device.unwrap();

        // SAFETY: valid allocator and command list on the created device.
        let alloc: ID3D12CommandAllocator =
            unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.unwrap();
        let list: ID3D12GraphicsCommandList =
            unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None) }
                .unwrap();
        let list7: ID3D12GraphicsCommandList7 = list.cast().unwrap();

        let heap_props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let buf_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 65536,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: valid buffer creation.
        unsafe {
            device.CreateCommittedResource(
                &heap_props,
                D3D12_HEAP_FLAG_NONE,
                &buf_desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
        }
        .unwrap();
        let buffer = buffer.unwrap();

        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 6,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: valid texture creation.
        unsafe {
            device.CreateCommittedResource(
                &heap_props,
                D3D12_HEAP_FLAG_NONE,
                &tex_desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut texture,
            )
        }
        .unwrap();
        let texture = texture.unwrap();

        // SAFETY: valid descriptor heap creation.
        let rtv_heap: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 8,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
        }
        .unwrap();

        const N: usize = 500_000;

        // 1. QueryInterface cast vs direct ID3D12GraphicsCommandList7 / upcast clone.
        let t0 = Instant::now();
        let mut acc = 0usize;
        for _ in 0..N {
            let l6: ID3D12GraphicsCommandList6 = black_box(&list).cast().unwrap();
            let cl: ID3D12CommandList = black_box(&list).cast().unwrap();
            acc = acc.wrapping_add(l6.as_raw() as usize ^ cl.as_raw() as usize);
        }
        let cast_ms = t0.elapsed().as_secs_f64() * 1e3;

        let t1 = Instant::now();
        let mut acc2 = 0usize;
        for _ in 0..N {
            let l7 = black_box(&list7);
            let cl: ID3D12CommandList = (**black_box(&list)).clone();
            acc2 = acc2.wrapping_add(l7.as_raw() as usize ^ cl.as_raw() as usize);
        }
        let direct_ms = t1.elapsed().as_secs_f64() * 1e3;
        black_box((acc, acc2));

        // 2. GetGPUVirtualAddress() vs cached buffer_gpu.
        // SAFETY: live resource.
        let cached_gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let t0 = Instant::now();
        let mut g0 = 0u64;
        for i in 0..N {
            // SAFETY: live resource.
            let base = unsafe { black_box(&buffer).GetGPUVirtualAddress() };
            g0 = g0.wrapping_add((cached_gpu + (i as u64 & 0xfff)) - base);
        }
        let gpu_com_ms = t0.elapsed().as_secs_f64() * 1e3;

        let t1 = Instant::now();
        let mut g1 = 0u64;
        for i in 0..N {
            let base = black_box(cached_gpu);
            g1 = g1.wrapping_add((cached_gpu + (i as u64 & 0xfff)) - base);
        }
        let gpu_cached_ms = t1.elapsed().as_secs_f64() * 1e3;
        black_box((g0, g1));

        // 3. GetCPUDescriptorHandleForHeapStart() vs cached handle.
        // SAFETY: live heap.
        let cached_rtv = unsafe { rtv_heap.GetCPUDescriptorHandleForHeapStart() };
        let t0 = Instant::now();
        let mut h0 = 0usize;
        for i in 0..N {
            // SAFETY: live heap.
            let base = unsafe { black_box(&rtv_heap).GetCPUDescriptorHandleForHeapStart() };
            h0 = h0.wrapping_add(base.ptr + (i & 7) * 32);
        }
        let heap_com_ms = t0.elapsed().as_secs_f64() * 1e3;

        let t1 = Instant::now();
        let mut h1 = 0usize;
        for i in 0..N {
            let base = black_box(cached_rtv);
            h1 = h1.wrapping_add(base.ptr + (i & 7) * 32);
        }
        let heap_cached_ms = t1.elapsed().as_secs_f64() * 1e3;
        black_box((h0, h1));

        // 4. texture.GetDesc() vs cached (MipLevels, DepthOrArraySize) bounds.
        // SAFETY: live texture.
        let d = unsafe { texture.GetDesc() };
        let cached_bounds = (u32::from(d.MipLevels), u32::from(d.DepthOrArraySize));
        let t0 = Instant::now();
        let mut b0 = 0u32;
        for i in 0..N {
            // SAFETY: live texture.
            let d = unsafe { black_box(&texture).GetDesc() };
            b0 = b0.wrapping_add(u32::from(d.MipLevels) + u32::from(d.DepthOrArraySize) + (i as u32 & 1));
        }
        let desc_com_ms = t0.elapsed().as_secs_f64() * 1e3;

        let t1 = Instant::now();
        let mut b1 = 0u32;
        for i in 0..N {
            let (m, dep) = black_box(cached_bounds);
            b1 = b1.wrapping_add(m + dep + (i as u32 & 1));
        }
        let desc_cached_ms = t1.elapsed().as_secs_f64() * 1e3;
        black_box((b0, b1));

        // 5. Redundant OMSetStencilRef + OMSetBlendFactor calls vs state-deduped.
        let blend = [1.0f32, 1.0, 1.0, 1.0];
        const M: usize = 100_000;
        let t0 = Instant::now();
        for _ in 0..M {
            // SAFETY: open command list.
            unsafe {
                list.OMSetStencilRef(black_box(0));
                list.OMSetBlendFactor(Some(black_box(&blend)));
            }
        }
        let om_raw_ms = t0.elapsed().as_secs_f64() * 1e3;

        let mut last_stencil = Some(0u32);
        let mut last_blend = Some(blend.map(f32::to_bits));
        let t1 = Instant::now();
        for _ in 0..M {
            let s = black_box(0u32);
            if last_stencil != Some(s) {
                last_stencil = Some(s);
                // SAFETY: open command list.
                unsafe { list.OMSetStencilRef(s) };
            }
            let b = black_box(blend);
            let bits = b.map(f32::to_bits);
            if last_blend != Some(bits) {
                last_blend = Some(bits);
                // SAFETY: open command list.
                unsafe { list.OMSetBlendFactor(Some(&b)) };
            }
        }
        let om_dedup_ms = t1.elapsed().as_secs_f64() * 1e3;

        // 6. Global barrier deduplication: 20 duplicate buffer barriers per batch -> 1.
        let a = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        const B: usize = 50_000;
        let r_raw = Read {
            kept: vec![a; 20],
            ..Default::default()
        };
        let t0 = Instant::now();
        for _ in 0..B {
            record(&list7, &r_raw.kept, &[]);
        }
        let bar_raw_ms = t0.elapsed().as_secs_f64() * 1e3;

        let mut r_dedup = Read {
            kept: vec![a; 20],
            ..Default::default()
        };
        let t1 = Instant::now();
        for _ in 0..B {
            r_dedup.kept.clear();
            r_dedup.kept.resize(20, a);
            r_dedup.dedup_global();
            record(&list7, &r_dedup.kept, &[]);
        }
        let bar_dedup_ms = t1.elapsed().as_secs_f64() * 1e3;
        black_box((r_raw.kept.len(), r_dedup.kept.len()));

        eprintln!(
            "Wave 1B --release D3D12 benchmark:\n\
             1. QI cast (L6+CL) vs direct L7+upcast ({N}): {cast_ms:.2} ms -> {direct_ms:.2} ms ({:.1}x)\n\
             2. GetGPUVirtualAddress vs cached u64 ({N}):  {gpu_com_ms:.2} ms -> {gpu_cached_ms:.2} ms ({:.1}x)\n\
             3. GetCPUDescHeapStart vs cached handle ({N}):{heap_com_ms:.2} ms -> {heap_cached_ms:.2} ms ({:.1}x)\n\
             4. texture.GetDesc vs cached bounds ({N}):    {desc_com_ms:.2} ms -> {desc_cached_ms:.2} ms ({:.1}x)\n\
             5. OMSetStencil+Blend raw vs dedup ({M}):     {om_raw_ms:.2} ms -> {om_dedup_ms:.2} ms ({:.1}x)\n\
             6. 20 global barriers raw vs dedup ({B}):     {bar_raw_ms:.2} ms -> {bar_dedup_ms:.2} ms ({:.1}x)",
            cast_ms / direct_ms.max(1e-6),
            gpu_com_ms / gpu_cached_ms.max(1e-6),
            heap_com_ms / heap_cached_ms.max(1e-6),
            desc_com_ms / desc_cached_ms.max(1e-6),
            om_raw_ms / om_dedup_ms.max(1e-6),
            bar_raw_ms / bar_dedup_ms.max(1e-6),
        );
    }

    #[test]
    fn texture_sync_upgrades_none_to_layout_scope_except_depth_unordered_before() {
        // With scoped texture sync ON (default): UNDEFINED before keeps SYNC_NONE
        // (discard/init needs no SYNC_ALL drain); COMMON / GENERIC_READ keep SYNC_ALL
        // for cross-list safety.
        assert_eq!(
            texture_sync(SYNC_NONE, SYNC_NONE, LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET, false, false, true),
            [SYNC_NONE, SYNC_RENDER_TARGET]
        );
        assert_eq!(
            texture_sync(SYNC_NONE, SYNC_NONE, LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET, false, false, false),
            [SYNC_ALL, SYNC_ALL]
        );
        assert_eq!(
            texture_sync(SYNC_NONE, SYNC_NONE, LAYOUT_UNDEFINED, LAYOUT_UNDEFINED, true, false, false),
            [SYNC_NONE, SYNC_ALL]
        );
        for layout in [LAYOUT_COMMON, LAYOUT_GENERIC_READ] {
            assert_eq!(texture_sync(SYNC_NONE, SYNC_NONE, layout, layout, false, false, true), [SYNC_ALL, SYNC_ALL]);
            assert_eq!(texture_sync(SYNC_NONE, SYNC_NONE, layout, layout, true, false, true), [SYNC_NONE, SYNC_ALL]);
            assert_eq!(texture_sync(SYNC_NONE, SYNC_NONE, layout, layout, false, true, true), [SYNC_NONE, SYNC_NONE]);
            assert_eq!(texture_sync(SYNC_NONE, SYNC_NONE, layout, layout, false, false, false), [SYNC_ALL, SYNC_ALL]);
        }
        // Specific layouts upgrade SYNC_NONE to the exact stages legal in that layout
        // when scoped=true, and fall back to SYNC_ALL when REVIVE_SCOPED_TEXTURE_SYNC=0.
        assert_eq!(
            texture_sync(SYNC_NONE, SYNC_NONE, LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE, false, false, true),
            [SYNC_RENDER_TARGET, SYNC_ALL_SHADING]
        );
        assert_eq!(
            texture_sync(SYNC_NONE, SYNC_NONE, LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE, false, false, false),
            [SYNC_ALL, SYNC_ALL]
        );
        assert_eq!(
            texture_sync(SYNC_NONE, SYNC_NONE, LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_COPY_SOURCE, false, false, true),
            [SYNC_DEPTH_STENCIL, SYNC_COPY]
        );
        assert_eq!(
            texture_sync(SYNC_NONE, SYNC_NONE, LAYOUT_UNORDERED_ACCESS, LAYOUT_DIRECT_COPY_DEST, false, false, true),
            [SYNC_ALL_SHADING | SYNC_CLEAR_UAV, SYNC_COPY]
        );
        assert_eq!(
            texture_sync(
                SYNC_COMPUTE_SHADING,
                SYNC_PIXEL_SHADING,
                LAYOUT_UNORDERED_ACCESS,
                LAYOUT_SHADER_RESOURCE,
                false,
                false,
                true,
            ),
            [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING]
        );
    }

    #[test]
    fn texture_access_follows_an_upgraded_sync_none() {
        // As `Read::texture` pairs them: the sync, then the access it needs.
        let host = |layout: [u32; 2], depth_unordered, keep_none, scoped| {
            let sync =
                texture_sync(SYNC_NONE, SYNC_NONE, layout[0], layout[1], depth_unordered, keep_none, scoped);
            let access = [0, 1].map(|i| texture_access(ACCESS_NO_ACCESS, SYNC_NONE, sync[i], layout[i], scoped));
            (sync, access)
        };
        let target_to_read = [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE];
        assert_eq!(
            host(target_to_read, false, false, true),
            ([SYNC_RENDER_TARGET, SYNC_ALL_SHADING], [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE])
        );
        assert_eq!(host(target_to_read, false, false, false), ([SYNC_ALL; 2], [ACCESS_COMMON; 2]));
        // The title's NONE passed through keeps its NO_ACCESS, which it must have.
        assert_eq!(host(target_to_read, false, true, true), ([SYNC_NONE; 2], [ACCESS_NO_ACCESS; 2]));
        assert_eq!(
            host([LAYOUT_COMMON, LAYOUT_GENERIC_READ], true, false, true),
            ([SYNC_NONE, SYNC_ALL], [ACCESS_NO_ACCESS, ACCESS_COMMON])
        );
        // UNDEFINED takes no access, whatever its sync.
        for scoped in [false, true] {
            assert_eq!(host([LAYOUT_UNDEFINED; 2], false, false, scoped).1, [ACCESS_NO_ACCESS; 2]);
        }
        // What the title states with a sync of its own is unchanged.
        for access in [ACCESS_NO_ACCESS, ACCESS_COMMON, ACCESS_RENDER_TARGET] {
            assert_eq!(
                texture_access(access, SYNC_RENDER_TARGET, SYNC_RENDER_TARGET, LAYOUT_RENDER_TARGET, true),
                access
            );
        }
    }

    #[test]
    fn twin_exit_requires_complete_discard_or_exact_reentry() {
        let sub = [1, 1, 2, 1, 0, 1];
        let mut t = ranged(1, sub, LAYOUT_GENERIC_READ, LAYOUT_COMMON, 0);
        assert_eq!(next_twin_exit(sub, &t, false), TwinExit::Flush);
        assert_eq!(next_twin_exit(sub, &t, true), TwinExit::Resume);
        assert_eq!(next_twin_exit(WHOLE, &t, true), TwinExit::Flush);
        t.flags = BARRIER_FLAG_DISCARD;
        assert_eq!(next_twin_exit(WHOLE, &t, false), TwinExit::Flush);
        assert_eq!(next_twin_exit(sub, &t, true), TwinExit::Discard);
        t.sub = WHOLE;
        assert_eq!(next_twin_exit(sub, &t, false), TwinExit::Discard);
        t.flags = 0;
        t.layout[1] = LAYOUT_UNDEFINED;
        assert_eq!(next_twin_exit(sub, &t, false), TwinExit::Discard);
        t.sync[1] = SYNC_SPLIT;
        assert_eq!(next_twin_exit(sub, &t, true), TwinExit::Flush);
        assert_eq!(
            twin_barrier_actions(LAYOUT_UNORDERED_ACCESS, LAYOUT_COMMON, BARRIER_FLAG_DISCARD),
            (true, None)
        );
    }

    #[test]
    fn twin_barrier_actions_gates_global_discard_and_pure_uav_waits() {
        // Non-UAV transitions on a depth texture never touch its colour twin.
        assert_eq!(twin_barrier_actions(LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_SHADER_RESOURCE, 0), (false, None));
        assert_eq!(twin_barrier_actions(LAYOUT_SHADER_RESOURCE, LAYOUT_DEPTH_STENCIL_WRITE, 0), (false, None));
        assert_eq!(twin_barrier_actions(LAYOUT_UNDEFINED, LAYOUT_DEPTH_STENCIL_WRITE, 1), (false, None));

        // Entering UAV copies depth -> twin unless DISCARD flag is set.
        assert_eq!(twin_barrier_actions(LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS, 0), (true, Some(true)));
        assert_eq!(twin_barrier_actions(LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS, 1), (true, None));
        assert_eq!(twin_barrier_actions(LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 0), (true, None));

        // Leaving UAV copies twin -> depth unless destination is UNDEFINED.
        assert_eq!(twin_barrier_actions(LAYOUT_UNORDERED_ACCESS, LAYOUT_DEPTH_STENCIL_WRITE, 0), (true, Some(false)));
        assert_eq!(twin_barrier_actions(LAYOUT_UNORDERED_ACCESS, LAYOUT_UNDEFINED, 0), (true, None));

        // Pure UAV-to-UAV shading wait uses targeted twin UAV barrier instead of global stall.
        let mut r = TextureRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS; 2],
            layout: [LAYOUT_UNORDERED_ACCESS; 2],
            resource: 1,
            sub: WHOLE,
            flags: 0,
            _pad: 0,
        };
        assert!(pure_twin_wait(&r));
        r.sync[0] = SYNC_ALL;
        assert!(!pure_twin_wait(&r));
        r.sync[0] = SYNC_COMPUTE_SHADING;
        r.flags = 1;
        assert!(!pure_twin_wait(&r));
    }

    #[test]
    fn dedup_global_preserves_split_barriers_beside_full() {
        let split = Global { sync: [SYNC_COMPUTE_SHADING | SYNC_SPLIT, SYNC_NONE], access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS] };
        let narrow = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING], access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE] };
        let mut read = Read { kept: vec![narrow, split, FULL], ..Default::default() };
        read.dedup_global();
        assert_eq!(read.kept, vec![FULL, split]);
    }

    #[test]
    fn mutual_coverage_globals_keep_earliest_in_both_orders() {
        let a = Global { sync: [SYNC_ALL_SHADING; 2], access: [ACCESS_UNORDERED_ACCESS; 2] };
        let b = Global { sync: [SYNC_ALL_SHADING | SYNC_COMPUTE_SHADING; 2], access: [ACCESS_UNORDERED_ACCESS; 2] };
        let mut ab = vec![a, b];
        dedup_globals(&mut ab);
        assert_eq!(ab, vec![a]);
        let mut ba = vec![b, a];
        dedup_globals(&mut ba);
        assert_eq!(ba, vec![b]);
    }

    fn transition(mip: u32, slice: u32) -> Texture {
        Texture {
            sync: [SYNC_COMPUTE_SHADING; 2],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            layout: [20, 21],
            resource: std::ptr::null_mut(),
            sub: [mip, 1, slice, 1, 0, 1],
            flags: 0,
        }
    }

    fn folded(batches: &[Batch], enabled: bool) -> Vec<Batch> {
        let mut out = Vec::new();
        coalesce_batches(batches, enabled, |batch| out.push(batch.clone()));
        out
    }

    #[test]
    fn transition_runs_join_only_complete_mip_and_slice_rectangles() {
        let input = [transition(1, 2), transition(2, 2), transition(1, 3), transition(2, 3), transition(1, 4)];
        let off = transition_runs(&input, false);
        assert_eq!(off.as_ptr(), input.as_ptr());
        let runs = transition_runs(&input, true);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].sub, [1, 2, 2, 2, 0, 1]);
        assert_eq!(runs[1].sub, input[4].sub);
        for sub in 0..60 {
            let count = |entries: &[Texture]| entries.iter().filter(|t| subresource_in_range([6, 5, 2], t.sub, sub)).count();
            assert_eq!(count(&runs), count(&input));
        }
        let slices = [transition(2, 3), transition(2, 4), transition(2, 5)];
        assert_eq!(transition_runs(&slices, true)[0].sub, [2, 1, 3, 3, 0, 1]);
    }

    #[test]
    fn transition_runs_never_bridge_gaps_scopes_or_ambiguous_ranges() {
        let first = transition(0, 0);
        let next = transition(1, 0);
        for other in [
            first,
            transition(2, 0),
            transition(1, 1),
            Texture { layout: [20, 22], ..next },
            Texture { access: [ACCESS_COMMON; 2], ..next },
            Texture { sync: [SYNC_ALL; 2], ..next },
            Texture { resource: std::ptr::dangling_mut(), ..next },
            Texture { flags: BARRIER_FLAG_DISCARD, ..next },
            Texture { sub: WHOLE, ..next },
            Texture { sub: [1, 0, 0, 0, 0, 0], ..next },
            Texture { sub: [1, 1, 0, 1, 1, 1], ..next },
            Texture { sub: [1, u32::MAX, 0, 1, 0, 1], ..next },
        ] {
            let input = [first, other];
            let unchanged = transition_runs(&input, true);
            assert_eq!(unchanged.as_ptr(), input.as_ptr());
        }
        let split = [first, next].map(|t| Texture { sync: [SYNC_COMPUTE_SHADING, SYNC_SPLIT], ..t });
        assert_eq!(transition_runs(&split, true).len(), 2);
    }

    #[test]
    fn consecutive_batches_split_at_any_overlapping_transition_and_keep_order() {
        let first = transition(0, 0);
        let other = Texture { resource: std::ptr::dangling_mut(), ..first };
        let chained = Texture { layout: [21, 22], ..first };
        let input = [
            Batch::new(&[], &[first]),
            Batch::default(),
            Batch::new(&[], &[transition(1, 0), other]),
            Batch::new(&[], &[chained]),
            Batch::new(&[], &[transition(0, 1)]),
        ];
        assert_eq!(folded(&input, false).len(), 4);
        let out = folded(&input, true);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].textures.len(), 3);
        assert_eq!(out[0].textures[2].resource, other.resource);
        assert_eq!(out[1].textures.len(), 2);
        assert_eq!(out[1].textures[0].layout, chained.layout);
        let range = [2, 3, 1, 2, 0, 1];
        for sub in [WHOLE, [0; 6], [4, 2, 2, 2, 0, 1], [7, 1, 5, 0, 0, 1]] {
            assert!(subresources_overlap(range, sub));
            assert!(subresources_overlap(sub, range));
        }
        for sub in [[5, 1, 1, 2, 0, 1], [2, 3, 3, 1, 0, 1], [2, 3, 1, 2, 1, 1]] {
            assert!(!subresources_overlap(range, sub));
        }
        assert!(!subresources_overlap([0; 6], [1, 0, 0, 0, 0, 0]));
        assert!(subresources_overlap([0; 6], [u32::MAX, 0, 0, 1, 0, 1]));
    }

    #[test]
    fn coalescing_deduplicates_globals_and_merges_consecutive_full_waits() {
        let common = Global { sync: [SYNC_COMPUTE_SHADING; 2], access: [ACCESS_COMMON; 2] };
        let specific = Global { sync: [SYNC_ALL_SHADING; 2], access: [ACCESS_SHADER_RESOURCE; 2] };
        for order in [[common, specific], [specific, common]] {
            let mut pending = Batch::default();
            for g in [order[0], order[1], order[0]] {
                assert!(pending.try_merge(&[g], &[]));
            }
            assert_eq!(pending.globals, order);
        }
        let full = Batch::new(&[FULL], &[]);
        let out = folded(&[full.clone(), full], true);
        assert_eq!(out.len(), 1);
        assert!(out[0].full());
    }

    #[test]
    fn split_discard_and_explicit_ordering_boundaries_survive_coalescing() {
        let a = transition(0, 0);
        let b = transition(1, 0);
        let plain = Batch::new(&[], &[a]);
        let global = Global { sync: [SYNC_COMPUTE_SHADING; 2], access: [ACCESS_UNORDERED_ACCESS; 2] };
        let split = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_SPLIT], ..global };
        for fence in [
            Batch::new(&[FULL], &[]),
            Batch::new(&[split], &[]),
            Batch::new(&[], &[Texture { sync: split.sync, ..b }]),
            Batch::new(&[], &[Texture { flags: BARRIER_FLAG_DISCARD, ..b }]),
            Batch::new(&[], &[Texture { layout: [LAYOUT_UNDEFINED, 21], ..b }]),
            Batch::new(&[], &[Texture { access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE], ..b }]),
        ] {
            assert_eq!(folded(&[plain.clone(), fence, plain.clone()], true).len(), 3);
        }
        // A later global cannot be reordered before an earlier texture.
        let mut pending = plain;
        assert!(!pending.try_merge(&[global], &[b]));
        assert!(pending.globals.is_empty());
        assert_eq!(pending.textures.len(), 1);
        pending.clear();
        assert!(pending.try_merge(&[global], &[b]));
    }

    #[test]
    fn card_copy_barriers_synchronize_source_and_slab_for_direct_and_compute_lists() {
        let src = 0x1000usize as *mut core::ffi::c_void;
        let dst = 0x2000usize as *mut core::ffi::c_void;
        let readable = ACCESS_CONSTANT_BUFFER | ACCESS_SHADER_RESOURCE;
        let writer_access = ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST;

        for (compute, expected_shader_sync, expected_dst_read_sync) in [
            (false, SYNC_ALL_SHADING, SYNC_DRAW | SYNC_ALL_SHADING),
            (true, SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING),
        ] {
            let expected_writer_sync = expected_shader_sync | SYNC_CLEAR_UAV | SYNC_COPY;
            assert_eq!(expected_writer_sync & SYNC_ALL, 0);
            assert_eq!(expected_dst_read_sync & SYNC_ALL, 0);

            // Fresh slab + GPU shadow source: scoped buffer-writer -> COPY/COPY_SOURCE (no SYNC_ALL).
            let (before, n) = card_copy_barriers_before(compute, Some(src), dst, false);
            assert_eq!(n, 1);
            assert_eq!(before[0].resource, src);
            assert_eq!(before[0].sync, [expected_writer_sync, SYNC_COPY]);
            assert_eq!(before[0].access, [writer_access, ACCESS_COPY_SOURCE]);

            // Already-readable slab + GPU shadow source: both dst and src synchronized without SYNC_ALL.
            let (before, n) = card_copy_barriers_before(compute, Some(src), dst, true);
            assert_eq!(n, 2);
            assert_eq!(before[0].resource, dst);
            assert_eq!(before[0].sync, [expected_dst_read_sync, SYNC_COPY]);
            assert_eq!(before[0].access, [readable, ACCESS_COPY_DEST]);
            assert_eq!(before[1].resource, src);
            assert_eq!(before[1].sync, [expected_writer_sync, SYNC_COPY]);
            assert_eq!(before[1].access, [writer_access, ACCESS_COPY_SOURCE]);

            // Zero-pad-only fill (no shadow source): nothing before on fresh slab, only dst on reused slab.
            assert_eq!(card_copy_barriers_before(compute, None, dst, false).1, 0);
            let (before, n) = card_copy_barriers_before(compute, None, dst, true);
            assert_eq!(n, 1);
            assert_eq!(before[0].resource, dst);

            // After copy with shadow source: dst becomes readable and src gets WAR barrier for GPU buffer writers only.
            let (after, n) = card_copy_barriers_after(compute, Some(src), dst);
            assert_eq!(n, 2);
            assert_eq!(after[0].resource, dst);
            assert_eq!(after[0].sync, [SYNC_COPY, expected_dst_read_sync]);
            assert_eq!(after[0].access, [ACCESS_COPY_DEST, readable]);
            assert_eq!(after[1].resource, src);
            assert_eq!(after[1].sync, [SYNC_COPY, expected_writer_sync]);
            assert_eq!(after[1].access, [ACCESS_COPY_SOURCE, writer_access]);

            // After zero-pad-only copy: only dst transitions to shader readable.
            let (after, n) = card_copy_barriers_after(compute, None, dst);
            assert_eq!(n, 1);
            assert_eq!(after[0].resource, dst);
        }
    }

    #[test]
    fn compute_queue_layouts_match_written_and_holds_tables() {
        assert!(written_layout(26));
        assert!(written_layout(29));
        assert!(!written_layout(24));
        assert!(!written_layout(25));
        assert!(!written_layout(27));
        assert!(!written_layout(28));
        assert!(holds(24, ACCESS_UNORDERED_ACCESS));
        assert!(holds(24, ACCESS_SHADER_RESOURCE));
        assert!(!holds(LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS));
        assert!(holds(25, ACCESS_SHADER_RESOURCE));
        assert!(holds(25, ACCESS_COPY_SOURCE));
        assert!(!holds(25, ACCESS_COPY_DEST));
        assert!(holds(26, ACCESS_UNORDERED_ACCESS));
        assert!(holds(27, ACCESS_SHADER_RESOURCE));
        assert!(holds(28, ACCESS_COPY_SOURCE));
        assert!(holds(29, ACCESS_COPY_DEST));
    }

    #[test]
    #[ignore = "hardware D3D12 Debug Layer + GPU timestamp benchmark for scoped barriers"]
    fn bench_barriers_scoped_vs_sync_all_gpu() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
        use windows::core::Interface;

        let mut debug: Option<ID3D12Debug> = None;
        // SAFETY: querying the optional D3D12 Debug Layer interface before device creation.
        if unsafe { D3D12GetDebugInterface(&mut debug) }.is_ok()
            && let Some(d) = debug
        {
            // SAFETY: enabling D3D12 Debug Layer prior to device creation.
            unsafe { d.EnableDebugLayer() };
        }

        let mut device: Option<ID3D12Device10> = None;
        // SAFETY: create default hardware D3D12Device10.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.unwrap();
        let device = device.unwrap();
        let info_queue: Option<ID3D12InfoQueue> = device.cast().ok();
        if let Some(iq) = &info_queue {
            // SAFETY: clearing debug queue before validation.
            unsafe { iq.ClearStoredMessages() };
        }

        // SAFETY: standard D3D12 validation & GPU timestamp execution on hardware device.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let freq = queue.GetTimestampFrequency().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();

            let default_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let tex_desc = D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 1024,
                Height: 1024,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut textures = Vec::new();
            for _ in 0..8 {
                let mut t: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource3(
                        &default_heap,
                        D3D12_HEAP_FLAG_NONE,
                        &tex_desc,
                        D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                        None,
                        None,
                        None,
                        &mut t,
                    )
                    .unwrap();
                textures.push(t.unwrap());
            }

            let rtv_heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 8,
                    ..Default::default()
                })
                .unwrap();
            let rtv_inc = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            let rtv_base = rtv_heap.GetCPUDescriptorHandleForHeapStart().ptr;
            for (i, t) in textures.iter().enumerate() {
                device.CreateRenderTargetView(
                    t,
                    None,
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_base + i * rtv_inc },
                );
            }

            let mut qheap: Option<ID3D12QueryHeap> = None;
            device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC {
                        Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                        Count: 4,
                        NodeMask: 0,
                    },
                    &mut qheap,
                )
                .unwrap();
            let qheap = qheap.unwrap();

            let mut ts_buf: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource3(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC1 {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_UNKNOWN,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_BARRIER_LAYOUT_UNDEFINED,
                    None,
                    None,
                    None,
                    &mut ts_buf,
                )
                .unwrap();
            let ts_buf = ts_buf.unwrap();

            let alloc_old: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list_old: ID3D12GraphicsCommandList7 = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc_old, None)
                .unwrap();
            let alloc_new: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list_new: ID3D12GraphicsCommandList7 = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc_new, None)
                .unwrap();

            const PASSES: usize = 40;
            // Old path: SYNC_ALL texture barriers + unnecessary depth-twin global barriers + cross-queue LAYOUT_COPY_SOURCE (7).
            list_old.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            for p in 0..PASSES {
                let src = &textures[p & 7];
                let dst = &textures[(p + 1) & 7];
                let rtv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_base + (p & 7) * rtv_inc };
                list_old.ClearRenderTargetView(rtv, &[0.2, 0.4, 0.6, 1.0], None);
                let tb_to_sr = Texture {
                    sync: [SYNC_ALL, SYNC_ALL],
                    access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
                    layout: [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
                    resource: src.as_raw(),
                    sub: WHOLE,
                    flags: 0,
                };
                let [c0, c1] = around_resource(src.as_raw(), WHOLE, LAYOUT_SHADER_RESOURCE, ACCESS_COPY_SOURCE, false);
                let [d0, d1] = around_resource(dst.as_raw(), WHOLE, LAYOUT_RENDER_TARGET, ACCESS_COPY_DEST, false);
                record(&list_old, &[FULL], &[tb_to_sr]);
                record(&list_old, &[], &[c0, d0]);
                list_old.CopyResource(dst, src);
                let tb_back = Texture {
                    sync: [SYNC_ALL, SYNC_ALL],
                    access: [ACCESS_SHADER_RESOURCE, ACCESS_RENDER_TARGET],
                    layout: [LAYOUT_SHADER_RESOURCE, LAYOUT_RENDER_TARGET],
                    resource: src.as_raw(),
                    sub: WHOLE,
                    flags: 0,
                };
                record(&list_old, &[FULL], &[c1, d1]);
                record(&list_old, &[], &[tb_back]);
            }
            list_old.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);

            // New path: scoped texture_sync + gated depth-twin (no global barrier) + DIRECT_QUEUE_* brackets.
            list_new.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 2);
            for p in 0..PASSES {
                let src = &textures[p & 7];
                let dst = &textures[(p + 1) & 7];
                let rtv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_base + (p & 7) * rtv_inc };
                list_new.ClearRenderTargetView(rtv, &[0.2, 0.4, 0.6, 1.0], None);
                let s_to = texture_sync(SYNC_NONE, SYNC_NONE, LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE, false, false, true);
                let tb_to_sr = Texture {
                    sync: s_to,
                    access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
                    layout: [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
                    resource: src.as_raw(),
                    sub: WHOLE,
                    flags: 0,
                };
                let [c0, c1] = around_resource(src.as_raw(), WHOLE, LAYOUT_SHADER_RESOURCE, ACCESS_COPY_SOURCE, true);
                let [d0, d1] = around_resource(dst.as_raw(), WHOLE, LAYOUT_RENDER_TARGET, ACCESS_COPY_DEST, true);
                record(&list_new, &[], &[tb_to_sr]);
                record(&list_new, &[], &[c0, d0]);
                list_new.CopyResource(dst, src);
                let s_back = texture_sync(SYNC_NONE, SYNC_NONE, LAYOUT_SHADER_RESOURCE, LAYOUT_RENDER_TARGET, false, false, true);
                let tb_back = Texture {
                    sync: s_back,
                    access: [ACCESS_SHADER_RESOURCE, ACCESS_RENDER_TARGET],
                    layout: [LAYOUT_SHADER_RESOURCE, LAYOUT_RENDER_TARGET],
                    resource: src.as_raw(),
                    sub: WHOLE,
                    flags: 0,
                };
                record(&list_new, &[], &[c1, d1]);
                record(&list_new, &[], &[tb_back]);
            }
            list_new.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 3);
            list_new.ResolveQueryData(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 4, &ts_buf, 0);

            list_old.Close().unwrap();
            list_new.Close().unwrap();

            let cl_old: ID3D12CommandList = list_old.cast().unwrap();
            let cl_new: ID3D12CommandList = list_new.cast().unwrap();
            let mut old_us_samples = Vec::new();
            let mut new_us_samples = Vec::new();
            let mut fence_val = 0u64;
            for iter in 0..10 {
                queue.ExecuteCommandLists(&[Some(cl_old.clone()), Some(cl_new.clone())]);
                fence_val += 1;
                queue.Signal(&fence, fence_val).unwrap();
                fence.SetEventOnCompletion(fence_val, event).unwrap();
                assert_eq!(WaitForSingleObject(event, INFINITE), windows::Win32::Foundation::WAIT_OBJECT_0);
                let mut mapped: *mut core::ffi::c_void = std::ptr::null_mut();
                ts_buf.Map(0, None, Some(&mut mapped)).unwrap();
                let ts = std::slice::from_raw_parts(mapped.cast::<u64>(), 4);
                let old_us = ts[1].saturating_sub(ts[0]) as f64 * 1e6 / freq as f64;
                let new_us = ts[3].saturating_sub(ts[2]) as f64 * 1e6 / freq as f64;
                ts_buf.Unmap(0, None);
                if iter >= 2 {
                    old_us_samples.push(old_us);
                    new_us_samples.push(new_us);
                }
            }
            old_us_samples.sort_by(f64::total_cmp);
            new_us_samples.sort_by(f64::total_cmp);
            let old_med = old_us_samples[old_us_samples.len() / 2];
            let new_med = new_us_samples[new_us_samples.len() / 2];

            let mut errors = 0u64;
            if let Some(iq) = &info_queue {
                let n = iq.GetNumStoredMessagesAllowedByRetrievalFilter();
                for i in 0..n {
                    let mut len = 0usize;
                    let _ = iq.GetMessage(i, None, &mut len);
                    if len > 0 {
                        let mut buf = vec![0u8; len];
                        let msg = buf.as_mut_ptr().cast::<D3D12_MESSAGE>();
                        if iq.GetMessage(i, Some(msg), &mut len).is_ok()
                            && matches!(
                                (*msg).Severity,
                                D3D12_MESSAGE_SEVERITY_CORRUPTION | D3D12_MESSAGE_SEVERITY_ERROR
                            )
                        {
                            let text = std::ffi::CStr::from_ptr((*msg).pDescription.cast()).to_string_lossy();
                            eprintln!("D3D12 Debug ERROR id={}: {text}", (*msg).ID.0);
                            errors += 1;
                        }
                    }
                }
            }
            let _ = windows::Win32::Foundation::CloseHandle(event);
            assert_eq!(errors, 0, "D3D12 Debug Layer reported {errors} error(s)");
            eprintln!(
                "RX 9070 XT GPU barriers ({PASSES} 1024x1024 RT->SR->Copy passes, 0 Debug Layer errors): old SYNC_ALL+Global+CrossQueue={old_med:.1} us vs new Scoped+DirectQueue={new_med:.1} us, speedup={:.2}x",
                old_med / new_med.max(0.01),
            );
        }
    }

    /// The clears of a barrier's range: each named subresource once.
    #[test]
    fn each_subresource_of_a_range_is_cleared_once() {
        let pairs = |(m, s): (std::ops::Range<u32>, std::ops::Range<u32>)| {
            m.flat_map(move |mip| s.clone().map(move |slice| (mip, slice))).collect::<Vec<_>>()
        };
        let all = pairs(clear_ranges(4, 3, [ALL_SUBRESOURCES, 0, 0, 0, 0, 0]));
        assert_eq!(all.len(), 12);
        let mut unique = all.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 12, "a subresource cleared twice: {all:?}");
        assert_eq!(pairs(clear_ranges(4, 3, [5, 0, 0, 0, 0, 0])), [(1, 1)]);
        assert_eq!(
            pairs(clear_ranges(4, 3, [1, 2, 0, 3, 0, 0])),
            [(1, 0), (1, 1), (1, 2), (2, 0), (2, 1), (2, 2)]
        );
        assert_eq!(pairs(clear_ranges(4, 3, [3, 5, 2, 9, 0, 0])), [(3, 2)]);
    }

    #[test]
    fn a_range_of_all_that_remains_is_cut_to_the_texture() {
        assert_eq!(clear_ranges(4, 3, [1, u32::MAX, 2, u32::MAX, 0, 1]), (1..4, 2..3));
    }

    #[test]
    fn a_pooled_texture_discarded_for_shaders_is_given_zeros() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL as DEPTH, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET as TARGET,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS as UNORDERED, D3D12_RESOURCE_FLAG_NONE as NONE,
        };
        const R11G11B10: u32 = 26;
        const RGBA8_TYPELESS: u32 = 27;
        let u = LAYOUT_UNDEFINED;
        for to in [
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_UNORDERED_ACCESS,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_COPY_SOURCE,
            LAYOUT_DIRECT_GENERIC_READ,
        ] {
            let taken = |flags, made, format, samples| taken([u, to], flags, made, format, samples);
            assert_eq!(taken(1, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Cleared), "layout {to}");
            assert_eq!(taken(1, UNORDERED, R11G11B10, 1), Some(Taken::Copied), "layout {to}");
            assert_eq!(taken(1, UNORDERED, RGBA8_TYPELESS, 1), Some(Taken::Copied), "layout {to}");
            assert_eq!(taken(1, TARGET | UNORDERED, RGBA8_TYPELESS, 1), Some(Taken::Other), "layout {to}");
            assert_eq!(taken(0, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Kept), "layout {to}");
            assert_eq!(taken(1, TARGET, R11G11B10, 4), Some(Taken::Samples), "layout {to}");
            assert_eq!(taken(1, DEPTH, 40, 1), Some(Taken::Other), "layout {to}");
            assert_eq!(taken(1, NONE, R11G11B10, 1), Some(Taken::Other), "layout {to}");
        }
        for to in [LAYOUT_RENDER_TARGET, LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_COPY_DEST, LAYOUT_RESOLVE_DEST] {
            assert_eq!(taken([u, to], 1, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Written), "layout {to}");
        }
        assert_eq!(taken([LAYOUT_RENDER_TARGET, LAYOUT_UNORDERED_ACCESS], 1, TARGET, R11G11B10, 1), None);
        assert_eq!(taken([LAYOUT_SHADER_RESOURCE, u], 1, TARGET, R11G11B10, 1), None);
        assert_eq!((SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET), (0x40, 0x8));
    }

    #[test]
    fn exposure_wait_orders_sums_and_meters_without_widening_indirect() {
        assert_eq!(EXPOSURE_WAIT.sync, [SYNC_COMPUTE_SHADING; 2]);
        assert_eq!(EXPOSURE_WAIT.access, [ACCESS_UNORDERED_ACCESS; 2]);
        assert!(EXPOSURE_WAIT.global_takes());
        assert!(EXPOSURE_WAIT.known());
        assert!(!EXPOSURE_WAIT.orders_indirect());
        assert_ne!(EXPOSURE_WAIT, FULL);

        assert_eq!(EXPOSURE_FLUSH.sync, [SYNC_ALL, SYNC_COMPUTE_SHADING]);
        assert_eq!(EXPOSURE_FLUSH.access, [ACCESS_COMMON, ACCESS_COMMON]);
        assert!(EXPOSURE_FLUSH.global_takes());
        assert!(EXPOSURE_FLUSH.known());

        let ahead = |flushes, waits, hash| exposure_barriers(None, flushes, waits, hash);
        assert_eq!(ahead(true, true, EXPOSURE_SUMS), &[EXPOSURE_FLUSH, EXPOSURE_WAIT]);
        assert_eq!(ahead(true, true, EXPOSURE_METERS), &[EXPOSURE_FLUSH]);
        assert_eq!(ahead(false, true, EXPOSURE_SUMS), &[EXPOSURE_WAIT]);
        assert!(ahead(false, true, EXPOSURE_METERS).is_empty());
        for hash in [
            EXPOSURE_SUMS,
            "214CAE4F6E1EF745",
            EXPOSURE_SUMS_FLAT,
            EXPOSURE_METERS,
            "E622B718B6D9B057",
            EXPOSURE_METERS_FLAT,
        ] {
            assert!(weighs_exposure(hash));
            assert!(!sums_left_out(hash));
            assert_eq!(ahead(false, false, hash), &[EXPOSURE_WAIT]);
            assert!(exposure_barriers(Some(false), true, true, hash).is_empty());
        }
        for hash in [EXPOSURE_CLEARS, "6318f669e4f17d65", "", "214cae4f6e1ef74"] {
            assert!(!weighs_exposure(hash));
            for asked in [None, Some(true), Some(false)] {
                assert!(exposure_barriers(asked, true, false, hash).is_empty());
            }
        }
        assert_eq!(
            [0, 19, 20, 39, 40, 60].map(|s| empty_stretch(s, 20)),
            [false, false, true, true, false, true]
        );
    }

    #[test]
    fn smoke_volume_alone_skips_pool_zero_clear_and_preserves_discard_sync() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16_FLOAT, DXGI_FORMAT_R32_FLOAT};

        let smoke_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            Width: 32,
            Height: 16,
            DepthOrArraySize: 64,
            MipLevels: 1,
            Format: DXGI_FORMAT_R16_FLOAT,
            ..Default::default()
        };
        for uav in [LAYOUT_UNORDERED_ACCESS, LAYOUT_DIRECT_UNORDERED_ACCESS, 26] {
            assert!(is_smoke_volume_uav_discard(
                &smoke_desc,
                [LAYOUT_UNDEFINED, uav],
                BARRIER_FLAG_DISCARD,
                WHOLE,
            ));
        }
        assert!(is_smoke_volume_uav_discard(
            &smoke_desc,
            [LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS],
            BARRIER_FLAG_DISCARD,
            [0, 0, 0, 0, 0, 0],
        ));
        for other in [
            D3D12_RESOURCE_DESC { DepthOrArraySize: 32, ..smoke_desc },
            D3D12_RESOURCE_DESC { Width: 64, ..smoke_desc },
            D3D12_RESOURCE_DESC { MipLevels: 2, ..smoke_desc },
            D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R32_FLOAT, ..smoke_desc },
            D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, ..smoke_desc },
        ] {
            assert!(!is_smoke_volume_uav_discard(
                &other,
                [LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS],
                BARRIER_FLAG_DISCARD,
                WHOLE,
            ));
        }
        assert!(!is_smoke_volume_uav_discard(
            &smoke_desc,
            [LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE],
            BARRIER_FLAG_DISCARD,
            WHOLE,
        ));
        assert!(!is_smoke_volume_uav_discard(
            &smoke_desc,
            [LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS],
            0,
            WHOLE,
        ));

        let mut sync_before = SYNC_NONE;
        let mut flags = 0;
        preserve_skipped_discard_transition(
            [LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS],
            &mut sync_before,
            &mut flags,
        );
        assert_eq!(sync_before, SYNC_ALL);
        assert_eq!(flags, BARRIER_FLAG_DISCARD);
    }

    fn tex(resource: usize, sub: u32, from: u32, to: u32, flags: u32) -> Texture {
        Texture {
            sync: [from, to],
            access: [from, to],
            layout: [from, to],
            resource: resource as *mut core::ffi::c_void,
            sub: [sub, 0, 0, 0, 0, 0],
            flags,
        }
    }

    fn ranged(resource: usize, sub: [u32; 6], from: u32, to: u32, flags: u32) -> Texture {
        Texture {
            sync: [from, to],
            access: [from, to],
            layout: [from, to],
            resource: resource as *mut core::ffi::c_void,
            sub,
            flags,
        }
    }

    fn batch(textures: &[Texture], zeroed: &[usize]) -> (Vec<Texture>, Vec<Texture>, Vec<usize>) {
        let mut scratch = BatchScratch::new();
        zeroed_batch(textures, zeroed, &mut scratch);
        (scratch.first.clone(), scratch.then.clone(), scratch.cleared.clone())
    }

    #[test]
    fn a_resource_named_twice_is_cleared_once_and_restored_to_its_final_layout() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, 4, 0),
            tex(0x1000, 0, LAYOUT_COPY_SOURCE, LAYOUT_GENERIC_READ, 0),
            tex(0x1000, 1, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0]);
        assert_eq!(first.len(), 3);
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[0].access[1], ACCESS_RENDER_TARGET);
        assert_eq!(first[0].sync[1], SYNC_RENDER_TARGET);
        assert_eq!(first[1].resource as usize, 0x2000);
        assert_eq!(first[1].layout, textures[2].layout);
        assert_eq!(first[2].sub, textures[4].sub);
        assert_eq!(first[2].layout, textures[4].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ]);
        assert_eq!(then[0].sync[1], textures[3].sync[1]);
        assert_eq!(then[0].access[1], textures[3].access[1]);
    }

    #[test]
    fn a_resource_named_once_keeps_its_whole_batch() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0]);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].layout, textures[1].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE]);
    }

    #[test]
    fn ranges_overlap_is_whole_and_index_and_span() {
        let whole = WHOLE;
        let s0 = [0, 0, 0, 0, 0, 0];
        let s1 = [1, 0, 0, 0, 0, 0];
        let r12 = [1, 2, 0, 2, 0, 1];
        assert!(ranges_overlap(whole, s1));
        assert!(ranges_overlap(s1, whole));
        assert!(!ranges_overlap(s0, s1));
        assert!(ranges_overlap([0, 0, 0, 1, 0, 1], s0));
        assert!(!ranges_overlap(s0, [1, 0, 0, 1, 0, 1]));
        assert!(ranges_overlap(s1, s1));
        assert!(ranges_overlap(s1, r12));
        assert!(ranges_overlap(r12, [2, 2, 1, 2, 0, 1]));
        assert!(!ranges_overlap(r12, [3, 1, 2, 1, 0, 1]));
        assert!(ranges_overlap(r12, r12));
    }

    #[test]
    fn an_overlapping_later_range_leaves_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty());
        assert!(then.is_empty());
        assert_eq!(first.len(), 3);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout);
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    #[test]
    fn crossing_ranges_leave_the_batch_and_disjoint_ones_collapse() {
        let crossing = [2, 2, 1, 2, 0, 1];
        let apart = [3, 1, 2, 1, 0, 1];
        let picked = [1, 2, 0, 2, 0, 1];
        let textures = [
            ranged(0x1000, picked, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, crossing, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty());
        assert!(then.is_empty());
        assert_eq!(first.len(), 2);
        let textures = [
            ranged(0x1000, picked, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, apart, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            ranged(0x1000, picked, LAYOUT_COPY_SOURCE, LAYOUT_GENERIC_READ, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, vec![0]);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].sub, apart);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ]);
    }

    #[test]
    fn a_single_subresource_against_a_later_range_is_taken_to_meet_it() {
        let textures = [
            tex(0x1000, 5, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [1, 2, 0, 2, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty());
        assert!(then.is_empty());
        assert_eq!(first.len(), 2);
    }

    #[test]
    fn two_singles_of_one_index_leave_the_batch_as_the_title_stated() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [0, 0, 0, 1, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty());
        assert!(then.is_empty());
        assert_eq!(first.len(), 2);
    }

    #[test]
    fn singles_of_distinct_indices_still_collapse() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [1, 0, 0, 1, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0]);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE]);
    }

    #[test]
    fn both_overlapping_entries_in_the_set_leave_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[0, 1]);
        assert!(cleared.is_empty());
        assert!(then.is_empty());
        assert_eq!(first.len(), 2);
    }

    #[test]
    fn an_overlapping_earlier_range_leaves_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[1]);
        assert!(cleared.is_empty());
        assert!(then.is_empty());
        assert_eq!(first.len(), 2);
    }

    #[test]
    fn a_failed_view_reserve_leaves_the_batch_as_the_title_stated() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let mut scratch = BatchScratch::new();
        assert!(zero_plan(&textures, &[0], 16, |_| Err(()), &mut scratch).is_none());
        assert!(zero_plan(&textures, &[0], 16, |_| Ok(()), &mut scratch).is_some());
        assert_eq!(scratch.cleared, vec![0]);
        assert_eq!(scratch.then.len(), 1);
        assert_eq!(scratch.first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        let calls = std::cell::Cell::new(0);
        zero_plan(
            &textures,
            &[0],
            0,
            |_| {
                calls.set(calls.get() + 1);
                Ok(())
            },
            &mut scratch,
        )
        .unwrap();
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn a_failed_plan_after_a_planned_one_carries_no_stale_state() {
        let planned = [tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1)];
        let failed = [tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0)];
        let mut scratch = BatchScratch::new();
        assert!(zero_plan(&planned, &[0], 0, |_| Ok(()), &mut scratch).is_some());
        assert_eq!(scratch.cleared, vec![0]);
        assert!(zero_plan(&failed, &[0], 16, |_| Err(()), &mut scratch).is_none());
        assert!(scratch.cleared.is_empty());
        assert!(scratch.then.is_empty());
        assert!(scratch.first.is_empty());
    }

    #[test]
    fn a_texture_the_call_lets_go_again_is_given_no_zeros() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[0, 2]);
        assert_eq!(cleared, [2]);
        assert_eq!(
            first.iter().map(|t| t.layout).collect::<Vec<_>>(),
            [
                [LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE],
                [LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED],
                [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET],
            ]
        );
        assert_eq!(then.iter().map(|t| t.resource as usize).collect::<Vec<_>>(), [0x2000]);
        let (there, back) = copied_batch(&textures, &[0, 2]);
        assert_eq!(there.iter().map(|t| t.resource as usize).collect::<Vec<_>>(), [0x2000]);
        assert_eq!(back.len(), 1);
    }

    #[test]
    fn zeros_are_copied_in_behind_the_titles_batch() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
            tex(0x1000, 0, LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
            ranged(0x2000, WHOLE, LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ, 0),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_GENERIC_READ, 1),
        ];
        let (there, back) = copied_batch(&textures, &[0, 2, 4]);
        assert_eq!((there.len(), back.len()), (1, 1));
        let (there, back) = (there[0], back[0]);
        assert_eq!((there.resource as usize, back.resource as usize), (0x1000, 0x1000));
        assert_eq!(
            (there.layout, back.layout),
            ([LAYOUT_GENERIC_READ, LAYOUT_COPY_DEST], [LAYOUT_COPY_DEST, LAYOUT_GENERIC_READ])
        );
        assert_eq!((there.sync, back.sync), ([SYNC_ALL, SYNC_COPY], [SYNC_COPY, textures[4].sync[1]]));
        assert_eq!((there.access[1], back.access), (ACCESS_COPY_DEST, [ACCESS_COPY_DEST, textures[4].access[1]]));
        assert_eq!((there.flags, back.flags), (0, 0));
    }

    #[test]
    fn zeros_wait_for_what_used_the_memory_before() {
        let mut entry = tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1);
        for (stated, waits) in [(SYNC_NONE, SYNC_ALL), (SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING)] {
            entry.sync = [stated, SYNC_COMPUTE_SHADING];
            entry.access[0] = ACCESS_NO_ACCESS;
            wait_for_the_memory(&mut entry);
            assert_eq!((entry.sync, entry.access[0]), ([waits, SYNC_COMPUTE_SHADING], ACCESS_NO_ACCESS));
        }
    }

    #[test]
    fn boxes_of_zeros_cover_a_subresource_once() {
        for (height, depth, pitch) in [(2160, 1, 30720), (90, 128, 1280), (1025, 1, 8192), (1100, 3, 8192), (1, 1, 256)] {
            let mut seen = vec![0u8; (height * depth) as usize];
            for [y, z, rows, slices] in zero_boxes(height, depth, pitch) {
                assert!(u64::from(rows) * u64::from(slices) * u64::from(pitch) <= ZERO_TEXELS);
                for z in z..z + slices {
                    for y in y..y + rows {
                        seen[(z * height + y) as usize] += 1;
                    }
                }
            }
            assert!(seen.iter().all(|&n| n == 1), "{height} rows, {depth} slices of {pitch} bytes a row");
        }
        assert_eq!(zero_boxes(2160, 1, 30720).count(), 8);
        assert_eq!(zero_boxes(90, 128, 1280).count(), 2);
    }

    #[test]
    fn every_texture_dimension_has_a_render_target_view_kind() {
        use windows::Win32::Graphics::Direct3D12::*;
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE1D, false), Some(RtvKind::Texture1D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE1D, true), Some(RtvKind::Texture1DArray));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE2D, false), Some(RtvKind::Texture2D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE2D, true), Some(RtvKind::Texture2DArray));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE3D, true), Some(RtvKind::Texture3D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_BUFFER, false), None);
    }
}

/// What becomes of a texture in the alias pool's heap
/// (`crate::poolheap::pooled`) at a title entry that takes it into use out
/// of the undefined layout ([`taken`]).
/// Ported from `larpcity/larp#6026` / `#6271` (GPL-3.0-or-later).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Taken {
    /// Given zeros, by a clear of it as a render target.
    Cleared,
    /// Given zeros, by a copy: one that shaders write and that is no render target.
    Copied,
    /// Discarded into a layout only draws, clears, copies or resolves write it in.
    Written,
    /// With no discard flag.
    Kept,
    /// Of several samples.
    Samples,
    /// A depth texture, a render target of a typeless format, or one that neither
    /// draws nor shaders write.
    Other,
}

fn taken(
    layout: [u32; 2],
    flags: u32,
    made: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
    format: u32,
    samples: u32,
) -> Option<Taken> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    if layout[0] != LAYOUT_UNDEFINED || layout[1] == LAYOUT_UNDEFINED {
        return None;
    }
    let unordered = matches!(layout[1], LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS);
    let target = made.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
    Some(if flags & 1 == 0 {
        Taken::Kept
    } else if written_layout(layout[1]) && !unordered {
        Taken::Written
    } else if samples > 1 {
        Taken::Samples
    } else if target && !typeless(format) {
        Taken::Cleared
    } else if !target && made.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        Taken::Copied
    } else {
        Taken::Other
    })
}

fn is_whole_single_subresource(sub: [u32; 6]) -> bool {
    sub[0] == ALL_SUBRESOURCES
        || (sub[1] == 0 && sub[0] == 0)
        || (sub[0] == 0 && sub[1] >= 1 && sub[2] == 0 && sub[3] >= 1 && sub[4] == 0 && sub[5] >= 1)
}

/// Whether the pooled explosion-smoke 3D volume zero-clear skip is active on
/// this host (AMD Radeon only; NVIDIA and Intel keep the normal zero-fill).
fn smoke_clear_skipped() -> bool {
    crate::host::host().is_some_and(|h| h.is_amd())
}

/// Whether a pooled alias-heap texture transition is the 32x16x64 1-mip
/// `DXGI_FORMAT_R16_FLOAT` (`54`) 3D volume discarded into `UNORDERED_ACCESS`.
/// The title overwrites the entire volume before reading it, and zero-clearing
/// it blackens explosion smoke on Radeon GPUs (PengVIn & ButterCream finding,
/// observed on RX 6700 XT).
fn is_smoke_volume_uav_discard(
    desc: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
    layout: [u32; 2],
    flags: u32,
    sub: [u32; 6],
) -> bool {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_FLOAT;
    layout[0] == LAYOUT_UNDEFINED
        && matches!(
            layout[1],
            LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS | 26
        )
        && (flags & BARRIER_FLAG_DISCARD) != 0
        && desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D
        && desc.Format == DXGI_FORMAT_R16_FLOAT
        && (desc.Width, desc.Height, desc.DepthOrArraySize, desc.MipLevels.max(1)) == (32, 16, 64, 1)
        && is_whole_single_subresource(sub)
}

/// Preserves RDNA 2/3 DCC metadata reset and cross-member alias-pool memory
/// ordering when skipping a pooled texture's zero-fill: upgrades `SYNC_NONE` on
/// `sync_before` to `SYNC_ALL` (matching [`wait_for_the_memory`]) and keeps
/// `BARRIER_FLAG_DISCARD` set on the `LAYOUT_UNDEFINED -> target` transition.
fn preserve_skipped_discard_transition(layout: [u32; 2], sync_before: &mut u32, flags: &mut u32) {
    if layout[0] != LAYOUT_UNDEFINED || layout[1] == LAYOUT_UNDEFINED {
        return;
    }
    if *sync_before == SYNC_NONE {
        *sync_before = SYNC_ALL;
    }
    *flags |= BARRIER_FLAG_DISCARD;
}

fn note_taken(taken: Taken) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    const SAID_AT: u64 = 1 << 17;
    static SEEN: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
    static ALL: AtomicU64 = AtomicU64::new(0);
    if ALL.load(Relaxed) >= SAID_AT {
        return;
    }
    SEEN[taken as usize].fetch_add(1, Relaxed);
    if ALL.fetch_add(1, Relaxed) + 1 == SAID_AT {
        let n = |taken: Taken| SEEN[taken as usize].load(Relaxed);
        tracing::info!(
            "alias pool: of the first {SAID_AT} times the title took a texture that shares memory into use, {} were given \
             zeros by a clear and {} by a copy; left holding what shares their memory: {} discarded to be drawn, cleared or \
             copied into, {} with no discard, {} of several samples, {} depth textures, typeless targets and others (said once)",
            n(Taken::Cleared),
            n(Taken::Copied),
            n(Taken::Written),
            n(Taken::Kept),
            n(Taken::Samples),
            n(Taken::Other),
        );
    }
}

fn typeless(format: u32) -> bool {
    matches!(format, 1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97)
}

fn zeroed_batch(textures: &[Texture], zeroed: &[usize], scratch: &mut BatchScratch) {
    scratch.split(textures.len(), zeroed.len());
    for &i in zeroed {
        let t = textures[i];
        if scratch.cleared.iter().any(|&c| textures[c].resource == t.resource && textures[c].sub == t.sub) {
            continue;
        }
        let Some(last) = chain_end(textures, i) else { continue };
        scratch.cleared.push(i);
        let fin = textures[last];
        scratch.then.push(Texture {
            sync: [SYNC_RENDER_TARGET, fin.sync[1]],
            access: [ACCESS_RENDER_TARGET, fin.access[1]],
            layout: [LAYOUT_RENDER_TARGET, fin.layout[1]],
            resource: t.resource,
            sub: t.sub,
            flags: 0,
        });
        for j in i + 1..=last {
            if textures[j].resource == t.resource && textures[j].sub == t.sub {
                scratch.dropped[j] = true;
            }
        }
    }
    for (idx, t) in textures.iter().enumerate() {
        if scratch.dropped[idx] {
            continue;
        }
        let mut e = *t;
        if scratch.cleared.contains(&idx) {
            e.layout[1] = LAYOUT_RENDER_TARGET;
            e.access[1] = ACCESS_RENDER_TARGET;
            e.sync[1] = SYNC_RENDER_TARGET;
        }
        scratch.first.push(e);
    }
}

struct BatchScratch {
    cleared: Vec<usize>,
    dropped: Vec<bool>,
    then: Vec<Texture>,
    first: Vec<Texture>,
}

impl BatchScratch {
    fn new() -> Self {
        BatchScratch { cleared: Vec::new(), dropped: Vec::new(), then: Vec::new(), first: Vec::new() }
    }

    fn split(&mut self, textures: usize, zeroed: usize) {
        self.cleared.clear();
        self.dropped.clear();
        self.dropped.resize(textures, false);
        self.then.clear();
        self.then.reserve(zeroed);
        self.first.clear();
        self.first.reserve(textures);
    }
}

fn chain_end(textures: &[Texture], i: usize) -> Option<usize> {
    let t = textures[i];
    let of = |e: &Texture| e.resource == t.resource;
    if textures.iter().any(|e| of(e) && e.sub != t.sub && ranges_overlap(t.sub, e.sub)) {
        return None;
    }
    let last = textures.iter().rposition(|e| of(e) && e.sub == t.sub)?;
    (textures[last].layout[1] != LAYOUT_UNDEFINED).then_some(last)
}

fn copied_batch(textures: &[Texture], copied: &[usize]) -> (Vec<Texture>, Vec<Texture>) {
    let (mut there, mut back) = (Vec::<Texture>::new(), Vec::new());
    for &i in copied {
        let Some(last) = chain_end(textures, i) else { continue };
        let t = textures[last];
        if there.iter().any(|e| e.resource == t.resource && e.sub == t.sub) {
            continue;
        }
        there.push(Texture {
            sync: [SYNC_ALL, SYNC_COPY],
            access: [t.access[1], ACCESS_COPY_DEST],
            layout: [t.layout[1], LAYOUT_COPY_DEST],
            flags: 0,
            ..t
        });
        back.push(Texture {
            sync: [SYNC_COPY, t.sync[1]],
            access: [ACCESS_COPY_DEST, t.access[1]],
            layout: [LAYOUT_COPY_DEST, t.layout[1]],
            flags: 0,
            ..t
        });
    }
    (there, back)
}

fn wait_for_the_memory(entry: &mut Texture) {
    if entry.sync[0] == SYNC_NONE {
        entry.sync[0] = SYNC_ALL;
    }
}

fn ranges_overlap(a: [u32; 6], b: [u32; 6]) -> bool {
    if a == b {
        return true;
    }
    if a[0] == ALL_SUBRESOURCES || b[0] == ALL_SUBRESOURCES {
        return true;
    }
    let a_single = a[1] == 0;
    let b_single = b[1] == 0;
    if a_single && b_single {
        return a[0] == b[0];
    }
    if a_single || b_single {
        return true;
    }
    a[0] < b[0].saturating_add(b[1])
        && b[0] < a[0].saturating_add(a[1])
        && a[2] < b[2].saturating_add(b[3].max(1))
        && b[2] < a[2].saturating_add(a[3].max(1))
}

fn zero_textures(list: &HostList, read: &mut Read) {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    static SAID: AtomicBool = AtomicBool::new(false);
    static SKIPPED: AtomicBool = AtomicBool::new(false);
    for &i in read.zeroed.iter().chain(&read.copied) {
        wait_for_the_memory(&mut read.textures[i]);
    }
    let needed = cleared_slots(&read.textures, &read.zeroed);
    SCRATCH.with(|scratch| {
        let mut scratch = scratch.borrow_mut();
        let scratch = scratch.get_or_insert_with(BatchScratch::new);
        let planned = zero_plan(&read.textures, &read.zeroed, needed, reserve_views, scratch);
        if planned.is_none() && !SKIPPED.load(Relaxed) {
            SKIPPED.store(true, Relaxed);
            tracing::warn!("alias pool: render target clears skipped, the view heap could not be grown (said once)");
        }
        let first: &[Texture] = if planned.is_some() { &scratch.first } else { &read.textures };
        record(&list.list7, &read.kept, first);
        for &i in &scratch.cleared {
            let t = &read.textures[i];
            // SAFETY: the texture is borrowed from `read.copies`, live for the call.
            let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }) else { continue };
            clear_range(&list.list7, texture, t.sub);
        }
        if !read.copied.is_empty()
            && let Some(zeros) = zero_texels()
        {
            let (there, back) = copied_batch(&read.textures, &read.copied);
            if !there.is_empty() {
                record(&list.list7, &[], &there);
                for t in &there {
                    // SAFETY: as above.
                    let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }) else { continue };
                    copy_zeros(&list.list7, texture, t.sub, zeros);
                }
                scratch.then.extend(back);
            }
        }
        if !scratch.then.is_empty() {
            record(&list.list7, &[], &scratch.then);
        }
        if !scratch.cleared.is_empty() && !SAID.load(Relaxed) {
            SAID.store(true, Relaxed);
            tracing::info!(
                "alias pool: a render target the title takes into use for its shaders with discard is cleared to zero, as the \
                 console's discard leaves it (said once)"
            );
        }
    });
}

thread_local! {
    static SCRATCH: std::cell::RefCell<Option<BatchScratch>> = const { std::cell::RefCell::new(None) };
}

const ZERO_TEXELS: u64 = 8 << 20;

fn zero_texels() -> Option<&'static ID3D12Resource> {
    static ZEROS: std::sync::OnceLock<Option<ID3D12Resource>> = std::sync::OnceLock::new();
    ZEROS
        .get_or_init(|| {
            let zeros = crate::host::host()?.uav_buffer(crate::hostmem::Pool::Copies, ZERO_TEXELS)?;
            crate::host::name(&zeros, || "zeros for the alias pool's textures".to_owned());
            Some(zeros)
        })
        .as_ref()
}

fn zero_boxes(height: u32, depth: u32, pitch: u32) -> impl Iterator<Item = [u32; 4]> {
    let slice = u64::from(height) * u64::from(pitch);
    let (rows, slices) = if slice <= ZERO_TEXELS {
        (height, ZERO_TEXELS / slice.max(1))
    } else {
        ((ZERO_TEXELS / u64::from(pitch)) as u32, 1)
    };
    (0..depth)
        .step_by(slices as usize)
        .flat_map(move |z| {
            (0..height)
                .step_by(rows as usize)
                .map(move |y| [y, z, rows.min(height - y), depth.min(z + slices as u32) - z])
        })
}

fn copy_zeros(list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource, sub: [u32; 6], zeros: &ID3D12Resource) {
    use windows::Win32::Graphics::Direct3D12::*;
    let Some(host) = crate::host::host() else { return };
    // SAFETY: a plain query on a live resource.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels).max(1);
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(desc.DepthOrArraySize).max(1)
    };
    let (mip_range, slice_range) = clear_ranges(mips, slices, sub);
    for index in slice_range.flat_map(|slice| mip_range.clone().map(move |mip| mip + slice * mips)) {
        let mut whole = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        // SAFETY: a plain query of the device for one subresource.
        unsafe { host.device.GetCopyableFootprints(&desc, index, 1, 0, Some(&mut whole), None, None, None) };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: index },
        };
        for [y, z, height, depth] in zero_boxes(whole.Footprint.Height, whole.Footprint.Depth, whole.Footprint.RowPitch)
        {
            let from = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above.
                pResource: unsafe { std::mem::transmute_copy(zeros) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Height: height, Depth: depth, ..whole.Footprint },
                    },
                },
            };
            // SAFETY: an open list, a live texture the list holds and a buffer that is never let go.
            unsafe { list.CopyTextureRegion(&to, 0, y, z, &from, None) };
        }
        // For the frame line (`crate::submitcpu`): the bytes a copy zeroed.
        let footprint = whole.Footprint;
        crate::submitcpu::zeroed(
            u64::from(footprint.RowPitch) * u64::from(footprint.Height) * u64::from(footprint.Depth),
            true,
        );
    }
}

fn zero_plan(
    textures: &[Texture],
    zeroed: &[usize],
    needed: usize,
    reserve: impl FnOnce(usize) -> Result<(), ()>,
    scratch: &mut BatchScratch,
) -> Option<()> {
    if needed > 0 && reserve(needed).is_err() {
        scratch.cleared.clear();
        scratch.then.clear();
        scratch.first.clear();
        return None;
    }
    zeroed_batch(textures, zeroed, scratch);
    Some(())
}

fn cleared_slots(textures: &[Texture], zeroed: &[usize]) -> usize {
    use windows::Win32::Graphics::Direct3D12::*;
    let mut needed = 0usize;
    for &i in zeroed {
        // SAFETY: the texture is borrowed from `read.copies`, live for the call.
        let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&textures[i].resource) }) else { continue };
        // SAFETY: a plain query on a live resource.
        let desc = unsafe { texture.GetDesc() };
        let mips = u32::from(desc.MipLevels).max(1);
        let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
            1
        } else {
            u32::from(desc.DepthOrArraySize).max(1)
        };
        let (mip_range, slice_range) = clear_ranges(mips, slices, textures[i].sub);
        needed = needed.max(mip_range.len() * slice_range.len());
    }
    needed
}

fn reserve_views(capacity: usize) -> Result<(), ()> {
    use windows::Win32::Graphics::Direct3D12::*;
    let Some(host) = crate::host::host() else { return Err(()) };
    RTV_VIEWS.with(|views| {
        let mut views = views.borrow_mut();
        if views.as_ref().is_none_or(|(_, held)| *held < capacity as u32) {
            // SAFETY: a plain creation on our device.
            let made = unsafe {
                host.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: capacity.max(16) as u32,
                    ..Default::default()
                })
            };
            let Ok(made) = made else { return Err(()) };
            *views = Some((made, capacity.max(16) as u32));
        }
        Ok(())
    })
}

thread_local! {
    static RTV_VIEWS: std::cell::RefCell<Option<(ID3D12DescriptorHeap, u32)>> = const { std::cell::RefCell::new(None) };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RtvKind {
    Texture1D,
    Texture1DArray,
    Texture2D,
    Texture2DArray,
    Texture3D,
}

fn rtv_kind(dimension: D3D12_RESOURCE_DIMENSION, array: bool) -> Option<RtvKind> {
    use windows::Win32::Graphics::Direct3D12::*;
    match dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE1D => Some(if array { RtvKind::Texture1DArray } else { RtvKind::Texture1D }),
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => Some(if array { RtvKind::Texture2DArray } else { RtvKind::Texture2D }),
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => Some(RtvKind::Texture3D),
        _ => None,
    }
}

fn clear_range(list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource, sub: [u32; 6]) {
    use windows::Win32::Graphics::Direct3D12::*;
    // SAFETY: a plain query on a live resource.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels).max(1);
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(desc.DepthOrArraySize).max(1)
    };
    let (mip_range, slice_range) = clear_ranges(mips, slices, sub);
    let count = mip_range.len() as u32 * slice_range.len() as u32;
    if count == 0 {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    RTV_VIEWS.with(|views| {
        let held = views.borrow();
        let Some((heap, _)) = held.as_ref() else { return };
        // SAFETY: plain queries of a live heap and device.
        let (start, step) = unsafe {
            (
                heap.GetCPUDescriptorHandleForHeapStart(),
                host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV),
            )
        };
        let mut slot = 0usize;
        for mip in mip_range {
            for slice in slice_range.clone() {
                let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + slot * step as usize };
                slot += 1;
                let mut view = D3D12_RENDER_TARGET_VIEW_DESC { Format: desc.Format, ..Default::default() };
                match rtv_kind(desc.Dimension, desc.DepthOrArraySize > 1) {
                    Some(RtvKind::Texture3D) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE3D;
                        view.Anonymous.Texture3D = D3D12_TEX3D_RTV { MipSlice: mip, FirstWSlice: 0, WSize: u32::MAX };
                    }
                    Some(RtvKind::Texture2DArray) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DARRAY;
                        view.Anonymous.Texture2DArray =
                            D3D12_TEX2D_ARRAY_RTV { MipSlice: mip, FirstArraySlice: slice, ArraySize: 1, PlaneSlice: 0 };
                    }
                    Some(RtvKind::Texture2D) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2D;
                        view.Anonymous.Texture2D = D3D12_TEX2D_RTV { MipSlice: mip, PlaneSlice: 0 };
                    }
                    Some(RtvKind::Texture1DArray) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE1DARRAY;
                        view.Anonymous.Texture1DArray =
                            D3D12_TEX1D_ARRAY_RTV { MipSlice: mip, FirstArraySlice: slice, ArraySize: 1 };
                    }
                    Some(RtvKind::Texture1D) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE1D;
                        view.Anonymous.Texture1D = D3D12_TEX1D_RTV { MipSlice: mip };
                    }
                    None => return,
                }
                // SAFETY: a slot of our heap no other clear of this call
                // uses, a live resource and a view of a subresource it has.
                unsafe {
                    host.device.CreateRenderTargetView(texture, Some(&view), handle);
                    list.ClearRenderTargetView(handle, &[0.0; 4], None);
                }
                // For the frame line (`crate::submitcpu`): the bytes the clear zeroed.
                let mut bytes = 0u64;
                // SAFETY: a plain query of the device for one subresource.
                unsafe {
                    host.device.GetCopyableFootprints(&desc, mip + slice * mips, 1, 0, None, None, None, Some(&mut bytes));
                }
                crate::submitcpu::zeroed(bytes, false);
            }
        }
    });
}

fn clear_ranges(mips: u32, slices: u32, sub: [u32; 6]) -> (std::ops::Range<u32>, std::ops::Range<u32>) {
    if sub[0] == ALL_SUBRESOURCES {
        (0..mips, 0..slices)
    } else if sub[1] == 0 {
        let (mip, slice) = (sub[0] % mips, (sub[0] / mips) % slices);
        (mip..mip + 1, slice..slice + 1)
    } else {
        (
            sub[0]..sub[0].saturating_add(sub[1]).min(mips),
            sub[2]..sub[2].saturating_add(sub[3].max(1)).min(slices),
        )
    }
}

/// Layouts in which a depth texture's UAV colour twin can be read or written.
#[inline]
fn layout_touches_twin(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS | 26 | LAYOUT_COMMON | 18 | 24
    )
}

/// Whether an entry that is not a copy into a twin (host layouts, flags,
/// `written` as `Read::says`) leaves its texture, or its twin, writable or
/// undefined.
fn ends_twin_sync(layout: [u32; 2], flags: u32, written: bool) -> bool {
    written || flags != 0 || layout.contains(&LAYOUT_UNDEFINED) || matches!(layout[1], LAYOUT_COMMON | 18 | 24)
}

/// Pure decision helper for a depth-twin texture barrier: returns
/// `(emit_global, twin_copy)` where `twin_copy` is `Some(true)` for `twin_in`
/// (`depth -> twin`), `Some(false)` for `twin_out` (`twin -> depth`), or `None`.
/// Ported from `skuza-oss/vodka` (v0.7.3, GPL-3.0-or-later).
fn twin_barrier_actions(from: u32, to: u32, flags: u32) -> (bool, Option<bool>) {
    let from_uav = matches!(
        from,
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS | 26
    );
    let to_uav = matches!(
        to,
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS | 26
    );
    let copy =
        if to_uav && !from_uav && from != LAYOUT_UNDEFINED && (flags & BARRIER_FLAG_DISCARD) == 0 {
            Some(true)
        } else if from_uav && !to_uav && to != LAYOUT_UNDEFINED && flags & BARRIER_FLAG_DISCARD == 0
        {
            Some(false)
        } else {
            None
        };
    let emit_global = layout_touches_twin(from) || layout_touches_twin(to);
    (emit_global, copy)
}

/// A legacy resource UAV wait cannot replace a layout change, a split,
/// or the wider ordering implied by COMMON or non-shading stages.
fn pure_twin_wait(r: &TextureRecord) -> bool {
    const SHADING: u32 = SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING | SYNC_ALL_SHADING;
    r.flags == 0
        && r.layout == [LAYOUT_UNORDERED_ACCESS; 2]
        && r.access == [ACCESS_UNORDERED_ACCESS; 2]
        && r.sync.iter().all(|&s| s != SYNC_NONE && s & !SHADING == 0)
}

/// Stage sync mask that covers every legal access in `layout`, keeping
/// `SYNC_NONE` for `LAYOUT_UNDEFINED` (discard/init needs no `SYNC_ALL` drain)
/// and `SYNC_ALL` for generic `COMMON` / `GENERIC_READ` layouts.
#[inline]
fn sync_for_none(layout: u32) -> u32 {
    layout_sync_access(layout).0
}

/// The host `SyncBefore` / `SyncAfter` for a title texture barrier.
///
/// The title's `SyncAfter NONE` ("not accessed after this barrier in the same
/// ExecuteCommandLists scope", true of the console's list) is not true where
/// the host sends several lists in one call and a later one uses the texture
/// again (D3D12 debug layer error 1417). `SyncBefore NONE` has the same issue
/// when an earlier list in the same call accessed the texture, except on a
/// depth texture with unordered access (a twin mapped by `side`), where the
/// debug layer would otherwise lose the layout change (error 1334).
///
/// When `scoped` is true (`REVIVE_SCOPED_TEXTURE_SYNC`, default ON),
/// `LAYOUT_UNDEFINED` before keeps `SYNC_NONE` (discard/init needs no
/// `SYNC_ALL` drain) and specific layouts (`RENDER_TARGET`, `DEPTH_STENCIL_*`,
/// `SHADER_RESOURCE`, `UNORDERED_ACCESS`, `COPY_*`, `RESOLVE_*`) upgrade
/// `SYNC_NONE` to the exact stages legal in that layout rather than full-GPU
/// `SYNC_ALL`. When `scoped` is false (`REVIVE_SCOPED_TEXTURE_SYNC=0`),
/// upgrades fall back to `SYNC_ALL`.
/// Ported from MrEikka/jaxe (`251ce4f5`, GPL-3.0-or-later) and refined for
/// Enhanced Barriers stage scoping.
#[inline]
fn texture_sync(
    before: u32,
    after: u32,
    before_layout: u32,
    after_layout: u32,
    depth_unordered: bool,
    keep_none: bool,
    scoped: bool,
) -> [u32; 2] {
    let before_sync = if before == SYNC_NONE && !keep_none && !depth_unordered {
        if scoped { sync_for_none(before_layout) } else { SYNC_ALL }
    } else {
        before
    };
    let after_sync = if after == SYNC_NONE && !keep_none {
        if scoped { sync_for_none(after_layout) } else { SYNC_ALL }
    } else {
        after
    };
    [before_sync, after_sync]
}

/// The host access of one side of a title texture barrier whose sync
/// [`texture_sync`] made `host_sync` of the title's `sync`.
///
/// `NO_ACCESS` paired with `SYNC_NONE` says the texture is not accessed on that
/// side in the same `ExecuteCommandLists` scope. Where the sync is upgraded
/// because that does not hold on the host, the access must be too: left
/// `NO_ACCESS`, the barrier waits for the stages but names no writes to flush
/// before it, or leaves the texture inaccessible after it (DirectX-Specs
/// `D3D12EnhancedBarriers.md`). It gets the accesses of its layout, as a
/// layer bracket does ([`resting_scope`]). `UNDEFINED` holds nothing and keeps
/// `NO_ACCESS`, as does a `NO_ACCESS` the title states with a sync of its own.
#[inline]
fn texture_access(access: u32, sync: u32, host_sync: u32, layout: u32, scoped: bool) -> u32 {
    if sync == SYNC_NONE && host_sync != SYNC_NONE && access == ACCESS_NO_ACCESS {
        resting_scope(layout, scoped).1
    } else {
        access
    }
}

/// `REVIVE_SCOPED_TEXTURE_SYNC` (default ON; `=0` falls back to `SYNC_ALL`):
/// keeps `SYNC_NONE` on `LAYOUT_UNDEFINED` before-barriers and narrows
/// `SYNC_NONE` upgrades to the layout's legal stages.
fn scoped_texture_sync() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_enabled_by_default("REVIVE_SCOPED_TEXTURE_SYNC"))
}

/// `REVIVE_BARRIERS_TITLE_SYNC_NONE=1`: a title texture barrier's
/// `SyncBefore` / `SyncAfter NONE` is passed as the title gives it, not
/// upgraded to `SYNC_ALL` (error 1417, `Read::texture`).
fn title_sync_none() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("REVIVE_BARRIERS_TITLE_SYNC_NONE")
            .is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true"));
        if on {
            tracing::info!(
                "REVIVE_BARRIERS_TITLE_SYNC_NONE: the title's texture barriers keep their SyncBefore / SyncAfter NONE"
            );
        }
        on
    })
}


#[cfg(test)]
mod native_nvidia_barrier_tests {
    use super::*;

    #[test]
    fn weak_access_before_copy_or_indirect_requires_full_ordering() {
        let weak = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING], access: FULL.access };
        let copy = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_COPY], access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE] };
        let indirect = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT], access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT] };
        let split = Global { sync: [SYNC_SPLIT, SYNC_COPY], ..weak };
        let copy_unspecified = Global { access: [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON], ..copy };

        assert!(needs_full_ahead_of_copies(&[weak, copy], &[]));
        assert!(needs_full_ahead_of_copies(&[weak, indirect], &[]));
        assert!(needs_full_ahead_of_copies(&[copy_unspecified], &[]));
        assert!(!needs_full_ahead_of_copies(&[copy, indirect], &[]));
        assert!(!needs_full_ahead_of_copies(&[weak], &[]));
        assert!(!needs_full_ahead_of_copies(&[split], &[]));
        assert!(!needs_full_ahead_of_copies(&[FULL, weak, indirect], &[]));

        // Global dedup already knows how to replace a call's ordinary globals
        // with FULL and preserve a split half.
        let mut globals = vec![weak, indirect, split, FULL];
        dedup_globals(&mut globals);
        assert_eq!(globals, [FULL, split]);
    }

    #[test]
    fn a_weak_texture_can_trigger_a_buffer_wait_but_does_not_trigger_one_by_itself() {
        let copy = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
        };
        let texture = Texture {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: FULL.access,
            layout: [LAYOUT_UNORDERED_ACCESS, LAYOUT_COPY_SOURCE],
            resource: std::ptr::null_mut(),
            sub: [0; 6],
            flags: 0,
        };
        assert!(!needs_full_ahead_of_copies(&[], &[texture]));
        assert!(needs_full_ahead_of_copies(&[copy], &[texture]));
        let split = Texture { sync: [SYNC_SPLIT, SYNC_COPY], ..texture };
        assert!(!needs_full_ahead_of_copies(&[copy], &[split]));
    }
}
