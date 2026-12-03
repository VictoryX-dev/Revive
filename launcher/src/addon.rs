//! Optional external add-on: AMD-NR (an OptiScaler fork,
//! github.com/3zwr1/AMD-NR---OptiScaler). It is not native: it is injected
//! as a proxy DLL and is experimental. It is off by default.
//!
//! The user extracts AMD-NR into a folder themselves. The launcher never
//! downloads it, and none of its files are part of this repository. At launch
//! an isolated run folder (`%LOCALAPPDATA%\VictoryX\addon-run`) is assembled:
//! a copy of `victory.exe` (refreshed when the source's hash changes), the
//! runtime's `D3D12` folder beside it (Microsoft's D3D12 runtime, which the
//! exe looks for beside itself) and the add-on's files, with `OptiScaler.dll`
//! renamed to the chosen proxy name.
//! The runtime's own target folder is never touched.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const ADDON_NAME: &str = "AMD-NR (OptiScaler fork, github.com/3zwr1/AMD-NR---OptiScaler)";
pub const OPTISCALER_DLL: &str = "OptiScaler.dll";
/// Names OptiScaler can be loaded as, first = default.
pub const PROXY_NAMES: [&str; 6] = [
    "dxgi.dll",
    "winmm.dll",
    "version.dll",
    "dbghelp.dll",
    "winhttp.dll",
    "wininet.dll",
];
const MANIFEST: &str = ".victoryx-addon.json";

pub fn run_dir() -> PathBuf {
    crate::settings::app_dir().join("addon-run")
}

/// The proxy names that can load from the exe's folder: a name listed under
/// KnownDLLs is always mapped from System32 and would never load from there.
pub fn available_proxies(known_dlls: &[String]) -> Vec<&'static str> {
    PROXY_NAMES
        .iter()
        .copied()
        .filter(|p| !known_dlls.iter().any(|k| k.trim().eq_ignore_ascii_case(p)))
        .collect()
}

/// `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\KnownDLLs` (the DLL names it lists).
#[cfg(windows)]
pub fn known_dlls() -> Vec<String> {
    use windows::Win32::System::Registry::*;
    use windows::core::{PWSTR, w};
    let mut out = Vec::new();
    // SAFETY: a read-only key opened, enumerated into sized buffers and closed.
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!(r"SYSTEM\CurrentControlSet\Control\Session Manager\KnownDLLs"),
            None,
            KEY_READ,
            &mut key,
        )
        .is_err()
        {
            return out;
        }
        for i in 0.. {
            let mut name = [0u16; 256];
            let mut name_len = name.len() as u32;
            let mut data = [0u8; 1024];
            let mut data_len = data.len() as u32;
            let mut kind = 0u32;
            let r = RegEnumValueW(
                key,
                i,
                Some(PWSTR(name.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut kind),
                Some(data.as_mut_ptr()),
                Some(&mut data_len),
            );
            if r.is_err() {
                break;
            }
            if kind == REG_SZ.0 || kind == REG_EXPAND_SZ.0 {
                let words: Vec<u16> = data[..data_len as usize]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .collect();
                let s = String::from_utf16_lossy(&words)
                    .trim_end_matches('\0')
                    .trim()
                    .to_owned();
                if !s.is_empty() {
                    out.push(s);
                }
            }
        }
        let _ = RegCloseKey(key);
    }
    out
}

#[cfg(not(windows))]
pub fn known_dlls() -> Vec<String> {
    Vec::new()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderCheck {
    pub has_optiscaler: bool,
    /// Every file found, relative to the folder.
    pub files: Vec<String>,
    pub error: Option<String>,
}

impl FolderCheck {
    pub fn ok(&self) -> bool {
        self.has_optiscaler && self.error.is_none()
    }
    pub fn text(&self) -> String {
        if let Some(e) = &self.error {
            e.clone()
        } else if self.has_optiscaler {
            format!("{OPTISCALER_DLL} found, {} files in all", self.files.len())
        } else {
            format!("no {OPTISCALER_DLL} in this folder ({} files)", self.files.len())
        }
    }
}

fn files_under(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir)? {
            let p = e?.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p.strip_prefix(root).unwrap_or(&p).to_path_buf());
            }
        }
    }
    out.sort();
    Ok(out)
}

pub fn check_folder(dir: Option<&Path>) -> FolderCheck {
    let Some(dir) = dir else {
        return FolderCheck {
            error: Some("not set: point it at the folder you extracted AMD-NR into".into()),
            ..Default::default()
        };
    };
    if !dir.is_dir() {
        return FolderCheck {
            error: Some(format!("{} is not a folder", dir.display())),
            ..Default::default()
        };
    }
    match files_under(dir) {
        Ok(files) => FolderCheck {
            has_optiscaler: files.iter().any(|f| f.as_os_str().eq_ignore_ascii_case(OPTISCALER_DLL)),
            files: files.iter().map(|f| f.display().to_string()).collect(),
            error: None,
        },
        Err(e) => FolderCheck {
            error: Some(format!("reading {}: {e}", dir.display())),
            ..Default::default()
        },
    }
}

/// The folder beside `victory.exe` that holds Microsoft's D3D12 Agility SDK runtime
/// (`D3D12Core.dll`, scripts/package.ps1). The runtime looks for it beside the exe it runs
/// as (runtime/apps/victory/src/agility.rs) and falls back to Windows' own D3D12 without it:
/// the copy of `victory.exe` in the run folder needs the same folder beside it, or the game
/// runs on another D3D12 runtime than the pre-build did (on Windows 10, one that refuses
/// every pipeline).
const AGILITY_DIR: &str = "D3D12";

/// What the last assembly put into the run folder (so that a later one removes it first).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Manifest {
    runtime_hash: String,
    addon_files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assembled {
    pub exe: PathBuf,
    pub runtime_copied: bool,
    pub addon_files: Vec<String>,
}

/// Builds `run` from the runtime exe and the add-on folder: `victory.exe` is
/// copied when its hash changed, the runtime's D3D12 folder ([`AGILITY_DIR`])
/// is copied beside it and kept the same as the runtime's, the add-on's files
/// are copied with `OptiScaler.dll` renamed to `proxy`. Nothing is written
/// outside `run`.
pub fn assemble(runtime_exe: &Path, addon: &Path, proxy: &str, run: &Path) -> anyhow::Result<Assembled> {
    anyhow::ensure!(
        PROXY_NAMES.iter().any(|p| p.eq_ignore_ascii_case(proxy)),
        "{proxy} is not a supported proxy name"
    );
    let runtime_dir = runtime_exe.parent().unwrap_or(Path::new("."));
    anyhow::ensure!(
        !same_dir(runtime_dir, run) && !same_dir(addon, run),
        "the add-on run folder must be separate from the runtime and add-on folders"
    );
    let check = check_folder(Some(addon));
    anyhow::ensure!(check.ok(), "add-on folder: {}", check.text());
    std::fs::create_dir_all(run)?;
    let manifest_path = run.join(MANIFEST);
    let old: Manifest = std::fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();

    // The add-on's files from last time go first (a new proxy name must not leave the old one).
    for f in &old.addon_files {
        let _ = std::fs::remove_file(run.join(f));
    }

    let hash =
        crate::prebuild::file_hash(runtime_exe).ok_or_else(|| anyhow::anyhow!("reading {}", runtime_exe.display()))?;
    let exe = run.join("victory.exe");
    let runtime_copied = hash != old.runtime_hash || !exe.is_file();
    if runtime_copied {
        std::fs::copy(runtime_exe, &exe)?;
        // DLLs that sit beside the runtime (none today) go along, never under the proxy's name.
        if let Ok(rd) = std::fs::read_dir(runtime_dir) {
            for e in rd.flatten() {
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if p.is_file()
                    && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dll"))
                    && !name.eq_ignore_ascii_case(proxy)
                {
                    std::fs::copy(&p, run.join(&name))?;
                }
            }
        }
    }
    // Every time, not only with a new exe: a run folder made before this folder was copied
    // has the exe and no folder.
    mirror_agility(runtime_dir, run)?;

    let mut copied = Vec::new();
    for rel in files_under(addon)? {
        let target_rel = if rel.as_os_str().eq_ignore_ascii_case(OPTISCALER_DLL) {
            PathBuf::from(proxy)
        } else {
            rel.clone()
        };
        if target_rel.as_os_str().eq_ignore_ascii_case("victory.exe") {
            continue;
        }
        // The D3D12 folder beside the exe is the runtime's ([`AGILITY_DIR`]), never the add-on's.
        if target_rel
            .components()
            .next()
            .is_some_and(|c| c.as_os_str().eq_ignore_ascii_case(AGILITY_DIR))
        {
            continue;
        }
        let dst = run.join(&target_rel);
        if let Some(d) = dst.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::copy(addon.join(&rel), &dst)?;
        copied.push(target_rel.display().to_string());
    }
    let m = Manifest {
        runtime_hash: hash,
        addon_files: copied.clone(),
    };
    std::fs::write(&manifest_path, serde_json::to_string_pretty(&m)?)?;
    Ok(Assembled {
        exe,
        runtime_copied,
        addon_files: copied,
    })
}

/// Makes `run`'s [`AGILITY_DIR`] the same as the runtime's: what the runtime has there is
/// copied when missing or different, anything else there goes (an earlier runtime's files),
/// and with no such folder beside the runtime none stays beside the copy.
fn mirror_agility(runtime_dir: &Path, run: &Path) -> anyhow::Result<()> {
    let (from, to) = (runtime_dir.join(AGILITY_DIR), run.join(AGILITY_DIR));
    let want = if from.is_dir() { files_under(&from)? } else { Vec::new() };
    if want.is_empty() {
        let _ = std::fs::remove_dir_all(&to);
        return Ok(());
    }
    if to.is_dir() {
        for have in files_under(&to)? {
            if !want
                .iter()
                .any(|w| w.as_os_str().eq_ignore_ascii_case(have.as_os_str()))
            {
                let _ = std::fs::remove_file(to.join(&have));
            }
        }
    }
    let hash = crate::prebuild::file_hash;
    for rel in &want {
        let (src, dst) = (from.join(rel), to.join(rel));
        if dst.is_file() && matches!((hash(&src), hash(&dst)), (Some(a), Some(b)) if a == b) {
            continue;
        }
        if let Some(d) = dst.parent() {
            std::fs::create_dir_all(d).map_err(|e| anyhow::anyhow!("making the folder {}: {e}", d.display()))?;
        }
        // (A copy keeps a read-only mark, and a marked file is not written over.)
        let _ = std::fs::remove_file(&dst);
        std::fs::copy(&src, &dst)
            .map_err(|e| anyhow::anyhow!("copying {} to {}: {e}", src.display(), dst.display()))?;
    }
    Ok(())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Removes the run folder (only a folder named `addon-run`).
pub fn clean(run: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        run.file_name().is_some_and(|n| n == "addon-run"),
        "refusing to remove {}",
        run.display()
    );
    if run.exists() {
        std::fs::remove_dir_all(run)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("victoryx-addon-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn known_dlls_filter_proxy_names() {
        let known = vec![
            "kernel32.dll".to_owned(),
            "WININET.dll".to_owned(),
            " version.dll".to_owned(),
        ];
        assert_eq!(
            available_proxies(&known),
            vec!["dxgi.dll", "winmm.dll", "dbghelp.dll", "winhttp.dll"]
        );
        assert_eq!(available_proxies(&[]).len(), PROXY_NAMES.len());
    }

    #[cfg(windows)]
    #[test]
    fn known_dlls_are_read_from_the_registry() {
        let known = known_dlls();
        assert!(
            known.iter().any(|k| k.eq_ignore_ascii_case("kernel32.dll")),
            "{known:?}"
        );
        // dxgi.dll is not a KnownDLL, so the default proxy is offered.
        assert!(available_proxies(&known).contains(&"dxgi.dll"));
    }

    #[test]
    fn folder_check_needs_optiscaler() {
        let d = tmp("check");
        std::fs::write(d.join("OptiScaler.ini"), "x").unwrap();
        let c = check_folder(Some(&d));
        assert!(!c.ok());
        std::fs::write(d.join("OptiScaler.dll"), "x").unwrap();
        std::fs::create_dir_all(d.join("D3D12_Optiscaler")).unwrap();
        std::fs::write(d.join("D3D12_Optiscaler").join("a.dll"), "x").unwrap();
        let c = check_folder(Some(&d));
        assert!(c.ok());
        assert_eq!(c.files.len(), 3);
        assert!(!check_folder(None).ok());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn assembly_renames_proxy_refreshes_runtime_and_cleans() {
        let root = tmp("assemble");
        let rt_dir = root.join("rt").join("target").join("release");
        std::fs::create_dir_all(&rt_dir).unwrap();
        let rt = rt_dir.join("victory.exe");
        std::fs::write(&rt, "runtime v1").unwrap();
        let addon = root.join("amdnr");
        std::fs::create_dir_all(addon.join("sub")).unwrap();
        std::fs::write(addon.join("OptiScaler.dll"), "opti").unwrap();
        std::fs::write(addon.join("OptiScaler.ini"), "ini").unwrap();
        std::fs::write(addon.join("sub").join("x.dll"), "x").unwrap();
        let run = root.join("addon-run");

        let a = assemble(&rt, &addon, "dxgi.dll", &run).unwrap();
        assert!(a.runtime_copied);
        assert_eq!(std::fs::read_to_string(run.join("victory.exe")).unwrap(), "runtime v1");
        assert_eq!(std::fs::read_to_string(run.join("dxgi.dll")).unwrap(), "opti");
        assert!(!run.join("OptiScaler.dll").exists());
        assert!(run.join("OptiScaler.ini").is_file() && run.join("sub").join("x.dll").is_file());
        // The runtime's own folder is untouched.
        assert_eq!(std::fs::read_dir(&rt_dir).unwrap().count(), 1);

        // Same runtime: not copied again. New proxy name: the old one goes.
        let a = assemble(&rt, &addon, "winmm.dll", &run).unwrap();
        assert!(!a.runtime_copied);
        assert!(!run.join("dxgi.dll").exists());
        assert_eq!(std::fs::read_to_string(run.join("winmm.dll")).unwrap(), "opti");

        // A new runtime build is copied in.
        std::fs::write(&rt, "runtime v2").unwrap();
        let a = assemble(&rt, &addon, "winmm.dll", &run).unwrap();
        assert!(a.runtime_copied);
        assert_eq!(std::fs::read_to_string(run.join("victory.exe")).unwrap(), "runtime v2");

        // Refusals: unknown proxy name, run folder = runtime folder, no OptiScaler.dll.
        assert!(assemble(&rt, &addon, "d3d12.dll", &run).is_err());
        assert!(assemble(&rt, &addon, "dxgi.dll", &rt_dir).is_err());
        std::fs::remove_file(addon.join("OptiScaler.dll")).unwrap();
        assert!(assemble(&rt, &addon, "dxgi.dll", &run).is_err());

        assert!(clean(&root).is_err());
        clean(&run).unwrap();
        assert!(!run.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The runtime's D3D12 folder (Microsoft's D3D12 runtime) is kept beside the copied exe,
    /// the same as beside the runtime: copied into a run folder made without it, following
    /// a changed file, cleared of what is not the runtime's, gone with it.
    #[test]
    fn the_runtimes_d3d12_folder_goes_beside_the_copied_exe() {
        let root = tmp("agility");
        let rt_dir = root.join("rt");
        std::fs::create_dir_all(&rt_dir).unwrap();
        let rt = rt_dir.join("victory.exe");
        std::fs::write(&rt, "runtime").unwrap();
        let addon = root.join("amdnr");
        std::fs::create_dir_all(addon.join(AGILITY_DIR)).unwrap();
        std::fs::write(addon.join("OptiScaler.dll"), "opti").unwrap();
        // The add-on's own file of that name never takes the runtime's place.
        std::fs::write(addon.join(AGILITY_DIR).join("D3D12Core.dll"), "the add-on's").unwrap();
        let run = root.join("addon-run");
        let core = Path::new(AGILITY_DIR).join("D3D12Core.dll");

        // The runtime has no D3D12 folder: none beside the copy either.
        let a = assemble(&rt, &addon, "dxgi.dll", &run).unwrap();
        assert!(!run.join(AGILITY_DIR).exists());
        assert!(!a.addon_files.iter().any(|f| f.contains("D3D12Core")));

        // The folder appears beside the same exe: copied, though the exe is not copied again.
        std::fs::create_dir_all(rt_dir.join(AGILITY_DIR)).unwrap();
        std::fs::write(rt_dir.join(&core), "core 620").unwrap();
        std::fs::write(rt_dir.join(AGILITY_DIR).join("LICENSE.txt"), "license").unwrap();
        let a = assemble(&rt, &addon, "dxgi.dll", &run).unwrap();
        assert!(!a.runtime_copied);
        assert_eq!(std::fs::read_to_string(run.join(&core)).unwrap(), "core 620");
        assert!(run.join(AGILITY_DIR).join("LICENSE.txt").is_file());

        // Another D3D12Core.dll beside the runtime: the copy follows. What is not the
        // runtime's goes.
        std::fs::write(rt_dir.join(&core), "core 621").unwrap();
        std::fs::remove_file(rt_dir.join(AGILITY_DIR).join("LICENSE.txt")).unwrap();
        std::fs::write(run.join(AGILITY_DIR).join("stale.dll"), "old").unwrap();
        assemble(&rt, &addon, "dxgi.dll", &run).unwrap();
        assert_eq!(std::fs::read_to_string(run.join(&core)).unwrap(), "core 621");
        assert!(!run.join(AGILITY_DIR).join("LICENSE.txt").exists());
        assert!(!run.join(AGILITY_DIR).join("stale.dll").exists());

        // The runtime's folder goes: so does the copy's.
        std::fs::remove_dir_all(rt_dir.join(AGILITY_DIR)).unwrap();
        assemble(&rt, &addon, "dxgi.dll", &run).unwrap();
        assert!(!run.join(AGILITY_DIR).exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
