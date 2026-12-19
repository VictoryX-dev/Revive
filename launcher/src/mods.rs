//! The native mods the runtime loads at its start (`runtime/apps/victory/src/mods.rs`): every
//! `.dll` and `.asi` file in `<package>\..\mods`, `<package>\mods` and `%LOCALAPPDATA%\VictoryX\mods`,
//! the first of a name winning. Turning one off renames it to `<name>.off` (the runtime loads only
//! those two extensions); turning it on renames it back. Mods added here go into the last folder,
//! which belongs to the user and is kept through updates.

use std::path::{Path, PathBuf};

/// The suffix of a mod turned off.
const OFF: &str = ".off";

#[derive(Clone, Debug, PartialEq)]
pub struct ModFile {
    /// Where it is now (with `.off` when off).
    pub path: PathBuf,
    /// Its name as the runtime sees it when on (`my_mod.asi`).
    pub name: String,
    pub on: bool,
    pub size: u64,
}

/// The user's own mods folder, kept through updates: `%LOCALAPPDATA%\VictoryX\mods`.
pub fn user_folder() -> PathBuf {
    crate::settings::app_dir().join("mods")
}

/// The folders the runtime reads, in its order, for the runtime at `runtime_exe`.
pub fn folders(runtime_exe: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(bin) = runtime_exe.and_then(Path::parent) {
        if let Some(root) = bin.parent() {
            out.push(root.join("mods"));
        }
        out.push(bin.join("mods"));
    }
    out.push(user_folder());
    out
}

/// Whether a file name is one the runtime loads (`.dll`, `.asi`).
pub fn is_mod_name(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.ends_with(".dll") || l.ends_with(".asi")
}

/// The mods in `folders`, on and off, the first of a name winning (as the runtime loads them).
pub fn list(folders: &[PathBuf]) -> Vec<ModFile> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for dir in folders {
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        let mut found: Vec<ModFile> = rd
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                if !path.is_file() {
                    return None;
                }
                let file = path.file_name()?.to_str()?.to_owned();
                let (name, on) = match file.strip_suffix(OFF) {
                    Some(n) => (n.to_owned(), false),
                    None => (file.clone(), true),
                };
                is_mod_name(&name).then(|| ModFile {
                    size: e.metadata().map_or(0, |m| m.len()),
                    path,
                    name,
                    on,
                })
            })
            .collect();
        found.sort_by_key(|m| m.name.to_ascii_lowercase());
        for m in found {
            if seen.insert(m.name.to_ascii_lowercase()) {
                out.push(m);
            }
        }
    }
    out
}

/// Turns a mod on or off (renames it). Ok: where it is now.
pub fn set_on(m: &ModFile, on: bool) -> Result<PathBuf, String> {
    if m.on == on {
        return Ok(m.path.clone());
    }
    let dir = m.path.parent().unwrap_or(Path::new("."));
    let to = if on {
        dir.join(&m.name)
    } else {
        dir.join(format!("{}{OFF}", m.name))
    };
    if to.exists() {
        return Err(format!("{} is already there", to.display()));
    }
    std::fs::rename(&m.path, &to).map_err(|e| format!("could not rename {}: {e}", m.path.display()))?;
    Ok(to)
}

/// Copies a `.dll` or `.asi` into the user's mods folder (replacing one of the same name). Ok:
/// where it went.
pub fn add(file: &Path) -> Result<PathBuf, String> {
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("{} has no file name", file.display()))?;
    if !is_mod_name(name) {
        return Err(format!("{name} is not a mod: the game loads .dll and .asi files"));
    }
    let dir = user_folder();
    std::fs::create_dir_all(&dir).map_err(|e| format!("could not make {}: {e}", dir.display()))?;
    let to = dir.join(name);
    std::fs::copy(file, &to).map_err(|e| format!("could not copy {name}: {e}"))?;
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mods_turn_off_and_on_and_the_first_name_wins() {
        let d = std::env::temp_dir().join(format!("vx-mods-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (a, b) = (d.join("a"), d.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("One.asi"), b"1").unwrap();
        std::fs::write(a.join("readme.txt"), b"x").unwrap();
        std::fs::write(b.join("one.asi"), b"22").unwrap();
        std::fs::write(b.join("two.dll.off"), b"333").unwrap();
        let l = list(&[a.clone(), b.clone()]);
        assert_eq!(l.len(), 2, "{l:?}");
        assert_eq!((l[0].name.as_str(), l[0].on, l[0].size), ("One.asi", true, 1));
        assert_eq!((l[1].name.as_str(), l[1].on), ("two.dll", false));
        let p = set_on(&l[1], true).unwrap();
        assert_eq!(p, b.join("two.dll"));
        let l = list(&[b.clone()]);
        let off = set_on(&l[0], false).unwrap();
        assert_eq!(off, b.join("one.asi.off"));
        assert!(is_mod_name("X.DLL") && !is_mod_name("x.ini"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_folders_are_the_runtimes() {
        let f = folders(Some(Path::new(r"C:\ReVIve\bin\revive-runtime.exe")));
        assert_eq!(f[0], Path::new(r"C:\ReVIve\mods"));
        assert_eq!(f[1], Path::new(r"C:\ReVIve\bin\mods"));
        assert_eq!(f[2], user_folder());
        assert_eq!(folders(None), vec![user_folder()]);
    }

    #[test]
    fn set_on_is_a_noop_when_already_there_and_refuses_to_overwrite() {
        let d = std::env::temp_dir().join(format!("vx-mods-edges-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("mod.asi");
        std::fs::write(&path, b"body").unwrap();
        let on = ModFile {
            path: path.clone(),
            name: "mod.asi".into(),
            on: true,
            size: 4,
        };
        assert_eq!(set_on(&on, true), Ok(path.clone()));
        assert_eq!(std::fs::read(&path).unwrap(), b"body");
        let off_path = d.join("mod.asi.off");
        std::fs::write(&off_path, b"old").unwrap();
        let err = set_on(&on, false).unwrap_err();
        assert!(err.contains("is already there"), "{err}");
        assert!(path.is_file() && off_path.is_file());
        let _ = std::fs::remove_dir_all(&d);
    }
}
