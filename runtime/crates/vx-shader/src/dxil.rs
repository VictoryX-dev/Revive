//! The DXIL program inside a container's `DXIL` (or `STAT`) part.
//!
//! ```text
//! 0x00  program version u32   (kind << 16 | major << 4 | minor)
//! 0x04  size in dwords u32
//! 0x08  "DXIL"                <- bitcode offset is relative to here
//! 0x0C  dxil version u32
//! 0x10  bitcode offset u32    (16 in standard PC DXIL)
//! 0x14  bitcode size u32
//! ```

use crate::ShaderError;
use crate::dxbc::u32_at;

const LLVM_BITCODE_MAGIC: [u8; 4] = [0x42, 0x43, 0xC0, 0xDE];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderKind {
    Pixel,
    Vertex,
    Geometry,
    Hull,
    Domain,
    Compute,
    Library,
    RayGeneration,
    Intersection,
    AnyHit,
    ClosestHit,
    Miss,
    Callable,
    Mesh,
    Amplification,
    Node,
    Unknown(u16),
}

impl ShaderKind {
    fn from_raw(v: u16) -> Self {
        use ShaderKind::*;
        match v {
            0 => Pixel,
            1 => Vertex,
            2 => Geometry,
            3 => Hull,
            4 => Domain,
            5 => Compute,
            6 => Library,
            7 => RayGeneration,
            8 => Intersection,
            9 => AnyHit,
            10 => ClosestHit,
            11 => Miss,
            12 => Callable,
            13 => Mesh,
            14 => Amplification,
            15 => Node,
            other => Unknown(other),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DxilProgram<'a> {
    pub kind: ShaderKind,
    pub shader_model: (u8, u8),
    pub dxil_version: u32,
    /// LLVM bitcode (starts with `BC C0 DE`).
    pub bitcode: &'a [u8],
    /// Bytes between the bitcode header and the bitcode. Empty on PC.
    pub prefix: &'a [u8],
    /// Bytes after the bitcode, up to the program size. Empty on PC.
    pub trailer: &'a [u8],
}

/// Xbox additions recognised around the bitcode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct XboxExtras {
    /// The prefix starts with an `XDAT` table.
    pub xdat: bool,
    /// The trailer contains an `xbop` blob (compiler options).
    pub xbop: bool,
}

impl<'a> DxilProgram<'a> {
    pub fn parse(part: &'a [u8]) -> Result<Self, ShaderError> {
        let version = u32_at(part, 0)?;
        let size = (u32_at(part, 4)? as usize)
            .checked_mul(4)
            .filter(|&s| s <= part.len() && s >= 24)
            .ok_or(ShaderError::Malformed(
                "program size disagrees with part size",
            ))?;
        let part = &part[..size];
        if part.get(8..12) != Some(b"DXIL") {
            return Err(ShaderError::Malformed("missing DXIL magic"));
        }
        let dxil_version = u32_at(part, 12)?;
        let offset = u32_at(part, 16)?;
        let len = u32_at(part, 20)? as usize;
        let start = 8 + offset as usize;
        let bitcode = part
            .get(start..start + len)
            .ok_or(ShaderError::Malformed("bitcode out of bounds"))?;
        if bitcode.get(0..4) != Some(&LLVM_BITCODE_MAGIC) {
            return Err(ShaderError::Malformed("bitcode lacks LLVM magic"));
        }
        let prefix = part
            .get(24..start)
            .ok_or(ShaderError::Malformed("bitcode offset too small"))?;
        Ok(DxilProgram {
            kind: ShaderKind::from_raw((version >> 16) as u16),
            shader_model: (((version >> 4) & 0xF) as u8, (version & 0xF) as u8),
            dxil_version,
            bitcode,
            prefix,
            trailer: &part[start + len..],
        })
    }

    /// True for a program laid out exactly like PC DXIL.
    pub fn is_standard_layout(&self) -> bool {
        self.prefix.is_empty() && self.trailer.is_empty()
    }

    pub fn xbox_extras(&self) -> XboxExtras {
        XboxExtras {
            xdat: self.prefix.starts_with(b"XDAT"),
            xbop: self.trailer.windows(4).any(|w| w == b"xbop"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BITCODE: [u8; 8] = [0x42, 0x43, 0xC0, 0xDE, 0xAA, 0xBB, 0xCC, 0xDD];

    fn put_u32(target: &mut [u8], at: usize, value: u32) {
        target[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn version(kind: u16, major: u8, minor: u8) -> u32 {
        (kind as u32) << 16 | (major as u32) << 4 | minor as u32
    }

    fn standard(version: u32, bitcode: &[u8]) -> Vec<u8> {
        assert_eq!(bitcode.len() % 4, 0);
        let mut part = vec![0u8; 24];
        put_u32(&mut part, 0, version);
        put_u32(&mut part, 4, ((24 + bitcode.len()) / 4) as u32);
        part[8..12].copy_from_slice(b"DXIL");
        put_u32(&mut part, 12, 67);
        put_u32(&mut part, 16, 16);
        put_u32(&mut part, 20, bitcode.len() as u32);
        part.extend_from_slice(bitcode);
        part
    }

    fn xbox(version: u32, prefix: &[u8], bitcode: &[u8], trailer: &[u8]) -> Vec<u8> {
        let total = 24 + prefix.len() + bitcode.len() + trailer.len();
        assert_eq!(total % 4, 0);
        let mut part = vec![0u8; 24];
        put_u32(&mut part, 0, version);
        put_u32(&mut part, 4, (total / 4) as u32);
        part[8..12].copy_from_slice(b"DXIL");
        put_u32(&mut part, 12, 67);
        put_u32(&mut part, 16, (16 + prefix.len()) as u32);
        put_u32(&mut part, 20, bitcode.len() as u32);
        part.extend_from_slice(prefix);
        part.extend_from_slice(bitcode);
        part.extend_from_slice(trailer);
        part
    }

    #[test]
    fn shader_kind_maps_all_known_kinds_and_keeps_unknown_values() {
        use ShaderKind::*;
        let kinds = [
            (0, Pixel),
            (1, Vertex),
            (2, Geometry),
            (3, Hull),
            (4, Domain),
            (5, Compute),
            (6, Library),
            (7, RayGeneration),
            (8, Intersection),
            (9, AnyHit),
            (10, ClosestHit),
            (11, Miss),
            (12, Callable),
            (13, Mesh),
            (14, Amplification),
            (15, Node),
        ];
        for (raw, kind) in kinds {
            let part = standard(version(raw, 6, 6), &BITCODE);
            let program = DxilProgram::parse(&part).unwrap();
            assert_eq!(program.kind, kind, "kind {raw}");
            assert_eq!(program.shader_model, (6, 6));
            assert_eq!(program.dxil_version, 67);
        }
        for raw in [16u16, 42, 0x1234, 0xFFFF] {
            let part = standard(version(raw, 6, 6), &BITCODE);
            let program = DxilProgram::parse(&part).unwrap();
            assert_eq!(program.kind, Unknown(raw), "kind {raw}");
        }
        let part = standard(0xFFFF_00F1, &BITCODE);
        let program = DxilProgram::parse(&part).unwrap();
        assert_eq!(program.kind, Unknown(0xFFFF));
        assert_eq!(program.shader_model, (15, 1));
        let part = standard(0x0002_AB96, &BITCODE);
        let program = DxilProgram::parse(&part).unwrap();
        assert_eq!(program.kind, Geometry);
        assert_eq!(program.shader_model, (9, 6));
    }

    #[test]
    fn parse_standard_layout_exposes_the_bitcode_without_extras() {
        let part = standard(version(5, 6, 8), &BITCODE);
        let program = DxilProgram::parse(&part).unwrap();
        assert_eq!(program.kind, ShaderKind::Compute);
        assert_eq!(program.shader_model, (6, 8));
        assert_eq!(program.dxil_version, 67);
        assert_eq!(program.bitcode, BITCODE);
        assert!(program.prefix.is_empty());
        assert!(program.trailer.is_empty());
        assert!(program.is_standard_layout());
        assert_eq!(program.xbox_extras(), XboxExtras::default());
    }

    #[test]
    fn parse_xbox_layout_keeps_prefix_and_trailer_and_detects_markers() {
        let prefix = b"XDAT\x01\x02\x03\x04";
        let trailer = b"..xbop..";
        let part = xbox(version(2, 6, 3), prefix, &BITCODE, trailer);
        let program = DxilProgram::parse(&part).unwrap();
        assert_eq!(program.kind, ShaderKind::Geometry);
        assert_eq!(program.shader_model, (6, 3));
        assert_eq!(program.bitcode, BITCODE);
        assert_eq!(program.prefix, prefix);
        assert_eq!(program.trailer, trailer);
        assert!(!program.is_standard_layout());
        assert_eq!(
            program.xbox_extras(),
            XboxExtras {
                xdat: true,
                xbop: true
            }
        );

        let plain_prefix = b"data....";
        let plain_trailer = b"........";
        let part = xbox(version(0, 6, 0), plain_prefix, &BITCODE, plain_trailer);
        let program = DxilProgram::parse(&part).unwrap();
        assert_eq!(program.prefix, plain_prefix);
        assert_eq!(program.trailer, plain_trailer);
        assert_eq!(program.xbox_extras(), XboxExtras::default());
        assert!(!program.is_standard_layout());
    }

    #[test]
    fn parse_rejects_program_sizes_that_disagree_with_the_part() {
        for dwords in [0u32, 5, 9, u32::MAX] {
            let mut part = standard(version(5, 6, 6), &BITCODE);
            put_u32(&mut part, 4, dwords);
            assert_eq!(
                DxilProgram::parse(&part).unwrap_err(),
                ShaderError::Malformed("program size disagrees with part size"),
                "dwords {dwords}"
            );
        }
        assert_eq!(
            DxilProgram::parse(&[]).unwrap_err(),
            ShaderError::Malformed("truncated")
        );
        assert_eq!(
            DxilProgram::parse(&[0u8; 4]).unwrap_err(),
            ShaderError::Malformed("truncated")
        );
    }

    #[test]
    fn parse_rejects_missing_magic_and_out_of_bounds_bitcode() {
        let mut missing_magic = standard(version(5, 6, 6), &BITCODE);
        missing_magic[8] = b'X';
        assert_eq!(
            DxilProgram::parse(&missing_magic).unwrap_err(),
            ShaderError::Malformed("missing DXIL magic")
        );

        let mut too_long = standard(version(5, 6, 6), &BITCODE);
        put_u32(&mut too_long, 20, 9);
        assert_eq!(
            DxilProgram::parse(&too_long).unwrap_err(),
            ShaderError::Malformed("bitcode out of bounds")
        );

        let no_magic = standard(version(5, 6, 6), &[0u8; 8]);
        assert_eq!(
            DxilProgram::parse(&no_magic).unwrap_err(),
            ShaderError::Malformed("bitcode lacks LLVM magic")
        );
    }

    #[test]
    fn parse_rejects_a_bitcode_offset_before_the_header_end() {
        let mut part = vec![0u8; 24];
        put_u32(&mut part, 0, version(5, 6, 6));
        put_u32(&mut part, 4, 6);
        part[8..12].copy_from_slice(b"DXIL");
        part[12..16].copy_from_slice(&LLVM_BITCODE_MAGIC);
        put_u32(&mut part, 16, 4);
        put_u32(&mut part, 20, 4);
        assert_eq!(
            DxilProgram::parse(&part).unwrap_err(),
            ShaderError::Malformed("bitcode offset too small")
        );
    }
}
