//! `SGD5`: the engine's shader file. Each record holds one shader container,
//! deflate-packed. The header tables are not decoded yet, so records are
//! found by their marker and cross-checked by their sizes:
//!
//! ```text
//! u8 name length (with NUL), name, NUL, u8 kind,
//! u32 n, u32 0x000DDCE7, u32 n, u32 unpacked size, raw deflate (n - 12 bytes)
//! ```

pub const MAGIC: &[u8; 4] = b"SGD5";
const MARKER: [u8; 4] = 0x000D_DCE7_u32.to_le_bytes();
/// Containers are at most a few MiB; refuse to allocate for absurd sizes.
const MAX_UNPACKED: usize = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record<'a> {
    /// Offset of the marker in the file.
    pub offset: usize,
    /// Like `PS_<name>_<hash>_Wrapped`; `None` if the bytes before the
    /// record do not read as one.
    pub name: Option<&'a str>,
    /// Record type, meaning unknown (0x32 most shaders, 0x41 mesh shaders
    /// and some material families, 0x3c compute, 0x40, 0x42).
    pub kind: u8,
    packed: &'a [u8],
    unpacked_size: usize,
}

impl Record<'_> {
    /// The container, or `None` if the stream is corrupt.
    pub fn unpack(&self) -> Option<Vec<u8>> {
        vx_formats::deflate::deflate_decompress_exact_vec(self.packed, self.unpacked_size).ok()
    }
}

/// An SGD5 file, or a file holding one (an archive: records are found by
/// their marker, so no index is needed).
pub fn is_sgd5(file: &[u8]) -> bool {
    memchr::memmem::find(file, MAGIC).is_some()
}

/// Every record in an SGD5 file, in file order.
pub fn records(file: &[u8]) -> impl Iterator<Item = Record<'_>> {
    memchr::memmem::find_iter(file, &MARKER).filter_map(|at| record(file, at))
}

fn record(file: &[u8], at: usize) -> Option<Record<'_>> {
    let u32_at = |o: usize| {
        file.get(o..o + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")) as usize)
    };
    let n = u32_at(at.checked_sub(4)?)?;
    let unpacked_size = u32_at(at + 8)?;
    if u32_at(at + 4)? != n || n < 12 || unpacked_size > MAX_UNPACKED {
        return None;
    }
    let nul = at.checked_sub(6)?;
    Some(Record {
        offset: at,
        name: (file[nul] == 0).then(|| name_before(file, nul)).flatten(),
        kind: file[at - 5],
        packed: file.get(at + 12..at + n)?,
        unpacked_size,
    })
}

/// The printable name that ends at `nul` and follows its length byte.
fn name_before(file: &[u8], nul: usize) -> Option<&str> {
    let run = file[..nul]
        .iter()
        .rposition(|b| !b.is_ascii_graphic())
        .map_or(0, |p| p + 1);
    // From 32 characters on, the length byte is printable too.
    (run.saturating_sub(1)..nul)
        .find(|&l| usize::from(file[l]) == nul - l)
        .and_then(|l| std::str::from_utf8(&file[l + 1..nul]).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record_bytes(name: &[u8], kind: u8, unpacked: u32, packed: &[u8]) -> Vec<u8> {
        let n = 12 + packed.len() as u32;
        let mut out = vec![name.len() as u8 + 1];
        out.extend_from_slice(name);
        out.push(0);
        out.push(kind);
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&MARKER);
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&unpacked.to_le_bytes());
        out.extend_from_slice(packed);
        out
    }

    fn marker_at(file: &[u8]) -> usize {
        file.windows(4).position(|w| w == MARKER).expect("marker")
    }

    #[test]
    fn is_sgd5_finds_the_magic_anywhere_in_the_file() {
        assert!(!is_sgd5(&record_bytes(b"PS_A", 0x32, 0, &[])));
        let mut archive = b"header".to_vec();
        archive.extend_from_slice(MAGIC);
        archive.extend_from_slice(b"body");
        assert!(is_sgd5(&archive));
    }

    #[test]
    fn records_read_header_fields_and_unpack_a_stored_block() {
        // Final stored deflate block with LEN 0: a valid empty payload.
        let packed = [0x01, 0x00, 0x00, 0xFF, 0xFF];
        let bytes = record_bytes(b"PS_A", 0x32, 0, &packed);
        let recs: Vec<_> = records(&bytes).collect();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].offset, 11);
        assert_eq!(recs[0].name, Some("PS_A"));
        assert_eq!(recs[0].kind, 0x32);
        assert_eq!(recs[0].unpack(), Some(Vec::new()));

        let mut corrupt = bytes.clone();
        let corrupt_at = marker_at(&corrupt);
        corrupt[corrupt_at + 12] = 0x00;
        let rec = records(&corrupt).next().expect("record");
        assert_eq!(rec.unpack(), None);
    }

    #[test]
    fn records_allow_a_missing_name_and_keep_multiple_records_in_order() {
        let packed = [0x01, 0x00, 0x00, 0xFF, 0xFF];
        let prefix = b"junk";
        let first = record_bytes(b"PS_A", 0x32, 0, &packed);
        let mut second = record_bytes(b"PS_B", 0x41, 0, &packed);
        let second_at = prefix.len() + first.len() + marker_at(&second);
        second[5] = b'X';

        let mut archive = prefix.to_vec();
        archive.extend_from_slice(&first);
        archive.extend_from_slice(&second);
        let recs: Vec<_> = records(&archive).collect();
        assert_eq!(recs.len(), 2);
        assert_eq!(
            (recs[0].offset, recs[0].name, recs[0].kind),
            (prefix.len() + 11, Some("PS_A"), 0x32)
        );
        assert_eq!(
            (recs[1].offset, recs[1].name, recs[1].kind),
            (second_at, None, 0x41)
        );
    }

    #[test]
    fn records_reject_bad_sizes_and_truncated_payloads() {
        let base = record_bytes(b"PS_A", 0x32, 0, &[0x01, 0x00, 0x00, 0xFF, 0xFF]);

        let mut mismatch = base.clone();
        let at = marker_at(&mismatch);
        mismatch[at - 4] = mismatch[at - 4].wrapping_add(1);
        assert_eq!(records(&mismatch).count(), 0);

        let mut too_short = base.clone();
        too_short[at - 4..at].copy_from_slice(&11u32.to_le_bytes());
        too_short[at + 4..at + 8].copy_from_slice(&11u32.to_le_bytes());
        assert_eq!(records(&too_short).count(), 0);

        let oversized = record_bytes(b"PS_A", 0x32, (64 << 20) + 1, &[]);
        assert_eq!(records(&oversized).count(), 0);

        let mut truncated = base;
        truncated.pop();
        assert_eq!(records(&truncated).count(), 0);
    }
}
