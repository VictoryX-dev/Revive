//! Intel XeSS Frame Generation (`libxess_fg.dll` + `libxell.dll`, XeSS SDK 3.0)
//! with dedicated high-priority compute-queue execution (`xefg/lists.rs`).
//!
//! Synthesizes `larpcity/larp#2422` + `#4487` (compute-queue XeFG 2x: 3.7 ms ->
//! 2.0 ms/frame, `Completion` fence state machine, `UI_MODE_AUTO` dynamic
//! HUD-less composition, reverse-Z `dispatch_matrices` fallback) and
//! `skuza-oss/vodka` `xefg.rs` / `MrEikka/jaxe` (GPL-3.0-or-later: `REVIVE_XESS_FG=<2..4>`,
//! `REVIVE_XESS_PATH`, `xefgSwapChainGetProperties` multi-multiplier support up
//! to 4x on Intel Arc and 2x on AMD/NVIDIA, and `xellSleep` latency reduction).
//!
//! Hosted directly inside [`crate::fsrfg::Proxy::XeFg`] and driven by
//! [`crate::dlssfg::present`] with zero modifications to `host.rs`.

pub(crate) mod lists;

use std::ffi::{CStr, c_char, c_void};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_PRIORITY_HIGH,
    D3D12_FENCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_SOURCE, ID3D12CommandQueue, ID3D12Device,
    ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SWAP_CHAIN_DESC1, IDXGIFactory2, IDXGISwapChain3, IDXGISwapChain4,
};
use windows::core::{GUID, Interface};

const FG_DLL: &str = "libxess_fg.dll";
const XELL_DLL: &str = "libxell.dll";
const SUCCESS: i32 = 0;
const INVALID_ARGUMENT: i32 = -4;

// xefg_swapchain.h / xefg_swapchain_d3d12.h (XeSS SDK 3.0.2) + xell.h.
const INIT_INVERTED_DEPTH: u32 = 1 << 0;
const RES_HUDLESS_COLOR: u32 = 0;
const RES_DEPTH: u32 = 1;
const RES_MOTION_VECTOR: u32 = 2;
const RV_ONLY_NOW: u32 = 1;
const UI_MODE_AUTO: u32 = 0;
const UI_MODE_NONE: u32 = 1;
const LOG_WARNING: u32 = 2;
const XELL_SIMULATION_START: u32 = 0;
const XELL_SIMULATION_END: u32 = 1;
const XELL_RENDERSUBMIT_START: u32 = 2;
const XELL_RENDERSUBMIT_END: u32 = 3;
const XELL_PRESENT_START: u32 = 4;
const XELL_PRESENT_END: u32 = 5;

#[repr(C)]
struct InitParams {
    application_swap_chain: *mut c_void,
    init_flags: u32,
    max_interpolated_frames: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
    ui_mode: u32,
}

#[repr(C)]
struct ResourceData {
    kind: u32,
    validity: u32,
    base: [u32; 2],
    size: [u32; 2],
    resource: *mut c_void,
    incoming_state: i32,
}

#[repr(C)]
struct FrameConstants {
    view: [f32; 16],
    projection: [f32; 16],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    reset_history: u32,
    frame_render_time: f32,
}

#[repr(C)]
#[derive(Default)]
struct PresentStatus {
    frames_presented: u32,
    frame_gen_result: i32,
    is_frame_gen_enabled: u32,
}

#[repr(C)]
#[derive(Default)]
struct Properties {
    required_descriptor_count: u32,
    temp_buffer_heap_size: u64,
    temp_texture_heap_size: u64,
    constant_buffer_size: u64,
    max_supported_interpolations: u32,
}

#[repr(C)]
#[derive(Default)]
struct Version {
    major: u16,
    minor: u16,
    patch: u16,
    reserved: u16,
}

#[repr(C)]
struct SleepParams {
    minimum_interval_us: u32,
    /// Bit 0: latency reduction enabled.
    bits: u32,
}

const _: () = {
    assert!(size_of::<InitParams>() == 72);
    assert!(size_of::<ResourceData>() == 40);
    assert!(size_of::<FrameConstants>() == 152);
    assert!(size_of::<Properties>() == 40);
};

type Handle = *mut c_void;
type LogFn = unsafe extern "C" fn(*const c_char, u32, *mut c_void);

struct Module(usize);
impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: owns one `LoadLibraryExW` module handle.
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0 as _) };
    }
}

struct Api {
    _fg_module: Module,
    _xell_module: Module,
    create: unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32,
    set_logging: unsafe extern "C" fn(Handle, u32, LogFn, *mut c_void) -> i32,
    set_latency: unsafe extern "C" fn(Handle, Handle) -> i32,
    init_from_desc: unsafe extern "C" fn(
        Handle,
        HWND,
        *const DXGI_SWAP_CHAIN_DESC1,
        *const c_void,
        *mut c_void,
        *mut c_void,
        *const InitParams,
    ) -> i32,
    swap_chain_ptr: unsafe extern "C" fn(Handle, *const GUID, *mut *mut c_void) -> i32,
    properties: Option<unsafe extern "C" fn(Handle, *mut Properties) -> i32>,
    set_interpolated: Option<unsafe extern "C" fn(Handle, u32) -> i32>,
    set_enabled: unsafe extern "C" fn(Handle, u32) -> i32,
    set_ui_composition: Option<unsafe extern "C" fn(Handle, u32) -> i32>,
    tag_resource: unsafe extern "C" fn(Handle, *mut c_void, u32, *const ResourceData) -> i32,
    tag_constants: unsafe extern "C" fn(Handle, u32, *const FrameConstants) -> i32,
    set_present_id: unsafe extern "C" fn(Handle, u32) -> i32,
    last_status: unsafe extern "C" fn(Handle, *mut PresentStatus) -> i32,
    destroy: unsafe extern "C" fn(Handle) -> i32,
    xell_create: unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32,
    xell_sleep_mode: unsafe extern "C" fn(Handle, *const SleepParams) -> i32,
    xell_sleep: Option<unsafe extern "C" fn(Handle, u32) -> i32>,
    xell_marker: unsafe extern "C" fn(Handle, u32, u32) -> i32,
    xell_destroy: unsafe extern "C" fn(Handle) -> i32,
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();
static VERSION: OnceLock<String> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
static INITIALIZATION_FAILED: AtomicBool = AtomicBool::new(false);
static GENERATED: AtomicU32 = AtomicU32::new(0);
static MAX_INTERPOLATED: AtomicU32 = AtomicU32::new(1);

fn parse_env_multiplier(raw: Option<&str>) -> u32 {
    raw.and_then(|v| {
        v.trim()
            .trim_end_matches(['x', 'X'])
            .parse::<u32>()
            .ok()
            .filter(|n| (2..=4).contains(n))
    })
    .unwrap_or(0)
}

/// Multiplier requested via `REVIVE_XESS_FG=<2..4>` (0 if unset/off).
pub(crate) fn env_multiplier() -> u32 {
    static ENV: OnceLock<u32> = OnceLock::new();
    *ENV.get_or_init(|| parse_env_multiplier(std::env::var("REVIVE_XESS_FG").ok().as_deref()))
}

/// Whether Intel XeFG is requested for this run (via `REVIVE_XESS_FG=<2..4>`
/// or `dlssfg::xefg_requested()`).
pub(crate) fn requested() -> bool {
    env_multiplier() > 0 || crate::dlssfg::xefg_requested()
}

/// Effective target multiplier (`2..=4`, or `0` when inactive).
pub(crate) fn target_multiplier() -> u32 {
    let env = env_multiplier();
    if env > 0 {
        return env;
    }
    if crate::dlssfg::xefg_requested() {
        let count = crate::dlssfg::asked_count();
        if count > 0 {
            return (count + 1).clamp(2, 4);
        }
    }
    0
}

pub(crate) fn ready() -> bool {
    READY.load(Ordering::Acquire)
}

pub(crate) fn generated_each() -> u32 {
    GENERATED.load(Ordering::Relaxed)
}

pub(crate) fn hudless_wanted() -> bool {
    ready()
        && target_multiplier() >= 2
        && API
            .get()
            .is_some_and(|api| api.as_ref().is_ok_and(|a| a.set_ui_composition.is_some()))
}

pub(crate) fn status() -> String {
    let generated = generated_each();
    let ver = VERSION.get().map_or("", String::as_str);
    if INITIALIZATION_FAILED.load(Ordering::Acquire) {
        "XeSS frame generation could not initialize; using native presentation.".to_owned()
    } else if !ready() {
        "XeSS frame generation starts when the swap chain is created.".to_owned()
    } else if generated > 0 {
        let mult = generated + 1;
        if ver.is_empty() {
            format!("XeSS frame generation active ({mult}x).")
        } else {
            format!("XeSS {ver} frame generation active ({mult}x).")
        }
    } else {
        "XeSS frame generation ready (waiting for upscaler inputs).".to_owned()
    }
}

fn resolve_xess_dir() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("REVIVE_XESS_PATH") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        for candidate in [parent.join("xess"), parent.to_path_buf()] {
            if candidate.join(FG_DLL).is_file() && candidate.join(XELL_DLL).is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(format!(
        "REVIVE_XESS_PATH unset (and {FG_DLL}/{XELL_DLL} not found beside revive-runtime.exe or in xess\\)"
    ))
}

#[allow(clippy::missing_transmute_annotations)]
fn load(dir: &std::path::Path) -> Result<Api, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    };
    let open = |name: &str| -> Result<Module, String> {
        let path = std::path::absolute(dir.join(name)).map_err(|e| e.to_string())?;
        if !path.is_file() {
            return Err(format!("no {name} in {}", dir.display()));
        }
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: NUL-terminated path; restricted search to DLL directory and System32.
        let module = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return Err(format!("{name} did not load ({})", std::io::Error::last_os_error()));
        }
        Ok(Module(module as usize))
    };
    let xell = open(XELL_DLL)?;
    let fg = open(FG_DLL)?;
    let find = |module: &Module, name: &CStr| {
        // SAFETY: loaded module handle and NUL-terminated export name.
        unsafe { GetProcAddress(module.0 as _, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("no {} export", name.to_string_lossy()))
    };
    // SAFETY: exports match XeSS SDK 3.0 `xefg_swapchain.h` / `xefg_swapchain_d3d12.h` / `xell.h`.
    let api = unsafe {
        use std::mem::transmute as t;
        if let Ok(ver_ptr) = find(&fg, c"xefgSwapChainGetVersion") {
            let get_ver: unsafe extern "C" fn(*mut Version) -> i32 = t(ver_ptr);
            let mut v = Version::default();
            if get_ver(&mut v) == SUCCESS {
                let _ = VERSION.set(format!("{}.{}.{}", v.major, v.minor, v.patch));
            }
        }
        Api {
            create: t(find(&fg, c"xefgSwapChainD3D12CreateContext")?),
            set_logging: t(find(&fg, c"xefgSwapChainSetLoggingCallback")?),
            set_latency: t(find(&fg, c"xefgSwapChainSetLatencyReduction")?),
            init_from_desc: t(find(&fg, c"xefgSwapChainD3D12InitFromSwapChainDesc")?),
            swap_chain_ptr: t(find(&fg, c"xefgSwapChainD3D12GetSwapChainPtr")?),
            properties: find(&fg, c"xefgSwapChainGetProperties").ok().map(|f| t(f)),
            set_interpolated: find(&fg, c"xefgSwapChainSetNumInterpolatedFrames").ok().map(|f| t(f)),
            set_enabled: t(find(&fg, c"xefgSwapChainSetEnabled")?),
            set_ui_composition: find(&fg, c"xefgSwapChainSetUiCompositionState").ok().map(|f| t(f)),
            tag_resource: t(find(&fg, c"xefgSwapChainD3D12TagFrameResource")?),
            tag_constants: t(find(&fg, c"xefgSwapChainTagFrameConstants")?),
            set_present_id: t(find(&fg, c"xefgSwapChainSetPresentId")?),
            last_status: t(find(&fg, c"xefgSwapChainGetLastPresentStatus")?),
            destroy: t(find(&fg, c"xefgSwapChainDestroy")?),
            xell_create: t(find(&xell, c"xellD3D12CreateContext")?),
            xell_sleep_mode: t(find(&xell, c"xellSetSleepMode")?),
            xell_sleep: find(&xell, c"xellSleep").ok().map(|f| t(f)),
            xell_marker: t(find(&xell, c"xellAddMarkerData")?),
            xell_destroy: t(find(&xell, c"xellDestroyContext")?),
            _fg_module: fg,
            _xell_module: xell,
        }
    };
    Ok(api)
}

fn sdk() -> Result<&'static Api, &'static str> {
    API.get_or_init(|| resolve_xess_dir().and_then(|dir| load(&dir)))
        .as_ref()
        .map_err(String::as_str)
}

/// # Safety
/// `message` must be either null or a valid NUL-terminated C string for the
/// duration of the callback invocation.
unsafe extern "C" fn log(message: *const c_char, level: u32, _: *mut c_void) {
    if message.is_null() {
        return;
    }
    // SAFETY: XeSS FG passes a NUL-terminated message valid for the callback duration.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    if level >= 3 {
        tracing::warn!(%text, "XeSS frame generation");
    } else {
        tracing::info!(%text, "XeSS frame generation");
    }
}

/// Rebuilds an unjittered reverse-Z projection solely from upscaler dispatch
/// parameters when a matching camera pose is unavailable (`larpcity/larp#2422`).
pub(crate) fn dispatch_matrices(
    render: [u32; 2],
    planes: [f32; 2],
    fov: f32,
) -> Option<([f32; 16], [f32; 16])> {
    let near = planes[0].min(planes[1]);
    let far = planes[0].max(planes[1]);
    if !planes.iter().all(|p| !p.is_nan())
        || !near.is_finite()
        || near <= 0.0
        || far <= near
        || !(0.01..3.1).contains(&fov)
        || render.contains(&0)
    {
        return None;
    }
    let sy = (fov * 0.5).tan().recip();
    let sx = sy * render[1] as f32 / render[0] as f32;
    let a = near / (far - near);
    let b = near * (1.0 + a);
    let view = [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ];
    let projection = [
        sx, 0.0, 0.0, 0.0, 0.0, sy, 0.0, 0.0, 0.0, 0.0, a, -1.0, 0.0, 0.0, b, 0.0,
    ];
    Some((view, projection))
}

pub(crate) struct Frame<'a> {
    pub depth: &'a ID3D12Resource,
    pub motion: &'a ID3D12Resource,
    pub hudless: Option<(&'a ID3D12Resource, [u32; 2], &'static str)>,
    pub render: [u32; 2],
    pub view: [f32; 16],
    pub projection: [f32; 16],
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub reset: bool,
}

fn ui_mode(can_toggle_composition: bool) -> u32 {
    if can_toggle_composition { UI_MODE_AUTO } else { UI_MODE_NONE }
}

fn update_ui_composition(
    current: &mut bool,
    wanted: bool,
    set: impl FnOnce(bool) -> bool,
) -> Option<bool> {
    if *current == wanted {
        return Some(false);
    }
    if !set(wanted) {
        return None;
    }
    *current = wanted;
    Some(true)
}

/// Generated frames per rendered frame, as the SDK actually runs them.
struct Interpolation {
    max: u32,
    /// Starts at the init maximum, as the SDK does; `None` while that maximum
    /// is unknown, so the first request is always made.
    active: Option<u32>,
    /// Last refused count: changing it can compile shaders, so the same
    /// request is not repeated every frame.
    refused: Option<u32>,
    /// A non-argument error made the SDK disable generation; only a new swap
    /// chain recovers it (`xefg_swapchain.h`).
    broken: bool,
}

impl Interpolation {
    /// `supported` comes from the SDK properties, when they could be read;
    /// `init_limit` is what the swap chain was initialized with, which later
    /// requests may not exceed.
    fn new(supported: Option<u32>, init_limit: u32) -> Self {
        // Not clamped to our own 4x limit: the SDK may start above it.
        let active = if init_limit == 1 { Some(1) } else { supported.map(|n| n.min(init_limit)) };
        Self { max: active.unwrap_or(1).clamp(1, 3), active, refused: None, broken: false }
    }

    /// Active multiplier for the log, 0 when unknown.
    fn multiplier(&self) -> u32 {
        self.active.map_or(0, |frames| frames + 1)
    }

    /// Asks for `wanted` generated frames when that is a new request. Only an
    /// invalid argument leaves the swap chain usable; the SDK header requires
    /// reinitialization after every other error.
    fn request(&mut self, wanted: u32, set: impl FnOnce(u32) -> i32) -> Result<(), i32> {
        let wanted = wanted.clamp(1, self.max);
        if self.broken || self.refused == Some(wanted) {
            return Ok(());
        }
        self.refused = None;
        if self.active == Some(wanted) {
            return Ok(());
        }
        let code = set(wanted);
        if code >= SUCCESS {
            self.active = Some(wanted);
            return Ok(());
        }
        self.refused = Some(wanted);
        self.broken = code != INVALID_ARGUMENT;
        Err(code)
    }
}

#[derive(Default)]
struct Completion {
    value: u64,
    state: FenceState,
}

#[derive(Default)]
enum FenceState {
    #[default]
    Complete,
    Unsignalled,
    Pending,
}

impl Completion {
    fn work_added(&mut self) {
        self.state = FenceState::Unsignalled;
    }

    fn after_wait<T>(
        &mut self,
        signal: impl FnOnce(u64) -> bool,
        wait: impl FnOnce(u64) -> bool,
        action: impl FnOnce() -> T,
    ) -> Option<T> {
        if matches!(self.state, FenceState::Unsignalled) {
            let value = self.value + 1;
            if !signal(value) {
                return None;
            }
            self.value = value;
            self.state = FenceState::Pending;
        }
        if matches!(self.state, FenceState::Pending) {
            if !wait(self.value) {
                return None;
            }
            self.state = FenceState::Complete;
        }
        Some(action())
    }
}

fn wait_for_fence(value: u64, deadline: Instant, completed: impl Fn() -> u64) -> bool {
    loop {
        match completed() {
            u64::MAX => return false,
            done if done >= value => return true,
            _ if Instant::now() >= deadline => return false,
            _ => std::thread::sleep(Duration::from_micros(200)),
        }
    }
}

fn on_compute_queue() -> bool {
    !std::env::var("REVIVE_XEFG_QUEUE")
        .is_ok_and(|v| v.trim().eq_ignore_ascii_case("graphics"))
}

/// Active Intel XeFG swap-chain proxy context (compute queue when supported,
/// else graphics queue).
pub(crate) struct Presentation {
    api: &'static Api,
    fg: Handle,
    xell: Handle,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    after_graphics: Option<(ID3D12CommandQueue, ID3D12Fence, u64)>,
    completion: Completion,
    enabled: bool,
    ui_composition: bool,
    interpolation: Interpolation,
    id: u32,
    slept: Option<u32>,
    last_frame: Option<u64>,
    last_present: Option<Instant>,
    logged_presents: bool,
    logged_inputs: bool,
    last_diagnostic: Option<(&'static str, i32)>,
}

// SAFETY: owned and serialized under the presenter mutex.
unsafe impl Send for Presentation {}

impl Drop for Presentation {
    fn drop(&mut self) {
        self.disable_and_wait();
        if !self.fg.is_null() {
            // Note: because `Presenter` holds `swap_chain` alongside `Proxy`,
            // `xefgSwapChainDestroy` may return OPERATION_IN_PROGRESS if the
            // proxy COM reference is released on the next field drop; on
            // non-success keep the handles live until process exit cleanly.
            // SAFETY: generation disabled and queue fenced above.
            let code = unsafe { (self.api.destroy)(self.fg) };
            if code == SUCCESS {
                self.fg = null_mut();
                // SAFETY: XeFG no longer references this XeLL context.
                unsafe { (self.api.xell_destroy)(self.xell) };
            } else {
                tracing::debug!(code, "XeFG: keeping unretired context until process exit");
                std::mem::forget((self.queue.clone(), self.fence.clone()));
            }
        }
        READY.store(false, Ordering::Release);
        GENERATED.store(0, Ordering::Relaxed);
    }
}

impl Presentation {
    pub(crate) fn create(
        factory: &IDXGIFactory2,
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        hwnd: HWND,
        desc: &DXGI_SWAP_CHAIN_DESC1,
        native_windows: bool,
    ) -> Option<(IDXGISwapChain3, Self)> {
        if !native_windows {
            tracing::warn!("XeFG: swap-chain proxy requires native Windows");
            INITIALIZATION_FAILED.store(true, Ordering::Release);
            return None;
        }
        let own = on_compute_queue().then(|| {
            // SAFETY: live host D3D12 device.
            unsafe {
                device.CreateCommandQueue::<ID3D12CommandQueue>(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                    Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                    ..Default::default()
                })
            }
            .map_err(|e| tracing::warn!(%e, "XeFG: no compute queue available; staying on graphics queue"))
            .ok()
        });
        let proxy = own.flatten().and_then(|compute| {
            // SAFETY: live host D3D12 device.
            let fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
            if sdk().is_err() || !lists::start(device) {
                return None;
            }
            let Some((chain, mut made)) = Self::create_proxy(factory, device, &compute, hwnd, desc) else {
                lists::stop();
                tracing::warn!("XeFG: compute-queue init refused; trying graphics queue");
                return None;
            };
            made.after_graphics = Some((queue.clone(), fence, 0));
            tracing::info!("XeFG: interpolation running on dedicated high-priority compute queue (REVIVE_XEFG_QUEUE=graphics to disable)");
            Some((chain, made))
        });
        let proxy = proxy.or_else(|| Self::create_proxy(factory, device, queue, hwnd, desc));
        INITIALIZATION_FAILED.store(proxy.is_none(), Ordering::Release);
        proxy
    }

    /// Orders XeFG's dedicated compute queue behind the graphics queue so all
    /// tagged copies and the rendered backbuffer are visible before interpolation.
    pub(crate) fn order_after_graphics(&mut self) {
        if let Some((graphics, fence, value)) = self.after_graphics.as_mut() {
            *value += 1;
            let fence: &ID3D12Fence = fence;
            // SAFETY: queues and fence belong to the same host D3D12 device.
            if let Err(error) = unsafe { graphics.Signal(fence, *value).and_then(|()| self.queue.Wait(fence, *value)) } {
                tracing::warn!(%error, "XeFG: failed to order compute queue after graphics queue");
            }
        }
    }

    pub(crate) fn is_armed(&self) -> bool {
        self.enabled
    }

    fn create_proxy(
        factory: &IDXGIFactory2,
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        hwnd: HWND,
        desc: &DXGI_SWAP_CHAIN_DESC1,
    ) -> Option<(IDXGISwapChain3, Self)> {
        let api = sdk()
            .map_err(|error| tracing::warn!(%error, "XeFG: runtime unavailable; using native presentation"))
            .ok()?;
        // SAFETY: live D3D12 device.
        let fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .map_err(|error| tracing::warn!(%error, "XeFG: could not create completion fence"))
            .ok()?;
        let mut xell = null_mut();
        // SAFETY: live device; SDK writes owned XeLL context.
        let code = unsafe { (api.xell_create)(device.as_raw(), &mut xell) };
        if code < SUCCESS || xell.is_null() {
            tracing::warn!(code, "XeFG: XeLL context could not be created");
            return None;
        }
        let sleep = SleepParams { minimum_interval_us: 0, bits: 1 };
        let mut fg = null_mut();
        // SAFETY: live device and XeLL handle.
        let code = unsafe {
            let code = (api.xell_sleep_mode)(xell, &sleep);
            if code >= SUCCESS { (api.create)(device.as_raw(), &mut fg) } else { code }
        };
        if code < SUCCESS || fg.is_null() {
            tracing::warn!(code, "XeFG: device or low-latency initialization failed");
            // SAFETY: owned XeLL handle on error path.
            unsafe { (api.xell_destroy)(xell) };
            return None;
        }
        let mut made = Self {
            api,
            fg,
            xell,
            queue: queue.clone(),
            fence,
            after_graphics: None,
            completion: Completion::default(),
            enabled: false,
            ui_composition: false,
            interpolation: Interpolation::new(None, 1),
            id: 1,
            slept: None,
            last_frame: None,
            last_present: None,
            logged_presents: false,
            logged_inputs: false,
            last_diagnostic: None,
        };
        let params = InitParams {
            application_swap_chain: null_mut(),
            init_flags: INIT_INVERTED_DEPTH,
            // Request maximum hardware capability (`u32::MAX` falls back to 1 if refused).
            max_interpolated_frames: u32::MAX,
            creation_node_mask: 0,
            visible_node_mask: 0,
            temp_buffer_heap: null_mut(),
            buffer_heap_offset: 0,
            temp_texture_heap: null_mut(),
            texture_heap_offset: 0,
            pipeline_library: null_mut(),
            ui_mode: ui_mode(api.set_ui_composition.is_some()),
        };
        let mut init_limit = u32::MAX;
        let mut chain = null_mut();
        // SAFETY: live handles, swap-chain desc, queue, factory, and params.
        let code = unsafe {
            (api.set_logging)(fg, LOG_WARNING, log, null_mut());
            let mut code = (api.set_latency)(fg, xell);
            if code >= SUCCESS {
                made.completion.work_added();
                code = (api.init_from_desc)(fg, hwnd, desc, null(), queue.as_raw(), factory.as_raw(), &params);
                if code < SUCCESS {
                    // Older/non-Intel DLLs may reject `u32::MAX`; retry with 1 interpolated frame (2x).
                    let mut p2 = params;
                    init_limit = 1;
                    p2.max_interpolated_frames = init_limit;
                    code = (api.init_from_desc)(fg, hwnd, desc, null(), queue.as_raw(), factory.as_raw(), &p2);
                }
            }
            if code >= SUCCESS {
                (api.swap_chain_ptr)(fg, &IDXGISwapChain4::IID, &mut chain)
            } else {
                code
            }
        };
        if code < SUCCESS || chain.is_null() {
            if !chain.is_null() {
                // SAFETY: release returned COM ref on failure.
                drop(unsafe { IDXGISwapChain4::from_raw(chain) });
            }
            tracing::warn!(code, "XeFG: proxy swap chain initialization failed");
            return None;
        }
        // SAFETY: SDK handed us an owned COM reference to `IDXGISwapChain4`.
        // Declared after `made`, so failure paths release it before `made`
        // destroys the XeFG context.
        let chain = unsafe { IDXGISwapChain4::from_raw(chain) };
        let mut supported = None;
        if let Some(get_props) = api.properties {
            let mut props = Properties::default();
            // SAFETY: initialized XeFG handle and valid out-struct.
            if unsafe { get_props(fg, &mut props) } == SUCCESS && props.max_supported_interpolations > 0 {
                supported = Some(props.max_supported_interpolations);
            }
        }
        made.interpolation = Interpolation::new(supported, init_limit);
        MAX_INTERPOLATED.store(made.interpolation.max, Ordering::Relaxed);
        let desired_mult = target_multiplier().max(2);
        made.request_interpolation(desired_mult - 1);
        if made.interpolation.broken {
            tracing::warn!("XeFG: interpolation setup failed; discarding the proxy swap chain");
            return None;
        }
        let proxy = chain.cast().ok()?;
        READY.store(true, Ordering::Release);
        tracing::info!(
            version = VERSION.get().map_or("?", String::as_str),
            requested = desired_mult,
            max_multiplier = made.interpolation.max + 1,
            active_multiplier = made.interpolation.multiplier(),
            "XeFG: proxy swap chain initialized"
        );
        Some((proxy, made))
    }

    /// Applies a changed multiplier; an unrecoverable refusal falls back to
    /// native presentation until the swap chain is recreated.
    fn request_interpolation(&mut self, wanted: u32) {
        let Some(set) = self.api.set_interpolated else {
            // Without the export the SDK stays at its init maximum.
            return;
        };
        let fg = self.fg;
        // The SDK reallocates its own resources and only forbids racing this
        // call with init or destroy, so generation may stay enabled.
        // SAFETY: initialized XeFG handle, serialized under the presenter lock.
        let result = self.interpolation.request(wanted, |count| unsafe { set(fg, count) });
        if let Err(code) = result {
            self.diagnostic("interpolated frame count", code);
            if self.interpolation.broken {
                READY.store(false, Ordering::Release);
                INITIALIZATION_FAILED.store(true, Ordering::Release);
            }
        }
    }

    fn enable(&mut self, on: bool) -> bool {
        if on == self.enabled {
            return true;
        }
        // SAFETY: live XeFG handle serialized under presenter lock.
        let code = unsafe { (self.api.set_enabled)(self.fg, u32::from(on)) };
        if code == SUCCESS {
            self.enabled = on;
        } else {
            self.diagnostic(if on { "enable" } else { "disable" }, code);
        }
        if !on {
            self.last_frame = None;
            GENERATED.store(0, Ordering::Relaxed);
        }
        code == SUCCESS
    }

    /// Disables interpolation and waits briefly for the XeFG queue fence so
    /// swap-chain resize or fallback sees an idle queue.
    pub(crate) fn disable_and_wait(&mut self) {
        let _ = self.enable(false);
        self.last_present = None;
        let queue = &self.queue;
        let fence = &self.fence;
        let _ = self.completion.after_wait(
            |value| {
                // SAFETY: owned queue and completion fence on the same device.
                unsafe { queue.Signal(fence, value) }.is_ok()
            },
            |value| {
                // SAFETY: live completion fence.
                wait_for_fence(value, Instant::now() + Duration::from_millis(50), || unsafe {
                    fence.GetCompletedValue()
                })
            },
            || (),
        );
    }

    fn sleep_if_needed(&mut self) {
        if self.slept != Some(self.id) {
            if let Some(sleep) = self.api.xell_sleep {
                // SAFETY: live XeLL context and current frame id.
                unsafe { sleep(self.xell, self.id) };
            }
            self.slept = Some(self.id);
        }
    }

    /// Tags depth, motion vectors, optional HUD-less surface, and frame
    /// constants on `list` before `Present()`.
    pub(crate) fn before_present(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        frame: u64,
        input: Option<Frame<'_>>,
    ) {
        self.completion.work_added();
        self.sleep_if_needed();
        let now = Instant::now();
        let interval = self.last_present.replace(now).map(|last| now.duration_since(last));
        // SAFETY: live XeLL context and current frame id.
        unsafe {
            for marker in [XELL_SIMULATION_START, XELL_SIMULATION_END, XELL_RENDERSUBMIT_START] {
                (self.api.xell_marker)(self.xell, self.id, marker);
            }
        }
        if input.is_some() {
            // Follows the user's 2x..4x choice.
            self.request_interpolation(target_multiplier().max(2) - 1);
        }
        if let Some(input) = input.filter(|_| !self.interpolation.broken) {
            let frame_ms = interval.map_or(0.0, |elapsed| elapsed.as_secs_f32() * 1000.0);
            let tag = |kind, resource: &ID3D12Resource, size| ResourceData {
                kind,
                validity: RV_ONLY_NOW,
                base: [0, 0],
                size,
                resource: resource.as_raw(),
                incoming_state: D3D12_RESOURCE_STATE_COPY_SOURCE.0,
            };
            let has_hudless = input.hudless.is_some_and(|(resource, size, _)| {
                // SAFETY: resource transitioned to COPY_SOURCE and retained for `list`.
                let code = unsafe {
                    (self.api.tag_resource)(self.fg, list.as_raw(), self.id, &tag(RES_HUDLESS_COLOR, resource, size))
                };
                if code != SUCCESS {
                    self.diagnostic("HUD-less input", code);
                }
                code == SUCCESS
            });
            let ui_changed = update_ui_composition(&mut self.ui_composition, has_hudless, |on| {
                // SAFETY: live XeFG handle.
                self.api
                    .set_ui_composition
                    .is_some_and(|set| unsafe { set(self.fg, u32::from(on)) == SUCCESS })
            });
            let constants = FrameConstants {
                view: input.view,
                projection: input.projection,
                jitter: input.jitter,
                motion_scale: input.motion_scale,
                reset_history: u32::from(
                    input.reset
                        || ui_changed == Some(true)
                        || self.last_frame.and_then(|last| last.checked_add(1)) != Some(frame),
                ),
                frame_render_time: frame_ms,
            };
            // SAFETY: depth & motion vectors are in COPY_SOURCE and held on `list`.
            let code = unsafe {
                let mut code =
                    (self.api.tag_resource)(self.fg, list.as_raw(), self.id, &tag(RES_DEPTH, input.depth, input.render));
                if code >= SUCCESS {
                    code = (self.api.tag_resource)(
                        self.fg,
                        list.as_raw(),
                        self.id,
                        &tag(RES_MOTION_VECTOR, input.motion, input.render),
                    );
                }
                if code >= SUCCESS {
                    code = (self.api.tag_constants)(self.fg, self.id, &constants);
                }
                code
            };
            if code == SUCCESS && ui_changed.is_some() && self.enable(true) {
                if ui_changed == Some(true) {
                    let source = input.hudless.filter(|_| has_hudless).map(|(_, _, s)| s);
                    tracing::info!(source = source.unwrap_or("composited back buffer"), "XeFG: UI composition updated");
                }
                if !self.logged_inputs {
                    tracing::info!(render = ?input.render, "XeFG: frame inputs accepted");
                    self.logged_inputs = true;
                }
                self.last_frame = Some(frame);
            } else {
                if code != SUCCESS {
                    self.diagnostic("frame inputs", code);
                }
                self.enable(false);
            }
        } else {
            self.enable(false);
        }
        // SAFETY: matching frame id for previously tagged resources.
        let code = unsafe {
            (self.api.xell_marker)(self.xell, self.id, XELL_RENDERSUBMIT_END);
            (self.api.set_present_id)(self.fg, self.id)
        };
        if code != SUCCESS {
            self.diagnostic("present ID", code);
            self.enable(false);
        }
    }

    fn diagnostic(&mut self, operation: &'static str, code: i32) {
        if self.last_diagnostic.is_none() {
            tracing::warn!(operation, code, "XeFG: SDK returned non-success result");
            self.last_diagnostic = Some((operation, code));
        }
    }

    pub(crate) fn present_starting(&mut self) {
        // SAFETY: paired with `Present()` on this proxy swap chain.
        unsafe { (self.api.xell_marker)(self.xell, self.id, XELL_PRESENT_START) };
    }

    pub(crate) fn presented(&mut self, success: bool) -> u32 {
        let mut status = PresentStatus::default();
        // SAFETY: `Present()` for `self.id` has returned.
        let code = unsafe {
            (self.api.xell_marker)(self.xell, self.id, XELL_PRESENT_END);
            (self.api.last_status)(self.fg, &mut status)
        };
        self.id = self.id.wrapping_add(1).max(1);
        let generated = if success
            && code == SUCCESS
            && status.frame_gen_result == SUCCESS
            && status.is_frame_gen_enabled != 0
        {
            status.frames_presented.saturating_sub(1).min(self.interpolation.max)
        } else {
            0
        };
        GENERATED.store(generated, Ordering::Relaxed);
        if self.enabled && code == SUCCESS && status.frame_gen_result < SUCCESS {
            self.diagnostic("interpolation", status.frame_gen_result);
            self.enable(false);
        } else if self.enabled && code != SUCCESS {
            self.diagnostic("present status", code);
        }
        if generated > 0 && !self.logged_presents {
            tracing::info!(
                frames_presented = status.frames_presented,
                active_multiplier = self.interpolation.multiplier(),
                "XeFG: SDK reported generated frames"
            );
            self.logged_presents = true;
        }
        self.sleep_if_needed();
        generated
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn env_multiplier_parses_2x_to_4x() {
        assert_eq!(parse_env_multiplier(None), 0);
        assert_eq!(parse_env_multiplier(Some("0")), 0);
        assert_eq!(parse_env_multiplier(Some("1")), 0);
        assert_eq!(parse_env_multiplier(Some("2")), 2);
        assert_eq!(parse_env_multiplier(Some(" 3x ")), 3);
        assert_eq!(parse_env_multiplier(Some("4X")), 4);
        assert_eq!(parse_env_multiplier(Some("5")), 0);
    }

    #[test]
    fn interpolation_never_exceeds_the_initialized_limit() {
        // The init retry asks for one frame although the GPU supports three.
        let mut frames = Interpolation::new(Some(3), 1);
        assert_eq!(frames.request(3, |_| unreachable!()), Ok(()));
        assert_eq!((frames.active, frames.max), (Some(1), 1));
        assert_eq!(Interpolation::new(Some(3), u32::MAX).max, 3);
        assert_eq!(Interpolation::new(None, u32::MAX).max, 1);
    }

    #[test]
    fn interpolation_starts_at_the_init_maximum_without_a_redundant_request() {
        let mut frames = Interpolation::new(Some(3), u32::MAX);
        assert_eq!(frames.multiplier(), 4);
        assert_eq!(frames.request(3, |_| unreachable!()), Ok(()));
        assert_eq!(frames.request(1, |_| SUCCESS), Ok(()));
        assert_eq!(frames.multiplier(), 2);
    }

    #[test]
    fn unknown_or_larger_init_maximum_is_still_lowered() {
        for supported in [None, Some(5)] {
            let mut frames = Interpolation::new(supported, u32::MAX);
            let asked = Cell::new(0);
            let set = |count| {
                asked.set(count);
                SUCCESS
            };
            assert_eq!(frames.request(3, set), Ok(()));
            assert_eq!(asked.get(), frames.max);
            assert_eq!(frames.active, Some(frames.max));
        }
    }

    #[test]
    fn only_an_invalid_argument_is_recoverable() {
        // Every other error code in `xefg_swapchain.h`.
        for code in (-21..=-1).chain([-1000]) {
            let mut frames = Interpolation::new(Some(3), u32::MAX);
            assert_eq!(frames.request(1, |_| code), Err(code));
            assert_eq!(frames.broken, code != INVALID_ARGUMENT, "{code}");
        }
    }

    #[test]
    fn refused_interpolation_is_not_recorded_as_applied_or_repeated_each_frame() {
        let mut frames = Interpolation::new(Some(3), u32::MAX);
        assert_eq!(frames.request(1, |_| INVALID_ARGUMENT), Err(INVALID_ARGUMENT));
        assert_eq!(frames.active, Some(3), "the SDK keeps its init maximum");
        assert_eq!(frames.request(1, |_| unreachable!()), Ok(()));
        assert_eq!(frames.request(2, |_| 2), Ok(()), "warnings are applied");
        assert_eq!(frames.active, Some(2));
        assert_eq!(frames.request(1, |_| SUCCESS), Ok(()), "a new choice is asked again");
        assert_eq!(frames.active, Some(1));
        assert_eq!(frames.request(1, |_| unreachable!()), Ok(()));
        assert!(!frames.broken);
    }

    #[test]
    fn device_error_stops_interpolation_until_the_swap_chain_is_recreated() {
        let mut frames = Interpolation::new(Some(3), u32::MAX);
        assert_eq!(frames.request(1, |_| SUCCESS), Ok(()));
        assert_eq!(frames.request(3, |_| -5), Err(-5));
        assert!(frames.broken);
        assert_eq!(frames.active, Some(1));
        assert_eq!(frames.request(2, |_| unreachable!()), Ok(()));
    }

    #[test]
    fn hudless_init_and_ui_toggle_state_machine() {
        assert_eq!(ui_mode(true), UI_MODE_AUTO);
        assert_eq!(ui_mode(false), UI_MODE_NONE);
        let mut enabled = false;
        assert_eq!(update_ui_composition(&mut enabled, false, |_| unreachable!()), Some(false));
        assert_eq!(update_ui_composition(&mut enabled, true, |on| on), Some(true));
        assert_eq!(update_ui_composition(&mut enabled, false, |_| false), None);
        assert!(enabled);
        assert_eq!(update_ui_composition(&mut enabled, false, |on| !on), Some(true));
        assert!(!enabled);
    }

    #[test]
    fn completion_waits_for_confirmed_fence_and_handles_device_removed() {
        let mut completion = Completion::default();
        completion.work_added();
        let called = Cell::new(0);
        let act = || called.set(called.get() + 1);
        assert_eq!(completion.after_wait(|_| false, |_| unreachable!(), act), None);
        assert_eq!(
            completion.after_wait(|v| v == 1, |v| wait_for_fence(v, Instant::now(), || 0), act),
            None
        );
        assert_eq!(
            completion.after_wait(|_| unreachable!(), |v| wait_for_fence(v, Instant::now(), || u64::MAX), act),
            None
        );
        assert_eq!(called.get(), 0);
        assert_eq!(
            completion.after_wait(|_| unreachable!(), |v| wait_for_fence(v, Instant::now(), || 1), act),
            Some(())
        );
        assert_eq!(called.get(), 1);
    }

    #[test]
    fn dispatch_matrices_builds_valid_reverse_z_projection() {
        let (view, proj) = dispatch_matrices([2560, 1440], [0.1, 10000.0], 1.0).expect("valid projection");
        assert_eq!(view[0], 1.0);
        assert_eq!(view[15], 1.0);
        assert!(proj[0] > 0.0 && proj[5] > 0.0);
        assert_eq!(proj[11], -1.0);
        assert!(dispatch_matrices([0, 1440], [0.1, 1000.0], 1.0).is_none());
        assert!(dispatch_matrices([2560, 1440], [f32::NAN, 1000.0], 1.0).is_none());
        assert!(dispatch_matrices([2560, 1440], [10.0, 10.0], 1.0).is_none());
    }
}
