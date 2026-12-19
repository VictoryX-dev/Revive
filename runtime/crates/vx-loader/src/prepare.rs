//! Turns a title's image into something the Windows loader maps but does
//! not run. Pure byte manipulation, so it is testable on any host.

use vx_pe::layout::{self, dir, dll_flags, file_flags};
use vx_pe::{ImageInfo, PeError};

#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    #[error(transparent)]
    Pe(#[from] PeError),
    #[error("cannot patch image: {0}")]
    Patch(&'static str),
}

/// A patched copy of an image plus everything we need from the original.
#[derive(Debug, Clone)]
pub struct PreparedImage {
    /// Parsed from the *original* bytes: imports, TLS callbacks and entry
    /// point as the title expects them.
    pub info: ImageInfo,
    /// The patched bytes to hand to the Windows loader.
    pub bytes: Vec<u8>,
    /// BLAKE3 of the original bytes: identifies the exact build.
    pub original_hash: blake3::Hash,
}

impl PreparedImage {
    /// File name for the patched copy, unique per original build.
    pub fn file_name(&self) -> String {
        format!("vx-image-{}.dll", &self.original_hash.to_hex()[..16])
    }
}

/// Produces the patched copy. The changes are:
///
/// * `IMAGE_FILE_DLL` set, entry point cleared: the OS maps it like a DLL
///   and calls nothing;
/// * import directory points to its empty terminator and the bound-import
///   directory is cleared: we bind the original slots using `info.imports`;
/// * TLS callback pointer cleared: the OS still allocates static TLS for
///   the image, but callbacks only run when we call them (after binding);
///   its base relocation is made a no-op so the 0 survives a rebase;
/// * `FORCE_INTEGRITY` cleared, checksum zeroed: the copy is unsigned.
pub fn prepare(original: &[u8]) -> Result<PreparedImage, PrepareError> {
    let info = ImageInfo::parse(original)?;
    let mut bytes = original.to_vec();

    let fh = layout::file_header_offset(&bytes).ok_or(PrepareError::Patch("no file header"))?;
    let opt =
        layout::optional_header_offset(&bytes).ok_or(PrepareError::Patch("no optional header"))?;

    let characteristics = info.characteristics | file_flags::DLL;
    write_u16(
        &mut bytes,
        fh + layout::FILE_HEADER_CHARACTERISTICS,
        characteristics,
    )?;
    write_u32(&mut bytes, opt + layout::OPT_ADDRESS_OF_ENTRY_POINT, 0)?;
    write_u32(&mut bytes, opt + layout::OPT_CHECKSUM, 0)?;
    let dll_characteristics = info.dll_characteristics & !dll_flags::FORCE_INTEGRITY;
    write_u16(
        &mut bytes,
        opt + layout::OPT_DLL_CHARACTERISTICS,
        dll_characteristics,
    )?;

    // Windows 10 assigns static TLS to the prepared DLL when its empty
    // import table is present. The parser has already walked one descriptor
    // per module up to the null terminator, regardless of the recorded Size.
    if let Some(at) = layout::data_directory_offset(&bytes, dir::IMPORT) {
        let rva = layout::read_u32(&bytes, at).ok_or(PrepareError::Patch("no import RVA"))?;
        if rva != 0 {
            let terminator = u32::try_from(info.imports.len())
                .ok()
                .and_then(|count| count.checked_mul(IMPORT_DESCRIPTOR_SIZE))
                .and_then(|offset| rva.checked_add(offset))
                .ok_or(PrepareError::Patch("import terminator RVA overflow"))?;
            write_u32(&mut bytes, at, terminator)?;
            write_u32(&mut bytes, at + 4, IMPORT_DESCRIPTOR_SIZE)?;
        }
    }
    if let Some(at) = layout::data_directory_offset(&bytes, dir::BOUND_IMPORT) {
        write(&mut bytes, at, &[0; layout::DATA_DIRECTORY_SIZE])?;
    }

    if let Some(tls) = &info.tls
        && tls.callbacks_va != 0
    {
        let at = info
            .rva_to_file_offset(tls.directory_rva)
            .ok_or(PrepareError::Patch("TLS directory is not file-backed"))?;
        write_u64(
            &mut bytes,
            at as usize + layout::TLS64_ADDRESS_OF_CALLBACKS,
            0,
        )?;
        // The field's base relocation would turn the 0 into `delta` whenever
        // the loader maps the copy away from its preferred base (Wine always
        // does for DYNAMIC_BASE images), and the loader then reads callbacks
        // from there. Make that entry a no-op.
        let field_rva = tls.directory_rva + layout::TLS64_ADDRESS_OF_CALLBACKS as u32;
        for (entry, target) in dir64_relocations(&bytes, &info) {
            if target == field_rva {
                write_u16(&mut bytes, entry, 0)?; // IMAGE_REL_BASED_ABSOLUTE
            }
        }
    }

    Ok(PreparedImage {
        info,
        bytes,
        original_hash: blake3::hash(original),
    })
}

/// Size of an IMAGE_IMPORT_DESCRIPTOR in the PE file.
const IMPORT_DESCRIPTOR_SIZE: u32 = 20;

/// Every `IMAGE_REL_BASED_DIR64` base relocation: (file offset of its entry,
/// RVA it patches). Empty if the image has no readable relocation table.
fn dir64_relocations(bytes: &[u8], info: &ImageInfo) -> Vec<(usize, u32)> {
    const DIR64: u16 = 10;
    let mut out = Vec::new();
    let Some(d) = layout::data_directory_offset(bytes, dir::BASERELOC) else {
        return out;
    };
    let (Some(rva), Some(size)) = (layout::read_u32(bytes, d), layout::read_u32(bytes, d + 4))
    else {
        return out;
    };
    let Some(start) = info.rva_to_file_offset(rva).filter(|_| size != 0) else {
        return out;
    };
    let (mut at, end) = (start as usize, start as usize + size as usize);
    while at + 8 <= end {
        let (Some(page), Some(block)) =
            (layout::read_u32(bytes, at), layout::read_u32(bytes, at + 4))
        else {
            break;
        };
        let block = block as usize;
        if block < 8 || at + block > end {
            break;
        }
        for entry in (at + 8..at + block).step_by(2) {
            let Some(e) = bytes.get(entry..entry + 2) else {
                break;
            };
            let e = u16::from_le_bytes([e[0], e[1]]);
            if e >> 12 == DIR64 {
                out.push((entry, page + u32::from(e & 0xFFF)));
            }
        }
        at += block;
    }
    out
}

fn write_u16(bytes: &mut [u8], at: usize, v: u16) -> Result<(), PrepareError> {
    write(bytes, at, &v.to_le_bytes())
}
fn write_u32(bytes: &mut [u8], at: usize, v: u32) -> Result<(), PrepareError> {
    write(bytes, at, &v.to_le_bytes())
}
fn write_u64(bytes: &mut [u8], at: usize, v: u64) -> Result<(), PrepareError> {
    write(bytes, at, &v.to_le_bytes())
}
fn write(bytes: &mut [u8], at: usize, v: &[u8]) -> Result<(), PrepareError> {
    bytes
        .get_mut(at..at + v.len())
        .ok_or(PrepareError::Patch("header field outside of file"))?
        .copy_from_slice(v);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use vx_pe::layout::{dll_flags, file_flags};

    const IMAGE_BASE: u64 = 0x140_000_000;
    const SIZE_OF_IMAGE: u32 = 0x2000;

    fn build_minimal_pe() -> Vec<u8> {
        let mut data = vec![0u8; 0x400];
        data[0] = b'M';
        data[1] = b'Z';
        data[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());

        data[0x80..0x84].copy_from_slice(b"PE\0\0");
        data[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        data[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
        data[0x94..0x96].copy_from_slice(&240u16.to_le_bytes());
        data[0x96..0x98].copy_from_slice(&2u16.to_le_bytes());

        let opt = 0x98;
        data[opt..opt + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
        data[opt + 16..opt + 20].copy_from_slice(&0x1000u32.to_le_bytes());
        data[opt + 24..opt + 32].copy_from_slice(&IMAGE_BASE.to_le_bytes());
        data[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes());
        data[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes());
        data[opt + 56..opt + 60].copy_from_slice(&SIZE_OF_IMAGE.to_le_bytes());
        data[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes());
        data[opt + 64..opt + 68].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        data[opt + 68..opt + 70].copy_from_slice(&3u16.to_le_bytes());
        data[opt + 70..opt + 72]
            .copy_from_slice(&(0x40u16 | dll_flags::FORCE_INTEGRITY).to_le_bytes());
        data[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
        let bound = opt + 112 + 11 * 8;
        data[bound..bound + 8].copy_from_slice(&[0xAB; 8]);
        let tls_dir = opt + 112 + 9 * 8;
        data[tls_dir..tls_dir + 4].copy_from_slice(&0x1000u32.to_le_bytes());
        data[tls_dir + 4..tls_dir + 8].copy_from_slice(&0x28u32.to_le_bytes());

        let sh = 0x188;
        data[sh..sh + 4].copy_from_slice(b".tls");
        data[sh + 8..sh + 12].copy_from_slice(&0x2000u32.to_le_bytes());
        data[sh + 12..sh + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        data[sh + 16..sh + 20].copy_from_slice(&0x200u32.to_le_bytes());
        data[sh + 20..sh + 24].copy_from_slice(&0x200u32.to_le_bytes());

        let callbacks = 0x200 + layout::TLS64_ADDRESS_OF_CALLBACKS;
        data[callbacks..callbacks + 8].copy_from_slice(&(IMAGE_BASE + 0x1100).to_le_bytes());
        data[0x300..0x308].copy_from_slice(&(IMAGE_BASE + 0x1200).to_le_bytes());
        data
    }

    #[test]
    fn write_helpers_write_little_endian_and_refuse_out_of_bounds() {
        let mut buf = [0u8; 16];
        write_u16(&mut buf, 1, 0x1234).unwrap();
        assert_eq!(&buf[1..3], &[0x34, 0x12]);
        write_u32(&mut buf, 3, 0xDEAD_BEEF).unwrap();
        assert_eq!(&buf[3..7], &[0xEF, 0xBE, 0xAD, 0xDE]);
        write_u64(&mut buf, 7, 0x0102_0304_0506_0708).unwrap();
        assert_eq!(&buf[7..15], &[8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(buf[0], 0);
        assert_eq!(buf[15], 0);
        write(&mut buf, 16, &[]).unwrap();

        let before = buf;
        match write(&mut buf, 16, &[1]) {
            Err(PrepareError::Patch("header field outside of file")) => {}
            other => panic!("expected out-of-file patch error, got {other:?}"),
        }
        match write_u16(&mut buf, 15, 1) {
            Err(PrepareError::Patch("header field outside of file")) => {}
            other => panic!("expected u16 out-of-file error, got {other:?}"),
        }
        match write_u32(&mut buf, 13, 1) {
            Err(PrepareError::Patch("header field outside of file")) => {}
            other => panic!("expected u32 out-of-file error, got {other:?}"),
        }
        match write_u64(&mut buf, 9, 1) {
            Err(PrepareError::Patch("header field outside of file")) => {}
            other => panic!("expected u64 out-of-file error, got {other:?}"),
        }
        assert_eq!(buf, before);
    }

    #[test]
    fn prepare_patches_minimal_pe_and_preserves_original_info() {
        let original = build_minimal_pe();
        let info = ImageInfo::parse(&original).unwrap();
        assert_eq!(info.entry_rva, 0x1000);
        assert_eq!(
            info.tls.as_ref().map(|t| (
                t.directory_rva,
                t.callbacks_va,
                t.callback_rvas.as_slice()
            )),
            Some((0x1000, IMAGE_BASE + 0x1100, [0x1200u32].as_slice()))
        );

        let prepared = prepare(&original).unwrap();
        assert_eq!(
            original,
            build_minimal_pe(),
            "prepare must not modify its input"
        );
        assert_eq!(prepared.bytes.len(), original.len());
        assert_eq!(prepared.original_hash, blake3::hash(&original));
        let hex = prepared.original_hash.to_hex();
        assert_eq!(prepared.file_name(), format!("vx-image-{}.dll", &hex[..16]));

        let fh = layout::file_header_offset(&prepared.bytes).unwrap();
        let opt = layout::optional_header_offset(&prepared.bytes).unwrap();
        let chars = u16::from_le_bytes(
            prepared.bytes[fh + layout::FILE_HEADER_CHARACTERISTICS..][..2]
                .try_into()
                .unwrap(),
        );
        assert_eq!(chars, 0x0002 | file_flags::DLL);
        let ep = u32::from_le_bytes(
            prepared.bytes[opt + layout::OPT_ADDRESS_OF_ENTRY_POINT..][..4]
                .try_into()
                .unwrap(),
        );
        assert_eq!(ep, 0);
        let checksum = u32::from_le_bytes(
            prepared.bytes[opt + layout::OPT_CHECKSUM..][..4]
                .try_into()
                .unwrap(),
        );
        assert_eq!(checksum, 0);
        let dll_chars = u16::from_le_bytes(
            prepared.bytes[opt + layout::OPT_DLL_CHARACTERISTICS..][..2]
                .try_into()
                .unwrap(),
        );
        assert_eq!(dll_chars, 0x40);
        assert_eq!(dll_chars & dll_flags::FORCE_INTEGRITY, 0);

        let bound = layout::data_directory_offset(&prepared.bytes, dir::BOUND_IMPORT).unwrap();
        assert_eq!(&prepared.bytes[bound..bound + 8], &[0; 8]);
        let tls = 0x200 + layout::TLS64_ADDRESS_OF_CALLBACKS;
        assert_eq!(&prepared.bytes[tls..tls + 8], &[0; 8]);
        assert_eq!(
            &prepared.bytes[tls + 8..tls + 24],
            &original[tls + 8..tls + 24]
        );
        assert_eq!(prepared.info.image_base, IMAGE_BASE);
        assert_eq!(prepared.info.entry_rva, 0x1000);
        assert_eq!(
            prepared.info.tls.as_ref().unwrap().callback_rvas,
            vec![0x1200]
        );
    }

    #[test]
    fn prepare_rejects_malformed_and_truncated_inputs() {
        assert!(matches!(prepare(&[]), Err(PrepareError::Pe(_))));
        assert!(matches!(prepare(&[0u8; 64]), Err(PrepareError::Pe(_))));
        let mut bad = build_minimal_pe();
        bad[0] = b'N';
        assert!(matches!(prepare(&bad), Err(PrepareError::Pe(_))));
        let good = build_minimal_pe();
        assert!(prepare(&good[..0x200]).is_err());
        assert!(ImageInfo::parse(&good[..0x200]).is_err());
    }
}
