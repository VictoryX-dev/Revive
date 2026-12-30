//! Glue shared by the GUI and the CLI modes: settings + hardware -> plan,
//! the runtime's identity, the launch itself.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::hw::HardwareInfo;
use crate::process::{self, Running, Spec, Wake};
use crate::profile::{self, Facts, LaunchPlan};
use crate::settings::UserSettings;
use crate::state::{self, RuntimeProbe, State};

/// A file hash remembered by path, size and modification time.
#[derive(Default)]
pub struct HashCache {
    entry: Option<(PathBuf, u64, Option<SystemTime>, String)>,
}

impl HashCache {
    pub fn get(&mut self, p: &Path) -> Option<String> {
        let meta = std::fs::metadata(p).ok()?;
        let (len, mtime) = (meta.len(), meta.modified().ok());
        if let Some((ep, el, em, h)) = &self.entry
            && ep == p
            && *el == len
            && *em == mtime
        {
            return Some(h.clone());
        }
        let h = state::file_hash(p)?;
        self.entry = Some((p.to_path_buf(), len, mtime, h.clone()));
        Some(h)
    }
}

/// The runtime's `--version` line (`revive-runtime <version>`), asked once per runtime
/// build and kept in state.json.
pub fn runtime_version(state: &mut State, runtime: &Path, hash: &str) -> String {
    if let Some(p) = &state.runtime_probe
        && p.runtime_hash == hash
    {
        return p.version.clone();
    }
    let version = process::output(runtime, &["--version"])
        .map(|o| {
            o.lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or_default()
                .to_owned()
        })
        .unwrap_or_default();
    state.runtime_probe = Some(RuntimeProbe {
        runtime_hash: hash.to_owned(),
        version: version.clone(),
    });
    let _ = state.save();
    version
}

/// Everything derived from the current settings.
pub struct Derived {
    pub hw: HardwareInfo,
    pub series_s: bool,
    pub facts: Facts,
    pub plan: LaunchPlan,
    pub runtime_hash: Option<String>,
    /// What the runtime's `--version` said (none without a runtime exe).
    pub runtime_version: Option<String>,
}

pub fn derive(hw: &HardwareInfo, user: &UserSettings, state: &mut State, hashes: &mut HashCache) -> Derived {
    let facts = Facts::gather(user);
    let plan = profile::plan(hw, user, &facts);
    let series_s = plan.decisions.console == crate::profile::Console::SeriesS;
    let runtime = facts.paths.runtime_exe.clone().filter(|p| p.is_file());
    let runtime_hash = runtime.as_deref().and_then(|p| hashes.get(p));
    let runtime_version = match (&runtime, &runtime_hash) {
        // An exe that says nothing is not judged by it.
        (Some(r), Some(h)) => Some(runtime_version(state, r, h)).filter(|v| !v.is_empty()),
        _ => None,
    };
    Derived {
        hw: hw.clone(),
        series_s,
        facts,
        plan,
        runtime_hash,
        runtime_version,
    }
}

/// Why a launch cannot start now (paths, the runtime), if it cannot.
pub fn launch_blockers(d: &Derived) -> Vec<String> {
    let mut v = Vec::new();
    if d.facts.paths.game_exe.as_ref().is_none_or(|p| !p.is_file()) {
        v.push("game exe not found".into());
    }
    if d.facts.paths.runtime_exe.as_ref().is_none_or(|p| !p.is_file()) {
        v.push(format!("runtime {} not found", crate::settings::RUNTIME_EXE));
    } else if let Some(exe) = d.facts.paths.runtime_exe.as_deref()
        && !d.plan.env.contains_key("REVIVE_SHADER_REPLACE")
        && crate::settings::runtime_shaders(exe).is_none()
    {
        v.push(format!(
            "no shader-replace folder beside {}: extract the whole package into one folder and start revive.exe \
             from there (not from the game folder)",
            exe.display()
        ));
    } else if let Some(ver) = d.runtime_version.as_deref()
        && !crate::settings::is_vx_runtime_version(ver)
    {
        v.push(format!(
            "{} is not the ReVIve runtime (its --version says \"{ver}\")",
            crate::settings::RUNTIME_EXE
        ));
    }
    v
}

fn effective_data_dir(d: &Derived) -> PathBuf {
    d.plan
        .env
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case("REVIVE_DATA_DIR"))
        .and_then(|(_, v)| {
            let trimmed = v.trim().trim_matches('"').trim();
            (!trimmed.is_empty()).then(|| {
                d.plan
                    .workdir
                    .as_deref()
                    .unwrap_or_else(|| Path::new(""))
                    .join(trimmed)
            })
        })
        .unwrap_or_else(|| d.facts.paths.data_dir.clone())
}

fn prepare_launch(d: &Derived) -> anyhow::Result<(PathBuf, PathBuf, Vec<String>)> {
    let mut notes: Vec<String> = Vec::new();
    let program = d
        .plan
        .program
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no runtime exe"))?;
    let data_dir = effective_data_dir(d);
    for dir in [&d.facts.paths.cache_dir, &d.facts.paths.data_dir, &data_dir] {
        std::fs::create_dir_all(dir).map_err(|e| anyhow::anyhow!("creating {}: {e}", dir.display()))?;
    }
    match crate::gamesettings::ensure_clean_vendor_settings(&data_dir, &d.hw, &d.facts, d.series_s) {
        Ok(outcome) => {
            if let Some(summary) = outcome.summary {
                notes.push(summary);
            }
        }
        Err(e) => notes.push(format!("settings.ini not updated: {e}")),
    }
    // The F10 menu in the ReVIve look, unless a look was chosen there.
    match crate::gamesettings::ensure_new_style(&data_dir) {
        Ok(true) => notes.push("menu_style.ini: style = new (the ReVIve look of the menu, F10)".into()),
        Ok(false) => {}
        Err(e) => notes.push(format!("menu_style.ini not written: {e}")),
    }
    let log = state::logs_dir().join(format!("run-{}.log", state::stamp()));
    Ok((program, log, notes))
}

/// Starts the game. Returns the process, its log file and notes.
pub fn start_launch(d: &Derived, wake: Wake) -> anyhow::Result<(Running, PathBuf, Vec<String>)> {
    let (program, log, notes) = prepare_launch(d)?;
    let r = process::spawn(
        Spec {
            program: &program,
            args: &d.plan.args,
            workdir: d.plan.workdir.as_deref(),
            env: &d.plan.env,
            kill_on_close: false,
            log_file: Some(log.clone()),
        },
        wake,
    )?;
    Ok((r, log, notes))
}

/// Starts the game detached so the launcher process can exit immediately.
pub fn start_launch_detached(d: &Derived) -> anyhow::Result<(PathBuf, Vec<String>)> {
    let (program, log, notes) = prepare_launch(d)?;
    process::spawn_detached(Spec {
        program: &program,
        args: &d.plan.args,
        workdir: d.plan.workdir.as_deref(),
        env: &d.plan.env,
        kill_on_close: false,
        log_file: Some(log.clone()),
    })?;
    Ok((log, notes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_launch_seeds_and_sanitizes_settings_ini_in_temp_dirs() {
        let root = std::env::temp_dir().join(format!("rv-session-prep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let data_dir = root.join("data");
        let cache_dir = root.join("cache");
        let rt_dir = root.join("pkg");
        std::fs::create_dir_all(&rt_dir).unwrap();
        let rt_exe = rt_dir.join(crate::settings::RUNTIME_EXE);
        std::fs::write(&rt_exe, b"stub").unwrap();

        let hw = crate::hw::tests::owner_pc();
        let user = UserSettings {
            runtime_exe: Some(rt_exe.clone()),
            game_data_dir: Some(data_dir.clone()),
            game_cache_dir: Some(cache_dir.clone()),
            ..Default::default()
        };
        let mut st = State::default();
        // Pre-seed runtime_probe so derive does not need to spawn the stub binary.
        let hash = state::file_hash(&rt_exe).unwrap();
        st.runtime_probe = Some(RuntimeProbe {
            runtime_hash: hash,
            version: "revive-runtime 1.2.0".into(),
        });
        let mut hashes = HashCache::default();
        let d = derive(&hw, &user, &mut st, &mut hashes);

        // 1. Fresh data_dir: prepare_launch seeds AMD vendor defaults.
        let (_, _, notes) = prepare_launch(&d).unwrap();
        assert!(notes.iter().any(|n| n.contains("initialized built-in AMD defaults")), "{notes:?}");
        let ini = crate::gamesettings::Ini::load(&crate::gamesettings::settings_path(&data_dir));
        assert!(crate::gamesettings::has_revive_stamp(&ini));
        assert_eq!(ini.get("revive_vendor"), Some("amd"));

        // 2. Replace with a poisoned foreign settings.ini: prepare_launch sanitizes and backs up.
        std::fs::write(
            crate::gamesettings::settings_path(&data_dir),
            "[picture]\nupscaler = dlss\nforeign_key = 99\n[untested]\nwater_quality = ultra\n",
        )
        .unwrap();
        let (_, _, notes2) = prepare_launch(&d).unwrap();
        assert!(notes2.iter().any(|n| n.contains("Cleaned copied settings.ini")), "{notes2:?}");
        let cleaned = crate::gamesettings::Ini::load(&crate::gamesettings::settings_path(&data_dir));
        assert_eq!(cleaned.get("foreign_key"), None);
        assert_eq!(cleaned.get("water_quality"), Some("default"));
        assert_eq!(cleaned.get("upscaler"), Some("default"));
        assert_eq!(cleaned.get("revive_vendor"), Some("amd"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
