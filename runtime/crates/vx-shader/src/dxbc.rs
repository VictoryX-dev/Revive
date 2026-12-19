//! The DXBC container: a header, then a table of FourCC-tagged parts.
//!
//! ```text
//! 0x00  "DXBC"
//! 0x04  digest[16]
//! 0x14  version major u16, minor u16
//! 0x18  total size u32
//! 0x1C  part count u32
//! 0x20  part offsets u32[count]
//! part: fourcc[4], size u32, data[size]
//! ```

use crate::ShaderError;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FourCC(pub [u8; 4]);

impl FourCC {
    pub const DXIL: FourCC = FourCC(*b"DXIL");
    pub const STAT: FourCC = FourCC(*b"STAT");
    pub const RTS0: FourCC = FourCC(*b"RTS0");
    pub const PSV0: FourCC = FourCC(*b"PSV0");
    pub const ISG1: FourCC = FourCC(*b"ISG1");
    pub const OSG1: FourCC = FourCC(*b"OSG1");
    /// Per-primitive outputs of a mesh shader.
    pub const PSG1: FourCC = FourCC(*b"PSG1");
    pub const SFI0: FourCC = FourCC(*b"SFI0");
    pub const HASH: FourCC = FourCC(*b"HASH");
    pub const ILDB: FourCC = FourCC(*b"ILDB");
    pub const ILDN: FourCC = FourCC(*b"ILDN");
}

impl std::fmt::Debug for FourCC {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self)
    }
}

impl std::fmt::Display for FourCC {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for &b in &self.0 {
            let c = if b.is_ascii_graphic() { b as char } else { '.' };
            write!(f, "{c}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Part<'a> {
    pub fourcc: FourCC,
    /// Offset of the part header within the container.
    pub offset: usize,
    pub data: &'a [u8],
}

#[derive(Debug, Clone)]
pub struct Container<'a> {
    pub digest: [u8; 16],
    pub version: (u16, u16),
    /// The header's total size, checked against the data: the container is
    /// exactly this many bytes, whatever follows it.
    pub size: usize,
    pub parts: Vec<Part<'a>>,
    /// The container's bytes (`size` of them): what the hash a program is known by is taken
    /// of.
    pub raw: &'a [u8],
}

const HEADER_SIZE: usize = 0x20;
const MAX_PARTS: usize = 256;

impl<'a> Container<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, ShaderError> {
        if data.len() < HEADER_SIZE || &data[0..4] != b"DXBC" {
            return Err(ShaderError::NotDxbc);
        }
        let digest = data[4..20].try_into().expect("16 bytes");
        let version = (u16_at(data, 0x14)?, u16_at(data, 0x16)?);
        let total = u32_at(data, 0x18)? as usize;
        if total > data.len() || total < HEADER_SIZE {
            return Err(ShaderError::Malformed("container size disagrees with data"));
        }
        let data = &data[..total];
        let count = u32_at(data, 0x1C)? as usize;
        if count > MAX_PARTS {
            return Err(ShaderError::Malformed("implausible part count"));
        }
        let mut parts = Vec::with_capacity(count);
        for i in 0..count {
            let offset = u32_at(data, HEADER_SIZE + 4 * i)? as usize;
            let fourcc = FourCC(
                data.get(offset..offset + 4)
                    .ok_or(ShaderError::Malformed("part header out of bounds"))?
                    .try_into()
                    .expect("4 bytes"),
            );
            let size = u32_at(data, offset + 4)? as usize;
            let body = data
                .get(offset + 8..offset + 8 + size)
                .ok_or(ShaderError::Malformed("part data out of bounds"))?;
            parts.push(Part {
                fourcc,
                offset,
                data: body,
            });
        }
        Ok(Container {
            digest,
            version,
            size: total,
            parts,
            raw: data,
        })
    }

    pub fn part(&self, fourcc: FourCC) -> Option<&Part<'a>> {
        self.parts.iter().find(|p| p.fourcc == fourcc)
    }
}

pub(crate) fn u16_at(data: &[u8], at: usize) -> Result<u16, ShaderError> {
    data.get(at..at + 2)
        .map(|b| u16::from_le_bytes(b.try_into().expect("2 bytes")))
        .ok_or(ShaderError::Malformed("truncated"))
}

pub(crate) fn u32_at(data: &[u8], at: usize) -> Result<u32, ShaderError> {
    data.get(at..at + 4)
        .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
        .ok_or(ShaderError::Malformed("truncated"))
}

pub(crate) fn u64_at(data: &[u8], at: usize) -> Result<u64, ShaderError> {
    data.get(at..at + 8)
        .map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")))
        .ok_or(ShaderError::Malformed("truncated"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(total: u32, count: u32) -> Vec<u8> {
        let mut data = vec![0u8; 0x20 + 4 * count as usize];
        data[..4].copy_from_slice(b"DXBC");
        for (i, b) in data[4..20].iter_mut().enumerate() {
            *b = 0xA0 + i as u8;
        }
        data[0x14..0x16].copy_from_slice(&1u16.to_le_bytes());
        data[0x16..0x18].copy_from_slice(&5u16.to_le_bytes());
        data[0x18..0x1C].copy_from_slice(&total.to_le_bytes());
        data[0x1C..0x20].copy_from_slice(&count.to_le_bytes());
        data
    }

    #[test]
    fn fourcc_display_keeps_graphic_bytes_and_replaces_others_with_dots() {
        assert_eq!(FourCC::DXIL.to_string(), "DXIL");
        assert_eq!(format!("{:?}", FourCC::DXIL), "DXIL");
        assert_eq!(FourCC(*b"A\0 \x7F").to_string(), "A...");
        assert_eq!(FourCC([0xFF, b'!', b'~', 0x1F]).to_string(), ".!~.");
        assert_eq!(FourCC::DXIL, FourCC(*b"DXIL"));
        assert_ne!(FourCC::DXIL, FourCC::HASH);
    }

    #[test]
    fn readers_decode_little_endian_and_report_truncation() {
        let data = [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
        assert_eq!(u16_at(&data, 0), Ok(0x0100));
        assert_eq!(u16_at(&data, 3), Ok(0x0403));
        assert_eq!(u16_at(&data, 10), Ok(0x0B0A));
        assert_eq!(
            u16_at(&data, 11).unwrap_err(),
            ShaderError::Malformed("truncated")
        );
        assert_eq!(u32_at(&data, 2), Ok(0x0504_0302));
        assert_eq!(u32_at(&data, 8), Ok(0x0B0A_0908));
        assert_eq!(
            u32_at(&data, 9).unwrap_err(),
            ShaderError::Malformed("truncated")
        );
        assert_eq!(u64_at(&data, 0), Ok(0x0706_0504_0302_0100));
        assert_eq!(u64_at(&data, 4), Ok(0x0B0A_0908_0706_0504));
        assert_eq!(
            u64_at(&data, 5).unwrap_err(),
            ShaderError::Malformed("truncated")
        );
    }

    #[test]
    fn parse_reads_header_and_parts_and_ignores_bytes_after_the_declared_size() {
        let mut data = header(0, 2);
        data[0x20..0x24].copy_from_slice(&40u32.to_le_bytes());
        data[0x24..0x28].copy_from_slice(&51u32.to_le_bytes());
        data.extend_from_slice(b"DXIL");
        data.extend_from_slice(&3u32.to_le_bytes());
        data.extend_from_slice(&[9, 8, 7]);
        data.extend_from_slice(b"PSV0");
        data.extend_from_slice(&4u32.to_le_bytes());
        data.extend_from_slice(&[1, 2, 3, 4]);
        assert_eq!(data.len(), 63);
        data[0x18..0x1C].copy_from_slice(&63u32.to_le_bytes());
        let mut bytes = data.clone();
        bytes.extend_from_slice(&[0xFF, 0xEE]);
        bytes.extend_from_slice(b"trailing garbage");

        let container = Container::parse(&bytes).unwrap();
        assert_eq!(container.size, 63);
        assert_eq!(container.version, (1, 5));
        assert_eq!(
            container.digest,
            [
                0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xAB, 0xAC, 0xAD,
                0xAE, 0xAF
            ]
        );
        assert_eq!(container.raw, &bytes[..63]);
        assert_eq!(container.parts.len(), 2);
        assert_eq!(container.parts[0].fourcc, FourCC::DXIL);
        assert_eq!(container.parts[0].offset, 40);
        assert_eq!(container.parts[0].data, [9, 8, 7]);
        assert_eq!(container.parts[1].fourcc, FourCC::PSV0);
        assert_eq!(container.parts[1].offset, 51);
        assert_eq!(container.parts[1].data, [1, 2, 3, 4]);
        assert_eq!(container.part(FourCC::DXIL).unwrap().data, [9, 8, 7]);
        assert_eq!(container.part(FourCC::PSV0).unwrap().data, [1, 2, 3, 4]);
        assert!(container.part(FourCC::HASH).is_none());
    }

    #[test]
    fn parse_accepts_a_zero_part_container_and_a_zero_sized_part() {
        let empty = header(32, 0);
        let container = Container::parse(&empty).unwrap();
        assert_eq!(container.size, 32);
        assert!(container.parts.is_empty());
        assert!(container.part(FourCC::DXIL).is_none());

        let mut data = header(44, 1);
        data[0x20..0x24].copy_from_slice(&36u32.to_le_bytes());
        data.resize(44, 0);
        data[36..40].copy_from_slice(b"STAT");
        data[40..44].copy_from_slice(&0u32.to_le_bytes());
        let container = Container::parse(&data).unwrap();
        assert_eq!(container.parts.len(), 1);
        assert_eq!(container.part(FourCC::STAT).unwrap().offset, 36);
        assert!(container.part(FourCC::STAT).unwrap().data.is_empty());
    }

    #[test]
    fn parse_rejects_short_wrong_magic_and_inconsistent_sizes() {
        assert_eq!(Container::parse(&[]).unwrap_err(), ShaderError::NotDxbc);
        let bytes = header(32, 0);
        assert_eq!(
            Container::parse(&bytes[..31]).unwrap_err(),
            ShaderError::NotDxbc
        );
        let mut wrong_magic = bytes.clone();
        wrong_magic[0] = b'X';
        assert_eq!(
            Container::parse(&wrong_magic).unwrap_err(),
            ShaderError::NotDxbc
        );
        assert_eq!(
            Container::parse(&header(31, 0)).unwrap_err(),
            ShaderError::Malformed("container size disagrees with data")
        );
        assert_eq!(
            Container::parse(&header(33, 0)).unwrap_err(),
            ShaderError::Malformed("container size disagrees with data")
        );
    }

    #[test]
    fn parse_rejects_implausible_counts_and_out_of_bounds_parts() {
        assert_eq!(
            Container::parse(&header(32, 257)).unwrap_err(),
            ShaderError::Malformed("implausible part count")
        );

        let mut header_oob = header(36, 1);
        header_oob[0x20..0x24].copy_from_slice(&36u32.to_le_bytes());
        assert_eq!(
            Container::parse(&header_oob).unwrap_err(),
            ShaderError::Malformed("part header out of bounds")
        );

        let mut truncated_size = header(40, 1);
        truncated_size[0x20..0x24].copy_from_slice(&36u32.to_le_bytes());
        truncated_size.resize(40, 0);
        truncated_size[36..40].copy_from_slice(b"DXIL");
        assert_eq!(
            Container::parse(&truncated_size).unwrap_err(),
            ShaderError::Malformed("truncated")
        );

        let mut data_oob = header(44, 1);
        data_oob[0x20..0x24].copy_from_slice(&36u32.to_le_bytes());
        data_oob.resize(44, 0);
        data_oob[36..40].copy_from_slice(b"DXIL");
        data_oob[40..44].copy_from_slice(&5u32.to_le_bytes());
        assert_eq!(
            Container::parse(&data_oob).unwrap_err(),
            ShaderError::Malformed("part data out of bounds")
        );
    }
}
