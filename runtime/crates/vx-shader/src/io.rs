//! I/O raising (decision 0003): what a program's input registers, its
//! interpolation and its exports mean.
//!
//! Pixel shaders get the VGPRs `SPI_PS_INPUT_ADDR` enables, in a fixed
//! order (barycentrics, then position, front face...). `v_interp_p1` and
//! `v_interp_p2` (and their f16 forms) evaluate an attribute from a pair of
//! barycentrics; `v_interp_mov` reads one vertex's value. After the 32-bit
//! export patch ([`NativeProgram::patched_code`]) exports carry plain
//! 32-bit values: `mrt<n>` is color export slot n (which can be compacted
//! across enabled render targets), `mrtz` depth, stencil and
//! sample mask, `null` nothing. A lane whose EXEC bit is clear at the
//! export that ends the program (`done`) is discarded: that export's guard
//! after structurisation.
//!
//! Vertex shaders that run as the hardware VS get the vertex id in v0, the
//! primitive id in v2 and the instance id in v3; the fetch shader loads
//! channel k of each attribute into its VGPR + k. `exp pos0` is the
//! position, `exp param<n>` the output with parameter n.
//!
//! Attributes and outputs are named by their row: a register of the
//! container's signature part.
//!
//! Compute programs get the thread id in the group in v0-v2 and the group
//! id in the SGPRs after the user data, as `COMPUTE_PGM_RSRC2` enables them.
//!
//! Mesh programs run as one NGG stage. The program computes its thread
//! index from the wave index (s3 bits 24-27) and the lane (`v_mbcnt`), and
//! its group id from v5 of the first lane (`v_readfirstlane`: the group
//! times the group size). Lane n exports vertex n (`exp pos`, `exp param`)
//! and primitive n (`exp prim`: 10-bit vertex indices at bits 0, 10, 20,
//! bit 31 culls); `param` entries with bit 7 are per-primitive outputs. One
//! lane sends the output counts (`s_sendmsg` GS_ALLOC_REQ, m0 = vertices |
//! primitives << 12).

use crate::ShaderError;
use crate::gfx10::{Fields, Operand};
use crate::ir::{Exit, Inst, Program, Reg, Value, operand_reads};
use crate::native::{HwStage, NativeProgram, PsInput, StageIo, Usage};
use crate::resource::Site;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    VertexId,
    PrimitiveId,
    InstanceId,
    /// A vertex attribute the fetch shader loads.
    Attribute {
        row: u8,
        channel: u8,
    },
    /// `index` 0 is i, 1 is j (2 the pull model's w).
    Barycentric {
        kind: Barycentric,
        index: u8,
    },
    /// Pixel position channel (0-3: x, y, z, w).
    Position(u8),
    FrontFace,
    /// Sample id and other bits.
    Ancillary,
    SampleCoverage,
    FixedPosition,
    LineStipple,
    /// Compute: thread-group id component (an SGPR).
    GroupId(u8),
    /// Compute: thread id within the group, component (a VGPR).
    ThreadIdInGroup(u8),
    /// Compute: the thread-group info SGPR (wave index and count).
    GroupInfo,
    /// Mesh: v5, the group id times the group size (read as uniform).
    MeshGroup,
    /// Mesh: s3, the wave's index in the group in bits 24-27.
    MergedWaveInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Barycentric {
    PerspectiveSample,
    PerspectiveCenter,
    PerspectiveCentroid,
    PerspectivePullModel,
    LinearSample,
    LinearCenter,
    LinearCentroid,
}

/// The pixel input VGPRs in hardware order: one entry per
/// `SPI_PS_INPUT_ADDR` bit.
const PS_VGPRS: [(u8, Option<Barycentric>); 16] = [
    (2, Some(Barycentric::PerspectiveSample)),
    (2, Some(Barycentric::PerspectiveCenter)),
    (2, Some(Barycentric::PerspectiveCentroid)),
    (3, Some(Barycentric::PerspectivePullModel)),
    (2, Some(Barycentric::LinearSample)),
    (2, Some(Barycentric::LinearCenter)),
    (2, Some(Barycentric::LinearCentroid)),
    (1, None), // line stipple
    (1, None), // position x
    (1, None), // y
    (1, None), // z
    (1, None), // w
    (1, None), // front face
    (1, None), // ancillary
    (1, None), // sample coverage
    (1, None), // fixed-point position
];

fn ps_system(bit: usize) -> Input {
    match bit {
        7 => Input::LineStipple,
        8..=11 => Input::Position(bit as u8 - 8),
        12 => Input::FrontFace,
        13 => Input::Ancillary,
        14 => Input::SampleCoverage,
        _ => Input::FixedPosition,
    }
}

/// An attribute channel of the input signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attribute {
    pub usage: Usage,
    pub row: u8,
    pub channel: u8,
    /// The upper f16 half of the channel (packed fp16 inputs).
    pub high: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Interp {
    /// This site's result (`v_interp_p2*`) is the attribute interpolated
    /// with `barycentric`; `first` are the `v_interp_p1*` halves it
    /// completes (one per path where the compiler shares a first half).
    Interpolated {
        attribute: Attribute,
        barycentric: Barycentric,
        first: Vec<Site>,
    },
    /// One vertex's value (`v_interp_mov_f32`), as encoded: 0 for P10,
    /// 1 for P20, 2 for P0 (the provoking vertex).
    Vertex { attribute: Attribute, vertex: u8 },
    /// A half of an interpolation whose i or j is computed rather than
    /// loaded: each half evaluates as the hardware does, from the
    /// attribute's vertex values (`v_interp_p1*`: P0 + i P10, with P10 =
    /// P1 - P0; `v_interp_p2*`: its old dst + j P20, with P20 = P2 - P0).
    Weighted { attribute: Attribute },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Color(u8),
    /// Depth, stencil, sample mask (channels as `DB_SHADER_CONTROL` enables).
    Depth,
    Null,
    Position(u8),
    Param {
        usage: Usage,
        row: u8,
    },
    /// `param0` of a vertex shader without outputs: the hardware wants one
    /// parameter export regardless.
    Unread,
    /// The primitive export of a merged or mesh stage.
    Primitive,
    /// A mesh program's per-primitive output (a row of `PSG1`).
    PrimitiveParam {
        usage: Usage,
        row: u8,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Export {
    pub site: Site,
    pub target: Target,
    /// Per channel, as the instruction enables them.
    pub values: [Option<Value>; 4],
    /// Two f16 values per dword.
    pub compressed: bool,
    /// The program's last export (for pixels: kills the lanes not in EXEC).
    pub done: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Io {
    /// Input values the hardware loads, with their meaning; other VGPRs
    /// read before written hold undefined values.
    pub inputs: Vec<(Value, Input)>,
    pub interps: Vec<(Site, Interp)>,
    pub exports: Vec<Export>,
    /// Compute: how many SGPRs the hardware initializes
    /// ([`ComputeIo::initialized_sgprs`](crate::native::ComputeIo::initialized_sgprs)).
    pub initialized_sgprs: Option<u8>,
}

/// Raises the I/O of `p`, built from `native`'s patched code. Fails for
/// stages whose stage data is not read and on constructs not covered yet.
pub fn raise(p: &Program, native: &NativeProgram) -> Result<Io, ShaderError> {
    let _zone = vx_tracy::zone!("shader: I/O");
    let unsupported = |offset, what| ShaderError::Unsupported { offset, what };
    let (loaded, ps_inputs, params) = match (&native.io, native.stage) {
        (
            StageIo::Ps {
                inputs, input_addr, ..
            },
            HwStage::Ps,
        ) => {
            // A pixel shader exports no parameters; `[]` never reaches `Unread`.
            let loaded = ps_vgprs(*input_addr)
                .into_iter()
                .map(|(r, i)| (Reg::V(r), i))
                .collect();
            (loaded, &inputs[..], &[][..])
        }
        (StageIo::Vs { inputs, outputs }, HwStage::Vs) => {
            let mut loaded = vec![
                (Reg::V(0), Input::VertexId),
                (Reg::V(2), Input::PrimitiveId),
                (Reg::V(3), Input::InstanceId),
            ];
            for i in inputs {
                for channel in (0..4).filter(|c| i.mask >> c & 1 != 0) {
                    let input = Input::Attribute {
                        row: i.row,
                        channel,
                    };
                    loaded.push((Reg::V(i.vgpr + channel), input));
                }
            }
            (loaded, &[][..], &outputs[..])
        }
        // Compute: thread ids in v0-v2, group ids and the group info in the
        // SGPRs after the user data.
        (StageIo::Cs(cs), HwStage::Cs) => {
            let (ids, info) = cs.system_sgprs();
            let mut loaded: Vec<(Reg, Input)> = (0..cs.thread_id_vgprs())
                .map(|c| (Reg::V(c), Input::ThreadIdInGroup(c)))
                .collect();
            for (c, s) in ids.into_iter().enumerate() {
                if let Some(s) = s {
                    loaded.push((Reg::S(s), Input::GroupId(c as u8)));
                }
            }
            loaded.extend(info.map(|s| (Reg::S(s), Input::GroupInfo)));
            (loaded, &[][..], &[][..])
        }
        (StageIo::Ms(ms), HwStage::Ms) => {
            // The group input, and the phis that may carry it past a join.
            let mut group: Vec<Value> = p
                .inputs
                .iter()
                .filter(|i| i.0 == Reg::V(5))
                .map(|i| i.1)
                .collect();
            // No lane is active over the EXEC-zero edge of s_cbranch_execz or
            // _execnz, the same case as a partial-EXEC write below.
            let no_lanes = |q: usize, b: usize| match (
                p.blocks[q].insts.last().map(Inst::name),
                p.blocks[q].exit,
            ) {
                (Some("s_cbranch_execz"), Exit::Branch { taken, not_taken }) => {
                    taken == b && not_taken != b
                }
                (Some("s_cbranch_execnz"), Exit::Branch { taken, not_taken }) => {
                    not_taken == b && taken != b
                }
                _ => false,
            };
            while let Some(v) = p
                .blocks
                .iter()
                .enumerate()
                .flat_map(|(b, k)| k.phis.iter().map(move |f| (b, f)))
                .find_map(|(b, f)| {
                    let mut args = f.args.iter().zip(&p.blocks[b].preds);
                    let carried = args.any(|(a, &q)| group.contains(a) && !no_lanes(q, b));
                    (carried && !group.contains(&f.value)).then_some(f.value)
                })
            {
                group.push(v);
            }
            // The group input holds the same value in every lane only as the
            // first lane reads it. A write to v5 reads its old value too, which
            // only lanes outside EXEC keep.
            // shortcut: writes that may keep the old v5 in active lanes
            // (v_fmac_f32's accumulator, a 16-bit half or d16 load,
            // v_writelane_b32, v_movreld_b32, DPP that skips lanes) and
            // partial-EXEC writes pass; check those too if a mesh program
            // writes v5 that way.
            let per_lane = p.blocks.iter().flat_map(|b| &b.insts).find(|i| {
                i.read(Reg::V(5)).is_some_and(|v| group.contains(&v))
                    && i.name() != "v_readfirstlane_b32"
                    && (i.write(Reg::V(5)).is_none() || operand_reads(p, i).contains(&Reg::V(5)))
            });
            if let Some(i) = per_lane {
                return Err(unsupported(
                    i.machine.offset,
                    "the mesh group input read per lane",
                ));
            }
            let loaded = vec![
                (Reg::V(5), Input::MeshGroup),
                (Reg::S(3), Input::MergedWaveInfo),
            ];
            (loaded, &[][..], &ms.outputs[..])
        }
        _ => return Err(unsupported(0, "I/O of this stage")),
    };
    let inputs: Vec<(Value, Input)> = p
        .inputs
        .iter()
        .filter_map(|&(reg, v)| loaded.iter().find(|l| l.0 == reg).map(|l| (v, l.1)))
        .collect();
    let input_of = |v: Value| inputs.iter().find(|i| i.0 == v).map(|i| i.1);
    let attribute = |inst: &Inst, attr: &Operand| match *attr {
        Operand::Attr { index, chan, high } => ps_inputs
            .iter()
            .find(|i: &&PsInput| i.attr == index)
            .map(|i| Attribute {
                usage: i.usage,
                row: i.row,
                channel: chan,
                high,
            })
            .ok_or(unsupported(
                inst.machine.offset,
                "an interpolated attribute the stage data does not list",
            )),
        _ => Err(unsupported(inst.machine.offset, "an interpolation operand")),
    };
    // A VGPR value's barycentric kind and index, if it is one as loaded.
    let barycentric = |v: Option<Value>| match v.and_then(input_of) {
        Some(Input::Barycentric { kind, index }) => Some((kind, index)),
        _ => None,
    };

    let mut io = Io {
        inputs: inputs.clone(),
        initialized_sgprs: match &native.io {
            StageIo::Cs(cs) => Some(cs.initialized_sgprs()),
            _ => None,
        },
        ..Io::default()
    };
    let defs: rustc_hash::FxHashMap<Value, Site> = p
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(b, block)| {
            block
                .insts
                .iter()
                .enumerate()
                .flat_map(move |(i, inst)| inst.writes.iter().map(move |w| (w.1, (b, i))))
        })
        .collect();
    let phis: rustc_hash::FxHashMap<Value, (usize, usize)> = p
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(b, block)| {
            block
                .phis
                .iter()
                .enumerate()
                .map(move |(i, phi)| (phi.value, (b, i)))
        })
        .collect();
    let halves = Halves {
        p,
        defs: &defs,
        phis: &phis,
    };
    for (b, block) in p.blocks.iter().enumerate() {
        for (i, inst) in block.insts.iter().enumerate() {
            let site = (b, i);
            let at = inst.machine.offset;
            let name = inst.name();
            match &inst.fields {
                Fields::Vintrp { dst, src, attr } => {
                    let attribute = attribute(inst, attr)?;
                    match (name, *src) {
                        ("v_interp_mov_f32", Operand::Const(vertex)) => {
                            io.interps
                                .push((site, Interp::Vertex { attribute, vertex }));
                        }
                        ("v_interp_p1_f32", _) => {}
                        ("v_interp_p2_f32", Operand::Vector { reg, .. }) => {
                            let Operand::Vector { reg: d, .. } = *dst else {
                                return Err(unsupported(at, "an interpolation operand"));
                            };
                            // The first half's result is this one's old dst.
                            let interp = halves
                                .pair(
                                    attr,
                                    inst.read(Reg::V(d)),
                                    inst.read(Reg::V(reg)),
                                    &barycentric,
                                )
                                .map_err(|what| unsupported(at, what))?;
                            push_pair(&mut io, site, interp, attribute);
                        }
                        _ => return Err(unsupported(at, "an interpolation form")),
                    }
                }
                Fields::Valu(v) if name.starts_with("v_interp_") => match name {
                    "v_interp_p1ll_f16" => {}
                    "v_interp_p2_f16" => {
                        let attribute = attribute(inst, &v.src[0])?;
                        let read = |k: usize| match v.src.get(k) {
                            Some(&Operand::Vector { reg, .. }) => inst.read(Reg::V(reg)),
                            _ => None,
                        };
                        let interp = halves
                            .pair(&v.src[0], read(2), read(1), &barycentric)
                            .map_err(|what| unsupported(at, what))?;
                        push_pair(&mut io, site, interp, attribute);
                    }
                    _ => return Err(unsupported(at, "an interpolation form")),
                },
                Fields::Exp {
                    target,
                    src,
                    compr,
                    done,
                    ..
                } => {
                    let target = match *target {
                        t @ 0..=7 => Target::Color(t),
                        8 => Target::Depth,
                        9 => Target::Null,
                        t @ 12..=16 => Target::Position(t - 12),
                        20 => Target::Primitive,
                        32 if params.is_empty() => Target::Unread,
                        t @ 32..=63 => {
                            // Bit 7: a mesh program's per-primitive output.
                            let o = params.iter().find(|o| o.param & 0x7F == t - 32).ok_or(
                                unsupported(at, "a parameter export the stage data does not list"),
                            )?;
                            let (usage, row) = (o.usage, o.row);
                            if o.param & 0x80 != 0 {
                                Target::PrimitiveParam { usage, row }
                            } else {
                                Target::Param { usage, row }
                            }
                        }
                        _ => return Err(unsupported(at, "an export target")),
                    };
                    let values = src.map(|s| match s {
                        Some(Operand::Vector { reg, .. }) => inst.read(Reg::V(reg)),
                        _ => None,
                    });
                    io.exports.push(Export {
                        site,
                        target,
                        values,
                        compressed: *compr,
                        done: *done,
                    });
                }
                _ => {}
            }
        }
    }
    Ok(io)
}

/// The pixel input VGPRs that `addr` enables, with their meaning.
fn ps_vgprs(addr: u32) -> Vec<(u8, Input)> {
    let mut out = Vec::new();
    let mut next = 0u8;
    for (bit, &(count, kind)) in PS_VGPRS.iter().enumerate() {
        if addr >> bit & 1 == 0 {
            continue;
        }
        for index in 0..count {
            let input = match kind {
                Some(kind) => Input::Barycentric { kind, index },
                None => ps_system(bit),
            };
            out.push((next + index, input));
        }
        next += count;
    }
    out
}

/// An interpolation before its attribute is known: `barycentric` none
/// when i or j is computed.
struct Pair {
    barycentric: Option<Barycentric>,
    first: Vec<Site>,
}

impl Pair {
    fn with(self, attribute: Attribute) -> Interp {
        match self.barycentric {
            Some(barycentric) => Interp::Interpolated {
                attribute,
                barycentric,
                first: self.first,
            },
            None => Interp::Weighted { attribute },
        }
    }
}

/// Records interpolation `pair` at `site`, and its first halves too when
/// they evaluate on their own (computed barycentrics).
fn push_pair(io: &mut Io, site: Site, pair: Pair, attribute: Attribute) {
    if pair.barycentric.is_none() {
        for &f in &pair.first {
            if !io.interps.iter().any(|(s, _)| *s == f) {
                io.interps.push((f, Interp::Weighted { attribute }));
            }
        }
    }
    io.interps.push((site, pair.with(attribute)));
}

/// Finds the first halves of interpolations.
struct Halves<'a> {
    p: &'a Program,
    defs: &'a rustc_hash::FxHashMap<Value, Site>,
    phis: &'a rustc_hash::FxHashMap<Value, (usize, usize)>,
}

impl Halves<'_> {
    /// The interpolation whose second half reads the first half's result
    /// `acc`, the barycentric `j`, and attribute `attr`: every first half
    /// must read the same attribute channel. With j and every first half's
    /// i loaded as one kind's, the pair interpolates with that kind;
    /// otherwise each half evaluates on its own (`Interp::Weighted`).
    fn pair(
        &self,
        attr: &Operand,
        acc: Option<Value>,
        j: Option<Value>,
        barycentric: &impl Fn(Option<Value>) -> Option<(Barycentric, u8)>,
    ) -> Result<Pair, &'static str> {
        let mut first = Vec::new();
        self.sites(
            acc.ok_or("an interpolation without its first half")?,
            &mut Vec::new(),
            &mut first,
        )?;
        let mut kind = match barycentric(j) {
            Some((kind, 1)) => Some(kind),
            _ => None,
        };
        for &(b, i) in &first {
            let inst = &self.p.blocks[b].insts[i];
            let (a, i) = match &inst.fields {
                Fields::Vintrp {
                    src: Operand::Vector { reg, .. },
                    attr,
                    ..
                } if inst.name() == "v_interp_p1_f32" => (*attr, inst.read(Reg::V(*reg))),
                Fields::Valu(v) if inst.name() == "v_interp_p1ll_f16" => match v.src.get(1) {
                    Some(&Operand::Vector { reg, .. }) => (v.src[0], inst.read(Reg::V(reg))),
                    _ => return Err("an interpolation without its first half"),
                },
                _ => return Err("an interpolation without its first half"),
            };
            if a != *attr {
                return Err("interpolation halves of different attributes");
            }
            if kind.is_some_and(|k| barycentric(i) != Some((k, 0))) {
                kind = None;
            }
        }
        Ok(Pair {
            barycentric: kind,
            first,
        })
    }

    /// The instructions `v` comes from, through phis (`seen`: phis on the
    /// way; a loop back to one adds nothing).
    fn sites(
        &self,
        v: Value,
        seen: &mut Vec<Value>,
        out: &mut Vec<Site>,
    ) -> Result<(), &'static str> {
        if let Some(&site) = self.defs.get(&v) {
            if !out.contains(&site) {
                out.push(site);
            }
            return Ok(());
        }
        let &(b, i) = self
            .phis
            .get(&v)
            .ok_or("an interpolation without its first half")?;
        if !seen.contains(&v) {
            seen.push(v);
            for &a in &self.p.blocks[b].phis[i].args {
                self.sites(a, seen, out)?;
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::build;
    use crate::native::{ComputeIo, MeshIo, PsInput, StageIo, Usage, VsInput, VsOutput};

    const S_ENDPGM: u32 = 0xBF81_0000;
    const V_MOV_B32: u16 = 0x001;
    const V_READFIRSTLANE_B32: u16 = 0x002;
    const V_ADD_F32: u8 = 0x03;

    /// `v<reg>` as a 9-bit source field.
    const fn v(reg: u8) -> u16 {
        256 + reg as u16
    }

    // VOP1: bits 31:25 = 0x3F, opcode at 16:9.
    const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    // VOP2: opcode at 31:25, vsrc1 at 16:9.
    const fn vop2(op: u8, vdst: u8, vsrc1: u8, src0: u16) -> u32 {
        (op as u32) << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    // SOP1 `s_mov_b32` (opcode 3): dst at 22:16, src0 at 7:0.
    const fn s_mov_b32(dst: u8, src: u8) -> u32 {
        0xBE80_0000 | (dst as u32) << 16 | 3 << 8 | src as u32
    }

    // VINTRP `v_interp_mov_f32` (opcode 2): vsrc at 7:0, chan at 9:8, attr at 15:10, dst at 25:18.
    const fn interp_mov(vdst: u8, vsrc: u8, attr: u8, chan: u8) -> u32 {
        0x32u32 << 26
            | 2 << 16
            | (vdst as u32) << 18
            | (attr as u32) << 10
            | (chan as u32) << 8
            | vsrc as u32
    }

    // EXP (encoding 0x3E): target at 9:4, done at 11, sources at 3:0, VGPR numbers in the second word.
    const fn exp(target: u8, srcs: [Option<u8>; 4], done: bool) -> [u32; 2] {
        let mut w0 = 0x3Eu32 << 26 | (target as u32) << 4 | (done as u32) << 11;
        let mut w1 = 0u32;
        let mut i = 0;
        while i < 4 {
            if let Some(reg) = srcs[i] {
                w0 |= 1 << i;
                w1 |= (reg as u32) << (8 * i);
            }
            i += 1;
        }
        [w0, w1]
    }

    fn program(mut all: Vec<u32>) -> Program {
        all.push(S_ENDPGM);
        let bytes: Vec<u8> = all.into_iter().flat_map(u32::to_le_bytes).collect();
        build(&bytes, false, 16).expect("build")
    }

    fn native(stage: HwStage, io: StageIo) -> NativeProgram {
        NativeProgram {
            stage,
            wave64: false,
            vgprs: 16,
            layout: Vec::new(),
            used: Vec::new(),
            io,
            code: Vec::new(),
        }
    }

    fn ps(inputs: Vec<PsInput>, input_addr: u32) -> StageIo {
        StageIo::Ps {
            inputs,
            input_addr,
            db_shader_control: 0,
            cb_shader_mask: 0,
            patches: Vec::new(),
        }
    }

    fn ps_input(attr: u8, row: u8) -> PsInput {
        PsInput {
            usage: Usage::Generic,
            row,
            mask: 0xF,
            attr,
            flat: false,
            fp16: false,
            pack2: false,
            row2: 0,
        }
    }

    fn input_at(p: &Program, io: &Io, reg: Reg) -> Option<Input> {
        let value = p.inputs.iter().find(|(r, _)| *r == reg).map(|&(_, v)| v)?;
        io.inputs.iter().find(|(v, _)| *v == value).map(|&(_, i)| i)
    }

    fn input_value(p: &Program, reg: Reg) -> Value {
        p.inputs
            .iter()
            .find(|(r, _)| *r == reg)
            .map(|&(_, v)| v)
            .expect("input")
    }

    #[test]
    fn ps_vgprs_assigns_only_the_enabled_inputs_in_order() {
        assert!(ps_vgprs(0).is_empty());
        assert_eq!(
            ps_vgprs(0b1),
            vec![
                (
                    0,
                    Input::Barycentric {
                        kind: Barycentric::PerspectiveSample,
                        index: 0
                    }
                ),
                (
                    1,
                    Input::Barycentric {
                        kind: Barycentric::PerspectiveSample,
                        index: 1
                    }
                ),
            ]
        );
        assert_eq!(
            ps_vgprs(0b10),
            vec![
                (
                    0,
                    Input::Barycentric {
                        kind: Barycentric::PerspectiveCenter,
                        index: 0
                    }
                ),
                (
                    1,
                    Input::Barycentric {
                        kind: Barycentric::PerspectiveCenter,
                        index: 1
                    }
                ),
            ]
        );
        assert_eq!(
            ps_vgprs(0b1001),
            vec![
                (
                    0,
                    Input::Barycentric {
                        kind: Barycentric::PerspectiveSample,
                        index: 0
                    }
                ),
                (
                    1,
                    Input::Barycentric {
                        kind: Barycentric::PerspectiveSample,
                        index: 1
                    }
                ),
                (
                    2,
                    Input::Barycentric {
                        kind: Barycentric::PerspectivePullModel,
                        index: 0
                    }
                ),
                (
                    3,
                    Input::Barycentric {
                        kind: Barycentric::PerspectivePullModel,
                        index: 1
                    }
                ),
                (
                    4,
                    Input::Barycentric {
                        kind: Barycentric::PerspectivePullModel,
                        index: 2
                    }
                ),
            ]
        );
        assert_eq!(
            ps_vgprs(0xFF80),
            vec![
                (0, Input::LineStipple),
                (1, Input::Position(0)),
                (2, Input::Position(1)),
                (3, Input::Position(2)),
                (4, Input::Position(3)),
                (5, Input::FrontFace),
                (6, Input::Ancillary),
                (7, Input::SampleCoverage),
                (8, Input::FixedPosition),
            ]
        );
        // Bits 0, 8 and 12: two barycentric VGPRs, then position x, then front face.
        assert_eq!(
            ps_vgprs(0x1101),
            vec![
                (
                    0,
                    Input::Barycentric {
                        kind: Barycentric::PerspectiveSample,
                        index: 0
                    }
                ),
                (
                    1,
                    Input::Barycentric {
                        kind: Barycentric::PerspectiveSample,
                        index: 1
                    }
                ),
                (2, Input::Position(0)),
                (3, Input::FrontFace),
            ]
        );
        assert_eq!(ps_system(6), Input::FixedPosition);
        assert_eq!(ps_system(16), Input::FixedPosition);
    }

    #[test]
    fn raise_refuses_stage_data_of_another_stage() {
        let empty = program(Vec::new());
        for (stage, io) in [
            (HwStage::Ps, StageIo::None),
            (HwStage::Vs, ps(Vec::new(), 0)),
            (
                HwStage::Cs,
                StageIo::Vs {
                    inputs: Vec::new(),
                    outputs: Vec::new(),
                },
            ),
        ] {
            let err = raise(&empty, &native(stage, io)).unwrap_err();
            assert!(
                matches!(
                    err,
                    ShaderError::Unsupported {
                        offset: 0,
                        what: "I/O of this stage"
                    }
                ),
                "unexpected error: {err:?}"
            );
        }
    }

    #[test]
    fn vertex_inputs_map_the_ids_and_only_the_masked_attribute_channels() {
        let io = StageIo::Vs {
            inputs: vec![VsInput {
                usage: Usage::Generic,
                row: 2,
                mask: 0b0101,
                vgpr: 4,
            }],
            outputs: Vec::new(),
        };
        let p = program(vec![
            vop2(V_ADD_F32, 7, 2, v(0)), // v_add_f32 v7, v0, v2
            vop2(V_ADD_F32, 8, 4, v(3)), // v_add_f32 v8, v3, v4
            vop2(V_ADD_F32, 9, 6, v(7)), // v_add_f32 v9, v7, v6
        ]);
        let raised = raise(&p, &native(HwStage::Vs, io)).expect("raise");
        assert_eq!(raised.inputs.len(), 5);
        assert_eq!(input_at(&p, &raised, Reg::V(0)), Some(Input::VertexId));
        assert_eq!(input_at(&p, &raised, Reg::V(2)), Some(Input::PrimitiveId));
        assert_eq!(input_at(&p, &raised, Reg::V(3)), Some(Input::InstanceId));
        assert_eq!(
            input_at(&p, &raised, Reg::V(4)),
            Some(Input::Attribute { row: 2, channel: 0 })
        );
        assert_eq!(
            input_at(&p, &raised, Reg::V(6)),
            Some(Input::Attribute { row: 2, channel: 2 })
        );
        assert_eq!(input_at(&p, &raised, Reg::V(5)), None);
        assert!(raised.interps.is_empty());
        assert!(raised.exports.is_empty());
        assert_eq!(raised.initialized_sgprs, None);
    }

    #[test]
    fn vertex_exports_name_positions_and_listed_parameters() {
        let outputs = vec![VsOutput {
            usage: Usage::Generic,
            row: 7,
            param: 0,
            fp16: false,
            pack2: false,
        }];
        let io = StageIo::Vs {
            inputs: Vec::new(),
            outputs,
        };
        let mut w = vec![vop1(V_MOV_B32, 1, v(0))]; // v_mov_b32 v1, v0
        w.extend(exp(12, [Some(1), None, None, None], true)); // exp pos0 v1 done
        w.extend(exp(32, [Some(1), None, None, None], false)); // exp param0 v1
        let p = program(w);
        let raised = raise(&p, &native(HwStage::Vs, io)).expect("raise");
        assert_eq!(raised.exports.len(), 2);
        let pos = &raised.exports[0];
        assert_eq!(pos.target, Target::Position(0));
        assert_eq!(pos.site, (0, 1));
        assert!(pos.done);
        assert!(!pos.compressed);
        let v1 = p.blocks[0].insts[0].writes[0].1;
        assert_eq!(pos.values, [Some(v1), None, None, None]);
        let param = &raised.exports[1];
        assert_eq!(
            param.target,
            Target::Param {
                usage: Usage::Generic,
                row: 7
            }
        );
        assert_eq!(param.site, (0, 2));
        assert!(!param.done);
    }

    #[test]
    fn vertex_parameter_export_without_outputs_is_unread_and_bad_targets_are_refused() {
        let no_outputs = || StageIo::Vs {
            inputs: Vec::new(),
            outputs: Vec::new(),
        };
        let mut w = vec![vop1(V_MOV_B32, 1, v(0))];
        w.extend(exp(32, [Some(1), None, None, None], true));
        let p = program(w);
        let raised = raise(&p, &native(HwStage::Vs, no_outputs())).expect("raise");
        assert_eq!(raised.exports[0].target, Target::Unread);

        let p = program(exp(17, [None; 4], false).to_vec());
        let err = raise(&p, &native(HwStage::Vs, no_outputs())).unwrap_err();
        assert!(
            matches!(
                err,
                ShaderError::Unsupported {
                    offset: 0,
                    what: "an export target"
                }
            ),
            "{err:?}"
        );

        let outputs = vec![VsOutput {
            usage: Usage::Generic,
            row: 7,
            param: 0,
            fp16: false,
            pack2: false,
        }];
        let p = program(exp(33, [None; 4], false).to_vec());
        let err = raise(
            &p,
            &native(
                HwStage::Vs,
                StageIo::Vs {
                    inputs: Vec::new(),
                    outputs,
                },
            ),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ShaderError::Unsupported {
                    offset: 0,
                    what: "a parameter export the stage data does not list"
                }
            ),
            "{err:?}"
        );
    }

    #[test]
    fn compute_inputs_follow_the_enabled_system_sgprs() {
        let cs = |rsrc2| {
            StageIo::Cs(ComputeIo {
                rsrc2,
                threads: [8, 8, 1],
            })
        };
        // User SGPRs 4 (s0-s3); group id x (s4) and z (s5), group info (s6); one thread id (v0).
        let p = program(vec![
            vop1(V_MOV_B32, 1, v(0)), // v_mov_b32 v1, v0
            s_mov_b32(7, 4),          // s_mov_b32 s7, s4
            s_mov_b32(8, 5),          // s_mov_b32 s8, s5
            s_mov_b32(9, 6),          // s_mov_b32 s9, s6
        ]);
        let raised = raise(
            &p,
            &native(HwStage::Cs, cs(4 << 1 | 1 << 7 | 1 << 9 | 1 << 10)),
        )
        .expect("raise");
        assert_eq!(
            input_at(&p, &raised, Reg::V(0)),
            Some(Input::ThreadIdInGroup(0))
        );
        assert_eq!(input_at(&p, &raised, Reg::S(4)), Some(Input::GroupId(0)));
        assert_eq!(input_at(&p, &raised, Reg::S(5)), Some(Input::GroupId(2)));
        assert_eq!(input_at(&p, &raised, Reg::S(6)), Some(Input::GroupInfo));
        assert_eq!(raised.inputs.len(), 4);
        assert_eq!(raised.initialized_sgprs, Some(7));

        // Three thread ids (v0-v2), ids x, y and z (s4-s6), info (s7), scratch (bit 0).
        let rsrc2 = 4 << 1 | 1 << 7 | 1 << 8 | 1 << 9 | 1 << 10 | 2 << 11 | 1;
        let p = program(vec![
            vop1(V_MOV_B32, 3, v(0)),
            vop1(V_MOV_B32, 4, v(1)),
            vop1(V_MOV_B32, 5, v(2)),
            s_mov_b32(8, 4),
            s_mov_b32(9, 5),
            s_mov_b32(10, 6),
            s_mov_b32(11, 7),
        ]);
        let raised = raise(&p, &native(HwStage::Cs, cs(rsrc2))).expect("raise");
        for (reg, expected) in [
            (Reg::V(0), Input::ThreadIdInGroup(0)),
            (Reg::V(1), Input::ThreadIdInGroup(1)),
            (Reg::V(2), Input::ThreadIdInGroup(2)),
            (Reg::S(4), Input::GroupId(0)),
            (Reg::S(5), Input::GroupId(1)),
            (Reg::S(6), Input::GroupId(2)),
            (Reg::S(7), Input::GroupInfo),
        ] {
            assert_eq!(input_at(&p, &raised, reg), Some(expected), "{reg:?}");
        }
        assert_eq!(raised.inputs.len(), 7);
        assert_eq!(raised.initialized_sgprs, Some(9));
    }

    #[test]
    fn pixel_inputs_interp_mov_and_exports_follow_the_stage_data() {
        let mut w = vec![
            vop2(V_ADD_F32, 3, 1, v(0)), // v_add_f32 v3, v0, v1
            interp_mov(2, 0, 5, 1),      // v_interp_mov_f32 v2, v0, attr5.y
        ];
        w.extend(exp(0, [Some(2), Some(1), None, None], true)); // exp mrt0 v2, v1, -, - done
        let p = program(w);
        let raised = raise(&p, &native(HwStage::Ps, ps(vec![ps_input(5, 3)], 0b1))).expect("raise");
        assert_eq!(
            input_at(&p, &raised, Reg::V(0)),
            Some(Input::Barycentric {
                kind: Barycentric::PerspectiveSample,
                index: 0
            })
        );
        assert_eq!(
            input_at(&p, &raised, Reg::V(1)),
            Some(Input::Barycentric {
                kind: Barycentric::PerspectiveSample,
                index: 1
            })
        );
        assert_eq!(raised.inputs.len(), 2);
        assert_eq!(
            raised.interps,
            vec![(
                (0, 1),
                Interp::Vertex {
                    attribute: Attribute {
                        usage: Usage::Generic,
                        row: 3,
                        channel: 1,
                        high: false
                    },
                    vertex: 0,
                }
            )]
        );
        let export = &raised.exports[0];
        assert_eq!(export.target, Target::Color(0));
        assert_eq!(export.site, (0, 2));
        assert!(export.done);
        assert!(!export.compressed);
        let v2 = p.blocks[0].insts[1].writes[0].1;
        assert_eq!(
            export.values,
            [Some(v2), Some(input_value(&p, Reg::V(1))), None, None]
        );
        assert_eq!(raised.initialized_sgprs, None);
    }

    #[test]
    fn pixel_exports_name_depth_and_null_and_unknown_attributes_are_refused() {
        let mut w = exp(8, [None; 4], false).to_vec(); // exp mrtz
        w.extend(exp(9, [None; 4], true)); // exp null done
        let p = program(w);
        let raised = raise(&p, &native(HwStage::Ps, ps(Vec::new(), 0))).expect("raise");
        assert_eq!(
            raised
                .exports
                .iter()
                .map(|e| (e.target, e.done))
                .collect::<Vec<_>>(),
            vec![(Target::Depth, false), (Target::Null, true)]
        );
        assert!(raised.exports.iter().all(|e| e.values == [None; 4]));

        let p = program(vec![interp_mov(2, 0, 5, 0)]);
        let err = raise(&p, &native(HwStage::Ps, ps(Vec::new(), 0))).unwrap_err();
        assert!(
            matches!(
                err,
                ShaderError::Unsupported {
                    offset: 0,
                    what: "an interpolated attribute the stage data does not list"
                }
            ),
            "{err:?}"
        );
    }

    #[test]
    fn mesh_group_input_must_be_read_as_the_first_lane() {
        let mesh = || {
            StageIo::Ms(MeshIo {
                outputs: Vec::new(),
                clip_cntl: 0,
                threads: 64,
                max_vertices: 0,
                max_primitives: 0,
                topology: 2,
                lds_bytes: 0,
            })
        };
        let p = program(vec![vop2(V_ADD_F32, 1, 5, v(0))]); // v_add_f32 v1, v0, v5
        let err = raise(&p, &native(HwStage::Ms, mesh())).unwrap_err();
        assert!(
            matches!(
                err,
                ShaderError::Unsupported {
                    offset: 0,
                    what: "the mesh group input read per lane"
                }
            ),
            "{err:?}"
        );

        let p = program(vec![vop1(V_READFIRSTLANE_B32, 10, v(5))]); // v_readfirstlane_b32 s10, v5
        let raised = raise(&p, &native(HwStage::Ms, mesh())).expect("raise");
        assert_eq!(input_at(&p, &raised, Reg::V(5)), Some(Input::MeshGroup));
        assert_eq!(raised.inputs.len(), 1);
        assert_eq!(raised.initialized_sgprs, None);
    }
}
