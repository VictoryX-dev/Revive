//! `VICTORYX_QUAD_DERIVS` (`lower.rs` `Lower::fine_derivative`): a pixel program's difference
//! of two DPP quad reads of one value that is its fine derivative in every lane is lowered as
//! DXIL's DerivFineX/DerivFineY, and only such a difference.
//!
//! The program (wave32, position x and y in v0 and v1): v2 is a hash of the pixel's position
//! whose exponent is cleared in some columns of quads (denormals and zeros) and set in some
//! rows (infinities and NaNs); then
//!
//! - `v_mov_b32_dpp v4, v2 quad_perm:[0,0,2,2]`, `v_sub_f32_dpp v5, v2, v4 quad_perm:[1,1,3,3]`
//!   (right minus left of each row of the quad: across x);
//! - `v_mov_b32_dpp v6, v2 quad_perm:[0,1,0,1]`, `v_sub_f32_dpp v7, v2, v6 quad_perm:[2,3,2,3]`
//!   (bottom minus top of each column: across y);
//! - `exp mrt0 v5, v7, v2, v2 done vm` to an unsigned target, so the bits come back as made.
//!
//! The CPU tests count the derivatives the lowering makes; the GPU test (ignored: it needs the
//! card) draws the program with the switch off and on and compares every bit.

use super::container::SigElement;
use super::lower;
use crate::native::{HwStage, NativeProgram, StageIo};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;
/// Source operand codes: an inline constant, a VGPR, a literal dword after the instruction,
/// DPP16 (a dword after the instruction).
const fn inline(n: u32) -> u32 {
    128 + n
}
const V: u32 = 256;
const LITERAL: u32 = 0xFF;
const DPP: u32 = 0xFA;

const V_MOV_B32: u32 = 0x01;
const V_CVT_U32_F32: u32 = 0x07;
const V_SUB_F32: u32 = 0x04;
const V_SUBREV_F32: u32 = 0x05;
const V_MUL_U32_U24: u32 = 0x0B;
const V_LSHRREV_B32: u32 = 0x16;
const V_LSHLREV_B32: u32 = 0x1A;
const V_AND_B32: u32 = 0x1B;
const V_OR_B32: u32 = 0x1C;
const V_XOR_B32: u32 = 0x1D;

const fn vop1(op: u32, vdst: u32, src0: u32) -> u32 {
    0x7E00_0000 | vdst << 17 | op << 9 | src0
}
const fn vop2(op: u32, vdst: u32, src0: u32, vsrc1: u32) -> u32 {
    op << 25 | vdst << 17 | (vsrc1 & 0xFF) << 9 | src0
}
/// The DPP16 dword: `src0` (a VGPR) read through the quad permutation `pick`, every row and
/// bank written.
const fn dpp(src0: u32, pick: [u32; 4]) -> u32 {
    let ctrl = pick[0] | pick[1] << 2 | pick[2] << 4 | pick[3] << 6;
    src0 | ctrl << 8 | 0xF << 24 | 0xF << 28
}

/// One difference of the program: `v_mov_b32_dpp` of v2 by `moved` into `tmp`, then `op`
/// (`v_sub_f32` or `v_subrev_f32`) of v2 by `read` and `tmp` into `dst`.
struct Difference {
    op: u32,
    moved: [u32; 4],
    read: [u32; 4],
}

const ACROSS_X: Difference = Difference { op: V_SUB_F32, moved: [0, 0, 2, 2], read: [1, 1, 3, 3] };
const ACROSS_Y: Difference = Difference { op: V_SUB_F32, moved: [0, 1, 0, 1], read: [2, 3, 2, 3] };

/// The module's program with these two differences.
fn program(x: &Difference, y: &Difference) -> Vec<u32> {
    let mut w = vec![
        vop1(V_CVT_U32_F32, 0, V),
        vop1(V_CVT_U32_F32, 1, V + 1),
        // v2 = a hash of x and y
        vop2(V_MUL_U32_U24, 2, LITERAL, 0),
        0x009E_3779,
        vop2(V_MUL_U32_U24, 3, LITERAL, 1),
        0x0085_EBCA,
        vop2(V_XOR_B32, 2, V + 2, 3),
        vop2(V_LSHRREV_B32, 3, inline(15), 2),
        vop2(V_XOR_B32, 2, V + 2, 3),
        vop2(V_MUL_U32_U24, 3, LITERAL, 2),
        0x00C2_B2AE,
        vop2(V_XOR_B32, 2, V + 2, 3),
        // exponent bits 30..24 cleared where x & 4 (denormals, zeros, tiny numbers)
        vop2(V_LSHRREV_B32, 3, inline(2), 0),
        vop2(V_AND_B32, 3, inline(1), 3),
        vop2(V_MUL_U32_U24, 3, LITERAL, 3),
        0x007F_0000,
        vop2(V_LSHLREV_B32, 3, inline(8), 3),
        vop2(V_XOR_B32, 3, 193, 3), // -1 ^ v3
        vop2(V_AND_B32, 2, V + 2, 3),
        // the exponent set where y & 4 (infinities, NaNs)
        vop2(V_LSHRREV_B32, 3, inline(2), 1),
        vop2(V_AND_B32, 3, inline(1), 3),
        vop2(V_MUL_U32_U24, 3, LITERAL, 3),
        0x007F_8000,
        vop2(V_LSHLREV_B32, 3, inline(8), 3),
        vop2(V_OR_B32, 2, V + 2, 3),
    ];
    for (d, tmp, dst) in [(x, 4, 5), (y, 6, 7)] {
        w.extend([vop1(V_MOV_B32, tmp, DPP), dpp(2, d.moved), vop2(d.op, dst, DPP, tmp), dpp(2, d.read)]);
    }
    // exp mrt0 v5, v7, v2, v2 done vm
    w.extend([0xF800_180F, 0x0202_0705, S_ENDPGM]);
    w
}

/// `words` as a pixel program, lowered with `VICTORYX_QUAD_DERIVS` `on` or off; with the names
/// of the DXIL operations it made.
fn lower_ps(words: &[u32], on: bool) -> (lower::Lowered, Vec<String>) {
    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 8,
        layout: Vec::new(),
        used: Vec::new(),
        io: StageIo::Ps {
            inputs: Vec::new(),
            input_addr: 1 << 8 | 1 << 9, // position x in v0, y in v1
            db_shader_control: 0,
            cb_shader_mask: 0xF,
            patches: Vec::new(),
        },
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let element = |name: &str, kind, comp, interp, usage| SigElement {
        name: name.into(),
        index: 0,
        kind,
        comp,
        interp,
        row: Some(0),
        col: 0,
        cols: 4,
        usage,
        half: false,
    };
    lower::TEST_QUAD_DERIVS.set(Some(on));
    let (lowered, made) = super::shader::recording(|| {
        lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: vec![element("SV_Position", 3, 9, 4, 0)],
            outputs: vec![element("SV_Target", 16, 5, 0, 15)],
            prims: Vec::new(),
            mesh_stride: 0,
        })
    });
    lower::TEST_QUAD_DERIVS.set(None);
    (lowered.expect("lower"), made)
}

/// The DXIL unary float operations (the derivatives among them) lowering `x` and `y` made with
/// the switch on, less those it made with it off.
fn derivatives(x: &Difference, y: &Difference) -> usize {
    let words = program(x, y);
    let unary = |on| lower_ps(&words, on).1.iter().filter(|n| *n == "unary.f32").count();
    let (on, off) = (unary(true), unary(false));
    assert!(on >= off, "on {on}, off {off}");
    on - off
}

#[test]
fn the_fine_patterns_alone_are_derivatives() {
    let fine = |minuend, subtrahend| lower::fine_derivative_op(minuend, subtrahend);
    assert_eq!(fine([1, 1, 3, 3], [0, 0, 2, 2]), Some(85));
    assert_eq!(fine([2, 3, 2, 3], [0, 1, 0, 1]), Some(86));
    // reversed: b - a is +0 where -(a - b) is -0
    assert_eq!(fine([0, 0, 2, 2], [1, 1, 3, 3]), None);
    assert_eq!(fine([0, 1, 0, 1], [2, 3, 2, 3]), None);
    // coarse: one row or column for the whole quad
    assert_eq!(fine([1, 1, 1, 1], [0, 0, 0, 0]), None);
    assert_eq!(fine([3, 3, 3, 3], [2, 2, 2, 2]), None);
    assert_eq!(fine([2, 2, 2, 2], [0, 0, 0, 0]), None);
    // a lane's own value is not its neighbour's
    assert_eq!(fine([1, 1, 3, 3], [0, 1, 2, 3]), None);
    assert_eq!(fine([1, 0, 3, 2], [0, 1, 2, 3]), None);
}

#[test]
fn fine_differences_of_quad_reads_become_derivatives() {
    assert_eq!(derivatives(&ACROSS_X, &ACROSS_Y), 2);
    // v_subrev_f32: v4 - v2 read by the DPP pattern
    let rev_x = Difference { op: V_SUBREV_F32, moved: [1, 1, 3, 3], read: [0, 0, 2, 2] };
    let rev_y = Difference { op: V_SUBREV_F32, moved: [2, 3, 2, 3], read: [0, 1, 0, 1] };
    assert_eq!(derivatives(&rev_x, &rev_y), 2);
}

#[test]
fn other_differences_of_quad_reads_stay_subtractions() {
    let coarse = Difference { op: V_SUB_F32, moved: [0, 0, 0, 0], read: [1, 1, 1, 1] };
    let reversed = Difference { op: V_SUB_F32, moved: [1, 1, 3, 3], read: [0, 0, 2, 2] };
    let own = Difference { op: V_SUB_F32, moved: [0, 1, 2, 3], read: [1, 1, 3, 3] };
    assert_eq!(derivatives(&coarse, &reversed), 0);
    assert_eq!(derivatives(&own, &coarse), 0);
    // nothing to fold: the switch changes no byte of the translation
    let words = program(&coarse, &reversed);
    assert_eq!(lower_ps(&words, true).0.dxil, lower_ps(&words, false).0.dxil);
}

#[cfg(windows)]
mod gpu {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::core::Interface;

    use super::super::bitcode::{Attr, Term, pred};
    use super::super::buffer_tests::gpu::{ONE_AT_A_TIME, buffer, device, transition};
    use super::super::container::SigElement;
    use super::super::host::Host;
    use super::super::{HostShader, validator};
    use super::{ACROSS_X, ACROSS_Y, lower_ps, program};
    use crate::native::HwStage;

    /// The target's side in pixels.
    const SIDE: u32 = 128;

    fn host_shader(stage: HwStage, dxil: Vec<u8>) -> HostShader {
        HostShader {
            stage,
            dxil,
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            direct_constants: Vec::new(),
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
            promoted_table_srvs: Vec::new(),
            promoted_bundle: 0,
            promoted_samplers: Vec::new(),
            promoted_table_uavs: Vec::new(),
            raw_uav_shift_base: 0,
            packed_shifts: false,
        }
    }

    /// A vertex shader of one triangle, the top left half of the target (vertices 0, 1, 2 at
    /// the top left, top right and bottom left corners): the quads along its diagonal have
    /// helper lanes.
    fn triangle_vs() -> HostShader {
        let mut s = super::super::shader::Shader::new(false);
        let b = s.entry;
        s.inputs = vec![SigElement {
            name: "SV_VertexID".into(),
            index: 0,
            kind: 1,
            comp: 5,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        }];
        let (i32t, void) = (s.t.i32, s.t.void);
        let args = [s.m.i32(0), s.m.i32(0), s.m.i8(0), s.m.undef(i32t)];
        let id = s.op(b, "loadInput.i32", Attr::ReadNone, i32t, 4, &args);
        let (one, two) = (s.m.i32(1), s.m.i32(2));
        let (plus, minus, zero) = (s.m.f32(1f32.to_bits()), s.m.f32((-1f32).to_bits()), s.m.f32(0));
        let right = s.m.cmp(b, pred::EQ, id, one);
        let bottom = s.m.cmp(b, pred::EQ, id, two);
        let x = s.m.select(b, right, plus, minus);
        let y = s.m.select(b, bottom, minus, plus);
        for (col, v) in [x, y, zero, plus].into_iter().enumerate() {
            let args = [s.m.i32(0), s.m.i32(0), s.m.i8(col as u8), v];
            s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &args);
        }
        s.outputs = vec![SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        }];
        s.m.terminate(b, Term::Ret);
        host_shader(HwStage::Vs, s.finish())
    }

    fn pixel(on: bool) -> HostShader {
        let (l, _) = lower_ps(&program(&ACROSS_X, &ACROSS_Y), on);
        assert!(l.root_cbvs.is_empty() && l.root_srvs.is_empty() && l.root_uavs.is_empty(), "no root views");
        let mut copy = l.dxil.clone();
        validator::Validator::load(validator::Validator::default_path().as_deref())
            .expect("dxil.dll")
            .validate(&mut copy)
            .expect("DXIL validation failed");
        let mut ps = host_shader(HwStage::Ps, l.dxil);
        ps.user_data = l.user_data;
        ps
    }

    /// Draws the triangle with `ps` into a cleared `SIDE` x `SIDE` target of four unsigned
    /// dwords a pixel; the target's dwords, row by row.
    fn draw(host: &Host, vs: &HostShader, ps: &HostShader) -> Result<Vec<u32>, String> {
        let (root, pso) = host.pipeline(vs, ps)?;
        let device = &host.device;
        let e = |e: windows::core::Error| e.to_string();
        let pitch = SIDE * 16;
        // SAFETY: D3D12 calls on live objects with valid descriptions; the list's resources
        // outlive its execution (waited for below).
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(e)?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(e)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(e)?;
            let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(SIDE),
                Height: SIDE,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32G32B32A32_UINT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let mut target: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &props,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    None,
                    &mut target,
                )
                .map_err(e)?;
            let target = target.ok_or_else(|| "no render target".to_owned())?;
            let rtvs: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    NodeMask: 0,
                })
                .map_err(e)?;
            let rtv = rtvs.GetCPUDescriptorHandleForHeapStart();
            device.CreateRenderTargetView(&target, None, rtv);
            let back =
                buffer(device, u64::from(pitch * SIDE), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            list.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 0.0], None);
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            let side = SIDE as f32;
            let viewport = D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: side,
                Height: side,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            list.RSSetViewports(&[viewport]);
            list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: SIDE as i32, bottom: SIDE as i32 }]);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.SetGraphicsRootSignature(&root);
            list.SetPipelineState(&pso);
            // user data of the vertex stage (parameter 0) and the pixel stage (1): zeros
            for (param, s) in [vs, ps].into_iter().enumerate() {
                let ud = vec![0u32; s.user_data_dwords().max(1) as usize];
                list.SetGraphicsRoot32BitConstants(param as u32, ud.len() as u32, ud.as_ptr().cast(), 0);
            }
            list.DrawInstanced(3, 1, 0, 0);
            list.ResourceBarrier(&[transition(
                &target,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&back),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R32G32B32A32_UINT,
                            Width: SIDE,
                            Height: SIDE,
                            Depth: 1,
                            RowPitch: pitch,
                        },
                    },
                },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&target),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            list.Close().map_err(e)?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(e)?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(e)?;
            queue.Signal(&fence, 1).map_err(e)?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(err) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {err}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the draw did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(e)?;
            let out = std::slice::from_raw_parts(p.cast::<u32>(), (pitch * SIDE / 4) as usize).to_vec();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    /// Every bit of both derivatives the same with `VICTORYX_QUAD_DERIVS` as without, on the
    /// card and on WARP: `cargo test --release -p vx-shader --lib quad_derivs -- --ignored
    /// --nocapture`. A run that passes on the host's card is what the switch waits for. On an
    /// RX 9070 XT (and WARP) it fails: NaN results differ in sign and payload (WARP: also the
    /// sign of some zeros); every finite result is the same.
    #[test]
    #[ignore = "runs on the host GPU and WARP"]
    fn derivatives_match_the_quad_read_differences_bit_for_bit() {
        let vs = triangle_vs();
        let (before, after) = (pixel(false), pixel(true));
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let mut ran = 0;
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {label} device ({e}); skipped");
                    continue;
                }
            };
            let old = draw(&host, &vs, &before).unwrap_or_else(|e| panic!("{label}: {e}"));
            let new = draw(&host, &vs, &after).unwrap_or_else(|e| panic!("{label}: {e}"));
            let (mut drawn, mut special) = (0, 0);
            for (k, (o, n)) in old.chunks(4).zip(new.chunks(4)).enumerate() {
                let (x, y) = (k as u32 % SIDE, k as u32 / SIDE);
                assert_eq!(o[..2], n[..2], "{label}: pixel ({x}, {y}) value {:08x}: d/dx, d/dy", o[2]);
                if o[2] != 0 {
                    drawn += 1;
                    let exponent = o[2] >> 23 & 0xFF;
                    special += usize::from(exponent == 0 || exponent == 0xFF);
                }
            }
            assert!(drawn > 0, "{label}: nothing drawn");
            eprintln!("{label}: {drawn} pixels, {special} of them denormal, zero, infinite or NaN; all the same");
            ran += 1;
        }
        assert!(ran > 0, "no SM 6.6 device");
    }
}
