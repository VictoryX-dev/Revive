//! Interpretation of generated packed values through typed 16-bit views.

use windows::Win32::Graphics::Dxgi::Common::*;

use super::host::{Dispatch, Host, Root, Stride, View};
use super::intersect_tests::build_compute_shader;
use super::shader::{SLOT_STRIDES, VIEW_INTEGER, VIEW_SIGNED, VIEW_UNORM16};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};

fn shader(heap_input: bool, store: bool) -> super::HostShader {
    let param = |root, slot, user_data| RootParam {
        root,
        slot,
        user_data,
        sgprs: 1,
        table_offset_dwords: 0,
        base_register: 0,
    };
    let resource = |kind, slot: u32| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: 8 * slot,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 4,
        slot: 0,
    };
    let mut layout = vec![param(RootType::Table, 0, 4)];
    let mut used = vec![resource(ResourceType::Uav, 2)];
    if heap_input {
        layout.push(param(RootType::ResourceHeap, 1, 6));
    } else {
        used.push(resource(ResourceType::Srv, 0));
    }
    if store {
        used.push(resource(ResourceType::Uav, 1));
    }
    let load_desc = |dst: u32, base: u32, offset: u32| {
        [0xF408_0000 | dst << 6 | base / 2, 0xFA00_0000 | offset]
    };
    let mut code = vec![0xBE85_0380, 0xBE87_0380]; // Zero high halves of both table bases.
    if heap_input {
        code.extend(load_desc(8, 6, 96));
    } else {
        code.extend(load_desc(8, 4, 0));
    }
    code.extend(load_desc(12, 4, 64));
    if store {
        code.extend(load_desc(16, 4, 32));
    }
    code.extend([
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xE20C_2000,
        0x8002_0200, // buffer_load_format_d16_xyzw v[2:3], v0, s[8:11], 0 idxen
        0xBF8C_0F70, // s_waitcnt vmcnt(0)
    ]);
    if store {
        code.extend([0xE21C_2000, 0x8004_0200]); // buffer_store_format_d16_xyzw v[2:3], v0, s[16:19], 0 idxen
    }
    code.extend([
        0x340C_0083, // v_lshlrev_b32 v6, 3, v0
        0xE074_1000,
        0x8003_0206, // buffer_store_dwordx2 v[2:3], v6, s[12:15], 0 offen
        0xBF81_0000, // s_endpgm
    ]);
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout,
        used,
        io: StageIo::Cs(ComputeIo {
            rsrc2: 8 << 1,
            threads: [4, 1, 1],
        }),
        code: code.into_iter().flat_map(u32::to_le_bytes).collect(),
    };
    build_compute_shader(&native)
        .expect("translate d16 fixture")
        .0
}

fn check(
    host: &Host,
    shader: &super::HostShader,
    format: DXGI_FORMAT,
    kind: u32,
    data: &[u32; 8],
    store_format: Option<DXGI_FORMAT>,
) -> Vec<Vec<u32>> {
    check_with_stride(host, shader, format, 8, kind, data, store_format)
}

fn check_with_stride(
    host: &Host,
    shader: &super::HostShader,
    format: DXGI_FORMAT,
    element_bytes: u32,
    kind: u32,
    data: &[u32; 8],
    store_format: Option<DXGI_FORMAT>,
) -> Vec<Vec<u32>> {
    let (root, pso) = host.compute_pipeline(shader).expect("create d16 pipeline");
    let input = || View::Buffer {
        data,
        stride: Stride::Format(format, element_bytes),
    };
    let views = [
        input(),
        View::Typed16Uav(store_format.unwrap_or(DXGI_FORMAT_R16G16B16A16_FLOAT), 4),
        View::RawUav(8),
        input(),
    ];
    let mut roots = vec![(
        0,
        Root::Constants(vec![0; shader.user_data_dwords().max(1) as usize]),
    )];
    if shader.root_srvs.contains(&SLOT_STRIDES) {
        roots.push((
            1,
            Root::View {
                srv: true,
                data: vec![element_bytes | kind; 4],
            },
        ));
    }
    host.dispatch(
        &root,
        &pso,
        &Dispatch {
            roots,
            views: &views,
            samplers: &[],
            groups: [1, 1, 1],
        },
    )
    .expect("d16 fixture readback")
}

const fn pack(lo: u16, hi: u16) -> u32 {
    lo as u32 | (hi as u32) << 16
}

#[test]
fn heap_d16_load_preserves_integer_bits_and_converts_normalized_values() {
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware for d16 test");
        return;
    };
    let shader = shader(true, false);
    assert_eq!(shader.root_srvs, [SLOT_STRIDES]);
    let data = [
        pack(0, 0xffff),
        pack(0x8000, 0x4000),
        pack(0xc000, 0x0001),
        pack(0x7fff, 0x2000),
        pack(0x0100, 0x0400),
        pack(0x1000, 0xe000),
        pack(0x3c00, 0xbc00),
        pack(0x7e35, 0xfe13),
    ];
    for (format, kind) in [
        (DXGI_FORMAT_R16G16B16A16_UINT, VIEW_INTEGER),
        (DXGI_FORMAT_R16G16B16A16_SINT, VIEW_INTEGER | VIEW_SIGNED),
    ] {
        let out = check(&host, &shader, format, kind, &data, None);
        assert_eq!(out[1], data, "integer bit reinterpretation {format:?}");
    }
    let out = check(
        &host,
        &shader,
        DXGI_FORMAT_R16G16B16A16_UNORM,
        VIEW_UNORM16,
        &data,
        None,
    );
    // Components are normalized by 65535 then rounded to binary16.
    let expected = [
        pack(0, 0x3c00),
        pack(0x3800, 0x3400),
        pack(0x3a00, 0x0100),
        pack(0x3800, 0x3000),
        pack(0x1c00, 0x2400),
        pack(0x2c00, 0x3b00),
        pack(0x3380, 0x39e0),
        pack(0x37e3, 0x3bf1),
    ];
    assert_eq!(out[1], expected, "numeric UNORM conversion");
}

#[test]
fn table_d16_round_trip_preserves_integer_components() {
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware for d16 test");
        return;
    };
    let shader = shader(false, true);
    let data = [
        0x0001_0037,
        0xbc00_fdf7,
        0x1234_dcba,
        0x8010_0410,
        0x8138_b387,
        0xd000_0743,
        0x4104_4001,
        0x3c31_4401,
    ];
    for (format, kind) in [
        (DXGI_FORMAT_R16G16B16A16_UINT, VIEW_INTEGER),
        (DXGI_FORMAT_R16G16B16A16_SINT, VIEW_INTEGER | VIEW_SIGNED),
    ] {
        let out = check(&host, &shader, format, kind, &data, Some(format));
        assert_eq!(out[1], data, "table typed SRV {format:?}");
        assert_eq!(out[0], data, "table typed UAV {format:?}");
    }
}

/// Opt-in GPU diagnostic comparing exact UNORM16-to-binary16 rounding against
/// table-bound typed D16 loads (where `slot_word` is absent and `legacyF32ToF16`
/// runs) across R16, RG16, and RGBA16 UNORM plus FLOAT/UINT fallbacks.
#[test]
#[ignore = "opt-in GPU diagnostic for table-bound UNORM16 D16 rounding"]
fn table_d16_unorm16_diagnostic() {
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware for table_d16_unorm16_diagnostic");
        return;
    };
    let table = shader(false, false);
    assert!(
        table.root_srvs.is_empty(),
        "table-bound typed D16 must not bind SLOT_STRIDES"
    );
    let heap = shader(true, false);
    assert_eq!(heap.root_srvs, [SLOT_STRIDES]);

    // 0xFFF0: exact 0x3C00 (truncate 0x3BFF); 0xFFB0: exact 0x3BFE (truncate 0x3BFD).
    // 0xFFEF / 0xFFAF straddle f32 midpoint (exact 0x3BFF / 0x3BFD).
    let r16_data = [pack(0xfff0, 0xffb0), pack(0xffef, 0xffaf), 0, 0, 0, 0, 0, 0];
    let r16_exact = [
        pack(0x3c00, 0x0000),
        pack(0x0000, 0x3c00),
        pack(0x3bfe, 0x0000),
        pack(0x0000, 0x3c00),
        pack(0x3bff, 0x0000),
        pack(0x0000, 0x3c00),
        pack(0x3bfd, 0x0000),
        pack(0x0000, 0x3c00),
    ];
    let r16_trunc = [
        pack(0x3bff, 0x0000),
        pack(0x0000, 0x3c00),
        pack(0x3bfd, 0x0000),
        pack(0x0000, 0x3c00),
        pack(0x3bff, 0x0000),
        pack(0x0000, 0x3c00),
        pack(0x3bfd, 0x0000),
        pack(0x0000, 0x3c00),
    ];
    let r16_f32_rne = [
        pack(0x3c00, 0x0000),
        pack(0x0000, 0x3c00),
        pack(0x3bfe, 0x0000),
        pack(0x0000, 0x3c00),
        pack(0x3c00, 0x0000),
        pack(0x0000, 0x3c00),
        pack(0x3bfe, 0x0000),
        pack(0x0000, 0x3c00),
    ];

    let rg16_data = [
        pack(0xfff0, 0xffb0),
        pack(0xffef, 0xffaf),
        pack(0x0000, 0xffff),
        pack(0xffb0, 0xfff0),
        0,
        0,
        0,
        0,
    ];
    let rg16_exact = [
        pack(0x3c00, 0x3bfe),
        pack(0x0000, 0x3c00),
        pack(0x3bff, 0x3bfd),
        pack(0x0000, 0x3c00),
        pack(0x0000, 0x3c00),
        pack(0x0000, 0x3c00),
        pack(0x3bfe, 0x3c00),
        pack(0x0000, 0x3c00),
    ];
    let rg16_trunc = [
        pack(0x3bff, 0x3bfd),
        pack(0x0000, 0x3c00),
        pack(0x3bff, 0x3bfd),
        pack(0x0000, 0x3c00),
        pack(0x0000, 0x3c00),
        pack(0x0000, 0x3c00),
        pack(0x3bfd, 0x3bff),
        pack(0x0000, 0x3c00),
    ];
    let rg16_f32_rne = [
        pack(0x3c00, 0x3bfe),
        pack(0x0000, 0x3c00),
        pack(0x3c00, 0x3bfe),
        pack(0x0000, 0x3c00),
        pack(0x0000, 0x3c00),
        pack(0x0000, 0x3c00),
        pack(0x3bfe, 0x3c00),
        pack(0x0000, 0x3c00),
    ];

    let rgba16_data = [
        pack(0xfff0, 0xffb0),
        pack(0xffef, 0xffaf),
        pack(0x0000, 0xffff),
        pack(0xffb0, 0xfff0),
        pack(0x7e35, 0xfe13),
        pack(0x8000, 0x4000),
        pack(0x0001, 0x7fff),
        pack(0x3c00, 0xbc00),
    ];
    let rgba16_exact = [
        pack(0x3c00, 0x3bfe),
        pack(0x3bff, 0x3bfd),
        pack(0x0000, 0x3c00),
        pack(0x3bfe, 0x3c00),
        pack(0x37e3, 0x3bf1),
        pack(0x3800, 0x3400),
        pack(0x0100, 0x3800),
        pack(0x3380, 0x39e0),
    ];
    let rgba16_trunc = [
        pack(0x3bff, 0x3bfd),
        pack(0x3bff, 0x3bfd),
        pack(0x0000, 0x3c00),
        pack(0x3bfd, 0x3bff),
        pack(0x37e3, 0x3bf0),
        pack(0x3800, 0x3400),
        pack(0x0100, 0x37ff),
        pack(0x3380, 0x39e0),
    ];
    let rgba16_f32_rne = [
        pack(0x3c00, 0x3bfe),
        pack(0x3c00, 0x3bfe),
        pack(0x0000, 0x3c00),
        pack(0x3bfe, 0x3c00),
        pack(0x37e3, 0x3bf1),
        pack(0x3800, 0x3400),
        pack(0x0100, 0x3800),
        pack(0x3380, 0x39e0),
    ];

    for (label, format, stride, data, exact, trunc, f32_rne) in [
        ("R16_UNORM", DXGI_FORMAT_R16_UNORM, 2, &r16_data, &r16_exact, &r16_trunc, &r16_f32_rne),
        ("R16G16_UNORM", DXGI_FORMAT_R16G16_UNORM, 4, &rg16_data, &rg16_exact, &rg16_trunc, &rg16_f32_rne),
        ("R16G16B16A16_UNORM", DXGI_FORMAT_R16G16B16A16_UNORM, 8, &rgba16_data, &rgba16_exact, &rgba16_trunc, &rgba16_f32_rne),
    ] {
        let heap_out = check_with_stride(&host, &heap, format, stride, VIEW_UNORM16, data, None);
        assert_eq!(heap_out[1], *exact, "heap VIEW_UNORM16 exact rounding {label}");
        let table_out = check_with_stride(&host, &table, format, stride, 0, data, None);
        eprintln!(
            "table_d16_unorm16 {label}: actual={:08x?} exact={:08x?} trunc={:08x?} f32_rne={:08x?} matches_exact={} matches_trunc={} matches_f32_rne={}",
            table_out[1],
            exact,
            trunc,
            f32_rne,
            table_out[1] == *exact,
            table_out[1] == *trunc,
            table_out[1] == *f32_rne,
        );
    }

    let float_data = [
        pack(0x3c00, 0xbc00),
        pack(0x3bff, 0x3bfd),
        pack(0x0000, 0x3800),
        pack(0x4000, 0xc000),
        pack(0x3400, 0x3000),
        pack(0x2c00, 0x2400),
        pack(0x1c00, 0x1800),
        pack(0x3bfe, 0x3c00),
    ];
    let float_out = check_with_stride(
        &host,
        &table,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        8,
        0,
        &float_data,
        None,
    );
    assert_eq!(float_out[1], float_data, "table R16G16B16A16_FLOAT pass-through");

    let uint_out = check_with_stride(
        &host,
        &table,
        DXGI_FORMAT_R16G16B16A16_UINT,
        8,
        0,
        &float_data,
        None,
    );
    eprintln!(
        "table_d16_unorm16 R16G16B16A16_UINT: actual={:08x?} input={:08x?} bitwise_equal={}",
        uint_out[1],
        float_data,
        uint_out[1] == float_data,
    );
}
