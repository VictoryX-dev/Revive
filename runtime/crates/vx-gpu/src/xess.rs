//! Intel XeSS Super Resolution (`libxess.dll`, XeSS SDK `xess.h` / `xess_d3d12.h`)
//! in place of the title's FidelityFX upscaler: the fourth answer of [`crate::dlss`]
//! (`VICTORYX_UPSCALER=xess` or `4`).
//!
//! Ported from `skuza-oss/vodka` `xess.rs` and `VGLALALA/vodka-rdna` `20b03d55`
//! (GPL-3.0-or-later), with reactive-mask (`responsive_mask`) wiring,
//! `UltraQualityPlus` (105) preset support for 0.77x, history-gap reset
//! tracking, and post-upscale sharpening integration.
//!
//! Loaded dynamically via `LoadLibraryExW` from `VICTORYX_XESS_PATH`, else
//! `xess\` beside `revive-runtime.exe` or `revive-runtime.exe`'s folder. Runs
//! on any SM 6.4+ D3D12 GPU (XMX on Intel Arc, DP4a on AMD/NVIDIA).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::Interface;

use crate::object::This;

/// `xess_context_handle_t`.
type Handle = *mut c_void;

/// `xess_version_t`.
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Version {
    major: u16,
    minor: u16,
    patch: u16,
    reserved: u16,
}

/// `xess_d3d12_init_params_t`.
#[repr(C)]
struct InitParams {
    output: [u32; 2],
    quality: i32,
    flags: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
}

/// `xess_d3d12_execute_params_t`.
#[repr(C)]
struct ExecuteParams {
    color: *mut c_void,
    velocity: *mut c_void,
    depth: *mut c_void,
    exposure_scale: *mut c_void,
    responsive_mask: *mut c_void,
    output: *mut c_void,
    jitter: [f32; 2],
    exposure: f32,
    reset_history: u32,
    input: [u32; 2],
    color_base: [u32; 2],
    velocity_base: [u32; 2],
    depth_base: [u32; 2],
    responsive_mask_base: [u32; 2],
    reserved0: [u32; 2],
    output_base: [u32; 2],
    descriptor_heap: *mut c_void,
    descriptor_heap_offset: u32,
}

const _: () = {
    assert!(std::mem::size_of::<InitParams>() == 64);
    assert!(std::mem::offset_of!(InitParams, temp_buffer_heap) == 24);
    assert!(std::mem::offset_of!(ExecuteParams, jitter) == 48);
    assert!(std::mem::offset_of!(ExecuteParams, input) == 64);
    assert!(std::mem::offset_of!(ExecuteParams, descriptor_heap) == 120);
    assert!(std::mem::size_of::<ExecuteParams>() == 136);
};

/// `xess_result_t`: 0 success, >0 warnings, <0 failures.
const SUCCESS: i32 = 0;

/// `xess_init_flags_t`.
const HIGH_RES_MV: u32 = 1 << 0;
const INVERTED_DEPTH: u32 = 1 << 1;
const EXPOSURE_SCALE_TEXTURE: u32 = 1 << 2;
const LDR_INPUT_COLOR: u32 = 1 << 6;
const JITTERED_MV: u32 = 1 << 7;
const ENABLE_AUTOEXPOSURE: u32 = 1 << 8;

/// `FFX_UPSCALE_ENABLE_*` create flags of the title's description.
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTERED: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

const FFX_OK: u32 = 0;
const FFX_ERROR: u32 = 1;

type GetVersion = unsafe extern "C" fn(*mut Version) -> i32;
type CreateContext = unsafe extern "C" fn(device: *mut c_void, context: *mut Handle) -> i32;
/// `xess_2d_t` is two consecutive uint32_t values, as in `InitParams::output`.
type Size = [u32; 2];
type GetOptimalInputResolution =
    unsafe extern "C" fn(Handle, *const Size, i32, *mut Size, *mut Size, *mut Size) -> i32;
type BuildPipelines = unsafe extern "C" fn(Handle, library: *mut c_void, blocking: bool, flags: u32) -> i32;
type Init = unsafe extern "C" fn(Handle, *const InitParams) -> i32;
type Execute = unsafe extern "C" fn(Handle, list: *mut c_void, *const ExecuteParams) -> i32;
type DestroyContext = unsafe extern "C" fn(Handle) -> i32;
type SetPair = unsafe extern "C" fn(Handle, f32, f32) -> i32;
type SetOne = unsafe extern "C" fn(Handle, f32) -> i32;
type LogCallback = unsafe extern "C" fn(message: *const std::ffi::c_char, level: i32);
type SetLogging = unsafe extern "C" fn(Handle, level: i32, Option<LogCallback>) -> i32;

struct Api {
    create: CreateContext,
    input_resolution: Option<GetOptimalInputResolution>,
    build: BuildPipelines,
    init: Init,
    execute: Execute,
    destroy: DestroyContext,
    velocity_scale: SetPair,
    exposure_multiplier: SetOne,
    logging: SetLogging,
}

static API: OnceLock<Api> = OnceLock::new();
static VERSION: OnceLock<String> = OnceLock::new();

static CREATED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

const LIBRARY: &str = "libxess.dll";

/// Returns the loaded XeSS version string if ready.
pub fn version() -> Option<String> {
    if ready() { VERSION.get().cloned() } else { None }
}

fn library_path() -> Result<String, String> {
    if let Some(folder) = std::env::var("VICTORYX_XESS_PATH").ok().filter(|p| !p.trim().is_empty()) {
        return library_in(&folder);
    }
    let program = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    [program.as_ref().map(|p| p.join("xess")), program]
        .into_iter()
        .flatten()
        .map(|folder| folder.join(LIBRARY))
        .find(|file| file.is_file())
        .map(|file| file.display().to_string())
        .ok_or_else(|| {
            format!("no {LIBRARY} beside revive-runtime.exe or in xess\\ (set VICTORYX_XESS_PATH)")
        })
}

/// The library in a folder the user named, as a full path: the search
/// `load` asks for is undefined for a relative one.
fn library_in(folder: &str) -> Result<String, String> {
    std::path::absolute(std::path::Path::new(folder.trim()).join(LIBRARY))
        .map(|file| file.display().to_string())
        .map_err(|e| format!("VICTORYX_XESS_PATH {folder:?} is no folder: {e}"))
}

/// Whether the runtime has the presets [`presets`] answers with: native
/// anti-aliasing and ultra quality plus came with XeSS 1.3, which also moved
/// the scales of the others. An older one would only refuse at the first
/// dispatch, too late for the title to take another upscaler.
fn has_presets(version: &Version) -> bool {
    (version.major, version.minor) >= (1, 3)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn export(module: usize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: a loaded module handle and NUL-terminated export name.
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!("{LIBRARY} has no {}", name.to_string_lossy())),
    }
}

static ANSWER: OnceLock<Result<String, String>> = OnceLock::new();

/// Loads `libxess.dll` once the host D3D12 device exists and probes context creation.
pub fn prepare() -> Result<String, String> {
    if ANSWER.get().is_none() && crate::host::host().is_none() {
        return Err("no host D3D12 device yet".to_owned());
    }
    ANSWER.get_or_init(load).clone()
}

/// True when [`prepare`] has loaded `libxess.dll` and accepted the host device.
pub fn ready() -> bool {
    ANSWER.get().is_some_and(Result::is_ok)
}

/// True if `libxess.dll` was already loaded (never triggers loading).
pub fn loaded() -> bool {
    API.get().is_some()
}

fn load() -> Result<String, String> {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    let host = crate::host::host().ok_or("no host D3D12 device")?;
    let path = library_path()?;
    if !std::path::Path::new(&path).is_file() {
        return Err(format!("no {path}"));
    }
    let w = wide(&path);
    // SAFETY: NUL-terminated path to an existing DLL; altered search resolves sibling XeSS DLLs.
    let module = unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if module.is_null() {
        return Err(format!("{LIBRARY} at {path} did not load"));
    }
    let module = module as usize;
    let get_version = export(module, c"xessGetVersion")?;
    // SAFETY: exported symbols match XeSS SDK `xess.h` / `xess_d3d12.h` signatures.
    let api = unsafe {
        Api {
            create: std::mem::transmute::<usize, CreateContext>(export(module, c"xessD3D12CreateContext")?),
            input_resolution: export(module, c"xessGetOptimalInputResolution").ok()
                .map(|addr| std::mem::transmute::<usize, GetOptimalInputResolution>(addr)),
            build: std::mem::transmute::<usize, BuildPipelines>(export(module, c"xessD3D12BuildPipelines")?),
            init: std::mem::transmute::<usize, Init>(export(module, c"xessD3D12Init")?),
            execute: std::mem::transmute::<usize, Execute>(export(module, c"xessD3D12Execute")?),
            destroy: std::mem::transmute::<usize, DestroyContext>(export(module, c"xessDestroyContext")?),
            velocity_scale: std::mem::transmute::<usize, SetPair>(export(module, c"xessSetVelocityScale")?),
            exposure_multiplier: std::mem::transmute::<usize, SetOne>(export(module, c"xessSetExposureMultiplier")?),
            logging: std::mem::transmute::<usize, SetLogging>(export(module, c"xessSetLoggingCallback")?),
        }
    };
    let mut version = Version::default();
    // SAFETY: `get_version` writes into valid stack-local `Version`.
    let result = unsafe { std::mem::transmute::<usize, GetVersion>(get_version)(&mut version) };
    if result == SUCCESS && !has_presets(&version) {
        return Err(format!(
            "XeSS {}.{}.{} at {path} is too old: 1.3 or newer is needed",
            version.major, version.minor, version.patch
        ));
    }
    let version = if result == SUCCESS {
        format!("{}.{}.{}", version.major, version.minor, version.patch)
    } else {
        "?".to_owned()
    };
    let mut probe: Handle = std::ptr::null_mut();
    // SAFETY: live host device and valid out-pointer for probe context.
    let result = unsafe { (api.create)(host.device.as_raw(), &mut probe) };
    if result < SUCCESS || probe.is_null() {
        return Err(format!("XeSS {version} at {path} refused this device ({})", result_name(result)));
    }
    // SAFETY: destroying the probe context just created.
    unsafe { (api.destroy)(probe) };
    let _ = API.set(api);
    let _ = VERSION.set(version.clone());
    Ok(format!("XeSS {version} at {path}"))
}

fn result_name(result: i32) -> String {
    let name = match result {
        1 => "warning: nonexisting folder",
        2 => "warning: old driver",
        0 => "success",
        -1 => "unsupported device",
        -2 => "unsupported driver",
        -3 => "uninitialized",
        -4 => "invalid argument",
        -5 => "device out of memory",
        -6 => "device error",
        -7 => "not implemented",
        -8 => "invalid context",
        -9 => "operation in progress",
        -10 => "unsupported",
        -11 => "cannot load library",
        -12 => "wrong call order",
        _ => "unknown",
    };
    format!("{result}, {name}")
}

/// # Safety
/// `message` must be either null or a valid NUL-terminated C string for the
/// duration of the callback invocation.
unsafe extern "C" fn log(message: *const std::ffi::c_char, level: i32) {
    if message.is_null() {
        return;
    }
    // SAFETY: XeSS passes a NUL-terminated string valid for the callback duration.
    let text = unsafe { std::ffi::CStr::from_ptr(message) }.to_string_lossy();
    if level >= 3 {
        tracing::error!("XeSS: {text}");
    } else {
        tracing::warn!("XeSS: {text}");
    }
}

#[derive(Clone, Copy)]
struct Preset {
    quality: i32,
    name: &'static str,
    min: Size,
    max: Size,
}

impl Preset {
    fn accepts(self, render: Size) -> bool {
        (0..2).all(|i| (self.min[i]..=self.max[i]).contains(&render[i]))
    }

    /// Prefer a range that also covers the previous one, so alternating
    /// between a fixed-size preset and native need not reinitialise each frame.
    fn replacement(self, supported: &[Self], render: Size, wanted: Self) -> Self {
        supported.iter().copied()
            .find(|p| p.accepts(render) && p.accepts(self.min) && p.accepts(self.max))
            .unwrap_or(wanted)
    }
}

/// Query each quality once for the fixed output. Intel's XeSS-SR guide,
/// "Dynamic Input Resolution", specifies inclusive bounds on both axes.
/// Only use the documented scales (in tenths) if the query is unavailable.
fn presets(output: Size, mut query: impl FnMut(i32, &mut Size, &mut Size) -> Option<i32>) -> Vec<Preset> {
    let mut supported = Vec::with_capacity(7);
    for (quality, name, scale) in [
        (106, "native anti-aliasing", 10),
        (105, "ultra quality plus", 13),
        (104, "ultra quality", 15),
        (103, "quality", 17),
        (102, "balanced", 20),
        (101, "performance", 23),
        (100, "ultra performance", 30),
    ] {
        let (mut min, mut max) = ([0; 2], [0; 2]);
        match query(quality, &mut min, &mut max) {
            None | Some(-7) => {
                min = output.map(|side| (u64::from(side) * 10).div_ceil(scale) as u32);
                // Intel lists a fixed 1.3x scale for Ultra Quality Plus, but
                // gives no dynamic range for it. Prefer a queried range.
                max = if quality == 105 { min } else { output };
            }
            Some(result) if result < SUCCESS => continue,
            Some(_) => {}
        }
        if (0..2).any(|i| min[i] == 0 || min[i] > max[i] || max[i] > output[i]) {
            continue;
        }
        if quality == 106 {
            if max != output {
                continue;
            }
            min = output;
        }
        supported.push(Preset { quality, name, min, max });
    }
    supported
}

/// Both sides must be consistent with a single scale. The title rounds each
/// side to the nearest 16 pixels (dlss::scaled_size). Allow half a grid step
/// per axis, or half a pixel for unaligned dimensions. This allowance never
/// expands the SDK's input bounds.
fn preset(supported: &[Preset], output: Size, render: Size) -> Option<Preset> {
    if render.contains(&0) || (0..2).any(|i| render[i] > output[i]) {
        return None;
    }
    let [w, h] = output.map(u64::from);
    let [rw, rh] = render.map(u64::from);
    let step = if rw % 16 == 0 && rh % 16 == 0 { 16 } else { 1 };
    if (rw * h).abs_diff(rh * w) > (w + h) * step / 2 {
        return None;
    }
    supported.iter().copied().find(|p| p.accepts(render))
}

/// An initialisation XeSS refused. Each try blocks and may compile kernels,
/// so the same one is not made again every frame.
struct InitRefusal {
    quality: i32,
    flags: u32,
    /// Dispatches to pass over before the next try; `None`: never.
    wait: Option<u32>,
}

impl InitRefusal {
    /// Dispatches between tries after a failure that can pass (memory, device).
    const RETRY: u32 = 120;

    fn new(quality: i32, flags: u32, result: i32) -> Self {
        let wait = match result {
            -9 => Some(0),
            // Device, driver, arguments, context, support, library, call order.
            -1 | -2 | -4 | -7 | -8 | -10 | -11 | -12 => None,
            _ => Some(Self::RETRY),
        };
        Self { quality, flags, wait }
    }

    /// Whether this dispatch is passed over. Other parameters are always tried.
    fn holds(&mut self, quality: i32, flags: u32) -> bool {
        if (self.quality, self.flags) != (quality, flags) {
            return false;
        }
        match &mut self.wait {
            None => true,
            Some(0) => false,
            Some(left) => {
                *left -= 1;
                true
            }
        }
    }
}

struct Runtime {
    handle: Handle,
    state: Mutex<State>,
}

#[derive(Clone, Copy)]
struct Initialised {
    preset: Preset,
    flags: u32,
}

#[derive(Default)]
struct State {
    initialised: Option<Initialised>,
    /// Covers both the initial context and replacements. A transient failure
    /// must not permanently suppress every subsequent size change.
    init_refused: Option<InitRefusal>,
    velocity_scale: [f32; 2],
    exposure_multiplier: f32,
    /// True once at least one execute succeeded with no intervening skipped/failed dispatch.
    history_valid: bool,
}

/// Keep executing with the previous setting on error, but retry the requested
/// value next dispatch. XeSS treats positive results as warnings.
fn update_setting<T: Copy + PartialEq>(
    current: &mut T,
    wanted: T,
    name: &'static str,
    set: impl FnOnce(T) -> i32,
) {
    if *current == wanted {
        return;
    }
    let result = set(wanted);
    if result >= SUCCESS {
        *current = wanted;
    } else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(name, result = %result_name(result), "XeSS: setting rejected, will retry (said once)");
        }
    }
}

// SAFETY: `handle` is accessed exclusively while holding `state`.
unsafe impl Send for Runtime {}
// SAFETY: as above.
unsafe impl Sync for Runtime {}

impl Runtime {
    /// A context of the library's, not initialised; the library's answer if it refused.
    fn make(api: &Api, host: &crate::host::Host) -> Result<Arc<Self>, i32> {
        let mut handle: Handle = std::ptr::null_mut();
        // SAFETY: live host device and valid out-pointer.
        let result = unsafe { (api.create)(host.device.as_raw(), &mut handle) };
        if result < SUCCESS || handle.is_null() {
            return Err(result);
        }
        // SAFETY: live context; `log` callback has static lifetime.
        unsafe { (api.logging)(handle, 2, Some(log)) };
        CREATED.fetch_add(1, Relaxed);
        Ok(Arc::new(Self { handle, state: Mutex::new(State::default()) }))
    }

    /// Initialises a context no command list has used: `xess_d3d12.h` wants
    /// every pending list completed before one is initialised again.
    fn initialise(&self, api: &Api, output: [u32; 2], quality: i32, flags: u32) -> i32 {
        let params = InitParams {
            output,
            quality,
            flags,
            creation_node_mask: 1,
            visible_node_mask: 1,
            temp_buffer_heap: std::ptr::null_mut(),
            buffer_heap_offset: 0,
            temp_texture_heap: std::ptr::null_mut(),
            texture_heap_offset: 0,
            pipeline_library: std::ptr::null_mut(),
        };
        let memory = |when| {
            if let Some(host) = crate::host::host() {
                host.log_video_memory(when);
            }
        };
        memory("right before the XeSS context is initialised");
        // SAFETY: live XeSS context and stack-owned `InitParams`.
        let result = unsafe { (api.init)(self.handle, &params) };
        memory("right after the XeSS context is initialised");
        result
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(api) = API.get() {
            // SAFETY: context created by XeSS; every command list referencing it holds an `Arc`.
            unsafe { (api.destroy)(self.handle) };
            DESTROYED.fetch_add(1, Relaxed);
        }
    }
}

pub(crate) struct Context {
    /// Locked before the runtime's own state; replaced by [`replace_if_outgrown`].
    runtime: Option<Mutex<Arc<Runtime>>>,
    presets: Vec<Preset>,
    flags: u32,
    max_render: [u32; 2],
    output: [u32; 2],
}

impl Context {
    pub(crate) fn missed(&self) {
        if let Some(slot) = &self.runtime {
            let rt = slot.lock().unwrap_or_else(|e| e.into_inner());
            rt.state.lock().unwrap_or_else(|e| e.into_inner()).history_valid = false;
        }
    }
}

fn init_flags(ffx_flags: u32, exposure_texture: bool) -> u32 {
    let mut flags = 0;
    if ffx_flags & FFX_HDR == 0 {
        flags |= LDR_INPUT_COLOR;
    }
    if ffx_flags & FFX_DISPLAY_RESOLUTION_MV != 0 {
        flags |= HIGH_RES_MV;
    }
    if ffx_flags & FFX_MV_JITTERED != 0 {
        flags |= JITTERED_MV;
    }
    if ffx_flags & FFX_DEPTH_INVERTED != 0 {
        flags |= INVERTED_DEPTH;
    }
    if exposure_texture && ffx_flags & FFX_AUTO_EXPOSURE == 0 {
        flags |= EXPOSURE_SCALE_TEXTURE;
    } else {
        flags |= ENABLE_AUTOEXPOSURE;
    }
    flags
}

/// The flags to build the pipelines with before the first dispatch; none while
/// they still depend on whether it names an exposure texture. `xess_d3d12.h`:
/// they must be identical to the flags of the initialisation, which builds the
/// pipelines itself where this was not done.
fn prebuild_flags(ffx_flags: u32) -> Option<u32> {
    (ffx_flags & FFX_AUTO_EXPOSURE != 0).then(|| init_flags(ffx_flags, false))
}

pub(crate) fn create(desc: *const u8) -> (Context, u32) {
    let read = |offset: usize| -> u32 {
        // SAFETY: field inside the title's `ffxCreateContextDescUpscale`.
        unsafe { desc.add(offset).cast::<u32>().read_unaligned() }
    };
    let flags = read(0x10);
    let max_render = [read(0x14), read(0x18)];
    let output = [read(0x1C), read(0x20)];
    let mut ctx = Context { runtime: None, presets: Vec::new(), flags, max_render, output };
    let refused = |why: String| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::error!("XeSS: the title's upscaler context was not made: {why}; its dispatches record nothing");
    };
    let (Some(api), Some(host)) = (API.get(), crate::host::host()) else {
        refused("no XeSS runtime or host device".to_owned());
        return (ctx, FFX_ERROR);
    };
    if output.contains(&0) || max_render.contains(&0) || crate::ffx::device_removed() {
        refused("invalid dimensions or removed device".to_owned());
        return (ctx, FFX_ERROR);
    }
    let runtime = match Runtime::make(api, host) {
        Ok(runtime) => runtime,
        Err(result) => {
            refused(format!("the runtime refused it ({})", result_name(result)));
            return (ctx, FFX_ERROR);
        }
    };
    ctx.presets = presets(output, |quality, min, max| {
        let query = api.input_resolution?;
        // Dynamic resolution uses the range, not the fixed optimum.
        let mut optimal = [0; 2];
        // SAFETY: fresh, unshared context and distinct stack-owned xess_2d_t values.
        Some(unsafe { query(runtime.handle, &output, quality, &mut optimal, min, max) })
    });
    if ctx.presets.is_empty() {
        refused(format!("no supported XeSS input range for {}x{}", output[0], output[1]));
        return (ctx, FFX_ERROR);
    }
    let started = std::time::Instant::now();
    let built = prebuild_flags(flags).map(|flags| {
        // SAFETY: live context, blocking build without pipeline library.
        unsafe { (api.build)(runtime.handle, std::ptr::null_mut(), true, flags) }
    });
    tracing::info!(
        flags = format_args!("{flags:#x}"),
        max_render = format_args!("{}x{}", max_render[0], max_render[1]),
        output = format_args!("{}x{}", output[0], output[1]),
        pipelines = %built.map_or_else(|| "left to the initialisation".to_owned(), result_name),
        build_ms = started.elapsed().as_millis() as u64,
        "XeSS: the title's upscaler context made"
    );
    ctx.runtime = Some(Mutex::new(runtime));
    (ctx, FFX_OK)
}

fn once_failed(what: &str, result: i32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result = %result_name(result),
            "XeSS: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// Inputs forwarded from `dlss::dispatch` to `xess::dispatch`.
pub(crate) struct Dispatch {
    pub states: [u32; 3],
    pub color: This,
    pub depth: This,
    pub vectors: This,
    pub exposure: This,
    pub reactive: This,
    pub reactive_state: u32,
    pub output: This,
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub pre_exposure: f32,
    pub reset: bool,
}

fn negate_jitter() -> bool {
    static NEGATE: OnceLock<bool> = OnceLock::new();
    *NEGATE.get_or_init(|| {
        std::env::var("VICTORYX_XESS_JITTER")
            .ok()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("negate"))
    })
}

/// Puts a new context in the place of one whose preset does not take `render`.
/// The lists that recorded the old context hold it until they have run,
/// and it is destroyed with the last of them. The new one has no
/// history, so its first dispatch resets. On a refusal retain the old context
/// for compatible frames and skip this one without executing out of range.
fn replace_if_outgrown(api: &Api, slot: &mut Arc<Runtime>, ctx: &Context, render: Size, wanted: Preset) -> bool {
    let (now, wanted) = {
        let mut s = slot.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(now) = s.initialised else { return true };
        if now.preset.accepts(render) {
            return true;
        }
        s.history_valid = false;
        let wanted = now.preset.replacement(&ctx.presets, render, wanted);
        if s.init_refused.as_mut().is_some_and(|r| r.holds(wanted.quality, now.flags)) {
            return false;
        }
        (now, wanted)
    };
    let Some(host) = crate::host::host() else { return false };
    let started = std::time::Instant::now();
    let made = Runtime::make(api, host).and_then(|new| {
        let result = new.initialise(api, ctx.output, wanted.quality, now.flags);
        if result < SUCCESS { Err(result) } else { Ok(new) }
    });
    match made {
        Ok(new) => {
            new.state.lock().unwrap_or_else(|e| e.into_inner()).initialised =
                Some(Initialised { preset: wanted, flags: now.flags });
            *slot = new;
            tracing::info!(
                preset = wanted.name,
                render = format_args!("{}x{}", render[0], render[1]),
                init_ms = started.elapsed().as_millis() as u64,
                "XeSS: the render size left the preset's range; context replaced"
            );
            true
        }
        Err(result) => {
            slot.state.lock().unwrap_or_else(|e| e.into_inner()).init_refused =
                Some(InitRefusal::new(wanted.quality, now.flags, result));
            tracing::warn!(
                preset = wanted.name,
                result = %result_name(result),
                "XeSS: no context for a render size outside the preset's range; the one before it stays"
            );
            false
        }
    }
}

#[inline]
fn effective_reset(requested_reset: bool, history_valid: bool) -> bool {
    requested_reset || !history_valid
}

/// Records XeSS execution into `list`; returns `Ok(actual_reset)` on success.
pub(crate) fn dispatch(
    ctx: &Context,
    list: &crate::host::HostList,
    state: &mut crate::draw::State,
    d: &Dispatch,
) -> Result<bool, ()> {
    let _zone = vx_tracy::zone!("upscaler: XeSS execute");
    let (Some(api), Some(slot)) = (API.get(), ctx.runtime.as_ref()) else {
        SKIPPED.fetch_add(1, Relaxed);
        return Err(());
    };
    // As FSR: no call into the runtime once the device is removed.
    if crate::ffx::device_removed() {
        ctx.missed();
        SKIPPED.fetch_add(1, Relaxed);
        return Err(());
    }
    let Some(wanted) = preset(&ctx.presets, ctx.output, d.render).filter(|_| {
        d.upscale == ctx.output && (0..2).all(|i| d.render[i] <= ctx.max_render[i])
    }) else {
        ctx.missed();
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                render = format_args!("{}x{}", d.render[0], d.render[1]),
                upscale = format_args!("{}x{}", d.upscale[0], d.upscale[1]),
                made_for = format_args!(
                    "{}x{} to {}x{}",
                    ctx.max_render[0], ctx.max_render[1], ctx.output[0], ctx.output[1]
                ),
                "XeSS: a dispatch asks sizes the context was not made for; nothing recorded (said once; counted)"
            );
        }
        return Err(());
    };
    let found = (
        crate::dlss::input_resource(list, d.color),
        crate::dlss::input_resource(list, d.depth),
        crate::dlss::input_resource(list, d.vectors),
        crate::dlss::output_resource(list, d.output),
    );
    let (Some(color), Some(depth), Some(vectors), Some(output)) = found else {
        ctx.missed();
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                colour = found.0.is_some(),
                depth = found.1.is_some(),
                motion_vectors = found.2.is_some(),
                output = found.3.is_some(),
                "XeSS: a dispatch recorded nothing; a resource the title named has no host copy (said once; counted)"
            );
        }
        return Err(());
    };
    let exposure = crate::dlss::input_resource(list, d.exposure);
    let reactive_state = (!d.reactive.is_null() && crate::resource::host_side(d.reactive).is_some())
        .then_some(d.reactive_state);
    let reactive_alias = reactive_state.and_then(|_| crate::resource::alias_of(d.reactive));
    let (reactive, _restore_reactive) = crate::dlss::reactive_input(
        reactive_state,
        reactive_alias.is_some(),
        |from, to| crate::barriers::title_transition(list, d.reactive as usize, u32::MAX, from, to),
        || crate::dlss::resolved_input(list, d.reactive, reactive_alias).map(Interface::as_raw),
    );

    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    if !replace_if_outgrown(api, &mut slot, ctx, d.render, wanted) {
        SKIPPED.fetch_add(1, Relaxed);
        return Err(());
    }
    let runtime = Arc::clone(&slot);
    let mut s = runtime.state.lock().unwrap_or_else(|e| e.into_inner());
    let flags = match s.initialised {
        Some(now) => now.flags,
        None => {
            let flags = init_flags(ctx.flags, exposure.is_some());
            let quality = wanted.quality;
            if s.init_refused.as_mut().is_some_and(|refused| refused.holds(quality, flags)) {
                SKIPPED.fetch_add(1, Relaxed);
                return Err(());
            }
            let result = runtime.initialise(api, ctx.output, quality, flags);
            if result < SUCCESS {
                s.init_refused = Some(InitRefusal::new(quality, flags, result));
                once_failed("initialising", result);
                return Err(());
            }
            tracing::info!(
                preset = wanted.name,
                render = format_args!("{}x{}", d.render[0], d.render[1]),
                init_flags = format_args!("{flags:#x}"),
                exposure_texture = flags & EXPOSURE_SCALE_TEXTURE != 0,
                auto_exposure = flags & ENABLE_AUTOEXPOSURE != 0,
                reactive_mask = reactive.is_some(),
                result = %result_name(result),
                "XeSS: context initialised"
            );
            s.init_refused = None;
            s.initialised = Some(Initialised { preset: wanted, flags });
            flags
        }
    };
    let scale = [
        if d.vectors_scale[0].is_finite() && d.vectors_scale[0] != 0.0 { d.vectors_scale[0] } else { 1.0 },
        if d.vectors_scale[1].is_finite() && d.vectors_scale[1] != 0.0 { d.vectors_scale[1] } else { 1.0 },
    ];
    update_setting(&mut s.velocity_scale, scale, "velocity scale", |scale| {
        // SAFETY: initialised XeSS context.
        unsafe { (api.velocity_scale)(runtime.handle, scale[0], scale[1]) }
    });
    let multiplier = d.pre_exposure.recip();
    let multiplier = if multiplier.is_finite() && multiplier > 0.0 { multiplier } else { 1.0 };
    update_setting(&mut s.exposure_multiplier, multiplier, "exposure multiplier", |value| {
        // SAFETY: initialised XeSS context.
        unsafe { (api.exposure_multiplier)(runtime.handle, value) }
    });
    let jitter = if negate_jitter() { [-d.jitter[0], -d.jitter[1]] } else { d.jitter };
    let exposure_texture = if flags & EXPOSURE_SCALE_TEXTURE != 0 {
        match exposure {
            Some(e) => e.as_raw(),
            None => {
                s.history_valid = false;
                SKIPPED.fetch_add(1, Relaxed);
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Relaxed) {
                    tracing::warn!(
                        "XeSS: a dispatch without the exposure texture the context was initialised for recorded nothing (said once)"
                    );
                }
                return Err(());
            }
        }
    } else {
        std::ptr::null_mut()
    };
    let actual_reset = effective_reset(d.reset, s.history_valid);
    let params = ExecuteParams {
        color: color.as_raw(),
        velocity: vectors.as_raw(),
        depth: depth.as_raw(),
        exposure_scale: exposure_texture,
        responsive_mask: reactive.unwrap_or(std::ptr::null_mut()),
        output: output.as_raw(),
        jitter,
        exposure: 1.0,
        reset_history: u32::from(actual_reset),
        input: d.render,
        color_base: [0, 0],
        velocity_base: [0, 0],
        depth_base: [0, 0],
        responsive_mask_base: [0, 0],
        reserved0: [0, 0],
        output_base: [0, 0],
        descriptor_heap: std::ptr::null_mut(),
        descriptor_heap_offset: 0,
    };
    crate::cardzones::own(list, "layer: upscaler (XeSS)");
    // SAFETY: initialised XeSS context, open host command list, live resources in required states.
    let result = unsafe { (api.execute)(runtime.handle, list.list.as_raw(), &params) };
    s.history_valid = result >= SUCCESS;
    drop(s);
    drop(slot);
    // Let Mochi validate the incoming states even on a frame it must skip,
    // so the next valid frame cannot reuse history across the gap.
    if result >= SUCCESS && crate::mochi::enabled() {
        crate::mochi::record(list, crate::mochi::Pass {
            context: std::ptr::from_ref(ctx) as usize,
            target: d.output,
            states: d.states,
            inputs_aliased: crate::resource::alias_of(d.depth).is_some()
                || crate::resource::alias_of(d.vectors).is_some(),
            output,
            depth,
            motion: vectors,
            render: d.render,
            display: d.upscale,
            vector_scale: d.vectors_scale,
            pre_exposure: d.pre_exposure,
            flags: ctx.flags,
            reset: actual_reset,
        });
    }
    // Restore reactive mask layout before leaving foreign state.
    drop(_restore_reactive);
    state.after_foreign(list);
    list.hold(Box::new(runtime.clone()));
    if result < SUCCESS {
        once_failed("executing", result);
        return Err(());
    }
    EVALUATED.fetch_add(1, Relaxed);
    crate::sharpen::record(list, state, output.as_raw(), ctx.flags & FFX_HDR != 0);
    Ok(actual_reset)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "XeSS {:.2} executed, {:.2} failed, {:.2} with nothing recorded; since the start {} contexts made, {} \
         destroyed, {} refused",
        per(&EVALUATED),
        per(&FAILED),
        per(&SKIPPED),
        CREATED.load(Relaxed),
        DESTROYED.load(Relaxed),
        REFUSED.load(Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_settings_retry_until_accepted_then_skip_redundant_calls() {
        let mut state = State::default();
        let scale = [1280.0, -720.0];
        update_setting(&mut state.velocity_scale, scale, "velocity", |_| -9);
        assert_eq!(state.velocity_scale, [0.0; 2]);
        update_setting(&mut state.velocity_scale, scale, "velocity", |_| SUCCESS);
        assert_eq!(state.velocity_scale, scale);
        update_setting(&mut state.velocity_scale, scale, "velocity", |_| unreachable!());

        update_setting(&mut state.exposure_multiplier, 1.0, "exposure", |_| SUCCESS);
        update_setting(&mut state.exposure_multiplier, 0.5, "exposure", |_| -4);
        assert_eq!(state.exposure_multiplier, 1.0);
        update_setting(&mut state.exposure_multiplier, 0.5, "exposure", |_| 2);
        assert_eq!(state.exposure_multiplier, 0.5);
    }

    #[test]
    fn effective_reset_combines_camera_cut_and_history_validity() {
        assert!(effective_reset(false, false));
        assert!(effective_reset(true, false));
        assert!(effective_reset(true, true));
        assert!(!effective_reset(false, true));
    }

    #[test]
    fn runtimes_without_the_native_preset_are_refused() {
        let version = |major, minor| Version { major, minor, ..Version::default() };
        assert!(!has_presets(&version(1, 0)) && !has_presets(&version(1, 2)));
        assert!(has_presets(&version(1, 3)) && has_presets(&version(2, 0)) && has_presets(&version(3, 0)));
    }

    #[test]
    fn a_named_folder_becomes_a_full_path() {
        for folder in ["xess", r" xess\ ", "xess/"] {
            let file = library_in(folder).expect("a path");
            let file = std::path::Path::new(&file);
            assert!(file.is_absolute() && file.ends_with(r"xess\libxess.dll"), "{folder:?}: {file:?}");
        }
    }

    #[test]
    fn sdk_ranges_are_inclusive_and_native_requires_an_exact_match() {
        let output = [3840, 2160];
        let mut queries = 0;
        let supported = presets(output, |quality, min, max| {
            queries += 1;
            *max = output;
            *min = match quality {
                106 => [1, 1], // even an overly permissive native range is constrained
                105 => [2954, 1662],
                104 => [2560, 1440],
                102 => {
                    *max = [2240, 1260];
                    [1920, 1080]
                }
                101 => [0, 0], // malformed range
                _ => return Some(-10), // unsupported preset
            };
            Some(SUCCESS)
        });
        let at = |render| preset(&supported, output, render).map(|p| p.quality);
        assert_eq!(at(output), Some(106));
        assert_eq!(at([3839, 2159]), Some(105));
        assert_eq!(at([2954, 1662]), Some(105));
        assert_eq!(at([2880, 1620]), Some(104)); // 1.333x exceeds 1.3x
        assert_eq!(at([2400, 1350]), None);
        assert_eq!(at([2240, 1260]), Some(102));
        assert_eq!(at([1920, 1080]), Some(102));
        assert_eq!(at([1919, 1079]), None);
        assert_eq!(queries, 7);
    }

    #[test]
    fn sizes_must_fit_the_output_and_preserve_its_shape_after_grid_rounding() {
        let output = [3840, 2160];
        let supported = presets(output, |_, _, _| None);
        let at = |render| preset(&supported, output, render).map(|p| p.quality);
        assert_eq!(at([1920, 1088]), Some(102));
        assert_eq!(at([1920, 1072]), Some(101)); // height is below Balanced's minimum
        for render in [[0, 0], [0, 1080], [3841, 2160], [3840, 2161], [1920, 1440], [1920, 1104], [960, 540]] {
            assert_eq!(at(render), None, "{render:?}");
        }
        let wide = [5120, 1440];
        let supported = presets(wide, |_, _, _| None);
        assert!(preset(&supported, wide, [3936, 1104]).is_some());
        assert!(preset(&supported, wide, [2560, 1440]).is_none());
    }

    #[test]
    fn a_render_size_that_moves_up_and_down_does_not_change_the_preset_each_time() {
        let output = [3840, 2160];
        let supported = presets(output, |_, _, _| None);
        let mut current = preset(&supported, output, output).unwrap();
        let mut changes = 0;
        for _ in 0..100 {
            for render in [[3840, 2160], [2560, 1440], [1920, 1080], [2560, 1440]] {
                if !current.accepts(render) {
                    let wanted = preset(&supported, output, render).unwrap();
                    current = current.replacement(&supported, render, wanted);
                    changes += 1;
                }
            }
        }
        assert_eq!((current.quality, changes), (102, 2));
        let fixed = preset(&supported, output, [2954, 1662]).unwrap();
        let native = preset(&supported, output, output).unwrap();
        assert_eq!(fixed.replacement(&supported, output, native).quality, 104);
    }

    #[test]
    fn pipelines_are_built_early_only_with_the_flags_of_the_initialisation() {
        for exposure in [false, true] {
            assert_eq!(prebuild_flags(0x29), Some(init_flags(0x29, exposure)));
        }
        assert_eq!(prebuild_flags(FFX_HDR | FFX_DEPTH_INVERTED), None);
    }

    #[test]
    fn refused_initialisation_is_not_repeated_every_frame() {
        // Invalid argument: never again, unless asked with something else.
        let mut refused = InitRefusal::new(106, 0x102, -4);
        assert!((0..1000).all(|_| refused.holds(106, 0x102)));
        assert!(!refused.holds(102, 0x102) && !refused.holds(106, 0x6));
        // Out of memory: again after a while.
        let mut refused = InitRefusal::new(106, 0x102, -5);
        assert!((0..InitRefusal::RETRY).all(|_| refused.holds(106, 0x102)));
        assert!(!refused.holds(106, 0x102));
        // In progress: at once.
        assert!(!InitRefusal::new(106, 0x102, -9).holds(106, 0x102));
    }

    #[test]
    fn unavailable_query_uses_strict_integer_bounds_and_rejects_beyond_three_times() {
        let output = [3840, 2160];
        let supported = presets(output, |_, _, _| Some(-7));
        let at = |render| preset(&supported, output, render).map(|p| p.quality);
        assert_eq!(at(output), Some(106));
        assert_eq!(at([2954, 1662]), Some(105));
        assert_eq!(at([2560, 1440]), Some(104));
        assert_eq!(at([2544, 1424]), Some(103));
        assert_eq!(at([2224, 1248]), Some(102));
        assert_eq!(at([1920, 1080]), Some(102));
        assert_eq!(at([1280, 720]), Some(100));
        assert_eq!(at([1279, 720]), None);
        let output = [2560, 1440];
        let fallback = presets(output, |_, _, _| None);
        assert!(preset(&fallback, output, [853, 480]).is_none());
        // A runtime can explicitly support a rounded-down minimum.
        let queried = presets(output, |quality, min, max| {
            if quality != 100 {
                return Some(-10);
            }
            *min = [853, 480];
            *max = output;
            Some(SUCCESS)
        });
        assert!(preset(&queried, output, [853, 480]).is_some());
    }

    #[test]
    fn flags_follow_title_create_flags() {
        // Title's 0x29: HDR | DEPTH_INVERTED | AUTO_EXPOSURE
        assert_eq!(init_flags(0x29, false), INVERTED_DEPTH | ENABLE_AUTOEXPOSURE);
        assert_eq!(init_flags(0x29, true), INVERTED_DEPTH | ENABLE_AUTOEXPOSURE);
        assert_eq!(
            init_flags(FFX_DEPTH_INVERTED, true),
            LDR_INPUT_COLOR | INVERTED_DEPTH | EXPOSURE_SCALE_TEXTURE
        );
        assert_eq!(
            init_flags(FFX_HDR | FFX_DISPLAY_RESOLUTION_MV | FFX_MV_JITTERED, false),
            HIGH_RES_MV | JITTERED_MV | ENABLE_AUTOEXPOSURE
        );
    }

    #[test]
    fn ready_before_prepare_leaves_host_uninitialized() {
        const CHILD: &str = "VICTORYX_XESS_READY_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert!(!ready());
            assert!(super::ANSWER.get().is_none(), "ready() must not populate ANSWER");
            assert!(
                crate::host::host_if_initialized().is_none(),
                "ready() before prepare() created the host device"
            );
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args([
                "--exact",
                "xess::tests::ready_before_prepare_leaves_host_uninitialized",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .output()
            .expect("the test binary started again");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success() && said.contains("1 passed;"), "{said}");
    }
}
