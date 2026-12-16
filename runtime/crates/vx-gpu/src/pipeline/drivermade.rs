//! Which pipelines the host's driver has made for this program, for the lane
//! made in play (`VICTORYX_WARM_BACKGROUND=auto`, `super::make`).
//!
//! A blob on disk stands for a compiled pipeline on a driver that puts the
//! compiled code in it. AMD's does not: its blobs are a hundred bytes or so
//! (84,000 of them in 13 MB) and the code is in the driver's own cache, which
//! it keeps per program. A program started from a new place finds the blobs
//! there and the code not: its lane passed over all 83,218 pipelines in 23 s
//! and their first draws then stood for the compiles (2026-12-16, RX 9070 XT).
//!
//! So on AMD's Windows driver a blob passes a pipeline over only if this list
//! has its name too: the driver made it, or loaded it, for a program at this
//! path. One file for each path, beside the blobs, so one adapter and driver
//! version each. Where the list is not read ([`load`]), [`lacks`] is never
//! true and a blob on disk decides alone, as before.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::RwLock;
use rustc_hash::FxHashSet;

const MAGIC: &[u8; 16] = b"VXDRIVERMADE0001";
const RECORD: usize = 16;

/// A pipeline the list has and the driver still takes this long for was
/// compiled again: its cache no longer has it (emptied, or it ran full). One
/// from the cache takes 1 to 7 ms, 40 at the most seen.
const SLOW: Duration = Duration::from_millis(150);

/// After this many of those in a run the list is started anew.
const STALE_AFTER: u64 = 8;

type Name = [u8; RECORD];

struct List {
    path: PathBuf,
    state: RwLock<State>,
    slow: AtomicU64,
}

#[derive(Default)]
struct State {
    names: FxHashSet<Name>,
    /// Changed since the file was read or written.
    dirty: bool,
}

static LIST: OnceLock<List> = OnceLock::new();

impl List {
    fn new(path: PathBuf, names: FxHashSet<Name>) -> Self {
        Self { path, state: RwLock::new(State { names, dirty: false }), slow: AtomicU64::new(0) }
    }

    fn has(&self, name: &Name) -> bool {
        self.state.read().names.contains(name)
    }

    /// The driver made or loaded the pipeline `name` in `took`; whether the
    /// list was started anew for it ([`STALE_AFTER`]).
    fn note(&self, name: Name, took: Duration) -> bool {
        // Read first: most are there already, and draws' threads come by.
        if self.has(&name) {
            if took < SLOW || self.slow.fetch_add(1, Ordering::Relaxed) + 1 != STALE_AFTER {
                return false;
            }
            let mut state = self.state.write();
            state.names.clear();
            state.names.insert(name);
            state.dirty = true;
            return true;
        }
        let mut state = self.state.write();
        state.dirty |= state.names.insert(name);
        false
    }

    /// Writes the list if it changed; how many names it has then.
    fn flush(&self) -> Option<io::Result<usize>> {
        let names: Vec<Name> = {
            let mut state = self.state.write();
            if !state.dirty {
                return None;
            }
            state.dirty = false;
            state.names.iter().copied().collect()
        };
        let count = names.len();
        let written = write_whole(&self.path, &encode(names));
        if written.is_err() {
            self.state.write().dirty = true;
        }
        Some(written.map(|()| count))
    }
}

/// The file of `names`, sorted, so that one content is one file.
fn encode(mut names: Vec<Name>) -> Vec<u8> {
    names.sort_unstable();
    let mut bytes = Vec::with_capacity(MAGIC.len() + names.len() * RECORD);
    bytes.extend_from_slice(MAGIC);
    for name in &names {
        bytes.extend_from_slice(name);
    }
    bytes
}

/// The names in a file's `bytes`: none if it is not such a file. A torn last
/// one is left out.
fn decode(bytes: &[u8]) -> FxHashSet<Name> {
    let Some(names) = bytes.strip_prefix(MAGIC.as_slice()) else { return FxHashSet::default() };
    names.chunks_exact(RECORD).filter_map(|name| name.try_into().ok()).collect()
}

fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let written = File::create(&tmp)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// The list's file in `dir` for the program at `program`. Windows paths are
/// one whatever their case.
fn file_in(dir: &Path, program: &Path) -> PathBuf {
    let of = blake3::hash(program.to_string_lossy().to_lowercase().as_bytes()).to_hex();
    dir.join(format!("driver-made-v1-{}.bin", &of.as_str()[..16]))
}

/// Reads this program's list from the blobs' folder `dir`. For AMD's Windows
/// driver alone, and before any pipeline is passed over for its blob.
pub(super) fn load(dir: &Path) {
    let Ok(program) = std::env::current_exe() else { return };
    let path = file_in(dir, &program);
    let names = match std::fs::read(&path) {
        Ok(bytes) => decode(&bytes),
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                tracing::warn!(error = %e, "pipelines in play: the list of those the driver has made is not read, it is started anew");
            }
            FxHashSet::default()
        }
    };
    tracing::info!(pipelines = names.len(), "pipelines in play: those the driver has made for this program before");
    let _ = LIST.set(List::new(path, names));
}

/// Whether the driver is not known to have made the pipeline whose blob is
/// `name` for this program: its blob on disk does not stand for it.
pub(super) fn lacks(name: &Name) -> bool {
    LIST.get().is_some_and(|list| !list.has(name))
}

/// [`lacks`] for a name in hex; one that is no name is lacked.
pub(super) fn lacks_hex(name: &str) -> bool {
    LIST.get().is_some() && super::manifest::hex16(name).is_none_or(|name| lacks(&name))
}

/// The driver made the pipeline whose blob is `name`, or loaded it, in `took`.
pub(super) fn note(name: &str, took: Duration) {
    let Some(list) = LIST.get() else { return };
    let Some(name) = super::manifest::hex16(name) else { return };
    if list.note(name, took) {
        tracing::info!(
            "pipelines in play: the driver compiles pipelines it had made before, its cache was emptied: they are made again from the next start on"
        );
    }
}

/// How many pipelines the driver has made for this program, as far as known.
pub(super) fn count() -> usize {
    LIST.get().map_or(0, |list| list.state.read().names.len())
}

/// Whether the list changed since it was read or written ([`flush`]).
pub(super) fn unsaved() -> bool {
    LIST.get().is_some_and(|list| list.state.read().dirty)
}

/// Writes the list if it changed. A failed write is tried again.
pub(super) fn flush() {
    if let Some(Err(e)) = LIST.get().and_then(List::flush) {
        tracing::warn!(error = %e, "pipelines in play: the list of those the driver has made is not saved");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUICK: Duration = Duration::from_millis(3);

    #[test]
    fn a_blob_alone_is_not_enough_until_the_driver_made_it() {
        let list = List::new(PathBuf::new(), FxHashSet::default());
        assert!(!list.has(&[1; 16]));
        assert!(!list.note([1; 16], Duration::from_millis(700)), "a first compile is slow, not stale");
        assert!(list.has(&[1; 16]) && !list.has(&[2; 16]));
        assert!(list.state.read().dirty);
    }

    #[test]
    fn an_emptied_driver_cache_starts_the_list_anew_once() {
        let names: FxHashSet<Name> = (0..100).map(|n| [n; 16]).collect();
        let list = List::new(PathBuf::new(), names);
        for n in 0..50 {
            assert!(!list.note([n; 16], QUICK));
        }
        for n in 1..STALE_AFTER as u8 {
            assert!(!list.note([n; 16], SLOW));
        }
        assert_eq!(list.state.read().names.len(), 100);
        assert!(list.note([60; 16], SLOW));
        assert!(list.has(&[60; 16]) && !list.has(&[61; 16]));
        assert!(!list.note([60; 16], SLOW), "once a run");
    }

    #[test]
    fn the_file_holds_the_names_and_no_torn_or_foreign_ones() {
        let names: Vec<Name> = vec![[7; 16], [3; 16]];
        let mut bytes = encode(names.clone());
        assert_eq!(bytes, encode(vec![[3; 16], [7; 16]]), "one content is one file");
        bytes.extend_from_slice(&[9; 5]);
        assert_eq!(decode(&bytes), names.into_iter().collect());
        assert!(decode(b"something else entirely").is_empty());
        assert!(decode(&[]).is_empty());
    }

    #[test]
    fn each_path_has_its_own_list_whatever_its_case() {
        let dir = Path::new("blobs");
        let one = file_in(dir, Path::new(r"C:\ReVIve\revive-runtime.exe"));
        assert_eq!(one, file_in(dir, Path::new(r"c:\revive\REVIVE-runtime.exe")));
        assert_ne!(one, file_in(dir, Path::new(r"C:\ReVIve-test\revive-runtime.exe")));
        assert_eq!(one.parent(), Some(dir));
    }

    #[test]
    fn a_saved_list_is_read_back() {
        let dir = std::env::temp_dir().join(format!("vx-driver-made-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let list = List::new(dir.join("list.bin"), FxHashSet::default());
        assert!(list.flush().is_none(), "nothing to write");
        list.note([5; 16], QUICK);
        assert_eq!(list.flush().unwrap().unwrap(), 1);
        assert!(list.flush().is_none());
        assert!(decode(&std::fs::read(&list.path).unwrap()).contains(&[5; 16]));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
