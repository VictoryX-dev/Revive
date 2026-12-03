//! NVIDIA DLSS Super Resolution and DLSS Frame Generation through NVIDIA
//! Streamline, loaded at run time from a folder of the user's; both off by
//! default, and nothing of this runs unless one of them is asked for. From
//! SeggsHaver/VictorEZ 3aa76c9 (VIctory-NVIDIA / foxhound), GPL-3.0, fitted
//! to VictoryX's FidelityFX path.
//!
//! - `VICTORY_DLSS=1`: the title's FidelityFX upscaling, which VictoryX
//!   serves with AMD's PC upscaler (`victory_hle::modules::fidelityfx`, an
//!   FSR profile), is done by DLSS instead: [`evaluate`] records
//!   `slEvaluateFeature` into the same host list, at the same place, from
//!   the same colour, depth, motion vectors, exposure and reactive mask in
//!   the same states, into the same output. FSR's context stays made: an
//!   upscaling DLSS does not take runs on it as before, and so does every
//!   one after the driver refused nearly all of them.
//!   `VICTORY_DLSS_PRESET` (default, j, k, l, m) picks the model; the render
//!   scale is the FSR preset's (`VICTORY_DLSS_MODE` names it when no FSR
//!   preset is set, see `victory run`), and DLSS's own mode follows the
//!   sizes the title passes ([`plan::pick_mode`]).
//! - `VICTORY_FRAMEGEN=1`: DLSS Frame Generation on our present. The host's
//!   direct queue and our swap chain are made through Streamline's proxies
//!   ([`device_made`], [`swap_chain_factory`]). At each upscaling the depth
//!   and motion vectors are copied into textures of ours on the same list
//!   ([`note_for_framegen`]); the present after the title submits that list
//!   ([`submitted`], the pairing `crate::framegen` uses) tags those copies
//!   with constants made from the upscaling, and sends the latency markers
//!   Frame Generation needs (Reflex on). `VICTORY_FRAMEGEN_X=2..6` frames
//!   shown for each rendered one (no more than the card makes).
//! - `VICTORY_STREAMLINE_DIR`: the folder of `sl.interposer.dll`, its plugins
//!   and NGX's DLLs (NVIDIA's Streamline SDK `bin\x64`); nothing NVIDIA ships
//!   is in this repository.
//!
//! Anything missing (the folder, a signature, a feature on this GPU, the
//! device hand-over) leaves FSR's upscaling and our plain present as they
//! were, with a warning in the log.
//!
//! Streamline is used with manual hooking: nothing of D3D12 or DXGI is
//! hooked globally; only the objects handed to `slUpgradeInterface` are
//! proxies (the device that makes the direct queue, the factory that makes
//! the swap chain, and what they make).

#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub(crate) mod abi;
pub mod plan;

pub use plan::{Camera, Mode};

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

const INTERPOSER: &str = "sl.interposer.dll";
/// The project id NGX is given (engine "custom", no NVIDIA application id).
const PROJECT_ID: &CStr = c"6f0d7b2e-3a41-4c1e-9b57-2d8e4f1a9c30";
const ENGINE_VERSION: &CStr = c"VictoryX 0.1";
/// The viewport of the upscaling; frame generation wants 0.
const VIEWPORT_DLSS: u32 = 1;
const VIEWPORT_FG: u32 = 0;

const SHADER_READ: u32 = 0xc0;
const UNORDERED: u32 = 0x8;
const COPY_DEST: u32 = 0x400;
const COPY_SOURCE: u32 = 0x800;

/// What the user asked for, read from the environment once.
#[derive(Clone, Debug)]
pub struct Asked {
    pub dlss: bool,
    pub framegen: bool,
    pub mode: Mode,
    pub preset: u32,
    /// `VICTORY_STREAMLINE_DIR`; `None` if unset.
    pub dir: Option<PathBuf>,
    /// `VICTORY_DLSS_JITTER` and `VICTORY_DLSS_MV`: sign or scale fixes.
    pub jitter: [f32; 2],
    pub mvec: [f32; 2],
    /// `VICTORY_DLSS_REACTIVE=0`: the reactive mask is not given to DLSS.
    pub reactive: bool,
    /// `VICTORY_STREAMLINE_LOG=<folder>`: Streamline's own log there, verbose.
    pub log_dir: Option<PathBuf>,
    /// `VICTORY_FRAMEGEN_HUDLESS=0`: no picture without the interface is
    /// tagged (Series S: the planes are not told apart).
    pub hudless: bool,
    /// `VICTORY_STREAMLINE_PRESENT=1`: with DLSS and no frame generation,
    /// our swap chain is Streamline's proxy of it, so that Streamline sees
    /// the presents (its bookkeeping per frame).
    pub present_hook: bool,
    /// `VICTORY_FRAMEGEN_X=2..6`: frames shown for each one rendered.
    pub framegen_x: u32,
}

impl Asked {
    /// The switches; an unknown mode or preset name is an error.
    pub fn from_env() -> Result<Self, String> {
        Self::from(|name| std::env::var(name).ok())
    }

    fn from(var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let on = |name: &str| var(name).is_some_and(|v| v.trim() == "1");
        let mode = match var("VICTORY_DLSS_MODE").filter(|v| !v.trim().is_empty()) {
            Some(name) => Mode::from_name(&name).ok_or_else(|| {
                format!("VICTORY_DLSS_MODE={name}: not one of dlaa, quality, balanced, performance")
            })?,
            None => Mode::Quality,
        };
        let preset = match var("VICTORY_DLSS_PRESET") {
            Some(name) => plan::preset(&name)
                .ok_or_else(|| format!("VICTORY_DLSS_PRESET={name}: not one of default, e, f, j, k, l, m"))?,
            None => 0,
        };
        let framegen_x = var("VICTORY_FRAMEGEN_X")
            .and_then(|v| v.trim().parse::<u32>().ok())
            .map_or(2, |n| n.clamp(2, 6));
        Ok(Asked {
            dlss: on("VICTORY_DLSS"),
            framegen: on("VICTORY_FRAMEGEN"),
            mode,
            preset,
            dir: var("VICTORY_STREAMLINE_DIR").filter(|v| !v.trim().is_empty()).map(PathBuf::from),
            jitter: plan::pair(var("VICTORY_DLSS_JITTER").as_deref()),
            mvec: plan::pair(var("VICTORY_DLSS_MV").as_deref()),
            reactive: var("VICTORY_DLSS_REACTIVE").is_none_or(|v| v.trim() != "0"),
            log_dir: var("VICTORY_STREAMLINE_LOG").filter(|v| !v.trim().is_empty() && v.trim() != "0").map(PathBuf::from),
            hudless: var("VICTORY_FRAMEGEN_HUDLESS").is_none_or(|v| v.trim() != "0"),
            present_hook: on("VICTORY_STREAMLINE_PRESENT"),
            framegen_x,
        })
    }

    pub fn any(&self) -> bool {
        self.dlss || self.framegen
    }
}

/// Colour, depth, motion vectors, exposure, reactive mask, (transparency),
/// output: the host textures DLSS is given and the host states they are in.
pub type Textures = [Option<(ID3D12Resource, u32)>; 7];

pub const COLOUR: usize = 0;
pub const DEPTH: usize = 1;
pub const MOTION: usize = 2;
pub const EXPOSURE: usize = 3;
pub const REACTIVE: usize = 4;
pub const OUTPUT: usize = 6;

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

struct Library(windows_sys::Win32::Foundation::HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this owns the reference LoadLibraryExW took.
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
    }
}

// SAFETY: a module handle.
unsafe impl Send for Library {}
// SAFETY: as above.
unsafe impl Sync for Library {}

/// The library's exported functions.
struct Sl {
    _library: Library,
    init: abi::SlInit,
    is_feature_supported: abi::SlIsFeatureSupported,
    evaluate_feature: abi::SlEvaluateFeature,
    free_resources: abi::SlFreeResources,
    set_tag_for_frame: abi::SlSetTagForFrame,
    get_feature_requirements: abi::SlGetFeatureRequirements,
    get_feature_version: abi::SlGetFeatureVersion,
    upgrade_interface: abi::SlUpgradeInterface,
    set_constants: abi::SlSetConstants,
    get_native_interface: abi::SlGetNativeInterface,
    get_feature_function: abi::SlGetFeatureFunction,
    get_new_frame_token: abi::SlGetNewFrameToken,
    set_d3d_device: abi::SlSetD3DDevice,
    shutdown: abi::SlShutdown,
}

static SL: OnceLock<Sl> = OnceLock::new();
/// The switches, once the library is in.
static PLAN: OnceLock<Asked> = OnceLock::new();

/// The per-feature functions, once the device is set.
#[derive(Default)]
struct Functions {
    dlss_optimal: Option<abi::SlDlssGetOptimalSettings>,
    dlss_set_options: Option<abi::SlDlssSetOptions>,
    dlssg_set_options: Option<abi::SlDlssgSetOptions>,
    dlssg_get_state: Option<abi::SlDlssgGetState>,
    reflex_set_options: Option<abi::SlReflexSetOptions>,
    pcl_set_marker: Option<abi::SlPclSetMarker>,
}

static FUNCTIONS: OnceLock<Functions> = OnceLock::new();
static DLSS_READY: AtomicBool = AtomicBool::new(false);
static FG_READY: AtomicBool = AtomicBool::new(false);

/// Streamline's proxies kept for frame generation: the device that made the
/// direct queue and the queue the swap chain is made on.
struct Proxies {
    _device: ID3D12Device,
    queue: ID3D12CommandQueue,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Proxies {}
// SAFETY: as above.
unsafe impl Sync for Proxies {}

static PROXIES: OnceLock<Proxies> = OnceLock::new();
/// Our present goes through Streamline's swap chain.
static SWAP_CHAIN_PROXIED: AtomicBool = AtomicBool::new(false);
/// Our swap chain is Streamline's proxy of it ([`present_hooked`]).
static PRESENT_HOOKED: AtomicBool = AtomicBool::new(false);

/// Library calls that are not thread safe, and what the upscaling keeps
/// between frames, one caller at a time.
struct Calls {
    /// Optimal render sizes by output size and mode.
    optimal: Vec<([u32; 2], u32, Option<[u32; 2]>)>,
    /// The mode and sizes the last options named.
    last: Option<(u32, [u32; 2], [u32; 2])>,
    /// Frame generation: frames shown for each rendered one as last set (0 off),
    /// and the frame whose simulation began.
    framegen_times: u32,
    simulating: Option<u32>,
}

static CALLS: Mutex<Calls> = Mutex::new(Calls { optimal: Vec::new(), last: None, framegen_times: 0, simulating: None });

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

// Counters since the last line: upscalings done by DLSS, failed, left to
// FSR; presents with frame generation on and off, frames it reported shown;
// and in all.
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static FORWARDED: AtomicU64 = AtomicU64::new(0);
static FG_ON: AtomicU64 = AtomicU64::new(0);
static FG_OFF: AtomicU64 = AtomicU64::new(0);
static FG_SHOWN: AtomicU64 = AtomicU64::new(0);
static EVALUATED_ALL: AtomicU64 = AtomicU64::new(0);
static FG_ON_ALL: AtomicU64 = AtomicU64::new(0);
static FG_SHOWN_ALL: AtomicU64 = AtomicU64::new(0);
static FG_STATUS: AtomicU32 = AtomicU32::new(0);
/// Frame ids of the upscalings DLSS evaluated.
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// The driver's DLSS refused the evaluations Streamline gave it ("NGX
/// evaluate feature failed", through [`log_message`]), and how many. Once
/// nearly every one fails ([`dlss_failing`]), DLSS is left alone for the
/// run and FSR upscales again: a refused evaluation leaves the output as
/// it was, so the screen stays black (VictorEZ #449: an RTX 5060 Ti with
/// the NVIDIA App's DLSS override on).
static NGX_FAILED: AtomicU64 = AtomicU64::new(0);
static DLSS_GIVEN_UP: AtomicBool = AtomicBool::new(false);
const NGX_FAILED_ENOUGH: u64 = 90;

/// Whether DLSS is given up for the run (see [`NGX_FAILED`]).
fn dlss_failing(failed: u64, evaluated: u64) -> bool {
    failed >= NGX_FAILED_ENOUGH && failed * 10 >= evaluated * 9
}

fn ngx_evaluate_failed(text: &str) {
    let failed = NGX_FAILED.fetch_add(1, Relaxed) + 1;
    if dlss_failing(failed, EVALUATED_ALL.load(Relaxed)) && !DLSS_GIVEN_UP.swap(true, Relaxed) {
        tracing::error!(
            failed,
            evaluated = EVALUATED_ALL.load(Relaxed),
            last = text,
            "DLSS: the driver refused nearly every upscaling, which leaves the picture black; DLSS is off for this run and FSR upscales. \
             If the NVIDIA App has a DLSS override on for victory.exe (Graphics > the program > DLSS Override), turn it off"
        );
    }
}

/// Loads Streamline from `asked.dir` and asks for what `asked` names; call
/// once, before the host device is made (frame generation makes the host's
/// queue through Streamline's device proxy). What came of it, for the log;
/// an error if nothing of it can run (the caller says so and goes on).
pub fn init(asked: &Asked) -> Result<String, String> {
    if !asked.any() {
        return Err("neither VICTORY_DLSS nor VICTORY_FRAMEGEN is 1".into());
    }
    if PLAN.get().is_some() {
        return Err("Streamline is loaded already".into());
    }
    let dir = asked.dir.clone().ok_or("VICTORY_STREAMLINE_DIR is not set (the Streamline SDK's bin\\x64 folder)")?;
    load_and_init(asked, &dir)?;
    // A host made before (nothing in `victory run` does so; said in case):
    // DLSS can still be handed the device, frame generation not its queue.
    if let Some(host) = crate::host::made_host() {
        tracing::warn!("Streamline: the host device was made before Streamline loaded; frame generation stays off");
        let mut late = asked.clone();
        late.framegen = false;
        let _ = PLAN.set(late);
        let _ = device_made(&host.device);
    } else {
        let _ = PLAN.set(asked.clone());
    }
    Ok(format!(
        "Streamline loaded from {} (manual hooking, no downloads): DLSS {}, frame generation {}",
        dir.display(),
        if asked.dlss { "asked" } else { "off" },
        if asked.framegen { "asked" } else { "off" }
    ))
}

fn load_and_init(asked: &Asked, dir: &Path) -> Result<(), String> {
    let path = std::path::absolute(dir.join(INTERPOSER)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {INTERPOSER} in {} (VICTORY_STREAMLINE_DIR)", dir.display()));
    }
    verify_signature(&path)?;
    let sl = load(&path)?;
    let sl = SL.get_or_init(|| sl);
    let dir_wide: Vec<u16> = wide(dir);
    let paths = [dir_wide.as_ptr()];
    let log_wide = asked.log_dir.as_deref().map(wide);
    let mut features = Vec::new();
    if asked.dlss {
        features.push(abi::FEATURE_DLSS);
    }
    if asked.framegen {
        features.extend([abi::FEATURE_DLSS_G, abi::FEATURE_REFLEX, abi::FEATURE_PCL]);
    }
    let preferences = abi::Preferences {
        base: abi::BaseStructure::new(abi::PREFERENCES, 1),
        show_console: false,
        log_level: if asked.log_dir.is_some() { abi::LOG_VERBOSE } else { abi::LOG_DEFAULT },
        paths_to_plugins: paths.as_ptr(),
        num_paths_to_plugins: 1,
        path_to_logs_and_data: log_wide.as_ref().map_or(std::ptr::null(), |w| w.as_ptr()),
        allocate_callback: std::ptr::null(),
        release_callback: std::ptr::null(),
        log_message_callback: Some(log_message),
        // No downloads (OTA): only what is in the folder runs.
        flags: abi::DISABLE_CL_STATE_TRACKING
            | abi::DISABLE_DEBUG_TEXT
            | abi::USE_MANUAL_HOOKING
            | abi::USE_DXGI_FACTORY_PROXY
            | abi::USE_FRAME_BASED_RESOURCE_TAGGING,
        features_to_load: features.as_ptr(),
        num_features_to_load: features.len() as u32,
        application_id: 0,
        engine: abi::ENGINE_CUSTOM,
        engine_version: ENGINE_VERSION.as_ptr(),
        project_id: PROJECT_ID.as_ptr(),
        render_api: abi::RENDER_API_D3D12,
    };
    // SAFETY: a filled preferences structure; the library copies what it keeps.
    let code = unsafe { (sl.init)(&preferences, abi::SDK_VERSION) };
    if code != 0 {
        return Err(format!("slInit failed: {} ({code})", abi::result_name(code)));
    }
    tracing::info!(library = %path.display(), sdk = "2.14.16", dlss = asked.dlss, framegen = asked.framegen,
        mode = asked.mode.name(), preset = asked.preset, "Streamline loaded (manual hooking, no downloads)");
    Ok(())
}

/// Whether `feature` runs on the adapter of `luid`; logs it with the
/// feature's requirements.
fn supported(sl: &Sl, luid: windows::Win32::Foundation::LUID, name: &str, feature: u32) -> bool {
    let info = abi::AdapterInfo {
        base: abi::BaseStructure::new(abi::ADAPTER_INFO, 1),
        device_luid: std::ptr::from_ref(&luid).cast(),
        device_luid_size: size_of_val(&luid) as u32,
        vk_physical_device: std::ptr::null_mut(),
    };
    // SAFETY: an adapter description that lives through the call.
    let code = unsafe { (sl.is_feature_supported)(feature, &info) };
    // SAFETY: plain data; pointers null, counts zero.
    let mut requirements: abi::FeatureRequirements = unsafe { std::mem::zeroed() };
    requirements.base = abi::BaseStructure::new(abi::FEATURE_REQUIREMENTS, 2);
    // SAFETY: a structure to fill.
    let asked = unsafe { (sl.get_feature_requirements)(feature, &mut requirements) };
    let needs = (asked == 0).then(|| {
        format!(
            "OS {} (needs {}), driver {} (needs {}){}{}",
            requirements.os_version_detected,
            requirements.os_version_required,
            requirements.driver_version_detected,
            requirements.driver_version_required,
            if requirements.flags & abi::REQUIRES_HARDWARE_SCHEDULING != 0 { ", hardware GPU scheduling" } else { "" },
            if requirements.flags & abi::REQUIRES_VSYNC_OFF != 0 { ", v-sync off" } else { "" },
        )
    });
    if code == 0 {
        tracing::info!(requirements = needs.as_deref().unwrap_or("?"), "Streamline: {name} is supported on this GPU");
        true
    } else {
        tracing::warn!(requirements = needs.as_deref().unwrap_or("?"),
            "Streamline: {name} is not supported here: {} ({code})", abi::result_name(code));
        false
    }
}

unsafe extern "C" fn log_message(kind: u32, message: *const c_char) {
    if message.is_null() {
        return;
    }
    // SAFETY: a NUL-terminated message for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let text = text.trim_end();
    // (Every plugin in the folder that was not asked for says so.)
    let noise = text.contains("since it is was not requested by the host");
    match kind {
        abi::LOG_ERROR => {
            tracing::error!(target: "streamline", "{text}");
            if text.contains("NGX evaluate feature failed") {
                ngx_evaluate_failed(text);
            }
        }
        abi::LOG_WARN if !noise => tracing::warn!(target: "streamline", "{text}"),
        _ => tracing::debug!(target: "streamline", "{text}"),
    }
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// The Authenticode signature of `path` (NVIDIA signs its DLLs), checked
/// without going online.
fn verify_signature(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::Security::WinTrust::*;
    let file = wide(path);
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: file.as_ptr(),
        hFile: std::ptr::null_mut(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: filled structures that live through both calls.
    let code = unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: as above; closes the state the first call opened.
    unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    if code == 0 { Ok(()) } else { Err(format!("{} is not validly signed ({:#x})", path.display(), code as u32)) }
}

fn load(path: &Path) -> Result<Sl, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let file = wide(path);
    // Its own folder and System32 only, never the current folder.
    // SAFETY: a NUL-terminated full path.
    let module = unsafe {
        LoadLibraryExW(file.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32)
    };
    if module.is_null() {
        return Err(format!("{INTERPOSER} did not load ({})", std::io::Error::last_os_error()));
    }
    let library = Library(module);
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{INTERPOSER} has no {}", name.to_string_lossy()))
    };
    macro_rules! get {
        ($name:literal, $t:ty) => {
            // SAFETY: the export of that name has the header's signature.
            unsafe { std::mem::transmute::<*const c_void, $t>(find($name)?) }
        };
    }
    Ok(Sl {
        init: get!(c"slInit", abi::SlInit),
        is_feature_supported: get!(c"slIsFeatureSupported", abi::SlIsFeatureSupported),
        evaluate_feature: get!(c"slEvaluateFeature", abi::SlEvaluateFeature),
        free_resources: get!(c"slFreeResources", abi::SlFreeResources),
        set_tag_for_frame: get!(c"slSetTagForFrame", abi::SlSetTagForFrame),
        get_feature_requirements: get!(c"slGetFeatureRequirements", abi::SlGetFeatureRequirements),
        get_feature_version: get!(c"slGetFeatureVersion", abi::SlGetFeatureVersion),
        upgrade_interface: get!(c"slUpgradeInterface", abi::SlUpgradeInterface),
        set_constants: get!(c"slSetConstants", abi::SlSetConstants),
        get_native_interface: get!(c"slGetNativeInterface", abi::SlGetNativeInterface),
        get_feature_function: get!(c"slGetFeatureFunction", abi::SlGetFeatureFunction),
        get_new_frame_token: get!(c"slGetNewFrameToken", abi::SlGetNewFrameToken),
        set_d3d_device: get!(c"slSetD3DDevice", abi::SlSetD3DDevice),
        shutdown: get!(c"slShutdown", abi::SlShutdown),
        _library: library,
    })
}

/// Whether DLSS takes the title's upscalings now (`VICTORY_DLSS=1`, the
/// device handed over, not given up).
pub fn upscaling() -> bool {
    DLSS_READY.load(Acquire) && !DLSS_GIVEN_UP.load(Relaxed)
}

/// Whether DLSS Frame Generation runs on our presents (our swap chain is
/// Streamline's proxy): the host's Present then stays on the thread that
/// sends the frame's copy (`crate::host::present_thread`).
pub fn framegen_running() -> bool {
    FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire)
}

/// Whether frame generation was loaded and handed the device (before the
/// swap chain is made): AMD's frame generation is not to be made beside it.
pub fn framegen_ready() -> bool {
    FG_READY.load(Acquire)
}

/// The host device is made: Streamline is given it (`slSetD3DDevice`), what
/// was asked is checked on its adapter, the feature functions are fetched,
/// and, for frame generation, the direct queue is made through Streamline's
/// device proxy. The native queue to use for everything, if it was made here.
pub(crate) fn device_made(device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    let plan = PLAN.get()?;
    let sl = SL.get()?;
    // SAFETY: the native device.
    let code = unsafe { (sl.set_d3d_device)(device.as_raw()) };
    if code != 0 {
        tracing::warn!("Streamline: slSetD3DDevice failed: {} ({code}); DLSS and frame generation stay off", abi::result_name(code));
        return None;
    }
    // SAFETY: a plain query.
    let luid = unsafe { device.GetAdapterLuid() };
    let function = |feature: u32, name: &CStr| -> Option<*mut c_void> {
        let mut f = std::ptr::null_mut();
        // SAFETY: a NUL-terminated name and an out pointer.
        let code = unsafe { (sl.get_feature_function)(feature, name.as_ptr(), &mut f) };
        if code != 0 || f.is_null() {
            tracing::warn!("Streamline: no {} ({}, {code})", name.to_string_lossy(), abi::result_name(code));
            return None;
        }
        Some(f)
    };
    macro_rules! f {
        ($feature:expr, $name:literal, $t:ty) => {
            // SAFETY: the function of that name has the header's signature.
            function($feature, $name).map(|f| unsafe { std::mem::transmute::<*mut c_void, $t>(f) })
        };
    }
    let mut functions = Functions::default();
    if plan.dlss && supported(sl, luid, "DLSS Super Resolution", abi::FEATURE_DLSS) {
        functions.dlss_optimal = f!(abi::FEATURE_DLSS, c"slDLSSGetOptimalSettings", abi::SlDlssGetOptimalSettings);
        functions.dlss_set_options = f!(abi::FEATURE_DLSS, c"slDLSSSetOptions", abi::SlDlssSetOptions);
        log_version(sl, abi::FEATURE_DLSS, "DLSS Super Resolution");
        DLSS_READY.store(functions.dlss_optimal.is_some() && functions.dlss_set_options.is_some(), Release);
    }
    let mut queue = None;
    if plan.framegen
        && supported(sl, luid, "DLSS Frame Generation", abi::FEATURE_DLSS_G)
        && supported(sl, luid, "Reflex", abi::FEATURE_REFLEX)
    {
        functions.dlssg_set_options = f!(abi::FEATURE_DLSS_G, c"slDLSSGSetOptions", abi::SlDlssgSetOptions);
        functions.dlssg_get_state = f!(abi::FEATURE_DLSS_G, c"slDLSSGGetState", abi::SlDlssgGetState);
        functions.reflex_set_options = f!(abi::FEATURE_REFLEX, c"slReflexSetOptions", abi::SlReflexSetOptions);
        functions.pcl_set_marker = f!(abi::FEATURE_PCL, c"slPCLSetMarker", abi::SlPclSetMarker);
        log_version(sl, abi::FEATURE_DLSS_G, "DLSS Frame Generation");
        log_version(sl, abi::FEATURE_REFLEX, "Reflex");
        let have = functions.dlssg_set_options.is_some()
            && functions.dlssg_get_state.is_some()
            && functions.reflex_set_options.is_some()
            && functions.pcl_set_marker.is_some();
        if have {
            if let Some(reflex) = functions.reflex_set_options {
                let options = abi::ReflexOptions {
                    base: abi::BaseStructure::new(abi::REFLEX_OPTIONS, 1),
                    mode: abi::REFLEX_LOW_LATENCY,
                    frame_limit_us: 0,
                    use_markers_to_optimize: false,
                    virtual_key: 0,
                    id_thread: 0,
                };
                // SAFETY: filled options.
                let code = unsafe { reflex(&options) };
                tracing::info!(code, result = abi::result_name(code), "Streamline: Reflex low latency on (needed by frame generation)");
            }
            queue = proxied_queue(sl, device);
        }
        FG_READY.store(have && queue.is_some(), Release);
        if !(have && queue.is_some()) {
            tracing::warn!("DLSS Frame Generation stays off: the device hand-over to Streamline did not complete");
        }
    } else if plan.framegen {
        tracing::warn!("DLSS Frame Generation stays off on this GPU (RTX 40 or later, hardware-accelerated GPU scheduling on)");
    }
    let _ = FUNCTIONS.set(functions);
    queue
}

fn log_version(sl: &Sl, feature: u32, name: &str) {
    let mut version = abi::FeatureVersion {
        base: abi::BaseStructure::new(abi::FEATURE_VERSION, 1),
        version_sl: abi::Version::default(),
        version_ngx: abi::Version::default(),
    };
    // SAFETY: a structure to fill.
    let code = unsafe { (sl.get_feature_version)(feature, &mut version) };
    if code == 0 {
        tracing::info!(streamline = %version.version_sl, ngx = %version.version_ngx, "Streamline: {name} loaded");
    } else {
        tracing::warn!("Streamline: {name} has no version: {} ({code})", abi::result_name(code));
    }
}

/// The direct queue, made through Streamline's proxy of `device` (frame
/// generation hooks queue creation); the native queue is returned for our
/// use and the proxy kept for the swap chain.
fn proxied_queue(sl: &Sl, device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    let mut raw = device.as_raw();
    // SAFETY: an owned reference of ours; on success `raw` is a new proxy
    // that holds its own reference to the device.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == device.as_raw() {
        tracing::warn!("Streamline: the device was not upgraded: {} ({code})", abi::result_name(code));
        return None;
    }
    // SAFETY: the proxy's one reference, now ours.
    let proxy_device = unsafe { ID3D12Device::from_raw(raw) };
    let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
    // SAFETY: plain queue creation through the proxy.
    let proxy_queue: ID3D12CommandQueue = match unsafe { proxy_device.CreateCommandQueue(&desc) } {
        Ok(q) => q,
        Err(e) => {
            tracing::warn!(error = %e, "Streamline: no queue from the device proxy");
            return None;
        }
    };
    let mut native = std::ptr::null_mut();
    // SAFETY: a proxy queue; the native one comes back with a reference.
    let code = unsafe { (sl.get_native_interface)(proxy_queue.as_raw(), &mut native) };
    if code != 0 || native.is_null() {
        tracing::warn!("Streamline: no native queue behind the proxy: {} ({code})", abi::result_name(code));
        return None;
    }
    // SAFETY: the reference slGetNativeInterface added.
    let native = unsafe { ID3D12CommandQueue::from_raw(native) };
    tracing::info!("Streamline: the direct queue was made through the device proxy (frame generation)");
    let _ = PROXIES.set(Proxies { _device: proxy_device, queue: proxy_queue });
    Some(native)
}

/// For frame generation: Streamline's proxy of `factory` and the queue
/// proxy to make the swap chain with; `None` to make it as before.
pub(crate) fn swap_chain_factory(factory: &IDXGIFactory2) -> Option<(IDXGIFactory2, ID3D12CommandQueue)> {
    if !FG_READY.load(Acquire) {
        return None;
    }
    let sl = SL.get()?;
    let queue = PROXIES.get()?.queue.clone();
    let mut raw = factory.as_raw();
    // SAFETY: as for the device: a new proxy with its own reference.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == factory.as_raw() {
        tracing::warn!("Streamline: the DXGI factory was not upgraded: {} ({code})", abi::result_name(code));
        FG_READY.store(false, Release);
        return None;
    }
    // SAFETY: the proxy's reference, now ours.
    Some((unsafe { IDXGIFactory2::from_raw(raw) }, queue))
}

/// The swap chain was made through the proxy (or not, after all: then
/// frame generation stays off).
pub(crate) fn swap_chain_made(proxied: bool, error: Option<&windows::core::Error>) {
    SWAP_CHAIN_PROXIED.store(proxied, Release);
    if proxied {
        tracing::info!("Streamline: our swap chain is Streamline's proxy; DLSS Frame Generation can run on its presents");
    } else {
        FG_READY.store(false, Release);
        tracing::warn!(error = error.map(|e| e.to_string()).unwrap_or_default(),
            "Streamline: the swap chain could not be made through the proxy; made as before, frame generation off");
    }
}

/// `VICTORY_STREAMLINE_PRESENT=1`, DLSS without frame generation:
/// Streamline's proxy of `swap_chain`, whose Present runs Streamline's
/// hooks first (its common plugin frees what it retired at each present;
/// without it, it logs "presentCommon() was not observed" and frees
/// nothing it retired). `swap_chain` itself otherwise.
pub(crate) fn present_hooked(swap_chain: IDXGISwapChain3) -> IDXGISwapChain3 {
    let (Some(plan), Some(sl)) = (PLAN.get(), SL.get()) else { return swap_chain };
    if !plan.present_hook || !DLSS_READY.load(Acquire) || SWAP_CHAIN_PROXIED.load(Acquire) {
        return swap_chain;
    }
    let mut raw = swap_chain.as_raw();
    // SAFETY: an owned reference of ours; on success `raw` is a new proxy
    // that holds its own reference to the swap chain.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == swap_chain.as_raw() {
        tracing::warn!("Streamline: the swap chain was not upgraded: {} ({code}); presents stay unseen by Streamline", abi::result_name(code));
        return swap_chain;
    }
    tracing::info!("Streamline: our swap chain is Streamline's proxy of it (VICTORY_STREAMLINE_PRESENT=1): it sees every present");
    PRESENT_HOOKED.store(true, Release);
    // SAFETY: the proxy's one reference, now ours; it implements the swap
    // chain interfaces up to IDXGISwapChain4 and holds the swap chain.
    unsafe { IDXGISwapChain3::from_raw(raw) }
}

fn frame_token(sl: &Sl, index: u32) -> Option<*mut abi::FrameToken> {
    let mut token = std::ptr::null_mut();
    // SAFETY: an out pointer and an index.
    let code = unsafe { (sl.get_new_frame_token)(&mut token, &index) };
    (code == 0 && !token.is_null()).then_some(token)
}

/// An upscaling FSR does after all (DLSS failed or did not take it).
pub fn forwarded() {
    FORWARDED.fetch_add(1, Relaxed);
}

/// DLSS in place of FSR's dispatch, recorded into the open host list
/// `list` with the host textures `textures` in the states given (left in
/// them). `camera` is what the title's dispatch names. `Err` (said for the
/// first few): nothing was recorded, and FSR is to run.
pub fn evaluate(list: &ID3D12GraphicsCommandList, textures: &Textures, camera: &Camera, pre_exposure: f32) -> Result<(), String> {
    if !upscaling() {
        return Err("DLSS is not ready".into());
    }
    let Some(plan) = PLAN.get() else { return Err("Streamline is not loaded".into()) };
    let mut given: Textures = textures.clone();
    if !plan.reactive {
        given[REACTIVE] = None;
    }
    if camera.flags & plan::FFX_AUTO_EXPOSURE != 0 {
        given[EXPOSURE] = None;
    }
    given[5] = None;
    let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
    let recorded = if [COLOUR, DEPTH, MOTION, OUTPUT].iter().all(|&i| given[i].is_some()) {
        record(list.as_raw(), &given, camera, pre_exposure, id)
    } else {
        Err("a required texture (colour, depth, motion vectors, output) is missing".into())
    };
    match recorded {
        Ok(r) => {
            EVALUATED.fetch_add(1, Relaxed);
            let all = EVALUATED_ALL.fetch_add(1, Relaxed) + 1;
            if all == 1 || r.changed {
                tracing::info!(
                    render = ?camera.render,
                    output = ?camera.output,
                    mode = plan::sl_mode_name(r.mode),
                    preset = plan.preset,
                    optimal = ?r.optimal,
                    hdr = camera.flags & plan::FFX_HIGH_DYNAMIC_RANGE != 0,
                    depth_inverted = camera.depth_inverted(),
                    auto_exposure = given[EXPOSURE].is_none(),
                    reactive = given[REACTIVE].is_some(),
                    display_motion_vectors = camera.display_motion_vectors(),
                    jitter = ?r.jitter,
                    mvec_scale = ?r.mvec_scale,
                    near = camera.near,
                    far = camera.far,
                    fov = camera.fov_y,
                    formats = ?formats(&given),
                    evaluations = all,
                    "DLSS: upscaling recorded in place of FSR's"
                );
            }
            Ok(())
        }
        Err(why) => {
            let failed = FAILED.fetch_add(1, Relaxed);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Relaxed) < 8 {
                tracing::warn!(id, failed, "DLSS: the upscaling was not recorded: {why}; FSR does it");
            }
            Err(why)
        }
    }
}

fn formats(textures: &Textures) -> Vec<i32> {
    textures
        .iter()
        .flatten()
        .map(|(t, _)| {
            // SAFETY: a live texture.
            unsafe { t.GetDesc() }.Format.0
        })
        .collect()
}

/// What [`record`] recorded.
struct Recorded {
    mode: u32,
    optimal: Option<[u32; 2]>,
    /// Another mode or size than the last time.
    changed: bool,
    jitter: [f32; 2],
    mvec_scale: [f32; 2],
}

/// The DLSS evaluation of `textures` recorded into the open command list
/// `list`: the mode whose render size holds the title's, the options, the
/// frame's constants (frame `id` of the upscaling's viewport), the textures
/// as local tags. The textures are left in the states given.
fn record(list: *mut c_void, textures: &Textures, camera: &Camera, pre_exposure: f32, id: u64) -> Result<Recorded, String> {
    let (Some(plan), Some(sl), Some(functions)) = (PLAN.get(), SL.get(), FUNCTIONS.get()) else {
        return Err("Streamline is not ready".into());
    };
    let (Some(optimal_of), Some(set_options)) = (functions.dlss_optimal, functions.dlss_set_options) else {
        return Err("no DLSS functions".into());
    };
    let mut calls = lock(&CALLS);
    let output = camera.output;
    let mut optimal = |mode: u32| -> Option<[u32; 2]> {
        if let Some(&(_, _, size)) = calls.optimal.iter().find(|(o, m, _)| *o == output && *m == mode) {
            return size;
        }
        let options = abi::DlssOptions::new(mode, output, plan.preset);
        let mut settings = abi::DlssOptimalSettings::default();
        // SAFETY: filled options and a structure to fill.
        let code = unsafe { optimal_of(&options, &mut settings) };
        let size = (code == 0 && settings.optimal_render_width > 0)
            .then_some([settings.optimal_render_width, settings.optimal_render_height]);
        calls.optimal.push((output, mode, size));
        size
    };
    let sizes: Vec<(u32, Option<[u32; 2]>)> = plan::MODES.iter().map(|&m| (m, optimal(m))).collect();
    let optimal_of_mode = |m: u32| sizes.iter().find(|s| s.0 == m).and_then(|s| s.1);
    let mode = plan::pick_mode(camera.render, output, optimal_of_mode)
        .ok_or_else(|| format!("no DLSS mode takes a {:?} render for a {output:?} output", camera.render))?;
    let mut options = abi::DlssOptions::new(mode, output, plan.preset);
    options.pre_exposure = if pre_exposure > 0.0 && pre_exposure.is_finite() { pre_exposure } else { 1.0 };
    options.color_buffers_hdr = abi::boolean(camera.flags & plan::FFX_HIGH_DYNAMIC_RANGE != 0);
    options.use_auto_exposure = abi::boolean(textures[EXPOSURE].is_none());
    let viewport = abi::ViewportHandle::new(VIEWPORT_DLSS);
    // SAFETY: filled options for our viewport.
    let code = unsafe { set_options(&viewport, &options) };
    if code != 0 {
        return Err(format!("slDLSSSetOptions: {} ({code})", abi::result_name(code)));
    }
    let changed = calls.last != Some((mode, camera.render, output));
    calls.last = Some((mode, camera.render, output));
    let token = frame_token(sl, id as u32).ok_or("no frame token")?;
    let constants = camera.constants(plan.jitter, plan.mvec);
    // SAFETY: constants for this frame and viewport.
    let code = unsafe { (sl.set_constants)(&constants, token, &viewport) };
    if code != 0 {
        return Err(format!("slSetConstants: {} ({code})", abi::result_name(code)));
    }
    let kinds = [
        (COLOUR, abi::BUFFER_SCALING_INPUT_COLOR, camera.render),
        (DEPTH, abi::BUFFER_DEPTH, camera.render),
        (MOTION, abi::BUFFER_MOTION_VECTORS, camera.motion_size()),
        (EXPOSURE, abi::BUFFER_EXPOSURE, [1, 1]),
        (REACTIVE, abi::BUFFER_BIAS_CURRENT_COLOR_HINT, camera.render),
        (OUTPUT, abi::BUFFER_SCALING_OUTPUT_COLOR, output),
    ];
    let mut resources: Vec<(abi::Resource, u32, [u32; 2])> = kinds
        .iter()
        .filter_map(|&(i, kind, size)| {
            textures[i].as_ref().map(|(t, state)| (abi::Resource::texture(t.as_raw(), *state), kind, size))
        })
        .collect();
    let mut tags: Vec<abi::ResourceTag> = resources
        .iter_mut()
        .map(|(r, kind, size)| abi::ResourceTag::new(r, *kind, abi::VALID_UNTIL_EVALUATE, abi::Extent::sized(*size)))
        .collect();
    let mut inputs: Vec<*const abi::BaseStructure> = vec![std::ptr::from_ref(&viewport.base)];
    inputs.extend(tags.iter_mut().map(|t| std::ptr::from_ref(&t.base)));
    // SAFETY: an open command list; inputs that live through the call.
    let code = unsafe { (sl.evaluate_feature)(abi::FEATURE_DLSS, token, inputs.as_ptr(), inputs.len() as u32, list) };
    if code != 0 {
        return Err(format!("slEvaluateFeature: {} ({code})", abi::result_name(code)));
    }
    Ok(Recorded { mode, optimal: optimal_of_mode(mode), changed, jitter: constants.jitter_offset, mvec_scale: constants.mvec_scale })
}

/// The title's upscaler context is destroyed (after the submitted work has
/// run): what DLSS made for it goes.
pub fn upscaler_destroyed() {
    let (Some(sl), true) = (SL.get(), DLSS_READY.load(Acquire)) else { return };
    let viewport = abi::ViewportHandle::new(VIEWPORT_DLSS);
    let mut calls = lock(&CALLS);
    // SAFETY: our viewport; nothing that names it is in flight.
    let code = unsafe { (sl.free_resources)(abi::FEATURE_DLSS, &viewport) };
    calls.last = None;
    tracing::info!(code, result = abi::result_name(code), "DLSS: the title's upscaler was destroyed; DLSS let go of its resources");
}

// ---------------------------------------------------------------------------
// Frame generation: the inputs of each upscaling, paired with a present.

/// Copies of an upscaling's depth and motion vectors kept for the present
/// they are for (ours, always a copy's destination), and how the upscaling
/// named the camera.
struct Noted {
    id: u64,
    /// The title's command list it was recorded on.
    list: usize,
    /// The title's present it is for ([`submitted`] sets it again).
    target: u64,
    submitted: bool,
    depth: ID3D12Resource,
    motion: ID3D12Resource,
    camera: Camera,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Noted {}

static PENDING: Mutex<Vec<Noted>> = Mutex::new(Vec::new());
static NOTED_NEXT: AtomicU64 = AtomicU64::new(0);
/// Whether any noted list was seen submitted (before then a present takes
/// what was noted for it at record time).
static SUBMITS_SEEN: AtomicBool = AtomicBool::new(false);

/// Copies in turn: a present may still be read by frame generation while
/// the next frames' lists record.
const COPIES: usize = 3;

struct CopyTextures {
    depth: D3D12_RESOURCE_DESC,
    motion: D3D12_RESOURCE_DESC,
    pairs: Vec<(ID3D12Resource, ID3D12Resource)>,
}

// SAFETY: as above.
unsafe impl Send for CopyTextures {}

static COPY_TEXTURES: Mutex<Option<CopyTextures>> = Mutex::new(None);

fn same(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    (a.Dimension, a.Width, a.Height, a.DepthOrArraySize, a.MipLevels, a.Format, a.Flags)
        == (b.Dimension, b.Width, b.Height, b.DepthOrArraySize, b.MipLevels, b.Format, b.Flags)
        && a.SampleDesc.Count == b.SampleDesc.Count
}

fn made_like(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Alignment: 0, Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN, ..*desc };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain texture creation.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATES(COPY_DEST as i32), None, &mut made)?
    };
    made.ok_or_else(windows::core::Error::empty)
}

/// Copy pair `id` for textures like `depth` and `motion` (made again when
/// they change).
fn copy_pair(depth: &ID3D12Resource, motion: &ID3D12Resource, id: u64) -> Option<(ID3D12Resource, ID3D12Resource)> {
    // SAFETY: live textures.
    let (dd, md) = unsafe { (depth.GetDesc(), motion.GetDesc()) };
    let mut textures = lock(&COPY_TEXTURES);
    if textures.as_ref().is_none_or(|t| !same(&t.depth, &dd) || !same(&t.motion, &md)) {
        let device = crate::external::host_device()?;
        let mut pairs = Vec::with_capacity(COPIES);
        for _ in 0..COPIES {
            match (made_like(&device, &dd), made_like(&device, &md)) {
                (Ok(d), Ok(m)) => pairs.push((d, m)),
                (Err(e), _) | (_, Err(e)) => {
                    once!(warn, error = %e, "DLSS Frame Generation: no textures for the copies of depth and motion vectors; it stays off");
                    return None;
                }
            }
        }
        *textures = Some(CopyTextures { depth: dd, motion: md, pairs });
    }
    textures.as_ref().map(|t| t.pairs[(id % COPIES as u64) as usize].clone())
}

/// Whether [`note_for_framegen`] is to be called at each upscaling.
pub fn framegen_noting() -> bool {
    framegen_running()
}

/// Frame generation: right behind an upscaling recorded on `rec` (the host
/// list of the title's list `title_list`), its depth and motion vectors
/// (title objects, read by the upscaling in `depth_state` and
/// `motion_state`, host states) are copied into textures of ours, for the
/// present after the title submits that list; they are put back in those
/// states.
pub fn note_for_framegen(
    rec: &crate::external::Recording<'_>,
    title_list: usize,
    depth: crate::object::This,
    depth_state: u32,
    motion: crate::object::This,
    motion_state: u32,
    camera: &Camera,
) {
    if !framegen_running() {
        return;
    }
    let id = NOTED_NEXT.fetch_add(1, Relaxed) + 1;
    let (Some((d, ds)), Some((m, ms))) = (rec.texture(depth, COPY_SOURCE), rec.texture(motion, COPY_SOURCE)) else {
        once!(warn, "DLSS Frame Generation: the upscaling's depth or motion vectors have no host texture; not noted");
        return;
    };
    if ds != COPY_SOURCE || ms != COPY_SOURCE {
        once!(warn, depth = ds, motion = ms, "DLSS Frame Generation: depth or motion vectors cannot be copied; not noted");
        let _ = (rec.texture(depth, depth_state), rec.texture(motion, motion_state));
        return;
    }
    let Some((dc, mc)) = copy_pair(&d, &m, id) else {
        let _ = (rec.texture(depth, depth_state), rec.texture(motion, motion_state));
        return;
    };
    // SAFETY: an open list; the sources are copy sources in it, ours stay
    // copy destinations; the same descriptions.
    unsafe {
        rec.commands().CopyResource(&dc, &d);
        rec.commands().CopyResource(&mc, &m);
    }
    let _ = (rec.texture(depth, depth_state), rec.texture(motion, motion_state));
    let mut pending = lock(&PENDING);
    pending.retain(|n| id.saturating_sub(n.id) < 16);
    pending.push(Noted {
        id,
        list: title_list,
        target: crate::queue::presents_asked() + 1,
        submitted: false,
        depth: dc,
        motion: mc,
        camera: *camera,
    });
}

/// The title submits `lists` (its `ExecuteCommandLists`, in its order): the
/// upscalings noted on them belong to its next present.
pub(crate) fn submitted(lists: &[crate::object::This]) {
    if !framegen_running() || lists.is_empty() {
        return;
    }
    let next = crate::queue::presents_asked() + 1;
    let mut pending = lock(&PENDING);
    for n in pending.iter_mut().filter(|n| !n.submitted && lists.iter().any(|&l| l as usize == n.list)) {
        n.target = next;
        n.submitted = true;
        SUBMITS_SEEN.store(true, Relaxed);
    }
}

/// The newest noted upscaling for present `frame` (once lists are seen
/// submitted, one whose list was); those for it and earlier ones go.
/// `key`: an entry's id, target present and whether its list was submitted.
fn take_for<T>(pending: &mut Vec<T>, frame: u64, submits_seen: bool, key: impl Fn(&T) -> (u64, u64, bool)) -> Option<T> {
    let ready = |n: &T| {
        let (_, target, submitted) = key(n);
        target <= frame && (submitted || !submits_seen)
    };
    let at = pending
        .iter()
        .enumerate()
        .filter(|(_, n)| ready(n) && key(n).1 == frame)
        .max_by_key(|(_, n)| key(n).0)
        .map(|(i, _)| i);
    let taken = at.map(|i| pending.swap_remove(i));
    pending.retain(|n| !ready(n));
    taken
}

/// The planes a present shows (Series S: the scene and the interface over
/// it), the host states they are in, and the back buffer's size.
pub(crate) struct Planes<'a> {
    pub base: (&'a ID3D12Resource, u32),
    pub overlay: Option<(&'a ID3D12Resource, u32)>,
    pub size: [u32; 2],
}

/// What [`present_begins`] began, for [`present_ends`].
pub(crate) struct Presenting {
    token: *mut abi::FrameToken,
    frame: u32,
}

/// Before our swap chain's Present of title frame `frame`: with frame
/// generation, the frame's latency markers, constants and tags, and whether
/// frame generation runs on it (it does when an upscaling was noted for it).
pub(crate) fn present_begins(frame: u64, planes: Planes<'_>) -> Option<Presenting> {
    line();
    if !framegen_running() {
        return None;
    }
    let (sl, functions, plan) = (SL.get()?, FUNCTIONS.get()?, PLAN.get()?);
    let (set_options, marker) = (functions.dlssg_set_options?, functions.pcl_set_marker?);
    let fresh = take_for(&mut lock(&PENDING), frame, SUBMITS_SEEN.load(Relaxed), |n| (n.id, n.target, n.submitted));
    let frame = frame as u32;
    let token = frame_token(sl, frame)?;
    // SAFETY: markers for a token of ours.
    let mark = |m: u32| unsafe {
        marker(m, token);
    };
    let mut calls = lock(&CALLS);
    if calls.simulating != Some(frame) {
        mark(abi::SIMULATION_START);
    }
    calls.simulating = None;
    mark(abi::SIMULATION_END);
    mark(abi::RENDER_SUBMIT_START);
    mark(abi::RENDER_SUBMIT_END);
    let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
    let on = if let Some(noted) = fresh {
        // (Frame generation reads the camera's planes and matrices: the
        // nearer plane is the near one, whichever way the title names them.)
        let camera = noted.camera.planes_in_order();
        let constants = camera.constants(plan.jitter, plan.mvec);
        // SAFETY: constants for this frame and viewport.
        let code = unsafe { (sl.set_constants)(&constants, token, &viewport) };
        if code != 0 {
            once!(warn, "DLSS Frame Generation: slSetConstants: {} ({code})", abi::result_name(code));
        }
        let mut resources = vec![
            (abi::Resource::texture(noted.depth.as_raw(), COPY_DEST), abi::BUFFER_DEPTH, camera.render),
            (abi::Resource::texture(noted.motion.as_raw(), COPY_DEST), abi::BUFFER_MOTION_VECTORS, camera.motion_size()),
        ];
        // Two planes: the scene is the colour without the interface, the
        // interface plane its colour and alpha (premultiplied, as `compose`
        // blends it).
        if let (Some((over, over_state)), true) = (planes.overlay, plan.hudless) {
            resources.push((abi::Resource::texture(planes.base.0.as_raw(), planes.base.1), abi::BUFFER_HUDLESS_COLOR, planes.size));
            resources.push((abi::Resource::texture(over.as_raw(), over_state), abi::BUFFER_UI_COLOR_AND_ALPHA, planes.size));
        }
        let tags: Vec<abi::ResourceTag> = resources
            .iter_mut()
            .map(|(r, kind, size)| abi::ResourceTag::new(r, *kind, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(*size)))
            .collect();
        // SAFETY: tags of live textures in the states they are in at the
        // present (ours stay copy destinations; the planes as given).
        let code = unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
        if code != 0 {
            once!(warn, "DLSS Frame Generation: slSetTagForFrame: {} ({code})", abi::result_name(code));
        }
        once!(
            info,
            render = ?camera.render,
            output = ?camera.output,
            back_buffer = ?planes.size,
            interface_plane = planes.overlay.is_some() && plan.hudless,
            near = constants.camera_near,
            far = constants.camera_far,
            fov = constants.camera_fov,
            depth_inverted = camera.depth_inverted(),
            jitter = ?constants.jitter_offset,
            mvec_scale = ?constants.mvec_scale,
            "DLSS Frame Generation: first frame with depth and motion vectors tagged"
        );
        code == 0
    } else {
        if calls.framegen_times != 0 {
            // No upscaling this frame (a menu, a load): what was tagged may
            // no longer hold what it did.
            let tags = [abi::BUFFER_DEPTH, abi::BUFFER_MOTION_VECTORS, abi::BUFFER_HUDLESS_COLOR, abi::BUFFER_UI_COLOR_AND_ALPHA]
                .map(|kind| abi::ResourceTag::new(std::ptr::null_mut(), kind, abi::VALID_UNTIL_PRESENT, abi::Extent::default()));
            // SAFETY: null tags.
            unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
        }
        false
    };
    let times = if on { plan.framegen_x } else { 0 };
    if times != calls.framegen_times {
        let mut options = abi::DlssgOptions::new(if on { abi::DLSSG_ON } else { abi::DLSSG_OFF });
        // No more frames than this card and driver generate (the state says: 5 on an RTX 50).
        let mut generated = plan.framegen_x.max(2) - 1;
        if on
            && generated > 1
            && let Some(get_state) = functions.dlssg_get_state
        {
            let mut state = abi::DlssgState::default();
            // SAFETY: a structure to fill, no options.
            let code = unsafe { get_state(&viewport, &mut state, std::ptr::null()) };
            let most = if code == 0 { state.num_frames_to_generate_max.max(1) } else { 1 };
            if generated > most {
                once!(warn, asked = generated + 1, given = most + 1, "DLSS Frame Generation: more frames asked than this card generates (VICTORY_FRAMEGEN_X)");
                generated = most;
            }
        }
        options.num_frames_to_generate = generated;
        options.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        options.num_back_buffers = crate::host::BUFFERS;
        options.color_width = planes.size[0];
        options.color_height = planes.size[1];
        options.on_error_callback = Some(present_error);
        // SAFETY: filled options for viewport 0, on the presenting thread.
        let code = unsafe { set_options(&viewport, &options) };
        tracing::info!(frame, on, times = generated + 1, code, result = abi::result_name(code), "DLSS Frame Generation switched");
        // 39, "warning: out of VRAM": set all the same, with the card past its budget.
        if code == 39 {
            tracing::warn!("DLSS Frame Generation is on with the card's memory past its budget: frames may come unevenly");
        }
        if code == 0 || code == 39 {
            calls.framegen_times = times;
        }
    }
    if calls.framegen_times != 0 {
        FG_ON.fetch_add(1, Relaxed);
        let presents = FG_ON_ALL.fetch_add(1, Relaxed) + 1;
        if (presents == 1 || presents == 240)
            && let Some(host) = crate::host::made_host()
        {
            host.log_video_memory(if presents == 1 {
                "right before the first present with DLSS Frame Generation on"
            } else {
                "240 presents with DLSS Frame Generation on later"
            });
        }
    } else {
        FG_OFF.fetch_add(1, Relaxed);
    }
    drop(calls);
    mark(abi::PRESENT_START);
    Some(Presenting { token, frame })
}

unsafe extern "C" fn present_error(error: *const i32) {
    // SAFETY: the error for the call.
    let code = unsafe { error.as_ref() }.copied().unwrap_or(0);
    once!(warn, hresult = format_args!("{:#x}", code as u32), "DLSS Frame Generation: a present failed");
}

/// After our swap chain's Present: the frame's last marker, the next
/// frame's first, and what frame generation reports.
pub(crate) fn present_ends(presenting: Option<Presenting>) {
    let Some(Presenting { token, frame }) = presenting else { return };
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else { return };
    let (Some(marker), Some(get_state)) = (functions.pcl_set_marker, functions.dlssg_get_state) else { return };
    // SAFETY: a marker for this frame's token.
    unsafe { marker(abi::PRESENT_END, token) };
    let mut calls = lock(&CALLS);
    if let Some(next) = frame_token(sl, frame.wrapping_add(1)) {
        // SAFETY: as above, for the next frame.
        unsafe { marker(abi::SIMULATION_START, next) };
        calls.simulating = Some(frame.wrapping_add(1));
    }
    if calls.framegen_times != 0 {
        let mut state = abi::DlssgState::default();
        let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
        // SAFETY: a structure to fill, no options (no estimate asked).
        let code = unsafe { get_state(&viewport, &mut state, std::ptr::null()) };
        if code == 0 {
            FG_SHOWN.fetch_add(u64::from(state.num_frames_actually_presented), Relaxed);
            FG_SHOWN_ALL.fetch_add(u64::from(state.num_frames_actually_presented), Relaxed);
            let before = FG_STATUS.swap(state.status, Relaxed);
            if state.status != before {
                tracing::warn!(
                    status = format_args!("{:#x}", state.status),
                    "DLSS Frame Generation status changed (0 ok, 1 output too small, 2 Reflex not seen, 4 HDR format, 8 constants invalid, 16 back buffer index not asked)"
                );
            }
        }
    }
}

/// Our swap chain's buffers are about to be made again: frame generation is
/// off until the next present with an upscaling (Streamline asks so).
pub(crate) fn resizing() {
    if !framegen_running() {
        return;
    }
    let Some(set_options) = FUNCTIONS.get().and_then(|f| f.dlssg_set_options) else { return };
    let mut calls = lock(&CALLS);
    if calls.framegen_times != 0 {
        let options = abi::DlssgOptions::new(abi::DLSSG_OFF);
        let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
        // SAFETY: filled options.
        unsafe { set_options(&viewport, &options) };
        calls.framegen_times = 0;
    }
}

/// Every five seconds, from the presents: what DLSS and frame generation did.
fn line() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let Some(plan) = PLAN.get() else { return };
    {
        let mut last = lock(&LAST);
        let now = std::time::Instant::now();
        match *last {
            None => {
                *last = Some(now);
                return;
            }
            Some(t) if now.duration_since(t).as_secs() < 5 => return,
            _ => *last = Some(now),
        }
    }
    let [done, failed, forwarded, on, off, shown] =
        [&EVALUATED, &FAILED, &FORWARDED, &FG_ON, &FG_OFF, &FG_SHOWN].map(|c| c.swap(0, Relaxed));
    if plan.dlss {
        tracing::info!(
            "DLSS in the last 5 s: {done} upscalings by DLSS, {failed} failed, {forwarded} by FSR ({} by DLSS so far){}",
            EVALUATED_ALL.load(Relaxed),
            if upscaling() { "" } else { "; DLSS is not running (see above)" }
        );
    }
    if plan.framegen {
        tracing::info!(
            "DLSS Frame Generation in the last 5 s: {on} presents with it on, {off} off, {shown} frames shown by it (status {:#x}){}",
            FG_STATUS.load(Relaxed),
            if framegen_running() { "" } else { "; not running (see above)" }
        );
    }
}

// ---------------------------------------------------------------------------
// `victory dlss-check`: the library on this PC, without the title.

/// `victory dlss-check`: Streamline, DLSS and DLSS Frame Generation on this
/// PC, without the title. The library loads (signature, `slInit`), a device
/// of our own is handed over and what this GPU supports is said; DLSS runs
/// three times on stand-in textures of `mode`'s render size for `output`;
/// with `present`, about three seconds of presents in a window of ours
/// with frame generation on stand-in depth and motion vectors. Ends with
/// `slShutdown`. The lines say what happened.
pub fn check(asked: &Asked, output: [u32; 2], present: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let Some(dir) = asked.dir.clone() else {
        return vec!["VICTORY_STREAMLINE_DIR is not set (the Streamline SDK's bin\\x64 folder)".into()];
    };
    let mut asked = asked.clone();
    asked.dlss = true;
    asked.framegen = present && !asked.present_hook;
    if let Err(why) = load_and_init(&asked, &dir) {
        return vec![format!("Streamline did not load from {}: {why}", dir.display())];
    }
    let _ = PLAN.set(asked.clone());
    lines.push(format!("Streamline loaded from {}", dir.display()));
    let device = match victory_shader::emit::host::create_preferred_device() {
        Ok(d) => d,
        Err(e) => {
            lines.push(format!("no D3D12 device: {e}"));
            return lines;
        }
    };
    let queue = device_made(&device);
    let (dlss, framegen) = (DLSS_READY.load(Acquire), FG_READY.load(Acquire));
    lines.push(format!("device handed over: DLSS ready {dlss}, frame generation ready {framegen} (see the log for what this GPU supports)"));
    let run = check_run(&device, queue, output, asked.mode, dlss, framegen && present, &mut lines);
    if let Err(e) = run {
        lines.push(format!("the check stopped: {e}"));
    }
    if let Some(sl) = SL.get() {
        resizing();
        for ready in [&FG_READY, &DLSS_READY, &SWAP_CHAIN_PROXIED] {
            ready.store(false, Release);
        }
        // SAFETY: initialised; nothing of it is in use or called from here on.
        let code = unsafe { (sl.shutdown)() };
        lines.push(format!("Streamline shut down: {} ({code})", abi::result_name(code)));
    }
    lines
}

fn check_run(
    device: &ID3D12Device,
    queue: Option<ID3D12CommandQueue>,
    output: [u32; 2],
    mode: Mode,
    dlss: bool,
    present: bool,
    lines: &mut Vec<String>,
) -> windows::core::Result<()> {
    use windows::Win32::Graphics::Dxgi::Common::*;
    let queue = match queue {
        Some(q) => q,
        // SAFETY: plain queue creation.
        None => unsafe {
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })?
        },
    };
    let render = mode.render_size(output);
    let camera = Camera {
        jitter: [0.0, 0.0],
        motion_scale: [render[0] as f32, render[1] as f32],
        render,
        output,
        // (The far plane first, as the title names them.)
        near: 10_000.0,
        far: 0.15,
        fov_y: 1.0,
        reset: true,
        flags: plan::FFX_HIGH_DYNAMIC_RANGE | plan::FFX_DEPTH_INVERTED | plan::FFX_AUTO_EXPOSURE,
    };
    let depth = texture(device, render, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
    let motion = texture(device, render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
    let colour = texture(device, render, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
    let out = texture(device, output, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, UNORDERED)?;
    // SAFETY: plain object creation and use; everything waits for the card.
    unsafe {
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
        list.Close()?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let mut value = 0;
        let mut wait = |queue: &ID3D12CommandQueue| -> windows::core::Result<()> {
            value += 1;
            queue.Signal(&fence, value)?;
            while fence.GetCompletedValue() < value {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Ok(())
        };
        if dlss {
            let mut textures: Textures = Default::default();
            textures[COLOUR] = Some((colour, SHADER_READ));
            textures[DEPTH] = Some((depth.clone(), SHADER_READ));
            textures[MOTION] = Some((motion.clone(), SHADER_READ));
            textures[OUTPUT] = Some((out, UNORDERED));
            for round in 0..3 {
                allocator.Reset()?;
                list.Reset(&allocator, None)?;
                let recorded = evaluate(&list, &textures, &camera, 1.0);
                list.Close()?;
                queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                wait(&queue)?;
                if let Err(e) = device.GetDeviceRemovedReason() {
                    lines.push(format!("the device was removed after DLSS ran: {e}"));
                    return Ok(());
                }
                match recorded {
                    Ok(()) if round == 0 => {
                        let calls = lock(&CALLS);
                        let mode = calls.last.map_or("?", |l| plan::sl_mode_name(l.0));
                        let sizes: Vec<String> = calls
                            .optimal
                            .iter()
                            .filter(|(o, _, _)| *o == output)
                            .map(|&(_, m, s)| format!("{} {:?}", plan::sl_mode_name(m), s))
                            .collect();
                        lines.push(format!("DLSS ran on the GPU: {render:?} -> {output:?} as {mode}; render sizes for {output:?}: {}", sizes.join(", ")));
                    }
                    Ok(()) => {}
                    Err(why) => {
                        lines.push(format!("DLSS did not run: {why}"));
                        return Ok(());
                    }
                }
            }
            lines.push("DLSS ran three times on stand-in textures; the device is fine".into());
        }
        if !present {
            return Ok(());
        }
        let hwnd = check_window(output)?;
        let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: output[0],
            Height: output[1],
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: crate::host::BUFFERS,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let Some((proxy, proxy_queue)) = swap_chain_factory(&factory) else {
            lines.push("frame generation is not ready: no presents tried".into());
            return Ok(());
        };
        let swap_chain = match proxy.CreateSwapChainForHwnd(&proxy_queue, hwnd, &desc, None, None).and_then(|s| s.cast::<IDXGISwapChain3>()) {
            Ok(s) => {
                swap_chain_made(true, None);
                s
            }
            Err(e) => {
                swap_chain_made(false, Some(&e));
                lines.push(format!("the swap chain was not made through Streamline's proxy: {e}"));
                return Ok(());
            }
        };
        let (on, shown) = (FG_ON_ALL.load(Relaxed), FG_SHOWN_ALL.load(Relaxed));
        let base = swap_chain.GetBuffer::<ID3D12Resource>(0)?;
        let presents = 180u64;
        for frame in 1..=presents {
            lock(&PENDING).push(Noted {
                id: frame,
                list: 0,
                target: frame,
                submitted: true,
                depth: depth.clone(),
                motion: motion.clone(),
                camera,
            });
            // (The stand-ins are shader resources: tagged as copies they would
            // be told the wrong state, so they are moved to copy destinations.)
            if frame == 1 {
                allocator.Reset()?;
                list.Reset(&allocator, None)?;
                list.ResourceBarrier(&[
                    crate::host::transition(&depth, D3D12_RESOURCE_STATES(SHADER_READ as i32), D3D12_RESOURCE_STATES(COPY_DEST as i32)),
                    crate::host::transition(&motion, D3D12_RESOURCE_STATES(SHADER_READ as i32), D3D12_RESOURCE_STATES(COPY_DEST as i32)),
                ]);
                list.Close()?;
                queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                wait(&queue)?;
            }
            let presenting = present_begins(frame, Planes { base: (&base, 0), overlay: None, size: output });
            let hr = swap_chain.Present(0, DXGI_PRESENT(0));
            present_ends(presenting);
            if hr.is_err() {
                lines.push(format!("a present failed: {hr:?}"));
                break;
            }
            pump_messages();
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        wait(&queue)?;
        lines.push(format!(
            "frame generation: {presents} presents, {} with it on, {} frames shown by it, status {:#x} (0 is fine)",
            FG_ON_ALL.load(Relaxed) - on,
            FG_SHOWN_ALL.load(Relaxed) - shown,
            FG_STATUS.load(Relaxed),
        ));
        if let Err(e) = device.GetDeviceRemovedReason() {
            lines.push(format!("the device was removed while presenting: {e}"));
        }
        resizing();
        drop(base);
        drop(swap_chain);
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
    }
    Ok(())
}

/// A plain window of ours for [`check`]'s presents.
fn check_window(size: [u32; 2]) -> windows::core::Result<windows::Win32::Foundation::HWND> {
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;
    // SAFETY: a window of the system's static class, owned by this thread.
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("VictoryX DLSS check"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            size[0] as i32,
            size[1] as i32,
            None,
            None,
            None,
            None,
        )?;
        Ok(hwnd)
    }
}

fn pump_messages() {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let mut msg = MSG::default();
    // SAFETY: this thread's own messages.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// A stand-in texture for [`check`] (its contents are whatever the memory held).
fn texture(
    device: &ID3D12Device,
    size: [u32; 2],
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    state: u32,
) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain texture creation.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATES(state as i32), None, &mut made)?
    };
    made.ok_or_else(windows::core::Error::empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dlss_is_given_up_only_when_nearly_every_upscaling_fails() {
        assert!(!dlss_failing(89, 89));
        assert!(dlss_failing(90, 90));
        assert!(dlss_failing(90, 100));
        assert!(!dlss_failing(90, 101));
        assert!(!dlss_failing(5, 600));
    }

    #[test]
    fn switches_read_from_the_environment() {
        let asked = |vars: &[(&str, &str)]| {
            let vars: Vec<(String, String)> = vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            Asked::from(move |name| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()))
        };
        let off = asked(&[]).unwrap();
        assert!(!off.any());
        assert_eq!((off.mode, off.preset, off.framegen_x, off.reactive, off.hudless), (Mode::Quality, 0, 2, true, true));
        assert!(off.dir.is_none());
        let on = asked(&[
            ("VICTORY_DLSS", "1"),
            ("VICTORY_FRAMEGEN", "1"),
            ("VICTORY_DLSS_MODE", "Performance"),
            ("VICTORY_DLSS_PRESET", "k"),
            ("VICTORY_FRAMEGEN_X", "9"),
            ("VICTORY_DLSS_JITTER", "-1,1"),
            ("VICTORY_DLSS_REACTIVE", "0"),
            ("VICTORY_FRAMEGEN_HUDLESS", "0"),
            ("VICTORY_STREAMLINE_DIR", r"C:\sl\bin\x64"),
        ])
        .unwrap();
        assert!(on.dlss && on.framegen && on.any());
        assert_eq!((on.mode, on.preset, on.framegen_x), (Mode::Performance, 11, 6));
        assert_eq!(on.jitter, [-1.0, 1.0]);
        assert!(!on.reactive && !on.hudless);
        assert_eq!(on.dir.as_deref(), Some(Path::new(r"C:\sl\bin\x64")));
        assert!(asked(&[("VICTORY_DLSS_MODE", "fast")]).is_err());
        assert!(asked(&[("VICTORY_DLSS_PRESET", "z")]).is_err());
        assert_eq!(asked(&[("VICTORY_FRAMEGEN_X", "0")]).unwrap().framegen_x, 2);
    }

    fn noted(id: u64, target: u64, submitted: bool) -> Option<(u64, u64, bool)> {
        Some((id, target, submitted))
    }

    fn take(pending: &mut Vec<(u64, u64, bool)>, frame: u64, seen: bool) -> Option<(u64, u64, bool)> {
        take_for(pending, frame, seen, |&n| n)
    }

    #[test]
    fn a_present_takes_the_newest_upscaling_submitted_for_it() {
        let mut p = vec![(1, 5, true), (2, 5, true), (3, 6, false)];
        assert_eq!(take(&mut p, 5, true), noted(2, 5, true));
        assert_eq!(p, vec![(3, 6, false)]);
        // Not submitted yet: not this present's.
        assert_eq!(take(&mut p, 6, true), None);
        assert_eq!(p.len(), 1);
        // Before any submission was seen, the record-time target counts.
        assert_eq!(take(&mut p, 6, false), noted(3, 6, false));
        assert!(p.is_empty());
        // One for a present already gone is dropped.
        let mut p = vec![(4, 3, true)];
        assert_eq!(take(&mut p, 5, true), None);
        assert!(p.is_empty());
    }
}
