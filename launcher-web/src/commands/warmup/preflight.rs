//! Pre-flight driver, power-saver, and dedicated GPU VRAM diagnostics:
//! 1. NVIDIA DRS profile inspection (`0x001ABC0F` shader heap + `0x00198FFF` / `0x00AC8497`
//!    disabled shader disk-cache check) and one-click UAC elevation (`ShellExecuteExW` `runas`)
//!    for `revive-runtime.exe nv-profile --mb <1024|2048> --isolate-dxcache`.
//! 2. Windows Effective Power Mode inspection (`PowerRegisterForEffectivePowerModeNotifications`
//!    in `powrprof.dll`, `GetSystemPowerStatus`, and active power scheme) to catch plugged-in
//!    Windows 11 24H2+ Energy Saver CPU clock throttling.
//! 3. Pre-flight dedicated GPU VRAM usage & top background VRAM-holding processes via Windows
//!    PDH English performance counters (`\GPU Adapter Memory(*)\Dedicated Usage`,
//!    `\GPU Process Memory(*)\Dedicated Usage`, `\GPU Process Memory(*)\Total Committed`),
//!    with a `D3DKMTQueryVideoMemoryInfo` (`gdi32.dll`) fallback when PerfCounters are disabled.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::hw::{self, GpuInfo};
use crate::settings;

/// GPUs under ~7 GiB dedicated VRAM (6 GB class) use a 1024 MiB shader heap to avoid
/// reserving an extra GiB of scarce VRAM/commit; 8 GB+ and unknown cards use 2048 MiB.
pub const NV_HEAP_6GB_CEILING_BYTES: u64 = 7 * hw::GIB;

/// Minimum per-app dedicated VRAM (MiB) worth surfacing in the pre-flight inspector.
pub const MIN_REPORTED_APP_VRAM_MB: u64 = 20;

/// Maximum number of background VRAM-holding apps listed in the UI.
pub const MAX_REPORTED_VRAM_APPS: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NvidiaDrsProbe {
    /// Configured shader heap in MiB (`None` when unset -> driver default 512 MiB).
    pub heap_mb: Option<u32>,
    /// True when NVIDIA's shader disk cache is switched off (`0x00198FFF == 0`) or its
    /// maximum size is set to `0` (`0x00AC8497 == 0`, "Disabled" in NVIDIA Control Panel).
    pub shader_cache_disabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PowerPreflight {
    pub throttled: bool,
    pub kind: &'static str,
    pub effective_mode: Option<i32>,
    pub on_battery: bool,
    pub tone: &'static str,
    pub label: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct VramApp {
    pub name: String,
    pub mb: u64,
    pub processes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VramPreflight {
    pub available: bool,
    pub tone: &'static str,
    pub used_mb: u64,
    pub total_mb: u64,
    pub background_mb: u64,
    pub label: String,
    pub detail: String,
    pub apps: Vec<VramApp>,
}

static NV_CACHE: Mutex<Option<(String, Instant, Option<NvidiaDrsProbe>)>> = Mutex::new(None);
static POWER_CACHE: Mutex<Option<(Instant, PowerPreflight)>> = Mutex::new(None);
static VRAM_CACHE: Mutex<Option<(u32, bool, Instant, VramPreflight)>> = Mutex::new(None);

/// Clears cached NVAPI, power-mode, and VRAM snapshots after UAC `nv-profile` changes or manual re-detection.
pub fn invalidate_caches() {
    if let Ok(mut g) = NV_CACHE.lock() {
        *g = None;
    }
    if let Ok(mut g) = POWER_CACHE.lock() {
        *g = None;
    }
    if let Ok(mut g) = VRAM_CACHE.lock() {
        *g = None;
    }
}

pub fn recommended_nvidia_heap_mb(usable_vram_bytes: u64) -> u32 {
    if usable_vram_bytes > 0 && usable_vram_bytes < NV_HEAP_6GB_CEILING_BYTES {
        1024
    } else {
        2048
    }
}

pub fn nv_profile_args(target_mb: u32) -> String {
    format!("nv-profile --mb {target_mb} --isolate-dxcache")
}

/// Pure builder for the `nv_profile` diagnostics JSON block.
pub fn build_nv_profile_json(
    vendor_id: u32,
    usable_vram_bytes: u64,
    runtime_exe: Option<&Path>,
    probe: Option<NvidiaDrsProbe>,
    can_elevate: bool,
) -> Value {
    if vendor_id != hw::VENDOR_NVIDIA {
        let vendor = match vendor_id {
            hw::VENDOR_AMD => "Not needed (AMD)",
            hw::VENDOR_INTEL => "Not needed (Intel)",
            _ => "Not needed",
        };
        return json!({
            "applicable": false,
            "configured": null,
            "needs_cache_fix": false,
            "mb": null,
            "recommended_mb": null,
            "can_fix": false,
            "shader_cache_disabled": false,
            "shader_cache_warning": null,
            "tone": "ok",
            "label": vendor,
            "detail": "Driver shader-heap override applies to NVIDIA GPUs only",
            "command": null,
        });
    }

    let rec_mb = recommended_nvidia_heap_mb(usable_vram_bytes);
    let cmd_exe = runtime_exe
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| settings::RUNTIME_EXE.to_owned());
    let cmd = format!("{cmd_exe} {}", nv_profile_args(rec_mb));
    let has_runtime = runtime_exe.is_some_and(Path::is_file);
    let cache_off = probe.is_some_and(|p| p.shader_cache_disabled);
    let cache_warning = cache_off.then(|| {
        "NVIDIA Shader Cache Size is Disabled in NVIDIA Control Panel — every start recompiles all shaders from scratch. Apply the ReVIve driver profile to configure an isolated unlimited DXCache automatically, or set Shader Cache Size to Driver Default or 10 GB+.".to_owned()
    });

    match probe {
        Some(p) if p.heap_mb.is_some_and(|mb| mb >= 1024) && !cache_off => {
            let mb = p.heap_mb.unwrap_or(rec_mb);
            json!({
                "applicable": true,
                "configured": true,
                "needs_cache_fix": false,
                "mb": mb,
                "recommended_mb": rec_mb,
                "can_fix": false,
                "shader_cache_disabled": false,
                "shader_cache_warning": null,
                "tone": "ok",
                "label": format!("{mb} MiB active"),
                "detail": "ReVIve driver profile active (prevents 0x887A0005 / 0x887A0006 shader-heap crashes)",
                "command": null,
            })
        }
        Some(p) if p.heap_mb.is_some_and(|mb| mb >= 1024) => {
            let mb = p.heap_mb.unwrap_or(rec_mb);
            json!({
                "applicable": true,
                "configured": false,
                "needs_cache_fix": true,
                "mb": mb,
                "recommended_mb": rec_mb,
                "can_fix": can_elevate && has_runtime,
                "shader_cache_disabled": true,
                "shader_cache_warning": cache_warning,
                "tone": "warn",
                "label": format!("{mb} MiB heap · DXCache off"),
                "detail": format!(
                    "{mb} MiB heap active, but NVIDIA Shader Cache is Disabled — run `{cmd}` as Administrator to enable an isolated DXCache"
                ),
                "command": cmd,
            })
        }
        Some(p) => {
            let current_mb = p.heap_mb.unwrap_or(512);
            let label = if p.heap_mb.is_none() || current_mb == 512 {
                format!("{current_mb} MiB (driver default)")
            } else {
                format!("{current_mb} MiB (under 1024 MiB)")
            };
            json!({
                "applicable": true,
                "configured": false,
                "needs_cache_fix": cache_off,
                "mb": current_mb,
                "recommended_mb": rec_mb,
                "can_fix": can_elevate && has_runtime,
                "shader_cache_disabled": cache_off,
                "shader_cache_warning": cache_warning,
                "tone": "warn",
                "label": label,
                "detail": format!("Run `{cmd}` as Administrator to prevent 0x887A0005 / 0x887A0006 crashes"),
                "command": cmd,
            })
        }
        None => json!({
            "applicable": true,
            "configured": null,
            "needs_cache_fix": false,
            "mb": null,
            "recommended_mb": rec_mb,
            "can_fix": can_elevate && has_runtime,
            "shader_cache_disabled": false,
            "shader_cache_warning": null,
            "tone": "warn",
            "label": format!("Recommend {rec_mb} MiB"),
            "detail": format!("Run `{cmd}` as Administrator on Windows"),
            "command": cmd,
        }),
    }
}

pub fn query_nvidia_drs(runtime_exe: Option<&Path>) -> Option<NvidiaDrsProbe> {
    #[cfg(windows)]
    {
        if hw::on_wine() {
            return None;
        }
        let primary = runtime_exe
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| settings::RUNTIME_EXE.to_owned());
        if let Ok(guard) = NV_CACHE.lock()
            && let Some((cached_exe, at, res)) = guard.as_ref()
            && *cached_exe == primary
            && at.elapsed() < Duration::from_secs(15)
        {
            return *res;
        }
        let mut candidates = vec![primary.clone()];
        for std_exe in [settings::RUNTIME_EXE, settings::RUNTIME_EXE_OLD] {
            if !candidates.iter().any(|c| c.eq_ignore_ascii_case(std_exe)) {
                candidates.push(std_exe.to_owned());
            }
        }
        let res = win::probe_nvapi_drs(&candidates);
        if let Ok(mut guard) = NV_CACHE.lock() {
            *guard = Some((primary, Instant::now(), res));
        }
        res
    }
    #[cfg(not(windows))]
    {
        let _ = runtime_exe;
        None
    }
}

/// Runs `<runtime_exe> nv-profile --mb <target_mb> --isolate-dxcache` via UAC (`ShellExecuteExW` `runas`)
/// and waits for the elevated helper process to finish. Must be called outside the state mutex.
pub fn run_elevated_nv_profile(runtime_exe: &Path, target_mb: u32) -> Result<(), String> {
    if !matches!(target_mb, 1024 | 2048) {
        return Err(format!("Unsupported NVIDIA shader heap size {target_mb} MB (use 1024 or 2048)."));
    }
    if !runtime_exe.is_file() {
        return Err(format!("Runtime executable not found at {}.", runtime_exe.display()));
    }
    #[cfg(windows)]
    {
        if hw::on_wine() {
            return Err("NVIDIA Windows driver profiles are not used under Wine/Proton.".into());
        }
        win::run_elevated_nv_profile(runtime_exe, target_mb)
    }
    #[cfg(not(windows))]
    {
        Err("UAC elevation is only supported on Windows.".into())
    }
}

// ---------------------------------------------------------------------------------------------
// Windows Energy Saver & Power-Plan Throttling Classification

/// Pure classifier matching `$env:TEMP\xiaohu-ref\scripts\launch-checks.ps1` (`Test-EnergySaverHolds`
/// and `Get-EffectivePowerMode`):
/// - `effective_mode`: `0` = Energy Saver, `1` = Best power efficiency, `2` = Balanced,
///   `3..=6` = High / Max performance / Game Mode, `None` = unavailable.
/// - `system_saver_flag`: `SYSTEM_POWER_STATUS.SystemStatusFlag == 1`.
/// - `power_saver_scheme`: active scheme GUID is `a1841308-3541-4fab-bc81-f71556f20b4a` (`Power saver`).
pub fn classify_power_mode(
    effective_mode: Option<i32>,
    on_battery: bool,
    system_saver_flag: bool,
    power_saver_scheme: bool,
) -> PowerPreflight {
    if on_battery {
        return PowerPreflight {
            throttled: true,
            kind: "battery",
            effective_mode,
            on_battery: true,
            tone: "warn",
            label: "On battery power".into(),
            detail: "GPU and CPU power limits are reduced on battery — plug in AC power before playing".into(),
        };
    }
    if effective_mode == Some(0) || system_saver_flag {
        return PowerPreflight {
            throttled: true,
            kind: "energy_saver",
            effective_mode,
            on_battery: false,
            tone: "warn",
            label: "Windows Energy Saver on".into(),
            detail: "Holds CPU clocks down even while plugged in — turn off in Settings > System > Power > Energy saver".into(),
        };
    }
    if effective_mode == Some(1) || power_saver_scheme {
        return PowerPreflight {
            throttled: true,
            kind: "power_saver",
            effective_mode,
            on_battery: false,
            tone: "warn",
            label: "Power efficiency mode".into(),
            detail: "Caps CPU boost clocks — choose Balanced or Best performance in Windows Power settings".into(),
        };
    }
    let label = match effective_mode {
        Some(3..=6) => "Best performance (AC)",
        Some(2) => "Balanced (AC)",
        _ => "AC power · unthrottled",
    };
    PowerPreflight {
        throttled: false,
        kind: "ok",
        effective_mode,
        on_battery: false,
        tone: "ok",
        label: label.into(),
        detail: "No Windows Energy Saver or power-plan CPU throttling detected".into(),
    }
}

pub fn power_preflight_json() -> Value {
    let p = query_power_preflight();
    json!({
        "throttled": p.throttled,
        "kind": p.kind,
        "effective_mode": p.effective_mode,
        "on_battery": p.on_battery,
        "tone": p.tone,
        "label": p.label,
        "detail": p.detail,
    })
}

pub fn query_power_preflight() -> PowerPreflight {
    if let Ok(guard) = POWER_CACHE.lock()
        && let Some((at, cached)) = guard.as_ref()
        && at.elapsed() < Duration::from_secs(3)
    {
        return cached.clone();
    }
    #[cfg(windows)]
    let res = if hw::on_wine() {
        classify_power_mode(None, false, false, false)
    } else {
        win::read_power_preflight()
    };
    #[cfg(not(windows))]
    let res = classify_power_mode(None, false, false, false);

    if let Ok(mut guard) = POWER_CACHE.lock() {
        *guard = Some((Instant::now(), res.clone()));
    }
    res
}

// ---------------------------------------------------------------------------------------------
// Pre-Flight Dedicated GPU VRAM Usage & Background VRAM Hogs

#[derive(Clone, Debug)]
pub struct ProcessRecord {
    pub pid: u32,
    pub parent_pid: u32,
    pub session_id: Option<u32>,
    /// Executable file name (e.g. `chrome.exe` or `chrome`).
    pub exe_name: String,
}

fn normalize_exe_name(raw: &str) -> String {
    let base = raw.rsplit(['\\', '/']).next().unwrap_or(raw).trim();
    if base.is_empty() {
        return String::new();
    }
    let lower = base.to_ascii_lowercase();
    if lower.ends_with(".exe") {
        lower
    } else {
        format!("{lower}.exe")
    }
}

/// Processes belonging to Windows itself, GPU/audio drivers, or ReVIve/game binaries that
/// should never be flagged as closable background VRAM hogs.
pub fn is_system_or_own_process(exe_lower: &str) -> bool {
    let stem = exe_lower.strip_suffix(".exe").unwrap_or(exe_lower);
    if matches!(
        stem,
        "system"
            | "registry"
            | "idle"
            | "secure system"
            | "memory compression"
            | "dwm"
            | "explorer"
            | "csrss"
            | "winlogon"
            | "wininit"
            | "services"
            | "lsass"
            | "smss"
            | "svchost"
            | "sihost"
            | "ctfmon"
            | "fontdrvhost"
            | "audiodg"
            | "taskhostw"
            | "taskmgr"
            | "runtimebroker"
            | "dllhost"
            | "conhost"
            | "openconsole"
            | "applicationframehost"
            | "logonui"
            | "lockapp"
            | "startmenuexperiencehost"
            | "searchhost"
            | "searchapp"
            | "shellexperiencehost"
            | "shellhost"
            | "textinputhost"
            | "systemsettings"
            | "nvcontainer"
            | "nvdisplay.container"
            | "nvidia-smi"
            | "amdrsserv"
            | "amdrssrcext"
            | "radeonsoftware"
            | "atieclxx"
            | "atiesrxx"
            | "amdow"
            | "cncmd"
            | "igcc"
            | "igfxem"
            | "igfxtray"
            | "intelgraphicssoftware"
            | "arccontrol"
            | "msmpeng"
            | "mpdefendercoreservice"
            | "securityhealthsystray"
            | "securityhealthservice"
            | "smartscreen"
            | "revive"
            | "revive-runtime"
            | "victory"
            | "victoryx"
            | "xiaohu"
            | "nxiaohu"
    ) {
        return true;
    }
    let title_stem = crate::settings::GAME_EXE
        .strip_suffix(".exe")
        .unwrap_or(crate::settings::GAME_EXE);
    if stem.eq_ignore_ascii_case(title_stem) {
        return true;
    }
    false
}

/// Parses PDH `\GPU Adapter Memory(*)\Dedicated Usage` items (`luid_0xHHHHHHHH_0xLLLLLLLL_phys_0`)
/// and returns total MiB used on `target_luid` (case-insensitive).
pub fn parse_adapter_vram_counter(items: &[(String, f64)], target_luid: &str) -> Option<u64> {
    let want = target_luid.to_ascii_lowercase();
    let mut sum_mb = 0.0f64;
    let mut matched = false;
    for (name, mb) in items {
        let lower = name.to_ascii_lowercase();
        let Some(rest) = lower.strip_prefix("luid_") else { continue };
        if (rest == want || rest.starts_with(&format!("{want}_"))) && mb.is_finite() && *mb >= 0.0 {
            sum_mb += *mb;
            matched = true;
        }
    }
    matched.then(|| sum_mb.round() as u64)
}

/// Parses PDH `\GPU Process Memory(*)\Dedicated Usage` or `Total Committed` items
/// (`pid_1234_luid_0xHHHHHHHH_0xLLLLLLLL_phys_0`) into `pid -> MiB` for `target_luid`.
pub fn parse_process_vram_counter(items: &[(String, f64)], target_luid: &str) -> HashMap<u32, f64> {
    let want = target_luid.to_ascii_lowercase();
    let needle = format!("_luid_{want}");
    let mut out: HashMap<u32, f64> = HashMap::new();
    for (name, mb) in items {
        if !mb.is_finite() || *mb <= 0.0 {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let Some(after_pid) = lower.strip_prefix("pid_") else { continue };
        let Some((pid_str, tail)) = after_pid.split_once("_luid_") else { continue };
        let Ok(pid) = pid_str.parse::<u32>() else { continue };
        if pid == 0 {
            continue;
        }
        let full_tail = format!("_luid_{tail}");
        if full_tail == needle || full_tail.starts_with(&format!("{needle}_")) {
            *out.entry(pid).or_insert(0.0) += *mb;
        }
    }
    out
}

/// Clamps each process's dedicated usage by its own `Total Committed` (when available) and the
/// adapter's overall `adapter_used_mb` so shared DWM/overlay surfaces are never double-counted,
/// then groups user-session background apps by executable name.
pub fn group_background_vram_apps(
    dedicated_by_pid: &HashMap<u32, f64>,
    committed_by_pid: Option<&HashMap<u32, f64>>,
    adapter_used_mb: u64,
    processes: &[ProcessRecord],
    own_pid: u32,
    own_session: Option<u32>,
) -> Vec<VramApp> {
    let by_pid: HashMap<u32, &ProcessRecord> = processes.iter().map(|p| (p.pid, p)).collect();

    // Exclude our own launcher PID and direct child processes (such as our own WebView2 instances).
    let mut own_tree: HashSet<u32> = HashSet::from([own_pid]);
    for _ in 0..3 {
        let mut added = false;
        for p in processes {
            if own_tree.contains(&p.parent_pid) && own_tree.insert(p.pid) {
                added = true;
            }
        }
        if !added {
            break;
        }
    }

    let cap = adapter_used_mb as f64;
    let mut grouped: BTreeMap<String, (f64, usize)> = BTreeMap::new();
    for (&pid, &raw_mb) in dedicated_by_pid {
        if raw_mb <= 0.0 || own_tree.contains(&pid) {
            continue;
        }
        let Some(proc_rec) = by_pid.get(&pid) else { continue };
        if let (Some(want_sess), Some(proc_sess)) = (own_session, proc_rec.session_id)
            && want_sess != proc_sess
        {
            continue;
        }
        let exe = normalize_exe_name(&proc_rec.exe_name);
        if exe.is_empty() || is_system_or_own_process(&exe) {
            continue;
        }
        let mut mb = raw_mb;
        if let Some(comm) = committed_by_pid.and_then(|m| m.get(&pid)) {
            mb = mb.min(*comm);
        }
        if cap > 0.0 {
            mb = mb.min(cap);
        }
        if mb <= 0.5 {
            continue;
        }
        let entry = grouped.entry(exe).or_insert((0.0, 0));
        entry.0 += mb;
        entry.1 += 1;
    }

    let mut apps: Vec<VramApp> = grouped
        .into_iter()
        .filter_map(|(name, (mb_f, count))| {
            let mut mb = mb_f.round() as u64;
            if adapter_used_mb > 0 {
                mb = mb.min(adapter_used_mb);
            }
            (mb >= MIN_REPORTED_APP_VRAM_MB).then_some(VramApp {
                name,
                mb,
                processes: count,
            })
        })
        .collect();
    apps.sort_by(|a, b| b.mb.cmp(&a.mb).then_with(|| a.name.cmp(&b.name)));
    apps.truncate(MAX_REPORTED_VRAM_APPS);
    apps
}

/// Evaluates dedicated VRAM usage and background VRAM hogs into a ready-to-render summary.
pub fn evaluate_vram_preflight(
    total_mb: u64,
    uma_or_shared: bool,
    used_mb: Option<u64>,
    apps: Vec<VramApp>,
    game_running: bool,
) -> VramPreflight {
    if uma_or_shared || (total_mb > 0 && total_mb < 1024) {
        return VramPreflight {
            available: false,
            tone: "ok",
            used_mb: 0,
            total_mb,
            background_mb: 0,
            label: "Unified / shared memory".into(),
            detail: "Integrated graphics share system RAM dynamically".into(),
            apps: Vec::new(),
        };
    }
    let Some(used_raw) = used_mb else {
        return VramPreflight {
            available: false,
            tone: "ok",
            used_mb: 0,
            total_mb,
            background_mb: 0,
            label: "Not reported".into(),
            detail: "Windows GPU memory counters unavailable on this system".into(),
            apps: Vec::new(),
        };
    };

    let used = if total_mb > 0 { used_raw.min(total_mb) } else { used_raw };
    let background_mb: u64 = apps.iter().map(|a| a.mb).sum::<u64>().min(used.max(1));
    let used_gb = used as f64 / 1024.0;
    let total_gb = total_mb as f64 / 1024.0;
    let label = if total_mb > 0 {
        format!("{used_gb:.1} of {total_gb:.1} GB in use")
    } else {
        format!("{used_gb:.1} GB in use")
    };

    let free_mb = total_mb.saturating_sub(used);
    let hog_warn = !game_running
        && !apps.is_empty()
        && if total_mb > 0 && total_mb < 11_500 {
            background_mb >= 350 || free_mb < 6_500
        } else {
            background_mb >= 1024 || (total_mb > 0 && free_mb < 9_500)
        };

    let top_summary = if apps.is_empty() {
        None
    } else {
        let parts: Vec<String> = apps
            .iter()
            .take(3)
            .map(|a| format!("{} ({} MB)", a.name, super::comma_u64(a.mb)))
            .collect();
        Some(parts.join(", "))
    };

    let (tone, detail) = match (hog_warn, top_summary) {
        (true, Some(list)) => (
            "warn",
            format!("Close heavy GPU apps before launch: {list}"),
        ),
        (false, Some(list)) => (
            "ok",
            format!("Background GPU apps: {list}"),
        ),
        (_, None) if game_running => (
            "ok",
            "Game running — no heavy background GPU apps detected".into(),
        ),
        (_, None) => (
            "ok",
            "No heavy background GPU apps holding VRAM".into(),
        ),
    };

    VramPreflight {
        available: true,
        tone,
        used_mb: used,
        total_mb,
        background_mb,
        label,
        detail,
        apps,
    }
}

pub fn vram_preflight_json(gpu: &GpuInfo, game_running: bool) -> Value {
    let v = query_vram_preflight(gpu, game_running);
    json!({
        "available": v.available,
        "tone": v.tone,
        "used_mb": v.used_mb,
        "total_mb": v.total_mb,
        "background_mb": v.background_mb,
        "label": v.label,
        "detail": v.detail,
        "apps": v.apps,
    })
}

pub fn query_vram_preflight(gpu: &GpuInfo, game_running: bool) -> VramPreflight {
    if let Ok(guard) = VRAM_CACHE.lock()
        && let Some((idx, was_running, at, cached)) = guard.as_ref()
        && *idx == gpu.dxgi_index
        && *was_running == game_running
        && at.elapsed() < Duration::from_secs(3)
    {
        return cached.clone();
    }

    let total_mb = gpu.dedicated_vram >> 20;
    let uma = hw::uma_in_scope(gpu) || (gpu.integrated && total_mb < 1024);
    #[cfg(windows)]
    let res = if uma || hw::on_wine() {
        evaluate_vram_preflight(total_mb, uma, None, Vec::new(), game_running)
    } else {
        win::read_vram_preflight(gpu.dxgi_index, total_mb, game_running)
    };
    #[cfg(not(windows))]
    let res = evaluate_vram_preflight(total_mb, uma, None, Vec::new(), game_running);

    if let Ok(mut guard) = VRAM_CACHE.lock() {
        *guard = Some((gpu.dxgi_index, game_running, Instant::now(), res.clone()));
    }
    res
}

// ---------------------------------------------------------------------------------------------
// Native Win32 Queries (NVAPI DRS, PowrProf, PDH, D3DKMT, Toolhelp32, ShellExecuteExW)

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::{CStr, c_char, c_void};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
    };
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{PCWSTR, w};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, proc_name: *const c_char) -> *mut c_void;
        fn GetSystemPowerStatus(status: *mut SystemPowerStatus) -> i32;
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
        fn CreateToolhelp32Snapshot(flags: u32, th32_process_id: u32) -> *mut c_void;
        fn Process32FirstW(snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
        fn ProcessIdToSessionId(process_id: u32, session_id: *mut u32) -> i32;
    }

    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

    fn load_sys32(dll: &str) -> Option<*mut c_void> {
        let wide: Vec<u16> = dll.encode_utf16().chain([0]).collect();
        // SAFETY: System32-restricted dynamic load of a known Windows/driver DLL.
        let m = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        (!m.is_null()).then_some(m)
    }

    fn proc_addr(module: *mut c_void, symbol: &CStr) -> Option<*mut c_void> {
        // SAFETY: `symbol` is a valid NUL-terminated C string and `module` is a loaded module handle.
        let p = unsafe { GetProcAddress(module, symbol.as_ptr()) };
        (!p.is_null()).then_some(p)
    }

    // --- 1. NVAPI DRS (Shader Heap + Global/App Shader Disk Cache) ---

    pub fn probe_nvapi_drs(exes: &[String]) -> Option<NvidiaDrsProbe> {
        const SHADER_HEAP_SETTING: u32 = 0x001A_BC0F;
        const SHADER_DISK_CACHE_SETTING: u32 = 0x0019_8FFF;
        const SHADER_DISK_CACHE_MAX_SIZE_SETTING: u32 = 0x00AC_8497;
        const NVDRS_DWORD_TYPE: u32 = 0;
        const UNICODE_LEN: usize = 2048;

        #[repr(C)]
        struct Application {
            version: u32,
            is_predefined: u32,
            app_name: [u16; UNICODE_LEN],
            friendly_name: [u16; UNICODE_LEN],
            launcher: [u16; UNICODE_LEN],
        }

        #[repr(C)]
        struct Setting {
            version: u32,
            name: [u16; UNICODE_LEN],
            id: u32,
            kind: u32,
            location: u32,
            is_current_predefined: u32,
            is_predefined_valid: u32,
            predefined: [u8; 4100],
            current: [u8; 4100],
        }

        const _: () = assert!(size_of::<Application>() == 12296);
        const _: () = assert!(size_of::<Setting>() == 12320);

        let module = load_sys32("nvapi64.dll")?;
        let qi = proc_addr(module, c"nvapi_QueryInterface")?;
        type Qi = unsafe extern "C" fn(u32) -> *mut c_void;
        let query: Qi = unsafe { std::mem::transmute(qi) };
        let get = |id: u32| -> Option<*mut c_void> {
            let p = unsafe { query(id) };
            (!p.is_null()).then_some(p)
        };

        let init: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(get(0x0150_E828)?) };
        if unsafe { init() } != 0 {
            return None;
        }
        let create_session: unsafe extern "C" fn(*mut *mut c_void) -> i32 =
            unsafe { std::mem::transmute(get(0x0694_D52E)?) };
        let destroy_session: unsafe extern "C" fn(*mut c_void) -> i32 =
            unsafe { std::mem::transmute(get(0xDAD9_CFF8)?) };
        let load_settings: unsafe extern "C" fn(*mut c_void) -> i32 =
            unsafe { std::mem::transmute(get(0x375D_BD6B)?) };
        let find_app: unsafe extern "C" fn(*mut c_void, *const u16, *mut *mut c_void, *mut Application) -> i32 =
            unsafe { std::mem::transmute(get(0xEEE5_66B2)?) };
        let get_setting: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut Setting) -> i32 =
            unsafe { std::mem::transmute(get(0x73BF_8338)?) };
        let get_global_profile: Option<unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32> =
            get(0x617B_FF9F).map(|f| unsafe { std::mem::transmute(f) });

        let mut session: *mut c_void = std::ptr::null_mut();
        if unsafe { create_session(&mut session) } != 0 || session.is_null() {
            return None;
        }
        struct DrsGuard(*mut c_void, unsafe extern "C" fn(*mut c_void) -> i32);
        impl Drop for DrsGuard {
            fn drop(&mut self) {
                unsafe { (self.1)(self.0) };
            }
        }
        let _guard = DrsGuard(session, destroy_session);
        if unsafe { load_settings(session) } != 0 {
            return None;
        }

        let read_dword = |profile: *mut c_void, setting_id: u32| -> Option<u32> {
            if profile.is_null() {
                return None;
            }
            // SAFETY: POD zeroed struct with version 1 header.
            let mut setting: Box<Setting> = unsafe { Box::new(std::mem::zeroed()) };
            setting.version = (size_of::<Setting>() as u32) | (1 << 16);
            if unsafe { get_setting(session, profile, setting_id, &mut *setting) } == 0
                && setting.kind == NVDRS_DWORD_TYPE
            {
                Some(u32::from_le_bytes(setting.current[..4].try_into().unwrap_or([0; 4])))
            } else {
                None
            }
        };

        let mut matched_profile: *mut c_void = std::ptr::null_mut();
        let mut heap_mb: Option<u32> = None;

        for exe in exes {
            let mut name = Box::new([0u16; UNICODE_LEN]);
            for (slot, ch) in name.iter_mut().take(UNICODE_LEN - 1).zip(exe.encode_utf16()) {
                *slot = ch;
            }
            let mut profile: *mut c_void = std::ptr::null_mut();
            // SAFETY: POD zeroed struct with version 1 header.
            let mut app: Box<Application> = unsafe { Box::new(std::mem::zeroed()) };
            app.version = (size_of::<Application>() as u32) | (1 << 16);
            if unsafe { find_app(session, name.as_ptr(), &mut profile, &mut *app) } == 0 && !profile.is_null() {
                if matched_profile.is_null() {
                    matched_profile = profile;
                }
                if let Some(bytes) = read_dword(profile, SHADER_HEAP_SETTING) {
                    heap_mb = Some((((bytes as u64) + (1 << 19)) >> 20) as u32);
                    matched_profile = profile;
                    break;
                }
            }
        }

        let mut global_profile: *mut c_void = std::ptr::null_mut();
        if let Some(get_global) = get_global_profile {
            let _ = unsafe { get_global(session, &mut global_profile) };
        }

        let cache_on = read_dword(matched_profile, SHADER_DISK_CACHE_SETTING)
            .or_else(|| read_dword(global_profile, SHADER_DISK_CACHE_SETTING));
        let cache_cap = read_dword(matched_profile, SHADER_DISK_CACHE_MAX_SIZE_SETTING)
            .or_else(|| read_dword(global_profile, SHADER_DISK_CACHE_MAX_SIZE_SETTING));
        let shader_cache_disabled = cache_on == Some(0) || cache_cap == Some(0);

        Some(NvidiaDrsProbe {
            heap_mb,
            shader_cache_disabled,
        })
    }

    pub fn run_elevated_nv_profile(runtime_exe: &Path, target_mb: u32) -> Result<(), String> {
        let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
        let args = super::nv_profile_args(target_mb);
        let file_w = wide(&runtime_exe.to_string_lossy());
        let params_w = wide(&args);
        let dir_w = runtime_exe
            .parent()
            .map(|d| wide(&d.to_string_lossy()))
            .unwrap_or_else(|| vec![0]);

        let mut sei = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file_w.as_ptr()),
            lpParameters: PCWSTR(params_w.as_ptr()),
            lpDirectory: if dir_w.len() > 1 { PCWSTR(dir_w.as_ptr()) } else { PCWSTR::null() },
            nShow: SW_HIDE.0,
            ..Default::default()
        };

        // SAFETY: all UTF-16 buffers outlive `ShellExecuteExW`; `sei` is properly sized.
        if let Err(e) = unsafe { ShellExecuteExW(&mut sei) } {
            // HRESULT_FROM_WIN32(ERROR_CANCELLED = 1223) == 0x800704C7.
            if (e.code().0 as u32) == 0x8007_04C7 {
                return Err("Administrator permission (UAC) was cancelled. NVIDIA shader heap was not changed.".into());
            }
            return Err(format!("Could not launch elevated nv-profile: {e}"));
        }

        if sei.hProcess.is_invalid() {
            return Ok(());
        }
        struct ProcHandle(HANDLE);
        impl Drop for ProcHandle {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
        let proc_guard = ProcHandle(sei.hProcess);
        // SAFETY: valid process handle returned by `SEE_MASK_NOCLOSEPROCESS`.
        let wait_rc = unsafe { WaitForSingleObject(proc_guard.0, 30_000) };
        if wait_rc.0 != 0 {
            return Err("Timed out waiting for elevated nv-profile to complete.".into());
        }
        let mut exit_code: u32 = 1;
        if unsafe { GetExitCodeProcess(proc_guard.0, &mut exit_code) }.is_ok() && exit_code != 0 {
            return Err(format!(
                "{} {args} exited with code {exit_code}.",
                runtime_exe
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| settings::RUNTIME_EXE.to_owned())
            ));
        }
        Ok(())
    }

    // --- 2. Windows Effective Power Mode (PowrProf + Kernel32) ---

    #[repr(C)]
    struct SystemPowerStatus {
        ac_line_status: u8,
        battery_flag: u8,
        battery_life_percent: u8,
        system_status_flag: u8,
        battery_life_time: u32,
        battery_full_life_time: u32,
    }
    const _: () = assert!(size_of::<SystemPowerStatus>() == 12);

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct RawGuid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const GUID_MIN_POWER_SAVINGS: RawGuid = RawGuid {
        data1: 0xa184_1308,
        data2: 0x3541,
        data3: 0x4fab,
        data4: [0xbc, 0x81, 0xf7, 0x15, 0x56, 0xf2, 0x0b, 0x4a],
    };

    static EFFECTIVE_MODE: AtomicI32 = AtomicI32::new(-1);
    static EFFECTIVE_SIGNAL: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();

    unsafe extern "system" fn effective_power_callback(mode: i32, _context: *mut c_void) {
        EFFECTIVE_MODE.store(mode, Ordering::Release);
        if let Some((lock, cvar)) = EFFECTIVE_SIGNAL.get()
            && let Ok(mut notified) = lock.lock()
        {
            *notified = true;
            cvar.notify_all();
        }
    }

    fn effective_power_mode() -> Option<i32> {
        static REGISTERED: OnceLock<bool> = OnceLock::new();
        let ok = *REGISTERED.get_or_init(|| {
            let Some(powrprof) = load_sys32("powrprof.dll") else {
                return false;
            };
            let Some(reg) = proc_addr(powrprof, c"PowerRegisterForEffectivePowerModeNotifications") else {
                return false;
            };
            type RegisterFn = unsafe extern "system" fn(
                u32,
                unsafe extern "system" fn(i32, *mut c_void),
                *mut c_void,
                *mut *mut c_void,
            ) -> i32;
            let register: RegisterFn = unsafe { std::mem::transmute(reg) };
            let (lock, cvar) = EFFECTIVE_SIGNAL.get_or_init(|| (Mutex::new(false), Condvar::new()));
            let mut handle: *mut c_void = std::ptr::null_mut();
            // Keep the subscription alive for the process lifetime so Windows updates EFFECTIVE_MODE
            // immediately whenever the user toggles Energy Saver in Quick Settings.
            let mut hr = unsafe { register(2, effective_power_callback, std::ptr::null_mut(), &mut handle) };
            if hr < 0 {
                hr = unsafe { register(1, effective_power_callback, std::ptr::null_mut(), &mut handle) };
            }
            if hr < 0 {
                return false;
            }
            if let Ok(guard) = lock.lock() {
                let _ = cvar.wait_timeout_while(guard, Duration::from_millis(180), |ready| !*ready);
            }
            true
        });
        if !ok {
            return None;
        }
        let mode = EFFECTIVE_MODE.load(Ordering::Acquire);
        (mode >= 0).then_some(mode)
    }

    fn is_power_saver_scheme_active() -> bool {
        let Some(powrprof) = load_sys32("powrprof.dll") else {
            return false;
        };
        let Some(sym) = proc_addr(powrprof, c"PowerGetActiveScheme") else {
            return false;
        };
        type GetSchemeFn = unsafe extern "system" fn(*mut c_void, *mut *mut RawGuid) -> u32;
        let get_scheme: GetSchemeFn = unsafe { std::mem::transmute(sym) };
        let mut guid_ptr: *mut RawGuid = std::ptr::null_mut();
        if unsafe { get_scheme(std::ptr::null_mut(), &mut guid_ptr) } != 0 || guid_ptr.is_null() {
            return false;
        }
        // SAFETY: PowerGetActiveScheme allocated a GUID via LocalAlloc.
        let guid = unsafe { *guid_ptr };
        unsafe {
            let _ = LocalFree(guid_ptr.cast());
        }
        guid == GUID_MIN_POWER_SAVINGS
    }

    pub fn read_power_preflight() -> PowerPreflight {
        // SAFETY: POD struct initialized to zero.
        let mut sps: SystemPowerStatus = unsafe { std::mem::zeroed() };
        let (on_battery, saver_flag) = if unsafe { GetSystemPowerStatus(&mut sps) } != 0 {
            let batt = sps.ac_line_status == 0 && (sps.battery_flag & 128) == 0 && sps.battery_flag != 255;
            (batt, sps.system_status_flag == 1)
        } else {
            (false, false)
        };
        let eff = effective_power_mode();
        let scheme_saver = !on_battery && is_power_saver_scheme_active();
        classify_power_mode(eff, on_battery, saver_flag, scheme_saver)
    }

    // --- 3. Dedicated GPU VRAM Usage (DXGI LUID + PDH English Counters + D3DKMT Fallback) ---

    #[repr(C)]
    struct PdhCounterValue {
        status: u32,
        large: i64,
    }

    #[repr(C)]
    struct PdhCounterItemW {
        name: *const u16,
        value: PdhCounterValue,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<PdhCounterValue>() == 16);
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<PdhCounterItemW>() == 24);

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<ProcessEntry32W>() == 568);

    #[repr(C)]
    struct D3dkmtOpenAdapterFromLuid {
        adapter_luid: LUID,
        h_adapter: u32,
    }
    const _: () = assert!(size_of::<D3dkmtOpenAdapterFromLuid>() == 12);

    #[repr(C)]
    struct D3dkmtCloseAdapter {
        h_adapter: u32,
    }
    const _: () = assert!(size_of::<D3dkmtCloseAdapter>() == 4);

    #[repr(C)]
    struct D3dkmtQueryVideoMemoryInfo {
        h_process: *mut c_void,
        h_adapter: u32,
        memory_segment_group: u32,
        budget: u64,
        current_usage: u64,
        current_reservation: u64,
        available_for_reservation: u64,
        physical_adapter_index: u32,
    }
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<D3dkmtQueryVideoMemoryInfo>() == 56);

    fn adapter_luid(dxgi_index: u32) -> Option<LUID> {
        // SAFETY: plain DXGI factory and adapter descriptor read.
        unsafe {
            let factory = CreateDXGIFactory1::<IDXGIFactory1>().ok()?;
            let adapter = factory.EnumAdapters1(dxgi_index).ok()?;
            let desc = adapter.GetDesc1().ok()?;
            Some(desc.AdapterLuid)
        }
    }

    fn read_pdh_counter(path: &str) -> Option<Vec<(String, f64)>> {
        const PDH_FMT_LARGE: u32 = 0x0000_0400;
        const PDH_MORE_DATA: u32 = 0x8000_07D2;

        let pdh = load_sys32("pdh.dll")?;
        // SAFETY: valid exported function signatures in Windows pdh.dll.
        let open_q: unsafe extern "system" fn(*const u16, usize, *mut *mut c_void) -> u32 =
            unsafe { std::mem::transmute(proc_addr(pdh, c"PdhOpenQueryW")?) };
        let add_en: unsafe extern "system" fn(*mut c_void, *const u16, usize, *mut *mut c_void) -> u32 =
            unsafe { std::mem::transmute(proc_addr(pdh, c"PdhAddEnglishCounterW")?) };
        let collect: unsafe extern "system" fn(*mut c_void) -> u32 =
            unsafe { std::mem::transmute(proc_addr(pdh, c"PdhCollectQueryData")?) };
        let get_arr: unsafe extern "system" fn(
            *mut c_void,
            u32,
            *mut u32,
            *mut u32,
            *mut PdhCounterItemW,
        ) -> u32 = unsafe {
            std::mem::transmute(proc_addr(pdh, c"PdhGetFormattedCounterArrayW")?)
        };
        let close_q: unsafe extern "system" fn(*mut c_void) -> u32 =
            unsafe { std::mem::transmute(proc_addr(pdh, c"PdhCloseQuery")?) };

        let mut query: *mut c_void = std::ptr::null_mut();
        if unsafe { open_q(std::ptr::null(), 0, &mut query) } != 0 || query.is_null() {
            return None;
        }
        struct QueryGuard(*mut c_void, unsafe extern "system" fn(*mut c_void) -> u32);
        impl Drop for QueryGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = (self.1)(self.0);
                }
            }
        }
        let _guard = QueryGuard(query, close_q);

        let wide_path: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut counter: *mut c_void = std::ptr::null_mut();
        if unsafe { add_en(query, wide_path.as_ptr(), 0, &mut counter) } != 0
            || unsafe { collect(query) } != 0
        {
            return None;
        }

        let mut bytes: u32 = 0;
        let mut count: u32 = 0;
        let status = unsafe { get_arr(counter, PDH_FMT_LARGE, &mut bytes, &mut count, std::ptr::null_mut()) };
        if status != PDH_MORE_DATA || bytes == 0 || count == 0 {
            return None;
        }

        let elem = size_of::<PdhCounterItemW>();
        let mut buf: Vec<u64> = vec![0u64; (bytes as usize).div_ceil(8) + 8];
        let ptr = buf.as_mut_ptr().cast::<PdhCounterItemW>();
        let mut bytes_cap = (buf.len() * 8) as u32;
        if unsafe { get_arr(counter, PDH_FMT_LARGE, &mut bytes_cap, &mut count, ptr) } != 0 {
            return None;
        }

        let max_items = (bytes_cap as usize) / elem;
        let n = (count as usize).min(max_items);
        let mut items = Vec::with_capacity(n);
        for i in 0..n {
            // SAFETY: `i < n <= max_items` within `buf`, and strings live inside the trailing part of `buf`.
            let it = unsafe { &*ptr.add(i) };
            if it.value.status <= 1 && !it.name.is_null() {
                let mut len = 0usize;
                while len < 512 && unsafe { *it.name.add(len) } != 0 {
                    len += 1;
                }
                let slice = unsafe { std::slice::from_raw_parts(it.name, len) };
                let name = String::from_utf16_lossy(slice);
                let mb = (it.value.large.max(0) as f64) / (1024.0 * 1024.0);
                items.push((name, mb));
            }
        }
        Some(items)
    }

    fn snapshot_processes() -> (Vec<ProcessRecord>, u32, Option<u32>) {
        const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
        let own_pid = std::process::id();
        let mut own_sess = 0u32;
        let own_session = (unsafe { ProcessIdToSessionId(own_pid, &mut own_sess) } != 0).then_some(own_sess);

        // SAFETY: standard Toolhelp32 process snapshot.
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap.is_null() || snap == (-1isize as *mut c_void) {
            return (Vec::new(), own_pid, own_session);
        }
        struct SnapGuard(*mut c_void);
        impl Drop for SnapGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseHandle(HANDLE(self.0));
                }
            }
        }
        let _guard = SnapGuard(snap);

        let mut list = Vec::new();
        // SAFETY: POD zeroed struct with `dw_size` set.
        let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
        entry.dw_size = size_of::<ProcessEntry32W>() as u32;
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) } != 0;
        while ok {
            let end = entry
                .sz_exe_file
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.sz_exe_file.len());
            let exe_name = String::from_utf16_lossy(&entry.sz_exe_file[..end]);
            let mut sess = 0u32;
            let session_id = if entry.th32_process_id != 0
                && unsafe { ProcessIdToSessionId(entry.th32_process_id, &mut sess) } != 0
            {
                Some(sess)
            } else {
                None
            };
            list.push(ProcessRecord {
                pid: entry.th32_process_id,
                parent_pid: entry.th32_parent_process_id,
                session_id,
                exe_name,
            });
            ok = unsafe { Process32NextW(snap, &mut entry) } != 0;
        }
        (list, own_pid, own_session)
    }

    /// Fallback via `gdi32.dll` `D3DKMTOpenAdapterFromLuid` + `D3DKMTQueryVideoMemoryInfo` when
    /// Windows Performance Counters are disabled or unavailable.
    fn fallback_d3dkmt_vram(
        luid: LUID,
        processes: &[ProcessRecord],
        own_session: Option<u32>,
    ) -> Option<(u64, HashMap<u32, f64>)> {
        const D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL: u32 = 0;

        let gdi32 = load_sys32("gdi32.dll")?;
        // SAFETY: valid exported D3DKMT thunk signatures in Windows gdi32.dll.
        let open_luid: unsafe extern "system" fn(*mut D3dkmtOpenAdapterFromLuid) -> i32 =
            unsafe { std::mem::transmute(proc_addr(gdi32, c"D3DKMTOpenAdapterFromLuid")?) };
        let query_mem: unsafe extern "system" fn(*mut D3dkmtQueryVideoMemoryInfo) -> i32 =
            unsafe { std::mem::transmute(proc_addr(gdi32, c"D3DKMTQueryVideoMemoryInfo")?) };
        let close_ad: unsafe extern "system" fn(*const D3dkmtCloseAdapter) -> i32 =
            unsafe { std::mem::transmute(proc_addr(gdi32, c"D3DKMTCloseAdapter")?) };

        let mut open = D3dkmtOpenAdapterFromLuid {
            adapter_luid: luid,
            h_adapter: 0,
        };
        if unsafe { open_luid(&mut open) } != 0 || open.h_adapter == 0 {
            return None;
        }
        struct KmtGuard(u32, unsafe extern "system" fn(*const D3dkmtCloseAdapter) -> i32);
        impl Drop for KmtGuard {
            fn drop(&mut self) {
                let close = D3dkmtCloseAdapter { h_adapter: self.0 };
                unsafe {
                    let _ = (self.1)(&close);
                }
            }
        }
        let _guard = KmtGuard(open.h_adapter, close_ad);

        let mut by_pid: HashMap<u32, f64> = HashMap::new();
        let mut total_bytes: u64 = 0;
        for p in processes {
            if p.pid <= 4 {
                continue;
            }
            if let (Some(want), Some(got)) = (own_session, p.session_id)
                && want != got
            {
                continue;
            }
            // SAFETY: read-only limited process handle closed immediately below.
            let Ok(h_proc) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, p.pid) }) else {
                continue;
            };
            let mut q = D3dkmtQueryVideoMemoryInfo {
                h_process: h_proc.0,
                h_adapter: open.h_adapter,
                memory_segment_group: D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL,
                budget: 0,
                current_usage: 0,
                current_reservation: 0,
                available_for_reservation: 0,
                physical_adapter_index: 0,
            };
            let status = unsafe { query_mem(&mut q) };
            unsafe {
                let _ = CloseHandle(h_proc);
            }
            if status == 0 && q.current_usage > 0 {
                total_bytes = total_bytes.saturating_add(q.current_usage);
                by_pid.insert(p.pid, q.current_usage as f64 / (1024.0 * 1024.0));
            }
        }
        Some((total_bytes >> 20, by_pid))
    }

    pub fn read_vram_preflight(dxgi_index: u32, total_mb: u64, game_running: bool) -> VramPreflight {
        let Some(luid) = adapter_luid(dxgi_index) else {
            return evaluate_vram_preflight(total_mb, false, None, Vec::new(), game_running);
        };
        let luid_text = format!("0x{:08x}_0x{:08x}", luid.HighPart as u32, luid.LowPart);
        let (processes, own_pid, own_session) = snapshot_processes();

        // Primary path: Windows PDH English GPU counters (matches xiaohu-ref graphics-memory.ps1).
        if let Some(adapter_rows) = read_pdh_counter(r"\GPU Adapter Memory(*)\Dedicated Usage")
            && let Some(used_mb) = parse_adapter_vram_counter(&adapter_rows, &luid_text)
            && let Some(proc_rows) = read_pdh_counter(r"\GPU Process Memory(*)\Dedicated Usage")
        {
            let dedicated = parse_process_vram_counter(&proc_rows, &luid_text);
            let committed = read_pdh_counter(r"\GPU Process Memory(*)\Total Committed")
                .map(|rows| parse_process_vram_counter(&rows, &luid_text));
            let apps = group_background_vram_apps(
                &dedicated,
                committed.as_ref(),
                used_mb,
                &processes,
                own_pid,
                own_session,
            );
            return evaluate_vram_preflight(total_mb, false, Some(used_mb), apps, game_running);
        }

        // Fallback path: D3DKMTQueryVideoMemoryInfo per user-session process.
        if let Some((used_mb, dedicated)) = fallback_d3dkmt_vram(luid, &processes, own_session) {
            let apps = group_background_vram_apps(
                &dedicated,
                None,
                used_mb.max(total_mb),
                &processes,
                own_pid,
                own_session,
            );
            return evaluate_vram_preflight(total_mb, false, Some(used_mb), apps, game_running);
        }

        evaluate_vram_preflight(total_mb, false, None, Vec::new(), game_running)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommended_nv_heap_gives_2048_for_8gb_and_12gb_cards_and_1024_for_6gb() {
        assert_eq!(recommended_nvidia_heap_mb(6 * hw::GIB), 1024);
        assert_eq!(recommended_nvidia_heap_mb(8 * hw::GIB), 2048);
        assert_eq!(recommended_nvidia_heap_mb(10 * hw::GIB), 2048);
        assert_eq!(recommended_nvidia_heap_mb(12 * hw::GIB), 2048);
        assert_eq!(recommended_nvidia_heap_mb(0), 2048);
    }

    #[test]
    fn nv_profile_json_flags_default_512mb_heap_and_disabled_shader_cache() {
        let exe = std::env::current_exe().unwrap();
        // Default 512 MiB on RTX 3080 Ti (12 GiB): warns and offers 2048 MB one-click fix.
        let v = build_nv_profile_json(
            hw::VENDOR_NVIDIA,
            12 * hw::GIB,
            Some(&exe),
            Some(NvidiaDrsProbe {
                heap_mb: None,
                shader_cache_disabled: false,
            }),
            true,
        );
        assert_eq!(nv_profile_args(2048), "nv-profile --mb 2048 --isolate-dxcache");
        assert_eq!(nv_profile_args(1024), "nv-profile --mb 1024 --isolate-dxcache");

        assert_eq!(v["applicable"], true);
        assert_eq!(v["configured"], false);
        assert_eq!(v["needs_cache_fix"], false);
        assert_eq!(v["mb"], 512);
        assert_eq!(v["recommended_mb"], 2048);
        assert_eq!(v["can_fix"], true);
        assert_eq!(v["tone"], "warn");
        assert!(v["command"].as_str().unwrap().ends_with("nv-profile --mb 2048 --isolate-dxcache"));

        // Configured 2048 MiB with shader cache enabled: ok.
        let ok_v = build_nv_profile_json(
            hw::VENDOR_NVIDIA,
            12 * hw::GIB,
            Some(&exe),
            Some(NvidiaDrsProbe {
                heap_mb: Some(2048),
                shader_cache_disabled: false,
            }),
            true,
        );
        assert_eq!(ok_v["configured"], true);
        assert_eq!(ok_v["needs_cache_fix"], false);
        assert_eq!(ok_v["tone"], "ok");
        assert_eq!(ok_v["can_fix"], false);
        assert!(ok_v["shader_cache_warning"].is_null());

        // Configured 2048 MiB, but NVIDIA global Shader Cache Size = Disabled: warns and offers one-click fix!
        let off_v = build_nv_profile_json(
            hw::VENDOR_NVIDIA,
            12 * hw::GIB,
            Some(&exe),
            Some(NvidiaDrsProbe {
                heap_mb: Some(2048),
                shader_cache_disabled: true,
            }),
            true,
        );
        assert_eq!(off_v["configured"], false);
        assert_eq!(off_v["needs_cache_fix"], true);
        assert_eq!(off_v["can_fix"], true);
        assert_eq!(off_v["shader_cache_disabled"], true);
        assert_eq!(off_v["tone"], "warn");
        assert!(off_v["shader_cache_warning"].as_str().unwrap().contains("Disabled"));
        assert!(off_v["command"].as_str().unwrap().ends_with("nv-profile --mb 2048 --isolate-dxcache"));

        // Without UAC elevation capability or runtime exe, can_fix is false even when cache is disabled.
        let off_no_elev = build_nv_profile_json(
            hw::VENDOR_NVIDIA,
            6 * hw::GIB,
            Some(&exe),
            Some(NvidiaDrsProbe {
                heap_mb: Some(1024),
                shader_cache_disabled: true,
            }),
            false,
        );
        assert_eq!(off_no_elev["configured"], false);
        assert_eq!(off_no_elev["needs_cache_fix"], true);
        assert_eq!(off_no_elev["can_fix"], false);
        assert!(off_no_elev["command"].as_str().unwrap().ends_with("nv-profile --mb 1024 --isolate-dxcache"));

        // AMD GPU: not needed.
        let amd = build_nv_profile_json(hw::VENDOR_AMD, 16 * hw::GIB, Some(&exe), None, true);
        assert_eq!(amd["applicable"], false);
        assert_eq!(amd["needs_cache_fix"], false);
        assert_eq!(amd["tone"], "ok");
    }

    #[test]
    fn power_classifier_catches_plugged_in_energy_saver_power_saver_and_battery() {
        let es = classify_power_mode(Some(0), false, false, false);
        assert!(es.throttled);
        assert_eq!(es.kind, "energy_saver");
        assert_eq!(es.tone, "warn");
        assert!(es.label.contains("Energy Saver"));

        let ps = classify_power_mode(Some(1), false, false, false);
        assert!(ps.throttled);
        assert_eq!(ps.kind, "power_saver");
        assert_eq!(ps.tone, "warn");

        let scheme = classify_power_mode(Some(2), false, false, true);
        assert!(scheme.throttled);
        assert_eq!(scheme.kind, "power_saver");

        let batt = classify_power_mode(Some(2), true, false, false);
        assert!(batt.throttled);
        assert_eq!(batt.kind, "battery");

        let bal = classify_power_mode(Some(2), false, false, false);
        assert!(!bal.throttled);
        assert_eq!(bal.kind, "ok");
        assert_eq!(bal.tone, "ok");

        let perf = classify_power_mode(Some(4), false, false, false);
        assert!(!perf.throttled);
        assert_eq!(perf.label, "Best performance (AC)");
    }

    #[test]
    fn pdh_vram_counters_clamp_shared_surfaces_and_exclude_system_and_launcher_tree() {
        let luid = "0x00000000_0x00012a4b";
        let adapter_items = vec![
            (format!("luid_{luid}_phys_0"), 2200.4),
            (format!("luid_{luid}_phys_1"), 199.6),
            ("luid_0x00000000_0x00099999_phys_0".to_owned(), 800.0),
        ];
        assert_eq!(parse_adapter_vram_counter(&adapter_items, luid), Some(2400));

        let proc_dedicated = parse_process_vram_counter(
            &[
                (format!("pid_100_luid_{luid}_phys_0"), 600.0),  // dwm.exe (system -> excluded)
                (format!("pid_200_luid_{luid}_phys_0"), 500.0),  // launcher own pid -> excluded
                (format!("pid_201_luid_{luid}_phys_0"), 300.0),  // child msedgewebview2 -> excluded
                (format!("pid_300_luid_{luid}_phys_0"), 480.0),  // chrome tab 1
                (format!("pid_301_luid_{luid}_phys_0"), 420.0),  // chrome tab 2
                (format!("pid_400_luid_{luid}_phys_0"), 9500.0), // overlay sharing buffers (clamped by committed 260)
                (format!("pid_500_luid_{luid}_phys_0"), 350.0),  // other session -> excluded
            ],
            luid,
        );
        let proc_committed = parse_process_vram_counter(
            &[
                (format!("pid_300_luid_{luid}_phys_0"), 500.0),
                (format!("pid_301_luid_{luid}_phys_0"), 450.0),
                (format!("pid_400_luid_{luid}_phys_0"), 260.0),
            ],
            luid,
        );

        let procs = vec![
            ProcessRecord { pid: 100, parent_pid: 4, session_id: Some(1), exe_name: "dwm.exe".into() },
            ProcessRecord { pid: 200, parent_pid: 100, session_id: Some(1), exe_name: "revive.exe".into() },
            ProcessRecord { pid: 201, parent_pid: 200, session_id: Some(1), exe_name: "msedgewebview2.exe".into() },
            ProcessRecord { pid: 300, parent_pid: 100, session_id: Some(1), exe_name: "chrome.exe".into() },
            ProcessRecord { pid: 301, parent_pid: 300, session_id: Some(1), exe_name: "CHROME.EXE".into() },
            ProcessRecord { pid: 400, parent_pid: 100, session_id: Some(1), exe_name: "nvsphelper64.exe".into() },
            ProcessRecord { pid: 500, parent_pid: 4, session_id: Some(2), exe_name: "discord.exe".into() },
        ];

        let apps = group_background_vram_apps(
            &proc_dedicated,
            Some(&proc_committed),
            2400,
            &procs,
            200,
            Some(1),
        );
        assert_eq!(
            apps,
            vec![
                VramApp { name: "chrome.exe".into(), mb: 900, processes: 2 },
                VramApp { name: "nvsphelper64.exe".into(), mb: 260, processes: 1 },
            ]
        );

        // On a 12 GB card (12,288 MiB), 1,160 MiB held by background apps (>= 1,024 MiB) triggers warn!
        let pre12 = evaluate_vram_preflight(12_288, false, Some(2400), apps.clone(), false);
        assert!(pre12.available);
        assert_eq!(pre12.tone, "warn");
        assert_eq!(pre12.background_mb, 1160);
        assert!(pre12.detail.contains("chrome.exe (900 MB)"));

        // While the game is running, background summary stays informational (`ok`).
        let in_play = evaluate_vram_preflight(12_288, false, Some(9800), apps, true);
        assert_eq!(in_play.tone, "ok");

        // On an 8 GB card (8,192 MiB), 400 MiB background app triggers warn; 120 MiB stays ok.
        let warn8 = evaluate_vram_preflight(
            8_192,
            false,
            Some(1100),
            vec![VramApp { name: "discord.exe".into(), mb: 400, processes: 3 }],
            false,
        );
        assert_eq!(warn8.tone, "warn");

        let ok8 = evaluate_vram_preflight(
            8_192,
            false,
            Some(600),
            vec![VramApp { name: "discord.exe".into(), mb: 120, processes: 2 }],
            false,
        );
        assert_eq!(ok8.tone, "ok");
    }

    #[cfg(windows)]
    #[test]
    fn live_windows_power_and_vram_queries_return_valid_shapes() {
        let power = query_power_preflight();
        assert!(matches!(power.tone, "ok" | "warn"));
        assert!(!power.label.is_empty());
        let hw_info = hw::detect();
        if let Some(g) = hw_info.gpu() {
            let vram = query_vram_preflight(g, false);
            assert!(matches!(vram.tone, "ok" | "warn"));
            assert!(!vram.label.is_empty());
        }
    }
}
