//! Where the user's files live: each from its environment variable, else
//! the default.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::policy::ensure_outside_repo;

#[derive(Debug, Default, Clone)]
pub struct Config {
    /// The user's dump of the title (`REVIVE_GAME_DIR`).
    pub game_dir: Option<PathBuf>,
    /// Root for all derived data (`REVIVE_CACHE_DIR`). Always outside the
    /// repository.
    pub cache_dir: PathBuf,
    /// What titles write and must keep, persistent local storage
    /// (`REVIVE_DATA_DIR`). Never inside the cache, which may be deleted at
    /// any time.
    pub data_dir: PathBuf,
}

impl Config {
    /// Loads configuration from the environment.
    pub fn load() -> Result<Self> {
        let env_path = |k: &str| crate::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let cache_dir = env_path("REVIVE_CACHE_DIR").map_or_else(|| default_dir("cache"), Ok)?;
        let data_dir = env_path("REVIVE_DATA_DIR").map_or_else(|| default_dir("data"), Ok)?;
        Ok(Config { game_dir: env_path("REVIVE_GAME_DIR"), cache_dir, data_dir })
    }

    /// Returns `<cache>/<sub>`, creating it, after checking that it is outside the source tree.
    pub fn cache_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.cache_dir, sub)
    }

    /// Returns `<data>/<sub>`, creating it, after checking that it is outside the source tree.
    pub fn data_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.data_dir, sub)
    }
}

fn subdir(root: &Path, sub: &str) -> Result<PathBuf> {
    let dir = root.join(sub);
    ensure_outside_repo(&dir)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// What asked for a pipelines folder other than `<cache>/pipelines`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelinesFrom {
    /// `REVIVE_PIPELINE_CACHE_DIR`.
    Env,
    /// `pipeline_cache_dir` in the title's settings file.
    Settings,
}

/// The pipelines folder asked for and what asked: the environment's
/// (`REVIVE_PIPELINE_CACHE_DIR`) before the settings file's
/// (`pipeline_cache_dir`). An empty value, or `default` in the file, asks
/// for none: `<cache>/pipelines` is then the folder.
pub fn pipelines_override(env: Option<&OsStr>, setting: Option<&str>) -> Option<(PathBuf, PipelinesFrom)> {
    // Surrounding spaces and quotes go, as cmd keeps them (`set X="D:\a b"`);
    // a value that is no Unicode is taken as it is.
    let env = env.map(|v| v.to_str().map_or(v, |s| OsStr::new(unquoted(s))));
    if let Some(dir) = env.filter(|v| !v.is_empty()) {
        return Some((PathBuf::from(dir), PipelinesFrom::Env));
    }
    let dir = setting
        .map(unquoted)
        .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))?;
    Some((PathBuf::from(dir), PipelinesFrom::Settings))
}

fn unquoted(value: &str) -> &str {
    value.trim().trim_matches('"').trim()
}

/// Returns `dir` as an absolute path, creating it, after checking that it is
/// outside the source tree: a cache folder kept elsewhere than under the
/// cache's root.
pub fn cache_dir_at(dir: &Path) -> Result<PathBuf> {
    let dir = std::path::absolute(dir).with_context(|| format!("resolving {}", dir.display()))?;
    ensure_outside_repo(&dir)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// `<base>/ReVIve/<name>`. When resolving `"cache"` and `<base>/ReVIve/cache`
/// does not yet exist, seamlessly moves an existing ReVIve-only legacy cache
/// from `<base>/VictoryX/game/revive-cache` without ever touching
/// `<base>/VictoryX/game/cache` or `<base>/VictoryX/game/data`.
pub fn default_dir_in(base: &Path, name: &str) -> PathBuf {
    let revive_root = base.join("ReVIve");
    let target = revive_root.join(name);
    if name == "cache" && !target.exists() {
        let legacy_revive_cache = base.join("VictoryX").join("game").join("revive-cache");
        if legacy_revive_cache.is_dir() {
            let _ = std::fs::create_dir_all(&revive_root);
            let _ = std::fs::rename(&legacy_revive_cache, &target);
        }
    }
    target
}

/// `%LOCALAPPDATA%/ReVIve/<name>` (elsewhere the XDG or home cache).
fn default_dir(name: &str) -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .context("cannot determine a user directory; set REVIVE_CACHE_DIR and REVIVE_DATA_DIR")?;
    Ok(default_dir_in(&base, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(v: &str) -> Option<&OsStr> {
        Some(OsStr::new(v))
    }

    #[test]
    fn neither_asks_for_no_pipelines_folder() {
        assert_eq!(pipelines_override(None, None), None);
    }

    #[test]
    fn the_environment_names_the_pipelines_folder() {
        assert_eq!(
            pipelines_override(env(r"D:\pso"), None),
            Some((PathBuf::from(r"D:\pso"), PipelinesFrom::Env))
        );
    }

    #[test]
    fn the_settings_file_names_the_pipelines_folder() {
        assert_eq!(
            pipelines_override(None, Some(r"E:\ReVIve\pipelines")),
            Some((PathBuf::from(r"E:\ReVIve\pipelines"), PipelinesFrom::Settings))
        );
    }

    #[test]
    fn the_environment_wins_over_the_settings_file() {
        assert_eq!(
            pipelines_override(env(r"D:\pso"), Some(r"E:\ReVIve\pipelines")),
            Some((PathBuf::from(r"D:\pso"), PipelinesFrom::Env))
        );
    }

    #[test]
    fn an_empty_environment_value_is_as_unset() {
        assert_eq!(pipelines_override(env(""), None), None);
        assert_eq!(
            pipelines_override(env(""), Some(r"E:\ReVIve\pipelines")),
            Some((PathBuf::from(r"E:\ReVIve\pipelines"), PipelinesFrom::Settings))
        );
    }

    #[test]
    fn default_or_nothing_in_the_settings_file_is_as_unset() {
        for nothing in ["", "   ", "default", "Default", " default ", "\"\""] {
            assert_eq!(pipelines_override(None, Some(nothing)), None, "{nothing:?}");
        }
        assert_eq!(
            pipelines_override(env(r"D:\pso"), Some("default")),
            Some((PathBuf::from(r"D:\pso"), PipelinesFrom::Env))
        );
    }

    #[test]
    fn the_settings_file_value_is_trimmed_and_unquoted() {
        assert_eq!(
            pipelines_override(None, Some("  \"E:\\my cache\\pipelines\" ")),
            Some((PathBuf::from(r"E:\my cache\pipelines"), PipelinesFrom::Settings))
        );
    }

    /// cmd keeps the quotes of `set REVIVE_PIPELINE_CACHE_DIR="D:\my pso"` and
    /// the space before `&&`; the variable is read as the file's value is.
    #[test]
    fn the_environment_value_is_trimmed_and_unquoted() {
        for value in ["\"D:\\my pso\"", "D:\\my pso ", " \"D:\\my pso\" "] {
            assert_eq!(
                pipelines_override(env(value), None),
                Some((PathBuf::from(r"D:\my pso"), PipelinesFrom::Env)),
                "{value:?}"
            );
        }
        // Quotes alone are as unset.
        assert_eq!(pipelines_override(env("\"\""), None), None);
    }

    /// A folder of this test's own under the system's temporary folder.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vx-core-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_cache_folder_elsewhere_is_created_and_absolute() {
        let root = scratch("made");
        let made = cache_dir_at(&root.join("a").join("pipelines")).expect("a folder under the temporary folder");
        assert!(made.is_absolute());
        assert!(made.is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_cache_folder_that_cannot_be_made_is_refused() {
        let root = scratch("refused");
        std::fs::create_dir_all(&root).expect("the scratch folder");
        let file = root.join("a-file");
        std::fs::write(&file, b"").expect("the scratch file");
        assert!(cache_dir_at(&file.join("pipelines")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_cache_folder_inside_the_source_tree_is_refused() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("pipelines-never-made");
        assert!(cache_dir_at(&inside).is_err());
        assert!(!inside.exists());
    }

    #[test]
    fn default_dir_in_uses_revive_cache_and_data_folders() {
        let base = scratch("revive-defaults");
        std::fs::create_dir_all(&base).expect("scratch base");
        assert_eq!(default_dir_in(&base, "cache"), base.join("ReVIve").join("cache"));
        assert_eq!(default_dir_in(&base, "data"), base.join("ReVIve").join("data"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn default_dir_in_migrates_legacy_revive_cache_without_touching_victoryx_cache_or_data() {
        let base = scratch("revive-cache-migration");
        let vx_game = base.join("VictoryX").join("game");
        let legacy_revive_cache = vx_game.join("revive-cache");
        let foreign_cache = vx_game.join("cache");
        let foreign_data = vx_game.join("data");

        std::fs::create_dir_all(legacy_revive_cache.join("pipelines")).unwrap();
        std::fs::write(legacy_revive_cache.join("shader-pack.bin"), b"revive-pack").unwrap();
        std::fs::write(
            legacy_revive_cache.join("pipelines").join("warm-manifest-v1.bin"),
            b"revive-manifest",
        )
        .unwrap();

        std::fs::create_dir_all(&foreign_cache).unwrap();
        std::fs::write(foreign_cache.join("foreign.bin"), b"keep-foreign-cache").unwrap();
        std::fs::create_dir_all(&foreign_data).unwrap();
        std::fs::write(foreign_data.join("save.dat"), b"keep-foreign-data").unwrap();

        let data_target = default_dir_in(&base, "data");
        assert_eq!(data_target, base.join("ReVIve").join("data"));
        // Resolving "data" must not move the cache yet or touch VictoryX\game\data.
        assert!(legacy_revive_cache.is_dir());

        let cache_target = default_dir_in(&base, "cache");
        assert_eq!(cache_target, base.join("ReVIve").join("cache"));
        assert!(cache_target.is_dir(), "legacy revive-cache moved to ReVIve/cache");
        assert!(!legacy_revive_cache.exists(), "old revive-cache relocated");
        assert_eq!(
            std::fs::read(cache_target.join("shader-pack.bin")).unwrap(),
            b"revive-pack"
        );
        assert_eq!(
            std::fs::read(cache_target.join("pipelines").join("warm-manifest-v1.bin")).unwrap(),
            b"revive-manifest"
        );

        // VictoryX\game\cache and VictoryX\game\data remain completely untouched.
        assert_eq!(
            std::fs::read(foreign_cache.join("foreign.bin")).unwrap(),
            b"keep-foreign-cache"
        );
        assert_eq!(
            std::fs::read(foreign_data.join("save.dat")).unwrap(),
            b"keep-foreign-data"
        );

        // If ReVIve\cache already exists, a stale VictoryX\game\revive-cache is left untouched.
        std::fs::create_dir_all(&legacy_revive_cache).unwrap();
        std::fs::write(legacy_revive_cache.join("shader-pack.bin"), b"stale-pack").unwrap();
        assert_eq!(default_dir_in(&base, "cache"), cache_target);
        assert_eq!(
            std::fs::read(cache_target.join("shader-pack.bin")).unwrap(),
            b"revive-pack"
        );
        assert!(legacy_revive_cache.is_dir());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn config_load_falls_back_to_legacy_victoryx_dirs_and_prefers_revive_dirs() {
        let base = scratch("config-env-fallback");
        let old_cache = base.join("old-cache");
        let old_data = base.join("old-data");
        let old_game = base.join("old-game");
        let new_cache = base.join("new-cache");
        let new_data = base.join("new-data");
        let new_game = base.join("new-game");

        let saved: Vec<(&str, Option<std::ffi::OsString>)> = [
            "REVIVE_CACHE_DIR",
            "REVIVE_DATA_DIR",
            "REVIVE_GAME_DIR",
            "VICTORYX_CACHE_DIR",
            "VICTORYX_DATA_DIR",
            "VICTORYX_GAME_DIR",
        ]
        .into_iter()
        .map(|k| (k, std::env::var_os(k)))
        .collect();

        // SAFETY: only this test in `vx-core` calls `Config::load()`, and all
        // original values are restored immediately below.
        unsafe {
            std::env::remove_var("REVIVE_CACHE_DIR");
            std::env::remove_var("REVIVE_DATA_DIR");
            std::env::remove_var("REVIVE_GAME_DIR");
            std::env::set_var("VICTORYX_CACHE_DIR", &old_cache);
            std::env::set_var("VICTORYX_DATA_DIR", &old_data);
            std::env::set_var("VICTORYX_GAME_DIR", &old_game);
        }
        let legacy_cfg = Config::load().expect("loads from VICTORYX_* fallback");
        assert_eq!(legacy_cfg.cache_dir, old_cache);
        assert_eq!(legacy_cfg.data_dir, old_data);
        assert_eq!(legacy_cfg.game_dir.as_deref(), Some(old_game.as_path()));

        unsafe {
            std::env::set_var("REVIVE_CACHE_DIR", &new_cache);
            std::env::set_var("REVIVE_DATA_DIR", &new_data);
            std::env::set_var("REVIVE_GAME_DIR", &new_game);
        }
        let revive_cfg = Config::load().expect("REVIVE_* overrides VICTORYX_*");
        assert_eq!(revive_cfg.cache_dir, new_cache);
        assert_eq!(revive_cfg.data_dir, new_data);
        assert_eq!(revive_cfg.game_dir.as_deref(), Some(new_game.as_path()));

        unsafe {
            for (k, v) in saved {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
