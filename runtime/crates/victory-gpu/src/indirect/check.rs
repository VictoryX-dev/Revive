//! Diagnostics (`VICTORY_GEOMETRY_TRACE=1`, diagnostics builds; off by
//! default): a clamped record looked at again where it runs.
//!
//! A record an execution reads from a batch or a window was clamped
//! earlier in the list than the execution is recorded: at the batch's pass,
//! or with its window. What the title's arguments hold by the time the
//! execution runs is the same unless something wrote them in between that
//! did not end the batch or the window: with `VICTORY_INDIRECT_BATCH=2` a
//! dispatch the title did not wait for, and whatever writes arguments in a
//! way `crate::draw` does not see. Nothing counted that, as a clamp of old
//! records looks like a clamp of good ones.
//!
//! So, with the switch, a pass of one thread is recorded right before such
//! an execution: after a wait for every earlier shader write (as the clamp
//! of one record waits) it reads the record in the title's arguments, bounds
//! it as the clamp does, and compares it with the clamped one the execution
//! will read. It notes, in the words of the list's budget buffer after the
//! clamp's own notes ([`NOTES`]):
//!
//! - the records looked at;
//! - those that run nothing where the arguments now ask for work (the
//!   clamp read them before they were written; also every record the budget
//!   refused, which the frame line counts beside it);
//! - those that run other counts than the arguments now hold;
//! - draws whose counts, as they run, reach past the vertex buffer or the
//!   index buffer bound (a draw: first vertex and vertex count against the
//!   elements of the smallest vertex buffer read per vertex; an indexed
//!   draw: first index and index count against the index buffer's).
//!
//! The pass changes nothing the title's commands read. It does add a wait
//! before the execution, which the batch was there to save: the trace costs
//! frame time, and timing with it on is not timing without.

use windows::Win32::Graphics::Direct3D12::*;

use super::{Clamp, uav_barrier};
use crate::host::{HostList, host, transition};

/// The words of a list's budget buffer the pass notes in: from this one on,
/// in the order of the module's list (four of them).
pub(crate) const NOTES: usize = 5;
/// No element count known (a size the pass does not look at).
pub(crate) const UNKNOWN: u32 = u32::MAX;

pub(crate) const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=8, b0), SRV(t0), SRV(t1), UAV(u0)"
cbuffer Check : register(b0) {
    uint kind;
    // The record in the title's arguments, and the clamped one.
    uint src_at;
    uint held_at;
    // The clamped one is of a window clamped ahead of its draws.
    uint ahead;
    // Elements of the vertex and index buffers bound (all ones: not known).
    uint vertices;
    uint indices;
    uint unused0;
    uint unused1;
};
ByteAddressBuffer src_args : register(t0);
ByteAddressBuffer held_args : register(t1);
RWByteAddressBuffer notes : register(u0);
static const uint MOST_DRAW = 1u << 23;
static const uint GROUPS = 1u << 20;
bool nothing(uint3 r) {
    return kind <= 1 ? (r.x == 0 || r.y == 0) : (r.x == 0 || r.y == 0 || r.z == 0);
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() {
    uint3 now = src_args.Load3(src_at);
    uint3 held = held_args.Load3(held_at);
    // As the clamps bound them (`super::SOURCE`, `super::batch::SOURCE`),
    // the budget left out.
    if (kind <= 1) {
        uint2 want = now.xy;
        if (ahead != 0 && (want.x > (1u << 24) || want.y > (1u << 24))) {
            want = uint2(0, 0);
        }
        if (want.x >= MOST_DRAW) {
            want = uint2(0, 0);
        }
        want.y = min(want.y, (1u << 26) / max(want.x, 1u));
        now = uint3(want, 0);
        held.z = 0;
    } else if (kind == 2) {
        uint3 g = min(now, uint3(now.x <= WIDEST ? WIDEST : 65535u, 65535u, 65535u));
        if ((g.y != 0 && g.x > GROUPS / g.y) || (g.z != 0 && g.x * g.y > GROUPS / g.z)) {
            g = uint3(0, 0, 0);
        }
        now = g;
    } else {
        uint3 g = now;
        if (g.x > 65535u) {
            g = uint3(0, 0, 0);
        }
        now = uint3(min(g.x, 65535u), min(g.y, 1u), min(g.z, 1u));
    }
    uint was;
    notes.InterlockedAdd(20, 1, was);
    if (any(now != held)) {
        if (nothing(held) && !nothing(now)) {
            notes.InterlockedAdd(24, 1, was);
        } else {
            notes.InterlockedAdd(28, 1, was);
        }
    }
    // What runs, against the buffers bound.
    if (kind <= 1 && !nothing(held)) {
        uint first = held_args.Load(held_at + 8);
        uint most = kind == 0 ? vertices : indices;
        if (most != 0xffffffffu && (first > most || held.x > most - first)) {
            notes.InterlockedAdd(32, 1, was);
        }
    }
}
"#;

/// The pass, made once.
fn pass() -> Option<&'static Clamp> {
    static PASS: std::sync::OnceLock<Option<Clamp>> = std::sync::OnceLock::new();
    PASS.get_or_init(|| {
        let made = host().ok_or_else(windows::core::Error::empty).and_then(|h| super::make_from(&h.device, SOURCE));
        match made {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(error = %e, "no pass to look at clamped arguments again (VICTORY_GEOMETRY_TRACE): they are not checked");
                None
            }
        }
    })
    .as_ref()
}

/// The host address to bind and the offset to tell the pass for the record
/// at `offset` of the buffer at `base`: the buffer's own start while the
/// offset fits 32 bits, as the clamp names its source.
fn place(base: u64, offset: u64) -> Option<(u64, u32)> {
    if !base.is_multiple_of(4) || !offset.is_multiple_of(4) {
        return None;
    }
    match offset.checked_add(20).filter(|&end| end <= u64::from(u32::MAX)) {
        Some(_) => Some((base, offset as u32)),
        None => Some((base.checked_add(offset)?, 0)),
    }
}

/// Records the pass in `list`, before the execution of `kind` (PC argument
/// numbering) that reads the clamped record at `held` (a scratch buffer of
/// the list's, readable as indirect arguments, and the record's place in
/// it), against the record at `src` (a host copy's buffer and the offset in
/// it). `ahead`: the clamped record is of a window clamped ahead.
/// `sizes`: the elements of the vertex and of the index buffer bound
/// ([`UNKNOWN`]: not looked at). Replaces the list's compute root signature
/// and pipeline (callers bind theirs after). False, with nothing recorded,
/// if the pass is not there or the addresses do not fit it.
pub(crate) fn record(
    list: &HostList,
    src: (&ID3D12Resource, u64),
    held: (&ID3D12Resource, u64),
    kind: u32,
    ahead: bool,
    sizes: [u32; 2],
) -> bool {
    let Some(c) = pass() else {
        return false;
    };
    let Some(notes) = list.budget() else {
        return false;
    };
    record_as(c, &list.list, notes, src, held, kind, ahead, sizes)
}

/// [`record`] with the pass `c` into `l`, noting at the host address
/// `notes`.
#[allow(clippy::too_many_arguments)]
pub(super) fn record_as(
    c: &Clamp,
    l: &ID3D12GraphicsCommandList,
    notes: u64,
    src: (&ID3D12Resource, u64),
    held: (&ID3D12Resource, u64),
    kind: u32,
    ahead: bool,
    sizes: [u32; 2],
) -> bool {
    // SAFETY: live buffers.
    let (src_base, held_base) = unsafe { (src.0.GetGPUVirtualAddress(), held.0.GetGPUVirtualAddress()) };
    let (Some((src_gpu, src_at)), Some((held_gpu, held_at))) = (place(src_base, src.1), place(held_base, held.1)) else {
        return false;
    };
    if !notes.is_multiple_of(4) || super::min_stride(kind).is_none() {
        return false;
    }
    let constants = [kind, src_at, held_at, u32::from(ahead), sizes[0], sizes[1], 0, 0];
    // Readable as arguments and by our shader for the pass, then as it was.
    let both = D3D12_RESOURCE_STATES(
        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT.0 | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0,
    );
    // SAFETY: an open list; our root signature and pipeline; live buffers.
    // The source is read in the common state (promoted), as the clamps read
    // it; the scratch buffer is in `INDIRECT_ARGUMENT` (every clamp leaves
    // it so) and is left so. The wait first: every earlier shader write.
    unsafe {
        l.ResourceBarrier(&[uav_barrier(), transition(held.0, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, both)]);
        l.SetComputeRootSignature(&c.root);
        l.SetPipelineState(&c.pso);
        l.SetComputeRoot32BitConstants(0, 8, constants.as_ptr().cast(), 0);
        l.SetComputeRootShaderResourceView(1, src_gpu);
        l.SetComputeRootShaderResourceView(2, held_gpu);
        l.SetComputeRootUnorderedAccessView(3, notes);
        l.Dispatch(1, 1, 1);
        l.ResourceBarrier(&[transition(held.0, both, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT)]);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_is_named_by_its_buffer_while_its_offset_fits() {
        assert_eq!(place(0x1000, 64), Some((0x1000, 64)));
        assert_eq!(place(0x1000, u64::from(u32::MAX) - 23), Some((0x1000, u32::MAX - 23)));
        // Past 32 bits: by its own address.
        assert_eq!(place(0x1000, 1 << 32), Some((0x1000 + (1 << 32), 0)));
        assert_eq!(place(0x1000, u64::from(u32::MAX) - 3), Some((0x1000 + u64::from(u32::MAX) - 3, 0)));
        // Not on four bytes.
        assert_eq!(place(0x1002, 64), None);
        assert_eq!(place(0x1000, 66), None);
    }
}
