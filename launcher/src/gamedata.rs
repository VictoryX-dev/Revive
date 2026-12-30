//! The runtime's data folder (`REVIVE_DATA_DIR`) and earlier installs elsewhere on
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
    std::fs::read_dir(cache.join("pipelines")).is_ok_and(|d| d.flatten().any(|e| e.file_name() != ".revive-writer.lock"))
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
    #[derive(Default)]
    struct Counts {
        bytes: u64,
        pipelines: Option<u64>,
        shaders: Option<u64>,
    }

    fn walk(dir: &Path, counts: &mut Counts, root: bool) -> u64 {
        let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
        let mut files = 0;
        for e in rd.flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => {
                    let n = walk(&e.path(), counts, false);
                    files += n;
                    if root {
                        match e.file_name().to_str() {
                            Some("pipelines") => counts.pipelines = Some(n),
                            Some("shaders") => counts.shaders = Some(n),
                            _ => {}
                        }
                    }
                }
                Ok(_) => {
                    files += 1;
                    counts.bytes += e.metadata().map_or(0, |m| m.len());
                }
                Err(_) => {}
            }
        }
        files
    }

    let mut counts = Counts::default();
    walk(cache, &mut counts, true);
    // Keep the direct file count for links and folders missed by the parent listing.
    // Only the walk from the cache root contributes to the byte total.
    let direct = |name: &str| walk(&cache.join(name), &mut Counts::default(), false);
    CacheStats {
        pipeline_files: counts.pipelines.unwrap_or_else(|| direct("pipelines")),
        shader_files: counts.shaders.unwrap_or_else(|| direct("shaders")),
        bytes: counts.bytes,
    }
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

/// Executable markers of ReVIve's own package folder (never an import source).
const REVIVE_OWN_MARKERS: [&str; 2] = ["revive.exe", "revive-runtime.exe"];

/// What marks a folder of ReVIve, VictoryX, ReVIctory, or another fork whose pipeline
/// cache format/driver blobs must never be imported into ReVIve.
const NOT_AN_INSTALL: [&str; 7] = [
    "revive.exe",
    "revive-runtime.exe",
    "victoryx.exe",
    "victory.exe",
    "victory.toml",
    "play.ps1",
    "Play-VIctory.cmd",
];

fn has_marker(dir: &Path, markers: &[&str]) -> bool {
    markers.iter().any(|n| dir.join(n).exists())
}

/// Whether `install` belongs to another fork (such as `%LOCALAPPDATA%\VictoryX\game` or a folder
/// carrying another fork's launcher/runtime files) whose pipeline `cache` must never be imported.
pub fn is_foreign_cache_source(install: &Path) -> bool {
    is_foreign_cache_source_in(install, &crate::settings::local_appdata())
}

pub fn is_foreign_cache_source_in(install: &Path, local: &Path) -> bool {
    let vx = local.join("VictoryX");
    let old_victory = local.join("victory");
    let rv = local.join("ReVIve");
    is_under(install, &vx)
        || is_under(install, &old_victory)
        || is_under(install, &rv)
        || has_marker(install, &NOT_AN_INSTALL)
        || has_marker(&install.join("bin"), &NOT_AN_INSTALL)
        || (install.file_name().is_some_and(|n| n.eq_ignore_ascii_case("game"))
            && install.parent().is_some_and(|p| has_marker(p, &NOT_AN_INSTALL)))
}

/// The root of an earlier install (or another fork's data folder for save import) for a folder
/// the user picked. Err: why it is not one, or why it is ReVIve's own folder.
pub fn install_root(picked: &Path) -> Result<PathBuf, String> {
    install_root_in(picked, &crate::settings::local_appdata())
}

/// [`install_root`] with `%LOCALAPPDATA%` given. Refuses `%LOCALAPPDATA%\ReVIve` (ReVIve's own
/// folder) and ReVIve package folders, while allowing `%LOCALAPPDATA%\VictoryX\game` or other
/// forks' folders that hold `data\7952987A` so users can import their saves.
pub fn install_root_in(picked: &Path, local: &Path) -> Result<PathBuf, String> {
    let revive_app = local.join("ReVIve");
    for root in [picked.join(INSTALL_FOLDER), picked.to_path_buf(), picked.join("game")] {
        if !root.is_dir() {
            continue;
        }
        if is_under(&root, &revive_app)
            || has_marker(&root, &REVIVE_OWN_MARKERS)
            || has_marker(&root.join("bin"), &REVIVE_OWN_MARKERS)
        {
            return Err(format!(
                "{} is ReVIve's own folder: pick the earlier install or other folder with data\\{TITLE_ID}",
                root.display()
            ));
        }
        let has_exe = root.join("bin").join(INSTALL_EXE).is_file();
        if has_exe || title_dir(&root.join("data")).is_dir() {
            return Ok(root);
        }
    }
    Err(format!(
        "{} is not an earlier install (no runtime in bin\\, no data\\{TITLE_ID})",
        picked.display()
    ))
}

/// A path as Windows compares it: links and `..` resolved as far as the path exists, in lower case.
fn comparable(p: &Path) -> PathBuf {
    let full = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let resolved = full
        .ancestors()
        .find_map(|a| {
            let real = std::fs::canonicalize(a).ok()?;
            let rest = full.strip_prefix(a).ok()?;
            Some(if rest.as_os_str().is_empty() {
                real
            } else {
                real.join(rest)
            })
        })
        .unwrap_or(full);
    PathBuf::from(resolved.to_string_lossy().to_lowercase())
}

/// Whether `p` is `dir` or below it, however either is written.
pub(crate) fn is_under(p: &Path, dir: &Path) -> bool {
    comparable(p).starts_with(comparable(dir))
}

/// Refuses a copy into its own source (the launcher set to use the earlier install's folders):
/// creating the destination would empty the very file being read.
fn refuse_shared(items: &[CopyItem]) -> Result<(), String> {
    match items.iter().find(|i| is_under(&i.to, &i.from) || is_under(&i.from, &i.to)) {
        Some(i) => Err(format!(
            "ReVIve already uses {}: it is the earlier install's own, so there is nothing to copy",
            i.from.display()
        )),
        None => Ok(()),
    }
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
        Self::with_worker(what, wake, move |p, c, wake| copy_items(&items, p, c, wake))
    }

    /// Keep a multi-file import's final validation and publication on the copy thread.
    pub(crate) fn with_worker(
        what: impl Into<String>,
        wake: crate::process::Wake,
        worker: impl FnOnce(&Mutex<Progress>, &AtomicBool, &crate::process::Wake) -> Result<String, String>
            + Send + 'static,
    ) -> Self {
        let progress = Arc::new(Mutex::new(Progress::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let (p, c) = (progress.clone(), cancel.clone());
        std::thread::spawn(move || {
            let r = worker(&p, &c, &wake);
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
                // Do not follow nested links back into the tree being copied.
                if e.file_type().is_ok_and(|kind| kind.is_symlink()) {
                    continue;
                }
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

/// Write beside the destination, then replace it only when the file is
/// complete. A cancelled read, a full disk or a hard link to the source
/// must never truncate the destination or the original save.
fn replace_after_copy(
    to: &Path,
    copy: impl FnOnce(&mut std::fs::File) -> Result<(), String>,
) -> Result<(), String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let part = to.with_file_name(format!(".revive-copy-{}-{id}.tmp", std::process::id()));
    let mut dst = std::fs::File::create_new(&part).map_err(|e| format!("creating {}: {e}", part.display()))?;
    let result = copy(&mut dst);
    drop(dst);
    let result = result.and_then(|()| std::fs::rename(&part, to).map_err(|e| format!("replacing {}: {e}", to.display())));
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

fn copy_items(
    items: &[CopyItem],
    p: &Mutex<Progress>,
    cancel: &AtomicBool,
    wake: &crate::process::Wake,
) -> Result<String, String> {
    refuse_shared(items)?;
    let summary = copy_files(&files_of(items), p, cancel, wake)?;
    let mut sanitized_dirs = std::collections::BTreeSet::new();
    for item in items {
        if item
            .to
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("settings.ini"))
            && let Some(title) = item.to.parent()
            && title
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(TITLE_ID))
            && let Some(data_dir) = title.parent()
            && sanitized_dirs.insert(data_dir.to_path_buf())
        {
            let _ = crate::gamesettings::sanitize_settings_file(data_dir);
        }
    }
    Ok(summary)
}

/// Copy a fixed list. A recording import must never walk a directory or skip a missing file.
pub(crate) fn copy_files(
    files: &[(PathBuf, PathBuf, u64)],
    p: &Mutex<Progress>,
    cancel: &AtomicBool,
    wake: &crate::process::Wake,
) -> Result<String, String> {
    use std::io::{Read, Write};
    let total: u64 = files.iter().map(|f| f.2).sum();
    {
        let mut g = p.lock().unwrap_or_else(|e| e.into_inner());
        g.bytes_total = total;
        g.files_total = files.len() as u64;
    }
    let mut buf = vec![0u8; 4 << 20];
    let mut last_wake = std::time::Instant::now();
    for (from, to, _) in files {
        p.lock().unwrap_or_else(|e| e.into_inner()).current = from.display().to_string();
        if let Some(d) = to.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("creating {}: {e}", d.display()))?;
        }
        let mut src = std::fs::File::open(from).map_err(|e| format!("reading {}: {e}", from.display()))?;
        replace_after_copy(to, |dst| {
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err("cancelled: the files copied so far stay".into());
                }
                let n = src
                    .read(&mut buf)
                    .map_err(|e| format!("reading {}: {e}", from.display()))?;
                if n == 0 {
                    return Ok(());
                }
                dst.write_all(&buf[..n])
                    .map_err(|e| format!("writing {}: {e}", to.display()))?;
                p.lock().unwrap_or_else(|e| e.into_inner()).bytes_done += n as u64;
                if last_wake.elapsed() > std::time::Duration::from_millis(100) {
                    last_wake = std::time::Instant::now();
                    wake();
                }
            }
        })?;
        p.lock().unwrap_or_else(|e| e.into_inner()).files_done += 1;
    }
    Ok(format!(
        "{} files, {:.1} GB",
        files.len(),
        total as f64 / (1u64 << 30) as f64
    ))
}

/// The copy of an earlier install's cache into the runtime's (`REVIVE_CACHE_DIR`).
/// Refuses `%LOCALAPPDATA%\VictoryX\game` and any folder marked with another fork's executable
/// so foreign PSO caches are never imported.
pub fn cache_import(install: &Path, cache: &Path) -> Result<Vec<CopyItem>, String> {
    cache_import_in(install, cache, &crate::settings::local_appdata())
}

pub fn cache_import_in(install: &Path, cache: &Path, local: &Path) -> Result<Vec<CopyItem>, String> {
    if is_foreign_cache_source_in(install, local) {
        return Err(format!(
            "{} belongs to another fork (or ReVIve itself): foreign pipeline caches cannot be imported",
            install.display()
        ));
    }
    let from = install.join("cache");
    if !from.is_dir() {
        return Err(format!("{} has no cache folder", install.display()));
    }
    let items = vec![CopyItem {
        from,
        to: cache.to_path_buf(),
    }];
    refuse_shared(&items)?;
    Ok(items)
}

/// What an import takes from an earlier install or another fork's data folder: the game's
/// `saves`, `storage`, `settings.ini` (sanitized immediately after copy) and `menu_style.ini`
/// into the data folder, `controls.ini` beside the runtime exe, and (only for compatible earlier
/// installs, never foreign forks or `VictoryX\game`) its `cache`.
pub fn saves_import(
    install: &Path,
    data: &Path,
    runtime_dir: Option<&Path>,
    cache: Option<&Path>,
) -> Result<Vec<CopyItem>, String> {
    saves_import_in(install, data, runtime_dir, cache, &crate::settings::local_appdata())
}

pub fn saves_import_in(
    install: &Path,
    data: &Path,
    runtime_dir: Option<&Path>,
    cache: Option<&Path>,
    local: &Path,
) -> Result<Vec<CopyItem>, String> {
    let revive_app = local.join("ReVIve");
    if is_under(install, &revive_app) {
        return Err(format!("{} is ReVIve's own folder", install.display()));
    }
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
    if let Some(c) = cache
        && !is_foreign_cache_source_in(install, local)
    {
        items.extend(cache_import_in(install, c, local)?);
    }
    // Only what is there.
    items.retain(|i| i.from.exists());
    refuse_shared(&items)?;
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
    fn cache_stats_count_compiled_subtrees_and_all_cache_bytes() {
        let d = temp("stats");
        assert_eq!(cache_stats(&d), CacheStats::default());
        for (path, contents) in [
            ("pipelines/a.bin", "a"),
            ("pipelines/sub/b.bin", "bb"),
            ("shaders/sub/c.bin", "ccc"),
            ("images/pipelines/d.bin", "dddd"),
            ("shaders.removing-1/e.bin", "eeeee"),
            ("root.bin", "ffffff"),
        ] {
            let file = d.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, contents).unwrap();
        }
        assert_eq!(
            cache_stats(&d),
            CacheStats {
                pipeline_files: 2,
                shader_files: 1,
                bytes: 21,
            }
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_writer_lock_alone_does_not_make_the_cache_ready() {
        let d = temp("writer-lock");
        let pipelines = d.join("pipelines");
        std::fs::create_dir_all(&pipelines).unwrap();
        std::fs::write(pipelines.join(".revive-writer.lock"), b"x").unwrap();
        assert!(!cache_filled(&d));
        assert_eq!(cache_stats(&d).pipeline_files, 1);
        std::fs::write(pipelines.join("a.bin"), b"a").unwrap();
        assert!(cache_filled(&d));
        assert_eq!(cache_stats(&d).pipeline_files, 2);
        let _ = std::fs::remove_dir_all(&d);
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
    fn install_root_allows_earlier_and_foreign_save_folders_while_refusing_revive_and_foreign_caches() {
        let d = temp("root");
        let local = d.join("LocalAppData");
        std::fs::create_dir_all(&local).unwrap();

        let pkg = d.join(format!("{INSTALL_PREFIX}v1.1.4-windows-amd-FULL"));
        std::fs::create_dir_all(pkg.join(INSTALL_FOLDER).join("bin")).unwrap();
        std::fs::write(pkg.join(INSTALL_FOLDER).join("bin").join(INSTALL_EXE), b"x").unwrap();
        assert_eq!(install_root_in(&pkg, &local), Ok(pkg.join(INSTALL_FOLDER)));
        assert_eq!(
            install_root_in(&pkg.join(INSTALL_FOLDER), &local),
            Ok(pkg.join(INSTALL_FOLDER))
        );

        // Another fork's package folder with data\7952987A: allowed for save import, refused for cache import!
        let vx = d.join("VictoryX-pkg");
        std::fs::create_dir_all(title_dir(&vx.join("data")).join("saves")).unwrap();
        std::fs::write(title_dir(&vx.join("data")).join("saves").join("slot0"), b"s").unwrap();
        std::fs::create_dir_all(vx.join("cache").join("pipelines")).unwrap();
        std::fs::write(vx.join("victoryx.exe"), b"x").unwrap();
        assert_eq!(install_root_in(&vx, &local), Ok(vx.clone()));
        assert!(cache_import_in(&vx, &d.join("dst-cache"), &local).is_err());

        // %LOCALAPPDATA%\VictoryX\game: allowed for save import, refused for cache import!
        let vx_game = local.join("VictoryX").join("game");
        std::fs::create_dir_all(title_dir(&vx_game.join("data")).join("saves")).unwrap();
        std::fs::write(title_dir(&vx_game.join("data")).join("saves").join("slot0"), b"s").unwrap();
        std::fs::create_dir_all(vx_game.join("cache").join("pipelines")).unwrap();
        assert_eq!(install_root_in(&vx_game, &local), Ok(vx_game.clone()));
        assert_eq!(install_root_in(&local.join("VictoryX"), &local), Ok(vx_game.clone()));
        assert!(cache_import_in(&vx_game, &d.join("dst-cache"), &local).is_err());
        // saves_import on VictoryX\game skips foreign cache even if cache parameter is Some!
        let save_items = saves_import_in(&vx_game, &d.join("dst-data"), None, Some(&d.join("dst-cache")), &local).unwrap();
        assert_eq!(save_items.len(), 1);
        assert!(save_items[0].from.ends_with("saves"));

        // ReVIve's own package and %LOCALAPPDATA%\ReVIve are refused!
        let rv_pkg = d.join("ReVIve-pkg");
        std::fs::create_dir_all(title_dir(&rv_pkg.join("data"))).unwrap();
        std::fs::write(rv_pkg.join("revive.exe"), b"x").unwrap();
        assert!(
            install_root_in(&rv_pkg, &local)
                .unwrap_err()
                .contains("is ReVIve's own folder")
        );
        assert!(install_root_in(&d, &local).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn revive_own_localappdata_folders_are_always_refused() {
        let local = temp("nested");
        let app = local.join("ReVIve");
        std::fs::create_dir_all(title_dir(&app.join("data"))).unwrap();
        std::fs::create_dir_all(app.join("cache")).unwrap();
        std::fs::create_dir_all(app.join("logs")).unwrap();
        let mut own = vec![app.clone(), app.join("data"), app.join("cache"), app.join("logs")];
        #[cfg(windows)]
        own.push(PathBuf::from(app.join("data").to_string_lossy().to_uppercase()));
        for p in own {
            let e = install_root_in(&p, &local).unwrap_err();
            assert!(e.contains("is ReVIve's own folder"), "{}: {e}", p.display());
        }
        // A folder whose name only starts with ReVIve-old is a separate folder and allowed.
        let beside = local.join("ReVIve-old");
        std::fs::create_dir_all(beside.join("bin")).unwrap();
        std::fs::create_dir_all(title_dir(&beside.join("data"))).unwrap();
        std::fs::write(beside.join("bin").join(INSTALL_EXE), b"x").unwrap();
        assert_eq!(install_root_in(&beside, &local), Ok(beside));
        let _ = std::fs::remove_dir_all(&local);
    }

    #[test]
    fn folders_shared_with_the_install_are_never_copied_onto_themselves() {
        let d = temp("shared");
        let install = d.join(INSTALL_FOLDER);
        let (data, cache) = (install.join("data"), install.join("cache"));
        let save = title_dir(&data).join("saves").join("slot0");
        std::fs::create_dir_all(save.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(&save, b"save").unwrap();
        assert!(
            saves_import(&install, &data, None, None)
                .unwrap_err()
                .contains("already uses")
        );
        assert!(saves_import(&install, &install.join("bin").join("..").join("data"), None, None).is_err());
        assert!(cache_import(&install, &cache).is_err());
        assert!(cache_import(&install, &cache.join("sub")).is_err());
        assert!(cache_import(&install, &install).is_err());
        // Only the cache shared: the saves alone can still be taken.
        let other = d.join("ours");
        assert!(saves_import(&install, &other, None, Some(&cache)).is_err());
        assert_eq!(saves_import(&install, &other, None, None).unwrap().len(), 1);
        assert_eq!(std::fs::read(&save).unwrap(), b"save");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn interrupted_import_leaves_the_previous_file_and_its_links_intact() {
        use std::io::Write;
        let dir = temp("interrupted");
        let save = dir.join("save");
        let link = dir.join("previous");
        std::fs::write(&save, b"original").unwrap();
        std::fs::hard_link(&save, &link).unwrap();
        let result = replace_after_copy(&save, |out| {
            out.write_all(b"partial").unwrap();
            Err("cancelled".into())
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&save).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        replace_after_copy(&save, |out| out.write_all(b"new").map_err(|e| e.to_string())).unwrap();
        assert_eq!(std::fs::read(&link).unwrap(), b"original");
        assert_eq!(std::fs::read(&save).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&dir);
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
    fn copy_job_sanitizes_copied_foreign_settings_ini_immediately() {
        let d = temp("copy-sanitize");
        let foreign = d.join("ForeignFork");
        let t = title_dir(&foreign.join("data"));
        std::fs::create_dir_all(t.join("saves")).unwrap();
        std::fs::write(t.join("saves").join("slot0"), b"save-data").unwrap();
        std::fs::write(
            t.join("settings.ini"),
            b"[picture]\nresolution = 2560x1440\nforeign_key_a = 1\n[untested]\nwater_quality = ultra\n",
        )
        .unwrap();
        let dst_data = d.join("ReVIveData");
        let items = saves_import_in(&foreign, &dst_data, None, None, &d.join("Local")).unwrap();
        let job = CopyJob::start("saves and settings", items, crate::process::no_wake());
        let started = std::time::Instant::now();
        while !job.finished() {
            assert!(started.elapsed().as_secs() < 15);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(matches!(job.progress().done, Some(Ok(_))));
        let ini = crate::gamesettings::Ini::load(&crate::gamesettings::settings_path(&dst_data));
        assert!(crate::gamesettings::has_revive_stamp(&ini));
        assert_eq!(ini.get("resolution"), Some("2560x1440"));
        assert_eq!(ini.get("foreign_key_a"), None);
        assert_eq!(ini.get("water_quality"), Some("default"));
        assert!(title_dir(&dst_data).join("settings.before-revive.bak").is_file());
        assert_eq!(
            std::fs::read(title_dir(&dst_data).join("saves").join("slot0")).unwrap(),
            b"save-data"
        );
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
}
