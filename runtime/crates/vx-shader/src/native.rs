//! Native GFX10 programs that the console compiler stores in a `DXIL` part.
//!
//! An `XDAT` index after the program header lists blobs stored around the
//! bitcode; one or more of them hold native programs, zlib-packed (a vertex
//! shader can carry two: compiled for use with and without a geometry
//! shader). Layout as observed in shipped titles (index offsets are relative
//! to the part data):
//!
//! ```text
//! +0x18 "XDAT"  u32 entry count, u32 (0x24 seen), then per entry:
//!               u32 kind, u32 offset, u32 size
//! kind 0x0d     "XBCH" u32 version (3), u64 packed size, u64 unpacked size,
//!               zlib stream
//! unpacked      "FSSM" u32 version (0x101), u64 payload size, payload
//! payload +0x00 u64 graphics slot count (6)
//!         +0x08 u64 record offsets: LS HS ES GS VS PS (0x08..0x30),
//!               mesh 0x48, compute 0x60; unused ones are 0xDEADBEEF_DEADBEEF
//! record  +0x00 u64 code offset, +0x08 u64 code size (payload-relative),
//!         +0x14 u32 flags: bit 5 wave32 (else wave64)
//!         +0x28 u64 root layout table, +0x30 u64 used-resource table
//!               (payload-relative), +0x38 u32 and +0x3c u32 their counts
//!         +0x50 u32 bits 0-9 VGPRs used, bits 20-27 SGPRs used
//! layout  20 B: u32 root type, u32 table offset (dwords), u32 user SGPRs,
//!               u32 base register, u8 first user-data dword, u8 root slot,
//!               u16 0
//! used    20 B: u8 resource type, u8 root type, u16 0, u32 table offset
//!               (dwords), u32 lower bound, u32 stride, u8 descriptor
//!               dwords, u8 first user-data dword, u8 root slot, u8 0
//! ```
//!
//! Stage data follows the record; offsets from its end (E = record + 0x54):
//!
//! ```text
//! PS  E+0x24  32 inputs of 8 B: u8 usage, u8 signature row, u8 channel
//!             mask, u8 attribute (v_interp `attr`), u8 default, u8 second
//!             row (of a packed pair), u8 parameter slot, u8 flags (bit 0
//!             flat, 1 linear, 3 fp16, 4 fp16 packed); E+0x124 u32 count
//!     E+0x134 u32 SPI_PS_INPUT_ADDR, E+0x138 u32 DB_SHADER_CONTROL
//!     E+0x13c u32 CB_SHADER_MASK (four channel bits per logical MRT)
//!     E+0x148 u32 export patch size (dwords), E+0x14c 8 patches, one per
//!             MRT: u32 code offset (dwords, -1 none), then the export code
//!             for each color format in 10 slots of 10 dwords (ZERO, 32_R,
//!             32_GR, 32_AR, FP16, UNORM16, SNORM16, UINT16, SINT16, 32_ABGR)
//! VS  E+0x24  32 inputs of 5 B: u8 usage, u8 row, u8 channel mask, u8 VGPR
//!             of channel 0 (channel k in VGPR + k), u8 highest channel;
//!             E+0xc4 u32 count
//!     E+0xc8  32 outputs of 6 B: u8 usage, u8 row, u8 parameter (`exp
//!             param<n>`), u8 row again, u8 slot, u8 flags (bit 0 fp16,
//!             bit 1 two fp16 values per dword); E+0x188 u32 count
//! CS  E+0x24  u32 COMPUTE_PGM_RSRC2, E+0x28 u32 x3 thread-group size
//! MS  E+0xc8  outputs as VS, E+0x188 count; the param byte's bit 7 marks a
//!             per-primitive output (`PSG1` row); the 3 bytes more are the
//!             second row of a packed pair, a slot, flags (bit 0 fp16, bit 1
//!             two fp16 elements packed)
//!     E+0x18c u32 SPI_VS_OUT_CONFIG, SPI_SHADER_POS_FORMAT,
//!             PA_CL_VS_OUT_CNTL, VGT_STRMOUT_CONFIG, SPI_SHADER_PGM_RSRC2_GS,
//!             VGT_GS_OUT_PRIM_TYPE, VGT_GS_INSTANCE_CNT, SPI_SHADER_IDX_FORMAT
//!     E+0x448 u16 thread-group size in lanes, u16 maximum vertices,
//!             u16 maximum primitives, u8 user SGPRs, u8 output topology
//!             (2 triangles); code follows at E+0x45c
//! record +0x4c u32 LDS bytes (`lds_byte_size`; mesh programs read it here)
//! ```
//!
//! Rows are registers of the container's signature parts (`ISG1`, `OSG1`).
//! Merged stages keep their stage data in another layout (not read).
//!
//! Other kinds seen: 0x07 program header + bitcode (or a stub when stripped),
//! 0x0a `xbop` (compiler options), 0x0e a table not decoded yet, 0x10 and
//! 0x12 16-byte blobs (0x10 is the shader hash).
//! Unknown versions are rejected so a format change shows up as an error.

use crate::ShaderError::{self, Malformed};
use crate::dxbc::{u32_at, u64_at};

const XDAT_OFFSET: usize = 0x18;
const MAX_XDAT_ENTRIES: usize = 64;
const KIND_NATIVE: u32 = 0x0d;
const XBCH_VERSION: u32 = 3;
const XBCH_HEADER: usize = 0x18;
const FSSM_VERSION: u32 = 0x101;
const FSSM_HEADER: usize = 0x10;
const GRAPHICS_SLOT_COUNT: u64 = 6;
/// Where each stage's record offset sits in the FSSM payload.
const SLOTS: [(HwStage, usize); 8] = [
    (HwStage::Ls, 0x08),
    (HwStage::Hs, 0x10),
    (HwStage::Es, 0x18),
    (HwStage::Gs, 0x20),
    (HwStage::Vs, 0x28),
    (HwStage::Ps, 0x30),
    (HwStage::Ms, 0x48),
    (HwStage::Cs, 0x60),
];
const ABSENT: u64 = 0xDEAD_BEEF_DEAD_BEEF;
const RECORD_SIZE: u64 = 0x54;
const RECORD_FLAGS: usize = 0x14;
const FLAG_WAVE32: u32 = 1 << 5;
const RECORD_REGS: usize = 0x50;
const RECORD_LAYOUT: usize = 0x28;
const RECORD_USED: usize = 0x30;
const RECORD_COUNTS: usize = 0x38;
const ENTRY_SIZE: u64 = 20;
const MAX_SEMANTICS: u32 = 32;
const PS_INPUTS: usize = 0x24;
const PS_INPUT_COUNT: usize = 0x124;
const PS_INPUT_ADDR: usize = 0x134;
const PS_DB_SHADER_CONTROL: usize = 0x138;
const PS_CB_SHADER_MASK: usize = 0x13c;
const PS_PATCH_SIZE: usize = 0x148;
const PS_PATCHES: usize = 0x14c;
const PATCH_SLOT_DWORDS: usize = 10;
/// The variant that exports every channel as a raw 32-bit value.
const PATCH_FULL: usize = 9;
const PATCH_BYTES: usize = 4 + 10 * PATCH_SLOT_DWORDS * 4;
const MRTS: usize = 8;
const VS_INPUTS: usize = 0x24;
const VS_INPUT_COUNT: usize = 0xc4;
const VS_OUTPUTS: usize = 0xc8;
const VS_OUTPUT_COUNT: usize = 0x188;
const CS_RSRC2: usize = 0x24;
const CS_THREADS: usize = 0x28;
const RECORD_LDS: usize = 0x4c;
const MS_CLIP_CNTL: usize = 0x194;
const MS_INFO: usize = 0x448;
/// Unpacked blobs are a few KiB; refuse to allocate for absurd sizes.
const MAX_UNPACKED: u64 = 16 << 20;

/// Hardware shader stage a native program runs as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HwStage {
    Ls,
    Hs,
    Es,
    Gs,
    Vs,
    Ps,
    /// Mesh shader.
    Ms,
    Cs,
}

impl HwStage {
    /// The SGPR holding user-data dword `index`: merged stages (and mesh
    /// shaders, which run as one) have 8 system SGPRs first.
    pub fn user_sgpr(self, index: u8) -> u8 {
        match self {
            HwStage::Ls | HwStage::Hs | HwStage::Es | HwStage::Gs | HwStage::Ms => index + 8,
            HwStage::Vs | HwStage::Ps | HwStage::Cs => index,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeProgram {
    pub stage: HwStage,
    /// Runs as 64 lanes per wave (else 32); sizes lane masks.
    pub wave64: bool,
    /// VGPRs the program uses (v0 up to this), the bound of indexed access.
    pub vgprs: u16,
    /// Where the root signature's parameters arrive (user SGPRs).
    pub layout: Vec<RootParam>,
    /// The descriptors the program reads, by root parameter.
    pub used: Vec<UsedResource>,
    pub io: StageIo,
    /// GFX10 machine code, as stored.
    pub code: Vec<u8>,
}

impl NativeProgram {
    /// The code with each render target's export patched for its full
    /// 32-bit format, so exports carry the shader's values unconverted (as
    /// the console does at pipeline creation for that format). A program
    /// with a rule of its own that replaces code gets that code here too,
    /// on the hosts the rule is for ([`crate::emit::by_hash`]).
    pub fn patched_code(&self) -> Vec<u8> {
        let mut code = self.code.clone();
        crate::emit::by_hash::replace_code(&mut code);
        if let StageIo::Ps { patches, .. } = &self.io {
            for p in patches {
                let at = p.offset as usize * 4;
                for (i, word) in p.code.iter().enumerate() {
                    code[at + 4 * i..at + 4 * i + 4].copy_from_slice(&word.to_le_bytes());
                }
            }
        }
        code
    }
}

/// What a semantic is, as the stage data names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Usage {
    Generic,
    ClipDistance,
    Other(u8),
}

impl Usage {
    fn from_raw(raw: u8) -> Self {
        match raw {
            6 => Usage::Generic,
            7 => Usage::ClipDistance,
            n => Usage::Other(n),
        }
    }
}

/// A pixel shader input: what `v_interp` of attribute `attr` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PsInput {
    pub usage: Usage,
    /// Register in the input signature.
    pub row: u8,
    pub mask: u8,
    pub attr: u8,
    pub flat: bool,
    pub fp16: bool,
    /// Two 16-bit values per dword ([`VsOutput::pack2`]); `row2` is the
    /// second element's register.
    pub pack2: bool,
    pub row2: u8,
}

/// A vertex attribute the fetch shader loads: channel k into VGPR `vgpr + k`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VsInput {
    pub usage: Usage,
    pub row: u8,
    pub mask: u8,
    pub vgpr: u8,
}

/// What `exp param<param>` of a vertex shader writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VsOutput {
    pub usage: Usage,
    /// Register in the output signature.
    pub row: u8,
    pub param: u8,
    /// 16-bit values, one per dword (low half) unless `pack2`: then two per
    /// dword, channel c of this row in dword c / 2 (odd channels in the
    /// high half), then a second 16-bit row from the next whole dword (the
    /// next 16-bit row of the signature no entry names).
    pub fp16: bool,
    pub pack2: bool,
}

/// The export code of one render target for its full 32-bit format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPatch {
    pub mrt: u8,
    /// Where it goes in the code, in dwords.
    pub offset: u32,
    pub code: Vec<u32>,
}

/// Inputs and outputs, for the stages whose stage data is read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum StageIo {
    #[default]
    None,
    Vs {
        inputs: Vec<VsInput>,
        outputs: Vec<VsOutput>,
    },
    Ps {
        inputs: Vec<PsInput>,
        /// `SPI_PS_INPUT_ADDR`: which system values arrive in VGPRs.
        input_addr: u32,
        /// `DB_SHADER_CONTROL`: depth export, kill.
        db_shader_control: u32,
        /// `CB_SHADER_MASK`: channels exported to each logical color target.
        cb_shader_mask: u32,
        patches: Vec<ExportPatch>,
    },
    Cs(ComputeIo),
    Ms(MeshIo),
}

/// A mesh program's outputs and limits. It runs as one hardware NGG stage:
/// lane n of the group (`threads` lanes) exports vertex n (`exp pos`,
/// `exp param`) and primitive n (`exp prim`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshIo {
    /// `exp param<n>` targets; `param` bit 7 set: a per-primitive output,
    /// `row` then a row of the primitive signature (`PSG1`).
    pub outputs: Vec<VsOutput>,
    /// `PA_CL_VS_OUT_CNTL`: which clip and cull distances `pos1+` carry.
    pub clip_cntl: u32,
    /// Thread-group size in lanes (the HLSL group rounded up to waves).
    pub threads: u32,
    pub max_vertices: u32,
    pub max_primitives: u32,
    /// 1 lines, 2 triangles.
    pub topology: u8,
    pub lds_bytes: u32,
}

/// A compute program's dispatch settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputeIo {
    /// `COMPUTE_PGM_RSRC2`: user SGPRs, which system SGPRs and VGPRs
    /// follow them, LDS size.
    pub rsrc2: u32,
    /// Thread-group size (`numthreads`).
    pub threads: [u32; 3],
}

impl ComputeIo {
    /// User SGPRs before the system ones.
    pub fn user_sgprs(&self) -> u8 {
        (self.rsrc2 >> 1 & 0x1F) as u8
    }

    /// The SGPR of each enabled thread-group id component, in order after
    /// the user SGPRs, then the thread-group info SGPR if enabled.
    pub fn system_sgprs(&self) -> ([Option<u8>; 3], Option<u8>) {
        let mut next = self.user_sgprs();
        let mut take = |bit: u32| {
            (self.rsrc2 >> bit & 1 != 0).then(|| {
                next += 1;
                next - 1
            })
        };
        let ids = [take(7), take(8), take(9)];
        (ids, take(10))
    }

    /// SGPRs the hardware initializes: the user SGPRs, the enabled system
    /// ones, then the scratch wave offset when scratch is enabled (bit 0).
    /// The ones above hold whatever the previous wave left.
    pub fn initialized_sgprs(&self) -> u8 {
        let (ids, info) = self.system_sgprs();
        let end = ids.into_iter().chain([info]).flatten().map(|s| s + 1).max();
        end.unwrap_or(0).max(self.user_sgprs()) + (self.rsrc2 & 1) as u8
    }

    /// Thread id components in v0, v1, v2 (1 to 3).
    pub fn thread_id_vgprs(&self) -> u8 {
        (self.rsrc2 >> 11 & 3) as u8 + 1
    }

    /// LDS bytes per thread group (512-byte granules).
    pub fn lds_bytes(&self) -> u32 {
        (self.rsrc2 >> 15 & 0x1FF) * 512
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RootType {
    Constants,
    /// A 64-bit buffer address.
    Descriptor,
    /// The 32-bit heap address of a descriptor table range.
    Table,
    /// A sampler the root signature fixes.
    ImmediateSampler,
    /// The 32-bit address of the CBV/SRV/UAV heap (SM 6.6 dynamic resources).
    ResourceHeap,
    /// The 32-bit address of the sampler heap.
    SamplerHeap,
    Other(u32),
}

impl RootType {
    fn from_raw(raw: u32) -> Self {
        match raw {
            0 => RootType::Constants,
            1 => RootType::Descriptor,
            3 => RootType::Table,
            4 => RootType::ImmediateSampler,
            5 => RootType::ResourceHeap,
            6 => RootType::SamplerHeap,
            n => RootType::Other(n),
        }
    }
}

/// One root parameter (or table range) and the user SGPRs holding it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootParam {
    pub root: RootType,
    /// Of the range within its table.
    pub table_offset_dwords: u32,
    /// User SGPRs from `user_data` on.
    pub sgprs: u32,
    /// Shader register of the first descriptor (`b`/`t`/`u`/`s` number).
    pub base_register: u32,
    /// First user-data dword ([`HwStage::user_sgpr`]).
    pub user_data: u8,
    /// Index of the parameter in the root signature.
    pub slot: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceType {
    Srv,
    Sampler,
    Cbv,
    Uav,
    Other(u8),
}

/// A descriptor range the program reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsedResource {
    pub kind: ResourceType,
    pub root: RootType,
    pub table_offset_dwords: u32,
    /// Shader register of the first descriptor read.
    pub lower_bound: u32,
    pub stride: u32,
    /// Size of the descriptor (4 or 8).
    pub dwords: u8,
    pub user_data: u8,
    pub slot: u8,
}

/// The native programs in a `DXIL` part's data; empty for the PC layout.
pub fn native_programs(part: &[u8]) -> Result<Vec<NativeProgram>, ShaderError> {
    let _zone = vx_tracy::zone!("shader: decode");
    if part.get(XDAT_OFFSET..XDAT_OFFSET + 4) != Some(b"XDAT") {
        return Ok(Vec::new());
    }
    let count = u32_at(part, XDAT_OFFSET + 4)? as usize;
    if count > MAX_XDAT_ENTRIES {
        return Err(Malformed("implausible XDAT entry count"));
    }
    let mut out = Vec::new();
    for i in 0..count {
        let at = XDAT_OFFSET + 12 + 12 * i;
        if u32_at(part, at)? != KIND_NATIVE {
            continue;
        }
        let offset = u32_at(part, at + 4)?.into();
        let size = u32_at(part, at + 8)?.into();
        let blob = bytes(part, offset, size).ok_or(Malformed("XDAT entry out of bounds"))?;
        out.extend(programs(&unpack(blob)?)?);
    }
    Ok(out)
}

fn unpack(blob: &[u8]) -> Result<Vec<u8>, ShaderError> {
    if blob.get(0..4) != Some(b"XBCH") {
        return Err(Malformed("native blob lacks XBCH magic"));
    }
    if u32_at(blob, 4)? != XBCH_VERSION {
        return Err(Malformed("unknown XBCH version"));
    }
    let packed = u64_at(blob, 8)?;
    let unpacked = u64_at(blob, 16)?;
    if unpacked > MAX_UNPACKED {
        return Err(Malformed("implausible XBCH unpacked size"));
    }
    let stream =
        bytes(blob, XBCH_HEADER as u64, packed).ok_or(Malformed("XBCH stream out of bounds"))?;
    let out = inflate_zlib_exact(stream, unpacked as usize)
        .ok_or(Malformed("XBCH stream does not inflate to its stated size"))?;
    Ok(out)
}

/// Inflates a zlib stream up to `expected` bytes, rejecting truncated,
/// corrupt, under-filled, or oversized streams without eagerly allocating an
/// implausibly huge declared buffer for a tiny compressed input.
fn inflate_zlib_exact(source: &[u8], expected: usize) -> Option<Vec<u8>> {
    if expected == 0 {
        // Confirm the stream is valid and genuinely inflates to 0 bytes.
        return inflate_zlib_streaming(source, 0);
    }
    // Whole-buffer SIMD libdeflate fast path for normal XBCH compression ratios
    // (real GCN shader binaries compress ~2-4x; 64x + 1 MiB floor guards against
    // tiny corrupt inputs declaring a huge `unpacked` size).
    let max_eager = source.len().saturating_mul(64).max(1 << 20);
    if expected <= max_eager {
        return inflate_zlib_libdeflate(source, expected);
    }
    inflate_zlib_streaming(source, expected)
}

fn inflate_zlib_libdeflate(source: &[u8], expected: usize) -> Option<Vec<u8>> {
    use std::cell::RefCell;

    struct Decompressor(*mut libdeflate_sys::libdeflate_decompressor);
    impl Drop for Decompressor {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: pointer allocated by `libdeflate_alloc_decompressor`.
                unsafe { libdeflate_sys::libdeflate_free_decompressor(self.0) };
            }
        }
    }

    thread_local! {
        static TLS: RefCell<Option<Decompressor>> = const { RefCell::new(None) };
    }

    TLS.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            // SAFETY: stateless allocator returning null only on OOM.
            let ptr = unsafe { libdeflate_sys::libdeflate_alloc_decompressor() };
            if ptr.is_null() {
                return None;
            }
            *slot = Some(Decompressor(ptr));
        }
        let decomp = slot.as_ref()?.0;
        let mut out = vec![0u8; expected];
        let mut actual_out = 0usize;
        // SAFETY: `decomp` is live; `source` and `out` are valid slices of their lengths.
        let status = unsafe {
            libdeflate_sys::libdeflate_zlib_decompress(
                decomp,
                source.as_ptr().cast(),
                source.len(),
                out.as_mut_ptr().cast(),
                out.len(),
                &mut actual_out,
            )
        };
        (status == libdeflate_sys::libdeflate_result_LIBDEFLATE_SUCCESS && actual_out == expected)
            .then_some(out)
    })
}

fn inflate_zlib_streaming(source: &[u8], expected: usize) -> Option<Vec<u8>> {
    let mut state = zlib_rs::Inflate::new(true, 15);
    let mut out = Vec::new();
    let (mut in_pos, mut out_pos) = (0usize, 0usize);
    loop {
        if out_pos == expected {
            let mut extra = [0u8; 1];
            let status = state
                .decompress(
                    &source[in_pos..],
                    &mut extra,
                    zlib_rs::InflateFlush::NoFlush,
                )
                .ok()?;
            return (status == zlib_rs::Status::StreamEnd
                && state.total_out() as usize == expected)
                .then_some(out);
        }
        if out_pos == out.len() {
            let next_len = if out.is_empty() {
                expected.min(source.len().saturating_mul(4).max(4096))
            } else {
                out.len().saturating_mul(2).min(expected)
            };
            out.resize(next_len, 0);
        }
        let status = state
            .decompress(
                &source[in_pos..],
                &mut out[out_pos..],
                zlib_rs::InflateFlush::NoFlush,
            )
            .ok()?;
        let next_in = state.total_in() as usize;
        let next_out = state.total_out() as usize;
        match status {
            zlib_rs::Status::StreamEnd => {
                out.truncate(next_out);
                return (next_out == expected).then_some(out);
            }
            zlib_rs::Status::Ok if next_in != in_pos || next_out != out_pos => {
                in_pos = next_in;
                out_pos = next_out;
            }
            zlib_rs::Status::Ok | zlib_rs::Status::BufError => return None,
        }
    }
}

fn programs(fssm: &[u8]) -> Result<Vec<NativeProgram>, ShaderError> {
    if fssm.get(0..4) != Some(b"FSSM") {
        return Err(Malformed("native blob lacks FSSM magic"));
    }
    if u32_at(fssm, 4)? != FSSM_VERSION {
        return Err(Malformed("unknown FSSM version"));
    }
    let payload = &fssm[FSSM_HEADER.min(fssm.len())..];
    if u64_at(fssm, 8)? != payload.len() as u64 {
        return Err(Malformed("FSSM payload size disagrees"));
    }
    if u64_at(payload, 0)? != GRAPHICS_SLOT_COUNT {
        return Err(Malformed("unexpected FSSM slot count"));
    }
    let mut out = Vec::new();
    for (stage, at) in SLOTS {
        let start = u64_at(payload, at)?;
        if start == ABSENT {
            continue;
        }
        let record =
            bytes(payload, start, RECORD_SIZE).ok_or(Malformed("FSSM record out of bounds"))?;
        let code = bytes(payload, u64_at(record, 0)?, u64_at(record, 8)?)
            .ok_or(Malformed("native code out of bounds"))?;
        let vgprs = (u32_at(record, RECORD_REGS)? & 0x3FF) as u16;
        if vgprs > 256 {
            return Err(Malformed("implausible VGPR count"));
        }
        let table = |at: usize, count_at: usize| -> Result<&[u8], ShaderError> {
            let len = ENTRY_SIZE * u64::from(u32_at(record, count_at)?);
            if len == 0 {
                return Ok(&[]);
            }
            bytes(payload, u64_at(record, at)?, len)
                .ok_or(Malformed("FSSM root table out of bounds"))
        };
        let layout = table(RECORD_LAYOUT, RECORD_COUNTS)?
            .as_chunks::<{ ENTRY_SIZE as usize }>()
            .0
            .iter()
            .map(|e| RootParam {
                root: RootType::from_raw(le32(e, 0)),
                table_offset_dwords: le32(e, 4),
                sgprs: le32(e, 8),
                base_register: le32(e, 12),
                user_data: e[16],
                slot: e[17],
            })
            .collect();
        let used = table(RECORD_USED, RECORD_COUNTS + 4)?
            .as_chunks::<{ ENTRY_SIZE as usize }>()
            .0
            .iter()
            .map(|e| UsedResource {
                kind: match e[0] {
                    0 => ResourceType::Srv,
                    1 => ResourceType::Sampler,
                    2 => ResourceType::Cbv,
                    3 => ResourceType::Uav,
                    n => ResourceType::Other(n),
                },
                root: RootType::from_raw(e[1].into()),
                table_offset_dwords: le32(e, 4),
                lower_bound: le32(e, 8),
                stride: le32(e, 12),
                dwords: e[16],
                user_data: e[17],
                slot: e[18],
            })
            .collect();
        // The record is in bounds, so its end is too.
        let stage_data = &payload[(start + RECORD_SIZE) as usize..];
        let io = match stage {
            HwStage::Ps => ps_io(stage_data, code.len())?,
            HwStage::Vs => vs_io(stage_data)?,
            HwStage::Cs => StageIo::Cs(ComputeIo {
                rsrc2: u32_at(stage_data, CS_RSRC2)?,
                threads: [
                    u32_at(stage_data, CS_THREADS)?,
                    u32_at(stage_data, CS_THREADS + 4)?,
                    u32_at(stage_data, CS_THREADS + 8)?,
                ],
            }),
            HwStage::Ms => ms_io(stage_data, u32_at(record, RECORD_LDS)?)?,
            _ => StageIo::None,
        };
        out.push(NativeProgram {
            stage,
            wave64: u32_at(record, RECORD_FLAGS)? & FLAG_WAVE32 == 0,
            vgprs,
            layout,
            used,
            io,
            code: code.to_vec(),
        });
    }
    Ok(out)
}

/// The entries of `size` bytes from `at`, with their count at `count_at`.
fn semantics(data: &[u8], at: usize, size: usize, count_at: usize) -> Result<&[u8], ShaderError> {
    let count = u32_at(data, count_at)?;
    if count > MAX_SEMANTICS {
        return Err(Malformed("implausible semantic count"));
    }
    data.get(at..at + size * count as usize)
        .ok_or(Malformed("stage data out of bounds"))
}

fn ps_io(data: &[u8], code_len: usize) -> Result<StageIo, ShaderError> {
    let inputs = semantics(data, PS_INPUTS, 8, PS_INPUT_COUNT)?
        .as_chunks::<8>()
        .0
        .iter()
        .map(|e| PsInput {
            usage: Usage::from_raw(e[0]),
            row: e[1],
            mask: e[2] & 0xf,
            attr: e[3],
            flat: e[7] & 1 != 0,
            fp16: e[7] & 8 != 0,
            pack2: e[7] & 0x10 != 0,
            row2: e[5],
        })
        .collect();
    let size = u32_at(data, PS_PATCH_SIZE)? as usize;
    if size > PATCH_SLOT_DWORDS {
        return Err(Malformed("implausible export patch size"));
    }
    let mut patches = Vec::new();
    for mrt in 0..MRTS {
        let at = PS_PATCHES + mrt * PATCH_BYTES;
        let offset = u32_at(data, at)?;
        if offset == u32::MAX {
            continue;
        }
        if (offset as usize + size) * 4 > code_len {
            return Err(Malformed("export patch outside the code"));
        }
        let full = at + 4 + PATCH_FULL * PATCH_SLOT_DWORDS * 4;
        let code = (0..size)
            .map(|i| u32_at(data, full + 4 * i))
            .collect::<Result<_, _>>()?;
        patches.push(ExportPatch {
            mrt: mrt as u8,
            offset,
            code,
        });
    }
    Ok(StageIo::Ps {
        inputs,
        input_addr: u32_at(data, PS_INPUT_ADDR)?,
        db_shader_control: u32_at(data, PS_DB_SHADER_CONTROL)?,
        cb_shader_mask: u32_at(data, PS_CB_SHADER_MASK)?,
        patches,
    })
}

fn vs_io(data: &[u8]) -> Result<StageIo, ShaderError> {
    let inputs = semantics(data, VS_INPUTS, 5, VS_INPUT_COUNT)?
        .as_chunks::<5>()
        .0
        .iter()
        .map(|e| VsInput {
            usage: Usage::from_raw(e[0]),
            row: e[1],
            mask: e[2] & 0xf,
            vgpr: e[3],
        })
        .collect();
    let outputs = semantics(data, VS_OUTPUTS, 6, VS_OUTPUT_COUNT)?
        .as_chunks::<6>()
        .0
        .iter()
        .map(|e| VsOutput {
            usage: Usage::from_raw(e[0]),
            row: e[1],
            param: e[2],
            fp16: e[5] & 1 != 0,
            pack2: e[5] & 2 != 0,
        })
        .collect();
    Ok(StageIo::Vs { inputs, outputs })
}

fn ms_io(data: &[u8], lds_bytes: u32) -> Result<StageIo, ShaderError> {
    let StageIo::Vs { outputs, .. } = vs_io(data)? else {
        unreachable!()
    };
    let info = data
        .get(MS_INFO..MS_INFO + 8)
        .ok_or(Malformed("stage data out of bounds"))?;
    let half = |at: usize| u32::from(u16::from_le_bytes([info[at], info[at + 1]]));
    Ok(StageIo::Ms(MeshIo {
        outputs,
        clip_cntl: u32_at(data, MS_CLIP_CNTL)?,
        threads: half(0),
        max_vertices: half(2),
        max_primitives: half(4),
        topology: info[7],
        lds_bytes,
    }))
}

/// For entries already sized by `as_chunks`.
fn le32(entry: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(entry[at..at + 4].try_into().unwrap())
}

/// `data[offset..offset + len]` with untrusted 64-bit bounds.
fn bytes(data: &[u8], offset: u64, len: u64) -> Option<&[u8]> {
    let start = usize::try_from(offset).ok()?;
    data.get(start..start.checked_add(usize::try_from(len).ok()?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put32(buf: &mut [u8], at: usize, v: u32) {
        buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put64(buf: &mut [u8], at: usize, v: u64) {
        buf[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }

    /// A zlib stream with one stored (uncompressed) deflate block.
    fn zlib_stored(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01, 0x01];
        out.extend_from_slice(&(data.len() as u16).to_le_bytes());
        out.extend_from_slice(&(!(data.len() as u16)).to_le_bytes());
        out.extend_from_slice(data);
        let (mut a, mut b) = (1u32, 0u32);
        for &x in data {
            a = (a + u32::from(x)) % 65521;
            b = (b + a) % 65521;
        }
        out.extend_from_slice(&((b << 16) | a).to_be_bytes());
        out
    }

    fn xbch(fssm: &[u8]) -> Vec<u8> {
        let stream = zlib_stored(fssm);
        let mut blob = Vec::new();
        blob.extend_from_slice(b"XBCH");
        blob.extend_from_slice(&XBCH_VERSION.to_le_bytes());
        blob.extend_from_slice(&(stream.len() as u64).to_le_bytes());
        blob.extend_from_slice(&(fssm.len() as u64).to_le_bytes());
        blob.extend_from_slice(&stream);
        blob
    }

    /// A `DXIL` part whose `XDAT` index has one entry of `kind` naming `blob`.
    fn part_with_xdat(blob: &[u8], kind: u32) -> Vec<u8> {
        let mut part = vec![0u8; 0x30];
        part[0x18..0x1c].copy_from_slice(b"XDAT");
        put32(&mut part, 0x1c, 1);
        put32(&mut part, 0x24, kind);
        put32(&mut part, 0x28, 0x30);
        put32(&mut part, 0x2c, blob.len() as u32);
        part.extend_from_slice(blob);
        part
    }

    const CS_RECORD: usize = 0x70;

    /// An FSSM blob holding one compute record at [`CS_RECORD`].
    fn fssm_with_cs(code: &[u8], flags: u32, regs: u32, rsrc2: u32, threads: [u32; 3]) -> Vec<u8> {
        let stage = CS_RECORD + RECORD_SIZE as usize;
        let code_at = stage + 0x40;
        let mut payload = vec![0u8; code_at + code.len()];
        put64(&mut payload, 0, GRAPHICS_SLOT_COUNT);
        for (_, at) in SLOTS {
            put64(&mut payload, at, ABSENT);
        }
        put64(&mut payload, 0x60, CS_RECORD as u64);
        put64(&mut payload, CS_RECORD, code_at as u64);
        put64(&mut payload, CS_RECORD + 8, code.len() as u64);
        put32(&mut payload, CS_RECORD + RECORD_FLAGS, flags);
        put32(&mut payload, CS_RECORD + RECORD_REGS, regs);
        put32(&mut payload, stage + CS_RSRC2, rsrc2);
        for (i, &n) in threads.iter().enumerate() {
            put32(&mut payload, stage + CS_THREADS + 4 * i, n);
        }
        payload[code_at..].copy_from_slice(code);
        let mut fssm = vec![0u8; FSSM_HEADER];
        fssm[0..4].copy_from_slice(b"FSSM");
        put32(&mut fssm, 4, FSSM_VERSION);
        put64(&mut fssm, 8, payload.len() as u64);
        fssm.extend_from_slice(&payload);
        fssm
    }

    #[test]
    fn hw_stage_user_sgpr_and_raw_code_mappings() {
        for stage in [
            HwStage::Ls,
            HwStage::Hs,
            HwStage::Es,
            HwStage::Gs,
            HwStage::Ms,
        ] {
            assert_eq!(stage.user_sgpr(5), 13, "{stage:?}");
        }
        for stage in [HwStage::Vs, HwStage::Ps, HwStage::Cs] {
            assert_eq!(stage.user_sgpr(5), 5, "{stage:?}");
        }
        assert_eq!(Usage::from_raw(6), Usage::Generic);
        assert_eq!(Usage::from_raw(7), Usage::ClipDistance);
        assert_eq!(Usage::from_raw(3), Usage::Other(3));
        assert_eq!(RootType::from_raw(0), RootType::Constants);
        assert_eq!(RootType::from_raw(1), RootType::Descriptor);
        assert_eq!(RootType::from_raw(3), RootType::Table);
        assert_eq!(RootType::from_raw(4), RootType::ImmediateSampler);
        assert_eq!(RootType::from_raw(5), RootType::ResourceHeap);
        assert_eq!(RootType::from_raw(6), RootType::SamplerHeap);
        assert_eq!(RootType::from_raw(9), RootType::Other(9));
    }

    #[test]
    fn compute_io_decodes_sgprs_thread_ids_and_lds() {
        let rsrc2 = (3 << 1) | 1 | (1 << 7) | (1 << 9) | (1 << 10) | (1 << 11) | (4 << 15);
        let io = ComputeIo {
            rsrc2,
            threads: [4, 2, 1],
        };
        assert_eq!(io.user_sgprs(), 3);
        assert_eq!(io.system_sgprs(), ([Some(3), None, Some(4)], Some(5)));
        assert_eq!(io.initialized_sgprs(), 7);
        assert_eq!(io.thread_id_vgprs(), 2);
        assert_eq!(io.lds_bytes(), 2048);

        let bare = ComputeIo {
            rsrc2: 0,
            threads: [1, 1, 1],
        };
        assert_eq!(bare.user_sgprs(), 0);
        assert_eq!(bare.system_sgprs(), ([None, None, None], None));
        assert_eq!(bare.initialized_sgprs(), 0);
        assert_eq!(bare.thread_id_vgprs(), 1);
        assert_eq!(bare.lds_bytes(), 0);

        let y = ComputeIo {
            rsrc2: (5 << 1) | (1 << 8),
            threads: [1, 1, 1],
        };
        assert_eq!(y.user_sgprs(), 5);
        assert_eq!(y.system_sgprs(), ([None, Some(5), None], None));
        assert_eq!(y.initialized_sgprs(), 6);
    }

    #[test]
    fn bytes_and_le32_guard_bounds() {
        let data = [1u8, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(bytes(&data, 2, 3), Some(&data[2..5]));
        assert_eq!(bytes(&data, 4, 4), Some(&data[4..8]));
        assert_eq!(bytes(&data, 8, 0), Some(&data[8..8]));
        assert_eq!(bytes(&data, 0, 9), None);
        assert_eq!(bytes(&data, u64::MAX, 1), None);
        assert_eq!(bytes(&data, 1, u64::MAX), None);
        assert_eq!(le32(&data, 0), u32::from_le_bytes([1, 2, 3, 4]));
        assert_eq!(le32(&data, 4), u32::from_le_bytes([5, 6, 7, 8]));
    }

    #[test]
    fn zlib_stored_fixture_roundtrips_through_inflate() {
        let stream = zlib_stored(b"hello native");
        assert_eq!(
            inflate_zlib_exact(&stream, 12).as_deref(),
            Some(&b"hello native"[..])
        );
        assert_eq!(inflate_zlib_exact(&stream, 11), None);
        assert_eq!(inflate_zlib_exact(&stream, 13), None);
        assert_eq!(inflate_zlib_exact(&stream[..stream.len() - 1], 12), None);
        assert_eq!(inflate_zlib_exact(&[0, 1, 2, 3], 4), None);
        let empty = zlib_stored(b"");
        assert_eq!(inflate_zlib_exact(&empty, 0), Some(Vec::new()));
        // Larger than the eager path's ceiling, so the streaming inflater answers.
        assert_eq!(inflate_zlib_exact(&stream, (1 << 20) + 1), None);
    }

    #[test]
    fn unpack_rejects_bad_magic_version_size_and_stream() {
        let err = unpack(b"NOPE").unwrap_err();
        assert!(
            matches!(err, Malformed("native blob lacks XBCH magic")),
            "{err:?}"
        );
        let mut blob = xbch(b"FSSM");
        put32(&mut blob, 4, 2);
        let err = unpack(&blob).unwrap_err();
        assert!(matches!(err, Malformed("unknown XBCH version")), "{err:?}");
        let mut blob = xbch(b"FSSM");
        put64(&mut blob, 16, MAX_UNPACKED + 1);
        let err = unpack(&blob).unwrap_err();
        assert!(
            matches!(err, Malformed("implausible XBCH unpacked size")),
            "{err:?}"
        );
        let mut blob = xbch(b"FSSM");
        let len = blob.len() as u64;
        put64(&mut blob, 8, len);
        let err = unpack(&blob).unwrap_err();
        assert!(
            matches!(err, Malformed("XBCH stream out of bounds")),
            "{err:?}"
        );
        let mut bad = Vec::new();
        bad.extend_from_slice(b"XBCH");
        bad.extend_from_slice(&XBCH_VERSION.to_le_bytes());
        bad.extend_from_slice(&4u64.to_le_bytes());
        bad.extend_from_slice(&4u64.to_le_bytes());
        bad.extend_from_slice(&[0, 0, 0, 0]);
        let err = unpack(&bad).unwrap_err();
        assert!(
            matches!(
                err,
                Malformed("XBCH stream does not inflate to its stated size")
            ),
            "{err:?}"
        );
        assert_eq!(unpack(&xbch(b"FSSM payload")).unwrap(), b"FSSM payload");
    }

    #[test]
    fn native_programs_skips_pc_parts_and_rejects_implausible_xdat() {
        assert_eq!(native_programs(&[]).unwrap(), Vec::new());
        assert_eq!(native_programs(&[0u8; 0x40]).unwrap(), Vec::new());
        let mut part = vec![0u8; 0x24];
        part[0x18..0x1c].copy_from_slice(b"XDAT");
        put32(&mut part, 0x1c, MAX_XDAT_ENTRIES as u32 + 1);
        let err = native_programs(&part).unwrap_err();
        assert!(
            matches!(err, Malformed("implausible XDAT entry count")),
            "{err:?}"
        );
        assert_eq!(
            native_programs(&part_with_xdat(b"junk", 0x07)).unwrap(),
            Vec::new()
        );
        let mut part = part_with_xdat(b"junk", KIND_NATIVE);
        put32(&mut part, 0x2c, 0x1000);
        let err = native_programs(&part).unwrap_err();
        assert!(
            matches!(err, Malformed("XDAT entry out of bounds")),
            "{err:?}"
        );
    }

    #[test]
    fn programs_parses_a_compute_record_and_rejects_bad_fssm() {
        let code = [0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        let rsrc2 = (2 << 1) | (1 << 7);
        let fssm = fssm_with_cs(&code, FLAG_WAVE32, 0x40, rsrc2, [64, 2, 1]);
        let out = programs(&fssm).unwrap();
        assert_eq!(out.len(), 1);
        let p = &out[0];
        assert_eq!(p.stage, HwStage::Cs);
        assert!(!p.wave64);
        assert_eq!(p.vgprs, 0x40);
        assert_eq!(p.code, code);
        assert!(p.layout.is_empty() && p.used.is_empty());
        match &p.io {
            StageIo::Cs(c) => {
                assert_eq!(c.rsrc2, rsrc2);
                assert_eq!(c.threads, [64, 2, 1]);
                assert_eq!(c.user_sgprs(), 2);
                assert_eq!(c.thread_id_vgprs(), 1);
            }
            other => panic!("unexpected io: {other:?}"),
        }

        let wave64 = fssm_with_cs(&code, 0, 0, 0, [1, 1, 1]);
        assert!(programs(&wave64).unwrap()[0].wave64);

        let err = programs(b"NOPE").unwrap_err();
        assert!(
            matches!(err, Malformed("native blob lacks FSSM magic")),
            "{err:?}"
        );
        let mut f = fssm_with_cs(&code, 0, 0, 0, [1, 1, 1]);
        put32(&mut f, 4, 0x100);
        let err = programs(&f).unwrap_err();
        assert!(matches!(err, Malformed("unknown FSSM version")), "{err:?}");
        let mut f = fssm_with_cs(&code, 0, 0, 0, [1, 1, 1]);
        put64(&mut f, 8, 3);
        let err = programs(&f).unwrap_err();
        assert!(
            matches!(err, Malformed("FSSM payload size disagrees")),
            "{err:?}"
        );
        let mut f = fssm_with_cs(&code, 0, 0, 0, [1, 1, 1]);
        put64(&mut f, FSSM_HEADER, 7);
        let err = programs(&f).unwrap_err();
        assert!(
            matches!(err, Malformed("unexpected FSSM slot count")),
            "{err:?}"
        );
        let f = fssm_with_cs(&code, 0, 300, 0, [1, 1, 1]);
        let err = programs(&f).unwrap_err();
        assert!(
            matches!(err, Malformed("implausible VGPR count")),
            "{err:?}"
        );
    }

    #[test]
    fn programs_decodes_layout_and_used_tables() {
        let code = [0x90u8; 8];
        let mut f = fssm_with_cs(&code, 0, 0x20, 0, [8, 4, 1]);
        let layout_at = (f.len() - FSSM_HEADER) as u64;
        let used_at = layout_at + ENTRY_SIZE;
        let mut extra = vec![0u8; 2 * ENTRY_SIZE as usize];
        put32(&mut extra, 0, 0);
        put32(&mut extra, 4, 16);
        put32(&mut extra, 8, 2);
        put32(&mut extra, 12, 5);
        extra[16] = 3;
        extra[17] = 1;
        let u = ENTRY_SIZE as usize;
        extra[u] = 2;
        extra[u + 1] = 1;
        put32(&mut extra, u + 4, 4);
        put32(&mut extra, u + 8, 7);
        put32(&mut extra, u + 12, 32);
        extra[u + 16] = 8;
        extra[u + 17] = 3;
        extra[u + 18] = 1;
        f.extend_from_slice(&extra);
        let payload_len = (f.len() - FSSM_HEADER) as u64;
        put64(&mut f, 8, payload_len);
        let rec = FSSM_HEADER + CS_RECORD;
        put64(&mut f, rec + RECORD_LAYOUT, layout_at);
        put64(&mut f, rec + RECORD_USED, used_at);
        put32(&mut f, rec + RECORD_COUNTS, 1);
        put32(&mut f, rec + RECORD_COUNTS + 4, 1);

        let out = programs(&f).unwrap();
        let p = &out[0];
        assert_eq!(
            p.layout,
            vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 16,
                sgprs: 2,
                base_register: 5,
                user_data: 3,
                slot: 1,
            }]
        );
        assert_eq!(
            p.used,
            vec![UsedResource {
                kind: ResourceType::Cbv,
                root: RootType::Descriptor,
                table_offset_dwords: 4,
                lower_bound: 7,
                stride: 32,
                dwords: 8,
                user_data: 3,
                slot: 1,
            }]
        );
    }

    #[test]
    fn ps_io_decodes_inputs_and_full_format_patches() {
        let len = PS_PATCHES + MRTS * PATCH_BYTES;
        let mut data = vec![0xFFu8; len];
        data[..0x124].fill(0);
        let e = PS_INPUTS;
        data[e] = 6;
        data[e + 1] = 3;
        data[e + 2] = 0x2F;
        data[e + 3] = 5;
        data[e + 5] = 7;
        data[e + 7] = 1 | 8 | 16;
        let e = PS_INPUTS + 8;
        data[e] = 7;
        data[e + 1] = 1;
        data[e + 2] = 1;
        data[e + 3] = 2;
        put32(&mut data, PS_INPUT_COUNT, 2);
        put32(&mut data, PS_INPUT_ADDR, 0x101);
        put32(&mut data, PS_DB_SHADER_CONTROL, 0x42);
        put32(&mut data, PS_CB_SHADER_MASK, 0xF0F);
        put32(&mut data, PS_PATCH_SIZE, 2);
        put32(&mut data, PS_PATCHES, 3);
        let full = PS_PATCHES + 4 + PATCH_FULL * PATCH_SLOT_DWORDS * 4;
        put32(&mut data, full, 0xAAAA_0001);
        put32(&mut data, full + 4, 0xBBBB_0002);

        let io = ps_io(&data, 100).unwrap();
        let StageIo::Ps {
            inputs,
            input_addr,
            db_shader_control,
            cb_shader_mask,
            patches,
        } = io
        else {
            panic!("unexpected io");
        };
        assert_eq!(input_addr, 0x101);
        assert_eq!(db_shader_control, 0x42);
        assert_eq!(cb_shader_mask, 0xF0F);
        assert_eq!(
            inputs,
            vec![
                PsInput {
                    usage: Usage::Generic,
                    row: 3,
                    mask: 0xF,
                    attr: 5,
                    flat: true,
                    fp16: true,
                    pack2: true,
                    row2: 7,
                },
                PsInput {
                    usage: Usage::ClipDistance,
                    row: 1,
                    mask: 1,
                    attr: 2,
                    flat: false,
                    fp16: false,
                    pack2: false,
                    row2: 0,
                },
            ]
        );
        assert_eq!(
            patches,
            vec![ExportPatch {
                mrt: 0,
                offset: 3,
                code: vec![0xAAAA_0001, 0xBBBB_0002]
            }]
        );

        let mut bad = data.clone();
        put32(&mut bad, PS_PATCH_SIZE, 11);
        let err = ps_io(&bad, 100).unwrap_err();
        assert!(
            matches!(err, Malformed("implausible export patch size")),
            "{err:?}"
        );
        let err = ps_io(&data, 10).unwrap_err();
        assert!(
            matches!(err, Malformed("export patch outside the code")),
            "{err:?}"
        );
        let mut bad = data.clone();
        put32(&mut bad, PS_INPUT_COUNT, MAX_SEMANTICS + 1);
        let err = ps_io(&bad, 100).unwrap_err();
        assert!(
            matches!(err, Malformed("implausible semantic count")),
            "{err:?}"
        );
    }

    #[test]
    fn vs_io_and_ms_io_decode_inputs_outputs_and_mesh_info() {
        let mut data = vec![0u8; MS_INFO + 8];
        let e = VS_INPUTS;
        data[e] = 6;
        data[e + 1] = 1;
        data[e + 2] = 0x1F;
        data[e + 3] = 4;
        put32(&mut data, VS_INPUT_COUNT, 1);
        let o = VS_OUTPUTS;
        data[o] = 6;
        data[o + 1] = 2;
        data[o + 2] = 3;
        data[o + 5] = 3;
        put32(&mut data, VS_OUTPUT_COUNT, 1);
        put32(&mut data, MS_CLIP_CNTL, 0x55);
        let info = MS_INFO;
        data[info..info + 2].copy_from_slice(&96u16.to_le_bytes());
        data[info + 2..info + 4].copy_from_slice(&64u16.to_le_bytes());
        data[info + 4..info + 6].copy_from_slice(&32u16.to_le_bytes());
        data[info + 7] = 2;

        let io = vs_io(&data).unwrap();
        let StageIo::Vs { inputs, outputs } = io else {
            panic!("unexpected io")
        };
        assert_eq!(
            inputs,
            vec![VsInput {
                usage: Usage::Generic,
                row: 1,
                mask: 0xF,
                vgpr: 4
            }]
        );
        assert_eq!(
            outputs,
            vec![VsOutput {
                usage: Usage::Generic,
                row: 2,
                param: 3,
                fp16: true,
                pack2: true,
            }]
        );

        let io = ms_io(&data, 4096).unwrap();
        let StageIo::Ms(mesh) = io else {
            panic!("unexpected io")
        };
        assert_eq!(mesh.outputs.len(), 1);
        assert_eq!(mesh.clip_cntl, 0x55);
        assert_eq!(
            (mesh.threads, mesh.max_vertices, mesh.max_primitives),
            (96, 64, 32)
        );
        assert_eq!(mesh.topology, 2);
        assert_eq!(mesh.lds_bytes, 4096);

        let err = ms_io(&data[..MS_INFO], 0).unwrap_err();
        assert!(
            matches!(err, Malformed("stage data out of bounds")),
            "{err:?}"
        );
    }

    #[test]
    fn patched_code_writes_ps_export_patch_words() {
        let program = NativeProgram {
            stage: HwStage::Ps,
            wave64: true,
            vgprs: 8,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Ps {
                inputs: Vec::new(),
                input_addr: 0,
                db_shader_control: 0,
                cb_shader_mask: 0,
                patches: vec![ExportPatch {
                    mrt: 0,
                    offset: 1,
                    code: vec![0xDEAD_BEEF, 0xCAFE_F00D],
                }],
            },
            code: vec![0xAA; 16],
        };
        let out = program.patched_code();
        assert_eq!(&out[0..4], &[0xAA; 4]);
        assert_eq!(
            u32::from_le_bytes(out[4..8].try_into().unwrap()),
            0xDEAD_BEEF
        );
        assert_eq!(
            u32::from_le_bytes(out[8..12].try_into().unwrap()),
            0xCAFE_F00D
        );
        assert_eq!(&out[12..16], &[0xAA; 4]);
    }

    #[test]
    fn native_programs_parses_xdat_xbch_and_fssm_end_to_end() {
        let code = [0x11u8, 0x22, 0x33, 0x44];
        let fssm = fssm_with_cs(&code, FLAG_WAVE32, 0x10, (1 << 1) | (1 << 10), [32, 1, 1]);
        let part = part_with_xdat(&xbch(&fssm), KIND_NATIVE);
        let out = native_programs(&part).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].stage, HwStage::Cs);
        assert!(!out[0].wave64);
        assert_eq!(out[0].vgprs, 0x10);
        assert_eq!(out[0].code, code);
    }
}
