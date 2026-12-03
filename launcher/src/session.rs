//! Glue shared by the GUI and the CLI modes: settings + hardware -> plan,
//! store key, runtime capabilities, the launch itself.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::hw::HardwareInfo;
use crate::prebuild::{self, Capabilities, State, Step, StoreKey};
use crate::process::{self, Running, Spec, Wake};
use crate::profile::{self, Facts, LaunchPlan};
use crate::settings::UserSettings;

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
        let h = prebuild::file_hash(p)?;
        self.entry = Some((p.to_path_buf(), len, mtime, h.clone()));
        Some(h)
    }
}

pub fn store_key(hw: &HardwareInfo, facts: &Facts, plan: &LaunchPlan, runtime_hash: &str) -> StoreKey {
    let gpu = hw.gpu();
    StoreKey {
        runtime_hash: runtime_hash.to_owned(),
        driver_version: gpu
            .and_then(|g| g.driver_version.clone())
            .unwrap_or_else(|| "unknown".into()),
        adapter: gpu.map_or("default".into(), |g| {
            format!("{} [{:04X}:{:04X}]", g.name, g.vendor_id, g.device_id)
        }),
        cache_dir: facts.paths.effective_cache_dir().display().to_string().to_lowercase(),
        game_exe: facts
            .paths
            .game_exe
            .as_ref()
            .map_or(String::new(), |p| p.display().to_string().to_lowercase()),
        store_env: plan.store_env(),
        console: (plan.console == crate::profile::Console::SeriesS).then(|| plan.console.arg().to_owned()),
    }
}

/// The runtime's pre-build commands, probed once per runtime hash and kept in state.json.
pub fn capabilities(state: &mut State, runtime: &Path, hash: &str) -> Capabilities {
    if let Some(c) = &state.capabilities
        && c.runtime_hash == hash
    {
        return c.clone();
    }
    let c = prebuild::probe_capabilities(runtime, hash);
    state.capabilities = Some(c.clone());
    let _ = state.save();
    c
}

/// Everything derived from the current settings.
pub struct Derived {
    pub facts: Facts,
    pub plan: LaunchPlan,
    pub runtime_hash: Option<String>,
    pub caps: Option<Capabilities>,
    pub key: Option<StoreKey>,
    pub steps: Vec<Step>,
}

pub fn derive(hw: &HardwareInfo, user: &UserSettings, state: &mut State, hashes: &mut HashCache) -> Derived {
    let facts = Facts::gather(user);
    let plan = profile::plan(hw, user, &facts);
    let runtime = facts.paths.runtime_exe.clone().filter(|p| p.is_file());
    let runtime_hash = runtime.as_deref().and_then(|p| hashes.get(p));
    let caps = match (&runtime, &runtime_hash) {
        (Some(r), Some(h)) => Some(capabilities(state, r, h)),
        _ => None,
    };
    let key = runtime_hash.as_deref().map(|h| store_key(hw, &facts, &plan, h));
    let steps = match (&caps, facts.paths.game_dir()) {
        (Some(c), Some(g)) => prebuild::steps(c, &g),
        _ => Vec::new(),
    };
    Derived {
        facts,
        plan,
        runtime_hash,
        caps,
        key,
        steps,
    }
}

/// Why a launch cannot start now (paths), if it cannot.
pub fn launch_blockers(d: &Derived) -> Vec<String> {
    let mut v = Vec::new();
    if d.facts.paths.game_exe.as_ref().is_none_or(|p| !p.is_file()) {
        v.push("game exe not found".into());
    }
    if d.facts.paths.runtime_exe.as_ref().is_none_or(|p| !p.is_file()) {
        v.push("runtime victory.exe not found".into());
    }
    if d.facts.addon.enabled && !d.facts.addon.folder_ok {
        v.push("AMD-NR add-on is on, but its folder has no OptiScaler.dll (turn it off or pick the folder)".into());
    }
    v
}

/// Starts the game. With the AMD-NR add-on on, the isolated run folder is
/// assembled first and its copy of `victory.exe` is started (same working
/// directory and environment). Returns the process, its log file and notes.
pub fn start_launch(d: &Derived, user: &UserSettings, wake: Wake) -> anyhow::Result<(Running, PathBuf, Vec<String>)> {
    let mut notes = Vec::new();
    if d.facts.addon.enabled {
        let runtime = d
            .facts
            .paths
            .runtime_exe
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("no runtime exe"))?;
        let dir = user
            .addon_amdnr_dir
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("no AMD-NR folder set"))?;
        let known = crate::addon::known_dlls();
        anyhow::ensure!(
            crate::addon::available_proxies(&known)
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&user.addon_proxy)),
            "{} is a KnownDLL on this system or not a supported proxy name: pick another",
            user.addon_proxy
        );
        let a = crate::addon::assemble(runtime, dir, &user.addon_proxy, &crate::addon::run_dir())?;
        notes.push(format!(
            "AMD-NR add-on (external, injected): {} ({}; OptiScaler.dll as {}, {} add-on files)",
            a.exe.display(),
            if a.runtime_copied {
                "victory.exe copied"
            } else {
                "victory.exe unchanged"
            },
            user.addon_proxy,
            a.addon_files.len()
        ));
    }
    let program = d
        .plan
        .program
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no runtime exe"))?;
    let log = prebuild::logs_dir().join(format!("run-{}.log", prebuild::stamp()));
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
