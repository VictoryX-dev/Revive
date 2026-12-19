//! Instruction text in AMD's SP3 assembly syntax.

use std::fmt::{self, Display, Write};

use super::fields::{Cache, Dpp, Fields, NULL, Operand, Valu};
use super::{Encoding, Instruction};

impl Instruction {
    /// The instruction in SP3 syntax, e.g. `v_add_f32 v1, 0.5, v8`.
    /// Branch targets are written `label_<byte offset>`.
    pub fn text(&self, wave64: bool) -> String {
        let name = self.name().unwrap_or("?");
        let ops = operands(self, name, &self.fields(wave64));
        if ops.is_empty() {
            name.to_owned()
        } else {
            format!("{name} {ops}")
        }
    }
}

impl Display for Operand {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            Operand::Scalar { code, dwords: 1 } => f.write_str(&scalar_name(code)),
            Operand::Scalar {
                code: 106,
                dwords: 2,
            } => f.write_str("vcc"),
            Operand::Scalar {
                code: 126,
                dwords: 2,
            } => f.write_str("exec"),
            Operand::Scalar { code, dwords } if code < 106 => {
                write!(f, "s[{code}:{}]", code + dwords - 1)
            }
            Operand::Scalar { code, dwords } if (108..124).contains(&code) => {
                write!(f, "ttmp[{}:{}]", code - 108, code - 108 + dwords - 1)
            }
            Operand::Scalar { code, .. } => f.write_str(&scalar_name(code)),
            Operand::Vector { reg, dwords: 1 } => write!(f, "v{reg}"),
            Operand::Vector { reg, dwords } => {
                write!(f, "v[{reg}:{}]", reg as u32 + dwords as u32 - 1)
            }
            Operand::Const(code) => f.write_str(&const_name(code)),
            Operand::Literal(value) => write!(f, "lit(0x{value:08x})"),
            Operand::Attr { index, chan, .. } => write!(
                f,
                "attr{index}.{}",
                ['x', 'y', 'z', 'w'][usize::from(chan & 3)]
            ),
        }
    }
}

fn scalar_name(code: u8) -> String {
    match code {
        0..=105 => format!("s{code}"),
        106 => "vcc_lo".into(),
        107 => "vcc_hi".into(),
        108..=123 => format!("ttmp{}", code - 108),
        124 => "m0".into(),
        125 => "null".into(),
        126 => "exec_lo".into(),
        _ => "exec_hi".into(),
    }
}

fn const_name(code: u8) -> String {
    match code {
        128..=192 => (i32::from(code) - 128).to_string(),
        193..=208 => (192 - i32::from(code)).to_string(),
        240 => "0.5".into(),
        241 => "-0.5".into(),
        242 => "1.0".into(),
        243 => "-1.0".into(),
        244 => "2.0".into(),
        245 => "-2.0".into(),
        246 => "4.0".into(),
        247 => "-4.0".into(),
        248 => "0.15915494".into(),
        235 => "src_shared_base".into(),
        236 => "src_shared_limit".into(),
        237 => "src_private_base".into(),
        238 => "src_private_limit".into(),
        239 => "src_pops_exiting_wave_id".into(),
        251 => "src_vccz".into(),
        252 => "src_execz".into(),
        253 => "src_scc".into(),
        254 => "src_lds_direct".into(),
        _ => format!("<src {code}>"),
    }
}

fn join(ops: impl IntoIterator<Item = String>) -> String {
    ops.into_iter().collect::<Vec<_>>().join(", ")
}

fn operands(inst: &Instruction, name: &str, fields: &Fields) -> String {
    let mut out = String::new();
    match fields {
        Fields::Sop { dst, src, imm } => {
            let regs = join(dst.iter().chain(src).map(|o| o.to_string()));
            out = match (name, imm) {
                ("s_getreg_b32", Some(imm)) => format!("{regs}, {}", hwreg(*imm)),
                ("s_setreg_b32" | "s_setreg_imm32_b32", Some(imm)) => {
                    format!("{}, {regs}", hwreg(*imm))
                }
                ("s_call_b64", Some(imm)) => format!("{regs}, {}", label(inst, *imm)),
                (_, Some(imm)) if regs.is_empty() => format!("0x{imm:04x}"),
                (_, Some(imm)) => format!("{regs}, 0x{imm:04x}"),
                (_, None) => regs,
            };
        }
        Fields::Sopp { imm } => {
            out = match name {
                "s_endpgm"
                | "s_barrier"
                | "s_code_end"
                | "s_endpgm_saved"
                | "s_endpgm_ordered_ps_done"
                | "s_wakeup"
                | "s_icache_inv"
                | "s_ttracedata" => String::new(),
                "s_branch" => label(inst, *imm),
                n if n.starts_with("s_cbranch_") => label(inst, *imm),
                "s_waitcnt" => waitcnt(*imm),
                "s_sendmsg" | "s_sendmsghalt" => sendmsg(*imm),
                _ => format!("0x{imm:04x}"),
            };
        }
        Fields::Smem {
            data,
            base,
            offset,
            soffset,
            cache,
        } => {
            if let Some(data) = data {
                let off = match (soffset, offset) {
                    (Operand::Scalar { code: NULL, .. }, 0) => soffset.to_string(),
                    (Operand::Scalar { code: NULL, .. }, _) => {
                        format!("0x{:06x}", offset & 0x1F_FFFF)
                    }
                    (_, 0) => soffset.to_string(),
                    _ => format!("{soffset} offset:0x{:06x}", offset & 0x1F_FFFF),
                };
                out = format!("{data}, {base}, {off}");
            }
            flags(&mut out, cache, false);
        }
        Fields::Valu(v) => out = valu(name, v, inst.encoding),
        Fields::Vintrp { dst, src, attr } => {
            let src = match (name, src) {
                ("v_interp_mov_f32", Operand::Const(p)) => ["p10", "p20", "p0"]
                    .get(usize::from(*p))
                    .map_or("p?".into(), |p| p.to_string()),
                _ => src.to_string(),
            };
            out = format!("{dst}, {src}, {attr}");
        }
        Fields::Ds {
            dst,
            addr,
            data,
            offset0,
            offset1,
            gds,
        } => {
            out = join(dst.iter().chain(addr).chain(data).map(|o| o.to_string()));
            if super::fields::ds_pair(name) {
                if *offset0 != 0 {
                    let _ = write!(out, " offset0:{offset0}");
                }
                if *offset1 != 0 {
                    let _ = write!(out, " offset1:{offset1}");
                }
            } else {
                let offset = u16::from(*offset1) << 8 | u16::from(*offset0);
                if offset != 0 {
                    let _ = write!(out, " offset:{offset}");
                }
            }
            if *gds {
                out.push_str(" gds");
            }
        }
        Fields::Buffer {
            data,
            addr,
            rsrc,
            soffset,
            offset,
            offen,
            idxen,
            format,
            lds,
            tfe,
            cache,
        } => {
            if let Some(data) = data {
                out = format!("{data}, {addr}, {rsrc}, {soffset}");
                if *idxen {
                    out.push_str(" idxen");
                }
                if *offen {
                    out.push_str(" offen");
                }
                if *offset != 0 {
                    let _ = write!(out, " offset:{offset}");
                }
                if let Some(format) = format {
                    let _ = write!(out, " format:[{}]", buffer_format(*format));
                }
            }
            flags(&mut out, cache, false);
            if *lds {
                out.push_str(" lds");
            }
            if *tfe {
                out.push_str(" tfe");
            }
        }
        Fields::Image {
            data,
            addr,
            rsrc,
            sampler,
            dmask,
            dim,
            unorm,
            r128,
            a16,
            d16,
            tfe,
            lwe,
            cache,
        } => {
            let addr = match addr.as_slice() {
                [one] => one.to_string(),
                many => format!(
                    "[{}]",
                    many.iter()
                        .map(|o| o.to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            };
            out = join(
                [data.to_string(), addr, rsrc.to_string()]
                    .into_iter()
                    .chain(sampler.map(|s| s.to_string())),
            );
            if *dmask != 1 {
                let _ = write!(out, " dmask:0x{dmask:x}");
            }
            let dims = [
                "1D",
                "2D",
                "3D",
                "CUBE",
                "1D_ARRAY",
                "2D_ARRAY",
                "2D_MSAA",
                "2D_MSAA_ARRAY",
            ];
            let _ = write!(out, " dim:SQ_RSRC_IMG_{}", dims[usize::from(*dim & 7)]);
            for (on, text) in [(*r128, "r128"), (*unorm, "unorm")] {
                if on {
                    out.push(' ');
                    out.push_str(text);
                }
            }
            flags(&mut out, cache, true);
            for (on, text) in [(*a16, "a16"), (*d16, "d16"), (*tfe, "tfe"), (*lwe, "lwe")] {
                if on {
                    out.push(' ');
                    out.push_str(text);
                }
            }
        }
        Fields::Flat {
            dst,
            addr,
            data,
            saddr,
            offset,
            lds,
            cache,
        } => {
            let addr = addr.map_or("off".into(), |a| a.to_string());
            out = join(
                dst.iter()
                    .map(|o| o.to_string())
                    .chain([addr])
                    .chain(data.iter().chain(saddr).map(|o| o.to_string())),
            );
            if *offset != 0 {
                let _ = write!(out, " inst_offset:{offset}");
            }
            flags(&mut out, cache, false);
            if *lds {
                out.push_str(" lds");
            }
        }
        Fields::Exp {
            target,
            src,
            compr,
            done,
            vm,
        } => {
            let target = match *target {
                0..=7 => format!("mrt{target}"),
                8 => "mrtz".into(),
                9 => "null".into(),
                12..=15 => format!("pos{}", target - 12),
                20 => "prim".into(),
                32..=63 => format!("param{}", target - 32),
                _ => format!("<target {target}>"),
            };
            out = join(
                [target].into_iter().chain(
                    src.iter()
                        .map(|s| s.map_or("off".into(), |o| o.to_string())),
                ),
            );
            for (on, text) in [(*done, " done"), (*compr, " compr"), (*vm, " vm")] {
                if on {
                    out.push_str(text);
                }
            }
        }
    }
    out
}

/// Cache flags; images write `dlc` first.
fn flags(out: &mut String, cache: &Cache, dlc_first: bool) {
    let dlc = (cache.dlc, " dlc");
    let (first, last) = if dlc_first {
        (dlc, (false, ""))
    } else {
        ((false, ""), dlc)
    };
    for (on, text) in [first, (cache.glc, " glc"), (cache.slc, " slc"), last] {
        if on {
            out.push_str(text);
        }
    }
    if out.starts_with(' ') {
        out.remove(0);
    }
}

fn label(inst: &Instruction, imm: u16) -> String {
    let target = inst.offset as i64 + 4 * inst.words.len() as i64 + 4 * i64::from(imm as i16);
    format!("label_{target:04X}")
}

fn hwreg(imm: u16) -> String {
    let (id, offset, size) = (imm & 0x3F, imm >> 6 & 0x1F, (imm >> 11 & 0x1F) + 1);
    let name = match id {
        1 => "HW_REG_MODE".into(),
        20 => "HW_REG_SHADER_FLAT_SCRATCH_LO".into(),
        21 => "HW_REG_SHADER_FLAT_SCRATCH_HI".into(),
        25 => "HW_REG_POPS_PACKER".into(),
        _ => id.to_string(),
    };
    if offset == 0 && size == 32 {
        format!("hwreg({name})")
    } else {
        format!("hwreg({name}, {offset}, {size})")
    }
}

fn waitcnt(imm: u16) -> String {
    let vm = imm & 0xF | (imm >> 14) << 4;
    let exp = imm >> 4 & 7;
    let lgkm = imm >> 8 & 0x3F;
    let mut parts = Vec::new();
    if vm != 0x3F {
        parts.push(format!("vmcnt({vm})"));
    }
    if exp != 7 {
        parts.push(format!("expcnt({exp})"));
    }
    if lgkm != 0x3F {
        parts.push(format!("lgkmcnt({lgkm})"));
    }
    if matches!(parts.len(), 0 | 3) {
        return format!("0x{imm:04x}");
    }
    parts.join(" & ")
}

fn sendmsg(imm: u16) -> String {
    let (msg, op, stream) = (imm & 0xF, imm >> 4 & 7, imm >> 8 & 3);
    let msg_name = match msg {
        2 => "MSG_GS".into(),
        3 => "MSG_GS_DONE".into(),
        7 => "MSG_ORDERED_PS_DONE".into(),
        9 => "MSG_GS_ALLOC_REQ".into(),
        _ => msg.to_string(),
    };
    let op_name = ["GS_OP_NOP", "GS_OP_CUT", "GS_OP_EMIT", "GS_OP_EMIT_CUT"]
        .get(usize::from(op))
        .map_or(op.to_string(), |s| s.to_string());
    if msg == 3 && op == 0 {
        format!("sendmsg({msg_name}, {op_name})")
    } else {
        format!("sendmsg({msg_name}, {op_name}, {stream})")
    }
}

fn buffer_format(format: u8) -> String {
    const NAMES: [&str; 78] = [
        "INVALID",
        "8_UNORM",
        "8_SNORM",
        "8_USCALED",
        "8_SSCALED",
        "8_UINT",
        "8_SINT",
        "16_UNORM",
        "16_SNORM",
        "16_USCALED",
        "16_SSCALED",
        "16_UINT",
        "16_SINT",
        "16_FLOAT",
        "8_8_UNORM",
        "8_8_SNORM",
        "8_8_USCALED",
        "8_8_SSCALED",
        "8_8_UINT",
        "8_8_SINT",
        "32_UINT",
        "32_SINT",
        "32_FLOAT",
        "16_16_UNORM",
        "16_16_SNORM",
        "16_16_USCALED",
        "16_16_SSCALED",
        "16_16_UINT",
        "16_16_SINT",
        "16_16_FLOAT",
        "10_11_11_UNORM",
        "10_11_11_SNORM",
        "10_11_11_USCALED",
        "10_11_11_SSCALED",
        "10_11_11_UINT",
        "10_11_11_SINT",
        "10_11_11_FLOAT",
        "11_11_10_UNORM",
        "11_11_10_SNORM",
        "11_11_10_USCALED",
        "11_11_10_SSCALED",
        "11_11_10_UINT",
        "11_11_10_SINT",
        "11_11_10_FLOAT",
        "10_10_10_2_UNORM",
        "10_10_10_2_SNORM",
        "10_10_10_2_USCALED",
        "10_10_10_2_SSCALED",
        "10_10_10_2_UINT",
        "10_10_10_2_SINT",
        "2_10_10_10_UNORM",
        "2_10_10_10_SNORM",
        "2_10_10_10_USCALED",
        "2_10_10_10_SSCALED",
        "2_10_10_10_UINT",
        "2_10_10_10_SINT",
        "8_8_8_8_UNORM",
        "8_8_8_8_SNORM",
        "8_8_8_8_USCALED",
        "8_8_8_8_SSCALED",
        "8_8_8_8_UINT",
        "8_8_8_8_SINT",
        "32_32_UINT",
        "32_32_SINT",
        "32_32_FLOAT",
        "16_16_16_16_UNORM",
        "16_16_16_16_SNORM",
        "16_16_16_16_USCALED",
        "16_16_16_16_SSCALED",
        "16_16_16_16_UINT",
        "16_16_16_16_SINT",
        "16_16_16_16_FLOAT",
        "32_32_32_UINT",
        "32_32_32_SINT",
        "32_32_32_FLOAT",
        "32_32_32_32_UINT",
        "32_32_32_32_SINT",
        "32_32_32_32_FLOAT",
    ];
    NAMES
        .get(usize::from(format))
        .map_or(format!("{format}"), |n| format!("BUF_FMT_{n}"))
}

fn valu(name: &str, v: &Valu, encoding: Encoding) -> String {
    let bit = |mask: u8, i: usize| mask >> i & 1 != 0;
    let mix = name.starts_with("v_fma_mix");
    let src = |i: usize| {
        let o = v.src[i];
        let mut s = o.to_string();
        if let Some(sdwa) = v.sdwa
            && bit(sdwa.sext, i)
        {
            s = format!("sext({s})");
        }
        if encoding == Encoding::Vop3p {
            if mix {
                if bit(v.opsel_hi, i) {
                    s = format!("{}({s})", if bit(v.opsel, i) { "sel_hi" } else { "sel_lo" });
                }
                if bit(v.neg_hi, i) {
                    s = format!("abs({s})");
                }
                if bit(v.neg, i) {
                    s = format!("-{s}");
                }
            } else {
                if bit(v.neg, i) && bit(v.neg_hi, i) {
                    s = format!("-{s}");
                }
                match (bit(v.opsel, i), bit(v.opsel_hi, i)) {
                    (false, true) => {}
                    (false, false) => s = format!("sel_lo({s})"),
                    (true, true) => s = format!("sel_hi({s})"),
                    (true, false) => s = format!("sel_hi_lo({s})"),
                }
            }
        } else {
            if bit(v.abs, i) {
                s = format!("abs({s})");
            }
            if bit(v.neg, i) {
                s = format!("-{s}");
            }
            // v_permlane*: the opsel bits are fi and bound_ctrl.
            if bit(v.opsel, i) && !name.starts_with("v_permlane") {
                s = format!("sel_hi({s})");
            }
        }
        s
    };
    let mut ops: Vec<String> = v
        .dst
        .iter()
        .chain(&v.carry)
        .map(|o| o.to_string())
        .collect();
    let mut order: Vec<usize> = (0..v.src.len()).collect();
    if name.starts_with("v_interp_") && order.len() > 1 {
        // dst, i/j, attribute, then the p1 result for p2.
        order.swap(0, 1);
    }
    ops.extend(order.into_iter().map(src));
    let mut out = ops.join(", ");
    let mut suffix = |s: &str| {
        out.push(' ');
        out.push_str(s);
    };
    if let Some(Operand::Attr { high: true, .. }) = v.src.first() {
        suffix("high");
    }
    let omod = ["", "mul:2", "mul:4", "div:2"][usize::from(v.omod & 3)];
    if name.starts_with("v_permlane") {
        if v.opsel & 1 != 0 {
            suffix("fi:1");
        }
        if v.opsel & 2 != 0 {
            suffix("bound_ctrl:1");
        }
    }
    if let Some(sdwa) = v.sdwa {
        if v.clamp {
            suffix("clamp");
        }
        if !omod.is_empty() {
            suffix(omod);
        }
        let sel = [
            "BYTE_0", "BYTE_1", "BYTE_2", "BYTE_3", "WORD_0", "WORD_1", "DWORD", "?",
        ];
        if sdwa.dst_sel != 6 {
            suffix(&format!("dst_sel:{}", sel[usize::from(sdwa.dst_sel & 7)]));
        }
        if sdwa.dst_unused != 0 {
            let unused = ["UNUSED_PAD", "UNUSED_SEXT", "UNUSED_PRESERVE", "?"];
            suffix(&format!(
                "dst_unused:{}",
                unused[usize::from(sdwa.dst_unused & 3)]
            ));
        }
        for (i, s) in sdwa.src_sel.iter().enumerate() {
            if *s != 6 {
                suffix(&format!("src{i}_sel:{}", sel[usize::from(s & 7)]));
            }
        }
    } else {
        if !omod.is_empty() {
            suffix(omod);
        }
        if v.clamp {
            suffix("clamp");
        }
    }
    match v.dpp {
        Some(Dpp::Row {
            ctrl,
            row_mask,
            bank_mask,
            bound_ctrl,
            fi,
        }) => {
            suffix(&match ctrl {
                0x000..=0x0FF => format!(
                    "quad_perm:[{},{},{},{}]",
                    ctrl & 3,
                    ctrl >> 2 & 3,
                    ctrl >> 4 & 3,
                    ctrl >> 6 & 3
                ),
                0x101..=0x10F => format!("row_shl:{}", ctrl & 0xF),
                0x111..=0x11F => format!("row_shr:{}", ctrl & 0xF),
                0x121..=0x12F => format!("row_ror:{}", ctrl & 0xF),
                0x140 => "row_mirror".into(),
                0x141 => "row_half_mirror".into(),
                0x150..=0x15F => format!("row_share:{}", ctrl & 0xF),
                0x160..=0x16F => format!("row_xmask:{}", ctrl & 0xF),
                _ => format!("dpp_ctrl:0x{ctrl:x}"),
            });
            if row_mask != 0xF {
                suffix(&format!("row_mask:0x{row_mask:x}"));
            }
            if bank_mask != 0xF {
                suffix(&format!("bank_mask:0x{bank_mask:x}"));
            }
            if bound_ctrl {
                suffix("bound_ctrl:1");
            }
            if fi {
                suffix("fi:1");
            }
        }
        Some(Dpp::Lanes { sel, fi }) => {
            let lanes: Vec<String> = (0..8).map(|i| (sel >> (3 * i) & 7).to_string()).collect();
            suffix(&format!("dpp8:[{}]", lanes.join(",")));
            if fi {
                suffix("fi:1");
            }
        }
        None => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags_text(cache: Cache, dlc_first: bool) -> String {
        let mut out = String::new();
        flags(&mut out, &cache, dlc_first);
        out
    }

    #[test]
    fn scalar_names_cover_register_ranges_and_special_codes() {
        assert_eq!(scalar_name(0), "s0");
        assert_eq!(scalar_name(105), "s105");
        assert_eq!(scalar_name(106), "vcc_lo");
        assert_eq!(scalar_name(107), "vcc_hi");
        assert_eq!(scalar_name(108), "ttmp0");
        assert_eq!(scalar_name(123), "ttmp15");
        assert_eq!(scalar_name(124), "m0");
        assert_eq!(scalar_name(125), "null");
        assert_eq!(scalar_name(126), "exec_lo");
        assert_eq!(scalar_name(127), "exec_hi");
        assert_eq!(scalar_name(128), "exec_hi");
        assert_eq!(scalar_name(255), "exec_hi");
    }

    #[test]
    fn const_names_cover_integers_floats_and_source_specials() {
        for (code, expected) in [
            (128u8, "0"),
            (129, "1"),
            (192, "64"),
            (193, "-1"),
            (194, "-2"),
            (208, "-16"),
            (240, "0.5"),
            (241, "-0.5"),
            (242, "1.0"),
            (243, "-1.0"),
            (244, "2.0"),
            (245, "-2.0"),
            (246, "4.0"),
            (247, "-4.0"),
            (248, "0.15915494"),
            (235, "src_shared_base"),
            (236, "src_shared_limit"),
            (237, "src_private_base"),
            (238, "src_private_limit"),
            (239, "src_pops_exiting_wave_id"),
            (251, "src_vccz"),
            (252, "src_execz"),
            (253, "src_scc"),
            (254, "src_lds_direct"),
            (0, "<src 0>"),
            (127, "<src 127>"),
            (209, "<src 209>"),
            (234, "<src 234>"),
            (249, "<src 249>"),
            (255, "<src 255>"),
        ] {
            assert_eq!(const_name(code), expected, "code {code}");
        }
    }

    #[test]
    fn operand_display_formats_registers_ranges_literals_and_attributes() {
        assert_eq!(Operand::Scalar { code: 7, dwords: 1 }.to_string(), "s7");
        assert_eq!(
            Operand::Scalar { code: 7, dwords: 4 }.to_string(),
            "s[7:10]"
        );
        assert_eq!(
            Operand::Scalar {
                code: 106,
                dwords: 2
            }
            .to_string(),
            "vcc"
        );
        assert_eq!(
            Operand::Scalar {
                code: 126,
                dwords: 2
            }
            .to_string(),
            "exec"
        );
        assert_eq!(
            Operand::Scalar {
                code: 108,
                dwords: 3
            }
            .to_string(),
            "ttmp[0:2]"
        );
        assert_eq!(
            Operand::Scalar {
                code: 123,
                dwords: 2
            }
            .to_string(),
            "ttmp[15:16]"
        );
        assert_eq!(
            Operand::Scalar {
                code: 125,
                dwords: 9
            }
            .to_string(),
            "null"
        );
        assert_eq!(Operand::Vector { reg: 0, dwords: 1 }.to_string(), "v0");
        assert_eq!(Operand::Vector { reg: 5, dwords: 4 }.to_string(), "v[5:8]");
        assert_eq!(Operand::Const(128).to_string(), "0");
        assert_eq!(Operand::Const(193).to_string(), "-1");
        assert_eq!(Operand::Const(248).to_string(), "0.15915494");
        assert_eq!(Operand::Const(249).to_string(), "<src 249>");
        assert_eq!(Operand::Literal(0xDEAD_BEEF).to_string(), "lit(0xdeadbeef)");
        assert_eq!(Operand::Literal(0).to_string(), "lit(0x00000000)");
        for (chan, axis) in ['x', 'y', 'z', 'w'].into_iter().enumerate() {
            assert_eq!(
                Operand::Attr {
                    index: 3,
                    chan: chan as u8,
                    high: true
                }
                .to_string(),
                format!("attr3.{axis}")
            );
        }
        assert_eq!(
            Operand::Attr {
                index: 255,
                chan: 6,
                high: false
            }
            .to_string(),
            "attr255.z"
        );
    }

    #[test]
    fn hardware_register_and_waitcount_names_use_the_encoded_fields() {
        assert_eq!(hwreg(1 | 31 << 11), "hwreg(HW_REG_MODE)");
        assert_eq!(hwreg(20 | 31 << 11), "hwreg(HW_REG_SHADER_FLAT_SCRATCH_LO)");
        assert_eq!(hwreg(21 | 31 << 11), "hwreg(HW_REG_SHADER_FLAT_SCRATCH_HI)");
        assert_eq!(hwreg(25 | 31 << 11), "hwreg(HW_REG_POPS_PACKER)");
        assert_eq!(hwreg(1 | 1 << 6 | 31 << 11), "hwreg(HW_REG_MODE, 1, 32)");
        assert_eq!(hwreg(5 | 2 << 6 | 3 << 11), "hwreg(5, 2, 4)");
        assert_eq!(hwreg(0), "hwreg(0, 0, 1)");
        assert_eq!(hwreg(0xFFFF), "hwreg(63, 31, 32)");

        assert_eq!(waitcnt(0xFFFF), "0xffff");
        assert_eq!(waitcnt(0), "0x0000");
        assert_eq!(waitcnt(0x3F75), "vmcnt(5)");
        assert_eq!(waitcnt(0xFF75), "vmcnt(53)");
        assert_eq!(waitcnt(0xFF2F), "expcnt(2)");
        assert_eq!(waitcnt(0xC57F), "lgkmcnt(5)");
        assert_eq!(waitcnt(0xC52F), "expcnt(2) & lgkmcnt(5)");
        assert_eq!(waitcnt(0xC00F), "expcnt(0) & lgkmcnt(0)");
    }

    #[test]
    fn sendmsg_names_messages_operations_and_special_case() {
        assert_eq!(sendmsg(0), "sendmsg(0, GS_OP_NOP, 0)");
        assert_eq!(sendmsg(3), "sendmsg(MSG_GS_DONE, GS_OP_NOP)");
        assert_eq!(
            sendmsg(3 | 1 << 4 | 2 << 8),
            "sendmsg(MSG_GS_DONE, GS_OP_CUT, 2)"
        );
        assert_eq!(
            sendmsg(2 | 1 << 4 | 2 << 8),
            "sendmsg(MSG_GS, GS_OP_CUT, 2)"
        );
        assert_eq!(
            sendmsg(7 | 3 << 4 | 3 << 8),
            "sendmsg(MSG_ORDERED_PS_DONE, GS_OP_EMIT_CUT, 3)"
        );
        assert_eq!(sendmsg(9), "sendmsg(MSG_GS_ALLOC_REQ, GS_OP_NOP, 0)");
        assert_eq!(sendmsg(15 | 4 << 4 | 1 << 8), "sendmsg(15, 4, 1)");
        assert_eq!(sendmsg(0xFF), "sendmsg(15, 7, 0)");
    }

    #[test]
    fn buffer_formats_and_cache_flags_follow_the_table_and_order() {
        assert_eq!(buffer_format(0), "BUF_FMT_INVALID");
        assert_eq!(buffer_format(1), "BUF_FMT_8_UNORM");
        assert_eq!(buffer_format(13), "BUF_FMT_16_FLOAT");
        assert_eq!(buffer_format(20), "BUF_FMT_32_UINT");
        assert_eq!(buffer_format(21), "BUF_FMT_32_SINT");
        assert_eq!(buffer_format(22), "BUF_FMT_32_FLOAT");
        assert_eq!(buffer_format(77), "BUF_FMT_32_32_32_32_FLOAT");
        assert_eq!(buffer_format(78), "78");
        assert_eq!(buffer_format(255), "255");

        assert_eq!(flags_text(Cache::default(), false), "");
        assert_eq!(flags_text(Cache::default(), true), "");
        let glc = Cache {
            glc: true,
            slc: false,
            dlc: false,
        };
        assert_eq!(flags_text(glc, false), "glc");
        assert_eq!(flags_text(glc, true), "glc");
        let all = Cache {
            glc: true,
            slc: true,
            dlc: true,
        };
        assert_eq!(flags_text(all, false), "glc slc dlc");
        assert_eq!(flags_text(all, true), "dlc glc slc");
        let slc = Cache {
            glc: false,
            slc: true,
            dlc: false,
        };
        assert_eq!(flags_text(slc, true), "slc");
        let dlc = Cache {
            glc: false,
            slc: false,
            dlc: true,
        };
        assert_eq!(flags_text(dlc, false), "dlc");
        assert_eq!(flags_text(dlc, true), "dlc");
    }
}
