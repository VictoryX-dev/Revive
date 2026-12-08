//! Installing VictoryX for the user and removing it again. The package goes into one folder
//! (by default %LOCALAPPDATA%\Programs\VictoryX, no administrator rights needed), with:
//! - a shortcut on the desktop and one in the Start menu;
//! - an entry in Windows' Apps list whose Uninstall runs `uninstall.exe --uninstall` from
//!   that folder;
//! - `installed-files.txt`, the files the package put there, so an update removes what the
//!   new package no longer has and an uninstall removes only what was installed (a dlss\
//!   folder the user put beside victory.exe stays).
//!
//! The game's own data (settings, saves, shader cache in %LOCALAPPDATA%\VictoryX) is not the
//! program's: kept on update and on uninstall unless the user asks for it to go.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};

use crate::payload::{self, Payload};

pub const UNINSTALLER: &str = "uninstall.exe";
const FILE_LIST: &str = "installed-files.txt";
const LAUNCHER: &str = "victoryx.exe";
const SHORTCUT: &str = "VictoryX.lnk";
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

/// Where and how to install (or what to remove).
#[derive(Clone, Debug)]
pub struct Target {
    pub dir: PathBuf,
    pub desktop: bool,
    pub start_menu: bool,
    /// Shortcuts into this folder instead of the Desktop and the Start menu (for tests).
    pub shortcuts_dir: Option<PathBuf>,
    /// The Apps list entry's key (VictoryX; another for tests).
    pub key: String,
}

impl Target {
    pub fn new(dir: PathBuf) -> Target {
        Target { dir, desktop: true, start_menu: true, shortcuts_dir: None, key: "VictoryX".into() }
    }

    /// For an update: the shortcuts made only where there is one already (one the user deleted
    /// stays deleted).
    pub fn keep_existing_shortcuts(&mut self) {
        if self.shortcuts_dir.is_some() {
            return;
        }
        let has = |f: win::Folder| win::known_folder(f).is_some_and(|d| d.join(SHORTCUT).is_file());
        self.desktop = has(win::Folder::Desktop);
        self.start_menu = has(win::Folder::StartMenu);
    }

    fn shortcut_dirs(&self) -> Vec<PathBuf> {
        if let Some(d) = &self.shortcuts_dir {
            return vec![d.clone()];
        }
        let mut out = Vec::new();
        if self.desktop {
            out.extend(win::known_folder(win::Folder::Desktop));
        }
        if self.start_menu {
            out.extend(win::known_folder(win::Folder::StartMenu));
        }
        out
    }
}

/// How far an install or removal is.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub current: String,
}

/// The game's data folder: settings, saves, the shader cache, logs.
pub fn data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("VictoryX"))
}

/// The folder of an earlier install (from its Apps list entry), else the usual one.
pub fn default_dir(key: &str) -> PathBuf {
    win::installed_location(key)
        .filter(|d| d.join(LAUNCHER).is_file())
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join("VictoryX")))
        .unwrap_or_else(|| PathBuf::from(r"C:\VictoryX"))
}

/// A picked folder as the install folder: itself when it is called VictoryX or holds an
/// install already, else a VictoryX folder in it (picking D:\Games installs to
/// D:\Games\VictoryX, not loose into D:\Games).
pub fn install_dir(picked: &Path) -> PathBuf {
    let named = picked.file_name().is_some_and(|n| n.eq_ignore_ascii_case("VictoryX"));
    if named || picked.join(LAUNCHER).is_file() {
        picked.to_path_buf()
    } else {
        picked.join("VictoryX")
    }
}

/// Whether an install is in `dir` already (then Install updates it).
pub fn installed_in(dir: &Path) -> bool {
    dir.join(LAUNCHER).is_file()
}

/// The version shown for the package `VictoryX-AMD-2026.12.08-r7-382641d`: 2026.12.08-r7.
pub fn version_of(top: &str) -> String {
    let rest = top.strip_prefix("VictoryX-AMD-").or_else(|| top.strip_prefix("VictoryX-")).unwrap_or(top);
    match rest.rsplit_once('-') {
        Some((v, hash)) if hash.len() >= 7 && hash.chars().all(|c| c.is_ascii_hexdigit()) => v.to_owned(),
        _ => rest.to_owned(),
    }
}

/// Refuses while VictoryX or the game runs from `dir`: a running program's file cannot be
/// replaced or removed.
fn not_running(dir: &Path) -> Result<()> {
    for exe in [LAUNCHER, "victory.exe"] {
        let p = dir.join(exe);
        if p.is_file() && std::fs::OpenOptions::new().append(true).open(&p).is_err() {
            bail!("VictoryX is running from {}: close it (and the game), then try again.", dir.display());
        }
    }
    Ok(())
}

/// Waits (up to `limit`) until VictoryX no longer runs from `dir`: an update started by the
/// launcher, which closes itself right after.
pub fn wait_until_closed(dir: &Path, limit: std::time::Duration) {
    let until = std::time::Instant::now() + limit;
    while not_running(dir).is_err() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// Installs the payload's package into `t.dir`, with the uninstaller, the shortcuts and the
/// Apps list entry. `progress` follows the files.
pub fn install(p: &Payload, t: &Target, progress: &Mutex<Progress>) -> Result<()> {
    let (top, files) = payload::entries(p.zip())?;
    let dir = &t.dir;
    std::fs::create_dir_all(dir).with_context(|| format!("cannot make {}", dir.display()))?;
    not_running(dir)?;
    let before: BTreeSet<String> = std::fs::read_to_string(dir.join(FILE_LIST))
        .map(|s| s.lines().map(str::to_owned).collect())
        .unwrap_or_default();
    set(progress, 0, files.len() + 1, "");
    for (i, e) in files.iter().enumerate() {
        set(progress, i, files.len() + 1, &e.path);
        let data = payload::read(p.zip(), e)?;
        let to = dir.join(e.path.replace('/', "\\"));
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&to, data).with_context(|| format!("cannot write {}", to.display()))?;
    }
    // What the earlier package had and this one has not (an older source zip, say).
    let now: BTreeSet<String> = files.iter().map(|e| e.path.clone()).collect();
    for gone in before.difference(&now) {
        let _ = std::fs::remove_file(dir.join(gone.replace('/', "\\")));
    }
    remove_empty_dirs(dir, before.difference(&now));
    std::fs::write(dir.join(FILE_LIST), now.iter().map(|f| format!("{f}\n")).collect::<String>())?;
    set(progress, files.len(), files.len() + 1, "shortcuts");
    std::fs::write(dir.join(UNINSTALLER), p.stub()).context("cannot write the uninstaller")?;
    let launcher = dir.join(LAUNCHER);
    for folder in t.shortcut_dirs() {
        win::shortcut(&folder.join(SHORTCUT), &launcher, dir, "VictoryX: play your Xbox Series games on the PC")?;
    }
    let size_kb = files.iter().map(|e| e.size).sum::<u64>() / 1024;
    win::register(&t.key, dir, &version_of(&top), size_kb)?;
    win::shell_changed();
    set(progress, files.len() + 1, files.len() + 1, "");
    Ok(())
}

/// Removes the install in `t.dir`: its files, the shortcuts and the Apps list entry; with
/// `purge`, the game's data too. Ok: the files still in use (by the running uninstaller), for
/// [`remove_self_later`].
pub fn uninstall(t: &Target, purge: bool) -> Result<Vec<PathBuf>> {
    let dir = &t.dir;
    not_running(dir)?;
    let files: Vec<String> = std::fs::read_to_string(dir.join(FILE_LIST))
        .map(|s| s.lines().map(str::to_owned).collect())
        .unwrap_or_default();
    let mut busy = Vec::new();
    for f in &files {
        let p = dir.join(f.replace('/', "\\"));
        if p.exists() && std::fs::remove_file(&p).is_err() {
            busy.push(p);
        }
    }
    remove_empty_dirs(dir, files.iter());
    let _ = std::fs::remove_file(dir.join(FILE_LIST));
    for folder in t.shortcut_dirs() {
        let _ = std::fs::remove_file(folder.join(SHORTCUT));
    }
    win::unregister(&t.key);
    win::shell_changed();
    if purge && let Some(data) = data_dir() {
        let _ = std::fs::remove_dir_all(data);
    }
    Ok(busy)
}

/// After this process ends: its own file (the uninstaller) and `busy` go, then the folder if
/// that left it empty (a folder with the user's own files stays).
pub fn remove_self_later(dir: &Path, busy: &[PathBuf]) {
    let files: String = std::iter::once(dir.join(UNINSTALLER))
        .chain(busy.iter().cloned())
        .map(|f| format!(" \"{}\"", f.display()))
        .collect();
    let command = format!("ping -n 3 127.0.0.1 >nul & del /f /q{files} & rmdir \"{}\"", dir.display());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("cmd")
            .arg("/C")
            .raw_arg(command)
            .current_dir(std::env::temp_dir())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// Starts the installed launcher (on its own: the installer closes).
pub fn start(dir: &Path) -> Result<()> {
    std::process::Command::new(dir.join(LAUNCHER)).current_dir(dir).spawn()?;
    Ok(())
}

fn set(progress: &Mutex<Progress>, done: usize, total: usize, current: &str) {
    let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
    *p = Progress { done, total, current: current.to_owned() };
}

/// The folders of `files` under `dir`, deepest first, removed when empty.
fn remove_empty_dirs<'a>(dir: &Path, files: impl Iterator<Item = &'a String>) {
    let mut dirs: BTreeSet<PathBuf> = BTreeSet::new();
    for f in files {
        let mut at = Path::new(f.as_str()).parent();
        while let Some(d) = at.filter(|d| !d.as_os_str().is_empty()) {
            dirs.insert(d.to_path_buf());
            at = d.parent();
        }
    }
    let mut dirs: Vec<PathBuf> = dirs.into_iter().collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let _ = std::fs::remove_dir(dir.join(d));
    }
}

/// Windows: shortcuts, known folders, the Apps list entry.
#[cfg(windows)]
mod win {
    use std::path::{Path, PathBuf};

    use anyhow::{Context, Result};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile,
    };
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_SZ,
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW,
    };
    use windows::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
        SHChangeNotify, SHGetKnownFolderPath, ShellLink,
    };
    use windows::core::{Interface, PCWSTR};

    use super::UNINSTALL_KEY;

    pub enum Folder {
        Desktop,
        StartMenu,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn wide_path(p: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        p.as_os_str().encode_wide().chain([0]).collect()
    }

    /// The user's Desktop (wherever it is, OneDrive's included) or Start menu programs folder.
    pub fn known_folder(f: Folder) -> Option<PathBuf> {
        let id = match f {
            Folder::Desktop => FOLDERID_Desktop,
            Folder::StartMenu => FOLDERID_Programs,
        };
        // SAFETY: a known folder id; the string is ours to free.
        unsafe {
            let p = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s.map(PathBuf::from)
        }
    }

    /// A shortcut at `at` to `target`, started in `dir`, with the target's own icon.
    pub fn shortcut(at: &Path, target: &Path, dir: &Path, description: &str) -> Result<()> {
        // SAFETY: COM on this thread (a second call is harmless); the strings live past the calls.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).context("no shell link object")?;
            let (t, d, desc) = (wide_path(target), wide_path(dir), wide(description));
            link.SetPath(PCWSTR(t.as_ptr()))?;
            link.SetWorkingDirectory(PCWSTR(d.as_ptr()))?;
            link.SetIconLocation(PCWSTR(t.as_ptr()), 0)?;
            link.SetDescription(PCWSTR(desc.as_ptr()))?;
            let file: IPersistFile = link.cast()?;
            let a = wide_path(at);
            file.Save(PCWSTR(a.as_ptr()), true)
                .with_context(|| format!("cannot save the shortcut {}", at.display()))?;
        }
        Ok(())
    }

    fn key_path(key: &str) -> Vec<u16> {
        wide(&format!(r"{UNINSTALL_KEY}\{key}"))
    }

    /// The Apps list entry: name, version, icon, folder, size and the uninstaller.
    pub fn register(key: &str, dir: &Path, version: &str, size_kb: u64) -> Result<()> {
        let mut h = HKEY::default();
        // SAFETY: a key path we made; `h` receives the opened key, closed below.
        let opened = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key_path(key).as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut h,
                None,
            )
        };
        if opened != ERROR_SUCCESS {
            anyhow::bail!("cannot write the Apps list entry ({opened:?})");
        }
        let dir_s = dir.display().to_string();
        let texts = [
            ("DisplayName", "VictoryX".to_owned()),
            ("DisplayVersion", version.to_owned()),
            ("Publisher", "VictoryX".to_owned()),
            ("DisplayIcon", format!(r"{dir_s}\victoryx.exe,0")),
            ("InstallLocation", dir_s.clone()),
            ("UninstallString", format!("\"{dir_s}\\{}\" --uninstall", super::UNINSTALLER)),
            ("URLInfoAbout", "https://github.com/VictoryX-dev/VictoryX".to_owned()),
        ];
        let set = |name: &str, kind: REG_VALUE_TYPE, data: &[u8]| {
            let n = wide(name);
            // SAFETY: an open key, a terminated name, the value's bytes.
            unsafe { RegSetValueExW(h, PCWSTR(n.as_ptr()), None, kind, Some(data)) }
        };
        let mut failed = None;
        for (name, value) in texts {
            let bytes: Vec<u8> = wide(&value).iter().flat_map(|c| c.to_le_bytes()).collect();
            let r = set(name, REG_SZ, &bytes);
            if r != ERROR_SUCCESS {
                failed = Some(r);
            }
        }
        for (name, value) in [("NoModify", 1u32), ("NoRepair", 1), ("EstimatedSize", size_kb.min(u32::MAX as u64) as u32)] {
            let r = set(name, REG_DWORD, &value.to_le_bytes());
            if r != ERROR_SUCCESS {
                failed = Some(r);
            }
        }
        // SAFETY: the key opened above.
        unsafe {
            let _ = RegCloseKey(h);
        }
        match failed {
            Some(r) => anyhow::bail!("cannot write the Apps list entry's values ({r:?})"),
            None => Ok(()),
        }
    }

    pub fn unregister(key: &str) {
        // SAFETY: a key path we made.
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key_path(key).as_ptr()));
        }
    }

    /// The folder an earlier install registered.
    pub fn installed_location(key: &str) -> Option<PathBuf> {
        let name = wide("InstallLocation");
        let mut buf = vec![0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: a terminated key path and name; room for `bytes`.
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key_path(key).as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if r != ERROR_SUCCESS {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len]))).filter(|p| !p.as_os_str().is_empty())
    }

    /// Tells Explorer that icons changed (the new shortcuts show their icon at once).
    pub fn shell_changed() {
        // SAFETY: no items passed.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
}

#[cfg(not(windows))]
mod win {
    use std::path::{Path, PathBuf};

    pub enum Folder {
        Desktop,
        StartMenu,
    }
    pub fn known_folder(_: Folder) -> Option<PathBuf> {
        None
    }
    pub fn shortcut(_: &Path, _: &Path, _: &Path, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn register(_: &str, _: &Path, _: &str, _: u64) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn unregister(_: &str) {}
    pub fn installed_location(_: &str) -> Option<PathBuf> {
        None
    }
    pub fn shell_changed() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payload::tests::sample_zip;

    #[test]
    fn versions_are_read_from_the_package_name() {
        assert_eq!(version_of("VictoryX-AMD-2026.12.08-r7-382641d"), "2026.12.08-r7");
        assert_eq!(version_of("VictoryX-AMD-1.0"), "1.0");
    }

    #[test]
    fn a_picked_folder_gets_a_victoryx_folder_unless_it_is_one() {
        assert_eq!(install_dir(Path::new(r"D:\Games")), Path::new(r"D:\Games\VictoryX"));
        assert_eq!(install_dir(Path::new(r"D:\Games\VictoryX")), Path::new(r"D:\Games\VictoryX"));
    }

    /// Install, update to a package without one file, uninstall: the files, the list, the
    /// uninstaller and the user's own file, in a scratch folder (shortcuts there too, and a
    /// test key in the Apps list).
    #[test]
    fn install_update_and_uninstall_in_a_scratch_folder() {
        let root = std::env::temp_dir().join(format!("vx-setup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut t = Target::new(root.join("VictoryX"));
        t.shortcuts_dir = Some(root.join("links"));
        t.key = format!("VictoryX-test-{}", std::process::id());
        std::fs::create_dir_all(root.join("links")).unwrap();
        let progress = Mutex::new(Progress::default());

        let first = payload::find(payload::append(
            b"MZ stub",
            &sample_zip("VictoryX-AMD-1.0-abc1234", &[("victoryx.exe", b"launcher"), ("old/gone.txt", b"old")]),
        ))
        .unwrap();
        install(&first, &t, &progress).unwrap();
        assert_eq!(std::fs::read(t.dir.join("victoryx.exe")).unwrap(), b"launcher");
        assert_eq!(std::fs::read(t.dir.join(UNINSTALLER)).unwrap(), b"MZ stub");
        assert!(root.join("links").join(SHORTCUT).is_file());
        assert_eq!(win::installed_location(&t.key).as_deref(), Some(t.dir.as_path()));
        std::fs::create_dir_all(t.dir.join("dlss")).unwrap();
        std::fs::write(t.dir.join("dlss").join("mine.dll"), b"user's").unwrap();

        let second = payload::find(payload::append(
            b"MZ stub 2",
            &sample_zip("VictoryX-AMD-1.1-def5678", &[("victoryx.exe", b"launcher 2"), ("new.txt", b"new")]),
        ))
        .unwrap();
        install(&second, &t, &progress).unwrap();
        assert_eq!(std::fs::read(t.dir.join("victoryx.exe")).unwrap(), b"launcher 2");
        assert!(!t.dir.join("old").exists(), "the earlier package's file and folder are gone");

        assert!(uninstall(&t, false).unwrap().is_empty());
        assert!(!t.dir.join("victoryx.exe").exists() && !t.dir.join("new.txt").exists());
        assert!(t.dir.join("dlss").join("mine.dll").is_file(), "the user's own file stays");
        assert!(!root.join("links").join(SHORTCUT).exists());
        assert!(win::installed_location(&t.key).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
