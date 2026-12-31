//! Optional native benchmark protocol. No title code runs before delivery of
//! the mapped image. A mod that doesn't export the protocol needs no setup.
use std::ffi::c_void;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use vx_core::Config;

const VERSION: u32 = 1;

#[repr(C)]
struct VirageTitleInfo {
    struct_size: u32,
    version: u32,
    image_base: *mut c_void,
    image_size: u64,
    exe_path: *const u16,
}

type Expect = unsafe extern "C" fn(u32) -> i32;
type Mapped = unsafe extern "C" fn(*const VirageTitleInfo) -> i32;
type PreExit = extern "C" fn(u32, *mut c_void);
type Register = unsafe extern "C" fn(PreExit, *mut c_void) -> i32;

struct Callbacks {
    mapped: Option<Mapped>,
    register: Option<Register>,
}

static PENDING: Mutex<Vec<Callbacks>> = Mutex::new(Vec::new());

#[cfg(windows)]
/// # Safety
/// The module must stay loaded until process exit and any protocol exports
/// must follow the header's C ABI.
pub unsafe fn module_loaded(module: windows_sys::Win32::Foundation::HMODULE) {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;

    // A proxy can also be named explicitly. Never notify the same module twice.
    static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.contains(&(module as usize)) {
            return;
        }
        seen.push(module as usize);
    }
    // SAFETY: the retained module and its named exports satisfy the contract above.
    let callbacks = unsafe { resolve(|name| GetProcAddress(module, name.as_ptr().cast())) };
    if callbacks.mapped.is_some() || callbacks.register.is_some() {
        PENDING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(callbacks);
    }
}

#[cfg(windows)]
unsafe fn resolve(
    get: impl Fn(&std::ffi::CStr) -> windows_sys::Win32::Foundation::FARPROC,
) -> Callbacks {
    type Proc = unsafe extern "system" fn() -> isize;
    // SAFETY: module_loaded requires these exact signatures for named exports.
    unsafe {
        if let Some(proc) = get(c"virage_expect_title_mapped") {
            std::mem::transmute::<Proc, Expect>(proc)(VERSION);
        }
        let mapped = get(c"virage_on_title_mapped")
            .or_else(|| get(c"victory_on_title_mapped"))
            .map(|proc| std::mem::transmute::<Proc, Mapped>(proc));
        let register = get(c"virage_set_pre_exit_callback")
            .map(|proc| std::mem::transmute::<Proc, Register>(proc));
        Callbacks { mapped, register }
    }
}

/// Call immediately before spawn_main, after every runtime hook is installed.
pub fn on_title_ready(image: &vx_loader::LoadedImage) {
    let callbacks = std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()));
    notify(
        callbacks,
        image.base(),
        u64::from(image.info().size_of_image),
    );
}

fn notify(callbacks: Vec<Callbacks>, base: usize, size: u64) {
    let info = VirageTitleInfo {
        struct_size: size_of::<VirageTitleInfo>() as u32,
        version: VERSION,
        image_base: base as *mut c_void,
        image_size: size,
        exe_path: std::ptr::null(),
    };
    for cb in callbacks {
        // SAFETY: all modules remain resident, info lives through the call,
        // and the registered callback needs no borrowed context.
        unsafe {
            if let Some(mapped) = cb.mapped {
                mapped(&info);
            }
            if let Some(register) = cb.register {
                register(virage_pre_exit_callback, std::ptr::null_mut());
            }
        }
    }
}

extern "C" fn virage_pre_exit_callback(_code: u32, _ctx: *mut c_void) {
    // Individual writer waits and disk I/O can exceed the callback budget.
    // Leave room for the relay (250 ms) even on a stalled disk.
    let _ = std::panic::catch_unwind(|| {
        // Includes the shader writer, pipeline blobs and created catalogue.
        save_with_timeout(
            Duration::from_millis(2600),
            vx_gpu::pipeline::save_pipeline_cache,
        );
        vx_core::stdio::finish();
    });
}

fn save_with_timeout(limit: Duration, save: impl FnOnce() + Send + 'static) -> bool {
    let start = Instant::now();
    let (done, wait) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("benchmark-cache-save".into())
        .spawn(move || {
            save();
            let _ = done.send(());
        });
    wait.recv_timeout(limit.saturating_sub(start.elapsed()))
        .is_ok()
}

fn path_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn automatic() -> bool {
    std::env::var("VIRAGE_AUTO")
        .is_ok_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
}

fn active() -> bool {
    automatic()
        || [
            "BENCHMARK_RUN_DIR",
            "BENCHMARK_METRICS_DIR",
            "BENCHMARK_PORT_MANIFEST",
        ]
        .iter()
        .any(|key| path_env(key).is_some())
}

fn inherit_settings(default_data: &Path, data: &Path, title_id: u32) -> anyhow::Result<()> {
    let relative = PathBuf::from(format!("{title_id:08X}")).join("settings.ini");
    let destination = data.join(&relative);
    let source = default_data.join(&relative);
    if destination.try_exists()? || !source.is_file() {
        return Ok(());
    }
    vx_core::ensure_outside_repo(&destination)?;
    let bytes = fs::read(source)?;
    fs::create_dir_all(destination.parent().unwrap())?;
    // A runner can supply its own file between the existence check and open.
    match fs::File::create_new(&destination) {
        Ok(mut file) => file.write_all(&bytes)?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// Before the first settings lookup, for execution only. Never copy saves.
pub fn prepare_session(cfg: &Config, title_id: u32) {
    if automatic()
        && let Some(local) = path_env("LOCALAPPDATA")
        && let Err(error) =
            inherit_settings(&local.join("ReVIve").join("data"), &cfg.data_dir, title_id)
    {
        tracing::warn!(%error, "benchmark settings could not be inherited");
    }
}

/// Same physical-memory thresholds as the launcher's stream_budget_for.
/// Zero dedicated memory means the probe supplied no usable budget.
pub fn effective_stream_budget_mb(
    cli_stream_budget: Option<u64>,
    series_s: bool,
    dedicated_vram_bytes: u64,
) -> Option<u64> {
    let env = vx_core::env::var("REVIVE_STREAM_BUDGET").ok();
    budget(
        cli_stream_budget,
        env.as_deref(),
        series_s,
        dedicated_vram_bytes,
    )
}

fn budget(cli: Option<u64>, env: Option<&str>, series_s: bool, bytes: u64) -> Option<u64> {
    if cli.is_some() {
        return cli;
    }
    if let Some(mb) = env.and_then(|s| s.trim().parse::<u64>().ok()) {
        return (mb > 0).then_some(mb);
    }
    match bytes >> 30 {
        _ if bytes == 0 => None,
        15.. => None,
        11.. if series_s => None,
        11.. => Some(3000),
        9.. => Some(2500),
        7.. => Some(2000),
        _ => Some(1500),
    }
}

fn manifest_path(get: impl Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    get("BENCHMARK_PORT_MANIFEST")
        .or_else(|| get("BENCHMARK_METRICS_DIR").map(|p| p.join("port.json")))
        .or_else(|| get("VIRAGE_SERIES_DIR").map(|p| p.join("metrics").join("port.json")))
}

// Only publish names from the runtime's choice table or a parsed scale.
// Never interpolate arbitrary settings text, environment values or paths.
fn choice(key: &str, env: Option<&str>, file: Option<&str>) -> String {
    let setting = vx_game::settings::SETTINGS
        .iter()
        .find(|s| s.key == key)
        .unwrap();
    for (raw, from_env) in [(env, true), (file, false)] {
        let Some(text) = raw.map(str::trim) else {
            continue;
        };
        if let Some(c) = setting
            .choices
            .iter()
            .find(|c| c.text.eq_ignore_ascii_case(text))
        {
            return c.text.into();
        }
        if from_env && matches!(key, "ray_regeneration" | "ray_reconstruction") {
            match text.to_ascii_lowercase().as_str() {
                "true" | "yes" => return "on".into(),
                "false" | "no" => return "off".into(),
                _ => (),
            }
        }
        if let Ok(n) = text.parse::<f64>() {
            if from_env && key == "upscaler_mode" && (0.33..=1.0).contains(&n) {
                return n.to_string();
            }
            if from_env && key == "frame_generation" && n == 6.0 {
                return "6x".into();
            }
            if let Some(c) = setting.choices.iter().find(|c| (c.value - n).abs() < 1e-4) {
                return c.text.into();
            }
        }
    }
    "default".into()
}

struct Port {
    series_s: bool,
    budget: Option<u64>,
    vram_mib: u64,
    ram_mib: u64,
    threads: usize,
    catalogue: bool,
    pack: bool,
    pack_enabled: bool,
    adaptive: bool,
}

impl Port {
    fn json(&self, read: impl Fn(&str) -> String, commit: Option<&str>) -> String {
        let commit = commit
            .filter(|s| (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(|s| format!(r#""commit":"{s}","#))
            .unwrap_or_default();
        let console = if self.series_s {
            "series-s"
        } else {
            "series-x"
        };
        let budget = self
            .budget
            .unwrap_or(if self.series_s { 3977 } else { 6236 });
        let generation = matches!(
            read("frame_generation").as_str(),
            "2x" | "3x" | "4x" | "5x" | "6x"
        );
        format!(
            r#"{{
  "schema_version":1,"port":"revive","version":"{}",{commit}
  "settings":{{
    "console":"{console}","stream_budget_mib":{budget},
    "upscaler":"{}","upscaler_mode":"{}","frame_generation":{generation},
    "ray_regeneration":{},"ray_reconstruction":{},"adaptive_hardware":{},"shader_pack":{}
  }},
  "info":{{
    "vram_mib":{},"ram_mib":{},"logical_threads":{},
    "pipeline_catalogue_present":{},"shader_pack_present":{}
  }}
}}"#,
            env!("CARGO_PKG_VERSION"),
            read("upscaler"),
            read("upscaler_mode"),
            read("ray_regeneration") == "on",
            read("ray_reconstruction") == "on",
            self.adaptive,
            self.pack_enabled,
            self.vram_mib,
            self.ram_mib,
            self.threads,
            self.catalogue,
            self.pack
        )
    }
}

fn publish(path: &Path, json: &str) -> anyhow::Result<()> {
    anyhow::ensure!(json.len() <= 64 * 1024, "benchmark manifest too large");
    vx_core::ensure_outside_repo(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&tmp)?;
    let result = file.write_all(json.as_bytes());
    drop(file);
    if let Err(e) = result.and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(tmp);
        return Err(e.into());
    }
    Ok(())
}

fn write_settings(path: &Path, settings: &Path, port: &Port) -> anyhow::Result<()> {
    let read = |key: &str| {
        let setting = vx_game::settings::SETTINGS
            .iter()
            .find(|s| s.key == key)
            .unwrap();
        let env = setting.env.and_then(|name| vx_core::env::var(name).ok());
        let file = vx_hle::settings::layer_value(settings, key);
        choice(key, env.as_deref(), file.as_deref())
    };
    let runtime_hash = vx_core::env::var("REVIVE_GIT_HASH").ok();
    let hash = option_env!("REVIVE_GIT_HASH")
        .or(option_env!("REVIVE_COMMIT"))
        .or(runtime_hash.as_deref());
    publish(path, &port.json(read, hash))
}

/// After the runtime has selected its console and loaded the settings, before
/// the adaptive and pager hooks consume the budget. No picture settings change.
pub fn configure_run(cfg: &Config, settings: &Path, cli: Option<u64>) -> Option<u64> {
    let caps = crate::adaptive::probe_host_capabilities();
    let series_s = vx_hle::console::current() == vx_hle::console::Console::SeriesS;
    let budget = effective_stream_budget_mb(cli, series_s, caps.dedicated_vram_bytes);
    if let Err(error) = write_port_manifest(cfg, settings, series_s, budget, &caps) {
        tracing::warn!(%error, "could not publish benchmark manifest");
    }
    budget
}

/// Publish only the configured settings and non-identifying hardware facts.
pub fn write_port_manifest(
    cfg: &Config,
    settings: &Path,
    series_s: bool,
    budget: Option<u64>,
    caps: &crate::adaptive::HostCapabilities,
) -> anyhow::Result<()> {
    let output = manifest_path(path_env);
    let benchmark = active();
    if !benchmark && output.is_none() {
        return Ok(());
    }

    let named = vx_core::env::var_os("REVIVE_PIPELINE_CACHE_DIR");
    let ini = vx_hle::settings::layer_value(settings, "pipeline_cache_dir");
    let pipelines = vx_core::config::pipelines_override(named.as_deref(), ini.as_deref())
        .map(|(dir, _)| dir)
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(|| cfg.cache_dir.join("pipelines"));
    let catalogue = pipelines.join("created-pipelines.bin").is_file();
    let pack_switch = vx_core::env::var("REVIVE_SHADER_PACK").unwrap_or_default();
    let mut pack_path = cfg.cache_dir.join("shader-pack.bin");
    let enabled = match pack_switch.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => false,
        "" | "1" | "on" | "true" | "yes" | "auto" => true,
        _ => {
            pack_path = PathBuf::from(pack_switch.trim());
            true
        }
    };
    let pack = pack_path.is_file();
    if benchmark && (!pack || !catalogue) {
        tracing::warn!(
            shader_pack_present = pack,
            pipeline_catalogue_present = catalogue,
            "Benchmark warm-up incomplete (shader-pack.bin or created-pipelines.bin missing). Open ReVIve Launcher -> Warm-up -> Prepare pipelines & Build shader pack before benchmarking for peak AOT DXC -O3 performance"
        );
    }
    if let Some(path) = output {
        let replacements_off = vx_core::env::var("REVIVE_SHADER_REPLACE")
            .is_ok_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "0" | "off" | "none"));
        let port = Port {
            series_s,
            budget,
            catalogue,
            pack,
            pack_enabled: pack && enabled && !replacements_off,
            vram_mib: caps.dedicated_vram_bytes >> 20,
            ram_mib: caps.total_ram_bytes >> 20,
            threads: caps.logical_cores,
            adaptive: vx_core::switch::on_unless_off(crate::adaptive::SWITCH),
        };
        write_settings(&path, settings, &port)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_layout_matches_the_native_abi() {
        assert_eq!(size_of::<VirageTitleInfo>(), 32);
        assert_eq!(std::mem::offset_of!(VirageTitleInfo, image_base), 8);
        assert_eq!(std::mem::offset_of!(VirageTitleInfo, image_size), 16);
        assert_eq!(std::mem::offset_of!(VirageTitleInfo, exe_path), 24);
    }

    #[cfg(windows)]
    #[test]
    fn mock_exports_expect_then_receive_the_image_then_register_exit() {
        use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
        static ORDER: AtomicU32 = AtomicU32::new(0);
        extern "C" fn expect(version: u32) -> i32 {
            ORDER.store(version, SeqCst);
            0
        }
        unsafe extern "C" fn mapped(ptr: *const VirageTitleInfo) -> i32 {
            // SAFETY: notify supplies a live header for the call.
            let i = unsafe { &*ptr };
            if i.struct_size == 32
                && i.version == 1
                && i.exe_path.is_null()
                && i.image_base as usize == 4096
                && i.image_size == 8192
            {
                let _ = ORDER.compare_exchange(1, 12, SeqCst, SeqCst);
            }
            0
        }
        extern "C" fn register(cb: PreExit, ctx: *mut c_void) -> i32 {
            if ctx.is_null() && std::ptr::fn_addr_eq(cb, virage_pre_exit_callback as PreExit) {
                let _ = ORDER.compare_exchange(12, 123, SeqCst, SeqCst);
            }
            0
        }
        for legacy in [false, true] {
            ORDER.store(0, SeqCst);
            // SAFETY: mock exports have the exact C signatures resolved above.
            let callbacks = unsafe {
                resolve(|name| {
                    let ptr = match name.to_bytes() {
                        b"virage_expect_title_mapped" => expect as *const (),
                        b"virage_on_title_mapped" if !legacy => mapped as *const (),
                        b"victory_on_title_mapped" => {
                            assert!(legacy, "primary export must win");
                            mapped as *const ()
                        }
                        b"virage_set_pre_exit_callback" => register as *const (),
                        _ => return None,
                    };
                    Some(std::mem::transmute::<
                        *const (),
                        unsafe extern "system" fn() -> isize,
                    >(ptr))
                })
            };
            assert_eq!(ORDER.load(SeqCst), 1);
            notify(vec![callbacks], 4096, 8192);
            assert_eq!(ORDER.load(SeqCst), 123);
        }
    }

    #[test]
    fn budgets_preserve_overrides_and_match_launcher_boundaries() {
        for series_s in [true, false] {
            assert_eq!(
                effective_stream_budget_mb(Some(4321), series_s, 1),
                Some(4321)
            );
            assert_eq!(budget(Some(4321), Some("0"), series_s, 1), Some(4321));
            assert_eq!(budget(None, Some("0"), series_s, 1), None);
            assert_eq!(budget(None, Some(" 3456 "), series_s, 1), Some(3456));
            assert_eq!(budget(None, None, series_s, 0), None);
            assert_eq!(budget(None, Some("bad"), series_s, 1), Some(1500));
            let x = (!series_s).then_some(3000);
            for (gib, below, at) in [
                (7, Some(1500), Some(2000)),
                (9, Some(2000), Some(2500)),
                (11, Some(2500), x),
                (15, x, None),
            ] {
                assert_eq!(budget(None, None, series_s, (gib << 30) - 1), below);
                assert_eq!(budget(None, None, series_s, gib << 30), at);
            }
        }
    }

    #[test]
    fn inheritance_is_verbatim_settings_only_and_never_replaces_a_file() {
        let root = std::env::temp_dir().join(format!("revive-inherit-{}", std::process::id()));
        let source = root.join("original");
        let target = root.join("data");
        let title = source.join("0000000A");
        fs::create_dir_all(&title).unwrap();
        let bytes = b"\xef\xbb\xbf[picture]\r\nframe_generation = 3x\r\n";
        fs::write(title.join("settings.ini"), bytes).unwrap();
        fs::write(title.join("other.bin"), b"other").unwrap();
        inherit_settings(&source, &target, 10).unwrap();
        let out = target.join("0000000A/settings.ini");
        assert_eq!(fs::read(&out).unwrap(), bytes);
        assert_eq!(fs::read_dir(out.parent().unwrap()).unwrap().count(), 1);
        fs::write(&out, []).unwrap();
        inherit_settings(&source, &target, 10).unwrap();
        assert!(fs::read(out).unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cache_wait_is_bounded_even_when_the_writer_is_stuck() {
        assert!(save_with_timeout(Duration::from_secs(2), || {}));
        let (release, stalled) = std::sync::mpsc::channel();
        assert!(!save_with_timeout(Duration::from_millis(10), move || {
            let _ = stalled.recv_timeout(Duration::from_secs(3));
        }));
        release.send(()).unwrap();
    }

    #[test]
    fn manifest_destination_precedence() {
        let path = |keys: &[&str]| {
            manifest_path(|key| keys.contains(&key).then(|| PathBuf::from("output")))
        };
        let keys = [
            "BENCHMARK_PORT_MANIFEST",
            "BENCHMARK_METRICS_DIR",
            "VIRAGE_SERIES_DIR",
        ];
        assert_eq!(path(&keys), Some("output".into()));
        assert_eq!(path(&keys[1..]), Some("output/port.json".into()));
        assert_eq!(path(&keys[2..]), Some("output/metrics/port.json".into()));
        assert_eq!(path(&[]), None);
    }

    #[test]
    fn manifest_fields_are_short_public_scalars_and_no_free_form_input_escapes() {
        let port = Port {
            series_s: false,
            budget: None,
            vram_mib: 16191,
            ram_mib: 31936,
            threads: 32,
            catalogue: true,
            pack: true,
            pack_enabled: false,
            adaptive: true,
        };
        let json = port.json(
            |key| {
                choice(
                    key,
                    None,
                    Some(match key {
                        "upscaler" => "FSR",
                        "upscaler_mode" => "quality",
                        "frame_generation" => "3x",
                        _ => "off",
                    }),
                )
            },
            Some("0123456789abcdef"),
        );
        assert!(json.len() <= 65536 && json.contains(r#""schema_version":1"#));
        assert!(json.contains(r#""stream_budget_mib":6236"#));
        assert!(json.contains(r#""upscaler":"fsr""#));
        assert!(json.contains(r#""frame_generation":true"#));
        assert!(json.contains(r#""shader_pack":false"#));
        for part in json
            .split(['{', '}', ','])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let (key, value) = part.split_once(':').unwrap();
            let key = key.strip_prefix('"').unwrap().strip_suffix('"').unwrap();
            let safe = |s: &str| {
                (1..=64).contains(&s.len())
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            };
            assert!(safe(key));
            for word in key.split(['_', '.', '-']) {
                assert!(!matches!(
                    word,
                    "dir"
                        | "path"
                        | "file"
                        | "dll"
                        | "mods"
                        | "log"
                        | "root"
                        | "folder"
                        | "host"
                        | "user"
                        | "save"
                        | "target"
                        | "process"
                        | "pid"
                        | "key"
                        | "profile"
                        | "home"
                ));
            }
            if value.is_empty() {
                assert!(matches!(key, "settings" | "info"));
            } else if let Some(text) = value.strip_prefix('"') {
                assert!(safe(text.strip_suffix('"').unwrap()));
            } else {
                assert!(matches!(value, "true" | "false") || value.parse::<u64>().is_ok());
            }
        }
        for raw in ["private", "x:/private", "bad@name", "%var%", r#"a"b"#] {
            let text = port.json(|key| choice(key, Some(raw), Some(raw)), Some(raw));
            assert!(!text.contains(raw) && !text.contains("commit"));
        }
        let path = std::env::temp_dir().join(format!("revive-port-{}.json", std::process::id()));
        publish(&path, &json).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), json);
        assert!(publish(&path, &"x".repeat(65537)).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), json);
        fs::remove_file(path).unwrap();
    }
}
