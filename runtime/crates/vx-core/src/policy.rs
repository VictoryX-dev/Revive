//! Rule #1, enforced at runtime: game-derived data never lands in the repo.
//!
//! Everything ReVIve produces from the user's files (converted assets,
//! prepared images, shader caches, crash dumps) is as much "from the game"
//! as the files themselves. Every tool that writes such output must call
//! [`ensure_outside_repo`] on the destination first.

use std::path::{Component, Path, PathBuf};

/// Marker file at the root of the source tree.
pub const ROOT_MARKER: &str = ".vx-root";

/// The source tree this binary was compiled from: development builds only.
/// A release build does not carry the builder's folder (it would name the
/// builder's machine); the [`ROOT_MARKER`] check covers its tree as well.
fn compiled_workspace_root() -> Option<PathBuf> {
    // crates/vx-core -> workspace root
    #[cfg(debug_assertions)]
    return Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(".."));
    #[cfg(not(debug_assertions))]
    None
}

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error(
        "refusing to use {path} for game-derived data: it is inside the ReVIve source tree \
         ({root}). Keep game files, caches and outputs outside the repository"
    )]
    InsideRepo { path: PathBuf, root: PathBuf },
    #[error("cannot resolve {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Returns `Ok` only if `path` is outside every ReVIve source tree.
///
/// `path` does not have to exist yet. Two checks are made:
/// 1. it is not below the source tree this binary was built from;
/// 2. none of its ancestors contains the [`ROOT_MARKER`] file (catches
///    other clones/copies of the repository).
pub fn ensure_outside_repo(path: &Path) -> Result<(), PolicyError> {
    let resolved = resolve(path)?;

    if let Some(Ok(root)) = compiled_workspace_root().map(std::fs::canonicalize)
        && root.join(ROOT_MARKER).is_file()
        && resolved.starts_with(&root)
    {
        return Err(PolicyError::InsideRepo {
            path: path.to_path_buf(),
            root,
        });
    }

    for ancestor in resolved.ancestors() {
        if ancestor.join(ROOT_MARKER).is_file() {
            return Err(PolicyError::InsideRepo {
                path: path.to_path_buf(),
                root: ancestor.to_path_buf(),
            });
        }
    }
    Ok(())
}

/// Canonicalizes the longest existing prefix of `path` and re-appends the
/// rest, so that paths which do not exist yet can still be compared.
fn resolve(path: &Path) -> Result<PathBuf, PolicyError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|source| PolicyError::Io {
                path: path.to_path_buf(),
                source,
            })?
            .join(path)
    };

    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    loop {
        match std::fs::canonicalize(existing) {
            Ok(canon) => {
                let mut out = canon;
                for component in rest.iter().rev() {
                    out.push(component);
                }
                return Ok(normalize(&out));
            }
            Err(source) => match (existing.parent(), existing.file_name()) {
                (Some(parent), Some(name)) => {
                    rest.push(name.to_os_string());
                    existing = parent;
                }
                _ => {
                    return Err(PolicyError::Io {
                        path: path.to_path_buf(),
                        source,
                    });
                }
            },
        }
    }
}

/// Removes `.` and resolves `..` lexically (only used on the non-existing tail).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{PolicyError, ROOT_MARKER, ensure_outside_repo, normalize, resolve};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A fresh directory under the system temp dir, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "vx-policy-test-{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn normalize_drops_current_and_resolves_parent_components_lexically() {
        assert_eq!(normalize(Path::new("a/./b/../c")), Path::new("a").join("c"));
        assert_eq!(normalize(Path::new("a/b/../../c")), PathBuf::from("c"));
        assert_eq!(normalize(Path::new("./a/./b")), Path::new("a").join("b"));
    }

    #[test]
    fn resolve_appends_a_missing_tail_to_the_canonical_existing_prefix() {
        let dir = Scratch::new("tail");
        let missing = dir.path().join("cache").join("sub").join("file.bin");
        let got = resolve(&missing).expect("a missing tail under an existing dir resolves");
        let want = std::fs::canonicalize(dir.path())
            .unwrap()
            .join("cache")
            .join("sub")
            .join("file.bin");
        assert_eq!(got, want);
    }

    #[test]
    fn ensure_outside_repo_accepts_a_path_outside_any_marked_tree() {
        let dir = Scratch::new("outside");
        let path = dir.path().join("cache").join("out.bin");
        assert!(
            ensure_outside_repo(&path).is_ok(),
            "an unmarked temp dir is outside every source tree"
        );
    }

    #[test]
    fn ensure_outside_repo_refuses_paths_under_a_marked_tree() {
        let dir = Scratch::new("marked");
        std::fs::write(dir.path().join(ROOT_MARKER), b"marker").unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let existing = dir.path().join("work");
        std::fs::create_dir_all(&existing).unwrap();
        let missing = existing.join("out.bin");
        for path in [&existing, &missing] {
            match ensure_outside_repo(path) {
                Err(PolicyError::InsideRepo {
                    path: refused,
                    root: refused_root,
                }) => {
                    assert_eq!(&refused, path);
                    assert_eq!(refused_root, root);
                }
                other => panic!("{path:?}: expected InsideRepo, got {other:?}"),
            }
        }
    }
}
