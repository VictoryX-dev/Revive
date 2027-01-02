//! The saves as one zip the player keeps where they like (Settings > Fixes & tweaks): a small
//! mark file, then the saves folder under `saves/`. A zip is read and checked whole before a
//! single save is touched, and the saves it replaces are backed up first ([`crate::saves`]).

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::saves;

/// The file that says what the zip is, and how its text starts.
const MARK: &str = "revive-saves.txt";
const MARK_TEXT: &str = "ReVIve save backup 1";
const ROOT: &str = "saves/";
/// More than any saves folder holds: a zip over these is not one of ours.
const MAX_BYTES: u64 = 1 << 30;
const MAX_ENTRIES: usize = 20_000;

/// What a checked zip holds.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub files: usize,
    pub size: u64,
}

/// `SaveGameBackup-2027-01-31-20-15-09.zip`, in the PC's own time.
pub fn file_name() -> String {
    #[cfg(windows)]
    let stamp = {
        // SAFETY: fills and returns a plain struct.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!(
            "{:04}-{:02}-{:02}-{:02}-{:02}-{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        )
    };
    #[cfg(not(windows))]
    let stamp = crate::state::stamp();
    format!("SaveGameBackup-{stamp}.zip")
}

/// A zip's entry: a folder's name ends in `/`.
struct Entry {
    name: String,
    data: Vec<u8>,
}

/// The folder's entries, each folder before what it holds.
fn gather(dir: &Path, prefix: &str, out: &mut Vec<Entry>) -> std::io::Result<()> {
    out.push(Entry {
        name: prefix.to_owned(),
        data: Vec::new(),
    });
    let mut entries = std::fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for e in entries {
        let name = e
            .file_name()
            .into_string()
            .map_err(|n| std::io::Error::other(format!("a name that is no text: {n:?}")))?;
        if e.file_type()?.is_dir() {
            gather(&e.path(), &format!("{prefix}{name}/"), out)?;
        } else {
            out.push(Entry {
                name: format!("{prefix}{name}"),
                data: std::fs::read(e.path())?,
            });
        }
    }
    Ok(())
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(data);
    c.sum()
}

/// A zip of the entries (deflate; no entry and no zip over 4 GB).
fn pack(entries: &[Entry]) -> Result<Vec<u8>, String> {
    if entries.len() > MAX_ENTRIES || entries.iter().map(|e| e.data.len() as u64).sum::<u64>() > MAX_BYTES {
        return Err("the saves folder is larger than a save backup can be".into());
    }
    let (mut out, mut central) = (Vec::new(), Vec::new());
    for e in entries {
        let folder = e.name.ends_with('/');
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        let packed = if folder {
            Vec::new()
        } else {
            z.write_all(&e.data).map_err(|e| e.to_string())?;
            z.finish().map_err(|e| e.to_string())?
        };
        let name_len = u16::try_from(e.name.len()).map_err(|_| "a save's name is too long")?;
        let mut h = Vec::new();
        h.extend(20u16.to_le_bytes()); // version needed
        h.extend(0x0800u16.to_le_bytes()); // UTF-8 names
        h.extend((if folder { 0u16 } else { 8 }).to_le_bytes());
        h.extend([0, 0, 0x21, 0]); // 1980-01-01
        h.extend(crc32(&e.data).to_le_bytes());
        h.extend((packed.len() as u32).to_le_bytes());
        h.extend((e.data.len() as u32).to_le_bytes());
        h.extend(name_len.to_le_bytes());
        h.extend([0, 0]); // extra
        central.extend(0x0201_4B50u32.to_le_bytes());
        central.extend(20u16.to_le_bytes()); // made by
        central.extend(&h);
        central.extend([0; 6]); // comment, disk, internal attributes
        central.extend((if folder { 0x10u32 } else { 0 }).to_le_bytes());
        central.extend((out.len() as u32).to_le_bytes());
        central.extend(e.name.as_bytes());
        out.extend(0x0403_4B50u32.to_le_bytes());
        out.extend(&h);
        out.extend(e.name.as_bytes());
        out.extend(packed);
    }
    let start = out.len() as u32;
    out.extend(&central);
    out.extend(0x0605_4B50u32.to_le_bytes());
    out.extend([0; 4]);
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend([0, 0]);
    Ok(out)
}

fn u16_at(z: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes(
        z.get(at..at.checked_add(2)?)?.try_into().ok()?,
    )))
}

fn u32_at(z: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(z.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// Whether a name of a zip can only land inside the folder it is unpacked to.
fn safe(name: &str) -> bool {
    let name = name.strip_suffix('/').unwrap_or(name);
    name.split('/').all(|p| {
        let stem = p.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")));
        !p.is_empty()
            && !p.ends_with(['.', ' '])
            && !device
            && !p.chars().any(|c| c.is_control() || "\\:*?\"<>|".contains(c))
    })
}

/// A zip's entries, each checked against its size and CRC. Zips packed again by Windows or
/// another tool are read too (stored or deflate; no encryption, no zip64).
fn unpack(z: &[u8]) -> Result<Vec<Entry>, String> {
    let bad = || "the zip is damaged".to_owned();
    let end = (0..=z.len().checked_sub(22).ok_or("it is not a zip")?)
        .rev()
        .take(65_558)
        .find(|&i| z[i..].starts_with(b"PK\x05\x06"))
        .ok_or("it is not a zip")?;
    let count = u16_at(z, end + 10).ok_or_else(bad)?;
    let mut at = u32_at(z, end + 16).ok_or_else(bad)? as usize;
    if count > MAX_ENTRIES {
        return Err("it holds more files than a save backup".into());
    }
    let (mut out, mut total, mut names) = (Vec::new(), 0u64, BTreeSet::new());
    for _ in 0..count {
        if u32_at(z, at) != Some(0x0201_4B50) {
            return Err(bad());
        }
        let flags = u16_at(z, at + 8).ok_or_else(bad)?;
        let method = u16_at(z, at + 10).ok_or_else(bad)?;
        let crc = u32_at(z, at + 16).ok_or_else(bad)?;
        let packed = u32_at(z, at + 20).ok_or_else(bad)? as usize;
        let size = u32_at(z, at + 24).ok_or_else(bad)?;
        let (n, extra, comment) = (
            u16_at(z, at + 28).ok_or_else(bad)?,
            u16_at(z, at + 30).ok_or_else(bad)?,
            u16_at(z, at + 32).ok_or_else(bad)?,
        );
        let head = u32_at(z, at + 42).ok_or_else(bad)? as usize;
        let name = z.get(at + 46..at + 46 + n).ok_or_else(bad)?;
        let name = std::str::from_utf8(name).map_err(|_| bad())?.to_owned();
        at += 46 + n + extra + comment;
        if flags & 1 != 0 {
            return Err("it is protected by a password".into());
        }
        if !safe(&name) || !names.insert(name.trim_end_matches('/').to_lowercase()) {
            return Err(format!("it holds a name no save has: {name:?}"));
        }
        total += u64::from(size);
        if total > MAX_BYTES {
            return Err("it is larger than a save backup can be".into());
        }
        if u32_at(z, head) != Some(0x0403_4B50) {
            return Err(bad());
        }
        let from = head + 30 + u16_at(z, head + 26).ok_or_else(bad)? + u16_at(z, head + 28).ok_or_else(bad)?;
        let body = z.get(from..from.checked_add(packed).ok_or_else(bad)?).ok_or_else(bad)?;
        let data = match method {
            0 => body.to_vec(),
            8 => {
                let mut v = Vec::new();
                // One byte more than it says, to see a stream that goes on.
                flate2::read::DeflateDecoder::new(body)
                    .take(u64::from(size) + 1)
                    .read_to_end(&mut v)
                    .map_err(|_| bad())?;
                v
            }
            _ => return Err("it is packed in a way the launcher does not read".into()),
        };
        if data.len() as u64 != u64::from(size) || crc32(&data) != crc {
            return Err(bad());
        }
        out.push(Entry { name, data });
    }
    Ok(out)
}

/// The saves of a zip of ours, their names without `saves/`.
fn read(zip: &Path) -> Result<Vec<Entry>, String> {
    let len = std::fs::metadata(zip).map_err(|e| e.to_string())?.len();
    if len > MAX_BYTES {
        return Err("it is larger than a save backup can be".into());
    }
    let entries = unpack(&std::fs::read(zip).map_err(|e| e.to_string())?)?;
    let marked = |e: &Entry| e.name == MARK && e.data.starts_with(MARK_TEXT.as_bytes());
    if !entries.iter().any(marked) {
        return Err("it is not a save backup made by ReVIve".into());
    }
    let mut out = Vec::new();
    for e in entries {
        if e.name == MARK || e.name == ROOT {
            continue;
        }
        let Some(rest) = e.name.strip_prefix(ROOT) else {
            return Err(format!("it holds something that is no save: {:?}", e.name));
        };
        out.push(Entry {
            name: rest.to_owned(),
            data: e.data,
        });
    }
    if out.iter().all(|e| e.name.ends_with('/')) {
        return Err("it holds no saves".into());
    }
    Ok(out)
}

fn found(entries: &[Entry]) -> Found {
    Found {
        files: entries.iter().filter(|e| !e.name.ends_with('/')).count(),
        size: entries.iter().map(|e| e.data.len() as u64).sum(),
    }
}

/// Checks a zip whole. Nothing is written.
pub fn check(zip: &Path) -> Result<Found, String> {
    read(zip).map(|e| found(&e))
}

/// Writes the saves to `to`, then reads the file back. Ok(None): there are no saves. A zip that
/// was there is replaced only by a whole new one.
pub fn write(data: &Path, to: &Path) -> Result<Option<Found>, String> {
    if !crate::gamedata::has_saves(data) {
        return Ok(None);
    }
    let dir = saves::saves_dir(data);
    if to
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .is_some_and(|p| dir.canonicalize().is_ok_and(|d| p.starts_with(d)))
    {
        return Err("choose a place outside the game's own saves folder".into());
    }
    let mut entries = vec![Entry {
        name: MARK.to_owned(),
        data: format!("{MARK_TEXT}\r\nRestore it in the launcher: Settings > Fixes & tweaks.\r\n").into_bytes(),
    }];
    gather(&dir, ROOT, &mut entries).map_err(|e| format!("could not read the saves: {e}"))?;
    let part = to.with_extension("zip.part");
    let done = std::fs::write(&part, pack(&entries)?)
        .map_err(|e| e.to_string())
        .and_then(|()| check(&part))
        .and_then(|f| std::fs::rename(&part, to).map(|()| f).map_err(|e| e.to_string()));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done.map(Some)
}

/// Puts a zip's saves in place of the saves there now, which are backed up into `backups` first.
pub fn restore_with(data: &Path, backups: &Path, zip: &Path) -> Result<(), String> {
    let entries = read(zip)?;
    let f = found(&entries);
    let dir: PathBuf = saves::saves_dir(data).with_extension("unpacked");
    let _ = std::fs::remove_dir_all(&dir);
    let unpacked = (|| {
        std::fs::create_dir_all(&dir)?;
        for e in &entries {
            let to = dir.join(&e.name);
            if e.name.ends_with('/') {
                std::fs::create_dir_all(&to)?;
            } else {
                std::fs::create_dir_all(to.parent().unwrap_or(&dir))?;
                std::fs::write(&to, &e.data)?;
            }
        }
        Ok::<(), std::io::Error>(())
    })();
    let done = unpacked
        .map_err(|e| format!("could not unpack the backup: {e}"))
        .and_then(|()| {
            let b = saves::Backup {
                path: dir.clone(),
                taken: 0,
                why: String::new(),
                size: f.size,
                files: f.files,
            };
            saves::restore_from(data, backups, &b)
        });
    let _ = std::fs::remove_dir_all(&dir);
    done
}

pub fn restore(data: &Path, zip: &Path) -> Result<(), String> {
    restore_with(data, &saves::backups_dir(), zip)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, data: &[u8]) -> Entry {
        Entry {
            name: name.into(),
            data: data.into(),
        }
    }

    #[test]
    fn saves_go_to_a_zip_and_come_back() {
        let d = std::env::temp_dir().join(format!("vx-save-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (data, backups, zip) = (d.join("data"), d.join("backups"), d.join("b.zip"));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(write(&data, &zip), Ok(None));
        let saves = saves::saves_dir(&data);
        let (a, b) = (
            saves.join("slot~1").join("v2").join("0"),
            saves.join("slot~1").join("v2").join("empty"),
        );
        std::fs::create_dir_all(saves.join("nothing")).unwrap();
        std::fs::create_dir_all(a.parent().unwrap()).unwrap();
        std::fs::write(&a, [7u8; 5000]).unwrap();
        std::fs::write(&b, b"").unwrap();
        let f = write(&data, &zip).unwrap().unwrap();
        assert_eq!(f, Found { files: 2, size: 5000 });
        assert!(!d.join("b.zip.part").exists());
        assert!(write(&data, &saves.join("x.zip")).is_err());

        std::fs::write(&a, b"played on").unwrap();
        std::fs::write(saves.join("later"), b"new").unwrap();
        restore_with(&data, &backups, &zip).unwrap();
        assert_eq!(std::fs::read(&a).unwrap(), [7u8; 5000]);
        assert!(b.is_file() && saves.join("nothing").is_dir() && !saves.join("later").exists());
        assert!(!saves.with_extension("unpacked").exists());
        // What was replaced is kept.
        let kept = saves::list_backups_in(&backups);
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read(kept[0].path.join("later")).unwrap(), b"new");

        // A damaged zip and one that is no backup change nothing.
        let mut z = std::fs::read(&zip).unwrap();
        // Inside the packed bytes of a save, after its name.
        let name = b"saves/slot~1/v2/0";
        let at = z.windows(name.len()).position(|w| w == name).unwrap() + name.len() + 2;
        z[at] ^= 0xFF;
        let broken = d.join("broken.zip");
        std::fs::write(&broken, &z).unwrap();
        assert!(restore_with(&data, &backups, &broken).is_err());
        std::fs::write(&broken, pack(&[entry("saves/a", b"x")]).unwrap()).unwrap();
        assert!(check(&broken).unwrap_err().contains("not a save backup"));
        assert_eq!(std::fs::read(&a).unwrap(), [7u8; 5000]);
        assert_eq!(saves::list_backups_in(&backups).len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn names_that_leave_the_folder_are_refused() {
        for n in [
            "../a",
            "saves/../../a",
            "/a",
            "C:/a",
            "saves\\a",
            "saves//a",
            "saves/a. ",
            "saves/NUL.txt",
            "saves/com1",
            "",
        ] {
            assert!(!safe(n), "{n:?}");
            assert!(unpack(&pack(&[entry(n, b"x")]).unwrap()).is_err(), "{n:?}");
        }
        for n in [
            "saves/",
            "saves/Player~333dc56d/v138/0",
            "saves/manifest",
            "revive-saves.txt",
        ] {
            assert!(safe(n), "{n:?}");
        }
        // The same file twice, by Windows' rules.
        assert!(unpack(&pack(&[entry("a", b"1"), entry("A", b"2")]).unwrap()).is_err());
        assert!(unpack(b"not a zip at all, only some text").is_err());
        assert!(unpack(b"").is_err());
    }

    #[test]
    fn the_name_has_its_date() {
        let n = file_name();
        assert!(n.starts_with("SaveGameBackup-2") && n.ends_with(".zip"), "{n}");
        assert!(safe(&n));
    }
}
