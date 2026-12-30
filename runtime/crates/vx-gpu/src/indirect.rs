//! Indirect execution's arguments, bounded before the GPU reads them. The
//! title's own compute passes write most of them; a pass we drop or
//! translate wrongly leaves whatever the memory held, and a draw of four
//! billion vertices or a dispatch past the host's limits runs until the
//! host resets the display driver. So active records are copied and clamped
//! on the GPU into a device-local scratch buffer, just before execution, by a
//! compute shader of ours (HLSL compiled by the system's compiler; a 5.1
//! shader with its root signature inside), leaving the title's argument and
//! count buffers untouched.
//!
//! Each clamp of a recording writes a place of the list's scratch buffer
//! of its own (`HostList::indirect_slot`), which stays in the common state
//! as the host copies do: what orders the record's write before the
//! clamp's read is the title's barrier to execute-indirect, widened to the
//! clamp's compute read (`crate::barriers` `Read::widen`), and the clamp's
//! write before the fetch one global barrier after it
//! (`crate::barriers::Wait::ClampAfter`). The budget's words are touched
//! by atomics only (in the source below), between clamps unordered. The
//! executions that read the scratch record no barrier of their own.
//!
//! When a count buffer is given, threads at or past `min(max, count)` return
//! immediately without charging the list's budget or reading uninitialized
//! tail slots. Each list has a budget (2^27 vertex instances or threads,
//! groups counted as 64 threads, mesh groups as 128): active records past it
//! run empty, saturating without 32-bit wraparound so a list of thousands of
//! garbage records cannot run for seconds either.
//!
//! A draw record of 2^23 or more vertices or indices an instance, and a
//! mesh record over 65,535 groups, is a slot the title has not filled (it
//! leaves all ones there): such a record runs empty and charges nothing.
//!
//! shortcut: the bounds (below 2^23 vertices an instance, 2^26 vertex
//! instances, 65,535 groups per dimension and 2^20 per dispatch,
//! one-dimensional mesh dispatches, the budget) cut legitimate work beyond them; raise them if
//! the title needs more.

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

// Written for both compilers `D3DCompile` may be: Microsoft's and, under
// Wine, vkd3d-shader's, which lacks `ByteAddressBuffer`/`RWByteAddressBuffer`
// methods, `[allow_uav_condition]`, and embedded `[RootSignature(...)]`.
// Root SRVs/UAVs take structured word buffers identically.
const SOURCE: &str = r#"
cbuffer Record : register(b0) {
    uint kind;
    uint stride;
    uint records;
    uint args_offset;
    // Bit 0: a count buffer bounds the records. Bit 1: expand rectangle-list
    // draw counts (3->6 vertices per rect) for Zero-GS pipelines. Bit 2: one
    // dispatch, written as SPLIT records of at most 65,535 groups in x each.
    // Bit 3: the check below. Bit 4: write `eff_count` at
    // `dst_args[records * stride_words]` so `ExecuteIndirect` reads a clamped,
    // barrier-ordered command count from scratch memory. Bit 5: per-record
    // sanitization without touching `budget[]` or group-shared barriers.
    uint has_count;
    // (In the check: the program's tag.)
    uint count_offset;
    // Host `D3D12_OPTIONS22::Max1DDispatchSize` cap for 1D (`y <= 1 && z <= 1`)
    // unsplit compute dispatches (at least 65,535, at most GROUPS).
    uint max_1d;
};
StructuredBuffer<uint> src_args : register(t0);
StructuredBuffer<uint> count_buf : register(t1);
RWStructuredBuffer<uint> dst_args : register(u0);
// The list's work so far (vertex instances, threads): past the budget,
// records run empty.
RWStructuredBuffer<uint> budget : register(u1);
static const uint BUDGET = 1u << 27;
// The vertices or indices an instance from which a draw record runs empty.
static const uint MOST_DRAW = 1u << 23;
// Groups of one dispatch; more run empty.
static const uint GROUPS = 1u << 20;
static const uint SPLIT = 4;
// Each group charges the budget once: the costs of its records go here,
// one thread charges their sum, saturating as each record would in lane
// order, and every thread then reads whether its own record fitted. A
// compare and swap per record, 64 threads racing for one word, cost a
// round for each record, and in memory the CPU maps (where the
// budget was) every atomic crosses the bus on a card of its own.
groupshared uint costs[64];
groupshared uint fits[64];
groupshared uint group_all_fit;
groupshared uint largest_asked;
groupshared uint all_asked;
groupshared uint changed_count;
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    uint eff_count = records;
    // Bit 3: the check of one dispatch record (one group, diagnostics),
    // executed as made or in `records` parts: budget word 7 counts a record
    // that asks more groups than the host runs of it (65,535 in a
    // dimension; in x, 65,535 a part when y and z are at most 1, as the
    // clamp in parts takes them), word 8 takes the largest x, word 9 the
    // tag of a program whose record did. No record is active then: nothing
    // else is charged or written.
    if ((has_count & 8u) != 0) {
        if (id.x == 0) {
            uint at = args_offset / 4u;
            uint3 given = uint3(src_args[at], src_args[at + 1u], src_args[at + 2u]);
            uint most_x = (given.y <= 1u && given.z <= 1u) ? records * 65535u : 65535u;
            uint was;
            if (given.x > most_x || max(given.y, given.z) > 65535u) {
                InterlockedAdd(budget[7], 1u, was);
                InterlockedMax(budget[9], count_offset, was);
            }
            InterlockedMax(budget[8], given.x, was);
        }
        eff_count = 0;
    }
    bool expand_rects = (has_count & 2u) != 0;
    bool split = (has_count & 4u) != 0;
    if ((has_count & 1u) != 0) {
        eff_count = min(eff_count, count_buf[count_offset / 4u]);
    }
    uint stride_words = stride / 4u;
    if ((has_count & 16u) != 0u && (has_count & 8u) == 0u && id.x == 0u) {
        dst_args[records * stride_words] = eff_count;
    }
    // Threads past the records take part in the group's charge (cost 0)
    // and store nothing; inactive slots within `records` are zeroed in scratch
    // memory so an indirect prefetcher reading up to `MaxCommandCount` never
    // sees stale scratch bytes.
    bool active = id.x < eff_count;
    uint src_at = (args_offset / 4u) + id.x * stride_words;
    uint dst_at = id.x * stride_words;
    uint rkind = kind;
    uint cost = 0;
    uint asked = 0;
    bool record_invalid = false;
    uint2 draw_counts = uint2(0, 0);
    uint3 groups = uint3(0, 0, 0);
    uint3 orig = uint3(0, 0, 0);
    if (gi == 0) {
        largest_asked = 0;
        all_asked = 0;
        changed_count = 0;
        group_all_fit = 0;
    }
    if (active && rkind <= 1) {
        // Draws: vertex or index count, then instances, then start locations
        // (preserving signed INT BaseVertexLocation at word 3 of indexed draws).
        uint2 want = uint2(src_args[src_at], src_args[src_at + 1u]);
        uint start_loc = src_args[src_at + 2u];
        uint start_inst = src_args[src_at + ((rkind == 0u) ? 3u : 4u)];
        bool invalid = want.x >= MOST_DRAW
            || want.y > (1u << 26)
            || start_loc >= (1u << 29)
            || start_inst >= (1u << 28);
        record_invalid = invalid;
        uint expanded = (rkind == 0 && expand_rects) ? ((want.x / 3u) * 6u) : want.x;
        orig = uint3(expanded, want.y, 0u);
        // A record of MOST_DRAW vertices or indices an instance, or sentinel
        // instance/offset words (such as 0xFFFFFFFF), is a slot the title has
        // not filled: it runs empty, zeroes the whole record, and charges
        // nothing (a window checker found 90 records of 2^24 vertices in one list).
        if (invalid) {
            want = uint2(0, 0);
            expanded = 0;
        }
        uint count = expanded;
        uint instances = min(want.y, (1u << 26) / max(count, 1u));
        cost = count * instances;
        draw_counts = uint2(count, instances);
    } else if (active && rkind == 2) {
        uint3 given = uint3(src_args[src_at], src_args[src_at + 1u], src_args[src_at + 2u]);
        orig = given;
        uint cap_x = (given.y <= 1u && given.z <= 1u)
            ? (split ? (SPLIT * 65535u) : max(max_1d, 65535u))
            : 65535u;
        bool bad = given.x > cap_x || given.y > 65535u || given.z > 65535u;
        uint3 g = bad ? uint3(0u, 0u, 0u) : given;
        // x * y fits 32 bits; the whole count may not.
        if (g.z != 0u && g.x * g.y > GROUPS / g.z) {
            g = uint3(0u, 0u, 0u);
            bad = true;
        }
        record_invalid = bad;
        cost = g.x * g.y * g.z * 64u;
        groups = g;
    } else if (active) {
        // Mesh dispatches: the console's are one-dimensional.
        uint3 g = uint3(src_args[src_at], src_args[src_at + 1u], src_args[src_at + 2u]);
        orig = g;
        // A record over the most a dispatch runs in any dimension is a slot
        // the title has not filled (e.g. all ones 0xFFFFFFFF): empty, and not
        // counted as asked either.
        bool mesh_invalid = g.x > 65535u || g.y > 65535u || g.z > 65535u;
        record_invalid = mesh_invalid;
        if (mesh_invalid) {
            g = uint3(0, 0, 0);
        }
        asked = (g.y == 0u || g.z == 0u) ? 0u : g.x;
        g = uint3(g.x, min(g.y, 1u), min(g.z, 1u));
        cost = g.x * g.y * g.z * 128u;
        groups = g;
    }
    bool over = false;
    if ((has_count & 32u) == 0u) {
        costs[gi] = cost;
    GroupMemoryBarrierWithGroupSync();
    if (active && rkind > 2 && asked != 0) {
        // Diagnostics, in the budget buffer's next words (below): the
        // largest group count a mesh record asked for, and the groups
        // asked in all.
        uint was;
        InterlockedMax(largest_asked, asked, was);
        InterlockedAdd(all_asked, min(asked, 1u << 24), was);
    }
    // The group's own records: none for a group past a count buffer's
    // count (an execution may ask for thousands and count a few), which
    // touches the budget not at all, as its threads did not before.
    uint first = id.x - gi;
    uint n = eff_count > first ? min(64u, eff_count - first) : 0u;
    if (gi == 0 && n > 0) {
        // Pre-sum the group's cost once, breaking immediately with sticky
        // `BUDGET + 1u` on overflow so `BUDGET - total_cost` can never
        // underflow or wrap 32-bit unsigned arithmetic. When the whole group
        // fits, the CAS retries in O(1) and skips the per-record `fits[]`
        // pass; otherwise we fall back to the exact lane-order saturating walk.
        uint total_cost = 0;
        for (uint j = 0; j < n; j++) {
            uint c = costs[j];
            if (c > BUDGET - total_cost) {
                total_cost = BUDGET + 1u;
                break;
            }
            total_cost += c;
        }
        if (total_cost == 0) {
            group_all_fit = 1u;
        } else {
            uint before;
            InterlockedOr(budget[0], 0, before);
            bool all_fit = false;
            while (before < BUDGET) {
                uint next;
                if (total_cost <= BUDGET - before) {
                    next = before + total_cost;
                    all_fit = true;
                } else {
                    all_fit = false;
                    next = before;
                    for (uint j = 0; j < n; j++) {
                        uint c = costs[j];
                        if (c > 0 && next < BUDGET) {
                            next = (BUDGET - next <= c) ? BUDGET : (next + c);
                        }
                    }
                }
                if (next == before) break;
                uint prev;
                InterlockedCompareExchange(budget[0], before, next, prev);
                if (prev == before) break;
                before = prev;
            }
            if (all_fit && before < BUDGET) {
                group_all_fit = 1u;
            } else {
                uint at = before;
                for (uint k = 0; k < n; k++) {
                    uint c = costs[k];
                    uint fit = 1;
                    if (c > 0) {
                        fit = (at < BUDGET && BUDGET - at >= c) ? 1u : 0u;
                        at = (at >= BUDGET || BUDGET - at <= c) ? BUDGET : (at + c);
                    }
                    fits[k] = fit;
                }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    over = active && group_all_fit == 0u && fits[gi] == 0u;
    if (active) {
        // Diagnostics, budget words 5 and 6: aggregate changed records in
        // group-shared memory instead of issuing per-thread global atomics,
        // reusing the cached original words instead of re-reading src_args.
        bool changed;
        if (rkind <= 1) {
            uint2 out2 = over ? uint2(0, 0) : draw_counts;
            changed = record_invalid || out2.x != orig.x || out2.y != orig.y;
        } else {
            uint3 out3 = over ? uint3(0, 0, 0) : groups;
            changed = record_invalid || out3.x != orig.x || out3.y != orig.y || out3.z != orig.z;
        }
        if (changed) {
            uint was;
            InterlockedAdd(changed_count, 1u, was);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0 && n > 0) {
        uint was;
        if (rkind > 2 && all_asked != 0) {
            InterlockedMax(budget[1], largest_asked, was);
            InterlockedAdd(budget[2], all_asked, was);
        }
        InterlockedAdd(budget[6], n, was);
        if (changed_count != 0) {
            InterlockedAdd(budget[5], changed_count, was);
        }
    }
    }
    if (!active) {
        if ((has_count & 8u) == 0u && !split && id.x < records) {
            for (uint off = 0u; off < stride_words; off += 1u) {
                dst_args[dst_at + off] = 0u;
            }
        }
        return;
    }
    if (rkind <= 1) {
        if (record_invalid || over) {
            for (uint off = 0u; off < stride_words; off += 1u) {
                dst_args[dst_at + off] = 0u;
            }
        } else {
            dst_args[dst_at] = draw_counts.x;
            dst_args[dst_at + 1u] = draw_counts.y;
            for (uint off = 2u; off < stride_words; off += 1u) {
                uint word = src_args[src_at + off];
                if (rkind == 0 && expand_rects && off == 2u) {
                    word = (word / 3u) * 6u;
                }
                dst_args[dst_at + off] = word;
            }
        }
    } else {
        if (over) {
            groups = uint3(0, 0, 0);
        }
        if (split) {
            for (uint part = 0; part < SPLIT; part++) {
                uint before = part * 65535u;
                uint x = groups.x > before ? min(groups.x - before, 65535u) : 0u;
                dst_args[dst_at + part * 3u] = x;
                dst_args[dst_at + part * 3u + 1u] = groups.y;
                dst_args[dst_at + part * 3u + 2u] = groups.z;
            }
            return;
        }
        if (record_invalid || over) {
            for (uint off = 0u; off < stride_words; off += 1u) {
                dst_args[dst_at + off] = 0u;
            }
        } else {
            dst_args[dst_at] = groups.x;
            dst_args[dst_at + 1u] = groups.y;
            dst_args[dst_at + 2u] = groups.z;
            for (uint off = 3u; off < stride_words; off += 1u) {
                dst_args[dst_at + off] = src_args[src_at + off];
            }
        }
    }
}
"#;

struct Clamp {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Clamp {}
// SAFETY: as above.
unsafe impl Sync for Clamp {}

fn clamp() -> Option<&'static Clamp> {
    static CLAMP: std::sync::OnceLock<Option<Clamp>> = std::sync::OnceLock::new();
    CLAMP
        .get_or_init(|| match make() {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(error = %e, "no argument clamp: indirect execution dropped");
                None
            }
        })
        .as_ref()
}

/// The clamp's pipeline: one of our own that any run can make, for what
/// the host says of itself in a pipeline's cached blob
/// (`crate::pipeline::blobs`).
pub(crate) fn own_pipeline() -> Option<&'static ID3D12PipelineState> {
    clamp().map(|c| &c.pso)
}

fn make() -> windows::core::Result<Clamp> {
    let device = &host().ok_or_else(windows::core::Error::empty)?.device;
    make_for(device)
}

fn make_for(device: &ID3D12Device) -> windows::core::Result<Clamp> {
    make_from(device, SOURCE)
}

/// The clamp compiled from `source`.
fn make_from(device: &ID3D12Device, source: &str) -> windows::core::Result<Clamp> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            s!("clamp"),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!("argument clamp: its shader did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    let root = root_signature(device)?;
    // SAFETY: the blob's own bytes.
    unsafe {
        let bytes =
            std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        })?;
        Ok(Clamp { root, pso })
    }
}

/// Constants b0 (seven words), SRVs t0..t1, and UAVs u0..u1.
fn root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    crate::host::root_signature_from_params(
        device,
        &[
            crate::host::root_param_constants(0, 7),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
        ],
    )
}

/// Minimum record byte stride for a supported PC indirect argument `kind`.
fn min_stride(kind: u32) -> Option<u32> {
    match kind {
        0 => Some(16),
        1 => Some(20),
        2 | 10 => Some(12),
        _ => None,
    }
}

/// Validates record alignment and returns the scratch byte size `stride * records`.
fn validate_layout(
    (kind, stride, records): (u32, u32, u32),
    src_offset: u64,
    count_offset: Option<u64>,
) -> Option<u64> {
    let min = min_stride(kind)?;
    if stride < min || !stride.is_multiple_of(4) || !src_offset.is_multiple_of(4) {
        return None;
    }
    if count_offset.is_some_and(|off| !off.is_multiple_of(4)) {
        return None;
    }
    if records > PART * 64 {
        return None;
    }
    let bytes = u64::from(stride).checked_mul(u64::from(records))?;
    (bytes <= u64::from(u32::MAX)).then_some(bytes)
}

/// Sanitization scope for `REVIVE_CLAMP_INDIRECT`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ClampIndirectMode {
    /// Disabled: unsplit, non-rectangle `ExecuteIndirect` arguments execute
    /// directly in place.
    Off,
    /// Default on NVIDIA (`auto` / `1` / `on`): sanitizes all indirect
    /// `DRAW` (`0`), `INDEXED` (`1`), and `MESH` (`10`) calls, plus any
    /// multi-record or count-buffered `DISPATCH` (`2`) calls.
    Auto,
    /// Sanitizes every unsplit `ExecuteIndirect` call, including single-record
    /// uncounted compute dispatches (`REVIVE_CLAMP_INDIRECT=all`).
    All,
}

/// Evaluates `REVIVE_CLAMP_INDIRECT` for a host (`is_nvidia`):
/// - unset, blank, or `auto`: `Auto` on NVIDIA adapters (whose hardware
///   command streamer halts with `0x887A0006` on unfilled `0xFFFFFFFF`
///   indirect draw/mesh sentinel records), `Off` on AMD/Intel;
/// - `1`/`on`/`true`/`yes`: `Auto` on any adapter;
/// - `all`/`2`/`full`: `All` on any adapter;
/// - `0`/`off`/`false`/`no`: `Off` on any adapter;
/// - unknown value: `Err` (caller warns once and uses `Auto` on NVIDIA, `Off` otherwise).
fn parse_clamp_indirect(value: Option<&str>, is_nvidia: bool) -> Result<ClampIndirectMode, &str> {
    let default_mode = if is_nvidia {
        ClampIndirectMode::Auto
    } else {
        ClampIndirectMode::Off
    };
    let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(default_mode);
    };
    if raw.eq_ignore_ascii_case("auto") {
        return Ok(default_mode);
    }
    if ["1", "on", "true", "yes"].iter().any(|w| raw.eq_ignore_ascii_case(w)) {
        return Ok(ClampIndirectMode::Auto);
    }
    if ["all", "2", "full"].iter().any(|w| raw.eq_ignore_ascii_case(w)) {
        return Ok(ClampIndirectMode::All);
    }
    if ["0", "off", "false", "no"].iter().any(|w| raw.eq_ignore_ascii_case(w)) {
        return Ok(ClampIndirectMode::Off);
    }
    Err(raw)
}

#[cfg(test)]
thread_local! {
    static CLAMP_INDIRECT_TEST: std::cell::Cell<Option<ClampIndirectMode>> =
        const { std::cell::Cell::new(None) };
}

/// Effective `REVIVE_CLAMP_INDIRECT` mode for this run.
pub(crate) fn clamp_indirect_mode() -> ClampIndirectMode {
    #[cfg(test)]
    if let Some(v) = CLAMP_INDIRECT_TEST.with(std::cell::Cell::get) {
        return v;
    }
    static MODE: std::sync::OnceLock<ClampIndirectMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let is_nvidia = host().is_some_and(|h| h.is_nvidia());
        let fallback = if is_nvidia {
            ClampIndirectMode::Auto
        } else {
            ClampIndirectMode::Off
        };
        let value = std::env::var("REVIVE_CLAMP_INDIRECT").ok();
        let mode = match parse_clamp_indirect(value.as_deref(), is_nvidia) {
            Ok(v) => v,
            Err(bad) => {
                tracing::warn!(
                    value = bad,
                    ?fallback,
                    "REVIVE_CLAMP_INDIRECT: unknown value; using default"
                );
                fallback
            }
        };
        tracing::info!(
            on = mode != ClampIndirectMode::Off,
            ?mode,
            nvidia = is_nvidia,
            asked = value.is_some(),
            "indirect execution: GPU argument and count sanitizer (REVIVE_CLAMP_INDIRECT)"
        );
        mode
    })
}

/// Whether GPU `ExecuteIndirect` sanitization (`REVIVE_CLAMP_INDIRECT`) is active.
pub(crate) fn clamp_indirect_enabled() -> bool {
    clamp_indirect_mode() != ClampIndirectMode::Off
}

/// Whether an unsplit `ExecuteIndirect` of `(kind, max, has_count)` should be
/// copied and sanitized into scratch memory before execution.
pub(crate) fn should_clamp_unsplit(kind: u32, max: u32, has_count: bool) -> bool {
    match clamp_indirect_mode() {
        ClampIndirectMode::Off => false,
        ClampIndirectMode::All => true,
        ClampIndirectMode::Auto => kind != 2 || max != 1 || has_count,
    }
}

/// FinalGather needs up to eight groups per 16x16 tile (four in checkerboard
/// mode). Four parts cover 32,767 full-rate tiles (native 4K is 32,400 tiles).
pub(crate) const SPLIT: u32 = 4;
pub(crate) const PART: u32 = 65_535;
pub(crate) const PART_BYTES: u64 = 12;

/// Records, in `list`, the non-destructive clamp of the record at `src` of
/// one dispatch that a program with a group base runs
/// (`vx_shader::emit::USER_GROUP_BASE`), one of [`OVER`], into a
/// device-local scratch buffer ([`record_clamp_at`]): [`SPLIT`]
/// records follow each
/// other in the scratch buffer, of which the first has the first [`PART`]
/// groups in x and the next the ones after (empty if there are none). The
/// console runs 115,200 groups in one dispatch (the title's final
/// gather of indirect light: 8 for each 16x16 tile of 2560x1440); clamped
/// to what the host runs, the tiles at the bottom of the screen kept what
/// they showed before. The scratch buffer, and where in it the records are.
pub(crate) fn bound_split(list: &HostList, src: (&ID3D12Resource, u64)) -> Option<(ID3D12Resource, u64)> {
    let spec = (2, 12, 1);
    validate_layout(spec, src.1, None)?;
    let (c, budget) = (clamp()?, list.budget()?);
    let bytes = u64::from(SPLIT) * PART_BYTES;
    let (dst, at) = list.indirect_slot(bytes)?;
    clamp_into_at(list, c, (&dst, at), budget, src, None, spec, IN_PARTS).then_some((dst, at))
}

pub(crate) type BoundedSlot = (ID3D12Resource, u64, Option<(ID3D12Resource, u64)>);

/// Input specification for one item in a batched render-pass pre-clamp
/// ([`bound_batch`]).
pub(crate) struct BatchItem<'a> {
    pub(crate) src: (&'a ID3D12Resource, u64),
    pub(crate) count: Option<(&'a ID3D12Resource, u64)>,
    pub(crate) spec: (u32, u32, u32),
    pub(crate) expand_rects: bool,
}

/// Records, in `list`, the non-destructive GPU sanitization (and optional
/// Zero-GS `3 -> 6` rectangle vertex expansion when `expand_rects` is true)
/// of `records` indirect argument records (`kind`, `stride` bytes apart) at
/// `src` into a device-local scratch buffer (`HostList::indirect_slot`),
/// leaving `src` and `count` untouched. When `count` is `Some`, thread 0 also
/// writes `min(records, raw_count)` into a trailing 4-byte scratch slot
/// ordered by `Wait::ClampAfter`, returned as the third tuple element.
pub(crate) fn bound_records(
    list: &HostList,
    src: (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    spec: (u32, u32, u32),
    expand_rects: bool,
    in_list_write: bool,
) -> Option<BoundedSlot> {
    let bytes = validate_layout(spec, src.1, count.map(|(_, off)| off))?;
    let extra = if count.is_some() { 4u64 } else { 0u64 };
    let alloc_bytes = bytes.checked_add(extra)?;
    let c = clamp()?;
    let (dst, at) = list.indirect_slot(alloc_bytes)?;
    // SAFETY: live D3D12 buffer resource.
    let dst_gpu = unsafe { dst.GetGPUVirtualAddress() + at };
    let how = NO_BUDGET
        | (if expand_rects { EXPAND_RECTS } else { 0 })
        | (if count.is_some() { WRITE_COUNT } else { 0 });
    if in_list_write && clamp_indirect_enabled() && list.take_shader_since_indirect_wait() {
        list.flush_pending_barriers();
        crate::barriers::wait(list, crate::barriers::Wait::ClampBefore);
    }
    list.flush_pending_barriers();
    let max_1d = host()
        .map_or(PART, |h| crate::byteviews::max_1d_dispatch(&h.device))
        .clamp(PART, 1 << 20);
    let pass = build_clamp_pass(dst_gpu, dst_gpu, src, count, spec, bytes, how, max_1d)?;
    record_passes(c, &list.list, dst_gpu, &[pass]);
    crate::barriers::wait(list, crate::barriers::Wait::ClampAfter);
    let count_slot = count.map(|_| (dst.clone(), at + bytes));
    Some((dst, at, count_slot))
}

/// Reserves scratch space for an indirect execution and appends its
/// `NO_BUDGET` clamp pass to `list`'s hoisted pre-list (`Host::clamp_list`),
/// recording zero pipeline switches or barriers inside `list.list` itself.
pub(crate) fn hoist_record(
    list: &HostList,
    src: (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    spec: (u32, u32, u32),
    expand_rects: bool,
) -> Option<BoundedSlot> {
    let bytes = validate_layout(spec, src.1, count.map(|(_, off)| off))?;
    let extra = if count.is_some() { 4u64 } else { 0u64 };
    let alloc_bytes = bytes.checked_add(extra)?;
    let _ = clamp()?;
    let (dst, at) = list.indirect_slot(alloc_bytes)?;
    // SAFETY: live D3D12 buffer resource.
    let dst_gpu = unsafe { dst.GetGPUVirtualAddress() + at };
    let how = NO_BUDGET
        | (if expand_rects { EXPAND_RECTS } else { 0 })
        | (if count.is_some() { WRITE_COUNT } else { 0 });
    let max_1d = host()
        .map_or(PART, |h| crate::byteviews::max_1d_dispatch(&h.device))
        .clamp(PART, 1 << 20);
    let pass = build_clamp_pass(dst_gpu, dst_gpu, src, count, spec, bytes, how, max_1d)?;
    list.keep(src.0);
    if let Some((cbuf, _)) = count {
        list.keep(cbuf);
    }
    list.keep(&dst);
    list.push_hoisted_clamp(pass);
    let count_slot = count.map(|_| (dst.clone(), at + bytes));
    Some((dst, at, count_slot))
}

/// Records all hoisted `NO_BUDGET` clamp passes for a `HostList` onto a
/// pooled pre-list executed immediately ahead of `HostList::list`.
pub(crate) fn record_hoisted_on(
    l: &ID3D12GraphicsCommandList,
    compute: bool,
    passes: &[Pass],
) -> bool {
    let Some(c) = clamp() else {
        return false;
    };
    let Some(&(_, _, first_dst_gpu, _, _)) = passes.first() else {
        return false;
    };
    if crate::barriers::clamp_before_on(l, compute).is_err() {
        return false;
    }
    record_passes(c, l, first_dst_gpu, passes);
    crate::barriers::clamp_after_on(l).is_ok()
}

/// Pre-clamps a contiguous barrier-free batch of indirect executions into one
/// shared device-local scratch reservation with a single compute pipeline bind
/// and a single trailing `Wait::ClampAfter` barrier, avoiding per-draw
/// front-end pipeline drains and graphics PSO thrashing across multi-draw
/// render passes.
pub(crate) fn bound_batch(
    list: &HostList,
    items: &[BatchItem<'_>],
    any_in_list_write: bool,
    out: &mut Vec<Option<BoundedSlot>>,
) -> bool {
    out.clear();
    if items.is_empty() {
        return false;
    }
    let Some(c) = clamp() else {
        out.resize(items.len(), None);
        return false;
    };
    let max_1d = host()
        .map_or(PART, |h| crate::byteviews::max_1d_dispatch(&h.device))
        .clamp(PART, 1 << 20);
    let mut sizes: Vec<Option<(u64, u64)>> = Vec::with_capacity(items.len());
    let mut total_bytes = 0u64;
    for item in items {
        let slot = validate_layout(item.spec, item.src.1, item.count.map(|(_, off)| off)).and_then(|bytes| {
            let extra = if item.count.is_some() { 4u64 } else { 0u64 };
            let alloc = bytes.checked_add(extra)?;
            total_bytes = total_bytes.checked_add(alloc)?;
            Some((bytes, alloc))
        });
        sizes.push(slot);
    }
    if total_bytes == 0 {
        out.resize(items.len(), None);
        return false;
    }
    let Some((dst, base_at)) = list.indirect_slot(total_bytes) else {
        out.resize(items.len(), None);
        return false;
    };
    // SAFETY: live D3D12 buffer resource.
    let dst_base_va = unsafe { dst.GetGPUVirtualAddress() };
    let mut passes: Vec<Pass> = Vec::with_capacity(items.len());
    out.reserve(items.len());
    let mut cursor = 0u64;
    for (item, slot_size) in items.iter().zip(sizes) {
        let Some((bytes, alloc)) = slot_size else {
            out.push(None);
            continue;
        };
        let at = base_at + cursor;
        cursor += alloc;
        let dst_gpu = dst_base_va + at;
        let how = NO_BUDGET
            | (if item.expand_rects { EXPAND_RECTS } else { 0 })
            | (if item.count.is_some() { WRITE_COUNT } else { 0 });
        if let Some(pass) = build_clamp_pass(
            dst_gpu,
            dst_base_va,
            item.src,
            item.count,
            item.spec,
            bytes,
            how,
            max_1d,
        ) {
            passes.push(pass);
            let count_slot = item.count.map(|_| (dst.clone(), at + bytes));
            out.push(Some((dst.clone(), at, count_slot)));
        } else {
            out.push(None);
        }
    }
    if passes.is_empty() {
        return false;
    }
    list.flush_pending_barriers();
    if any_in_list_write && clamp_indirect_enabled() && list.take_shader_since_indirect_wait() {
        crate::barriers::wait(list, crate::barriers::Wait::ClampBefore);
    }
    record_passes(c, &list.list, dst_base_va, &passes);
    crate::barriers::wait(list, crate::barriers::Wait::ClampAfter);
    true
}

/// Bits of the clamp's `has_count`.
const EXPAND_RECTS: u32 = 2;
const IN_PARTS: u32 = 4;
/// The check of a record executed as made ([`record_check`]).
#[cfg(feature = "diagnostics")]
const CHECK: u32 = 8;
/// Write clamped `eff_count` at `dst_args[records * stride_words]`.
const WRITE_COUNT: u32 = 16;
/// Sanitize records without touching `budget[]` or group-shared barriers.
const NO_BUDGET: u32 = 32;

/// Why an indirect dispatch of a program with a group base is executed as
/// the title made it, not in parts ([`bounded`]): what keeps its record at
/// or below [`PART`] groups in x at every render size the layer gives (at
/// most 3840x2160: 240 x 136 tiles of 16 pixels), or that nothing read
/// says it can pass them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Bound {
    /// The CPU writes the count and caps it: the batch cull's blocks
    /// (at most 17 and 1,024).
    Cpu = 0,
    /// The writer adds a fixed amount once per group of a dispatch of its
    /// own (the classified gathers, at most 9,180 at 2160p; the
    /// reconstruction, 1,170 at 1080p; the water simulation, 1,024).
    Writer = 1,
    /// The writer adds once per 16x16 tile of the screen (at most 32,640).
    Screen = 2,
    /// No bound is read for it, and nothing read says its record can pass
    /// the limit (it is not one of [`OVER`]); a diagnostics build checks
    /// every such record ([`record_check`]).
    Unread = 3,
}

/// How the most groups in x an [`OVER`] program's record can ask grows with
/// the render size, for [`split_parts`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OverKind {
    /// One group per 8x8 pixels: 57,600 at 2560x1440 (one part), 129,600
    /// at 3840x2160 (two).
    Tile8x8,
    /// Four groups per 16x16 pixels (the reflection resolves' work lists
    /// hold four quarters a tile): 57,600 at 2560x1440, 129,600 at
    /// 3840x2160.
    Tile16x16x4,
    /// Eight groups per 16x16 pixels (the final gathers): 115,200 at
    /// 2560x1440 (two parts), 259,200 at 3840x2160 (four).
    Tile16x16x8,
    /// Fixed 1D group count independent of render resolution (e.g.
    /// `TrailMapBlitBlurCombineFade_indirect`: 65,536 -> 2 parts, not 4).
    Fixed(u32),
    /// Not read from the screen's size (the scene, or no bound read): always
    /// every part.
    ByContent,
}

/// The programs whose indirect dispatches are executed in parts
/// ([`bound_split`]): by their writer's arithmetic the record can pass
/// [`PART`] groups in x at a render size the layer gives. By hash, in
/// order, with how their count grows (after larp-more-better/larp-more-better
/// 2f3d9c9 `indirect.rs`, GPL-3.0-or-later).
const OVER: &[(&str, OverKind)] = &[
    ("0ea6fac38d096770", OverKind::ByContent), // DenoiseShadowMaskLDSPacked: by content
    // The next two and 731a39171b568298 from skuza-oss/vodka 9eaebdc (#4224,
    // GPL-3.0-or-later).
    ("0f303afc7d91c03a", OverKind::Fixed(65_536)), // TrailMapBlitBlurCombineFade_indirect: 65,536 at every size
    ("1a90e86251be0059", OverKind::ByContent), // IndirectApplyDiffusionInScattering: about 130,000 at native 2160p
    ("1f1fbd86759b3da2", OverKind::Tile8x8), // ProjDecalReduceClassification_Scalarized: 129,600 at 2160p
    ("2dc364df5d3278b8", OverKind::Tile16x16x8), // FinalGather_0_1_1_0: 115,200 at 1440p
    ("34992f2b65a789a5", OverKind::Tile16x16x4), // TemporalResolve1_Alpha: 129,600 at 2160p
    ("559d9f0184e15fe3", OverKind::ByContent), // TraceShadowRays_Checkerboard: by content
    ("71883e40620a567a", OverKind::Tile16x16x4), // TemporalResolve2_Opaque_FrameStatistics: 129,600 at 2160p
    ("731a39171b568298", OverKind::ByContent), // IndirectApplyDiffusionInScattering_HeatHaze: as 1a90e86251be0059
    ("940c2635dc1312f4", OverKind::Tile16x16x8), // FinalGather_1_1_1_0: 115,200 at 1440p
    ("b96880482a17f632", OverKind::Tile8x8), // ProjDecalReduceClassification_Vectorized
    ("c4183d3cbee28e8e", OverKind::Tile8x8), // ProjDecalResolve_Vectorized
    ("cad2edef5ecea3ba", OverKind::Tile8x8), // Transmission: 129,600 at 2160p
    ("e4a9f58e3acfcf7b", OverKind::Tile8x8), // ProjDecalResolve_Scalarized
];

/// The largest render size seen so far, each side on its own (`width << 32
/// | height`): the title's presented picture and every size the upscaler
/// path was asked for, input and output ([`note_render_size`]). Only grows,
/// so a size the title left still bounds; 0 before the first.
static LARGEST_SIZE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Notes a size the title renders or presents at, for [`split_parts`]. One
/// load when it is not larger than what was seen.
pub(crate) fn note_render_size(width: u32, height: u32) {
    use std::sync::atomic::Ordering::Relaxed;
    let grow = |v: u64| {
        let (w, h) = ((v >> 32) as u32, v as u32);
        (width > w || height > h).then(|| u64::from(width.max(w)) << 32 | u64::from(height.max(h)))
    };
    if grow(LARGEST_SIZE.load(Relaxed)).is_some() {
        let _ = LARGEST_SIZE.fetch_update(Relaxed, Relaxed, grow);
    }
}

/// The largest render size seen ([`LARGEST_SIZE`]) as width and height, and
/// whether [`split_parts`] cuts by it, for the diagnostics report of a
/// record that asked more than its parts run.
#[cfg(feature = "diagnostics")]
pub(crate) fn split_bound() -> (bool, u32, u32) {
    let v = LARGEST_SIZE.load(std::sync::atomic::Ordering::Relaxed);
    (smart_split(), (v >> 32) as u32, v as u32)
}

/// Maximum 1D group count a record of `kind` can ask at `width` x `height`,
/// or `None` when bounded only by content or unknown render dimensions.
fn max_groups(kind: OverKind, width: u32, height: u32) -> Option<u64> {
    if let OverKind::Fixed(n) = kind {
        return Some(u64::from(n));
    }
    if width == 0 || height == 0 {
        return None;
    }
    let tiles = |side: u32| u64::from(width.div_ceil(side)) * u64::from(height.div_ceil(side));
    match kind {
        OverKind::ByContent => None,
        OverKind::Fixed(n) => Some(u64::from(n)),
        OverKind::Tile8x8 => Some(tiles(8)),
        OverKind::Tile16x16x4 => Some(tiles(16) * 4),
        OverKind::Tile16x16x8 => Some(tiles(16) * 8),
    }
}

/// The parts of [`PART`] groups a record of `kind` can need at a render size
/// of `width` x `height`, from 1 to [`SPLIT`]; [`SPLIT`] when the size is
/// not known.
fn parts_for(kind: OverKind, width: u32, height: u32) -> u32 {
    let Some(most) = max_groups(kind, width, height) else {
        return SPLIT;
    };
    most.div_ceil(u64::from(PART)).clamp(1, u64::from(SPLIT)) as u32
}

/// Whether `OVER` program `hash` fits natively in a single 1D `ExecuteIndirect`
/// on a host device reporting `D3D12_OPTIONS22::Max1DDispatchSize == max_1d`,
/// eliminating the clamp compute dispatch, `Wait::ClampAfter` global barrier,
/// and pipeline rebind.
pub(crate) fn fits_native_1d(hash: &str, max_1d: u32) -> bool {
    if max_1d >= 262_144 {
        return true;
    }
    if max_1d <= PART || !smart_split() {
        return false;
    }
    let Ok(i) = OVER.binary_search_by(|(h, _)| (*h).cmp(hash)) else {
        return false;
    };
    let v = LARGEST_SIZE.load(std::sync::atomic::Ordering::Relaxed);
    fits_native_1d_for(OVER[i].1, ((v >> 32) as u32, v as u32), max_1d)
}

fn fits_native_1d_for(kind: OverKind, (width, height): (u32, u32), max_1d: u32) -> bool {
    max_1d >= 262_144 || max_groups(kind, width, height).is_some_and(|g| g <= u64::from(max_1d))
}

/// `REVIVE_SMART_SPLIT` (on by default; `0`, `off`, `false` or `no`
/// disables): an [`OVER`] program's dispatch is cut into only as many parts
/// as its record can need at the largest render size seen, and not clamped at
/// all when one is enough. Off, every one is clamped into [`SPLIT`] parts.
/// Mainly for cards that cannot run a large dispatch in x at once
/// (`crate::byteviews::skip_indirect_split`). After
/// larp-more-better/larp-more-better 2f3d9c9 (GPL-3.0-or-later).
fn smart_split() -> bool {
    #[cfg(test)]
    if let Some(on) = SMART_SPLIT_TEST.with(std::cell::Cell::get) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on_unless_off("REVIVE_SMART_SPLIT");
        tracing::info!(
            on,
            "indirect: split dispatches cut to the parts the largest render size needs (REVIVE_SMART_SPLIT=0 disables)"
        );
        on
    })
}

#[cfg(test)]
thread_local! {
    static SMART_SPLIT_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// How many parts an indirect dispatch of [`OVER`] program `hash` is
/// executed in: [`SPLIT`], or with [`smart_split`] as many as the largest
/// render size seen needs; `None` when one is enough, so the record is
/// executed as made, with no clamp.
pub(crate) fn split_parts(hash: &str) -> Option<u32> {
    let Ok(i) = OVER.binary_search_by(|(h, _)| (*h).cmp(hash)) else {
        return Some(SPLIT);
    };
    if !smart_split() {
        return Some(SPLIT);
    }
    let v = LARGEST_SIZE.load(std::sync::atomic::Ordering::Relaxed);
    parts_needed(OVER[i].1, ((v >> 32) as u32, v as u32))
}

/// [`split_parts`] for a known kind and size.
fn parts_needed(kind: OverKind, (width, height): (u32, u32)) -> Option<u32> {
    let n = parts_for(kind, width, height);
    (n > 1).then_some(n)
}

/// The programs whose record's bound is read ([`Bound`]), by hash, in
/// order.
const BOUNDED: &[(&str, Bound)] = &[
    ("0184869d6e47e5fa", Bound::Writer), // Gather_Classified_8
    ("037ba4fa5aecbf89", Bound::Writer), // Gather_Classified_15
    ("06796b9a23b4a7b1", Bound::Writer), // GatherRaymarchedLocalLightsClassified13
    ("0a4eca09cad151c0", Bound::Writer), // Gather_Classified_31
    ("0d6e8ac93ccea91b", Bound::Writer), // GatherRaymarchedLocalLightsClassified6
    ("13f18b271bfdaca6", Bound::Writer), // GatherRaymarchedLocalLightsClassified28
    ("1ac5f63486c4698b", Bound::Writer), // GatherRaymarchedLocalLightsClassified30
    ("20ab5ea44cad8dca", Bound::Writer), // GatherRaymarchedLocalLightsClassified3
    ("26cf79a814c4a7c8", Bound::Writer), // Gather_Classified_25
    ("2854b7f2e22168ed", Bound::Screen), // NearPlaneTileClassificationSingleRender_UseEarlyOut
    ("2862e80ae0bfbd1f", Bound::Writer), // Gather_Classified_5
    ("2d1a812e23c2b70f", Bound::Writer), // GatherRaymarchedLocalLightsClassified11
    ("2dc1a06791036e46", Bound::Writer), // GatherRaymarchedLocalLightsClassified8
    ("374e035a642e7955", Bound::Screen), // NearPlaneTileClassificationSingleRender_BoundsCheck_UseEarlyOut
    ("38c735dff962d023", Bound::Writer), // Sweep
    ("3b471c122be79b3e", Bound::Cpu), // BatchCullMeshlets
    ("481d8caa494c661c", Bound::Writer), // Gather_Classified_22
    ("4a88a9732b2f30c4", Bound::Writer), // GatherRaymarchedLocalLightsClassified10
    ("4c97c2ac777ebc3c", Bound::Writer), // GatherRaymarchedLocalLightsClassified5
    ("4c9cd93d98b9347f", Bound::Writer), // GatherRaymarchedLocalLightsClassified15
    ("4fed4bf6248dbea2", Bound::Writer), // GatherRaymarchedLocalLightsClassified29
    ("542917a7b1af4dcd", Bound::Writer), // GatherRaymarchedLocalLightsClassified21
    ("5b919f378a79b1a1", Bound::Writer), // GatherRaymarchedLocalLightsClassified19
    ("5d31643ffcd84085", Bound::Writer), // Gather_Classified_27
    ("5d6ccbb896943e8f", Bound::Screen), // NearPlaneTileClassificationSingleRender
    ("5e197ce95da2d6ad", Bound::Writer), // GatherRaymarchedLocalLightsClassified22
    ("63381c3250b287fa", Bound::Screen), // SpatialFilter_Std
    ("6697dff15287e544", Bound::Writer), // GatherRaymarchedLocalLightsClassified16
    ("6f47c21364591991", Bound::Screen), // NearPlaneTileClassificationSingleRender_BoundsCheck
    ("7398df71d31fc190", Bound::Writer), // GatherRaymarchedLocalLightsClassified4
    ("756fa3f4e4b4e935", Bound::Writer), // Gather_Classified_29
    ("764ca63daec9c616", Bound::Cpu), // BatchCullMeshlets_ParaboloidShadows
    ("776d835da5ffa646", Bound::Writer), // Gather_Classified_18
    ("782e8e19cfa21ce1", Bound::Writer), // GatherRaymarchedLocalLightsClassified12
    ("7a071f906f98311b", Bound::Writer), // GatherRaymarchedLocalLightsClassified20
    ("7c1419b5888b6d38", Bound::Writer), // Gather_Classified_4
    ("7cd148448c6f5f5e", Bound::Screen), // ClearTileSingleRender
    ("84eafa50504bc9ef", Bound::Writer), // Gather_Classified_16
    ("85f8e9aba7fde2a6", Bound::Writer), // Gather_Classified_20
    ("87df99711607dd60", Bound::Writer), // Gather_Classified_19
    ("8a7b68076089f7a8", Bound::Writer), // Gather_Classified_17
    ("8bbcbda6008eaa37", Bound::Writer), // Gather_Classified_2
    ("8d0899ce5fcf72a7", Bound::Writer), // GatherRaymarchedLocalLightsClassified9
    ("90f66a7ce8cd6085", Bound::Writer), // Gather_Classified_7
    ("9146291b38ea9ce1", Bound::Cpu), // BatchCullInitArgs
    ("915ed81ea580a276", Bound::Writer), // Gather_Classified_3
    ("919bafe017d59512", Bound::Writer), // Gather_Classified_11
    ("95233550c259a69e", Bound::Writer), // GatherRaymarchedLocalLightsClassified31
    ("962a7cfc5520cf4f", Bound::Writer), // GatherRaymarchedLocalLightsClassified7
    ("982f3cccd5c04294", Bound::Writer), // ReconstructRaymarchClassifiedNoAlpha
    ("9c15f00bc28065f6", Bound::Writer), // GatherRaymarchedLocalLightsClassified0
    ("9c6637ef8c1f1d96", Bound::Writer), // Gather_Classified_13
    ("a76402b7158613cf", Bound::Writer), // Gather_Classified_23
    ("a9983f75e1e974a1", Bound::Writer), // GatherRaymarchedLocalLightsClassified14
    ("aa1b3f9d32f16240", Bound::Screen), // FillTileSingleRender
    ("ab8bd5a9904baf76", Bound::Writer), // GatherRaymarchedLocalLightsClassified2
    ("b3077d23eaff71b8", Bound::Writer), // Gather_Classified_14
    ("b461734931c923ed", Bound::Writer), // GatherRaymarchedLocalLightsClassified18
    ("b4939788e50c1ed7", Bound::Writer), // Gather_Classified_12
    ("b90ad53ea8b086b0", Bound::Writer), // GatherRaymarchedLocalLightsClassified26
    ("bba90b2f0ff2eada", Bound::Writer), // Gather_Classified_9
    ("bc6ca78d5425c179", Bound::Writer), // Gather_Classified_1
    ("c33149466b5352ed", Bound::Writer), // Gather_Classified_28
    ("c5c4a7e31b5aa399", Bound::Writer), // GatherRaymarchedLocalLightsClassified27
    ("c7feccae4e01e454", Bound::Writer), // Gather_Classified_0
    ("ce30cb330ef34306", Bound::Writer), // Gather_Classified_10
    ("d1934235b4c1a802", Bound::Writer), // GatherRaymarchedLocalLightsClassified17
    ("d6328cc01ebc6026", Bound::Screen), // FillTileSingleRender_BoundsCheck
    ("d650520811a54b13", Bound::Screen), // ClearTileSingleRender_BoundsCheck
    ("d9978c76c746d809", Bound::Writer), // ReconstructRaymarchClassifiedFull
    ("dafaedf3b3cf3c09", Bound::Writer), // GatherRaymarchedLocalLightsClassified1
    ("db18772fff8e2c62", Bound::Writer), // Gather_Classified_21
    ("dd1a1a8167ae636e", Bound::Writer), // Gather_Classified_24
    ("df3aef23e6df0b24", Bound::Writer), // Gather_Classified_6
    ("e1efefa86dc88889", Bound::Writer), // ComputeTimestep
    ("e5008781a83e9e6d", Bound::Writer), // Gather_Classified_26
    ("e510f34f4e2abadb", Bound::Writer), // GatherRaymarchedLocalLightsClassified23
    ("e71c92f2a86c8760", Bound::Writer), // GatherRaymarchedLocalLightsClassified24
    ("e8dae012dd07a9ba", Bound::Cpu), // BatchCullMeshlets_ParaboloidShadows_Prev
    ("ede59e0c382bd4d9", Bound::Writer), // Gather_Classified_30
    ("fb251bdc3c450bd3", Bound::Writer), // GatherRaymarchedLocalLightsClassified25
    ("fc5e66f8f873d3bb", Bound::Cpu), // BatchCullMeshlets_Prev
    ("ff6fdf23ce0b9048", Bound::Screen), // SpatialFilter
];

/// Whether an indirect dispatch of program `hash` is executed as the title
/// made it, and why: every program but those of [`OVER`].
pub(crate) fn bounded(hash: &str) -> Option<Bound> {
    if OVER.binary_search_by(|(h, _)| (*h).cmp(hash)).is_ok() {
        return None;
    }
    Some(BOUNDED.binary_search_by(|(h, _)| (*h).cmp(hash)).map_or(Bound::Unread, |i| BOUNDED[i].1))
}

/// Diagnostics: in `list`, before the execution of the record at `src` of a
/// program [`bounded`] exempts, or of an [`OVER`] program executed in
/// `parts` parts ([`split_parts`]: 1 when left whole), one group of the
/// clamp's pipeline that reads the record and notes in the list's budget
/// words whether it asks more than the host runs of it (word 7: a dimension
/// past [`PART`], or x past `parts` times [`PART`]) and the largest x
/// (word 8). The parts `REVIVE_SMART_SPLIT` leaves out are still written
/// by the clamp but never executed, so a record past them would lose its
/// last groups without a sign; this check is what shows an underestimated
/// render-size bound there. It writes no record
/// and charges no budget: no barrier after it. The title's barrier that
/// orders the clamp's read of a record (`crate::barriers` `Read::widen`)
/// orders it. Replaces the list's compute root signature and pipeline
/// (callers bind theirs after). False, with nothing recorded, if the
/// record or the clamp is not there.
#[cfg(feature = "diagnostics")]
pub(crate) fn record_check(list: &HostList, (src, src_offset): (&ID3D12Resource, u64), parts: u32, tag: u32) -> bool {
    let Some(bytes) = validate_layout((2, 12, 1), src_offset, None) else { return false };
    let (Some(c), Some(budget)) = (clamp(), list.budget()) else { return false };
    // As in `clamp_into_at`: the check reads the record now, so behind the
    // title's queued barriers.
    list.flush_pending_barriers();
    // SAFETY: a live D3D12 buffer resource.
    let base = unsafe { src.GetGPUVirtualAddress() };
    let (src_gpu, args_offset) = match src_offset.checked_add(bytes).filter(|&end| end <= u64::from(u32::MAX)) {
        Some(_) => (base, src_offset as u32),
        None => (base + src_offset, 0),
    };
    if !src_gpu.is_multiple_of(4) || !budget.is_multiple_of(4) {
        return false;
    }
    list.note_op(|| format!("check (ours, the group counts of a record executed in {parts} part(s) against its bound)"));
    // In the check, `records` carries the parts the record is executed in.
    let constants = [2u32, 12, parts.clamp(1, SPLIT), args_offset, CHECK, tag, PART];
    // SAFETY: an open list; our root signature and pipeline; the record's
    // buffer and the list's budget words, live. Nothing is written but the
    // budget's words 7 and 8, by atomics.
    unsafe {
        let l = &list.list;
        l.SetComputeRootSignature(&c.root);
        l.SetPipelineState(&c.pso);
        l.SetComputeRootUnorderedAccessView(4, budget);
        l.SetComputeRoot32BitConstants(0, 7, constants.as_ptr().cast(), 0);
        l.SetComputeRootShaderResourceView(1, src_gpu);
        l.SetComputeRootShaderResourceView(2, src_gpu);
        // Not written in the check mode.
        l.SetComputeRootUnorderedAccessView(3, budget);
        l.Dispatch(1, 1, 1);
    }
    list.budget_charged();
    true
}

/// Diagnostics, from the budget words of a list's last run (word 7: exempt
/// records that asked more than [`PART`] groups in a dimension; word 8: the
/// largest x one asked; word 9: the tag of a program one of them was of,
/// its hash's first eight digits), since the last report.
#[cfg(feature = "diagnostics")]
pub(crate) static EXEMPT_ASKED: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The clamp into `list`'s scratch buffer `dst` from `at` bytes on, a place
/// no earlier clamp of the recording wrote (`HostList::indirect_slot`):
/// the scratch stays common, nothing orders the clamp's write after earlier
/// work (the title's barrier, widened, orders the record it reads), and one
/// global barrier orders it before the fetch.
#[allow(clippy::too_many_arguments)]
fn clamp_into_at(
    list: &HostList,
    c: &Clamp,
    (dst, at): (&ID3D12Resource, u64),
    budget: u64,
    src: (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    spec: (u32, u32, u32),
    how: u32,
) -> bool {
    // The title's coalesced barriers (`HostList::flush_pending_barriers`)
    // can be the ones that order the GPU writes of the record or count the
    // clamp reads; left queued, they would land after the clamp. Ported
    // from skuza-oss/vodka 0ed001f (GPL-3.0-or-later), after
    // recompdev/tequila d1ddaed7.
    list.flush_pending_barriers();
    let recorded = record_clamp_at(c, &list.list, (dst, at), budget, src, count, spec, how);
    if recorded {
        list.budget_charged();
        crate::barriers::wait(list, crate::barriers::Wait::ClampAfter);
    }
    recorded
}

/// Records the clamp, the records written from `dst_at` bytes into `dst`,
/// with no barrier and no transition ([`record_passes`]). `how`:
/// [`IN_PARTS`], one dispatch in parts ([`bound_split`]); 0, not. False,
/// with nothing recorded, if the layout or the addresses do not fit the
/// clamp.
#[allow(clippy::too_many_arguments)]
fn record_clamp_at(
    c: &Clamp,
    l: &ID3D12GraphicsCommandList,
    (dst, dst_at): (&ID3D12Resource, u64),
    budget: u64,
    (src, src_offset): (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    (kind, stride, records): (u32, u32, u32),
    how: u32,
) -> bool {
    let max_1d = host()
        .map_or(PART, |h| crate::byteviews::max_1d_dispatch(&h.device))
        .clamp(PART, 1 << 20);
    record_clamp_at_max1d(
        c,
        l,
        (dst, dst_at),
        budget,
        (src, src_offset),
        count,
        (kind, stride, records),
        how,
        max_1d,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_clamp_pass(
    dst_gpu: u64,
    budget: u64,
    (src, src_offset): (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    (kind, stride, records): (u32, u32, u32),
    bytes: u64,
    how: u32,
    max_1d: u32,
) -> Option<Pass> {
    // SAFETY: live D3D12 buffer resource.
    let src_base = unsafe { src.GetGPUVirtualAddress() };
    if !src_base.is_multiple_of(4) || !dst_gpu.is_multiple_of(4) || !budget.is_multiple_of(4) {
        return None;
    }
    let (src_gpu, args_offset) = match src_offset
        .checked_add(bytes)
        .filter(|&end| end <= u64::from(u32::MAX))
    {
        Some(_) => (src_base, src_offset as u32),
        None => (src_base.checked_add(src_offset)?, 0),
    };
    let (count_gpu, has_count, count_offset) = match count {
        Some((buf, off)) => {
            // SAFETY: a live D3D12 buffer resource.
            let base = unsafe { buf.GetGPUVirtualAddress() };
            if !base.is_multiple_of(4) {
                return None;
            }
            match off.checked_add(4).filter(|&end| end <= u64::from(u32::MAX)) {
                Some(_) => (base, 1u32, off as u32),
                None => (base.checked_add(off)?, 1u32, 0u32),
            }
        }
        None => (src_gpu, 0u32, 0u32),
    };
    let constants = [
        kind,
        stride,
        records,
        args_offset,
        has_count | how,
        count_offset,
        max_1d.clamp(PART, 1 << 20),
    ];
    Some((src_gpu, count_gpu, dst_gpu, constants, records))
}

#[allow(clippy::too_many_arguments)]
fn record_clamp_at_max1d(
    c: &Clamp,
    l: &ID3D12GraphicsCommandList,
    (dst, dst_at): (&ID3D12Resource, u64),
    budget: u64,
    (src, src_offset): (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    (kind, stride, records): (u32, u32, u32),
    how: u32,
    max_1d: u32,
) -> bool {
    let Some(bytes) = validate_layout(
        (kind, stride, records),
        src_offset,
        count.map(|(_, off)| off),
    ) else {
        return false;
    };
    // SAFETY: live D3D12 buffer resource.
    let dst_gpu = unsafe { dst.GetGPUVirtualAddress() + dst_at };
    let Some(pass) = build_clamp_pass(
        dst_gpu,
        budget,
        (src, src_offset),
        count,
        (kind, stride, records),
        bytes,
        how,
        max_1d,
    ) else {
        return false;
    };
    record_passes(c, l, budget, &[pass]);
    true
}

/// One pass of the clamp: the source, count (or table) and destination
/// GPU addresses, its constants, and its records.
pub(crate) type Pass = (u64, u64, u64, [u32; 7], u32);

/// Records `passes` into `l`, the passes alone (the caller orders them,
/// [`clamp_into_at`]).
fn record_passes(c: &Clamp, l: &ID3D12GraphicsCommandList, budget: u64, passes: &[Pass]) {
    // Diagnostics: counted.
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::IndirectBounded, 1);
    // SAFETY: an open list; our root signature and pipeline; live source,
    // count, scratch destination, and budget buffers. `src` and `count` stay
    // in `COMMON` / `GENERIC_READ` via implicit buffer promotion, and the
    // scratch destination stays `COMMON`, as the host copies do.
    unsafe {
        let mut bound = false;
        for &(src_gpu, count_gpu, dst_gpu, constants, records) in passes {
            if records == 0 {
                continue;
            }
            if !bound {
                l.SetComputeRootSignature(&c.root);
                l.SetPipelineState(&c.pso);
                l.SetComputeRootUnorderedAccessView(4, budget);
                bound = true;
            }
            l.SetComputeRoot32BitConstants(0, 7, constants.as_ptr().cast(), 0);
            l.SetComputeRootShaderResourceView(1, src_gpu);
            l.SetComputeRootShaderResourceView(2, count_gpu);
            l.SetComputeRootUnorderedAccessView(3, dst_gpu);
            l.Dispatch(records.div_ceil(64), 1, 1);
        }
    }
}

#[cfg(test)]
mod clamp_shader_tests {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
    use windows::core::{Interface, PCSTR, s};

    use super::{EXPAND_RECTS, IN_PARTS, SOURCE, make_for, record_clamp_at};

    #[test]
    fn clamp_shader_compiles_and_uses_group_aggregated_atomics() {
        assert!(SOURCE.contains("InterlockedAdd(budget[6], n, was)"));
        assert!(SOURCE.contains("InterlockedAdd(budget[5], changed_count, was)"));
        assert!(!SOURCE.contains("InterlockedAdd(budget[6], 1u"));
        assert!(!SOURCE.contains("InterlockedAdd(budget[5], 1u"));
        assert!(SOURCE.contains("if (c > BUDGET - total_cost) {\n                total_cost = BUDGET + 1u;\n                break;\n            }"));

        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: static source string and entry/target literals live for the call.
        let res = unsafe {
            D3DCompile(
                SOURCE.as_ptr().cast(),
                SOURCE.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        assert!(res.is_ok(), "indirect clamp shader failed to compile: {res:?}");
        let blob = code.expect("compiled DXBC blob");
        // SAFETY: valid COM blob returned by D3DCompile.
        assert!(unsafe { blob.GetBufferSize() } > 0);
    }

    #[test]
    #[ignore = "requires a D3D12 device"]
    fn clamp_shader_executes_bit_exact_on_hardware() {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("D3D12CreateDevice failed");
        let device = device.expect("D3D12 device");
        let clamp = make_for(&device).expect("compile clamp pipeline");

        // Helper for a mapped shared UAV buffer (CPU write-back + GPU read/write).
        let make_shared = |bytes: u64| -> (ID3D12Resource, *mut u32) {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut buf: Option<ID3D12Resource> = None;
            let mut ptr = std::ptr::null_mut();
            // SAFETY: plain creation and mapping of a CPU-accessible UAV buffer.
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut buf,
                    )
                    .expect("CreateCommittedResource failed");
                let b = buf.unwrap();
                b.Map(0, None, Some(&mut ptr)).expect("Map failed");
                std::ptr::write_bytes(ptr.cast::<u8>(), 0, bytes as usize);
                (b, ptr.cast::<u32>())
            }
        };

        // 1. Multi-group draw clamping fast path (70 records across 2 groups: 69 valid + 1 sentinel).
        let (src, src_p) = make_shared(4096);
        let (dst, dst_p) = make_shared(4096);
        let (budget, budget_p) = make_shared(256);
        // SAFETY: writing within the 4096-byte mapped src buffer (70 * 16 = 1120 bytes).
        unsafe {
            for i in 0..70u32 {
                let base = (i * 4) as usize;
                if i == 5 {
                    // Unfilled sentinel slot (>= 2^23) -> clamped to (0, 0), changed = true.
                    *src_p.add(base) = 1 << 24;
                    *src_p.add(base + 1) = 1;
                } else {
                    *src_p.add(base) = 100;
                    *src_p.add(base + 1) = 3;
                }
                *src_p.add(base + 2) = 7;
                *src_p.add(base + 3) = 11;
            }
        }

        // 1b. Single-group budget saturation slow path (deterministic lane order).
        let (ov_src, ov_src_p) = make_shared(256);
        let (ov_dst, ov_dst_p) = make_shared(256);
        let (ov_budget, ov_budget_p) = make_shared(256);
        // SAFETY: writing 4 draw records (64 bytes) and pre-seeding budget[0].
        unsafe {
            for i in 0..4u32 {
                let base = (i * 4) as usize;
                *ov_src_p.add(base) = if i == 3 { 0 } else { 500 };
                *ov_src_p.add(base + 1) = if i == 3 { 0 } else { 2 }; // cost = 1000 each
                *ov_src_p.add(base + 2) = i;
                *ov_src_p.add(base + 3) = i + 10;
            }
            // Room for 2,500 -> records 0 & 1 fit (2,000), record 2 overflows (1,000 > 500),
            // record 3 has cost 0 so still passes unchanged.
            *ov_budget_p.add(0) = (1u32 << 27) - 2_500;
        }

        // 2. Test compute split (IN_PARTS) for 259,200 groups in x (native 4K:
        // 32,400 16x16 tiles x 8 FinalGather groups = 65535 + 65535 + 65535 + 62595).
        let (split_src, split_src_p) = make_shared(256);
        let (split_dst, split_dst_p) = make_shared(256);
        let (split_budget, split_budget_p) = make_shared(256);
        // SAFETY: writing 3 dwords into 256-byte buffer.
        unsafe {
            *split_src_p.add(0) = 259_200;
            *split_src_p.add(1) = 1;
            *split_src_p.add(2) = 1;
        }

        // 3. Test mesh indirect (rkind = 10) with 3 records: 2 valid (10, 50) + 1 invalid (0xFFFF_FFFF).
        let (mesh_src, mesh_src_p) = make_shared(256);
        let (mesh_dst, mesh_dst_p) = make_shared(256);
        let (mesh_budget, mesh_budget_p) = make_shared(256);
        // SAFETY: writing 9 dwords into 256-byte buffer.
        unsafe {
            *mesh_src_p.add(0) = 10;
            *mesh_src_p.add(1) = 1;
            *mesh_src_p.add(2) = 1;
            *mesh_src_p.add(3) = 50;
            *mesh_src_p.add(4) = 1;
            *mesh_src_p.add(5) = 1;
            *mesh_src_p.add(6) = u32::MAX;
            *mesh_src_p.add(7) = 1;
            *mesh_src_p.add(8) = 1;
        }

        // 4. Upper-bound saturation stress test: 64 active draw records each at the
        // max per-record draw cost (vertex_count = 1, instance_count = 1 << 26 -> cost = 2^26).
        // Combined with the source invariant check above, verifies that only the first 2
        // records (2 * 2^26 == BUDGET == 2^27) pass and records 2..64 are clamped to 0.
        let (wrap_src, wrap_src_p) = make_shared(4096);
        let (wrap_dst, wrap_dst_p) = make_shared(4096);
        let (wrap_budget, wrap_budget_p) = make_shared(256);
        // SAFETY: writing 64 * 16 = 1024 bytes into 4096-byte buffer.
        unsafe {
            for i in 0..64u32 {
                let base = (i * 4) as usize;
                *wrap_src_p.add(base) = 1;
                *wrap_src_p.add(base + 1) = 1u32 << 26;
                *wrap_src_p.add(base + 2) = i;
                *wrap_src_p.add(base + 3) = i + 1;
            }
        }

        // 5. Zero-GS EXPAND_RECTS indirect draw expansion (`3 -> 6` vertices per rect).
        let (rect_src, rect_src_p) = make_shared(256);
        let (rect_dst, rect_dst_p) = make_shared(256);
        let (rect_budget, rect_budget_p) = make_shared(256);
        // SAFETY: writing 5 draw records (80 bytes) into 256-byte buffer.
        unsafe {
            let records: [(u32, u32, u32, u32); 5] = [
                (3, 1, 0, 0),       // 1 rect -> 6 verts
                (300, 1, 6, 4),     // 100 rects from rect 2 -> 600 verts from 12
                (3, 64, 0, 2),      // 64 instanced rects -> 6 verts x 64 instances
                (0, 1, 0, 0),       // empty draw -> stays 0
                (1 << 24, 1, 0, 0), // unfilled sentinel -> clamped to (0, 0)
            ];
            for (i, (v, inst, start_v, start_i)) in records.into_iter().enumerate() {
                let base = i * 4;
                *rect_src_p.add(base) = v;
                *rect_src_p.add(base + 1) = inst;
                *rect_src_p.add(base + 2) = start_v;
                *rect_src_p.add(base + 3) = start_i;
            }
        }

        // SAFETY: plain D3D12 command queue/list execution and fence sync.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("CreateCommandQueue");
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .expect("CreateCommandAllocator");
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .expect("CreateCommandList");

            assert!(record_clamp_at(
                &clamp,
                &list,
                (&dst, 0),
                budget.GetGPUVirtualAddress(),
                (&src, 0),
                None,
                (0, 16, 70),
                0,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&ov_dst, 0),
                ov_budget.GetGPUVirtualAddress(),
                (&ov_src, 0),
                None,
                (0, 16, 4),
                0,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&split_dst, 0),
                split_budget.GetGPUVirtualAddress(),
                (&split_src, 0),
                None,
                (2, 12, 1),
                IN_PARTS,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&mesh_dst, 0),
                mesh_budget.GetGPUVirtualAddress(),
                (&mesh_src, 0),
                None,
                (10, 12, 3),
                0,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&wrap_dst, 0),
                wrap_budget.GetGPUVirtualAddress(),
                (&wrap_src, 0),
                None,
                (0, 16, 64),
                0,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&rect_dst, 0),
                rect_budget.GetGPUVirtualAddress(),
                (&rect_src, 0),
                None,
                (0, 16, 5),
                EXPAND_RECTS,
            ));

            list.Close().expect("Close");
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("CreateFence");
            let event = CreateEventW(None, false, false, None).expect("CreateEventW");
            queue.Signal(&fence, 1).expect("Signal");
            fence.SetEventOnCompletion(1, event).expect("SetEventOnCompletion");
            WaitForSingleObject(event, INFINITE);
            let _ = CloseHandle(event);

            // Verify Case 1 (70 draws across 2 groups: record 5 sentinel -> 0, all 69 valid preserved).
            assert_eq!((*dst_p.add(0), *dst_p.add(1), *dst_p.add(2), *dst_p.add(3)), (100, 3, 7, 11));
            assert_eq!((*dst_p.add(5 * 4), *dst_p.add(5 * 4 + 1)), (0, 0));
            assert_eq!((*dst_p.add(69 * 4), *dst_p.add(69 * 4 + 1)), (100, 3));
            assert_eq!(*budget_p.add(0), 69 * 300);
            assert_eq!(*budget_p.add(1), 0, "non-mesh dispatch must not touch largest_asked");
            assert_eq!(*budget_p.add(2), 0, "non-mesh dispatch must not touch all_asked");
            assert_eq!(*budget_p.add(5), 1, "only sentinel draw changed");
            assert_eq!(*budget_p.add(6), 70, "all 70 draw records counted");

            // Verify Case 1b (budget saturation slow path).
            assert_eq!((*ov_dst_p.add(0), *ov_dst_p.add(1)), (500, 2));
            assert_eq!((*ov_dst_p.add(4), *ov_dst_p.add(5)), (500, 2));
            assert_eq!((*ov_dst_p.add(8), *ov_dst_p.add(9)), (0, 0));
            assert_eq!((*ov_dst_p.add(12), *ov_dst_p.add(13)), (0, 0));
            assert_eq!(*ov_budget_p.add(0), 1u32 << 27, "budget should saturate cleanly");
            assert_eq!(*ov_budget_p.add(5), 1, "only record 2 overflowed");
            assert_eq!(*ov_budget_p.add(6), 4, "all 4 records counted");

            // Verify Case 2 (compute split: 65535 + 65535 + 65535 + 62595 = 259200).
            assert_eq!((*split_dst_p.add(0), *split_dst_p.add(1), *split_dst_p.add(2)), (65_535, 1, 1));
            assert_eq!((*split_dst_p.add(3), *split_dst_p.add(4), *split_dst_p.add(5)), (65_535, 1, 1));
            assert_eq!((*split_dst_p.add(6), *split_dst_p.add(7), *split_dst_p.add(8)), (65_535, 1, 1));
            assert_eq!((*split_dst_p.add(9), *split_dst_p.add(10), *split_dst_p.add(11)), (62_595, 1, 1));
            assert_eq!(*split_budget_p.add(0), 259_200 * 64);
            assert_eq!(*split_budget_p.add(5), 0);
            assert_eq!(*split_budget_p.add(6), 1);

            // Verify Case 3 (mesh: 10 + 50 valid, u32::MAX clamped to 0).
            assert_eq!((*mesh_dst_p.add(0), *mesh_dst_p.add(1), *mesh_dst_p.add(2)), (10, 1, 1));
            assert_eq!((*mesh_dst_p.add(3), *mesh_dst_p.add(4), *mesh_dst_p.add(5)), (50, 1, 1));
            assert_eq!((*mesh_dst_p.add(6), *mesh_dst_p.add(7), *mesh_dst_p.add(8)), (0, 0, 0));
            assert_eq!(*mesh_budget_p.add(0), 60 * 128);
            assert_eq!(*mesh_budget_p.add(1), 50, "largest_asked = 50");
            assert_eq!(*mesh_budget_p.add(2), 60, "all_asked = 10 + 50");
            assert_eq!(*mesh_budget_p.add(5), 1, "1 mesh sentinel record changed");
            assert_eq!(*mesh_budget_p.add(6), 3, "all 3 mesh records counted");

            // Verify Case 4 (64 * 2^26 upper-bound saturation stress test: only records 0 and 1 fit).
            for i in 0..64usize {
                let expected = if i < 2 { (1, 1u32 << 26) } else { (0, 0) };
                assert_eq!(
                    (*wrap_dst_p.add(i * 4), *wrap_dst_p.add(i * 4 + 1)),
                    expected,
                    "record {i} mismatch in 64x2^26 upper-bound saturation test"
                );
            }
            assert_eq!(*wrap_budget_p.add(0), 1u32 << 27, "budget must saturate at BUDGET");
            assert_eq!(*wrap_budget_p.add(5), 62, "records 2..64 (62 records) must be clamped");
            assert_eq!(*wrap_budget_p.add(6), 64, "all 64 records counted");

            // Verify Case 5 (Zero-GS EXPAND_RECTS indirect draw expansion).
            assert_eq!((*rect_dst_p.add(0), *rect_dst_p.add(1), *rect_dst_p.add(2), *rect_dst_p.add(3)), (6, 1, 0, 0));
            assert_eq!((*rect_dst_p.add(4), *rect_dst_p.add(5), *rect_dst_p.add(6), *rect_dst_p.add(7)), (600, 1, 12, 4));
            assert_eq!((*rect_dst_p.add(8), *rect_dst_p.add(9), *rect_dst_p.add(10), *rect_dst_p.add(11)), (6, 64, 0, 2));
            assert_eq!((*rect_dst_p.add(12), *rect_dst_p.add(13), *rect_dst_p.add(14), *rect_dst_p.add(15)), (0, 1, 0, 0));
            assert_eq!((*rect_dst_p.add(16), *rect_dst_p.add(17)), (0, 0));
            assert_eq!(*rect_budget_p.add(0), 6 + 600 + 6 * 64);
            assert_eq!(*rect_budget_p.add(5), 1, "only sentinel rect draw counted as changed");
            assert_eq!(*rect_budget_p.add(6), 5, "all 5 rect draw records counted");
        }
    }

    /// The check mode (bit 3, `record_check`) against the parts a record is
    /// executed in: a final gather's 115,200 groups at 1440p pass one part
    /// but not two; 200,000 pass neither two nor, with y above 1, four.
    /// The case that matters is a record `REVIVE_SMART_SPLIT` trims to
    /// fewer parts than it asks: it must count in word 7.
    #[test]
    #[ignore = "requires a D3D12 device"]
    fn check_mode_counts_records_past_their_parts_on_hardware() {
        use super::record_passes;
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("D3D12CreateDevice failed");
        let device = device.expect("D3D12 device");
        let clamp = make_for(&device).expect("compile clamp pipeline");
        let make_shared = |bytes: u64| -> (ID3D12Resource, *mut u32) {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut buf: Option<ID3D12Resource> = None;
            let mut ptr = std::ptr::null_mut();
            // SAFETY: plain creation and mapping of a CPU-accessible UAV buffer.
            unsafe {
                device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buf)
                    .expect("CreateCommittedResource failed");
                let b = buf.unwrap();
                b.Map(0, None, Some(&mut ptr)).expect("Map failed");
                std::ptr::write_bytes(ptr.cast::<u8>(), 0, bytes as usize);
                (b, ptr.cast::<u32>())
            }
        };
        // (x, y, z, parts) and whether word 7 counts it.
        let cases: [((u32, u32, u32, u32), u32); 6] = [
            ((115_200, 1, 1, 1), 1),
            ((115_200, 1, 1, 2), 0),
            ((57_600, 1, 1, 1), 0),
            ((200_000, 1, 1, 2), 1),
            ((200_000, 2, 1, 4), 1),
            ((65_535, 70_000, 1, 4), 1),
        ];
        let (src, src_p) = make_shared(256);
        let budgets: Vec<(ID3D12Resource, *mut u32)> = cases.iter().map(|_| make_shared(256)).collect();
        // SAFETY: 6 records of 3 dwords in a 256-byte mapped buffer.
        unsafe {
            for (i, ((x, y, z, _), _)) in cases.iter().enumerate() {
                *src_p.add(i * 3) = *x;
                *src_p.add(i * 3 + 1) = *y;
                *src_p.add(i * 3 + 2) = *z;
            }
        }
        // SAFETY: plain D3D12 command queue/list execution and fence sync.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .expect("CreateCommandQueue");
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("CreateCommandAllocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).expect("CreateCommandList");
            let src_gpu = src.GetGPUVirtualAddress();
            for (i, ((_, _, _, parts), _)) in cases.iter().enumerate() {
                let budget = budgets[i].0.GetGPUVirtualAddress();
                // The check's constants as `record_check` sets them (bit 3 is 8).
                let constants = [2u32, 12, *parts, (i * 12) as u32, 8, 0xabc0 + i as u32, super::PART];
                record_passes(&clamp, &list, budget, &[(src_gpu, src_gpu, budget, constants, 1)]);
            }
            list.Close().expect("Close");
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("CreateFence");
            let event = CreateEventW(None, false, false, None).expect("CreateEventW");
            queue.Signal(&fence, 1).expect("Signal");
            fence.SetEventOnCompletion(1, event).expect("SetEventOnCompletion");
            WaitForSingleObject(event, INFINITE);
            let _ = CloseHandle(event);
            for (i, (((x, ..), over), (_, p))) in cases.iter().zip(&budgets).enumerate() {
                assert_eq!(*p.add(7), *over, "case {i}: word 7");
                assert_eq!(*p.add(8), *x, "case {i}: word 8, the largest x");
                assert_eq!(*p.add(9), if *over == 1 { 0xabc0 + i as u32 } else { 0 }, "case {i}: word 9, the tag");
                assert_eq!(*p.add(0), 0, "case {i}: the check charges no budget");
            }
        }
    }

    #[test]
    fn split_4_parts_covers_native_4k_final_gather() {
        use super::{PART, PART_BYTES, SOURCE, SPLIT};
        assert_eq!(SPLIT, 4);
        assert_eq!(PART, 65_535);
        assert_eq!(u64::from(SPLIT) * PART_BYTES, 48);
        assert!(SOURCE.contains("static const uint SPLIT = 4;"));
        let max_groups = SPLIT * PART;
        assert_eq!(max_groups, 262_140);
        // Native 4K (3840x2160) has 240x135 = 32,400 16x16 tiles x 8 groups = 259,200 groups.
        let native_4k_groups = 32_400u32 * 8;
        assert!(native_4k_groups <= max_groups);
        let split_parts = |groups_x: u32| -> [u32; 4] {
            std::array::from_fn(|p| {
                let before = (p as u32) * PART;
                if groups_x > before { (groups_x - before).min(PART) } else { 0 }
            })
        };
        assert_eq!(split_parts(115_200), [65_535, 49_665, 0, 0]);
        assert_eq!(split_parts(native_4k_groups), [65_535, 65_535, 65_535, 62_595]);
        assert_eq!(split_parts(max_groups), [65_535, 65_535, 65_535, 65_535]);
    }

    /// `bounded` and the bound table search by halves: both lists must stay
    /// in order, and no program may be in both.
    #[test]
    fn split_and_bound_lists_are_sorted_and_disjoint() {
        use super::{BOUNDED, OVER};
        assert!(OVER.windows(2).all(|w| w[0].0 < w[1].0), "OVER out of order");
        assert!(BOUNDED.windows(2).all(|w| w[0].0 < w[1].0), "BOUNDED out of order");
        for (hash, _) in OVER {
            assert!(BOUNDED.binary_search_by(|(h, _)| (*h).cmp(hash)).is_err(), "{hash} in both");
        }
    }

    /// The trail map asks 65,536 groups in x at every size, one more than
    /// the host runs at once; the two in-scattering passes pass the limit
    /// at high render sizes. All three run in parts. After skuza-oss/vodka
    /// 9eaebdc (GPL-3.0-or-later).
    #[test]
    fn trail_and_in_scattering_passes_run_in_parts() {
        use super::{OVER, bounded};
        for hash in ["0f303afc7d91c03a", "1a90e86251be0059", "731a39171b568298"] {
            assert!(OVER.binary_search_by(|(h, _)| (*h).cmp(hash)).is_ok(), "{hash}");
            assert_eq!(bounded(hash), None, "{hash}");
        }
        // The trail map's whole dispatch fits the parts: one full, one group.
        assert!(65_536 <= super::SPLIT * super::PART);
    }

    /// `REVIVE_SMART_SPLIT`: the parts a record can need at a size, from
    /// the kinds' arithmetic.
    #[test]
    fn smart_split_parts_follow_the_render_size() {
        use super::{OverKind, SPLIT, parts_for, parts_needed};
        // 2560x1440: 57,600 groups of 8x8 and of 16x16x4 (one part, no
        // clamp), 115,200 of the final gather (two).
        assert_eq!(parts_needed(OverKind::Tile8x8, (2560, 1440)), None);
        assert_eq!(parts_needed(OverKind::Tile16x16x4, (2560, 1440)), None);
        assert_eq!(parts_needed(OverKind::Tile16x16x8, (2560, 1440)), Some(2));
        // 3840x2160: 129,600 and 259,200 groups.
        assert_eq!(parts_for(OverKind::Tile8x8, 3840, 2160), 2);
        assert_eq!(parts_for(OverKind::Tile16x16x4, 3840, 2160), 2);
        assert_eq!(parts_for(OverKind::Tile16x16x8, 3840, 2160), 4);
        // 1920x1080: the final gather's 65,280 fit one part.
        assert_eq!(parts_needed(OverKind::Tile16x16x8, (1920, 1080)), None);
        // TrailMap (65,536 fixed) needs 2 parts at every resolution, not 4.
        assert_eq!(parts_for(OverKind::Fixed(65_536), 0, 0), 2);
        assert_eq!(parts_for(OverKind::Fixed(65_536), 3840, 2160), 2);
        // Per-shader native 1D fit across legacy (65,535), 131,072, and 262,144+ limits.
        assert!(!super::fits_native_1d_for(OverKind::Tile8x8, (3840, 2160), 65_535));
        assert!(super::fits_native_1d_for(OverKind::Tile8x8, (3840, 2160), 131_072));
        assert!(super::fits_native_1d_for(OverKind::Tile16x16x4, (3840, 2160), 131_072));
        assert!(super::fits_native_1d_for(OverKind::Fixed(65_536), (3840, 2160), 131_072));
        assert!(!super::fits_native_1d_for(OverKind::Tile16x16x8, (3840, 2160), 131_072));
        assert!(super::fits_native_1d_for(OverKind::Tile16x16x8, (3840, 2160), 262_144));
        assert!(super::fits_native_1d_for(OverKind::ByContent, (3840, 2160), 262_144));
        // An unknown size, a pass by content, or one past every part keeps
        // every part.
        assert_eq!(parts_needed(OverKind::Tile8x8, (0, 0)), Some(SPLIT));
        assert_eq!(parts_needed(OverKind::ByContent, (640, 360)), Some(SPLIT));
        assert_eq!(parts_for(OverKind::Tile16x16x8, 8192, 8192), SPLIT);
    }

    /// The largest size grows each side on its own and never shrinks.
    #[test]
    fn largest_render_size_only_grows_per_side() {
        use super::{LARGEST_SIZE, note_render_size};
        use std::sync::atomic::Ordering::Relaxed;
        let side = || {
            let v = LARGEST_SIZE.load(Relaxed);
            ((v >> 32) as u32, v as u32)
        };
        // Sizes past any other test's, so a test that runs alongside sees
        // nothing smaller.
        note_render_size(20_000, 10_000);
        note_render_size(10_000, 30_000);
        assert_eq!(side(), (20_000, 30_000));
        note_render_size(640, 360);
        assert_eq!(side(), (20_000, 30_000));
    }

    /// `REVIVE_SMART_SPLIT` is on by default (`on_unless_off`); turning it
    /// off keeps every part for [`OVER`] programs, while non-[`OVER`] programs
    /// are never trimmed by it.
    #[test]
    fn split_parts_defaults_to_every_part() {
        use super::{SMART_SPLIT_TEST, SPLIT, smart_split, split_parts};
        if vx_core::switch::on_unless_off("REVIVE_SMART_SPLIT") {
            assert!(smart_split());
        }
        SMART_SPLIT_TEST.with(|c| c.set(Some(false)));
        let off_val = split_parts("2dc364df5d3278b8");
        SMART_SPLIT_TEST.with(|c| c.set(None));
        assert_eq!(off_val, Some(SPLIT));
        assert_eq!(split_parts("0000000000000000"), Some(SPLIT));
    }

    #[test]
    fn clamp_indirect_policy_defaults_to_nvidia_only() {
        use super::{
            CLAMP_INDIRECT_TEST, ClampIndirectMode, PART, clamp_indirect_enabled,
            parse_clamp_indirect, should_clamp_unsplit, validate_layout,
        };
        for auto in [None, Some(""), Some("  "), Some("auto"), Some("AUTO"), Some(" Auto ")] {
            assert_eq!(
                parse_clamp_indirect(auto, true),
                Ok(ClampIndirectMode::Auto),
                "{auto:?} nvidia"
            );
            assert_eq!(
                parse_clamp_indirect(auto, false),
                Ok(ClampIndirectMode::Off),
                "{auto:?} non-nvidia"
            );
        }
        for on in ["1", "on", "ON", "true", "TRUE", "yes", " Yes "] {
            assert_eq!(parse_clamp_indirect(Some(on), true), Ok(ClampIndirectMode::Auto), "{on:?}");
            assert_eq!(
                parse_clamp_indirect(Some(on), false),
                Ok(ClampIndirectMode::Auto),
                "{on:?}"
            );
        }
        for all in ["all", "ALL", "2", "full", " Full "] {
            assert_eq!(parse_clamp_indirect(Some(all), true), Ok(ClampIndirectMode::All), "{all:?}");
            assert_eq!(
                parse_clamp_indirect(Some(all), false),
                Ok(ClampIndirectMode::All),
                "{all:?}"
            );
        }
        for off in ["0", "off", "OFF", "false", "FALSE", "no", " No "] {
            assert_eq!(parse_clamp_indirect(Some(off), true), Ok(ClampIndirectMode::Off), "{off:?}");
            assert_eq!(
                parse_clamp_indirect(Some(off), false),
                Ok(ClampIndirectMode::Off),
                "{off:?}"
            );
        }
        assert_eq!(parse_clamp_indirect(Some("bogus"), true), Err("bogus"));

        CLAMP_INDIRECT_TEST.with(|c| c.set(Some(ClampIndirectMode::Auto)));
        assert!(clamp_indirect_enabled());
        // `DRAW` (0), `INDEXED` (1), and `MESH` (10) always clamp in `Auto`.
        assert!(should_clamp_unsplit(0, 1, false));
        assert!(should_clamp_unsplit(1, 1, false));
        assert!(should_clamp_unsplit(10, 1, false));
        assert!(should_clamp_unsplit(10, 64, true));
        // Single-record uncounted compute dispatches (`kind == 2, max == 1, !has_count`)
        // skip redundant clamping in `Auto` (`OVER` dispatches still go through `bound_split`),
        // whereas multi-record or counted compute dispatches clamp.
        assert!(!should_clamp_unsplit(2, 1, false));
        assert!(should_clamp_unsplit(2, 2, false));
        assert!(should_clamp_unsplit(2, 1, true));

        CLAMP_INDIRECT_TEST.with(|c| c.set(Some(ClampIndirectMode::All)));
        assert!(clamp_indirect_enabled());
        assert!(should_clamp_unsplit(2, 1, false));

        CLAMP_INDIRECT_TEST.with(|c| c.set(Some(ClampIndirectMode::Off)));
        assert!(!clamp_indirect_enabled());
        assert!(!should_clamp_unsplit(10, 64, true));
        CLAMP_INDIRECT_TEST.with(|c| c.set(None));

        // Guard `Dispatch(records.div_ceil(64), 1, 1)` against > 65,535 groups.
        assert!(validate_layout((10, 12, PART * 64), 0, None).is_some());
        assert!(validate_layout((10, 12, PART * 64 + 1), 0, None).is_none());
    }

    #[test]
    #[ignore = "requires a D3D12 device"]
    fn clamp_shader_sanitizes_nvidia_sentinels_tail_slots_and_execute_indirect() {
        use super::{NO_BUDGET, PART, WRITE_COUNT, record_clamp_at_max1d};
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("D3D12CreateDevice failed");
        let device = device.expect("D3D12 device");
        let clamp = make_for(&device).expect("compile clamp pipeline");

        let make_shared = |bytes: u64, fill: u8| -> (ID3D12Resource, *mut u32) {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut buf: Option<ID3D12Resource> = None;
            let mut ptr = std::ptr::null_mut();
            // SAFETY: plain creation and mapping of a CPU-accessible UAV buffer.
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut buf,
                    )
                    .expect("CreateCommittedResource failed");
                let b = buf.unwrap();
                b.Map(0, None, Some(&mut ptr)).expect("Map failed");
                std::ptr::write_bytes(ptr.cast::<u8>(), fill, bytes as usize);
                (b, ptr.cast::<u32>())
            }
        };

        // Case A: DrawIndexed (kind 1, stride 20 = 5 words), 6 max records, count = 3.
        // Pre-fill dst with 0xAB to simulate stale scratch memory from prior recordings.
        let (idx_src, idx_src_p) = make_shared(256, 0xFF);
        let (idx_dst, idx_dst_p) = make_shared(256, 0xAB);
        let (idx_cnt, idx_cnt_p) = make_shared(64, 0);
        let (idx_budget, idx_budget_p) = make_shared(256, 0);
        let neg_base = (-42i32) as u32;
        // SAFETY: writing 6 * 5 = 30 dwords into 256-byte mapped buffer.
        unsafe {
            *idx_cnt_p = 3;
            *idx_cnt_p.add(1) = u32::MAX;
            let r0 = [360u32, 2, 1200, neg_base, 5];
            let r1 = [u32::MAX; 5];
            let r2 = [0u32, u32::MAX, u32::MAX, 0, u32::MAX];
            for (i, rec) in [r0, r1, r2].into_iter().enumerate() {
                for (w, val) in rec.into_iter().enumerate() {
                    *idx_src_p.add(i * 5 + w) = val;
                }
            }
        }

        // Case B: DispatchMesh (kind 10, stride 12 = 3 words), 6 max records, count = 4.
        let (m_src, m_src_p) = make_shared(256, 0xFF);
        let (m_dst, m_dst_p) = make_shared(256, 0xAB);
        let (m_cnt, m_cnt_p) = make_shared(64, 0);
        let (m_budget, m_budget_p) = make_shared(256, 0);
        // SAFETY: writing 4 * 3 = 12 dwords into 256-byte mapped buffer.
        unsafe {
            *m_cnt_p = 4;
            let recs = [
                [24u32, 1, 1],
                [0, 1, 1],
                [12, u32::MAX, 1],
                [u32::MAX, u32::MAX, u32::MAX],
            ];
            for (i, rec) in recs.into_iter().enumerate() {
                for (w, val) in rec.into_iter().enumerate() {
                    *m_src_p.add(i * 3 + w) = val;
                }
            }
        }

        // Case C: Compute Dispatch (kind 2, stride 12 = 3 words) under legacy 65,535
        // and D3D12_OPTIONS22 262,144 Max1DDispatchSize.
        let (cs_src, cs_src_p) = make_shared(256, 0);
        let (cs_dst_legacy, cs_dst_legacy_p) = make_shared(256, 0xAB);
        let (cs_dst_wide, cs_dst_wide_p) = make_shared(256, 0xAB);
        let (cs_budget, _) = make_shared(256, 0);
        // SAFETY: writing 3 * 3 = 9 dwords into 256-byte mapped buffer.
        unsafe {
            let recs = [
                [u32::MAX, 1u32, 1],
                [115_200, 1, 1],
                [32, 16, 1],
            ];
            for (i, rec) in recs.into_iter().enumerate() {
                for (w, val) in rec.into_iter().enumerate() {
                    *cs_src_p.add(i * 3 + w) = val;
                }
            }
        }

        let noop_cs = b"[numthreads(1, 1, 1)] void main() {}\0";
        let mut noop_blob: Option<ID3DBlob> = None;
        // SAFETY: static source bytes and null-terminated entry/profile literals.
        unsafe {
            D3DCompile(
                noop_cs.as_ptr().cast(),
                noop_cs.len() - 1,
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut noop_blob,
                None,
            )
            .expect("compile noop cs");
        }
        let noop_blob = noop_blob.unwrap();

        // SAFETY: D3D12 queue/list execution, barriers, ExecuteIndirect, and fence wait.
        unsafe {
            let empty_root = crate::host::root_signature_from_params(&device, &[])
                .expect("empty root sig");
            let noop_pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&empty_root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: noop_blob.GetBufferPointer(),
                        BytecodeLength: noop_blob.GetBufferSize(),
                    },
                    ..Default::default()
                })
                .expect("CreateComputePipelineState");
            let arg_desc = D3D12_INDIRECT_ARGUMENT_DESC {
                Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH,
                ..Default::default()
            };
            let sig_desc = D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: 12,
                NumArgumentDescs: 1,
                pArgumentDescs: &arg_desc,
                NodeMask: 0,
            };
            let mut dispatch_sig: Option<ID3D12CommandSignature> = None;
            device
                .CreateCommandSignature(&sig_desc, None, &mut dispatch_sig)
                .expect("CreateCommandSignature");
            let dispatch_sig = dispatch_sig.unwrap();

            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("CreateCommandQueue");
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .expect("CreateCommandAllocator");
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .expect("CreateCommandList");

            assert!(record_clamp_at_max1d(
                &clamp,
                &list,
                (&idx_dst, 0),
                idx_budget.GetGPUVirtualAddress(),
                (&idx_src, 0),
                Some((&idx_cnt, 0)),
                (1, 20, 6),
                WRITE_COUNT,
                PART,
            ));
            assert!(record_clamp_at_max1d(
                &clamp,
                &list,
                (&idx_dst, 128),
                idx_budget.GetGPUVirtualAddress(),
                (&idx_src, 0),
                Some((&idx_cnt, 4)),
                (1, 20, 4),
                WRITE_COUNT,
                PART,
            ));
            assert!(record_clamp_at_max1d(
                &clamp,
                &list,
                (&m_dst, 0),
                m_budget.GetGPUVirtualAddress(),
                (&m_src, 0),
                Some((&m_cnt, 0)),
                (10, 12, 6),
                WRITE_COUNT,
                PART,
            ));
            assert!(record_clamp_at_max1d(
                &clamp,
                &list,
                (&cs_dst_legacy, 0),
                cs_budget.GetGPUVirtualAddress(),
                (&cs_src, 0),
                Some((&idx_cnt, 4)),
                (2, 12, 3),
                WRITE_COUNT,
                PART,
            ));
            assert!(record_clamp_at_max1d(
                &clamp,
                &list,
                (&cs_dst_wide, 0),
                cs_budget.GetGPUVirtualAddress(),
                (&cs_src, 0),
                None,
                (2, 12, 3),
                0,
                262_144,
            ));

            let default_heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let scratch_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 256,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut exec_scratch: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &default_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &scratch_desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut exec_scratch,
                )
                .expect("CreateCommittedResource DEFAULT scratch");
            let exec_scratch = exec_scratch.unwrap();
            assert!(record_clamp_at_max1d(
                &clamp,
                &list,
                (&exec_scratch, 0),
                exec_scratch.GetGPUVirtualAddress(),
                (&cs_src, 0),
                Some((&idx_cnt, 4)),
                (2, 12, 3),
                WRITE_COUNT | NO_BUDGET,
                PART,
            ));
            let list7: ID3D12GraphicsCommandList7 = list.cast().expect("ID3D12GraphicsCommandList7");
            let global_barrier = D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                SyncAfter: D3D12_BARRIER_SYNC_EXECUTE_INDIRECT,
                AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                AccessAfter: D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT,
            };
            let group = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &global_barrier },
            };
            list7.Barrier(&[group]);
            list.SetComputeRootSignature(&empty_root);
            list.SetPipelineState(&noop_pso);
            list.ExecuteIndirect(&dispatch_sig, 3, &exec_scratch, 0, Some(&exec_scratch), 36);

            list.Close().expect("Close");
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("CreateFence");
            let event = CreateEventW(None, false, false, None).expect("CreateEventW");
            queue.Signal(&fence, 1).expect("Signal");
            fence.SetEventOnCompletion(1, event).expect("SetEventOnCompletion");
            WaitForSingleObject(event, INFINITE);
            let _ = CloseHandle(event);
            device.GetDeviceRemovedReason().expect("device must stay healthy");

            let read5 = |p: *const u32, idx: usize| -> [u32; 5] {
                std::array::from_fn(|w| *p.add(idx * 5 + w))
            };
            assert_eq!(read5(idx_dst_p, 0), [360, 2, 1200, neg_base, 5]);
            assert_eq!(read5(idx_dst_p, 1), [0; 5]);
            assert_eq!(read5(idx_dst_p, 2), [0; 5]);
            for tail in 3..6 {
                assert_eq!(read5(idx_dst_p, tail), [0; 5], "inactive tail record {tail} zeroed");
            }
            assert_eq!(*idx_dst_p.add(6 * 5), 3);
            assert_eq!(*idx_dst_p.add(128 / 4 + 4 * 5), 4);
            assert_eq!(*idx_budget_p.add(5), 2 + 3);

            let read3 = |p: *const u32, idx: usize| -> [u32; 3] {
                std::array::from_fn(|w| *p.add(idx * 3 + w))
            };
            assert_eq!(read3(m_dst_p, 0), [24, 1, 1]);
            assert_eq!(read3(m_dst_p, 1), [0, 1, 1]);
            assert_eq!(read3(m_dst_p, 2), [0, 0, 0]);
            assert_eq!(read3(m_dst_p, 3), [0, 0, 0]);
            for tail in 4..6 {
                assert_eq!(read3(m_dst_p, tail), [0, 0, 0], "inactive mesh tail {tail} zeroed");
            }
            assert_eq!(*m_dst_p.add(6 * 3), 4);
            assert_eq!(*m_budget_p.add(5), 2);

            assert_eq!(read3(cs_dst_legacy_p, 0), [0, 0, 0]);
            assert_eq!(read3(cs_dst_legacy_p, 1), [0, 0, 0]);
            assert_eq!(read3(cs_dst_legacy_p, 2), [32, 16, 1]);
            assert_eq!(*cs_dst_legacy_p.add(3 * 3), 3);

            assert_eq!(read3(cs_dst_wide_p, 0), [0, 0, 0]);
            assert_eq!(read3(cs_dst_wide_p, 1), [115_200, 1, 1]);
            assert_eq!(read3(cs_dst_wide_p, 2), [32, 16, 1]);
        }
    }
}
