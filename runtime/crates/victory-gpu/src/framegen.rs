//! AMD FidelityFX frame generation on the host (`VICTORY_FSR_FG=1`, read by
//! `victory run`; off by default), beside the PC upscaler that serves the
//! title's FidelityFX upscaling (`victory_hle::modules::fidelityfx`). It is
//! done the way a PC port does it: AMD's signed PC build
//! (`amd_fidelityfx_framegeneration_dx12.dll` from `VICTORY_FIDELITYFX_DIR`,
//! nowhere else) is called through the ffx API (the SDK's, MIT) with the
//! title's own depth and motion vectors, at the point where the title asks
//! for its upscaling. Nothing of the title's console FidelityFX runs, and
//! nothing is hooked or injected.
//!
//! The DLL is loaded by itself, as the upscaler is: it holds both the
//! frame-generation and the frame-interpolation swap chain providers (what
//! AMD's `amd_fidelityfx_loader_dx12.dll` would pick it for, by the effect
//! bits of a description's type), so the two contexts it makes, which talk
//! to each other inside it, come from one module.
//!
//! The native ffx calls, and where they sit in a frame:
//!
//! 1. Once, at our first present: `ffxCreateContext` of a
//!    `ffxCreateContextDescFrameGenerationSwapChainForHwndDX12` on the host's
//!    direct queue, in place of `CreateSwapChainForHwnd` ([`swap_chain_for_hwnd`]).
//!    Its swap chain is the one the presenter copies frames into and
//!    presents, as before.
//! 2. At the title's upscaling (its `ffxDispatch`, recorded on the host list
//!    behind its command list): right after the PC upscaler's dispatch, on
//!    the same list, `ffxDispatch` of a `ffxDispatchDescFrameGenerationPrepare`
//!    with the same depth, motion vectors, jitter, motion-vector scale, render
//!    size, frame time and camera ([`prepare`]). The first one makes the
//!    frame-generation context (`ffxCreateContext` of a
//!    `ffxCreateContextDescFrameGeneration` with the upscaler's depth and
//!    motion-vector flags). Nothing is copied: the prepare reads the textures
//!    the upscaler read, on the card, in the states they are in.
//! 3. At our present, before the swap chain's `Present`: `ffxConfigure` of a
//!    `ffxConfigureDescFrameGeneration` ([`before_present`]), enabled for the
//!    present whose upscaling was prepared, with the frame id of that
//!    prepare (one more every frame; two more after a reset or a frame
//!    without a prepare, which the provider takes as a new start). Which
//!    present a prepare is for: the one after the title submits the list it
//!    was recorded on ([`submitted`], `VICTORY_FSR_FG_PAIR=submit`, the
//!    default). It was the one after the title recorded it
//!    (`VICTORY_FSR_FG_PAIR=record`), which is one present early if the
//!    title records a frame's lists before it presents the frame before:
//!    then every generated picture is made with the depth and motion
//!    vectors of the frame after the real one it follows. The 5 s
//!    `pairing` line counts how often that is so.
//! 4. Inside the swap chain's `Present` (on the thread that presents: with
//!    `allow_async` off the provider runs it there), its frame-generation
//!    callback ([`generate`]) is `ffxDispatch` of the provider's
//!    `ffxDispatchDescFrameGeneration` (the interpolation); on the swap
//!    chain's own presenting thread its present callback
//!    ([`present_callback`]) copies each picture, real and generated, into
//!    the buffer shown and puts the diagnostics panel (`VICTORY_PANEL`) on
//!    it there, so the panel is never interpolated.
//!
//! Threads: the provider's frame-generation context is not thread-safe (its
//! DX12 backend keeps one list of GPU jobs that each dispatch fills, runs
//! and empties). A PC port makes every call on it from its render thread;
//! here the prepare (2.) comes from the title's thread at its upscaling and
//! the configure and the interpolation (3., 4.) from the thread that
//! presents (`VICTORY_ASYNC_SUBMIT`'s), so the calls are made one at a time
//! ([`one_at_a_time`], `VICTORY_FSR_FG_SERIAL`). Two at once ran each
//! other's half-written jobs: the access violations of 2026-11-27 in
//! `amd_fidelityfx_framegeneration_dx12.dll` 4.0.1 (+0x6269 and +0x55d9,
//! both in that job loop) each had the title's prepare and the present's
//! interpolation inside it together.
//!
//! The picture without the title's UI (`HUDLessColor`, `VICTORY_FG_HUDLESS`,
//! on): the upscaler's output cannot stand in for one (the title draws its
//! UI after the upscaled picture has been tone-mapped and post-processed),
//! but on Series S the title presents two planes, the scene and its
//! interface over it, which the presenter composes (`crate::compose`). There
//! the scene plane is drawn alone too, into one of two textures of the swap
//! chain's size and format (in turn, so the interpolation of one present
//! reads what the next does not write), and the configure of that present
//! gives it as `HUDLessColor` ([`before_present`]): the provider tells the
//! UI from the scenery by where the presented picture differs from it, and
//! the UI is not moved with the scenery in the generated pictures. Where it
//! is clear the two are the same picture (one shader, one rounding). With
//! one plane (Series X, `VICTORY_PLANES=0`) the UI is in the scene and
//! nothing is given: UI over moving scenery can smear in generated frames.
//! The 5 s line `presents with frame generation on gave it the picture
//! without the interface` says how many did.
//!
//! Letterbox bars (`VICTORY_FG_BARS`, `crate::letterbox`): the title draws
//! them over a picture upscaled whole, so the generation pulls the scenery
//! into them; the present callback copies the real picture's bar rows over
//! every generated picture of a present that has them.
//!
//! Pacing: our frame clock (`crate::frame`, `VICTORY_FRAME_INTERVAL_MS`)
//! still paces the title; the swap chain shows each generated picture
//! halfway between two of the title's, by its own timing of them, so they
//! are as even as the title's frames are (a capped 33.333 ms gives a steady
//! 60). Presents stay as before: interval 0, no tearing flag, so in a
//! window the compositor shows the newest picture at each refresh and
//! nothing tears; pictures beyond the display's rate are dropped there.
//! The swap chain's pacing settings (`ffxConfigureDescFrameGenerationSwapChainKeyValueDX12`)
//! are left at AMD's defaults.
//!
//! Any ffx error (no DLL, a card the SDK offers no frame generation for, a
//! refused description) is said once and frame generation stays off for the
//! rest of the run; the title goes on as without it.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

/// AMD's PC frame generation, which has the five ffx functions itself.
pub const DLL: &str = "amd_fidelityfx_framegeneration_dx12.dll";

// Return code and description types (ffx_api.h, ffx_framegeneration.h,
// dx12/ffx_api_dx12.h).
const OK: u32 = 0;
const BACKEND_DX12: u64 = 2;
const GET_VERSIONS: u64 = 4;
const GET_PROVIDER_VERSION: u64 = 6;
const CREATE_FRAME_GENERATION: u64 = 0x2_0001;
const CONFIGURE_FRAME_GENERATION: u64 = 0x2_0002;
const PREPARE_FRAME_GENERATION: u64 = 0x2_0004;
const CREATE_SWAP_CHAIN_FOR_HWND: u64 = 0x3_0006;
const WAIT_FOR_PRESENTS: u64 = 0x3_0007;

// FfxApiCreateContextFramegenerationFlags.
const FG_DISPLAY_RESOLUTION_MOTION_VECTORS: u32 = 1 << 1;
const FG_MOTION_VECTORS_JITTER_CANCELLATION: u32 = 1 << 2;
const FG_DEPTH_INVERTED: u32 = 1 << 3;
const FG_DEPTH_INFINITE: u32 = 1 << 4;
const FG_HIGH_DYNAMIC_RANGE: u32 = 1 << 5;
// FfxApiDispatchFramegenerationFlags (`VICTORY_FSR_FG=debug`): tear lines,
// reset indicators and pacing lines drawn by the provider.
const DEBUG_FLAGS: u32 = (1 << 0) | (1 << 1) | (1 << 4);

#[repr(C)]
struct Header {
    kind: u64,
    next: *mut Header,
}

fn header(kind: u64) -> Header {
    Header {
        kind,
        next: null_mut(),
    }
}

/// An ffx resource: the host texture, its description (type, format,
/// sizes, mips, flags, usage) and the ffx state it is in.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Resource {
    pub resource: *mut c_void,
    pub description: [u32; 8],
    pub state: u32,
}

impl Resource {
    pub(crate) const NONE: Resource = Resource {
        resource: null_mut(),
        description: [0; 8],
        state: 0,
    };
}

#[repr(C)]
struct Backend {
    header: Header,
    device: *mut c_void,
}

#[repr(C)]
struct GetVersions {
    header: Header,
    create_kind: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const c_char,
}

#[repr(C)]
struct ProviderVersion {
    header: Header,
    id: u64,
    name: *const c_char,
}

#[repr(C)]
struct CreateSwapChainForHwnd {
    header: Header,
    swap_chain: *mut *mut c_void,
    hwnd: *mut c_void,
    desc: *const DXGI_SWAP_CHAIN_DESC1,
    fullscreen: *const DXGI_SWAP_CHAIN_FULLSCREEN_DESC,
    factory: *mut c_void,
    queue: *mut c_void,
}

#[repr(C)]
struct CreateFrameGeneration {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    back_buffer_format: u32,
}

/// `ffxCallbackDescFrameGenerationPresent`.
#[repr(C)]
struct PresentCallback {
    header: Header,
    device: *mut c_void,
    list: *mut c_void,
    back_buffer: Resource,
    ui: Resource,
    output: Resource,
    generated: bool,
    frame_id: u64,
}

/// `ffxDispatchDescFrameGeneration`: what the swap chain asks to be
/// interpolated.
#[repr(C)]
struct DispatchFrameGeneration {
    header: Header,
    list: *mut c_void,
    present_color: Resource,
    outputs: [Resource; 4],
    generated_frames: u32,
    reset: bool,
    transfer_function: u32,
    min_max_luminance: [f32; 2],
    rect: [i32; 4],
    frame_id: u64,
}

type PresentFn = unsafe extern "C" fn(*mut PresentCallback, *mut c_void) -> u32;
type GenerateFn = unsafe extern "C" fn(*mut DispatchFrameGeneration, *mut c_void) -> u32;

#[repr(C)]
struct Configure {
    header: Header,
    swap_chain: *mut c_void,
    present: Option<PresentFn>,
    present_context: *mut c_void,
    generate: Option<GenerateFn>,
    generate_context: *mut c_void,
    enabled: bool,
    allow_async: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    frame_id: u64,
}

#[repr(C)]
struct Prepare {
    header: Header,
    frame_id: u64,
    flags: u32,
    list: *mut c_void,
    render_size: [u32; 2],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    frame_ms: f32,
    unused_reset: bool,
    near: f32,
    far: f32,
    fov: f32,
    meters: f32,
    depth: Resource,
    motion: Resource,
}

// The layouts of the SDK's headers (x64).
const _: () = assert!(size_of::<Resource>() == 0x30);
const _: () = assert!(size_of::<CreateSwapChainForHwnd>() == 0x40);
const _: () = assert!(size_of::<CreateFrameGeneration>() == 0x28);
const _: () = assert!(size_of::<PresentCallback>() == 0xc0);
const _: () = assert!(size_of::<DispatchFrameGeneration>() == 0x138);
const _: () = assert!(size_of::<Configure>() == 0x90);
const _: () = assert!(size_of::<Prepare>() == 0xb8);

type Create = unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32;
type Destroy = unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32;
/// Configure, query and dispatch.
type Call = unsafe extern "C" fn(*mut *mut c_void, *mut Header) -> u32;

struct Library(windows_sys::Win32::Foundation::HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this owns the reference acquired by LoadLibraryExW.
        unsafe {
            windows_sys::Win32::Foundation::FreeLibrary(self.0);
        }
    }
}

struct Binding {
    _library: Library,
    create: Create,
    destroy: Destroy,
    configure: Call,
    query: Call,
    dispatch: Call,
    /// What the SDK offers the card, newest first as it lists them.
    offered: Vec<String>,
    debug: bool,
}

// SAFETY: a loaded module's code.
unsafe impl Send for Binding {}
// SAFETY: as above.
unsafe impl Sync for Binding {}

static BINDING: OnceLock<Binding> = OnceLock::new();

/// Frame generation stopped for the run (an ffx error), and why.
static OFF: AtomicBool = AtomicBool::new(false);
static WHY_OFF: Mutex<String> = Mutex::new(String::new());

/// Says once why frame generation is off for the rest of the run.
fn off(why: String) {
    if !OFF.swap(true, Ordering::AcqRel) {
        tracing::warn!(
            "FidelityFX frame generation is off for the rest of the run: {why}; the title goes on without it"
        );
        *WHY_OFF.lock().unwrap_or_else(|e| e.into_inner()) = why;
    }
}

/// How the calls on the frame-generation context are kept apart
/// (`VICTORY_FSR_FG_SERIAL`; see the module's "Threads").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Serial {
    /// `0`: as before 2026-11-27, every thread calls when it likes (only to
    /// confirm the crash it caused).
    Off,
    /// `1`, the default: one call on the context at a time (the prepare,
    /// the configure, the interpolation).
    Calls,
    /// `present`: that, and the whole of the swap chain's `Present` too,
    /// interpolation and all, so nothing the provider does inside it can
    /// meet a prepare. The title's upscaling can then wait for a present.
    Present,
}

fn parse_serial(value: Option<&str>) -> Serial {
    match value.map(str::trim) {
        Some("0" | "off") => Serial::Off,
        Some("present" | "2") => Serial::Present,
        _ => Serial::Calls,
    }
}

fn serial() -> Serial {
    static MODE: OnceLock<Serial> = OnceLock::new();
    *MODE.get_or_init(|| parse_serial(std::env::var("VICTORY_FSR_FG_SERIAL").ok().as_deref()))
}

/// Held by the thread making a call on the frame-generation context.
static CALLS: Mutex<()> = Mutex::new(());

thread_local! {
    /// This thread holds [`CALLS`]: the interpolation inside a configure
    /// or a `Present` held whole runs without taking it again.
    static HOLDING: Cell<bool> = const { Cell::new(false) };
}

/// Calls that found the other thread in the context, and the µs they
/// waited in all and at most (for the 5 s line).
static CONTENDED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// How long the interpolation waits for a prepare on the title's thread
/// before it gives up (frame generation off; a prepare takes microseconds,
/// so this is only a guard against a lock inside the provider).
const GENERATE_WAIT: Duration = Duration::from_millis(250);

/// Runs `f` (a call on the frame-generation context) with no other thread
/// in the context. `limit`: how long to wait for it; `None` when that ran
/// out (`f` not run). A thread already in it runs `f` at once.
fn one_at_a_time<R>(limit: Option<Duration>, f: impl FnOnce() -> R) -> Option<R> {
    one_at_a_time_in(serial(), limit, f)
}

fn one_at_a_time_in<R>(mode: Serial, limit: Option<Duration>, f: impl FnOnce() -> R) -> Option<R> {
    if mode == Serial::Off || HOLDING.get() {
        return Some(f());
    }
    let guard = match CALLS.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let began = Instant::now();
            let guard = wait_for_calls(began, limit)?;
            let waited = began.elapsed().as_micros() as u64;
            CONTENDED[0].fetch_add(1, Ordering::Relaxed);
            CONTENDED[1].fetch_add(waited, Ordering::Relaxed);
            CONTENDED[2].fetch_max(waited, Ordering::Relaxed);
            guard
        }
    };
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            HOLDING.set(false);
        }
    }
    HOLDING.set(true);
    // Dropped before the guard (declared after it).
    let _release = Release;
    let result = f();
    drop(_release);
    drop(guard);
    Some(result)
}

fn wait_for_calls(began: Instant, limit: Option<Duration>) -> Option<MutexGuard<'static, ()>> {
    let Some(limit) = limit else {
        return Some(CALLS.lock().unwrap_or_else(|e| e.into_inner()));
    };
    loop {
        match CALLS.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) if began.elapsed() < limit => std::thread::yield_now(),
            Err(TryLockError::WouldBlock) => return None,
        }
    }
}

/// The swap chain's `Present` (`present`, on the thread that presents):
/// under `VICTORY_FSR_FG_SERIAL=present` with no call on the
/// frame-generation context beside it, the interpolation it runs included.
pub(crate) fn presenting<R>(present: impl FnOnce() -> R) -> R {
    if serial() != Serial::Present || BINDING.get().is_none() {
        return present();
    }
    one_at_a_time(None, present).expect("without a limit the call is always made")
}

/// Pictures the swap chain showed: real ones, generated ones (counted in
/// its present callback).
static SHOWN: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
/// The frame id of the last prepare made after a reset (the title's or a
/// gap), for the interpolation of that frame.
static RESET_ID: AtomicU64 = AtomicU64::new(u64::MAX);

/// Loads AMD's PC frame generation from `dir` for the host device, before
/// the title's first present. `debug`: the provider draws its tear,
/// reset and pacing lines (`VICTORY_FSR_FG=debug`). Returns what the SDK
/// offers the card; on an error (for the caller to say) frame generation
/// stays off.
pub fn use_dir(dir: &Path, debug: bool) -> Result<String, String> {
    let device = crate::external::host_device().ok_or("there is no host GPU")?;
    let binding = load(dir, &device, debug)?;
    let offered = binding.offered.join(", ");
    BINDING
        .set(binding)
        .map_err(|_| String::from("frame generation already loaded"))?;
    tracing::info!(folder = %dir.display(), offered, debug_lines = binding_debug(), serial = ?serial(), "FidelityFX: PC frame generation loaded (VICTORY_FSR_FG)");
    if serial() == Serial::Off {
        tracing::warn!("FidelityFX frame generation: VICTORY_FSR_FG_SERIAL=0, the title's prepares and the present's interpolation may meet in the provider (the crash it can cause is what the switch is for)");
    }
    Ok(offered)
}

/// Whether the provider draws its debug lines.
fn binding_debug() -> bool {
    BINDING.get().is_some_and(|b| b.debug)
}

/// The frame-generation version in use while it runs (the SDK's newest for
/// the card, which a context gets by default), for the overlay.
pub(crate) fn running_version() -> Option<&'static str> {
    BINDING.get().filter(|_| wanted()).and_then(|b| b.offered.first()).map(String::as_str)
}

/// Whether the presenter should make the frame-interpolation swap chain.
pub(crate) fn wanted() -> bool {
    BINDING.get().is_some() && !OFF.load(Ordering::Acquire)
}

/// The DLL in `dir`, as a full path (the search flags below want one).
fn dll_path(dir: &Path) -> Result<std::path::PathBuf, String> {
    let path = std::path::absolute(dir.join(DLL)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {DLL} in {}", dir.display()));
    }
    Ok(path)
}

fn load(dir: &Path, device: &ID3D12Device, debug: bool) -> Result<Binding, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    };
    let path = dll_path(dir)?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // Its own folder and System32 only, never the current folder.
    let search = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;
    // SAFETY: a NUL-terminated path to the user's FidelityFX build.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), search) };
    if module.is_null() {
        return Err(format!(
            "{DLL} did not load ({})",
            std::io::Error::last_os_error()
        ));
    }
    let library = Library(module);
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{DLL} has no {}", name.to_string_lossy()))
    };
    // SAFETY: the API's exports, with its signatures.
    let binding = unsafe {
        Binding {
            create: std::mem::transmute::<*const c_void, Create>(find(c"ffxCreateContext")?),
            destroy: std::mem::transmute::<*const c_void, Destroy>(find(c"ffxDestroyContext")?),
            configure: std::mem::transmute::<*const c_void, Call>(find(c"ffxConfigure")?),
            query: std::mem::transmute::<*const c_void, Call>(find(c"ffxQuery")?),
            dispatch: std::mem::transmute::<*const c_void, Call>(find(c"ffxDispatch")?),
            _library: library,
            offered: Vec::new(),
            debug,
        }
    };
    let offered = versions(binding.query, device)?;
    Ok(Binding { offered, ..binding })
}

/// The frame-generation versions the SDK offers the card; none is an error
/// (a card it does not support).
fn versions(query_fn: Call, device: &ID3D12Device) -> Result<Vec<String>, String> {
    let mut count = 0u64;
    let mut query = GetVersions {
        header: header(GET_VERSIONS),
        create_kind: CREATE_FRAME_GENERATION,
        device: device.as_raw(),
        count: &mut count,
        ids: null_mut(),
        names: null_mut(),
    };
    // SAFETY: a version query naming the host device.
    let code = unsafe { query_fn(null_mut(), &mut query.header) };
    if code != OK || count == 0 {
        return Err(format!(
            "{DLL} offers no frame generation for the host GPU (code {code})"
        ));
    }
    let mut names = vec![null::<c_char>(); count as usize];
    let mut ids = vec![0u64; names.len()];
    query.names = names.as_mut_ptr();
    query.ids = ids.as_mut_ptr();
    // SAFETY: as above, with room for `count` names.
    let code = unsafe { query_fn(null_mut(), &mut query.header) };
    if code != OK {
        return Err(format!(
            "frame generation versions could not be queried (code {code})"
        ));
    }
    Ok(names
        .into_iter()
        .take(count as usize)
        .filter(|n| !n.is_null())
        // SAFETY: NUL-terminated names owned by the SDK.
        .map(|n| unsafe { CStr::from_ptr(n) }.to_string_lossy().into_owned())
        .collect())
}

/// The provider a context was made with, as the SDK names it.
fn provider(binding: &Binding, context: *mut *mut c_void) -> String {
    let mut version = ProviderVersion {
        header: header(GET_PROVIDER_VERSION),
        id: 0,
        name: null(),
    };
    // SAFETY: a provider query on a live context.
    let code = unsafe { (binding.query)(context, &mut version.header) };
    if code != OK || version.name.is_null() {
        return format!("? (code {code})");
    }
    // SAFETY: a NUL-terminated name the DLL keeps.
    let name = unsafe { CStr::from_ptr(version.name) }.to_string_lossy();
    format!("{name} ({:#x})", version.id)
}

/// The swap chain's frame generation: the contexts and the frames prepared.
struct Session {
    /// The frame-interpolation swap chain (`IDXGISwapChain4`), held by the
    /// presenter.
    swap_chain: usize,
    /// The swap chain's ffx context (a slot that stays where it is).
    swap_chain_context: &'static mut *mut c_void,
    /// Size and format of the swap chain's buffers, as last presented.
    size: [u32; 2],
    format: DXGI_FORMAT,
    /// The frame-generation context, once the first prepare made it; the
    /// slot is the frame-generation callback's user context, so it stays
    /// where it is. With the display size and format it was made for.
    context: Option<(&'static mut *mut c_void, [u32; 2], DXGI_FORMAT)>,
    /// The last frame id given to a prepare.
    last_id: u64,
    /// The title's present the last prepare was for.
    last_target: u64,
    /// Prepares made, by the title's present they are for, and their ids.
    pending: VecDeque<Pending>,
    /// What the last configure said (enabled), if one was made.
    configured: Option<bool>,
    /// Real presents since the last line, and when it was.
    presents: u64,
    shown_then: [u64; 2],
    logged: Instant,
}

// SAFETY: the swap chain and the contexts are free-threaded, and used under
// the lock.
unsafe impl Send for Session {}

/// A prepare recorded and not yet configured for its present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pending {
    /// The title's present it is for.
    target: u64,
    /// Its frame id.
    id: u64,
    /// The title's command list it was recorded on (0: not known).
    list: usize,
    /// Whether the title has submitted that list yet.
    submitted: bool,
}

/// How a prepare finds the present it is for (`VICTORY_FSR_FG_PAIR`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pair {
    /// The present after the title submits the list the prepare was
    /// recorded on (the default): what that list draws is in that present
    /// and no earlier one, whenever the title recorded it.
    Submit,
    /// The present after the title recorded it (as before): one too early
    /// if the title records a frame's lists before it presents the last.
    Record,
}

fn parse_pair(value: Option<&str>) -> Pair {
    match value.map(str::trim) {
        Some("record") => Pair::Record,
        _ => Pair::Submit,
    }
}

fn pair() -> Pair {
    static MODE: OnceLock<Pair> = OnceLock::new();
    *MODE.get_or_init(|| parse_pair(std::env::var("VICTORY_FSR_FG_PAIR").ok().as_deref()))
}

/// Since the last line: prepares whose list the title submitted with the
/// present they were recorded for already asked (the record-time pairing
/// gave them the frame before theirs), those submitted in time, and
/// prepares configured for their present that the title had not
/// submitted yet.
static PAIRING: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Whether any prepare's list was seen submitted (before then a prepare
/// not seen submitted is paired by its record time all the same).
static SUBMITS_SEEN: AtomicBool = AtomicBool::new(false);

/// The title submits `lists` (its `ExecuteCommandLists`, in its order,
/// before the work is handed on): the prepares recorded on them belong to
/// its next present (`VICTORY_FSR_FG_PAIR=submit`, the default), and the
/// 5 s line counts those the record-time pairing had one present early.
pub(crate) fn submitted(lists: &[crate::object::This]) {
    if BINDING.get().is_none() || lists.is_empty() {
        return;
    }
    let lists: Vec<usize> = lists.iter().map(|&l| l as usize).collect();
    submitted_before(&lists, crate::queue::presents_asked() + 1);
}

/// [`submitted`] of the title lists `lists` (their addresses), the title's
/// next present being `next`.
fn submitted_before(lists: &[usize], next: u64) {
    let mut session = session();
    let Some(s) = session.as_mut() else { return };
    if s.pending.is_empty() {
        return;
    }
    let mut late = Vec::new();
    let on_time = retarget(&mut s.pending, lists, next, pair(), &mut late);
    if on_time + late.len() as u64 > 0 {
        SUBMITS_SEEN.store(true, Ordering::Relaxed);
    }
    PAIRING[1].fetch_add(on_time, Ordering::Relaxed);
    PAIRING[0].fetch_add(late.len() as u64, Ordering::Relaxed);
    static SAID: AtomicU64 = AtomicU64::new(0);
    for (id, recorded_for) in late {
        if SAID.fetch_add(1, Ordering::Relaxed) < 4 {
            tracing::info!(
                id,
                recorded_for,
                submitted_before = next,
                mode = ?pair(),
                "FidelityFX frame generation: a prepare's list was submitted after the present it was recorded for had been asked (VICTORY_FSR_FG_PAIR)"
            );
        }
    }
}

/// The prepares of `pending` recorded on one of `lists`, which the title
/// submits now with `next` its next present, are marked submitted; under
/// [`Pair::Submit`] they are for `next` from here on. Those that were
/// recorded for another present go into `late` (id, recorded for); the
/// count of the others is returned.
fn retarget(pending: &mut VecDeque<Pending>, lists: &[usize], next: u64, mode: Pair, late: &mut Vec<(u64, u64)>) -> u64 {
    let mut on_time = 0;
    let mut moved = false;
    for p in pending.iter_mut() {
        if p.submitted || p.list == 0 || !lists.contains(&p.list) {
            continue;
        }
        p.submitted = true;
        if next == p.target {
            on_time += 1;
            continue;
        }
        late.push((p.id, p.target));
        if mode == Pair::Submit {
            p.target = next;
            moved = true;
        }
    }
    if moved {
        keep_newest_per_present(pending);
    }
    on_time
}

/// Puts the prepare just recorded into `pending`. Two prepares recorded for
/// one present (a frame the title upscaled twice): the later one stands. A
/// prepare already submitted and so moved to this present
/// ([`Pair::Submit`]) is not such a one: it is the frame before's, recorded
/// one present early as the title records them, and stays. (It was
/// dropped: then nearly no present had a prepare, and frame generation
/// showed 0.2 generated pictures a second of 30, run 2026-11-27 15:05.)
fn register(pending: &mut VecDeque<Pending>, new: Pending, mode: Pair) {
    if pending.back().is_some_and(|p| p.target == new.target && (mode == Pair::Record || !p.submitted)) {
        pending.pop_back();
    }
    pending.push_back(new);
    while pending.len() > PENDING_MOST {
        pending.pop_front();
    }
}

/// The most prepares waiting for their presents (the host presents some
/// frames behind the title's calls).
const PENDING_MOST: usize = 8;

/// Of prepares for one present, the last recorded alone stays.
fn keep_newest_per_present(pending: &mut VecDeque<Pending>) {
    let mut kept: VecDeque<Pending> = VecDeque::with_capacity(pending.len());
    for p in pending.drain(..) {
        kept.retain(|k| k.target != p.target);
        kept.push_back(p);
    }
    kept.make_contiguous().sort_by_key(|p| p.target);
    *pending = kept;
}

/// The prepare to configure for the title's present `frame`, taken out of
/// `pending` (with those for earlier presents, which are gone: counted in
/// `missed`). In [`Pair::Submit`] a prepare whose list the title has not
/// submitted is for a later present and stays, once submissions are seen.
fn take_ready(pending: &mut VecDeque<Pending>, frame: u64, mode: Pair, submits_seen: bool, missed: &mut u64) -> Option<u64> {
    let counts = |p: &Pending| mode == Pair::Record || !submits_seen || p.list == 0 || p.submitted;
    let mut ready = None;
    let mut kept = VecDeque::with_capacity(pending.len());
    for p in pending.drain(..) {
        if !counts(&p) {
            kept.push_back(p);
        } else if p.target < frame {
            *missed += 1;
        } else if p.target == frame {
            if !p.submitted && p.list != 0 {
                PAIRING[2].fetch_add(1, Ordering::Relaxed);
            }
            ready = Some(p.id);
        } else {
            kept.push_back(p);
        }
    }
    *pending = kept;
    ready
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

/// Waits until the frame-interpolation swap chain has shown what it holds,
/// before the swap chain's buffers are replaced (reference preview
/// 092d4cd4). Said once a code that is not OK.
pub(crate) fn wait_for_presents() {
    let Some(binding) = BINDING.get() else { return };
    let code = {
        let mut session = session();
        let Some(s) = session.as_mut() else { return };
        one_at_a_time(None, || {
            // SAFETY: the live swap chain's context, held under the session
            // lock.
            unsafe { (binding.dispatch)(&mut *s.swap_chain_context, &mut header(WAIT_FOR_PRESENTS)) }
        })
    };
    if let Some(code) = code
        && code != OK
    {
        tracing::warn!(code, "FidelityFX: could not wait for queued frame-generation presents");
    }
}

fn session() -> std::sync::MutexGuard<'static, Option<Session>> {
    SESSION.lock().unwrap_or_else(|e| e.into_inner())
}

/// The ffx surface format of a swap chain format (FfxApiSurfaceFormat).
fn surface_format(format: DXGI_FORMAT) -> Option<u32> {
    Some(match format {
        DXGI_FORMAT_R16G16B16A16_FLOAT => 4,
        DXGI_FORMAT_R8G8B8A8_UNORM => 10,
        DXGI_FORMAT_B8G8R8A8_UNORM => 14,
        DXGI_FORMAT_R10G10B10A2_UNORM => 17,
        _ => return None,
    })
}

/// The frame-generation flags for an upscaler's (FfxApiCreateContextUpscaleFlags
/// share these bits for motion vectors and depth) and a back-buffer format:
/// the presented picture is HDR only in a float swap chain (the upscaler's
/// own HDR flag is about its input, before tone mapping).
fn context_flags(upscale_flags: u32, format: DXGI_FORMAT) -> u32 {
    let shared = FG_DISPLAY_RESOLUTION_MOTION_VECTORS
        | FG_MOTION_VECTORS_JITTER_CANCELLATION
        | FG_DEPTH_INVERTED
        | FG_DEPTH_INFINITE;
    (upscale_flags & shared)
        | if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            FG_HIGH_DYNAMIC_RANGE
        } else {
            0
        }
}

/// The frame-interpolation swap chain for `hwnd`, presenting from `queue`
/// (`ffxCreateContextDescFrameGenerationSwapChainForHwndDX12`); `None`, said
/// once, if the provider refuses it (the caller makes an ordinary one).
///
/// # Safety
/// A live factory, queue and window; `desc` describes a flip-model chain.
pub(crate) unsafe fn swap_chain_for_hwnd(
    factory: &IDXGIFactory2,
    queue: &ID3D12CommandQueue,
    hwnd: HWND,
    desc: &DXGI_SWAP_CHAIN_DESC1,
) -> Option<IDXGISwapChain3> {
    if !wanted() {
        return None;
    }
    let binding = BINDING.get()?;
    let fullscreen = DXGI_SWAP_CHAIN_FULLSCREEN_DESC {
        Windowed: true.into(),
        ..Default::default()
    };
    let mut made: *mut c_void = null_mut();
    let mut create = CreateSwapChainForHwnd {
        header: header(CREATE_SWAP_CHAIN_FOR_HWND),
        swap_chain: &mut made,
        hwnd: hwnd.0,
        desc,
        fullscreen: &fullscreen,
        factory: factory.as_raw(),
        queue: queue.as_raw(),
    };
    let slot: &'static mut *mut c_void = Box::leak(Box::new(null_mut()));
    // SAFETY: a creation chain of live objects; the DLL writes the context
    // into the slot and the swap chain (one reference, ours) into `made`.
    let code = unsafe { (binding.create)(&mut *slot, &mut create.header, null()) };
    if code != OK || made.is_null() {
        off(format!(
            "the provider did not make the frame-interpolation swap chain (code {code})"
        ));
        return None;
    }
    // SAFETY: the reference the creation gave us.
    let chain = unsafe { IDXGISwapChain4::from_raw(made) };
    let Ok(chain3) = chain.cast::<IDXGISwapChain3>() else {
        off("the frame-interpolation swap chain is not a DXGI swap chain".into());
        return None;
    };
    tracing::info!(
        provider = provider(binding, &mut *slot),
        width = desc.Width,
        height = desc.Height,
        format = desc.Format.0,
        "FidelityFX: presenting through the frame-interpolation swap chain"
    );
    let mut session = session();
    let s = session.insert(Session {
        swap_chain: chain.as_raw() as usize,
        swap_chain_context: slot,
        size: [desc.Width, desc.Height],
        format: desc.Format,
        context: None,
        last_id: 0,
        last_target: 0,
        pending: VecDeque::new(),
        configured: None,
        presents: 0,
        shown_then: [0, 0],
        logged: Instant::now(),
    });
    // The title made its upscaler before its first present: the context now.
    let upscaler = *UPSCALER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((flags, max_render, _)) = upscaler {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a plain query of a live queue.
        if unsafe { queue.GetDevice(&mut device) }.is_ok()
            && let Some(device) = device
        {
            make_context(s, binding, &device, flags, max_render);
        }
    }
    Some(chain3)
}

/// The title's upscaler context, as it was made last: its creation flags,
/// largest render size and largest output, for the frame-generation context.
static UPSCALER: Mutex<Option<(u32, [u32; 2], [u32; 2])>> = Mutex::new(None);

/// The title made an upscaler context with `flags`, `max_render` and
/// `max_output` (the FSR output size, which the swap chain and so frame
/// generation's display size should be too). The
/// frame-generation context is made here if the swap chain is there (else
/// when it is, or at the first prepare): making it takes seconds (run on an
/// RX 9070 XT, FSR frame generation 4.0.1: 4.7 s the first time), which the
/// title already expects of this call, and not of an upscaling in the world.
pub fn upscaler_made(
    device: &ID3D12Device,
    flags: u32,
    max_render: [u32; 2],
    max_output: [u32; 2],
) {
    *UPSCALER.lock().unwrap_or_else(|e| e.into_inner()) = Some((flags, max_render, max_output));
    let Some(binding) = BINDING.get() else { return };
    if OFF.load(Ordering::Acquire) {
        return;
    }
    if let Some(s) = session().as_mut() {
        make_context(s, binding, device, flags, max_render);
    }
}

/// Whether the swap chain (`display`) is the upscaler's output size: they
/// differ only if the title presents another size than it upscales to.
fn display_is_upscaler_output(display: [u32; 2], upscaler_output: Option<[u32; 2]>) -> bool {
    upscaler_output.is_none_or(|o| o == [0, 0] || o == display)
}

/// The card's memory the frame-generation context took when it was made
/// (the system's count before and after; other allocations of the moment
/// count too).
pub(crate) static CONTEXT_CARD_BYTES: AtomicU64 = AtomicU64::new(0);

/// Makes the frame-generation context for the swap chain's size and format
/// if there is none (`ffxCreateContext` of a
/// `ffxCreateContextDescFrameGeneration` on the host device); `false`, said
/// once, if the provider refuses it.
fn make_context(
    s: &mut Session,
    binding: &Binding,
    device: &ID3D12Device,
    upscale_flags: u32,
    max_render: [u32; 2],
) -> bool {
    if s.context.is_some() {
        return true;
    }
    let Some(format) = surface_format(s.format) else {
        off(format!(
            "frame generation has no surface format for the swap chain's DXGI format {}",
            s.format.0
        ));
        return false;
    };
    let mut backend = Backend {
        header: header(BACKEND_DX12),
        device: device.as_raw(),
    };
    let mut create = CreateFrameGeneration {
        header: Header {
            kind: CREATE_FRAME_GENERATION,
            next: &raw mut backend.header,
        },
        flags: context_flags(upscale_flags, s.format),
        display: s.size,
        // Render sizes never exceed the output; the upscaler's largest
        // where the title gave one that fits.
        max_render: if max_render[0] > 0 && max_render[0] <= s.size[0] && max_render[1] <= s.size[1]
        {
            max_render
        } else {
            s.size
        },
        back_buffer_format: format,
    };
    let slot: &'static mut *mut c_void = Box::leak(Box::new(null_mut()));
    let began = Instant::now();
    // What the card holds before and after: the context's own resources at
    // the display size (said in the memory breakdown line).
    let card_before = crate::host::made_host().and_then(|h| h.video_memory()).map(|m| m[1]);
    // SAFETY: a creation chain of live objects for the host device.
    let code = unsafe { (binding.create)(&mut *slot, &mut create.header, null()) };
    if code != OK {
        off(format!(
            "the provider refused the frame-generation context (code {code}, display {:?}, render {:?}, flags {:#x})",
            create.display, create.max_render, create.flags
        ));
        return false;
    }
    let card_after = crate::host::made_host().and_then(|h| h.video_memory()).map(|m| m[1]);
    if let (Some(before), Some(after)) = (card_before, card_after) {
        CONTEXT_CARD_BYTES.store(after.saturating_sub(before), Ordering::Relaxed);
    }
    let upscaler_output = UPSCALER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|u| u.2);
    tracing::info!(
        provider = provider(binding, &mut *slot),
        display = ?create.display,
        max_render = ?create.max_render,
        ?upscaler_output,
        panel_scale = crate::host::panel::scale(create.display[1]),
        flags = format_args!("{:#x}", create.flags),
        back_buffer_format = format,
        ms = began.elapsed().as_millis() as u64,
        card_mb = CONTEXT_CARD_BYTES.load(Ordering::Relaxed) >> 20,
        "FidelityFX: frame-generation context on the host"
    );
    if !display_is_upscaler_output(create.display, upscaler_output) {
        tracing::warn!(display = ?create.display, ?upscaler_output,
            "FidelityFX: the swap chain is not the size the title upscales to; frame generation interpolates the presented size");
    }
    s.context = Some((slot, s.size, s.format));
    true
}

/// One frame's inputs to frame generation: the title's upscaling, as the
/// upscaler was given it (host textures in place of the title's).
pub struct Frame {
    /// The upscaler context's creation flags and largest render size.
    pub upscale_flags: u32,
    pub max_render: [u32; 2],
    pub render_size: [u32; 2],
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub frame_ms: f32,
    /// The title reset the upscaler's history (a camera cut).
    pub reset: bool,
    pub near: f32,
    pub far: f32,
    pub fov: f32,
    pub meters: f32,
    pub depth: Resource,
    pub motion: Resource,
}

/// Records frame generation's prepare for the title's next present on
/// `list`, the open host list its upscaling was recorded on, after the
/// upscaling. `false` when nothing was recorded (no frame-interpolation
/// swap chain yet, or frame generation is off).
pub fn prepare(device: &ID3D12Device, list: &ID3D12GraphicsCommandList, frame: &Frame) -> bool {
    prepare_on(device, 0, list, frame)
}

/// [`prepare`] of an upscaling the title recorded on its command list
/// `title_list` (its object's address): the present it is for is the one
/// after the title submits that list ([`submitted`], `VICTORY_FSR_FG_PAIR`).
pub fn prepare_on(device: &ID3D12Device, title_list: usize, list: &ID3D12GraphicsCommandList, frame: &Frame) -> bool {
    prepare_for(device, list, frame, crate::queue::presents_asked() + 1, title_list)
}

/// [`prepare`] for the title's present number `target`.
fn prepare_for(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    frame: &Frame,
    target: u64,
    title_list: usize,
) -> bool {
    if OFF.load(Ordering::Acquire) {
        return false;
    }
    let Some(binding) = BINDING.get() else {
        return false;
    };
    let mut session = session();
    let Some(s) = session.as_mut() else {
        return false;
    };
    // (Made at the upscaler's creation or the swap chain's as a rule.)
    if !make_context(s, binding, device, frame.upscale_flags, frame.max_render) {
        return false;
    }
    // A present without a prepare since the last (a menu, a frame the title
    // did not upscale) or two prepares for one present: the history does
    // not continue, and the provider is told so by an id one further.
    let continues = s.last_target != 0 && target == s.last_target + 1;
    let id = s.last_id + if frame.reset || !continues { 2 } else { 1 };
    let Some((context, ..)) = s.context.as_mut() else {
        return false;
    };
    let mut prepare = Prepare {
        header: header(PREPARE_FRAME_GENERATION),
        frame_id: id,
        flags: if binding.debug { DEBUG_FLAGS } else { 0 },
        list: list.as_raw(),
        render_size: frame.render_size,
        jitter: frame.jitter,
        motion_scale: frame.motion_scale,
        frame_ms: frame.frame_ms,
        unused_reset: frame.reset,
        near: frame.near,
        far: frame.far,
        fov: frame.fov,
        meters: frame.meters,
        depth: frame.depth,
        motion: frame.motion,
    };
    // SAFETY: the provider records on an open host list; the textures are
    // alive for the call (the list holds them through submission). On the
    // title's thread: not beside the present's calls on the context.
    let code = one_at_a_time(None, || unsafe { (binding.dispatch)(&mut **context, &mut prepare.header) })
        .expect("without a limit the call is always made");
    if code != OK {
        drop(session);
        off(format!(
            "the provider refused the frame-generation prepare (code {code})"
        ));
        return false;
    }
    if frame.reset || !continues {
        RESET_ID.store(id, Ordering::Release);
    }
    PREPARED[0].fetch_add(1, Ordering::Relaxed);
    if frame.reset {
        PREPARED[1].fetch_add(1, Ordering::Relaxed);
    } else if !continues {
        PREPARED[2].fetch_add(1, Ordering::Relaxed);
    }
    register(&mut s.pending, Pending { target, id, list: title_list, submitted: false }, pair());
    (s.last_id, s.last_target) = (id, target);
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        tracing::info!(
            id,
            target,
            render = ?frame.render_size,
            jitter = ?frame.jitter,
            motion_vector_scale = ?frame.motion_scale,
            frame_ms = frame.frame_ms,
            near = frame.near,
            far = frame.far,
            fov = frame.fov,
            "FidelityFX: first frame-generation prepare recorded after the title's upscaling"
        );
    });
    true
}

/// Before the swap chain presents the title's present number `frame`, of
/// that size and format: frame generation is configured for it, enabled if
/// its upscaling was prepared. `true` when the swap chain's present
/// callback draws the panel (frame generation was configured), so the
/// presenter must not draw it on the buffer. `hudless`: the picture without
/// the interface for it, in the all-shader-resource state, if the presenter
/// drew one ([`hudless_wanted`]), given as `HUDLessColor`.
pub(crate) fn before_present(
    frame: u64,
    size: (u32, u32),
    format: DXGI_FORMAT,
    hudless: Option<&ID3D12Resource>,
    bars: Option<crate::letterbox::Restore>,
) -> bool {
    let Some(binding) = BINDING.get() else {
        return false;
    };
    let mut session = session();
    let Some(s) = session.as_mut() else {
        return false;
    };
    s.size = [size.0, size.1];
    s.format = format;
    s.presents += 1;
    line(s);
    let Some((context, display, made_format)) = s.context.as_mut() else {
        return false;
    };
    // Prepares that were for presents already gone: the title's upscaling
    // would be recorded after the present it belongs to, which this
    // pairing does not expect (said once, if it never paired).
    let mut missed = 0;
    let ready = take_ready(&mut s.pending, frame, pair(), SUBMITS_SEEN.load(Ordering::Relaxed), &mut missed);
    static MISSED: AtomicU64 = AtomicU64::new(0);
    let before = MISSED.fetch_add(missed, Ordering::Relaxed);
    if before < 60 && before + missed >= 60 && s.configured != Some(true) {
        tracing::warn!(frame, "FidelityFX frame generation: 60 prepares came too late for their present; it has not run");
    }
    let off_now = OFF.load(Ordering::Acquire);
    let enabled =
        ready.is_some() && !off_now && *display == [size.0, size.1] && *made_format == format;
    if off_now && s.configured != Some(true) {
        // Off before it was ever on, or already said off: nothing to tell it.
        return s.configured.is_some();
    }
    if !enabled && s.configured == Some(false) {
        return true;
    }
    let mut configure = Configure {
        header: header(CONFIGURE_FRAME_GENERATION),
        swap_chain: s.swap_chain as *mut c_void,
        present: Some(present_callback),
        present_context: null_mut(),
        generate: Some(generate),
        generate_context: (&raw mut **context).cast(),
        enabled,
        // The interpolation runs on the direct queue, behind the frame:
        // the host already keeps a copy queue busy, and an asynchronous one
        // needs frame ids that select double resources.
        allow_async: false,
        hudless: hudless.map_or(Resource::NONE, |h| {
            // SAFETY: a live texture of the presenter's.
            hudless_resource(h.as_raw(), &unsafe { h.GetDesc() }, [size.0, size.1], format)
        }),
        flags: if binding.debug { DEBUG_FLAGS } else { 0 },
        only_generated: false,
        rect: [0, 0, size.0 as i32, size.1 as i32],
        frame_id: ready.unwrap_or(s.last_id),
    };
    // SAFETY: a configuration of the live context for the live swap chain;
    // the callbacks are ours and stay. Not beside a prepare.
    let mut code = one_at_a_time(None, || unsafe { (binding.configure)(&mut **context, &mut configure.header) })
        .expect("without a limit the call is always made");
    if code != OK && !configure.hudless.resource.is_null() {
        // Refused with the picture without the interface: again without it,
        // which is how it ran before; if that is taken, none is given again.
        configure.hudless = Resource::NONE;
        // SAFETY: as above, without it.
        let again = one_at_a_time(None, || unsafe { (binding.configure)(&mut **context, &mut configure.header) })
            .expect("without a limit the call is always made");
        if again == OK {
            HUDLESS_REFUSED.store(true, Ordering::Relaxed);
            tracing::warn!(
                frame,
                code,
                "FidelityFX frame generation refused the picture without the interface (HUDLessColor); it goes on without it for the rest of the run"
            );
        }
        code = again;
    }
    if code != OK {
        let was = s.configured;
        if enabled {
            configure.enabled = false;
            // SAFETY: as above, switched off.
            let again = one_at_a_time(None, || unsafe { (binding.configure)(&mut **context, &mut configure.header) })
                .expect("without a limit the call is always made");
            s.configured = (again == OK).then_some(false).or(was);
        }
        drop(session);
        off(format!(
            "the provider refused the frame-generation configuration (code {code})"
        ));
        return was.is_some();
    }
    // Its first changes between on and paused (a title that upscales every
    // other present would say so every frame).
    static CHANGES: AtomicU64 = AtomicU64::new(0);
    let changed =
        (enabled && s.configured != Some(true)) || (!enabled && s.configured == Some(true));
    if changed && CHANGES.fetch_add(1, Ordering::Relaxed) < 20 {
        if enabled {
            tracing::info!(
                frame,
                id = configure.frame_id,
                "FidelityFX: frame generation on"
            );
        } else {
            tracing::info!(
                frame,
                "FidelityFX: frame generation paused (no upscaling for this present, or the swap chain's size or format changed)"
            );
        }
    }
    if enabled {
        // The bars of this present, for its generated pictures (found by
        // the frame id the swap chain passes its present callback).
        let mut kept = BARS.lock().unwrap_or_else(|e| e.into_inner());
        kept.retain(|(id, _)| *id != configure.frame_id);
        kept.push_back((configure.frame_id, bars));
        while kept.len() > BARS_KEPT {
            kept.pop_front();
        }
        drop(kept);
        let given = !configure.hudless.resource.is_null();
        HUDLESS[usize::from(!given)].fetch_add(1, Ordering::Relaxed);
        HUDLESS_ALL[usize::from(!given)].fetch_add(1, Ordering::Relaxed);
        let why = hudless_why(given, hudless.is_some(), hudless_wanted(), HUDLESS_REFUSED.load(Ordering::Relaxed));
        static SAID: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
        if !SAID[usize::from(!given)].swap(true, Ordering::Relaxed) {
            if given {
                tracing::info!(
                    frame,
                    id = configure.frame_id,
                    width = size.0,
                    height = size.1,
                    "FidelityFX frame generation: the picture without the interface (the scene plane drawn alone) is given as HUDLessColor (first present; VICTORY_FG_HUDLESS)"
                );
            } else {
                tracing::info!(
                    frame,
                    id = configure.frame_id,
                    "FidelityFX frame generation: no picture without the interface for this present ({why}); its UI is interpolated with the scenery"
                );
            }
        }
        *HUDLESS_WHY.lock().unwrap_or_else(|e| e.into_inner()) = why;
    }
    s.configured = Some(enabled);
    true
}

/// The letterbox bars of the last presents with frame generation on, by
/// their frame id (`crate::letterbox`).
static BARS: Mutex<VecDeque<(u64, Option<crate::letterbox::Restore>)>> = Mutex::new(VecDeque::new());

/// Presents whose bars are kept: more than the swap chain has in the air.
const BARS_KEPT: usize = 3;

/// Generated pictures since the last line: their bars put back, a present
/// with bars whose kept rows were not found.
static BARS_PUT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Generated pictures with their bars put back, all the run (for
/// `victory fsr-fg-probe`).
static BARS_PUT_ALL: AtomicU64 = AtomicU64::new(0);

/// `VICTORY_FG_HUDLESS` (on; `0` off; A/B-able in diagnostics builds): the
/// presenter draws the picture without the interface (the scene plane alone,
/// when the title presents two) for [`before_present`] to give, unless the
/// provider refused one this run.
pub(crate) fn hudless_wanted() -> bool {
    !HUDLESS_REFUSED.load(Ordering::Relaxed) && crate::toggled!("VICTORY_FG_HUDLESS")
}

/// The provider refused a configuration with the picture without the
/// interface and took it without (none is given again).
static HUDLESS_REFUSED: AtomicBool = AtomicBool::new(false);

/// Presents configured with frame generation on since the last line: with
/// the picture without the interface, without it.
static HUDLESS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The same, all the run (for `victory fsr-fg-probe`).
static HUDLESS_ALL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Why the last present with frame generation on had no picture without
/// the interface (empty: it had one).
static HUDLESS_WHY: Mutex<&'static str> = Mutex::new("");

/// The ffx description of the picture without the interface `raw`, a 2D
/// texture described by `desc` in the all-shader-resource state; none if it
/// is not of the swap chain's `size` and `format` (the provider tells the UI
/// by comparing the two pictures) or not of a format it takes.
fn hudless_resource(raw: *mut c_void, desc: &D3D12_RESOURCE_DESC, size: [u32; 2], format: DXGI_FORMAT) -> Resource {
    let fits = !raw.is_null()
        && desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.Width == u64::from(size[0])
        && desc.Height == size[1]
        && desc.Format == format;
    match surface_format(format).filter(|_| fits) {
        // Texture 2D, its format, size, one layer, one level, no flags,
        // read only; FFX_API_RESOURCE_STATE_PIXEL_COMPUTE_READ.
        Some(f) => Resource {
            resource: raw,
            description: [2, f, size[0], size[1], 1, 1, 0, 0],
            state: 0xc,
        },
        None => Resource::NONE,
    }
}

/// Why a present with frame generation on had no picture without the
/// interface: whether it was `given`, whether the presenter `drew` one,
/// whether it is `wanted` (`VICTORY_FG_HUDLESS`), whether the provider
/// `refused` one.
fn hudless_why(given: bool, drew: bool, wanted: bool, refused: bool) -> &'static str {
    match (given, drew, wanted, refused) {
        (true, ..) => "",
        (false, _, _, true) => "the provider refused it",
        (false, _, false, false) => "VICTORY_FG_HUDLESS=0",
        (false, false, true, false) => {
            "the title presented one plane, its UI drawn in the scene (Series X, or VICTORY_PLANES=0), or the texture was not made"
        }
        (false, true, true, false) => "it was not of the swap chain's size or format",
    }
}

/// Prepares recorded since the last line: all of them, those after a reset
/// of the title's (a camera cut), and those after a gap (a present without
/// one); both of the last start the history again.
static PREPARED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Every 5 s: pictures shown, real and generated, and the title's presents;
/// the prepares (with the same jitter and motion-vector scale as the
/// upscaling's, in its line) and the new starts among them.
fn line(s: &mut Session) {
    let elapsed = s.logged.elapsed().as_secs_f64();
    if elapsed < 5.0 {
        return;
    }
    let now = shown();
    let [real, generated] = [0, 1].map(|i| (now[i] - s.shown_then[i]) as f64 / elapsed);
    let [prepared, resets, gaps] = PREPARED.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    tracing::info!(
        "FidelityFX frame generation: {:.1} pictures a second shown ({real:.1} the title's, {generated:.1} generated); the title presented {:.1} a second; \
         {prepared} prepares (the upscaling's jitter and motion-vector scale), {resets} after a reset of the title's, {gaps} after a present without one",
        real + generated,
        s.presents as f64 / elapsed
    );
    (s.shown_then, s.presents, s.logged) = (now, 0, Instant::now());
    let [put, missed] = BARS_PUT.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    if put + missed > 0 {
        tracing::info!(
            "FidelityFX frame generation: {put} generated pictures had the letterbox bars put back from the real picture (VICTORY_FG_BARS){}",
            if missed > 0 { format!(", {missed} of a frame none were kept for while bars were") } else { String::new() }
        );
    }
    let [given, without] = HUDLESS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    if given + without > 0 {
        let why = *HUDLESS_WHY.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!(
            "FidelityFX frame generation: {given} of {} presents with frame generation on gave it the picture without the interface \
             (HUDLessColor, the scene plane drawn alone; VICTORY_FG_HUDLESS={}), {without} without{}",
            given + without,
            if hudless_wanted() { "on" } else { "off" },
            if without > 0 { format!(" (the last: {why})") } else { String::new() }
        );
    }
    let [late, on_time, unsubmitted] = PAIRING.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    if late + on_time + unsubmitted > 0 {
        tracing::info!(
            "FidelityFX frame generation pairing: {on_time} prepares' lists submitted before the present they were recorded for, \
             {late} after it (recorded one present early: {}), {unsubmitted} configured for a present before the title submitted their list (VICTORY_FSR_FG_PAIR={:?})",
            if pair() == Pair::Submit { "moved to the present after their submission" } else { "left there" },
            pair()
        );
    }
    let [met, waited, longest] = CONTENDED.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    if met > 0 {
        tracing::info!(
            "FidelityFX frame generation: {met} calls on its context found the other thread in it and waited ({:.2} ms in all, the longest {:.2} ms; VICTORY_FSR_FG_SERIAL={:?})",
            waited as f64 / 1000.0,
            longest as f64 / 1000.0,
            serial()
        );
    }
}

/// Pictures shown by the swap chain so far: the title's, generated.
pub(crate) fn shown() -> [u64; 2] {
    SHOWN.each_ref().map(|n| n.load(Ordering::Relaxed))
}

/// A box of the panel's for the present callback (the panel, the banner of
/// pipelines being made): an upload buffer the card reads (from system
/// memory: no state of it to keep across the swap chain's queues), its
/// footprint, the part of the buffer it covers, and where on the picture.
pub(crate) struct Blit {
    pub(crate) source: ID3D12Resource,
    pub(crate) footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    pub(crate) size: (u32, u32),
    pub(crate) at: (u32, u32),
}

struct Panel(Vec<Blit>);

// SAFETY: free-threaded resources, read by the card only.
unsafe impl Send for Panel {}

static PANEL: Mutex<Panel> = Mutex::new(Panel(Vec::new()));

/// What the present callback puts on each picture from now on (none:
/// nothing).
pub(crate) fn set_panel(blits: Vec<Blit>) {
    PANEL.lock().unwrap_or_else(|e| e.into_inner()).0 = blits;
}

/// A host state for an ffx state (as the PC backend reads it).
fn d3d12_state(state: u32) -> D3D12_RESOURCE_STATES {
    D3D12_RESOURCE_STATES(match state {
        0x1 | 0x80 => 0,
        0x2 => 0x8,
        0x4 => 0x40,
        0x8 => 0x80,
        0xc => 0xc0,
        0x10 => 0x800,
        0x14 => 0xac3,
        0x20 => 0x400,
        0x40 => 0x200,
        0x100 => 0x4,
        0x200 => 0x10,
        _ => 0,
    } as i32)
}

/// The swap chain's present callback, on its presenting thread, for every
/// picture: the picture (real or generated) copied into the buffer shown,
/// and the panel over it.
unsafe extern "C" fn present_callback(params: *mut PresentCallback, _: *mut c_void) -> u32 {
    // SAFETY: the provider passes its description for the call.
    let Some(p) = (unsafe { params.as_ref() }) else {
        return 1;
    };
    SHOWN[usize::from(p.generated)].fetch_add(1, Ordering::Relaxed);
    // SAFETY: borrowed pointers the provider holds for the call.
    let (list, from, to) = unsafe {
        (
            ID3D12GraphicsCommandList::from_raw_borrowed(&p.list),
            ID3D12Resource::from_raw_borrowed(&p.back_buffer.resource),
            ID3D12Resource::from_raw_borrowed(&p.output.resource),
        )
    };
    let (Some(list), Some(from), Some(to)) = (list, from, to) else {
        return 1;
    };
    let (from_state, to_state) = (
        d3d12_state(p.back_buffer.state),
        d3d12_state(p.output.state),
    );
    let copy_source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST;
    let panel = PANEL.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: an open list of the provider's and live resources.
    unsafe {
        let mut pre = Vec::with_capacity(2);
        if from_state != copy_source {
            pre.push(crate::host::transition(from, from_state, copy_source));
        }
        if to_state != copy_dest {
            pre.push(crate::host::transition(to, to_state, copy_dest));
        }
        if !pre.is_empty() {
            list.ResourceBarrier(&pre);
        }
        list.CopyResource(to, from);
        if p.generated {
            put_bars_back(list, to, p.frame_id);
        }
        for blit in &panel.0 {
            let source = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&blit.source),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: blit.footprint,
                },
            };
            let target = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(to),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let part = D3D12_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: blit.size.0,
                bottom: blit.size.1,
                back: 1,
            };
            list.CopyTextureRegion(&target, blit.at.0, blit.at.1, 0, &source, Some(&part));
        }
        let mut post = Vec::with_capacity(2);
        if from_state != copy_source {
            post.push(crate::host::transition(from, copy_source, from_state));
        }
        if to_state != copy_dest {
            post.push(crate::host::transition(to, copy_dest, to_state));
        }
        if !post.is_empty() {
            list.ResourceBarrier(&post);
        }
    }
    OK
}

/// A generated picture of the frame `id` (`to`, in the copy-destination
/// state): the real picture's letterbox bars over it, if that frame had
/// bars kept.
///
/// # Safety
/// An open list; a live texture.
unsafe fn put_bars_back(list: &ID3D12GraphicsCommandList, to: &ID3D12Resource, id: u64) {
    let kept = BARS.lock().unwrap_or_else(|e| e.into_inner());
    let bars = match kept.iter().find(|(kept_id, _)| *kept_id == id) {
        Some((_, Some(bars))) => bars,
        Some((_, None)) => return,
        None => {
            // A frame this does not know while bars are kept.
            if kept.iter().any(|(_, b)| b.is_some()) {
                BARS_PUT[1].fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
    };
    // SAFETY: a live texture.
    let desc = unsafe { to.GetDesc() };
    let (width, height) = bars.size;
    if (desc.Width, desc.Height) != (u64::from(width), height) {
        return;
    }
    // SAFETY: as the caller says; our buffer was written on the queue
    // before this picture's interpolation, and is promoted from common.
    unsafe { bars.copy(list, to, false) };
    BARS_PUT[0].fetch_add(1, Ordering::Relaxed);
    BARS_PUT_ALL.fetch_add(1, Ordering::Relaxed);
}

/// The swap chain's frame-generation callback: the interpolation, by the
/// frame-generation context (`user`, its slot). Run inside `Present`, on
/// the thread that presents, while the title's thread may be preparing.
unsafe extern "C" fn generate(params: *mut DispatchFrameGeneration, user: *mut c_void) -> u32 {
    let Some(binding) = BINDING.get() else {
        return 1;
    };
    // SAFETY: the provider passes its description for the call.
    let Some(p) = (unsafe { params.as_mut() }) else {
        return 1;
    };
    if p.frame_id == RESET_ID.load(Ordering::Acquire) {
        p.reset = true;
    }
    // SAFETY: the context slot given at configure, and the provider's
    // description. Not beside the title's prepare (inside `Present`, on the
    // thread that presents; the wait is bounded in case the provider holds
    // a lock of its own here that a prepare would want).
    let Some(code) = one_at_a_time(Some(GENERATE_WAIT), || unsafe { (binding.dispatch)(user.cast(), &mut p.header) })
    else {
        off(format!(
            "the interpolation waited {} ms for the title's prepare to leave the context",
            GENERATE_WAIT.as_millis()
        ));
        return 1;
    };
    if code != OK {
        // Said here; the next present configures it off.
        off(format!(
            "the provider refused the interpolation (code {code})"
        ));
    }
    code
}

/// Throwaway check that the DLL in `dir` makes frame generation on this PC:
/// its own device, window and swap chain of the `display` size (an FSR
/// output), `frames` frames of a changing picture with depth and motion
/// vectors of the `render` size at about 30 a second through the same calls
/// a run makes, and every context destroyed again. Lines to print; an error
/// if anything was refused.
pub fn probe(
    dir: &Path,
    frames: u32,
    display: [u32; 2],
    render: [u32; 2],
) -> Result<Vec<String>, String> {
    if !(render[0] > 0 && render[1] > 0 && render[0] <= display[0] && render[1] <= display[1]) {
        return Err(format!(
            "render size {render:?} must be within the display {display:?}"
        ));
    }
    probe_inner(dir, frames, display, render).map_err(|e| {
        let why = WHY_OFF.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if why.is_empty() || e.contains(&why) {
            e
        } else {
            format!("{e}: {why}")
        }
    })
}

fn probe_inner(
    dir: &Path,
    frames: u32,
    display: [u32; 2],
    render: [u32; 2],
) -> Result<Vec<String>, String> {
    let error = |e: windows::core::Error| e.to_string();
    let ([width, height], format) = (display, DXGI_FORMAT_R8G8B8A8_UNORM);
    let [render_w, render_h] = render;
    let mut lines = Vec::new();
    // SAFETY: plain object creation; everything is released at the end.
    unsafe {
        let factory: IDXGIFactory6 =
            CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(error)?;
        let adapter: IDXGIAdapter1 = factory
            .EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            .map_err(error)?;
        let name = adapter
            .GetDesc1()
            .map(|d| String::from_utf16_lossy(&d.Description))
            .unwrap_or_default();
        lines.push(format!("adapter        {}", name.trim_end_matches('\0')));
        // The debug layer where it is installed: it checks the states the
        // callbacks and the prepare are told against the ones resources are in.
        let mut debug: Option<ID3D12Debug> = None;
        let layer = D3D12GetDebugInterface(&mut debug).is_ok()
            && debug.inspect(|d| d.EnableDebugLayer()).is_some();
        lines.push(format!(
            "debug layer    {}",
            if layer { "on" } else { "not installed" }
        ));
        let mut device: Option<ID3D12Device> = None;
        windows::Win32::Graphics::Direct3D12::D3D12CreateDevice(
            &adapter,
            windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0,
            &mut device,
        )
        .map_err(error)?;
        let device = device.ok_or("no device")?;
        let binding = load(dir, &device, false)?;
        lines.push(format!("offered        {}", binding.offered.join(", ")));
        BINDING.set(binding).map_err(|_| "loaded twice")?;
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
            .map_err(error)?;
        let hwnd = crate::host::window(width, height).map_err(error)?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let factory2: IDXGIFactory2 = factory.cast().map_err(error)?;
        let swap_chain = swap_chain_for_hwnd(&factory2, &queue, hwnd, &desc)
            .ok_or("no frame-interpolation swap chain")?;
        let committed =
            |w: u32, h: u32, f: DXGI_FORMAT, flags, state| -> Result<ID3D12Resource, String> {
                let mut out = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: w.into(),
                            Height: h,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: f,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            Flags: flags,
                            ..Default::default()
                        },
                        state,
                        None,
                        &mut out,
                    )
                    .map_err(error)?;
                out.ok_or_else(|| "no texture".into())
            };
        let target = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        let color = committed(
            width,
            height,
            format,
            target,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )?;
        // The picture without the interface (`VICTORY_FG_HUDLESS`), as the
        // presenter keeps it: the swap chain's size and format, read by
        // shaders between presents; here the picture itself (no interface).
        let hudless = committed(width, height, format, target, read)?;
        // The letterbox bars put back (`VICTORY_FG_BARS`): black rows.
        let bars = match crate::letterbox::layout(width, format, [height / 16, height / 16]) {
            Some((_, _, bytes)) if crate::letterbox::wanted() => Some(crate::letterbox::buffer(&device, bytes).map_err(error)?),
            _ => None,
        };
        // Depth and motion vectors at the render size, as the title's are.
        let depth = committed(render_w, render_h, DXGI_FORMAT_R32_FLOAT, target, read)?;
        let motion = committed(render_w, render_h, DXGI_FORMAT_R16G16_FLOAT, target, read)?;
        let rtvs: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 3,
                ..Default::default()
            })
            .map_err(error)?;
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
        let first = rtvs.GetCPUDescriptorHandleForHeapStart();
        let views: Vec<_> = [&color, &depth, &motion]
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let at = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: first.ptr + i * step,
                };
                device.CreateRenderTargetView(*r, None, at);
                at
            })
            .collect();
        // A box of the panel's kind, from an upload buffer.
        let (box_w, box_h) = (96u32, 48u32);
        let pitch = (box_w * 4).next_multiple_of(256);
        let upload = {
            let mut out: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_UPLOAD,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: u64::from(pitch * box_h),
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut out,
                )
                .map_err(error)?;
            let out = out.ok_or("no upload buffer")?;
            let mut mapped = null_mut();
            out.Map(0, None, Some(&mut mapped)).map_err(error)?;
            std::ptr::write_bytes(mapped.cast::<u8>(), 0xff, (pitch * box_h) as usize);
            out
        };
        set_panel(vec![Blit {
            source: upload,
            footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: format,
                    Width: box_w,
                    Height: box_h,
                    Depth: 1,
                    RowPitch: pitch,
                },
            },
            size: (box_w, box_h),
            at: (0, 0),
        }]);
        let allocator: ID3D12CommandAllocator = device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .map_err(error)?;
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
            .map_err(error)?;
        list.Close().map_err(error)?;
        let fence: ID3D12Fence = device
            .CreateFence(0, D3D12_FENCE_FLAG_NONE)
            .map_err(error)?;
        let described = |r: &ID3D12Resource, f: u32, usage: u32| Resource {
            resource: r.as_raw(),
            description: [2, f, render_w, render_h, 1, 1, 0, usage],
            state: 0xc,
        };
        // As the title makes its upscaler: the frame-generation context.
        let made = Instant::now();
        upscaler_made(&device, 1 << 3, render, display);
        let context_sizes = session()
            .as_ref()
            .and_then(|s| s.context.as_ref().map(|(_, size, _)| *size));
        lines.push(format!(
            "context        made in {} ms, display {}, max render {render_w}x{render_h}",
            made.elapsed().as_millis(),
            context_sizes.map_or("(none)".into(), |[w, h]| format!("{w}x{h}"))
        ));
        lines.push(format!(
            "swap chain     {width}x{height}, panel scale {}x",
            crate::host::panel::scale(height)
        ));
        if context_sizes != Some(display) {
            return Err(format!(
                "the frame-generation context was not made for the display {width}x{height} ({})",
                lines.join("; ")
            ));
        }
        // The order of the calls (`VICTORY_FSR_FG_PROBE_ORDER`): `title`
        // (the default) as the title makes them, recording frame k's
        // upscaling before it presents frame k-1 and submitting it after
        // that present; `plain`: each frame recorded, submitted and
        // presented in turn.
        let title_order = std::env::var("VICTORY_FSR_FG_PROBE_ORDER").map_or(true, |v| v.trim() != "plain");
        lines.push(format!(
            "order          {} (VICTORY_FSR_FG_PAIR={:?})",
            if title_order { "the title's: frame k recorded before frame k-1 is presented, submitted after" } else { "plain" },
            pair()
        ));
        if title_order {
            let copier: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(error)?;
            let copy: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &copier, None)
                .map_err(error)?;
            copy.Close().map_err(error)?;
            let mut signalled = 0u64;
            let mut settle = |queue: &ID3D12CommandQueue| -> Result<(), String> {
                signalled += 1;
                queue.Signal(&fence, signalled).map_err(error)?;
                while fence.GetCompletedValue() < signalled {
                    std::thread::yield_now();
                }
                Ok(())
            };
            let started = Instant::now();
            let (mut prepared, mut configured) = (0, 0);
            let frames = u64::from(frames);
            // The host's present of frame `p`: the picture into the buffer.
            let present = |p: u64, configured: &mut u32| -> Result<(), String> {
                copier.Reset().map_err(error)?;
                copy.Reset(&copier, None).map_err(error)?;
                let back: ID3D12Resource = swap_chain.GetBuffer(swap_chain.GetCurrentBackBufferIndex()).map_err(error)?;
                copy.ResourceBarrier(&[crate::host::transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST)]);
                copy.CopyResource(&back, &color);
                copy.ResourceBarrier(&[crate::host::transition(&back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT)]);
                let given = probe_hudless(&copy, &color, &hudless);
                copy.Close().map_err(error)?;
                queue.ExecuteCommandLists(&[Some(copy.cast().map_err(error)?)]);
                if before_present(p, (width, height), format, given, probe_bars(bars.as_ref(), (width, height))) {
                    *configured += 1;
                }
                presenting(|| swap_chain.Present(0, DXGI_PRESENT(0))).ok().map_err(error)?;
                Ok(())
            };
            for frame in 1..=frames + 1 {
                // The title records frame k (its present asked so far: k-2).
                if frame <= frames {
                    allocator.Reset().map_err(error)?;
                    list.Reset(&allocator, None).map_err(error)?;
                    let t = frame as f32 / 30.0;
                    list.ResourceBarrier(&[
                        crate::host::transition(&color, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET),
                        crate::host::transition(&depth, read, D3D12_RESOURCE_STATE_RENDER_TARGET),
                        crate::host::transition(&motion, read, D3D12_RESOURCE_STATE_RENDER_TARGET),
                    ]);
                    list.ClearRenderTargetView(views[0], &[t.sin() * 0.5 + 0.5, 0.3, t.cos() * 0.5 + 0.5, 1.0], None);
                    list.ClearRenderTargetView(views[1], &[0.5, 0.0, 0.0, 0.0], None);
                    list.ClearRenderTargetView(views[2], &[0.002, 0.0, 0.0, 0.0], None);
                    list.ResourceBarrier(&[
                        crate::host::transition(&color, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE),
                        crate::host::transition(&depth, D3D12_RESOURCE_STATE_RENDER_TARGET, read),
                        crate::host::transition(&motion, D3D12_RESOURCE_STATE_RENDER_TARGET, read),
                    ]);
                    let inputs = Frame {
                        upscale_flags: 1 << 3,
                        max_render: render,
                        render_size: render,
                        jitter: [0.0, 0.0],
                        motion_scale: [render_w as f32, render_h as f32],
                        frame_ms: 33.3,
                        reset: frame == 1,
                        near: 1000.0,
                        far: 0.1,
                        fov: 1.0,
                        meters: 1.0,
                        depth: described(&depth, 28, 4),
                        motion: described(&motion, 18, 0),
                    };
                    // Recorded for present k-1, as the title's call order says.
                    if prepare_for(&device, &list, &inputs, frame.saturating_sub(1).max(1), frame as usize) {
                        prepared += 1;
                    }
                    list.Close().map_err(error)?;
                }
                // The title presents frame k-1, then the host does.
                if frame > 1 {
                    present(frame - 1, &mut configured)?;
                    settle(&queue)?;
                }
                // The title submits frame k: its present is the next one.
                if frame <= frames {
                    submitted_before(&[frame as usize], frame);
                    queue.ExecuteCommandLists(&[Some(list.cast().map_err(error)?)]);
                    settle(&queue)?;
                }
                if OFF.load(Ordering::Acquire) {
                    break;
                }
                let due = started + std::time::Duration::from_micros(33_333 * frame);
                if let Some(wait) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
            }
            let seconds = started.elapsed().as_secs_f64();
            return probe_end(lines, &device, swap_chain, frames as u32, prepared, configured, seconds);
        }
        let started = Instant::now();
        let mut prepared = 0;
        let mut configured = 0;
        for frame in 1..=u64::from(frames) {
            allocator.Reset().map_err(error)?;
            list.Reset(&allocator, None).map_err(error)?;
            let t = frame as f32 / 30.0;
            list.ResourceBarrier(&[
                crate::host::transition(
                    &color,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                ),
                crate::host::transition(&depth, read, D3D12_RESOURCE_STATE_RENDER_TARGET),
                crate::host::transition(&motion, read, D3D12_RESOURCE_STATE_RENDER_TARGET),
            ]);
            list.ClearRenderTargetView(
                views[0],
                &[t.sin() * 0.5 + 0.5, 0.3, t.cos() * 0.5 + 0.5, 1.0],
                None,
            );
            list.ClearRenderTargetView(views[1], &[0.5, 0.0, 0.0, 0.0], None);
            list.ClearRenderTargetView(views[2], &[0.002, 0.0, 0.0, 0.0], None);
            list.ResourceBarrier(&[
                crate::host::transition(
                    &color,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                ),
                crate::host::transition(&depth, D3D12_RESOURCE_STATE_RENDER_TARGET, read),
                crate::host::transition(&motion, D3D12_RESOURCE_STATE_RENDER_TARGET, read),
            ]);
            // R32_FLOAT is 28, R16G16_FLOAT 18; usage: depth 4, read 0.
            let inputs = Frame {
                upscale_flags: 1 << 3,
                max_render: render,
                render_size: render,
                jitter: [0.0, 0.0],
                motion_scale: [render_w as f32, render_h as f32],
                frame_ms: 33.3,
                reset: frame == 1,
                near: 1000.0,
                far: 0.1,
                fov: 1.0,
                meters: 1.0,
                depth: described(&depth, 28, 4),
                motion: described(&motion, 18, 0),
            };
            if prepare_for(&device, &list, &inputs, frame, 0) {
                prepared += 1;
            }
            // The presenter's copy into the swap chain's buffer.
            let back: ID3D12Resource = swap_chain
                .GetBuffer(swap_chain.GetCurrentBackBufferIndex())
                .map_err(error)?;
            list.ResourceBarrier(&[crate::host::transition(
                &back,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list.CopyResource(&back, &color);
            list.ResourceBarrier(&[crate::host::transition(
                &back,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PRESENT,
            )]);
            let given = probe_hudless(&list, &color, &hudless);
            list.Close().map_err(error)?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(error)?)]);
            if before_present(frame, (width, height), format, given, probe_bars(bars.as_ref(), (width, height))) {
                configured += 1;
            }
            swap_chain.Present(0, DXGI_PRESENT(0)).ok().map_err(error)?;
            queue.Signal(&fence, frame).map_err(error)?;
            while fence.GetCompletedValue() < frame {
                std::thread::yield_now();
            }
            if OFF.load(Ordering::Acquire) {
                break;
            }
            let due = started + std::time::Duration::from_micros(33_333 * frame);
            if let Some(wait) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
        }
        let seconds = started.elapsed().as_secs_f64();
        probe_end(lines, &device, swap_chain, frames, prepared, configured, seconds)
    }
}

/// The end of [`probe_inner`]: the swap chain's pictures counted, the
/// contexts destroyed, the debug layer's errors; an error if frame
/// generation went off or showed no generated picture.
/// The probe's picture without the interface for a present (with
/// `VICTORY_FG_HUDLESS` on): the picture copied into `hudless`, which is
/// left in the all-shader-resource state as the presenter leaves its own.
fn probe_hudless<'a>(
    list: &ID3D12GraphicsCommandList,
    color: &ID3D12Resource,
    hudless: &'a ID3D12Resource,
) -> Option<&'a ID3D12Resource> {
    if !hudless_wanted() {
        return None;
    }
    let read = D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE;
    // SAFETY: an open list of the probe's; its live textures (the picture
    // in the copy-source state).
    unsafe {
        list.ResourceBarrier(&[crate::host::transition(hudless, read, D3D12_RESOURCE_STATE_COPY_DEST)]);
        list.CopyResource(hudless, color);
        list.ResourceBarrier(&[crate::host::transition(hudless, D3D12_RESOURCE_STATE_COPY_DEST, read)]);
    }
    Some(hudless)
}

/// The probe's letterbox bars (with `VICTORY_FG_BARS` on): a 16th of the
/// picture at the top and at the bottom, black (a buffer of zeros), put
/// back over each generated picture.
fn probe_bars(bars: Option<&ID3D12Resource>, (width, height): (u32, u32)) -> Option<crate::letterbox::Restore> {
    Some(crate::letterbox::Restore {
        buffer: bars?.clone(),
        top: height / 16,
        bottom: height / 16,
        size: (width, height),
        format: DXGI_FORMAT_R8G8B8A8_UNORM,
    })
}

fn probe_end(
    mut lines: Vec<String>,
    device: &ID3D12Device,
    swap_chain: IDXGISwapChain3,
    frames: u32,
    prepared: u32,
    configured: u32,
    seconds: f64,
) -> Result<Vec<String>, String> {
    // SAFETY: the probe's live objects; the contexts are destroyed once.
    unsafe {
        // Let the swap chain's own thread show what it holds.
        {
            let mut wait = header(WAIT_FOR_PRESENTS);
            let mut s = session();
            if let Some(s) = s.as_mut() {
                let code = (BINDING.get().ok_or("unloaded")?.dispatch)(
                    &mut *s.swap_chain_context,
                    &mut wait,
                );
                lines.push(format!("wait presents  code {code}"));
            }
        }
        let [real, generated] = shown();
        lines.push(format!(
            "prepared       {prepared} of {frames} frames, configured {configured}"
        ));
        lines.push(format!(
            "shown          {real} real + {generated} generated pictures in {seconds:.2} s ({:.1} a second, {:.1} real)",
            (real + generated) as f64 / seconds,
            real as f64 / seconds
        ));
        let [given, without] = HUDLESS_ALL.each_ref().map(|n| n.load(Ordering::Relaxed));
        lines.push(format!(
            "without UI     the picture given as HUDLessColor on {given} of {} presents with frame generation on{}",
            given + without,
            if HUDLESS_REFUSED.load(Ordering::Relaxed) {
                " (the provider refused it)"
            } else if !hudless_wanted() {
                " (VICTORY_FG_HUDLESS=0)"
            } else {
                ""
            }
        ));
        lines.push(format!(
            "bars           put back on {} generated pictures{}",
            BARS_PUT_ALL.load(Ordering::Relaxed),
            if crate::letterbox::wanted() { "" } else { " (VICTORY_FG_BARS=0)" }
        ));
        BARS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        set_panel(Vec::new());
        let failed = OFF
            .load(Ordering::Acquire)
            .then(|| WHY_OFF.lock().unwrap_or_else(|e| e.into_inner()).clone());
        // Destroyed again: the frame-generation context, our swap chain
        // reference, then the swap chain's context (which owns it).
        let binding = BINDING.get().ok_or("unloaded")?;
        if let Some(mut s) = session().take() {
            if let Some((context, ..)) = s.context.take() {
                let code = (binding.destroy)(context, null());
                lines.push(format!(
                    "destroyed      frame-generation context: code {code}"
                ));
            }
            drop(swap_chain);
            let code = (binding.destroy)(s.swap_chain_context, null());
            lines.push(format!("destroyed      swap chain context: code {code}"));
        }
        if let Ok(messages) = device.cast::<ID3D12InfoQueue>() {
            let errors: Vec<String> = (0..messages.GetNumStoredMessages())
                .filter_map(|i| {
                    let mut size = 0;
                    messages.GetMessage(i, None, &mut size).ok()?;
                    let mut bytes = vec![0u64; size.div_ceil(8)];
                    let message = bytes.as_mut_ptr().cast::<D3D12_MESSAGE>();
                    messages.GetMessage(i, Some(message), &mut size).ok()?;
                    let m = &*message;
                    (m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0).then(|| {
                        CStr::from_ptr(m.pDescription.cast())
                            .to_string_lossy()
                            .into_owned()
                    })
                })
                .collect();
            lines.push(format!("debug layer    {} errors", errors.len()));
            lines.extend(errors.iter().take(8).map(|e| format!("  {e}")));
        }
        if let Some(why) = failed {
            return Err(why);
        }
        if generated == 0 {
            return Err(format!(
                "no generated pictures were shown ({})",
                lines.join("; ")
            ));
        }
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texture(width: u64, height: u32, format: DXGI_FORMAT) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            ..Default::default()
        }
    }

    #[test]
    fn the_picture_without_the_interface_is_described_as_the_swap_chain_is() {
        let raw = 0x1000 as *mut c_void;
        let rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
        let given = hudless_resource(raw, &texture(1920, 1080, rgba), [1920, 1080], rgba);
        assert_eq!(given.resource, raw);
        assert_eq!(given.description, [2, 10, 1920, 1080, 1, 1, 0, 0]);
        // Read by the provider's shaders: PIXEL_COMPUTE_READ, which is the
        // host's all-shader-resource state the presenter leaves it in.
        assert_eq!(given.state, 0xc);
        assert_eq!(d3d12_state(given.state), D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE);
    }

    #[test]
    fn a_picture_without_the_interface_unlike_the_swap_chain_is_not_given() {
        let raw = 0x1000 as *mut c_void;
        let rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
        let none = |r: Resource| r.resource.is_null() && r.description == [0; 8];
        assert!(none(hudless_resource(raw, &texture(1280, 720, rgba), [1920, 1080], rgba)));
        assert!(none(hudless_resource(raw, &texture(1920, 1080, DXGI_FORMAT_B8G8R8A8_UNORM), [1920, 1080], rgba)));
        assert!(none(hudless_resource(null_mut(), &texture(1920, 1080, rgba), [1920, 1080], rgba)));
        // A width past 32 bits does not pass for its low half.
        assert!(none(hudless_resource(raw, &texture((1 << 32) + 1920, 1080, rgba), [1920, 1080], rgba)));
        // A format the provider takes no swap chain in.
        let srgb = DXGI_FORMAT_R8G8B8A8_UNORM_SRGB;
        assert!(none(hudless_resource(raw, &texture(1920, 1080, srgb), [1920, 1080], srgb)));
    }

    #[test]
    fn a_present_without_the_picture_says_why() {
        assert_eq!(hudless_why(true, true, true, false), "");
        assert_eq!(hudless_why(false, true, true, true), "the provider refused it");
        assert_eq!(hudless_why(false, false, false, false), "VICTORY_FG_HUDLESS=0");
        assert!(hudless_why(false, false, true, false).contains("one plane"));
        assert!(hudless_why(false, true, true, false).contains("size or format"));
    }

    #[test]
    fn the_upscalers_depth_and_motion_flags_carry_over() {
        // The title's upscaler: HDR input, inverted depth, auto exposure.
        assert_eq!(
            context_flags(0x29, DXGI_FORMAT_R10G10B10A2_UNORM),
            FG_DEPTH_INVERTED
        );
        assert_eq!(
            context_flags(0x29, DXGI_FORMAT_R16G16B16A16_FLOAT),
            FG_DEPTH_INVERTED | FG_HIGH_DYNAMIC_RANGE
        );
        assert_eq!(
            context_flags(0x1e, DXGI_FORMAT_R8G8B8A8_UNORM),
            FG_DISPLAY_RESOLUTION_MOTION_VECTORS
                | FG_MOTION_VECTORS_JITTER_CANCELLATION
                | FG_DEPTH_INVERTED
                | FG_DEPTH_INFINITE
        );
    }

    #[test]
    fn swap_chain_formats_have_ffx_formats() {
        assert_eq!(surface_format(DXGI_FORMAT_R8G8B8A8_UNORM), Some(10));
        assert_eq!(surface_format(DXGI_FORMAT_R10G10B10A2_UNORM), Some(17));
        assert_eq!(surface_format(DXGI_FORMAT_R16G16B16A16_FLOAT), Some(4));
        assert_eq!(surface_format(DXGI_FORMAT_R32G32B32A32_FLOAT), None);
    }

    #[test]
    fn ffx_states_read_as_host_states() {
        assert_eq!(d3d12_state(0x80), D3D12_RESOURCE_STATE_PRESENT);
        assert_eq!(
            d3d12_state(0xc),
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
        );
        assert_eq!(d3d12_state(0x10), D3D12_RESOURCE_STATE_COPY_SOURCE);
        assert_eq!(d3d12_state(0x20), D3D12_RESOURCE_STATE_COPY_DEST);
        assert_eq!(d3d12_state(0x100), D3D12_RESOURCE_STATE_RENDER_TARGET);
    }

    /// The swap chain is the size the title presents; at an FSR output of
    /// 2560x1440 that is the upscaler's output, and the panel stays 1x.
    #[test]
    fn the_display_follows_the_fsr_output() {
        for display in [[1920, 1080], [2560, 1440], [3840, 2160]] {
            assert!(display_is_upscaler_output(display, Some(display)));
            assert!(display_is_upscaler_output(display, None));
            assert!(display_is_upscaler_output(display, Some([0, 0])));
        }
        // The old chain: upscaled to 4K, presented at 1440p.
        assert!(!display_is_upscaler_output(
            [2560, 1440],
            Some([3840, 2160])
        ));
        assert_eq!(crate::host::panel::scale(1080), 1);
        assert_eq!(crate::host::panel::scale(1440), 1);
        assert_eq!(crate::host::panel::scale(2160), 2);
    }

    #[test]
    fn the_serial_switch_reads_its_values() {
        assert_eq!(parse_serial(None), Serial::Calls);
        assert_eq!(parse_serial(Some("1")), Serial::Calls);
        assert_eq!(parse_serial(Some("")), Serial::Calls);
        assert_eq!(parse_serial(Some("0")), Serial::Off);
        assert_eq!(parse_serial(Some(" off ")), Serial::Off);
        assert_eq!(parse_serial(Some("present")), Serial::Present);
        assert_eq!(parse_serial(Some("2")), Serial::Present);
    }

    /// The crash of 2026-11-27: the title's prepare and the present's
    /// interpolation inside the provider's context at once. Threads that
    /// stand for both never find another one inside.
    #[test]
    fn calls_on_the_context_are_made_one_at_a_time() {
        static INSIDE: AtomicBool = AtomicBool::new(false);
        static RAN: AtomicU64 = AtomicU64::new(0);
        let threads: Vec<_> = (0..4)
            .map(|i| {
                std::thread::spawn(move || {
                    for _ in 0..500 {
                        // The interpolation's bounded wait, and the
                        // prepare's and the configure's unbounded one.
                        let limit = (i % 2 == 0).then_some(Duration::from_secs(10));
                        let ran = one_at_a_time_in(Serial::Calls, limit, || {
                            assert!(!INSIDE.swap(true, Ordering::AcqRel), "two calls in the context at once");
                            for _ in 0..50 {
                                std::hint::spin_loop();
                            }
                            INSIDE.store(false, Ordering::Release);
                        });
                        assert!(ran.is_some());
                        RAN.fetch_add(1, Ordering::Relaxed);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(RAN.load(Ordering::Relaxed), 2000);
    }

    /// The interpolation runs inside a configure or a `Present` held whole
    /// on the same thread: it must not wait for itself.
    #[test]
    fn a_call_inside_a_call_on_the_same_thread_goes_ahead() {
        for mode in [Serial::Calls, Serial::Present] {
            let inner = one_at_a_time_in(mode, None, || {
                one_at_a_time_in(mode, Some(Duration::from_millis(1)), || 7)
            });
            assert_eq!(inner, Some(Some(7)));
            assert!(!HOLDING.get());
        }
    }

    /// A prepare that never leaves (a lock of the provider's it waits on
    /// while the present holds it) costs the interpolation its frame, not
    /// the run: the bounded wait gives up.
    #[test]
    fn the_interpolation_gives_up_on_a_prepare_that_stays() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let prepare = std::thread::spawn(move || {
            one_at_a_time_in(Serial::Calls, None, || {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            })
        });
        entered_rx.recv().unwrap();
        let began = Instant::now();
        let gave_up = one_at_a_time_in(Serial::Calls, Some(Duration::from_millis(30)), || ());
        assert_eq!(gave_up, None);
        assert!(began.elapsed() >= Duration::from_millis(30));
        release_tx.send(()).unwrap();
        assert_eq!(prepare.join().unwrap(), Some(()));
        // And with the switch off nothing waits (the old behaviour).
        assert_eq!(one_at_a_time_in(Serial::Off, Some(Duration::ZERO), || 1), Some(1));
    }

    /// Without the PC build, nothing is made and nothing is off by mistake.
    #[test]
    fn without_the_dll_frame_generation_is_not_wanted() {
        let dir = tempfile::tempdir().unwrap();
        assert!(dll_path(dir.path()).unwrap_err().contains(DLL));
        assert!(BINDING.get().is_none());
        assert!(!wanted());
        assert!(!before_present(
            1,
            (3840, 2160),
            DXGI_FORMAT_R10G10B10A2_UNORM,
            None,
            None
        ));
    }

    fn pending(target: u64, id: u64, list: usize, submitted: bool) -> Pending {
        Pending { target, id, list, submitted }
    }

    #[test]
    fn the_pairing_switch_reads_submit_by_default() {
        assert_eq!(parse_pair(None), Pair::Submit);
        assert_eq!(parse_pair(Some("submit")), Pair::Submit);
        assert_eq!(parse_pair(Some(" record ")), Pair::Record);
        assert_eq!(parse_pair(Some("other")), Pair::Submit);
    }

    /// A title that records a frame's upscaling before it presents the last
    /// one: by record time the prepare would be shown one present early; by
    /// submission it waits for the present after its list was submitted.
    #[test]
    fn a_prepare_not_submitted_waits_for_its_own_present() {
        let mut queue = VecDeque::from([pending(10, 7, 0xa0, false)]);
        let mut missed = 0;
        assert_eq!(take_ready(&mut queue, 10, Pair::Submit, true, &mut missed), None);
        assert_eq!(queue.len(), 1);
        // Submitted, then moved to present 11 (as `submitted` does).
        queue[0].submitted = true;
        queue[0].target = 11;
        assert_eq!(take_ready(&mut queue, 11, Pair::Submit, true, &mut missed), Some(7));
        assert!(queue.is_empty());
        assert_eq!(missed, 0);
        // Record-time pairing takes it at once, as before.
        let mut queue = VecDeque::from([pending(10, 7, 0xa0, false)]);
        assert_eq!(take_ready(&mut queue, 10, Pair::Record, true, &mut missed), Some(7));
        // Before any submission was seen (or without its list), as before.
        let mut queue = VecDeque::from([pending(10, 7, 0xa0, false), pending(11, 8, 0, false)]);
        assert_eq!(take_ready(&mut queue, 10, Pair::Submit, false, &mut missed), Some(7));
        assert_eq!(take_ready(&mut queue, 11, Pair::Submit, true, &mut missed), Some(8));
    }

    #[test]
    fn prepares_for_gone_presents_are_dropped_and_counted() {
        let mut queue = VecDeque::from([pending(8, 1, 1, true), pending(9, 2, 2, true), pending(10, 3, 3, true), pending(12, 4, 4, true)]);
        let mut missed = 0;
        assert_eq!(take_ready(&mut queue, 10, Pair::Submit, true, &mut missed), Some(3));
        assert_eq!(missed, 2);
        assert_eq!(queue, VecDeque::from([pending(12, 4, 4, true)]));
    }

    /// When the host presents, relative to the title's calls.
    #[derive(Clone, Copy, Debug)]
    enum HostAt {
        /// Right after the title's `Present`, before it submits the next list.
        AfterPresent,
        /// After it submits the next frame's list.
        AfterSubmit,
        /// Two presents behind the title.
        Behind2,
    }

    /// The title's order (run 2026-11-27 15:05: 150 of 151 prepares were
    /// submitted after the present they were recorded for): it records frame
    /// k's upscaling, then presents frame k-1, then submits frame k's list.
    /// Each present of the host's (k) gets frame k's prepare, under
    /// `submit`, whenever the host presents; `record` pairs it with frame
    /// k+1's (one early), and nothing is lost either way.
    fn title_order(mode: Pair, host: HostAt, frames: u64) -> Vec<(u64, Option<u64>)> {
        let mut pending = VecDeque::new();
        let (mut asked, mut shown, mut missed) = (0u64, 0u64, 0u64);
        let mut out = Vec::new();
        let mut show = |pending: &mut VecDeque<Pending>, upto: u64, shown: &mut u64, out: &mut Vec<_>| {
            while *shown < upto {
                *shown += 1;
                out.push((*shown, take_ready(pending, *shown, mode, true, &mut missed)));
            }
        };
        for k in 1..=frames {
            let list = 0x100 + k as usize;
            register(&mut pending, Pending { target: asked + 1, id: k, list, submitted: false }, mode);
            if k > 1 {
                asked = k - 1;
            }
            if let HostAt::AfterPresent = host {
                show(&mut pending, asked, &mut shown, &mut out);
            }
            retarget(&mut pending, &[list], asked + 1, mode, &mut Vec::new());
            match host {
                HostAt::AfterSubmit => show(&mut pending, asked, &mut shown, &mut out),
                HostAt::Behind2 => show(&mut pending, asked.saturating_sub(2), &mut shown, &mut out),
                HostAt::AfterPresent => {}
            }
        }
        assert_eq!(missed, 0, "{mode:?} {host:?}");
        out
    }

    #[test]
    fn every_present_of_a_title_that_records_one_early_gets_its_own_prepare() {
        for host in [HostAt::AfterPresent, HostAt::AfterSubmit, HostAt::Behind2] {
            let shown = title_order(Pair::Submit, host, 40);
            assert!(shown.len() >= 36, "{host:?}: {shown:?}");
            for (present, ready) in shown {
                assert_eq!(ready, Some(present), "{host:?}: present {present} not enabled with its own frame's prepare");
            }
            // As before: every present enabled, each with the next frame's.
            for (present, ready) in title_order(Pair::Record, host, 40) {
                assert_eq!(ready, Some(present + 1), "{host:?} record: present {present}");
            }
        }
    }

    /// The prepare just recorded for a present displaces one not submitted
    /// for it (the title upscaled that frame twice), not one already moved
    /// there by its submission.
    #[test]
    fn a_moved_prepare_is_not_taken_for_a_second_one_of_its_present() {
        let mut queue = VecDeque::from([pending(5, 1, 0xa, true)]);
        register(&mut queue, pending(5, 2, 0xb, false), Pair::Submit);
        assert_eq!(queue, VecDeque::from([pending(5, 1, 0xa, true), pending(5, 2, 0xb, false)]));
        register(&mut queue, pending(5, 3, 0xc, false), Pair::Submit);
        assert_eq!(queue, VecDeque::from([pending(5, 1, 0xa, true), pending(5, 3, 0xc, false)]));
        let mut queue = VecDeque::from([pending(5, 1, 0xa, true)]);
        register(&mut queue, pending(5, 2, 0xb, false), Pair::Record);
        assert_eq!(queue, VecDeque::from([pending(5, 2, 0xb, false)]));
    }

    #[test]
    fn the_newest_prepare_of_a_present_stays() {
        let mut queue = VecDeque::from([pending(11, 5, 1, true), pending(10, 6, 2, false), pending(11, 7, 3, true)]);
        keep_newest_per_present(&mut queue);
        assert_eq!(queue, VecDeque::from([pending(10, 6, 2, false), pending(11, 7, 3, true)]));
    }
}
