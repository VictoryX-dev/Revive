//! The runtime's data folder (`VICTORYX_DATA_DIR`) and earlier installs elsewhere on
//! the PC: where the game's saves, settings and the menu's start options are
//! kept, and the earlier installs the user may already have.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// The title's id: its folder under the data folder (`<data>\7952987A`).
pub const TITLE_ID: &str = "7952987A";

/// `<data>\7952987A`.
pub fn title_dir(data: &Path) -> PathBuf {
    data.join(TITLE_ID)
}

/// The menu's own file beside it: its look and the start options.
pub fn menu_style_ini(data: &Path) -> PathBuf {
    title_dir(data).join("menu_style.ini")
}

/// Whether the data folder holds saves of the game.
pub fn has_saves(data: &Path) -> bool {
    std::fs::read_dir(title_dir(data).join("saves")).is_ok_and(|mut d| d.next().is_some())
}

/// The cache folders the first start fills: the shader translations and the
/// compiled pipelines. The others (`dstorage`, `images`) are not shaders.
pub const COMPILED: [&str; 2] = ["shaders", "pipelines"];

/// The mark of a cache folder set aside to be deleted (`pipelines.removing-<ms>`).
const REMOVING: &str = ".removing-";

/// Empties the cache's shaders and pipelines, so the next start compiles every
/// pipeline again. Each folder is renamed at once (the next start no longer sees
/// it) and deleted on a thread; a folder the game still holds open fails the
/// rename, and nothing of it is lost.
pub fn clear_compiled(cache: &Path) -> Result<usize, String> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let mut moved = 0;
    for name in COMPILED {
        let dir = cache.join(name);
        if !dir.exists() {
            continue;
        }
        std::fs::rename(&dir, cache.join(format!("{name}{REMOVING}{stamp}")))
            .map_err(|e| format!("could not remove {}: {e} (is the game still running?)", dir.display()))?;
        moved += 1;
    }
    remove_set_aside(cache);
    Ok(moved)
}

/// Deletes, on a thread, the folders a clear set aside (also those an earlier
/// launcher left when it was closed before they were gone).
pub fn remove_set_aside(cache: &Path) {
    let Ok(rd) = std::fs::read_dir(cache) else { return };
    let old: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.contains(REMOVING))
        })
        .collect();
    if !old.is_empty() {
        std::thread::spawn(move || {
            for p in old {
                let _ = std::fs::remove_dir_all(p);
            }
        });
    }
}

/// Whether the runtime's cache holds pipelines (from an earlier start, or imported).
pub fn cache_filled(cache: &Path) -> bool {
    std::fs::read_dir(cache.join("pipelines")).is_ok_and(|mut d| d.next().is_some())
}

/// What the cache holds: the files of its compiled pipelines and shader translations, and the
/// size of the whole folder (the Warm-up page's figures).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub pipeline_files: u64,
    pub shader_files: u64,
    pub bytes: u64,
}

/// Counts the cache (walks every file: call it off the UI thread for a large cache).
pub fn cache_stats(cache: &Path) -> CacheStats {
    fn walk(dir: &Path, files: &mut u64, bytes: &mut u64) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => walk(&e.path(), files, bytes),
                Ok(_) => {
                    *files += 1;
                    *bytes += e.metadata().map_or(0, |m| m.len());
                }
                Err(_) => {}
            }
        }
    }
    let mut s = CacheStats::default();
    let (mut total_files, mut total_bytes) = (0, 0);
    walk(cache, &mut total_files, &mut total_bytes);
    s.bytes = total_bytes;
    let mut b = 0;
    walk(&cache.join("pipelines"), &mut s.pipeline_files, &mut b);
    walk(&cache.join("shaders"), &mut s.shader_files, &mut b);
    s
}

/// `key = value` lines of an ini without sections (`;` and `#` start a
/// comment), as the runtime reads `menu_style.ini`: keys and values trimmed,
/// empty values left out.
pub fn read_kv(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let t = l.split([';', '#']).next()?.trim();
            let (k, v) = t.split_once('=')?;
            Some((k.trim().to_owned(), v.trim().to_owned()))
        })
        .filter(|(k, v)| !k.is_empty() && !v.is_empty() && !k.starts_with('['))
        .collect()
}

/// The start options the game menu keeps (`menu_style.ini`), empty without the file.
pub fn start_options(data: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(menu_style_ini(data))
        .map(|t| read_kv(&t))
        .unwrap_or_default()
}

/// How an earlier install's package is named and laid out: its zip unpacks to
/// `<prefix>…\<folder>\bin\<exe>`, with `data\` beside `bin\`.
const INSTALL_PREFIX: &str = "larp-";
const INSTALL_FOLDER: &str = "Larp";
const INSTALL_EXE: &str = "larp.exe";

/// Earlier installs unpacked in the user's Downloads (`INSTALL_PREFIX*`), their `INSTALL_FOLDER`
/// folder (or the folder itself), newest name first.
pub fn suggested_install_folders() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("USERPROFILE") else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(PathBuf::from(home).join("Downloads")) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.to_ascii_lowercase().starts_with(INSTALL_PREFIX))
        })
        .filter_map(|p| install_root(&p).ok())
        .collect();
    found.sort();
    found.reverse();
    found
}

/// What marks a folder of ReVIve, of VictoryX or of ReVIctory (their runtime and
/// launcher, their settings file): their saves are never offered.
const NOT_AN_INSTALL: [&str; 7] = [
    "revive.exe",
    "revive-runtime.exe",
    "victoryx.exe",
    "victory.exe",
    "victory.toml",
    "play.ps1",
    "Play-VIctory.cmd",
];

/// The root of an earlier install for a folder the user picked: the folder
/// itself, or its `INSTALL_FOLDER` folder (the zip's layout). Err: why it is not one.
pub fn install_root(picked: &Path) -> Result<PathBuf, String> {
    let ours = [
        crate::settings::app_dir(),
        crate::settings::local_appdata().join("victory"),
    ];
    if ours.iter().any(|o| picked.starts_with(o)) {
        return Err("a folder of ReVIve's own: pick the folder of the earlier install".into());
    }
    for root in [picked.join(INSTALL_FOLDER), picked.to_path_buf()] {
        if !root.is_dir() {
            continue;
        }
        let marked = |d: &Path| NOT_AN_INSTALL.iter().any(|n| d.join(n).exists());
        if marked(&root) || marked(&root.join("bin")) {
            return Err(format!(
                "{} is a ReVIve, VictoryX or ReVIctory folder: saves and settings are taken only from the earlier install",
                root.display()
            ));
        }
        if root.join("bin").join(INSTALL_EXE).is_file() || title_dir(&root.join("data")).is_dir() {
            return Ok(root);
        }
    }
    Err(format!(
        "{} is not an earlier install (no runtime in bin\\, no data\\{TITLE_ID})",
        picked.display()
    ))
}

// ---------------------------------------------------------------------------
// Copying from an earlier install, in the background, with progress.

/// One file or folder to copy: `from` to `to` (a folder's contents into `to`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyItem {
    pub from: PathBuf,
    pub to: PathBuf,
}

/// Where a copy stands.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub bytes_total: u64,
    pub bytes_done: u64,
    pub files_total: u64,
    pub files_done: u64,
    /// The file being copied (empty while counting).
    pub current: String,
    /// Ok: what was copied; Err: why it stopped.
    pub done: Option<Result<String, String>>,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        if self.bytes_total == 0 {
            if self.done.is_some() { 1.0 } else { 0.0 }
        } else {
            (self.bytes_done as f64 / self.bytes_total as f64) as f32
        }
    }
}

/// A copy running on its own thread; existing files at the destination are replaced.
pub struct CopyJob {
    /// What is copied, for the window ("the cache", "saves and settings").
    pub what: String,
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
}

impl CopyJob {
    pub fn start(what: impl Into<String>, items: Vec<CopyItem>, wake: crate::process::Wake) -> Self {
        let progress = Arc::new(Mutex::new(Progress::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let (p, c) = (progress.clone(), cancel.clone());
        std::thread::spawn(move || {
            let r = copy_items(&items, &p, &c, &wake);
            p.lock().unwrap_or_else(|e| e.into_inner()).done = Some(r);
            wake();
        });
        CopyJob {
            what: what.into(),
            progress,
            cancel,
        }
    }

    pub fn progress(&self) -> Progress {
        self.progress.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn finished(&self) -> bool {
        self.progress().done.is_some()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Every file under the items, with where it goes and its size. Items that are not there are left out.
fn files_of(items: &[CopyItem]) -> Vec<(PathBuf, PathBuf, u64)> {
    fn walk(from: &Path, to: &Path, out: &mut Vec<(PathBuf, PathBuf, u64)>) {
        let Ok(meta) = std::fs::metadata(from) else { return };
        if meta.is_file() {
            out.push((from.to_path_buf(), to.to_path_buf(), meta.len()));
        } else if meta.is_dir()
            && let Ok(entries) = std::fs::read_dir(from)
        {
            for e in entries.flatten() {
                walk(&e.path(), &to.join(e.file_name()), out);
            }
        }
    }
    let mut out = Vec::new();
    for i in items {
        walk(&i.from, &i.to, &mut out);
    }
    out
}

fn copy_items(
    items: &[CopyItem],
    p: &Mutex<Progress>,
    cancel: &AtomicBool,
    wake: &crate::process::Wake,
) -> Result<String, String> {
    use std::io::{Read, Write};
    let files = files_of(items);
    let total: u64 = files.iter().map(|f| f.2).sum();
    {
        let mut g = p.lock().unwrap_or_else(|e| e.into_inner());
        g.bytes_total = total;
        g.files_total = files.len() as u64;
    }
    let mut buf = vec![0u8; 4 << 20];
    let mut last_wake = std::time::Instant::now();
    for (from, to, _) in &files {
        p.lock().unwrap_or_else(|e| e.into_inner()).current = from.display().to_string();
        if let Some(d) = to.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("creating {}: {e}", d.display()))?;
        }
        let mut src = std::fs::File::open(from).map_err(|e| format!("reading {}: {e}", from.display()))?;
        let mut dst = std::fs::File::create(to).map_err(|e| format!("writing {}: {e}", to.display()))?;
        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(dst);
                let _ = std::fs::remove_file(to);
                return Err("cancelled: the files copied so far stay".into());
            }
            let n = src
                .read(&mut buf)
                .map_err(|e| format!("reading {}: {e}", from.display()))?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])
                .map_err(|e| format!("writing {}: {e}", to.display()))?;
            p.lock().unwrap_or_else(|e| e.into_inner()).bytes_done += n as u64;
            if last_wake.elapsed() > std::time::Duration::from_millis(100) {
                last_wake = std::time::Instant::now();
                wake();
            }
        }
        p.lock().unwrap_or_else(|e| e.into_inner()).files_done += 1;
    }
    Ok(format!(
        "{} files, {:.1} GB",
        files.len(),
        total as f64 / (1u64 << 30) as f64
    ))
}

/// The copy of an earlier install's cache into the runtime's (`VICTORYX_CACHE_DIR`).
pub fn cache_import(install: &Path, cache: &Path) -> Result<Vec<CopyItem>, String> {
    let from = install.join("cache");
    if !from.is_dir() {
        return Err(format!("{} has no cache folder", install.display()));
    }
    Ok(vec![CopyItem {
        from,
        to: cache.to_path_buf(),
    }])
}

/// What the first run takes from an earlier install: the game's saves, storage,
/// settings and the menu's file into the data folder, `controls.ini` beside the
/// runtime exe (where the runtime keeps it in this package), and with
/// `cache` its cache. Nothing of ReVIve's, VictoryX's or ReVIctory's: [`install_root`] refuses their folders.
pub fn saves_import(
    install: &Path,
    data: &Path,
    runtime_dir: Option<&Path>,
    cache: Option<&Path>,
) -> Result<Vec<CopyItem>, String> {
    let from = title_dir(&install.join("data"));
    if !from.is_dir() {
        return Err(format!(
            "{} has no data\\{TITLE_ID}: nothing to import",
            install.display()
        ));
    }
    let to = title_dir(data);
    let mut items: Vec<CopyItem> = ["saves", "storage", "settings.ini", "menu_style.ini"]
        .into_iter()
        .map(|n| CopyItem {
            from: from.join(n),
            to: to.join(n),
        })
        .collect();
    if let Some(r) = runtime_dir {
        items.push(CopyItem {
            from: install.join("controls.ini"),
            to: r.join("controls.ini"),
        });
    }
    if let Some(c) = cache {
        items.extend(cache_import(install, c)?);
    }
    // Only what is there.
    items.retain(|i| i.from.exists());
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vx-gamedata-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn clearing_the_compiled_cache_keeps_the_rest() {
        let d = temp("clear");
        for f in ["shaders", "pipelines", "dstorage", "images"] {
            std::fs::create_dir_all(d.join(f).join("sub")).unwrap();
            std::fs::write(d.join(f).join("sub").join("x.bin"), b"x").unwrap();
        }
        assert!(cache_filled(&d));
        assert_eq!(clear_compiled(&d), Ok(2));
        assert!(!cache_filled(&d));
        assert!(!d.join("shaders").exists() && !d.join("pipelines").exists());
        assert!(d.join("dstorage").join("sub").join("x.bin").exists());
        assert!(d.join("images").join("sub").join("x.bin").exists());
        // Nothing left to clear: no error, nothing moved.
        assert_eq!(clear_compiled(&d), Ok(0));
        // The set-aside folders are deleted on a thread.
        let gone = || {
            std::fs::read_dir(&d)
                .unwrap()
                .flatten()
                .all(|e| !e.file_name().to_string_lossy().contains(REMOVING))
        };
        for _ in 0..100 {
            if gone() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(gone());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn menu_style_lines_read_as_the_runtime_reads_them() {
        let kv = read_kv("style = new\n; a comment\nconsole=series-s  ; inline\nstream_budget =\n[x]\n");
        assert_eq!(kv.get("style").map(String::as_str), Some("new"));
        assert_eq!(kv.get("console").map(String::as_str), Some("series-s"));
        assert!(!kv.contains_key("stream_budget"));
    }

    #[test]
    fn install_root_takes_the_zips_layout_and_refuses_victoryx() {
        let d = temp("root");
        let pkg = d.join(format!("{INSTALL_PREFIX}v1.1.4-windows-amd-FULL"));
        std::fs::create_dir_all(pkg.join(INSTALL_FOLDER).join("bin")).unwrap();
        std::fs::write(pkg.join(INSTALL_FOLDER).join("bin").join(INSTALL_EXE), b"x").unwrap();
        assert_eq!(install_root(&pkg), Ok(pkg.join(INSTALL_FOLDER)));
        assert_eq!(install_root(&pkg.join(INSTALL_FOLDER)), Ok(pkg.join(INSTALL_FOLDER)));
        // A VictoryX package beside it.
        let vx = d.join("VictoryX");
        std::fs::create_dir_all(title_dir(&vx.join("data"))).unwrap();
        std::fs::write(vx.join("victoryx.exe"), b"x").unwrap();
        assert!(install_root(&vx).unwrap_err().contains("ReVIve, VictoryX or ReVIctory"));
        // A ReVIve package.
        let rv = d.join("ReVIve");
        std::fs::create_dir_all(title_dir(&rv.join("data"))).unwrap();
        std::fs::write(rv.join("revive.exe"), b"x").unwrap();
        assert!(install_root(&rv).is_err());
        assert!(install_root(&d).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_cache_is_copied_with_progress() {
        let d = temp("copy");
        let install = d.join(INSTALL_FOLDER);
        std::fs::create_dir_all(install.join("cache").join("pipelines")).unwrap();
        std::fs::write(
            install.join("cache").join("pipelines").join("a.bin"),
            vec![7u8; 5_000_000],
        )
        .unwrap();
        std::fs::write(install.join("cache").join("b.bin"), b"bb").unwrap();
        let to = d.join("ours");
        let items = cache_import(&install, &to).unwrap();
        assert!(cache_import(&d, &to).is_err());
        let job = CopyJob::start("cache", items, crate::process::no_wake());
        let t = std::time::Instant::now();
        while !job.finished() {
            assert!(t.elapsed().as_secs() < 20);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let p = job.progress();
        assert!(matches!(p.done, Some(Ok(_))));
        assert_eq!((p.files_done, p.bytes_done, p.bytes_total), (2, 5_000_002, 5_000_002));
        assert_eq!(std::fs::read(to.join("b.bin")).unwrap(), b"bb");
        assert!(cache_filled(&to));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn saves_settings_and_controls_are_taken_from_an_install_folder() {
        let d = temp("import");
        let install = d.join(INSTALL_FOLDER);
        let t = title_dir(&install.join("data"));
        std::fs::create_dir_all(t.join("saves")).unwrap();
        std::fs::write(t.join("saves").join("slot0"), b"s").unwrap();
        std::fs::write(t.join("settings.ini"), b"[picture]\n").unwrap();
        std::fs::write(t.join("crashes.log"), b"no").unwrap();
        std::fs::write(install.join("controls.ini"), b"enabled = 1\n").unwrap();
        let (data, pkg) = (d.join("data"), d.join("pkg"));
        let items = saves_import(&install, &data, Some(&pkg), None).unwrap();
        let froms: Vec<String> = items
            .iter()
            .map(|i| i.from.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(froms, ["saves", "settings.ini", "controls.ini"]);
        assert!(items.iter().any(|i| i.to == pkg.join("controls.ini")));
        assert!(items.iter().any(|i| i.to == title_dir(&data).join("saves")));
        // With the cache asked for and none there: refused.
        assert!(saves_import(&install, &data, None, Some(&d.join("c"))).is_err());
        assert!(saves_import(&d, &data, None, None).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn saves_are_seen() {
        let d = temp("saves");
        assert!(!has_saves(&d));
        std::fs::create_dir_all(title_dir(&d).join("saves")).unwrap();
        assert!(!has_saves(&d));
        std::fs::write(title_dir(&d).join("saves").join("slot0"), b"x").unwrap();
        assert!(has_saves(&d));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cache_stats_counts_pipeline_and_shader_files_recursively() {
        let d = temp("stats");
        assert_eq!(cache_stats(&d), CacheStats::default());
        std::fs::create_dir_all(d.join("pipelines").join("nested")).unwrap();
        std::fs::create_dir_all(d.join("shaders").join("nested")).unwrap();
        std::fs::create_dir_all(d.join("images")).unwrap();
        std::fs::write(d.join("pipelines").join("a.bin"), vec![0u8; 100]).unwrap();
        std::fs::write(d.join("pipelines").join("nested").join("b.bin"), vec![1u8; 50]).unwrap();
        std::fs::write(d.join("shaders").join("c.bin"), vec![2u8; 7]).unwrap();
        std::fs::write(d.join("shaders").join("nested").join("e.bin"), vec![3u8; 9]).unwrap();
        std::fs::write(d.join("images").join("d.bin"), vec![4u8; 3]).unwrap();
        std::fs::write(d.join("root.txt"), b"12345").unwrap();
        assert_eq!(
            cache_stats(&d),
            CacheStats {
                pipeline_files: 2,
                shader_files: 2,
                bytes: 100 + 50 + 7 + 9 + 3 + 5,
            }
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
