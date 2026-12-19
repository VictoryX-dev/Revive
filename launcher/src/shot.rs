//! `--screenshot <png> [--tab <page>] [--dialog guide|import|combo|message] [--size WxH]`:
//! the window on one page, saved as a picture, then closed. Not in the usage: it is for
//! checking the look.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shot {
    pub path: PathBuf,
    /// play, warmup, mods, settings (or hud), tools (or logs, saves, pc, advanced) or help.
    pub tab: String,
    /// guide or import: that dialog open over the page; combo: a Settings drop-down open;
    /// search:<words>: those words in the search box;
    /// message: a long message in the foot.
    pub dialog: Option<String>,
    /// The window's inner size, if not the usual one.
    pub size: Option<[f32; 2]>,
}

/// Writes RGBA pixels as a PNG (stored, not compressed: no dependency for a debug picture).
pub fn write_png(path: &Path, width: usize, height: usize, rgba: &[u8]) -> std::io::Result<()> {
    // The image data: each row behind a 0 (no filter).
    let mut raw = Vec::with_capacity((width * 4 + 1) * height);
    for row in rgba.chunks_exact(width * 4).take(height) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    // zlib: stored deflate blocks of at most 65535 bytes, then the Adler-32.
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        let n = b.len() as u16;
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut s) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65521;
        s = (s + a) % 65521;
    }
    z.extend_from_slice(&((s << 16) | a).to_be_bytes());

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    for (kind, data) in [(b"IHDR", &ihdr[..]), (b"IDAT", &z[..]), (b"IEND", &[][..])] {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, out)
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::{crc32, write_png};

    #[test]
    fn crc_of_iend() {
        // Every PNG ends with this chunk and CRC.
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn a_written_png_creates_its_folder_and_decodes_to_the_same_pixels() {
        let d = std::env::temp_dir().join(format!("vx-shot-{}-new", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let path = d.join("shot.png");
        let px: [u8; 8] = [255, 0, 0, 255, 0, 255, 0, 128];
        write_png(&path, 2, 1, &px).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let img = image::load_from_memory(&bytes).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (2, 1));
        assert_eq!(img.as_raw(), &px);
        // More than one stored block (65535 bytes): a wide row spills into two blocks.
        let wide = vec![7u8; 40_000 * 4];
        let big = d.join("wide.png");
        write_png(&big, 40_000, 1, &wide).unwrap();
        let img = image::load_from_memory(&std::fs::read(&big).unwrap())
            .unwrap()
            .to_rgba8();
        assert_eq!(img.dimensions(), (40_000, 1));
        assert_eq!(img.as_raw(), &wide);
        let _ = std::fs::remove_dir_all(&d);
    }
}
