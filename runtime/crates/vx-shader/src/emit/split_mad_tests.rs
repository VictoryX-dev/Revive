//! `REVIVE_SPLIT_MAD` (`lower.rs` `split_mad`): the console's multiply-adds that round the
//! product stay a multiplication and an addition, the fused ones stay one `FMad`.

use super::container::SigElement;
use super::lower;
use crate::native::{HwStage, NativeProgram, StageIo};
use crate::{io, ir, resource, structure};

const V: u32 = 256;
const V_MAC_LEGACY_F32: u32 = 0x06;
const V_MAC_F32: u32 = 0x1F;
const V_MADAK_F32: u32 = 0x21;
const V_FMAC_F32: u32 = 0x2B;
const V_MAD_LEGACY_F32: u32 = 0x140;
const V_MAD_F32: u32 = 0x141;
const V_FMA_F32: u32 = 0x14B;

/// `op v2, v0, v1`.
const fn vop2(op: u32) -> u32 {
    op << 25 | 2 << 17 | 1 << 9 | V
}

/// `op v2, v0, v1, v0`.
const fn vop3(op: u32) -> [u32; 2] {
    [0xD400_0000 | op << 16 | 2, V | (V + 1) << 9 | V << 18]
}

/// How many `FMad`s a pixel program of `words` (which make v2) has, with the switch `split`.
fn fmads(words: &[u32], split: bool) -> usize {
    let mut code = vec![0x7E00_0000 | 2 << 17 | 1 << 9 | V]; // v_mov_b32 v2, v0
    code.extend(words);
    code.extend([0xF800_180F, 0x0202_0202, 0xBF81_0000]); // exp mrt0 v2, v2, v2, v2 done vm; s_endpgm
    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 4,
        layout: Vec::new(),
        used: Vec::new(),
        io: StageIo::Ps {
            inputs: Vec::new(),
            input_addr: 1 << 8 | 1 << 9, // position x in v0, y in v1
            db_shader_control: 0,
            cb_shader_mask: 0xF,
            patches: Vec::new(),
        },
        code: code.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res =
        resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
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
    let was = lower::TEST_SPLIT_MAD.replace(Some(split));
    let (lowered, made) = super::shader::recording(|| {
        lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: vec![element("SV_Position", 3, 9, 4, 0)],
            outputs: vec![element("SV_Target", 16, 3, 0, 15)],
            prims: Vec::new(),
            mesh_stride: 0,
        })
    });
    lower::TEST_SPLIT_MAD.set(was);
    lowered.expect("lower");
    made.iter().filter(|n| *n == "tertiary.f32").count()
}

#[test]
fn multiply_adds_that_round_the_product_are_split() {
    let half = 0x3F00_0000;
    for (name, words) in [
        ("v_mac_f32", vec![vop2(V_MAC_F32)]),
        ("v_madak_f32", vec![vop2(V_MADAK_F32), half]),
        ("v_mad_f32", vop3(V_MAD_F32).to_vec()),
    ] {
        assert_eq!(fmads(&words, false), 1, "{name}, as before");
        assert_eq!(fmads(&words, true), 0, "{name}, split");
    }
    for (name, words) in [
        ("v_mac_legacy_f32", vec![vop2(V_MAC_LEGACY_F32)]),
        ("v_mad_legacy_f32", vop3(V_MAD_LEGACY_F32).to_vec()),
    ] {
        assert_eq!(fmads(&words, true), 0, "{name}, split");
    }
}

#[test]
fn fused_multiply_adds_stay_one_operation() {
    for (name, words) in [
        ("v_fmac_f32", vec![vop2(V_FMAC_F32)]),
        ("v_fma_f32", vop3(V_FMA_F32).to_vec()),
    ] {
        for split in [false, true] {
            assert_eq!(fmads(&words, split), 1, "{name}, split {split}");
        }
    }
}

#[test]
fn the_switch_says_on_off_or_as_the_host() {
    assert_eq!(lower::parse_split_mad(None), None);
    assert_eq!(lower::parse_split_mad(Some(" 1 ")), Some(true));
    assert_eq!(lower::parse_split_mad(Some("0")), Some(false));
    assert_eq!(lower::parse_split_mad(Some("maybe")), None);
}
