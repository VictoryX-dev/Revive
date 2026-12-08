//! The package the installer carries: package.ps1 appends the release zip to
//! victoryx-setup.exe, then the zip's length (8 bytes, little endian) and [`MAGIC`]. The
//! installer reads its own file, finds the zip by that tail, and reads the zip's entries
//! (stored or deflated; the package's zip has one top folder, the package's name).

use std::io::Read;
use std::ops::Range;

use anyhow::{Context, Result, bail};

pub const MAGIC: &[u8; 8] = b"VXSETUP1";

/// The installer's own bytes and where its zip is in them.
pub struct Payload {
    pub bytes: Vec<u8>,
    pub zip: Range<usize>,
}

impl Payload {
    /// The executable without the package: what is installed as the uninstaller.
    pub fn stub(&self) -> &[u8] {
        &self.bytes[..self.zip.start]
    }

    pub fn zip(&self) -> &[u8] {
        &self.bytes[self.zip.clone()]
    }
}

/// The payload in `bytes` (an installer's file), if it carries one.
pub fn find(bytes: Vec<u8>) -> Option<Payload> {
    let n = bytes.len();
    if n < 16 || &bytes[n - 8..] != MAGIC {
        return None;
    }
    let len = u64::from_le_bytes(bytes[n - 16..n - 8].try_into().ok()?) as usize;
    let start = (n - 16).checked_sub(len)?;
    Some(Payload { zip: start..n - 16, bytes })
}

/// `stub` with `zip` appended as a payload (what package.ps1 writes; here for the tests).
#[cfg(test)]
pub fn append(stub: &[u8], zip: &[u8]) -> Vec<u8> {
    let mut out = stub.to_vec();
    out.extend_from_slice(zip);
    out.extend((zip.len() as u64).to_le_bytes());
    out.extend(MAGIC);
    out
}

/// One file in the zip.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Its path under the zip's top folder, with forward slashes.
    pub path: String,
    method: u16,
    crc: u32,
    packed: usize,
    pub size: u64,
    local: usize,
}

/// The zip's top folder (the package's name) and its files.
pub fn entries(zip: &[u8]) -> Result<(String, Vec<Entry>)> {
    let u16_at = |at: usize| -> Result<u16> {
        Ok(u16::from_le_bytes(zip.get(at..at + 2).context("zip cut short")?.try_into()?))
    };
    let u32_at = |at: usize| -> Result<u32> {
        Ok(u32::from_le_bytes(zip.get(at..at + 4).context("zip cut short")?.try_into()?))
    };
    // The end record: within the last 64 KiB (its comment is at most that long).
    let from = zip.len().saturating_sub(22 + 65535);
    let end = (from..zip.len().saturating_sub(21))
        .rev()
        .find(|&i| zip[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .context("not a zip: no end record")?;
    let count = u16_at(end + 10)? as usize;
    let mut at = u32_at(end + 16)? as usize;
    if count == 0xFFFF || at == 0xFFFF_FFFF {
        bail!("zip64 archives are not read");
    }
    let mut top: Option<String> = None;
    let mut files = Vec::with_capacity(count);
    for _ in 0..count {
        if u32_at(at)? != 0x0201_4b50 {
            bail!("zip: bad central directory entry");
        }
        let method = u16_at(at + 10)?;
        let crc = u32_at(at + 16)?;
        let packed = u32_at(at + 20)? as usize;
        let size = u64::from(u32_at(at + 24)?);
        let (name_len, extra_len, comment_len) =
            (u16_at(at + 28)? as usize, u16_at(at + 30)? as usize, u16_at(at + 32)? as usize);
        let local = u32_at(at + 42)? as usize;
        let name = String::from_utf8_lossy(zip.get(at + 46..at + 46 + name_len).context("zip cut short")?)
            .replace('\\', "/");
        at += 46 + name_len + extra_len + comment_len;
        if name.ends_with('/') {
            continue;
        }
        let (first, rest) = name.split_once('/').context("zip: a file outside the package's folder")?;
        if top.get_or_insert_with(|| first.to_owned()) != first {
            bail!("zip: more than one top folder");
        }
        // Nothing may land outside the install folder.
        if rest.split('/').any(|p| p.is_empty() || p == "." || p == ".." || p.contains(':')) {
            bail!("zip: unsafe path {name}");
        }
        files.push(Entry { path: rest.to_owned(), method, crc, packed, size, local });
    }
    Ok((top.context("zip: empty")?, files))
}

/// The bytes of `e`, checked against its CRC-32.
pub fn read(zip: &[u8], e: &Entry) -> Result<Vec<u8>> {
    let header = zip.get(e.local..e.local + 30).context("zip cut short")?;
    if header[..4] != [0x50, 0x4b, 0x03, 0x04] {
        bail!("zip: bad local header for {}", e.path);
    }
    let name_len = u16::from_le_bytes([header[26], header[27]]) as usize;
    let extra_len = u16::from_le_bytes([header[28], header[29]]) as usize;
    let start = e.local + 30 + name_len + extra_len;
    let packed = zip.get(start..start + e.packed).context("zip cut short")?;
    let data = match e.method {
        0 => packed.to_vec(),
        8 => {
            let mut out = Vec::with_capacity(e.size as usize);
            flate2::read::DeflateDecoder::new(packed)
                .read_to_end(&mut out)
                .with_context(|| format!("zip: {} does not inflate", e.path))?;
            out
        }
        m => bail!("zip: {} is packed with method {m}", e.path),
    };
    let mut crc = flate2::Crc::new();
    crc.update(&data);
    if data.len() as u64 != e.size || crc.sum() != e.crc {
        bail!("zip: {} is damaged (size or CRC-32 differs)", e.path);
    }
    Ok(data)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Write;

    /// A zip as the package's: one top folder, deflated files (and one stored).
    pub fn sample_zip(top: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        let (mut out, mut central) = (Vec::new(), Vec::new());
        for (i, (name, data)) in files.iter().enumerate() {
            let full = format!("{top}/{name}");
            let stored = i == 0;
            let packed = if stored {
                data.to_vec()
            } else {
                let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                z.write_all(data).unwrap();
                z.finish().unwrap()
            };
            let mut crc = flate2::Crc::new();
            crc.update(data);
            let method: u16 = if stored { 0 } else { 8 };
            let local = out.len() as u32;
            out.extend([0x50, 0x4b, 0x03, 0x04]);
            out.extend(20u16.to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(method.to_le_bytes());
            out.extend([0u8; 4]);
            out.extend(crc.sum().to_le_bytes());
            out.extend((packed.len() as u32).to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((full.len() as u16).to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(full.as_bytes());
            out.extend(&packed);
            central.extend([0x50, 0x4b, 0x01, 0x02]);
            central.extend(20u16.to_le_bytes());
            central.extend(20u16.to_le_bytes());
            central.extend(0u16.to_le_bytes());
            central.extend(method.to_le_bytes());
            central.extend([0u8; 4]);
            central.extend(crc.sum().to_le_bytes());
            central.extend((packed.len() as u32).to_le_bytes());
            central.extend((data.len() as u32).to_le_bytes());
            central.extend((full.len() as u16).to_le_bytes());
            central.extend([0u8; 12]);
            central.extend(local.to_le_bytes());
            central.extend(full.as_bytes());
        }
        let cd_at = out.len() as u32;
        out.extend(&central);
        out.extend([0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0]);
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((central.len() as u32).to_le_bytes());
        out.extend(cd_at.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    #[test]
    fn the_payload_is_found_and_its_files_read_back() {
        let zip = sample_zip("VictoryX-AMD-1.0-abc1234", &[("victoryx.exe", b"MZ launcher"), ("D3D12/core.dll", &[7u8; 5000])]);
        let setup = append(b"MZ setup stub", &zip);
        let p = find(setup).expect("payload");
        assert_eq!(p.stub(), b"MZ setup stub");
        let (top, files) = entries(p.zip()).unwrap();
        assert_eq!(top, "VictoryX-AMD-1.0-abc1234");
        assert_eq!(files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["victoryx.exe", "D3D12/core.dll"]);
        assert_eq!(read(p.zip(), &files[0]).unwrap(), b"MZ launcher");
        assert_eq!(read(p.zip(), &files[1]).unwrap(), vec![7u8; 5000]);
    }

    #[test]
    fn a_plain_executable_has_no_payload() {
        assert!(find(b"MZ just a program, no tail".to_vec()).is_none());
    }

    #[test]
    fn paths_leaving_the_folder_are_refused() {
        let zip = sample_zip("Pkg", &[("../evil.exe", b"x")]);
        assert!(entries(&zip).is_err());
    }

    #[test]
    fn a_damaged_file_is_noticed() {
        let mut zip = sample_zip("Pkg", &[("a.txt", b"hello hello")]);
        let at = zip.windows(5).position(|w| w == b"hello").unwrap();
        zip[at] = b'j';
        let (_, files) = entries(&zip).unwrap();
        assert!(read(&zip, &files[0]).is_err());
    }
}
