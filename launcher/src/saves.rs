//! The game's saves (`<data>\7952987A\saves`) and their backups in
//! `%LOCALAPPDATA%\VictoryX\backups\saves-<UTC stamp>-<why>`: a copy is taken before each start
//! from the launcher and when asked, the newest [`KEEP`] are kept, and one can be put back (the
//! saves there are backed up first, so a restore can be undone).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Backups kept: older ones are deleted when a new one is taken.
pub const KEEP: usize = 10;

/// The saves folder of a data folder.
pub fn saves_dir(data: &Path) -> PathBuf {
    crate::gamedata::title_dir(data).join("saves")
}

/// Where the backups go.
pub fn backups_dir() -> PathBuf {
    crate::settings::app_dir().join("backups")
}

/// One entry of the saves folder (a file, or a folder of files).
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    /// Seconds since 1970 of its newest change.
    pub modified: Option<u64>,
}

fn secs(t: SystemTime) -> Option<u64> {
    t.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// The size, file count and newest change of everything under `p`.
fn measure(p: &Path) -> (u64, usize, Option<u64>) {
    let Ok(meta) = std::fs::metadata(p) else {
        return (0, 0, None);
    };
    if meta.is_file() {
        return (meta.len(), 1, meta.modified().ok().and_then(secs));
    }
    let mut total = (0, 0, meta.modified().ok().and_then(secs));
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            let (s, n, m) = measure(&e.path());
            total.0 += s;
            total.1 += n;
            total.2 = total.2.max(m);
        }
    }
    total
}

/// The saves, newest first.
pub fn list(data: &Path) -> Vec<Entry> {
    let Ok(rd) = std::fs::read_dir(saves_dir(data)) else {
        return Vec::new();
    };
    let mut out: Vec<Entry> = rd
        .flatten()
        .map(|e| {
            let (size, _, modified) = measure(&e.path());
            Entry {
                name: e.file_name().to_string_lossy().into_owned(),
                size,
                modified,
            }
        })
        .collect();
    out.sort_by_key(|e| std::cmp::Reverse(e.modified));
    out
}

/// A backup.
#[derive(Clone, Debug, PartialEq)]
pub struct Backup {
    pub path: PathBuf,
    /// When it was taken (seconds since 1970).
    pub taken: u64,
    /// Why: before a start, by hand, before a restore.
    pub why: String,
    pub size: u64,
    pub files: usize,
}

impl Backup {
    pub fn why_text(&self) -> &'static str {
        match self.why.as_str() {
            "launch" => "Before a start",
            "manual" => "Backed up by you",
            "restore" => "Before a restore",
            _ => "Backup",
        }
    }
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let p = e.path();
        if e.file_type()?.is_dir() {
            copy_dir(&p, &to.join(e.file_name()))?;
        } else {
            std::fs::copy(&p, to.join(e.file_name()))?;
        }
    }
    Ok(())
}

/// Takes a backup of the saves (`why`: launch, manual or restore) into `dir`. Ok(None): there are
/// no saves to back up.
pub fn backup_into(data: &Path, dir: &Path, why: &str) -> Result<Option<PathBuf>, String> {
    let from = saves_dir(data);
    if !crate::gamedata::has_saves(data) {
        return Ok(None);
    }
    let stamp = crate::state::stamp();
    let mut to = dir.join(format!("saves-{stamp}-{why}"));
    let mut n = 2;
    while to.exists() {
        to = dir.join(format!("saves-{stamp}-{why}-{n}"));
        n += 1;
    }
    copy_dir(&from, &to).map_err(|e| format!("could not copy the saves to {}: {e}", to.display()))?;
    prune(dir, KEEP);
    Ok(Some(to))
}

/// [`backup_into`] the usual folder.
pub fn backup(data: &Path, why: &str) -> Result<Option<PathBuf>, String> {
    backup_into(data, &backups_dir(), why)
}

/// The backups in `dir`, newest first.
pub fn list_backups_in(dir: &Path) -> Vec<Backup> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<Backup> = rd
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_str()?.to_owned();
            let rest = name.strip_prefix("saves-")?;
            let taken = crate::runs::parse_stamp(rest.get(..15)?)?;
            let why = rest.get(16..).unwrap_or("").split('-').next().unwrap_or("").to_owned();
            let (size, files, _) = measure(&path);
            path.is_dir().then_some(Backup {
                path,
                taken,
                why,
                size,
                files,
            })
        })
        .collect();
    out.sort_by(|a, b| b.taken.cmp(&a.taken).then(b.path.cmp(&a.path)));
    out
}

pub fn list_backups() -> Vec<Backup> {
    list_backups_in(&backups_dir())
}

/// Deletes all but the newest `keep` backups.
fn prune(dir: &Path, keep: usize) {
    for b in list_backups_in(dir).into_iter().skip(keep) {
        let _ = std::fs::remove_dir_all(&b.path);
    }
}

/// Puts a backup's saves in place of the saves there now, which are backed up first.
pub fn restore_from(data: &Path, dir: &Path, b: &Backup) -> Result<(), String> {
    if !b.path.is_dir() {
        return Err(format!("{} is gone", b.path.display()));
    }
    backup_into(data, dir, "restore")?;
    let saves = saves_dir(data);
    let staging = saves.with_extension("restoring");
    let _ = std::fs::remove_dir_all(&staging);
    copy_dir(&b.path, &staging).map_err(|e| format!("could not copy the backup: {e}"))?;
    if saves.exists() {
        let old = saves.with_extension(format!("old-{}", crate::state::stamp()));
        std::fs::rename(&saves, &old).map_err(|e| {
            let _ = std::fs::remove_dir_all(&staging);
            format!("could not move the saves aside (is the game running?): {e}")
        })?;
        let _ = std::fs::remove_dir_all(&old);
    }
    std::fs::rename(&staging, &saves).map_err(|e| format!("could not put the backup in place: {e}"))
}

pub fn restore(data: &Path, b: &Backup) -> Result<(), String> {
    restore_from(data, &backups_dir(), b)
}

/// Bytes as people read them: "3.1 MB", "820 KB", "2.4 GB".
pub fn size_text(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} KB", b / 1e3)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_is_taken_kept_and_put_back() {
        let d = std::env::temp_dir().join(format!("vx-saves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (data, dir) = (d.join("data"), d.join("backups"));
        assert_eq!(backup_into(&data, &dir, "manual"), Ok(None));
        let saves = saves_dir(&data);
        std::fs::create_dir_all(saves.join("slot1")).unwrap();
        std::fs::write(saves.join("slot1").join("a.sav"), b"first").unwrap();
        let taken = backup_into(&data, &dir, "manual").unwrap().unwrap();
        assert!(taken.join("slot1").join("a.sav").is_file());
        let list = list_backups_in(&dir);
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].why.as_str(), list[0].files, list[0].size), ("manual", 1, 5));
        std::fs::write(saves.join("slot1").join("a.sav"), b"second").unwrap();
        restore_from(&data, &dir, &list[0]).unwrap();
        assert_eq!(std::fs::read(saves.join("slot1").join("a.sav")).unwrap(), b"first");
        // The saves replaced were backed up first.
        let list = list_backups_in(&dir);
        assert_eq!(list.len(), 2);
        assert!(list.iter().any(|b| b.why == "restore"));
        assert_eq!(list_backups_in(&dir).len(), 2);
        prune(&dir, 1);
        assert_eq!(list_backups_in(&dir).len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sizes_in_words() {
        assert_eq!(size_text(3_100_000), "3.1 MB");
        assert_eq!(size_text(820_000), "820 KB");
        assert_eq!(size_text(12), "12 B");
    }
}
