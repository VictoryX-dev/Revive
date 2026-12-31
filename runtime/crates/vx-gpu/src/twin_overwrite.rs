//! Full-overwrite depth-plane `twin_in` copy elision (`REVIVE_TWIN_OVERWRITE_SKIP`).
//!
//! When a depth/stencil texture transitions into `UNORDERED_ACCESS`, `vx-gpu`
//! normally copies the depth (or stencil) plane into its colour twin (`twin_in`)
//! so compute shaders can read/write it as a UAV. That full-resolution copy is
//! 100% wasted in two provably safe cases:
//!
//! 1. **Still-undefined contents (`TwinUndefined`)**: an earlier barrier on the
//!    same command list left the subresource undefined (`LAYOUT_UNDEFINED` or
//!    `BARRIER_FLAG_DISCARD` without alias-pool zeroing/copying), and no draw,
//!    clear, copy, resolve, or `twin_out` wrote it before entering `UAV`.
//! 2. **Deferred `twin_in` + full-coverage write-only compute dispatch**:
//!    `twin_in` is deferred until the first command that could observe the twin.
//!    If the next compute dispatch provably overwrites every texel of every
//!    subresource in `sub` on `twin.colour` without reading it (verified via
//!    static GFX10 SSA/CFG/EXEC/coordinate-surjection analysis plus runtime
//!    dispatch dimensions, UAV descriptor target plane, and alias checks), the
//!    deferred `twin_in` is elided completely — zero copy commands and zero
//!    `COPY_DEST`/`UAV` transitions. Otherwise it is flushed before execution.

use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};
use vx_shader::gfx10::{Fields, Operand};
use vx_shader::io::{self, Input, Io};
use vx_shader::ir::{self, EXEC, Exit, Inst, Program, Reg, Value};
use vx_shader::native::StageIo;
use vx_shader::resource::{self, Resources, Role, Source};
use vx_shader::{Container, FourCC, HwStage, NativeProgram, RootType, native_programs};

use crate::barriers::{WHOLE, subresources_overlap};
use crate::host::twin_sync_indices;
use crate::resource::{HostTexture, Twin};

/// Image dimension proven for a full-overwrite target UAV.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetDim {
    Tex2D,
    Tex2DArray,
}

/// One static descriptor-table UAV binding that a compute shader provably
/// overwrites completely without reading it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FullOverwriteTarget {
    /// Root signature parameter index of the descriptor table.
    pub(crate) table_slot: u8,
    /// Descriptor index within the table (`byte_offset / 32`).
    pub(crate) table_entry: u32,
    /// Image dimension of the store (`Tex2D` or `Tex2DArray`).
    pub(crate) dim: TargetDim,
    /// Guaranteed tile coverage per thread group `[tile_w, tile_h, tile_d]`:
    /// every `(lx, ly, lz)` in `[0..tile_w) x [0..tile_h) x [0..tile_d)` is
    /// written at `(gid.x * tile_w + lx, gid.y * tile_h + ly, gid.z * tile_d + lz)`
    /// by a post-dominating store executing with full (or resinfo-in-bounds) `EXEC`.
    pub(crate) tile: [u32; 3],
}

/// Lazily computed static overwrite proof for a compute shader (`OnceLock` on
/// `crate::pipeline::Shader`, never computed unless a depth twin is pending).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ComputeOverwriteProfile {
    /// True if the shader may access resources via dynamic heap indexing,
    /// indirect jumps, untraced descriptors, or cannot be analyzed cleanly.
    pub(crate) has_dynamic_heap: bool,
    /// Proven write-only full-tile overwrite UAV targets.
    pub(crate) targets: Vec<FullOverwriteTarget>,
}

/// Per-list tracker of depth subresources whose contents are architecturally
/// undefined since a non-zeroed `LAYOUT_UNDEFINED` / `BARRIER_FLAG_DISCARD`
/// barrier on this command list.
#[derive(Default)]
pub(crate) struct TwinUndefined {
    entries: FxHashMap<usize, UndefEntry>,
}

struct UndefEntry {
    pooled: bool,
    undef: Vec<bool>,
}

impl TwinUndefined {
    pub(crate) fn mark(&mut self, depth: usize, pooled: bool, count: usize, indices: &[u32]) {
        if indices.is_empty() || count == 0 {
            return;
        }
        let e = self
            .entries
            .entry(depth)
            .or_insert_with(|| UndefEntry { pooled, undef: vec![false; count] });
        if e.undef.len() != count {
            *e = UndefEntry { pooled, undef: vec![false; count] };
        }
        for &i in indices {
            if let Some(u) = e.undef.get_mut(i as usize) {
                *u = true;
            }
        }
    }

    pub(crate) fn is_all_undefined(&self, depth: usize, indices: &[u32]) -> bool {
        !indices.is_empty()
            && self
                .entries
                .get(&depth)
                .is_some_and(|e| indices.iter().all(|&i| e.undef.get(i as usize) == Some(&true)))
    }

    /// `indices` empty: clears all subresources of `depth`.
    pub(crate) fn clear_sub(&mut self, depth: usize, indices: &[u32]) {
        if indices.is_empty() {
            self.entries.remove(&depth);
        } else if let Some(e) = self.entries.get_mut(&depth) {
            for &i in indices {
                if let Some(u) = e.undef.get_mut(i as usize) {
                    *u = false;
                }
            }
            if e.undef.iter().all(|&u| !u) {
                self.entries.remove(&depth);
            }
        }
    }

    pub(crate) fn pool_taken(&mut self) {
        self.entries.retain(|_, e| !e.pooled);
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A deferred `twin_in` (`depth -> twin.colour`) copy waiting to see whether
/// the first consuming compute dispatch overwrites `sub` completely.
pub(crate) struct PendingTwinIn {
    pub(crate) depth: Arc<HostTexture>,
    pub(crate) twin: Arc<Twin>,
    pub(crate) sub: [u32; 6],
    /// True once at least one unrelated dispatch ran while this entry stayed pending.
    pub(crate) work_seen: bool,
}

/// A pack entry and an ordinary translation share the native program's
/// store proof. Matching a loose override's interface cannot prove its stores.
pub(crate) fn unverified_replacement(replaced: bool, packed: bool) -> bool {
    replaced && !packed
}

/// May-write set for a whole, same-list planar UAV window. An unclassified
/// operation ends tracking, which falls back to copying both planes.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct PlaneWrites {
    pub(crate) depth: bool,
    pub(crate) stencil: bool,
}

impl PlaneWrites {
    pub(crate) const BOTH: Self = Self {
        depth: true,
        stencil: true,
    };

    pub(crate) fn observe(&mut self, depth: usize, views: &[BoundView]) {
        for v in views.iter().filter(|v| v.is_uav) {
            if v.is_placed {
                *self = Self::BOTH;
            } else if v.depth_id == depth {
                match uav_desc_info(true, 1, v.desc) {
                    Some(info) if info.targets_colour_twin => self.stencil = true,
                    Some(_) => self.depth = true,
                    None => *self = Self::BOTH,
                }
            }
        }
    }
}

/// Snapshot of one bound texture descriptor for runtime overwrite/alias checks.
#[derive(Clone, Debug)]
pub(crate) struct BoundView {
    pub(crate) table_slot: u8,
    pub(crate) table_entry: u32,
    pub(crate) is_uav: bool,
    pub(crate) is_placed: bool,
    pub(crate) depth_id: usize,
    pub(crate) desc: Option<[u32; 10]>,
}

/// Decision for a [`PendingTwinIn`] against the dispatch about to execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DispatchDecision {
    /// Dispatch provably overwrites every texel of `sub` on `twin.colour`
    /// without reading it: drop the pending `twin_in`.
    Elide,
    /// Dispatch provably does not touch this depth texture at all (and has no
    /// dynamic heap indexing): keep the pending `twin_in` deferred.
    KeepPending,
    /// Dispatch may read or partially write the twin: flush `twin_in` now.
    FlushNow,
}

#[derive(Clone, Copy, Debug)]
struct UavDescInfo {
    targets_colour_twin: bool,
    mip_slice: u32,
    first_slice: u32,
    array_size: u32,
}

/// Decodes a title `View::Unordered` description to determine whether it
/// targets `twin.colour` (vs `twin.plane()` on a depth+stencil format) and
/// which `(mip, first_slice, array_size)` it covers, matching
/// `crate::descriptor::host::twin_uav`.
fn uav_desc_info(planar: bool, total_slices: u32, desc: Option<[u32; 10]>) -> Option<UavDescInfo> {
    let Some(w) = desc else {
        // Default UAV desc has format 0 and plane 0: matches single-plane depth
        // twins, never stencil (R8) twins.
        return Some(UavDescInfo {
            targets_colour_twin: !planar,
            mip_slice: 0,
            first_slice: 0,
            array_size: total_slices,
        });
    };
    let fmt = crate::resource::pc_format(w[0]);
    let (mip, first, count, plane) = match w[1] {
        // D3D12_UAV_DIMENSION_TEXTURE2D: [Format, Dim, MipSlice, PlaneSlice]
        4 => (w[2], 0, 1, w[3]),
        // D3D12_UAV_DIMENSION_TEXTURE2DARRAY: [Format, Dim, MipSlice, FirstArraySlice, ArraySize, PlaneSlice]
        5 => {
            let first = w[3];
            let count = if w[4] == u32::MAX {
                total_slices.saturating_sub(first)
            } else {
                w[4]
            };
            (w[2], first, count, w[5])
        }
        _ => return None,
    };
    let targets_colour_twin = if planar { plane == 1 || matches!(fmt, 22 | 47) } else { plane == 0 };
    Some(UavDescInfo {
        targets_colour_twin,
        mip_slice: mip,
        first_slice: first,
        array_size: count,
    })
}

/// Conservative subresource range read by a title `View::Shader` descriptor.
fn srv_sub_range(desc: Option<[u32; 10]>) -> [u32; 6] {
    let Some(w) = desc else { return WHOLE };
    match w[1] {
        // D3D12_SRV_DIMENSION_TEXTURE2D: words[3]=MostDetailedMip, words[4]=MipLevels
        4 => {
            if w[4] == 0 || w[4] == u32::MAX {
                WHOLE
            } else {
                [w[3], w[4], 0, 1, 0, 1]
            }
        }
        // D3D12_SRV_DIMENSION_TEXTURE2DARRAY: words[3]=MostDetailedMip, [4]=MipLevels, [5]=FirstArraySlice, [6]=ArraySize
        5 => {
            if w[4] == 0 || w[4] == u32::MAX || w[6] == 0 || w[6] == u32::MAX {
                WHOLE
            } else {
                [w[3], w[4], w[5], w[6], 0, 1]
            }
        }
        _ => WHOLE,
    }
}

/// Evaluates whether a [`PendingTwinIn`] can be elided, kept pending, or must
/// be flushed before a compute dispatch of `dispatch_groups` runs.
#[expect(
    clippy::too_many_arguments,
    reason = "keep the dispatch proof independent of live device and command-list objects"
)]
pub(crate) fn evaluate_pending_for_dispatch(
    depth_id: usize,
    dims: [u32; 2],
    shape: [u32; 3],
    planar: bool,
    pooled: bool,
    sub: [u32; 6],
    profile: &ComputeOverwriteProfile,
    dispatch_groups: [u32; 3],
    bound_views: &[BoundView],
    has_indexed_views: bool,
    unverified_replacement: bool,
) -> DispatchDecision {
    if profile.has_dynamic_heap || has_indexed_views || unverified_replacement {
        return DispatchDecision::FlushNow;
    }
    if dispatch_groups[0] == 0 || dispatch_groups[1] == 0 || dispatch_groups[2] == 0 {
        return DispatchDecision::FlushNow;
    }

    let mut touches_depth = false;
    let mut placed_view_seen = false;
    for v in bound_views {
        if v.is_placed {
            placed_view_seen = true;
        }
        // A named SRV can be on the same texture but outside this UAV
        // window. Use the same conservative range test as the alias check
        // below. Unknown views and mixed flat/range encodings still overlap.
        if v.depth_id == depth_id
            && (v.is_uav || planar || subresources_overlap(srv_sub_range(v.desc), sub))
        {
            touches_depth = true;
        }
    }
    if pooled && placed_view_seen {
        return DispatchDecision::FlushNow;
    }
    if !touches_depth {
        return DispatchDecision::KeepPending;
    }

    let [mips, slices, _] = shape;
    let indices = twin_sync_indices(planar, sub, mips, slices);
    if indices.is_empty() || dims[0] == 0 || dims[1] == 0 {
        return DispatchDecision::FlushNow;
    }

    let matched_target = profile.targets.iter().find_map(|t| {
        let bv = bound_views.iter().find(|v| {
            v.is_uav && v.table_slot == t.table_slot && v.table_entry == t.table_entry && v.depth_id == depth_id
        })?;
        let info = uav_desc_info(planar, slices, bv.desc)?;
        let array = bv.desc.map_or(slices > 1, |d| d[1] == 5);
        if array != (t.dim == TargetDim::Tex2DArray)
            || !info.targets_colour_twin
            || info.array_size == 0
            || info.mip_slice >= mips
        {
            return None;
        }
        let slice_end = info.first_slice.checked_add(info.array_size)?;
        if slice_end > slices {
            return None;
        }
        let all_sub_covered = indices.iter().all(|&idx| {
            let m = idx % mips;
            let s = idx / mips;
            m == info.mip_slice && s >= info.first_slice && s < slice_end
        });
        if !all_sub_covered {
            return None;
        }
        let mip_w = (dims[0] >> info.mip_slice).max(1);
        let mip_h = (dims[1] >> info.mip_slice).max(1);
        let cov_x = u64::from(dispatch_groups[0]) * u64::from(t.tile[0]) >= u64::from(mip_w);
        let cov_y = u64::from(dispatch_groups[1]) * u64::from(t.tile[1]) >= u64::from(mip_h);
        let cov_z = match t.dim {
            TargetDim::Tex2D => info.array_size == 1 && dispatch_groups[2] >= 1,
            TargetDim::Tex2DArray => u64::from(dispatch_groups[2]) * u64::from(t.tile[2]) >= u64::from(info.array_size),
        };
        (cov_x && cov_y && cov_z).then_some((t.table_slot, t.table_entry))
    });

    let Some((win_slot, win_entry)) = matched_target else {
        return DispatchDecision::FlushNow;
    };

    // Alias safety: no other bound view in this dispatch may read or write
    // overlapping subresources of the same colour twin / depth texture.
    for v in bound_views {
        if v.depth_id != depth_id {
            continue;
        }
        if v.is_uav && v.table_slot == win_slot && v.table_entry == win_entry {
            continue;
        }
        if !v.is_uav {
            let srv_sub = srv_sub_range(v.desc);
            if subresources_overlap(srv_sub, sub) {
                return DispatchDecision::FlushNow;
            }
        } else {
            let Some(other_info) = uav_desc_info(planar, slices, v.desc) else {
                return DispatchDecision::FlushNow;
            };
            if other_info.targets_colour_twin {
                let other_sub = [other_info.mip_slice, 1, other_info.first_slice, other_info.array_size, 0, 1];
                if subresources_overlap(other_sub, sub) {
                    return DispatchDecision::FlushNow;
                }
            }
        }
    }

    DispatchDecision::Elide
}

// ============================================================================
// Static GFX10 Compute Shader Overwrite Proof
// ============================================================================

/// Parses the console shader container and proves which static descriptor-table
/// UAV bindings are unconditionally overwritten across the full dispatched plane.
/// Conservatively returns `has_dynamic_heap = true, targets = []` on any error
/// or unsupported construct.
#[inline]
fn is_compute_stage(stage: &str) -> bool {
    stage.eq_ignore_ascii_case("cs") || stage.eq_ignore_ascii_case("compute")
}

pub(crate) fn analyze_container(stage: &str, container: &[u8]) -> ComputeOverwriteProfile {
    let conservative = || ComputeOverwriteProfile {
        has_dynamic_heap: true,
        targets: Vec::new(),
    };
    if !is_compute_stage(stage) {
        return conservative();
    }
    let Ok(c) = Container::parse(container) else {
        return conservative();
    };
    let Some(dxil) = c.part(FourCC::DXIL) else {
        return conservative();
    };
    let Ok(programs) = native_programs(dxil.data) else {
        return conservative();
    };
    let Some(native) = programs.into_iter().find(|p| p.stage == HwStage::Cs) else {
        return conservative();
    };
    let code = native.patched_code();
    let Ok(program) = ir::build(&code, native.wave64, native.vgprs) else {
        return conservative();
    };
    let Ok(io) = io::raise(&program, &native) else {
        return conservative();
    };
    let Ok(res) = resource::track(&program, &native.layout, native.stage, None) else {
        return conservative();
    };
    analyze_program(&program, &io, &res, &native)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LocalVals {
    Const(u32),
    PerThread(Box<[u32]>),
}

impl LocalVals {
    #[inline]
    fn get(&self, idx: usize) -> u32 {
        match self {
            LocalVals::Const(c) => *c,
            LocalVals::PerThread(v) => v[idx],
        }
    }

    fn all_lt(&self, bound: u32) -> bool {
        match self {
            LocalVals::Const(c) => *c < bound,
            LocalVals::PerThread(v) => v.iter().all(|&x| x < bound),
        }
    }

    fn is_all_zero(&self) -> bool {
        match self {
            LocalVals::Const(0) => true,
            LocalVals::Const(_) => false,
            LocalVals::PerThread(v) => v.iter().all(|&x| x == 0),
        }
    }

    fn map_binary(&self, other: &LocalVals, n: usize, f: impl Fn(u32, u32) -> u32) -> LocalVals {
        match (self, other) {
            (LocalVals::Const(a), LocalVals::Const(b)) => LocalVals::Const(f(*a, *b)),
            _ => LocalVals::PerThread((0..n).map(|i| f(self.get(i), other.get(i))).collect()),
        }
    }

    fn map_ternary(&self, b: &LocalVals, c: &LocalVals, n: usize, f: impl Fn(u32, u32, u32) -> u32) -> LocalVals {
        match (self, b, c) {
            (LocalVals::Const(x), LocalVals::Const(y), LocalVals::Const(z)) => LocalVals::Const(f(*x, *y, *z)),
            _ => LocalVals::PerThread((0..n).map(|i| f(self.get(i), b.get(i), c.get(i))).collect()),
        }
    }

    fn checked_add(&self, other: &LocalVals, n: usize) -> Option<LocalVals> {
        match (self, other) {
            (LocalVals::Const(a), LocalVals::Const(b)) => a.checked_add(*b).map(LocalVals::Const),
            _ => {
                let mut out = Vec::with_capacity(n);
                for i in 0..n {
                    out.push(self.get(i).checked_add(other.get(i))?);
                }
                Some(LocalVals::PerThread(out.into_boxed_slice()))
            }
        }
    }

    fn checked_mul_const(&self, k: u32, n: usize) -> Option<LocalVals> {
        match self {
            LocalVals::Const(a) => a.checked_mul(k).map(LocalVals::Const),
            LocalVals::PerThread(v) => {
                let mut out = Vec::with_capacity(n);
                for &x in v.iter() {
                    out.push(x.checked_mul(k)?);
                }
                Some(LocalVals::PerThread(out.into_boxed_slice()))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SymCoord {
    Local(LocalVals),
    /// Exact `gid[axis] * stride + local[t]` with `stride > 0`.
    Affine { axis: u8, stride: u32, local: LocalVals },
    Unknown,
}

impl SymCoord {
    fn as_const(&self) -> Option<u32> {
        match self {
            SymCoord::Local(LocalVals::Const(c)) => Some(*c),
            _ => None,
        }
    }
}

fn eval_add(a: &SymCoord, b: &SymCoord, n: usize) -> SymCoord {
    match (a, b) {
        (SymCoord::Local(la), SymCoord::Local(lb)) => SymCoord::Local(la.map_binary(lb, n, u32::wrapping_add)),
        (SymCoord::Affine { axis, stride, local }, SymCoord::Local(lb))
        | (SymCoord::Local(lb), SymCoord::Affine { axis, stride, local }) => match local.checked_add(lb, n) {
            Some(sum) => SymCoord::Affine { axis: *axis, stride: *stride, local: sum },
            None => SymCoord::Unknown,
        },
        _ => SymCoord::Unknown,
    }
}

fn eval_mul(a: &SymCoord, b: &SymCoord, n: usize) -> SymCoord {
    match (a, b) {
        (SymCoord::Local(la), SymCoord::Local(lb)) => SymCoord::Local(la.map_binary(lb, n, u32::wrapping_mul)),
        (SymCoord::Affine { axis, stride, local }, other) | (other, SymCoord::Affine { axis, stride, local }) => {
            let Some(k) = other.as_const() else { return SymCoord::Unknown };
            if k == 0 {
                return SymCoord::Local(LocalVals::Const(0));
            }
            match (stride.checked_mul(k), local.checked_mul_const(k, n)) {
                (Some(s), Some(l)) => SymCoord::Affine { axis: *axis, stride: s, local: l },
                _ => SymCoord::Unknown,
            }
        }
        _ => SymCoord::Unknown,
    }
}

fn eval_shl(val: &SymCoord, shift: &SymCoord, n: usize) -> SymCoord {
    match (val, shift) {
        (SymCoord::Local(la), SymCoord::Local(lb)) => {
            SymCoord::Local(la.map_binary(lb, n, |x, s| x.wrapping_shl(s & 31)))
        }
        (SymCoord::Affine { axis, stride, local }, s) => {
            let Some(sh) = s.as_const() else { return SymCoord::Unknown };
            let sh = sh & 31;
            if sh >= 31 {
                return SymCoord::Unknown;
            }
            let factor = 1u32 << sh;
            match (stride.checked_mul(factor), local.checked_mul_const(factor, n)) {
                (Some(ns), Some(nl)) => SymCoord::Affine { axis: *axis, stride: ns, local: nl },
                _ => SymCoord::Unknown,
            }
        }
        _ => SymCoord::Unknown,
    }
}

fn eval_or(a: &SymCoord, b: &SymCoord, n: usize) -> SymCoord {
    match (a, b) {
        (SymCoord::Local(la), SymCoord::Local(lb)) => SymCoord::Local(la.map_binary(lb, n, |x, y| x | y)),
        (SymCoord::Affine { axis, stride, local }, SymCoord::Local(lb))
        | (SymCoord::Local(lb), SymCoord::Affine { axis, stride, local }) => {
            if stride.is_power_of_two() && local.is_all_zero() && lb.all_lt(*stride) {
                SymCoord::Affine { axis: *axis, stride: *stride, local: lb.clone() }
            } else {
                SymCoord::Unknown
            }
        }
        _ => SymCoord::Unknown,
    }
}

fn eval_alu_coord(name: &str, srcs: &[SymCoord], n: usize) -> SymCoord {
    match name {
        "v_mov_b32" | "s_mov_b32" => srcs.first().cloned().unwrap_or(SymCoord::Unknown),
        "v_add_u32" | "v_add_nc_u32" | "s_add_u32" | "s_add_i32" if srcs.len() >= 2 => eval_add(&srcs[0], &srcs[1], n),
        "v_add3_u32" if srcs.len() >= 3 => {
            let ab = eval_add(&srcs[0], &srcs[1], n);
            eval_add(&ab, &srcs[2], n)
        }
        "v_sub_u32" | "v_sub_nc_u32" | "s_sub_u32" | "s_sub_i32" if srcs.len() >= 2 => match (&srcs[0], &srcs[1]) {
            (SymCoord::Local(a), SymCoord::Local(b)) => SymCoord::Local(a.map_binary(b, n, u32::wrapping_sub)),
            _ => SymCoord::Unknown,
        },
        "v_subrev_u32" | "v_subrev_nc_u32" if srcs.len() >= 2 => match (&srcs[0], &srcs[1]) {
            (SymCoord::Local(a), SymCoord::Local(b)) => SymCoord::Local(b.map_binary(a, n, u32::wrapping_sub)),
            _ => SymCoord::Unknown,
        },
        "v_and_b32" | "s_and_b32" if srcs.len() >= 2 => match (&srcs[0], &srcs[1]) {
            (SymCoord::Local(a), SymCoord::Local(b)) => SymCoord::Local(a.map_binary(b, n, |x, y| x & y)),
            _ => SymCoord::Unknown,
        },
        "v_or_b32" | "s_or_b32" if srcs.len() >= 2 => eval_or(&srcs[0], &srcs[1], n),
        "v_xor_b32" | "s_xor_b32" if srcs.len() >= 2 => match (&srcs[0], &srcs[1]) {
            (SymCoord::Local(a), SymCoord::Local(b)) => SymCoord::Local(a.map_binary(b, n, |x, y| x ^ y)),
            _ => SymCoord::Unknown,
        },
        "v_lshlrev_b32" if srcs.len() >= 2 => eval_shl(&srcs[1], &srcs[0], n),
        "s_lshl_b32" if srcs.len() >= 2 => eval_shl(&srcs[0], &srcs[1], n),
        "v_lshrrev_b32" if srcs.len() >= 2 => match (&srcs[0], &srcs[1]) {
            (SymCoord::Local(sh), SymCoord::Local(val)) => {
                SymCoord::Local(val.map_binary(sh, n, |x, s| x.wrapping_shr(s & 31)))
            }
            _ => SymCoord::Unknown,
        },
        "s_lshr_b32" if srcs.len() >= 2 => match (&srcs[0], &srcs[1]) {
            (SymCoord::Local(val), SymCoord::Local(sh)) => {
                SymCoord::Local(val.map_binary(sh, n, |x, s| x.wrapping_shr(s & 31)))
            }
            _ => SymCoord::Unknown,
        },
        "v_bfe_u32" | "s_bfe_u32" if srcs.len() >= 3 => match (&srcs[0], &srcs[1], &srcs[2]) {
            (SymCoord::Local(a), SymCoord::Local(off), SymCoord::Local(w)) => {
                SymCoord::Local(a.map_ternary(off, w, n, |x, o, width| {
                    let width = width & 31;
                    if width == 0 {
                        0
                    } else {
                        (x.wrapping_shr(o & 31)) & ((1u32 << width) - 1)
                    }
                }))
            }
            _ => SymCoord::Unknown,
        },
        "v_bfi_b32" if srcs.len() >= 3 => match (&srcs[0], &srcs[1], &srcs[2]) {
            (SymCoord::Local(a), SymCoord::Local(b), SymCoord::Local(c)) => {
                SymCoord::Local(a.map_ternary(b, c, n, |x, y, z| (x & y) | (!x & z)))
            }
            _ => SymCoord::Unknown,
        },
        "v_and_or_b32" if srcs.len() >= 3 => {
            let anded = match (&srcs[0], &srcs[1]) {
                (SymCoord::Local(a), SymCoord::Local(b)) => SymCoord::Local(a.map_binary(b, n, |x, y| x & y)),
                _ => SymCoord::Unknown,
            };
            eval_or(&anded, &srcs[2], n)
        }
        "v_lshl_or_b32" if srcs.len() >= 3 => {
            let shifted = eval_shl(&srcs[0], &srcs[1], n);
            eval_or(&shifted, &srcs[2], n)
        }
        "v_lshl_add_u32" if srcs.len() >= 3 => {
            let shifted = eval_shl(&srcs[0], &srcs[1], n);
            eval_add(&shifted, &srcs[2], n)
        }
        "v_mul_lo_u32" | "v_mul_u32_u24" | "s_mul_i32" if srcs.len() >= 2 => eval_mul(&srcs[0], &srcs[1], n),
        "v_mad_u32_u24" if srcs.len() >= 3 => {
            let prod = eval_mul(&srcs[0], &srcs[1], n);
            eval_add(&prod, &srcs[2], n)
        }
        _ => SymCoord::Unknown,
    }
}

fn operand_reg(op: &Operand) -> Option<Reg> {
    match *op {
        Operand::Scalar { code, .. } => Some(Reg::S(code)),
        Operand::Vector { reg, .. } => Some(Reg::V(reg)),
        _ => None,
    }
}

fn operand_const(op: &Operand) -> Option<u32> {
    match *op {
        Operand::Const(c @ 128..=192) => Some(u32::from(c - 128)),
        Operand::Const(c @ 193..=208) => Some((-i32::from(c - 192)) as u32),
        Operand::Literal(lit) => Some(lit),
        _ => None,
    }
}

fn expand_vgpr_operands(ops: &[Operand]) -> Option<Vec<Reg>> {
    let mut out = Vec::new();
    for op in ops {
        let Operand::Vector { reg, dwords } = *op else { return None };
        for k in 0..dwords {
            out.push(Reg::V(reg.checked_add(k)?));
        }
    }
    Some(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AxisGuard {
    stride: u32,
    local: LocalVals,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InBoundsInfo {
    binding: (u8, u32),
    guards: [Option<AxisGuard>; 2],
}

impl InBoundsInfo {
    fn single(binding: (u8, u32), axis: u8, stride: u32, local: LocalVals) -> Self {
        let mut guards = [None, None];
        guards[usize::from(axis)] = Some(AxisGuard { stride, local });
        Self { binding, guards }
    }

    fn merge(&self, other: &Self) -> Option<Self> {
        if self.binding != other.binding {
            return None;
        }
        let merge_axis = |a: &Option<AxisGuard>, b: &Option<AxisGuard>| match (a, b) {
            (None, None) => Some(None),
            (Some(g), None) | (None, Some(g)) => Some(Some(g.clone())),
            (Some(ga), Some(gb)) if ga == gb => Some(Some(ga.clone())),
            _ => None,
        };
        Some(Self {
            binding: self.binding,
            guards: [
                merge_axis(&self.guards[0], &other.guards[0])?,
                merge_axis(&self.guards[1], &other.guards[1])?,
            ],
        })
    }

    fn matches_store(&self, binding: (u8, u32), tw: u32, lx: &LocalVals, th: u32, ly: &LocalVals) -> bool {
        self.binding == binding
            && self.guards[0].as_ref().is_none_or(|g| g.stride == tw && &g.local == lx)
            && self.guards[1].as_ref().is_none_or(|g| g.stride == th && &g.local == ly)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ExecState {
    Top,
    Full,
    InBounds(Box<InBoundsInfo>),
    Narrowed,
}

fn join_exec(a: &ExecState, b: &ExecState) -> ExecState {
    match (a, b) {
        (ExecState::Top, x) | (x, ExecState::Top) => x.clone(),
        (ExecState::Full, ExecState::Full) => ExecState::Full,
        (ExecState::InBounds(x), ExecState::InBounds(y)) => {
            x.merge(y).map_or(ExecState::Narrowed, |m| ExecState::InBounds(Box::new(m)))
        }
        (ExecState::Full, ExecState::InBounds(x)) | (ExecState::InBounds(x), ExecState::Full) => {
            ExecState::InBounds(x.clone())
        }
        _ => ExecState::Narrowed,
    }
}

fn resolve_static_table_binding(
    site: (usize, usize),
    res: &Resources,
    native: &NativeProgram,
) -> Option<(u8, u32)> {
    let desc = res
        .descriptors
        .iter()
        .find(|d| d.site == site && d.role == Role::Resource)?;
    let Source::Loaded { load, first: 0 } = desc.source else {
        return None;
    };
    let (_, addr) = res.scalar.iter().find(|(s, _)| *s == load)?;
    if addr.dynamic.is_some() || addr.offset % 32 != 0 {
        return None;
    }
    let rp = native.layout.get(addr.param)?;
    if rp.root != RootType::Table {
        return None;
    }
    Some((rp.slot, addr.offset / 32))
}

fn analyze_program(
    p: &Program,
    io: &Io,
    res: &Resources,
    native: &NativeProgram,
) -> ComputeOverwriteProfile {
    let conservative = || ComputeOverwriteProfile {
        has_dynamic_heap: true,
        targets: Vec::new(),
    };
    let StageIo::Cs(cs) = &native.io else {
        return conservative();
    };
    let [gx, gy, gz] = cs.threads;
    let total = gx.checked_mul(gy).and_then(|v| v.checked_mul(gz)).unwrap_or(0);
    if total == 0 || total > 1024 || p.blocks.is_empty() {
        return conservative();
    }
    if p.blocks.iter().any(|b| b.exit == Exit::Indirect) {
        return conservative();
    }
    // Reject any shader that accesses the SM 6.6 dynamic resource heap or
    // uses non-static descriptor sources on image ops.
    let uses_resource_heap = res.scalar.iter().any(|(_, a)| {
        native
            .layout
            .get(a.param)
            .is_some_and(|rp| rp.root == RootType::ResourceHeap)
    });
    if uses_resource_heap {
        return conservative();
    }
    let n = total as usize;

    // Step 1: Initialize symbolic coordinates from raised compute inputs (valid under full EXEC).
    let mut coords: FxHashMap<Value, (SymCoord, ExecState)> = FxHashMap::default();
    for &(val, inp) in &io.inputs {
        let sym = match inp {
            Input::GroupId(axis) => SymCoord::Affine { axis, stride: 1, local: LocalVals::Const(0) },
            Input::ThreadIdInGroup(axis) => {
                let mut v = Vec::with_capacity(n);
                for tz in 0..gz {
                    for ty in 0..gy {
                        for tx in 0..gx {
                            v.push(match axis {
                                0 => tx,
                                1 => ty,
                                _ => tz,
                            });
                        }
                    }
                }
                SymCoord::Local(LocalVals::PerThread(v.into_boxed_slice()))
            }
            _ => continue,
        };
        coords.insert(val, (sym, ExecState::Full));
    }

    // Step 2: Classify every MIMG binding statically before dataflow.
    let mut read_or_bad: FxHashSet<(u8, u32)> = FxHashSet::default();
    let mut resinfo_sites: FxHashMap<(usize, usize), (u8, u32)> = FxHashMap::default();
    let mut store_bindings: FxHashMap<(usize, usize), (u8, u32)> = FxHashMap::default();

    for (b, block) in p.blocks.iter().enumerate() {
        for (i, inst) in block.insts.iter().enumerate() {
            if let Fields::Image { .. } = &inst.fields {
                let Some(binding) = resolve_static_table_binding((b, i), res, native) else {
                    return conservative();
                };
                match inst.name() {
                    "image_get_resinfo" => {
                        resinfo_sites.insert((b, i), binding);
                    }
                    "image_store" => {
                        store_bindings.insert((b, i), binding);
                    }
                    _ => {
                        // Any load, sample, gather, atomic, mip/pck store, or bvh op
                        // disqualifies this binding from full-overwrite elision.
                        read_or_bad.insert(binding);
                    }
                }
            }
        }
    }

    if store_bindings.is_empty() {
        return ComputeOverwriteProfile { has_dynamic_heap: false, targets: Vec::new() };
    }

    let resolve_op = |inst: &Inst, op: &Operand, coords: &FxHashMap<Value, (SymCoord, ExecState)>| -> (SymCoord, ExecState) {
        if let Some(c) = operand_const(op) {
            return (SymCoord::Local(LocalVals::Const(c)), ExecState::Full);
        }
        let Some(r) = operand_reg(op) else { return (SymCoord::Unknown, ExecState::Narrowed) };
        inst.read(r)
            .and_then(|v| coords.get(&v))
            .cloned()
            .unwrap_or((SymCoord::Unknown, ExecState::Narrowed))
    };

    // Step 3: Joint forward CFG fixed-point dataflow for EXEC state and EXEC-gated SSA facts.
    // A VGPR write under narrowed EXEC leaves disabled lanes holding old values (`ir.rs:235`),
    // so coordinate, resinfo, in-bounds mask, and saved-full-EXEC facts are recorded (and
    // retracted if a back-edge narrows `cur`) strictly according to `cur` at the definition.
    let nb = p.blocks.len();
    let mut entry_exec = vec![ExecState::Top; nb];
    let mut exit_exec = vec![ExecState::Top; nb];
    entry_exec[0] = ExecState::Full;
    let mut resinfo_vals: FxHashMap<Value, ((u8, u32), u8)> = FxHashMap::default();
    let mut inbounds_mask_vals: FxHashMap<Value, InBoundsInfo> = FxHashMap::default();
    let mut saved_full_exec: FxHashSet<Value> = FxHashSet::default();
    let mut inst_exec: Vec<Vec<ExecState>> = p.blocks.iter().map(|b| vec![ExecState::Top; b.insts.len()]).collect();
    let mut converged = false;

    let def_exec_for_binding = |e: &ExecState, bind: (u8, u32)| -> bool {
        matches!(e, ExecState::Full) || matches!(e, ExecState::InBounds(info) if info.binding == bind)
    };

    for _ in 0..(nb * 8 + 8) {
        let mut changed = false;
        for b in 0..nb {
            if entry_exec[b] == ExecState::Top {
                continue;
            }
            let mut cur = entry_exec[b].clone();
            for (i, inst) in p.blocks[b].insts.iter().enumerate() {
                inst_exec[b][i] = cur.clone();
                let name = inst.name();
                let writes_exec = inst.writes.iter().any(|(r, _)| *r == Reg::S(EXEC));

                // Update EXEC-gated SSA value facts defined by this instruction.
                match &inst.fields {
                    Fields::Image { data, addr, dmask, unorm, a16, tfe, lwe, .. }
                        if name == "image_get_resinfo" =>
                    {
                        let lod_zero = !*unorm
                            && !*a16
                            && !*tfe
                            && !*lwe
                            && addr.len() == 1
                            && matches!(
                                resolve_op(inst, &addr[0], &coords),
                                (SymCoord::Local(LocalVals::Const(0)), ExecState::Full)
                            );
                        if let Some(&binding) = resinfo_sites.get(&(b, i))
                            && let Operand::Vector { reg, .. } = *data
                        {
                            let mut vidx = 0u8;
                            for ch in 0..4u8 {
                                if (dmask & (1 << ch)) != 0 {
                                    if let Some(r) = reg.checked_add(vidx)
                                        && let Some(dv) = inst.write(Reg::V(r))
                                    {
                                        let next = (cur == ExecState::Full && lod_zero).then_some((binding, ch));
                                        let prev = match next {
                                            Some(val) => resinfo_vals.insert(dv, val),
                                            None => resinfo_vals.remove(&dv),
                                        };
                                        if prev != next {
                                            changed = true;
                                        }
                                    }
                                    vidx += 1;
                                }
                            }
                        }
                    }
                    Fields::Valu(v)
                        if !writes_exec
                            && v.neg == 0
                            && v.abs == 0
                            && v.omod == 0
                            && !v.clamp
                            && v.sdwa.is_none()
                            && v.dpp.is_none() =>
                    {
                        if let Some(dst_op) = &v.dst
                            && let Some(dr) = operand_reg(dst_op)
                            && let Some(dv) = inst.write(dr)
                        {
                            if matches!(name, "v_cmp_lt_u32" | "v_cmp_gt_u32") && v.src.len() >= 2 {
                                let check_lt = |lhs: &Operand, rhs: &Operand| -> Option<InBoundsInfo> {
                                    let (c, c_exec) = resolve_op(inst, lhs, &coords);
                                    let SymCoord::Affine { axis, stride, local } = c else { return None };
                                    if axis > 1 || stride == 0 || !local.all_lt(stride) {
                                        return None;
                                    }
                                    let rr = operand_reg(rhs)?;
                                    let rv = inst.read(rr)?;
                                    let &(binding, ch) = resinfo_vals.get(&rv)?;
                                    if ch != axis {
                                        return None;
                                    }
                                    let def_ok = def_exec_for_binding(&c_exec, binding);
                                    let cur_ok = def_exec_for_binding(&cur, binding);
                                    (def_ok && cur_ok).then(|| InBoundsInfo::single(binding, axis, stride, local))
                                };
                                let next = match name {
                                    "v_cmp_lt_u32" => check_lt(&v.src[0], &v.src[1]),
                                    "v_cmp_gt_u32" => check_lt(&v.src[1], &v.src[0]),
                                    _ => None,
                                };
                                let prev = match next.clone() {
                                    Some(info) => inbounds_mask_vals.insert(dv, info),
                                    None => inbounds_mask_vals.remove(&dv),
                                };
                                if prev != next {
                                    changed = true;
                                }
                            } else {
                                let pairs: Vec<(SymCoord, ExecState)> =
                                    v.src.iter().map(|op| resolve_op(inst, op, &coords)).collect();
                                let eff = pairs.iter().fold(cur.clone(), |acc, (_, e)| join_exec(&acc, e));
                                let svals: Vec<SymCoord> = pairs.into_iter().map(|(s, _)| s).collect();
                                let out = if matches!(eff, ExecState::Full | ExecState::InBounds(_)) {
                                    eval_alu_coord(name, &svals, n)
                                } else {
                                    SymCoord::Unknown
                                };
                                let next = (!matches!(out, SymCoord::Unknown)).then_some((out, eff));
                                let prev = match next.clone() {
                                    Some(val) => coords.insert(dv, val),
                                    None => coords.remove(&dv),
                                };
                                if prev != next {
                                    changed = true;
                                }
                            }
                        }
                    }
                    Fields::Sop { dst: Some(dst_op), src, .. } if !writes_exec => {
                        if let Some(dr) = operand_reg(dst_op)
                            && dr != Reg::S(EXEC)
                            && let Some(dv) = inst.write(dr)
                        {
                            if matches!(name, "s_and_b32" | "s_and_b64") && src.len() >= 2 {
                                let m0 = operand_reg(&src[0])
                                    .and_then(|r| inst.read(r))
                                    .and_then(|v| inbounds_mask_vals.get(&v));
                                let m1 = operand_reg(&src[1])
                                    .and_then(|r| inst.read(r))
                                    .and_then(|v| inbounds_mask_vals.get(&v));
                                let next = match (m0, m1) {
                                    (Some(i0), Some(i1)) => i0.merge(i1),
                                    _ => None,
                                };
                                let prev = match next.clone() {
                                    Some(info) => inbounds_mask_vals.insert(dv, info),
                                    None => inbounds_mask_vals.remove(&dv),
                                };
                                if prev != next {
                                    changed = true;
                                }
                            }
                            // SALU executes regardless of EXEC; propagate operand ExecState join.
                            let pairs: Vec<(SymCoord, ExecState)> =
                                src.iter().map(|op| resolve_op(inst, op, &coords)).collect();
                            let eff = pairs.iter().fold(ExecState::Full, |acc, (_, e)| join_exec(&acc, e));
                            let svals: Vec<SymCoord> = pairs.into_iter().map(|(s, _)| s).collect();
                            let out = if matches!(eff, ExecState::Full | ExecState::InBounds(_)) {
                                eval_alu_coord(name, &svals, n)
                            } else {
                                SymCoord::Unknown
                            };
                            let next = (!matches!(out, SymCoord::Unknown)).then_some((out, eff));
                            let prev = match next.clone() {
                                Some(val) => coords.insert(dv, val),
                                None => coords.remove(&dv),
                            };
                            if prev != next {
                                changed = true;
                            }
                        }
                    }
                    _ => {}
                }

                // Advance `cur` EXEC state across EXEC-modifying instructions.
                match &inst.fields {
                    Fields::Sop { dst: Some(dst_op), src, .. }
                        if matches!(name, "s_and_saveexec_b32" | "s_and_saveexec_b64") =>
                    {
                        if let Some(dr) = operand_reg(dst_op)
                            && let Some(dv) = inst.write(dr)
                        {
                            let is_full = cur == ExecState::Full;
                            let was_full = if is_full {
                                !saved_full_exec.insert(dv)
                            } else {
                                saved_full_exec.remove(&dv)
                            };
                            if is_full != was_full {
                                changed = true;
                            }
                        }
                        let ib = src
                            .first()
                            .and_then(operand_reg)
                            .and_then(|r| inst.read(r))
                            .and_then(|v| inbounds_mask_vals.get(&v).cloned());
                        cur = match (&cur, ib) {
                            (ExecState::Full, Some(info)) => ExecState::InBounds(Box::new(info)),
                            (ExecState::InBounds(prev), Some(info)) => {
                                prev.merge(&info).map_or(ExecState::Narrowed, |m| ExecState::InBounds(Box::new(m)))
                            }
                            _ => ExecState::Narrowed,
                        };
                    }
                    Fields::Sop { dst: Some(dst_op), src, .. }
                        if matches!(name, "s_mov_b32" | "s_mov_b64")
                            && operand_reg(dst_op) != Some(Reg::S(EXEC))
                            && src.first().and_then(operand_reg) == Some(Reg::S(EXEC)) =>
                    {
                        if let Some(dr) = operand_reg(dst_op)
                            && let Some(dv) = inst.write(dr)
                        {
                            let is_full = cur == ExecState::Full;
                            let was_full = if is_full {
                                !saved_full_exec.insert(dv)
                            } else {
                                saved_full_exec.remove(&dv)
                            };
                            if is_full != was_full {
                                changed = true;
                            }
                        }
                    }
                    Fields::Sop { dst: Some(dst_op), src, .. }
                        if operand_reg(dst_op) == Some(Reg::S(EXEC))
                            && matches!(name, "s_mov_b32" | "s_mov_b64" | "s_or_b32" | "s_or_b64") =>
                    {
                        let restores_full = src.iter().any(|op| {
                            operand_reg(op)
                                .and_then(|r| inst.read(r))
                                .is_some_and(|v| saved_full_exec.contains(&v))
                        });
                        cur = if restores_full { ExecState::Full } else { ExecState::Narrowed };
                    }
                    Fields::Valu(v)
                        if writes_exec
                            && matches!(name, "v_cmpx_lt_u32" | "v_cmpx_gt_u32")
                            && v.src.len() >= 2 =>
                    {
                        let check_lt = |lhs: &Operand, rhs: &Operand| -> Option<InBoundsInfo> {
                            let (c, c_exec) = resolve_op(inst, lhs, &coords);
                            let SymCoord::Affine { axis, stride, local } = c else { return None };
                            if axis > 1 || stride == 0 || !local.all_lt(stride) {
                                return None;
                            }
                            let rr = operand_reg(rhs)?;
                            let rv = inst.read(rr)?;
                            let &(binding, ch) = resinfo_vals.get(&rv)?;
                            if ch != axis {
                                return None;
                            }
                            def_exec_for_binding(&c_exec, binding)
                                .then(|| InBoundsInfo::single(binding, axis, stride, local))
                        };
                        let ib = match name {
                            "v_cmpx_lt_u32" => check_lt(&v.src[0], &v.src[1]),
                            "v_cmpx_gt_u32" => check_lt(&v.src[1], &v.src[0]),
                            _ => None,
                        };
                        cur = match (&cur, ib) {
                            (ExecState::Full, Some(info)) => ExecState::InBounds(Box::new(info)),
                            (ExecState::InBounds(prev), Some(info)) => {
                                prev.merge(&info).map_or(ExecState::Narrowed, |m| ExecState::InBounds(Box::new(m)))
                            }
                            _ => ExecState::Narrowed,
                        };
                    }
                    _ if writes_exec => {
                        cur = ExecState::Narrowed;
                    }
                    _ => {}
                }
            }
            if exit_exec[b] != cur {
                exit_exec[b] = cur.clone();
                changed = true;
            }
            for &s in p.blocks[b].exit.successors().iter() {
                let merged = join_exec(&entry_exec[s], &cur);
                if merged != entry_exec[s] {
                    entry_exec[s] = merged;
                    changed = true;
                }
            }
        }
        if !changed {
            converged = true;
            break;
        }
    }
    if !converged {
        return conservative();
    }

    let exec_matches_store =
        |e: &ExecState, binding: (u8, u32), tw: u32, lx: &LocalVals, th: u32, ly: &LocalVals| -> bool {
            match e {
                ExecState::Full => true,
                ExecState::InBounds(info) => info.matches_store(binding, tw, lx, th, ly),
                _ => false,
            }
        };

    let post_dominates =
        |target_block: usize, binding: (u8, u32), tw: u32, lx: &LocalVals, th: u32, ly: &LocalVals| -> bool {
            if target_block == 0 {
                return true;
            }
            let mut visited = vec![false; nb];
            let mut stack = vec![0usize];
            while let Some(b) = stack.pop() {
                if b == target_block || visited[b] {
                    continue;
                }
                visited[b] = true;
                match p.blocks[b].exit {
                    Exit::End | Exit::Indirect => return false,
                    Exit::Jump(next) => stack.push(next),
                    Exit::Branch { taken, not_taken } => {
                        let term = p.blocks[b].insts.last().map(Inst::name);
                        let ib_match = matches!(
                            &exit_exec[b],
                            ExecState::InBounds(info) if info.matches_store(binding, tw, lx, th, ly)
                        );
                        let skip_taken = term == Some("s_cbranch_execz") && ib_match;
                        let skip_not_taken = term == Some("s_cbranch_execnz") && ib_match;
                        if !skip_taken {
                            stack.push(taken);
                        }
                        if !skip_not_taken {
                            stack.push(not_taken);
                        }
                    }
                }
            }
            true
        };

    // Step 4: Union concrete tile coverage across all post-dominating full/in-bounds
    // stores per `(binding, tile)` and require 100% tile surjection.
    struct StoreGroup {
        dim: TargetDim,
        tile: [u32; 3],
        covered: Vec<bool>,
    }
    let mut groups: FxHashMap<((u8, u32), [u32; 3]), StoreGroup> = FxHashMap::default();

    for (&(b, i), &binding) in &store_bindings {
        if read_or_bad.contains(&binding) {
            continue;
        }
        let inst = &p.blocks[b].insts[i];
        let Fields::Image { addr, dim, dmask, unorm, a16, tfe, lwe, .. } = &inst.fields else {
            continue;
        };
        if *unorm || *a16 || *tfe || *lwe || (dmask & 1) == 0 {
            continue;
        }
        let target_dim = match *dim {
            1 => TargetDim::Tex2D,
            5 => TargetDim::Tex2DArray,
            _ => continue,
        };
        let Some(addr_regs) = expand_vgpr_operands(addr) else { continue };
        let need_addr = if target_dim == TargetDim::Tex2D { 2 } else { 3 };
        if addr_regs.len() < need_addr {
            continue;
        }
        let coord_of = |reg: Reg| -> Option<(&SymCoord, &ExecState)> {
            let (sym, def_exec) = inst.read(reg).and_then(|v| coords.get(&v))?;
            def_exec_for_binding(def_exec, binding).then_some((sym, def_exec))
        };
        let Some((SymCoord::Affine { axis: 0, stride: tw, local: lx }, dx_exec)) = coord_of(addr_regs[0]) else {
            continue;
        };
        let Some((SymCoord::Affine { axis: 1, stride: th, local: ly }, dy_exec)) = coord_of(addr_regs[1]) else {
            continue;
        };
        if *tw == 0 || *th == 0 {
            continue;
        }
        if !exec_matches_store(&inst_exec[b][i], binding, *tw, lx, *th, ly)
            || !exec_matches_store(dx_exec, binding, *tw, lx, *th, ly)
            || !exec_matches_store(dy_exec, binding, *tw, lx, *th, ly)
            || !post_dominates(b, binding, *tw, lx, *th, ly)
        {
            continue;
        }
        let (td, lz_opt) = if target_dim == TargetDim::Tex2DArray {
            match coord_of(addr_regs[2]) {
                Some((SymCoord::Affine { axis: 2, stride: td, local: lz }, dz_exec))
                    if *td > 0 && exec_matches_store(dz_exec, binding, *tw, lx, *th, ly) =>
                {
                    (*td, Some(lz))
                }
                _ => continue,
            }
        } else {
            (1u32, None)
        };
        let Some(tile_area) = tw.checked_mul(*th).and_then(|v| v.checked_mul(td)) else { continue };
        if tile_area == 0 || tile_area > 4096 {
            continue;
        }
        let tile = [*tw, *th, td];
        let entry = groups.entry((binding, tile)).or_insert_with(|| StoreGroup {
            dim: target_dim,
            tile,
            covered: vec![false; tile_area as usize],
        });
        if entry.dim != target_dim {
            continue;
        }
        for t in 0..n {
            let x = lx.get(t);
            let y = ly.get(t);
            let z = lz_opt.map_or(0, |lz| lz.get(t));
            if x < *tw && y < *th && z < td {
                entry.covered[((z * *th + y) * *tw + x) as usize] = true;
            }
        }
    }

    let mut targets = Vec::new();
    for (((slot, entry), _), g) in groups {
        if g.covered.iter().all(|&c| c)
            && !targets
                .iter()
                .any(|t: &FullOverwriteTarget| t.table_slot == slot && t.table_entry == entry)
        {
            targets.push(FullOverwriteTarget {
                table_slot: slot,
                table_entry: entry,
                dim: g.dim,
                tile: g.tile,
            });
        }
    }
    ComputeOverwriteProfile { has_dynamic_heap: false, targets }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twin_undefined_subresource_and_pool_invalidation() {
        let mut u = TwinUndefined::default();
        let all = twin_sync_indices(false, WHOLE, 2, 1);
        let m0 = twin_sync_indices(false, [0, 1, 0, 1, 0, 1], 2, 1);
        let m1 = twin_sync_indices(false, [1, 1, 0, 1, 0, 1], 2, 1);
        u.mark(10, true, 2, &all);
        assert!(u.is_all_undefined(10, &all));
        u.clear_sub(10, &m0);
        assert!(!u.is_all_undefined(10, &m0));
        assert!(u.is_all_undefined(10, &m1));
        u.mark(20, false, 1, &[0]);
        u.pool_taken();
        assert!(!u.is_all_undefined(10, &m1));
        assert!(u.is_all_undefined(20, &[0]));
    }

    #[test]
    fn planar_windows_accumulate_only_the_target_planes() {
        let view = |format, plane| BoundView {
            table_slot: 0,
            table_entry: 2,
            is_uav: true,
            is_placed: false,
            depth_id: 7,
            desc: Some([format, 4, 0, plane, 0, 0, 0, 0, 0, 0]),
        };
        let mut writes = PlaneWrites::default();
        writes.observe(7, &[view(47, 0)]);
        writes.observe(8, &[view(46, 0)]);
        assert_eq!(
            writes,
            PlaneWrites {
                depth: false,
                stencil: true
            }
        );
        writes.observe(7, &[view(46, 0)]);
        assert_eq!(writes, PlaneWrites::BOTH);
        let mut next = PlaneWrites::default();
        next.observe(7, &[view(46, 0)]);
        assert_eq!(
            next,
            PlaneWrites {
                depth: true,
                stencil: false
            }
        );
        next.observe(7, &[view(62, 1)]);
        assert_eq!(next, PlaneWrites::BOTH);
        let mut unknown = PlaneWrites::default();
        unknown.observe(
            7,
            &[BoundView {
                is_placed: true,
                ..view(46, 0)
            }],
        );
        assert_eq!(unknown, PlaneWrites::BOTH);
    }

    #[test]
    fn only_proven_non_target_srvs_keep_a_twin_input_pending() {
        let decide = |id, desc, placed| {
            evaluate_pending_for_dispatch(
                7,
                [64, 64],
                [3, 2, 1],
                false,
                true,
                [1, 1, 0, 1, 0, 1],
                &ComputeOverwriteProfile::default(),
                [1, 1, 1],
                &[BoundView {
                    table_slot: 0,
                    table_entry: 0,
                    is_uav: false,
                    is_placed: placed,
                    depth_id: id,
                    desc,
                }],
                false,
                false,
            )
        };
        let srv = |mip, slice| Some([41, 5, 0, mip, 1, slice, 1, 0, 0, 0]);
        assert_eq!(decide(8, None, false), DispatchDecision::KeepPending);
        assert_eq!(decide(7, srv(0, 0), false), DispatchDecision::KeepPending);
        assert_eq!(decide(7, srv(1, 1), false), DispatchDecision::KeepPending);
        assert_eq!(decide(7, srv(1, 0), false), DispatchDecision::FlushNow);
        assert_eq!(decide(7, None, false), DispatchDecision::FlushNow);
        assert_eq!(decide(0, None, true), DispatchDecision::FlushNow);
    }

    #[test]
    fn dispatch_coverage_alias_hiz_and_planar_rules() {
        let profile = ComputeOverwriteProfile {
            has_dynamic_heap: false,
            targets: vec![FullOverwriteTarget {
                table_slot: 0,
                table_entry: 2,
                dim: TargetDim::Tex2D,
                tile: [8, 8, 1],
            }],
        };
        let uav_m0 = Some([41, 4, 0, 0, 0, 0, 0, 0, 0, 0]);
        let bound_ok = [BoundView {
            table_slot: 0,
            table_entry: 2,
            is_uav: true,
            is_placed: false,
            depth_id: 100,
            desc: uav_m0,
        }];
        assert_eq!(
            evaluate_pending_for_dispatch(100, [2560, 1440], [1, 1, 1], false, false, WHOLE, &profile, [320, 180, 1], &bound_ok, false, false),
            DispatchDecision::Elide,
        );
        assert_eq!(
            evaluate_pending_for_dispatch(100, [2560, 1440], [1, 1, 1], false, false, WHOLE, &profile, [319, 180, 1], &bound_ok, false, false),
            DispatchDecision::FlushNow,
        );
        for (replaced, packed, expected) in [
            (false, false, DispatchDecision::Elide),
            (true, true, DispatchDecision::Elide),
            (true, false, DispatchDecision::FlushNow),
        ] {
            assert_eq!(
                evaluate_pending_for_dispatch(
                    100,
                    [2560, 1440],
                    [1, 1, 1],
                    false,
                    false,
                    WHOLE,
                    &profile,
                    [320, 180, 1],
                    &bound_ok,
                    false,
                    unverified_replacement(replaced, packed)
                ),
                expected
            );
        }
        let alias = [
            bound_ok[0].clone(),
            BoundView {
                table_entry: 5,
                is_uav: false,
                desc: None,
                ..bound_ok[0].clone()
            },
        ];
        assert_eq!(
            evaluate_pending_for_dispatch(
                100,
                [2560, 1440],
                [1, 1, 1],
                false,
                false,
                WHOLE,
                &profile,
                [320, 180, 1],
                &alias,
                false,
                unverified_replacement(true, true)
            ),
            DispatchDecision::FlushNow
        );
        // Planar depth+stencil: plane 0 (depth) + plane 1 (stencil) coexist; plane 0 alone must flush stencil twin_in.
        let uav_depth = Some([46, 4, 0, 0, 0, 0, 0, 0, 0, 0]);
        let uav_stencil = Some([47, 4, 0, 1, 0, 0, 0, 0, 0, 0]);
        let both_planes = [
            BoundView { table_slot: 0, table_entry: 1, is_uav: true, is_placed: false, depth_id: 100, desc: uav_depth },
            BoundView { table_slot: 0, table_entry: 2, is_uav: true, is_placed: false, depth_id: 100, desc: uav_stencil },
        ];
        assert_eq!(
            evaluate_pending_for_dispatch(100, [3840, 2160], [1, 1, 2], true, false, WHOLE, &profile, [480, 270, 1], &both_planes, false, false),
            DispatchDecision::Elide,
        );
        let depth_only = [BoundView { table_slot: 0, table_entry: 2, is_uav: true, is_placed: false, depth_id: 100, desc: uav_depth }];
        assert_eq!(
            evaluate_pending_for_dispatch(100, [3840, 2160], [1, 1, 2], true, false, WHOLE, &profile, [480, 270, 1], &depth_only, false, false),
            DispatchDecision::FlushNow,
        );
        // Malformed non-zero plane slice on a single-plane depth texture is rejected.
        let bad_plane = [BoundView {
            table_slot: 0,
            table_entry: 2,
            is_uav: true,
            is_placed: false,
            depth_id: 100,
            desc: Some([41, 4, 0, 1, 0, 0, 0, 0, 0, 0]),
        }];
        assert_eq!(
            evaluate_pending_for_dispatch(100, [2560, 1440], [1, 1, 1], false, false, WHOLE, &profile, [320, 180, 1], &bad_plane, false, false),
            DispatchDecision::FlushNow,
        );
    }

    #[test]
    fn inbounds_exec_guard_requires_exact_store_coordinate_stride_and_local_match() {
        let local_0_8 = || LocalVals::PerThread((0..8u32).collect::<Vec<_>>().into_boxed_slice());
        let local_shifted = || LocalVals::PerThread((1..9u32).collect::<Vec<_>>().into_boxed_slice());
        let gx = InBoundsInfo::single((0, 2), 0, 8, local_0_8());
        let gy = InBoundsInfo::single((0, 2), 1, 8, local_0_8());
        let merged = gx.merge(&gy).expect("disjoint X and Y guards merge");

        // Exact coordinate match passes.
        assert!(merged.matches_store((0, 2), 8, &local_0_8(), 8, &local_0_8()));

        // Stride mismatch (e.g. compare gid.x * 16 + tid.x < width, store gid.x * 8 + tid.x) MUST fail!
        let gx_wide = InBoundsInfo::single((0, 2), 0, 16, local_0_8());
        assert!(!gx_wide.matches_store((0, 2), 8, &local_0_8(), 8, &local_0_8()));
        assert!(gx.merge(&gx_wide).is_none(), "conflicting X guards degrade to Narrowed");

        // Per-thread local offset mismatch MUST fail!
        assert!(!merged.matches_store((0, 2), 8, &local_shifted(), 8, &local_0_8()));
        assert!(!merged.matches_store((0, 2), 8, &local_0_8(), 8, &local_shifted()));

        // Binding mismatch MUST fail!
        assert!(!merged.matches_store((0, 3), 8, &local_0_8(), 8, &local_0_8()));
    }

    #[test]
    fn compute_stage_filter_accepts_pipeline_compute_and_short_cs_labels() {
        assert!(is_compute_stage("compute"));
        assert!(is_compute_stage("COMPUTE"));
        assert!(is_compute_stage("cs"));
        assert!(is_compute_stage("CS"));
        for other in ["", "pixel", "vertex", "mesh", "ps", "vs", "ms"] {
            assert!(!is_compute_stage(other), "{other}");
        }
    }
}
