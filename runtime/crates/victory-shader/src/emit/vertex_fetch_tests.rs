//! Synthetic vertex fetching and vertex shader output checked on D3D12.

use super::container::{self, SigElement};
use super::host::{Dispatch, Draw, Host, Root, Stride, View};
use super::intersect_tests::build_compute_shader;
use super::shader::{RAW_VIEWS_HERE, SLOT_STRIDES};
use crate::dxbc::{self, Container, FourCC};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};

/// A compute invocation performs vertex pulling independently of rasterization.
/// It loads a 16-bit index at StartIndex 1, adds BaseVertex 2, reads the
/// position through the heap's stride table and unpacks a 10:10:10:2 colour
/// from the same vertex. The two selectable streams use different strides.
#[test]
fn indexed_vertex_pull_uses_the_selected_stream_stride_and_packed_attribute() {
    let words = [
        0xBE82_0300u32, // s2 = table base (s0)
        0xBE83_0380,    // s3 = 0
        0xBE86_0301,    // s6 = view heap base (s1)
        0xBE87_0380,    // s7 = 0
        0x8F0C_8504,    // s_lshl_b32 s12, s4, 5 (selected slot's byte offset)
        0xF408_0203,
        0x1800_0000, // s_load_dwordx4 s[8:11], s[6:7], s12
        0xF408_0401,
        0xFA00_0000, // s_load_dwordx4 s[16:19], s[2:3], 0 (index stream)
        0xF408_0501,
        0xFA00_0040, // s_load_dwordx4 s[20:23], s[2:3], 64 (output)
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xE028_0006,
        0x8004_0300, // buffer_load_ushort v3, off, s[16:19], 0 offset:6
        0x4A06_0682, // v_add_nc_u32 v3, 2, v3
        0xE034_2004,
        0x8002_0403, // buffer_load_dwordx2 v[4:5], v3, s[8:11], 0 idxen offset:4
        0x340C_0605, // v_lshlrev_b32 v6, s5, v3 (record byte offset)
        0xE993_100C,
        0x8002_0806, // tbuffer_load_format_xyzw v[8:11], v6, s[8:11], 0 offen offset:12 format:50
        0xE074_0000,
        0x8005_0400, // buffer_store_dwordx2 v[4:5], off, s[20:23], 0
        0xE078_0008,
        0x8005_0800, // buffer_store_dwordx4 v[8:11], off, s[20:23], 0 offset:8
        0xBF81_0000, // s_endpgm
    ];
    let param = |root, slot, user_data, sgprs| RootParam {
        root,
        slot,
        user_data,
        sgprs,
        table_offset_dwords: 0,
        base_register: 0,
    };
    let table = |kind, table_offset_dwords| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 0,
        slot: 0,
    };
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 12,
        layout: vec![
            param(RootType::Table, 0, 0, 1),
            param(RootType::ResourceHeap, 0, 1, 1),
            param(RootType::Constants, 1, 4, 2),
        ],
        used: vec![table(ResourceType::Srv, 0), table(ResourceType::Uav, 16)],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 6 << 1,
            threads: [1, 1, 1],
        }),
        code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
    };
    let previous = RAW_VIEWS_HERE.replace(Some(4));
    let built = build_compute_shader(&native);
    RAW_VIEWS_HERE.set(previous);
    let (shader, _) = built.expect("the vertex fetch shader translates");
    assert_eq!(shader.root_srvs, [SLOT_STRIDES]);

    let strides = [0, 16, 0, 32];
    let positions = [[-0.5f32, 0.75], [1.25, -2.0]];
    let colors = [[0u32, 1023, 512, 2], [319, 0, 1023, 1]];
    let indices = [0xABCD_EF01, (2 << 16) | 9, (8 << 16) | 1];
    let stream = |stride_words: usize, position: [f32; 2], [r, g, b, a]: [u32; 4]| {
        let mut data = vec![0xBF80_0000; stride_words * 6];
        let vertex = &mut data[4 * stride_words..][..stride_words];
        vertex[1..3].copy_from_slice(&position.map(f32::to_bits));
        vertex[3] = r | g << 10 | b << 20 | a << 30;
        data
    };
    let near = stream(4, positions[0], colors[0]);
    let far = stream(8, positions[1], colors[1]);
    let decoy = [0u32; 48];
    let raw = |data| View::Buffer {
        data,
        stride: Stride::Raw,
    };
    let views = [
        raw(&decoy),
        raw(&decoy),
        View::RawUav(6),
        raw(&decoy),
        raw(&indices),
        raw(&near),
        View::RawUav(6),
        raw(&far),
    ];

    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut ran = 0;
    for (backend, warp) in [("hardware", false), ("WARP", true)] {
        let host = match Host::new(warp) {
            Ok(host) => host,
            Err(error) => {
                eprintln!("no SM 6.6 {backend} device ({error}); skipped");
                continue;
            }
        };
        let (root, pso) = host
            .compute_pipeline(&shader)
            .expect("vertex pull pipeline");
        for (case, selector) in [[1, 4], [3, 5]].into_iter().enumerate() {
            let mut user_data = vec![0; shader.user_data_dwords() as usize];
            for binding in &shader.user_data {
                user_data[binding.index as usize] = match (binding.root, binding.slot) {
                    (RootType::Table, 0) => 0,
                    (RootType::Constants, 1) => selector[binding.dword as usize],
                    _ => panic!("unexpected vertex pull binding {binding:?}"),
                };
            }
            let output = host
                .dispatch(
                    &root,
                    &pso,
                    &Dispatch {
                        roots: vec![
                            (0, Root::Constants(user_data)),
                            (
                                1,
                                Root::View {
                                    srv: true,
                                    data: strides.to_vec(),
                                },
                            ),
                        ],
                        views: &views,
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .unwrap_or_else(|e| panic!("{backend}: vertex pull dispatch failed: {e}"));
            let [r, g, b, a] = colors[case];
            let [x, y] = positions[case];
            let expected = [
                x,
                y,
                r as f32 / 1023.0,
                g as f32 / 1023.0,
                b as f32 / 1023.0,
                a as f32 / 3.0,
            ]
            .map(f32::to_bits);
            assert_eq!(
                output[0], [0; 6],
                "{backend}: output touched the original heap slot"
            );
            assert_eq!(
                output[1], expected,
                "{backend}: selected vertex stream {}",
                selector[0]
            );
        }
        ran += 1;
    }
    assert!(ran > 0, "no SM 6.6 device available");
}

/// VertexID 0, 1 and 2 become the three corners of a covering triangle.
/// A lost input or position export leaves at least part of the target blank.
#[test]
fn translated_vertex_positions_draw_the_expected_triangle() {
    use windows::Win32::Graphics::Direct3D12::D3D12_SHADER_VISIBILITY_VERTEX;

    let words = [
        0x3602_0081u32, // v_and_b32 v1, 1, v0 (vertex ID)
        0x3604_0082,    // v_and_b32 v2, 2, v0
        0x7E02_0D01,    // v_cvt_f32_u32 v1, v1
        0x7E04_0D02,    // v_cvt_f32_u32 v2, v2
        0x1002_02FF,
        4.0f32.to_bits(), // v_mul_f32 v1, 4.0, v1
        0x0602_02F3,      // v_add_f32 v1, -1.0, v1
        0x1004_04FF,
        2.0f32.to_bits(), // v_mul_f32 v2, 2.0, v2
        0x0604_04F3,      // v_add_f32 v2, -1.0, v2
        0x7E06_02F0,      // v_mov_b32 v3, 0.5 (z)
        0x7E08_02F2,      // v_mov_b32 v4, 1.0 (w)
        0xF800_08CF,
        0x0403_0201, // exp pos0 v1, v2, v3, v4 done
        0xBF81_0000, // s_endpgm
    ];
    let native = NativeProgram {
        stage: HwStage::Vs,
        wave64: false,
        vgprs: 5,
        layout: vec![],
        used: vec![],
        io: StageIo::Vs {
            inputs: vec![],
            outputs: vec![],
        },
        code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
    };
    let signature = container::signature(
        &[SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        }],
        false,
    );
    let bytes = dxbc::build(&[(FourCC::OSG1, &signature)]);
    let container = Container::parse(&bytes).unwrap();
    let p = crate::ir::build(&native.code, native.wave64, native.vgprs).unwrap();
    let st = crate::structure::structure(&p).unwrap();
    let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = crate::io::raise(&p, &native).unwrap();
    let vs =
        super::emit(&container, &native, &p, &st, &io, &res).expect("translate the vertex shader");
    let ps = super::tests::constant_color();

    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut ran = 0;
    for (backend, warp) in [("hardware", false), ("WARP", true)] {
        let host = match Host::new(warp) {
            Ok(host) => host,
            Err(error) => {
                eprintln!("no SM 6.6 {backend} device ({error}); skipped");
                continue;
            }
        };
        let root = host
            .root_signature_for(&[(&vs, D3D12_SHADER_VISIBILITY_VERTEX)])
            .unwrap();
        let pso = host
            .pipeline_with(&root, &vs.dxil, &ps)
            .expect("vertex graphics pipeline");
        let texels = host
            .draw(
                &root,
                &pso,
                &Draw {
                    roots: vec![],
                    textures: &[],
                    samplers: &[],
                    vertices: &[],
                    stride: 0,
                    size: (8, 8),
                    mesh_groups: 0,
                },
            )
            .unwrap_or_else(|e| panic!("{backend}: draw translated vertex positions: {e}"));
        assert_eq!(
            texels,
            [[1.0, 0.5, 0.25, 1.0]; 64],
            "{backend}: triangle coverage"
        );
        ran += 1;
    }
    assert!(ran > 0, "no SM 6.6 device available");
}
