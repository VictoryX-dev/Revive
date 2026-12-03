//! AMD FidelityFX Ray Regeneration (FSR's ray denoiser) on the title's
//! ray-traced indirect light (`VICTORY_FSR_RR=1`, read by `victory run`;
//! off by default, and only while the ray-tracing structure builder runs,
//! `VICTORY_BVH_BUILDER=1`).
//!
//! It is done the way a PC port does it: AMD's signed PC build
//! (`amd_fidelityfx_denoiser_dx12.dll` from `VICTORY_FIDELITYFX_DIR`,
//! nowhere else) is called through the ffx API (the SDK's, MIT; the
//! descriptions of `ffx_denoiser.h`, denoiser API 1.2), from our own list
//! work. Nothing is hooked or injected.
//!
//! Where it sits: the title's diffuse indirect light (probes, bounce) is
//! resolved to the picture's pixels by its program
//! `CS_ScreenProbes_TemporalResolve_*` (`crate::ambient` finds it by name;
//! it writes R9G9B9E5 as 32-bit integers at root parameter 1, place 176, and
//! reads the scene's depth at 0, 464). Right after that dispatch, on the same
//! host list ([`denoise`]):
//!
//! 1. A pass of ours reads the resolved light and the depth through the
//!    title's own views and writes the denoiser's inputs into buffers of
//!    ours: the light as half floats (with a constant hit distance), the
//!    signed linear depth, and normals from the depth (octahedral, linear
//!    roughness 1, material 0). Magenta blocks of probe memory that was
//!    never written (as `crate::ambient` filters them) are taken as black.
//! 2. The buffers are copied into textures of ours, the form the denoiser
//!    reads.
//! 3. `ffxDispatch` of a `ffxDispatchDescDenoiser` with a chained
//!    `ffxDispatchDescDenoiserIndirectDiffuse`, with the title's own motion
//!    vectors: the texture the title gives its FSR upscaling
//!    ([`upscaled`], from `victory_hle::modules::fidelityfx`), moved into a
//!    shader-read state on this list.
//! 4. The denoised light is copied back to a buffer, and a second pass of
//!    ours packs it into the title's image in place of what its resolve
//!    left; everything after the resolve reads that.
//!
//! What the title does not give it, and what stands in: no world-space
//! normals, albedo, roughness or view matrix are known to the layer, so the
//! view is the identity (the denoiser works in view space: normals from the
//! depth, camera position delta zero), diffuse albedo is 1 (the light is
//! denoised as irradiance) and the projection is built from the upscaler's
//! camera (vertical field of view, near and far, reversed depth). The
//! motion vectors are the upscaler's, scaled from its pixels to the UV the
//! denoiser wants; they hold no depth delta (as in AMD's sample). The
//! jitter is given as zero.
//!
//! What it does not replace: the title's own temporal resolve still runs
//! before it (the layer does not know the probes' inputs to it), so this is
//! a second, per-pixel denoise of its output, not a replacement.
//!
//! Any ffx error (no DLL, a card the SDK offers no denoiser for, a refused
//! description) is said once and Ray Regeneration stays off for the rest of
//! the run; the title goes on as without it.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, s};

use crate::framegen::Resource;

/// AMD's PC denoiser, which has the five ffx functions itself.
pub const DLL: &str = "amd_fidelityfx_denoiser_dx12.dll";

// Return code and description types (ffx_api.h, ffx_denoiser.h,
// dx12/ffx_api_dx12.h).
const OK: u32 = 0;
const BACKEND_DX12: u64 = 2;
const GET_VERSIONS: u64 = 4;
const CREATE_DENOISER: u64 = 0x5_0001;
const DISPATCH_DENOISER: u64 = 0x5_0041;
const DISPATCH_INDIRECT_DIFFUSE: u64 = 0x5_0047;

/// FFX_DENOISER_SIGNAL_INDIRECT_DIFFUSE.
const SIGNAL_INDIRECT_DIFFUSE: u32 = 1 << 4;
/// FFX_DENOISER_ENABLE_VALIDATION (the probe's).
const ENABLE_VALIDATION: u32 = 1 << 1;
/// FFX_DENOISER_DISPATCH_RESET.
const DISPATCH_RESET: u32 = 1 << 0;

/// FFX_DENOISER_MAKE_VERSION.
const fn version(major: u32, minor: u32, patch: u32) -> u32 {
    (major << 22) | (minor << 12) | patch
}

/// The denoiser API versions whose descriptions these are (SDK 2.4.0's
/// 1.2.1 and 2.3.0's 1.2.0 have the same layout), newest first: the
/// provider is asked with each until one takes it.
const VERSIONS: [u32; 2] = [version(1, 2, 1), version(1, 2, 0)];

// ffx surface formats (FfxApiSurfaceFormat) and resource states.
const FORMAT_RGBA16F: u32 = 4;
const FORMAT_RGBA8: u32 = 10;
const FORMAT_RG16F: u32 = 18;
const FORMAT_RG32F: u32 = 6;
const FORMAT_R32F: u32 = 28;
const STATE_UAV: u32 = 0x2;
const STATE_READ: u32 = 0xc;
/// The host state for [`STATE_READ`]: pixel and non-pixel shader resource.
pub(crate) const HOST_READ: u32 = 0xc0;

/// Hit distance given with every pixel's light, in metres: the title's
/// probes keep none per pixel.
const HIT_METRES: f32 = 3.0;
/// Linear depth beyond this (the sky) is passed through unchanged.
const FARTHEST: f32 = 5000.0;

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

/// `ffxCreateContextDescDenoiser`.
#[repr(C)]
struct CreateDenoiser {
    header: Header,
    version: u32,
    max_render: [u32; 2],
    signals: u32,
    checkerboard_signals: u32,
    flags: u32,
}

/// `FfxApiDenoiserSignal`.
#[repr(C)]
struct Signal {
    input: Resource,
    output: Resource,
    checkerboard_origin: u32,
}

/// `ffxDispatchDescDenoiserIndirectDiffuse`.
#[repr(C)]
struct DispatchIndirectDiffuse {
    header: Header,
    signal: Signal,
}

/// `ffxDispatchDescDenoiser`.
#[repr(C)]
struct DispatchDenoiser {
    header: Header,
    list: *mut c_void,
    linear_depth: Resource,
    motion: Resource,
    normals: Resource,
    specular_albedo: Resource,
    diffuse_albedo: Resource,
    motion_scale: [f32; 3],
    jitter: [f32; 2],
    camera_delta: [f32; 3],
    /// Row-major, row vectors (`v' = vM`).
    view: [[f32; 4]; 4],
    projection: [[f32; 4]; 4],
    depth_bounds: [f32; 2],
    render_size: [u32; 2],
    frame_index: u32,
    flags: u32,
}

// The layouts of the SDK's headers (x64).
const _: () = assert!(size_of::<CreateDenoiser>() == 0x28);
const _: () = assert!(size_of::<Signal>() == 0x68);
const _: () = assert!(size_of::<DispatchIndirectDiffuse>() == 0x78);
const _: () = assert!(size_of::<DispatchDenoiser>() == 0x1c0);
const _: () = assert!(std::mem::offset_of!(DispatchDenoiser, motion_scale) == 0x108);
const _: () = assert!(std::mem::offset_of!(DispatchDenoiser, view) == 0x128);
const _: () = assert!(std::mem::offset_of!(DispatchDenoiser, frame_index) == 0x1b8);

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
    query: Call,
    dispatch: Call,
    /// What the SDK offers the card, newest first as it lists them.
    offered: Vec<String>,
}

// SAFETY: a loaded module's code.
unsafe impl Send for Binding {}
// SAFETY: as above.
unsafe impl Sync for Binding {}

static BINDING: OnceLock<Binding> = OnceLock::new();

/// Ray Regeneration stopped for the run (an ffx error), and why.
static OFF: AtomicBool = AtomicBool::new(false);
static WHY_OFF: Mutex<String> = Mutex::new(String::new());
/// Denoised frames since the start.
static DENOISED: AtomicU64 = AtomicU64::new(0);

/// Says once why Ray Regeneration is off for the rest of the run.
fn off(why: String) {
    if !OFF.swap(true, Ordering::AcqRel) {
        tracing::warn!(
            "FidelityFX Ray Regeneration is off for the rest of the run: {why}; the title goes on without it"
        );
        *WHY_OFF.lock().unwrap_or_else(|e| e.into_inner()) = why;
    }
}

/// Loads AMD's PC denoiser from `dir` for the host device, before the
/// title starts. Returns what the SDK offers the card; on an error (for the
/// caller to say) Ray Regeneration stays off.
pub fn use_dir(dir: &Path) -> Result<String, String> {
    let device = crate::external::host_device().ok_or("there is no host GPU")?;
    let binding = load(dir, &device)?;
    let offered = binding.offered.join(", ");
    BINDING
        .set(binding)
        .map_err(|_| String::from("the denoiser is already loaded"))?;
    tracing::info!(folder = %dir.display(), offered, "FidelityFX: PC Ray Regeneration loaded (VICTORY_FSR_RR)");
    Ok(offered)
}

/// The Ray Regeneration version offered first (the one its context is
/// made with) while it denoises, for the overlay.
pub(crate) fn running_version() -> Option<&'static str> {
    BINDING.get().filter(|_| wanted()).and_then(|b| b.offered.first()).map(String::as_str)
}

/// Whether the title's indirect light is to be denoised now: the DLL is
/// loaded, nothing was refused, and the structure builder runs (without it
/// the title's rays find nothing to denoise).
pub(crate) fn wanted() -> bool {
    BINDING.get().is_some() && !OFF.load(Ordering::Acquire) && crate::pipeline::builder_whole()
}

/// The DLL in `dir`, as a full path (the search flags below want one).
fn dll_path(dir: &Path) -> Result<std::path::PathBuf, String> {
    let path = std::path::absolute(dir.join(DLL)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {DLL} in {}", dir.display()));
    }
    Ok(path)
}

fn load(dir: &Path, device: &ID3D12Device) -> Result<Binding, String> {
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
            query: std::mem::transmute::<*const c_void, Call>(find(c"ffxQuery")?),
            dispatch: std::mem::transmute::<*const c_void, Call>(find(c"ffxDispatch")?),
            _library: library,
            offered: Vec::new(),
        }
    };
    let offered = versions(binding.query, device)?;
    Ok(Binding { offered, ..binding })
}

/// The denoiser versions the SDK offers the card; none is an error (a card
/// it does not support).
fn versions(query_fn: Call, device: &ID3D12Device) -> Result<Vec<String>, String> {
    let mut count = 0u64;
    let mut query = GetVersions {
        header: header(GET_VERSIONS),
        create_kind: CREATE_DENOISER,
        device: device.as_raw(),
        count: &mut count,
        ids: null_mut(),
        names: null_mut(),
    };
    // SAFETY: a version query naming the host device.
    let code = unsafe { query_fn(null_mut(), &mut query.header) };
    if code != OK || count == 0 {
        return Err(format!(
            "{DLL} offers no Ray Regeneration for the host GPU (code {code})"
        ));
    }
    let mut names = vec![null::<c_char>(); count as usize];
    let mut ids = vec![0u64; names.len()];
    query.names = names.as_mut_ptr();
    query.ids = ids.as_mut_ptr();
    // SAFETY: as above, with room for `count` names.
    let code = unsafe { query_fn(null_mut(), &mut query.header) };
    if code != OK {
        return Err(format!("denoiser versions could not be queried (code {code})"));
    }
    Ok(names
        .into_iter()
        .take(count as usize)
        .filter(|n| !n.is_null())
        // SAFETY: NUL-terminated names owned by the SDK.
        .map(|n| unsafe { CStr::from_ptr(n) }.to_string_lossy().into_owned())
        .collect())
}

/// What the title's last FSR upscaling said that the denoiser needs: its
/// motion vectors (the title's resource) and the camera.
#[derive(Clone, Copy, Debug)]
pub struct Upscaled {
    /// The title's motion-vector resource (a console object).
    pub motion: usize,
    /// The upscaler's motion-vector scale (to its render pixels).
    pub motion_scale: [f32; 2],
    pub render_size: [u32; 2],
    /// The upscaler's camera: near and far plane, vertical field of view
    /// (radians).
    pub near: f32,
    pub far: f32,
    pub fov: f32,
    /// The title reset the upscaler's history (a camera cut).
    pub reset: bool,
}

static UPSCALED: Mutex<Option<Upscaled>> = Mutex::new(None);

/// The title's FSR upscaling ran with these inputs (each frame).
pub fn upscaled(u: Upscaled) {
    *UPSCALED.lock().unwrap_or_else(|e| e.into_inner()) = Some(u);
}

/// What the last upscaling said, for the next resolve.
pub(crate) fn last_upscaled() -> Option<Upscaled> {
    *UPSCALED.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title made an upscaler context with this largest render size: the
/// denoiser's context is made here, a creation the title already expects to
/// take time (unlike a frame in the world).
pub fn upscaler_made(device: &ID3D12Device, max_render: [u32; 2]) {
    if BINDING.get().is_none() || OFF.load(Ordering::Acquire) {
        return;
    }
    let mut session = session();
    let s = session.get_or_insert_with(Session::new);
    make_context(s, device, max_render, 0);
}

/// The denoiser's context, its inputs and the passes of ours around it.
struct Session {
    /// The context slot (where it stays), the largest render size it was
    /// made for and the API version the provider took.
    context: Option<(&'static mut *mut c_void, [u32; 2], u32)>,
    passes: Option<Passes>,
    targets: Option<Targets>,
    /// Targets of an earlier size, kept: lists in flight may name them.
    retired: Vec<Targets>,
    /// The frame index given last.
    last_index: Option<u32>,
    logged: Instant,
    denoised_then: u64,
}

// SAFETY: D3D12 objects are free-threaded, and the context is used under
// the lock.
unsafe impl Send for Session {}

impl Session {
    fn new() -> Self {
        Session {
            context: None,
            passes: None,
            targets: None,
            retired: Vec::new(),
            last_index: None,
            logged: Instant::now(),
            denoised_then: 0,
        }
    }
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

fn session() -> std::sync::MutexGuard<'static, Option<Session>> {
    SESSION.lock().unwrap_or_else(|e| e.into_inner())
}

/// Makes the denoiser's context for render sizes up to `max_render` if
/// there is none (`ffxCreateContext` of a `ffxCreateContextDescDenoiser`
/// for the indirect diffuse signal); `false`, said once, if the provider
/// refuses it.
fn make_context(s: &mut Session, device: &ID3D12Device, max_render: [u32; 2], flags: u32) -> bool {
    if s.context.is_some() {
        return true;
    }
    let Some(binding) = BINDING.get() else {
        return false;
    };
    let began = Instant::now();
    let mut codes = Vec::new();
    for version in VERSIONS {
        let mut backend = Backend {
            header: header(BACKEND_DX12),
            device: device.as_raw(),
        };
        let mut create = CreateDenoiser {
            header: Header {
                kind: CREATE_DENOISER,
                next: &raw mut backend.header,
            },
            version,
            max_render,
            signals: SIGNAL_INDIRECT_DIFFUSE,
            checkerboard_signals: 0,
            flags,
        };
        let slot: &'static mut *mut c_void = Box::leak(Box::new(null_mut()));
        // SAFETY: a creation chain of live objects for the device.
        let code = unsafe { (binding.create)(&mut *slot, &mut create.header, null()) };
        if code == OK && !slot.is_null() {
            tracing::info!(
                offered = binding.offered.first().map_or("?", String::as_str),
                api =format_args!("{}.{}.{}", version >> 22, (version >> 12) & 0x3ff, version & 0xfff),
                ?max_render,
                ms = began.elapsed().as_millis() as u64,
                "FidelityFX: Ray Regeneration context on the host (indirect diffuse)"
            );
            s.context = Some((slot, max_render, version));
            return true;
        }
        codes.push(code);
    }
    off(format!(
        "the provider refused the denoiser context (codes {codes:?} for API versions 1.2.1 and 1.2.0, render {max_render:?})"
    ));
    false
}

// The passes of ours: the inputs from the title's light and depth, and the
// denoised light back into the title's image.
const SOURCE: &str = r#"
#ifdef PREPARE
#define RS "RootConstants(num32BitConstants=12, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2), UAV(u3)"
#else
#define RS "RootConstants(num32BitConstants=12, b0), DescriptorTable(UAV(u0)), SRV(t1)"
#endif
cbuffer Set : register(b0) {
    uint width; uint height; float near; float far;
    float tan_y; float hit; uint pitch_signal; uint pitch_depth;
    uint pitch_normals; uint pitch_out; uint unused0; uint unused1;
};
Texture2D<float> depth : register(t0);
// The title's resolved diffuse light: R9G9B9E5 as 32-bit integers.
RWTexture2D<uint> light : register(u0);
// Half floats, rows of the textures they are copied into.
RWStructuredBuffer<uint2> signal : register(u1);
RWStructuredBuffer<float> linear_depth : register(u2);
RWStructuredBuffer<uint2> normals : register(u3);
StructuredBuffer<uint2> denoised : register(t1);

float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
uint halves(float a, float b) { return f32tof16(a) | (f32tof16(b) << 16); }

#ifdef PREPARE
// Metres from the eye of reversed depth (finite far, or infinite with 0).
float distance_of(float d) {
    float z = far > near ? near * far / (near + d * (far - near)) : near / max(d, 1e-7);
    return min(z, 100000.0);
}
// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p) {
    float2 size = float2(width, height);
    float z = distance_of(depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0)));
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}
// AMD's octahedral encoding, to [0, 1].
float2 octahedron(float3 u) {
    u.xy /= abs(u.x) + abs(u.y) + abs(u.z);
    float2 k = float2(u.x > 0.0 ? 1.0 : -1.0, u.y > 0.0 ? 1.0 : -1.0);
    if (u.z < 0.0) u.xy = (1.0 - abs(u.yx)) * k;
    return u.xy * 0.5 + 0.5;
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void prepare(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 c = seen(p);
    float3 l = seen(p + int2(-1, 0)), r = seen(p + int2(1, 0));
    float3 u = seen(p + int2(0, -1)), d = seen(p + int2(0, 1));
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float3 was = unpack(light[p]);
    if (any(isnan(was)) || any(isinf(was))) was = 0.0;
    // Probe memory that was never written (as crate::ambient filters it).
    if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
    signal[at.y * pitch_signal + at.x] = uint2(halves(was.r, was.g), halves(was.b, hit));
    // Right-handed view space for the denoiser (looking down -z): signed
    // linear depth is negative, and so is z of a normal facing away.
    linear_depth[at.y * pitch_depth + at.x] = -c.z;
    float2 o = octahedron(float3(n.x, n.y, -n.z));
    normals[at.y * pitch_normals + at.x] = uint2(halves(o.x, o.y), halves(1.0, 0.0));
}
#endif

#ifdef COMPOSE
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void compose(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    uint2 v = denoised[at.y * pitch_out + at.x];
    float3 c = float3(f16tof32(v.x), f16tof32(v.x >> 16), f16tof32(v.y));
    if (any(isnan(c)) || any(isinf(c))) return;
    light[at.xy] = pack(max(c, 0.0));
}
#endif
"#;

/// The passes of ours [`Passes::make`] compiles, as it compiles them
/// (`crate::own`).
pub(crate) fn own_passes() -> Vec<crate::own::Pass> {
    [("PREPARE", "prepare"), ("COMPOSE", "compose")]
        .into_iter()
        .map(|(part, entry)| (format!("#define {part}\n{SOURCE}"), entry, "cs_5_1"))
        .collect()
}

/// The two passes, each with the root signature inside its shader: the
/// prepare's (constants, the title's depth and light, our three input
/// buffers) and the compose's (constants, the title's light, the denoised
/// buffer).
struct Passes {
    prepare: (ID3D12RootSignature, ID3D12PipelineState),
    compose: (ID3D12RootSignature, ID3D12PipelineState),
}

impl Passes {
    fn make(device: &ID3D12Device) -> windows::core::Result<Passes> {
        let pipeline = |part: &str, entry| -> windows::core::Result<(ID3D12RootSignature, ID3D12PipelineState)> {
            let code = crate::own::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"))?;
            // SAFETY: the root signature is inside the shader; plain creations.
            unsafe {
                let root: ID3D12RootSignature = device.CreateRootSignature(0, &code)?;
                let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                };
                let pso = device.CreateComputePipelineState(&desc)?;
                Ok((root, pso))
            }
        };
        Ok(Passes {
            prepare: pipeline("PREPARE", s!("prepare"))?,
            compose: pipeline("COMPOSE", s!("compose"))?,
        })
    }
}

/// A texture of ours the denoiser reads or writes, the buffer it is copied
/// from or into, and the buffer's rows (in texels).
struct Target {
    texture: ID3D12Resource,
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    pitch: u32,
}

/// The denoiser's inputs and output at one render size. At rest: the input
/// textures in the copy-destination state, the output texture and every
/// buffer in unordered access, the albedo in [`HOST_READ`].
struct Targets {
    size: [u32; 2],
    signal: Target,
    depth: Target,
    normals: Target,
    output: Target,
    albedo: ID3D12Resource,
}

fn committed(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    kind: D3D12_HEAP_TYPE,
    state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: plain creation.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: kind,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            desc,
            state,
            None,
            &mut out,
        )?;
    }
    out.ok_or_else(windows::core::Error::empty)
}

fn texture_desc(size: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: flags,
        ..Default::default()
    }
}

fn buffer_desc(bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    }
}

/// A texture and a buffer laid out as its copy footprint.
fn target(
    device: &ID3D12Device,
    size: [u32; 2],
    format: DXGI_FORMAT,
    texel: u32,
    output: bool,
) -> windows::core::Result<Target> {
    let flags = if output {
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
    } else {
        D3D12_RESOURCE_FLAG_NONE
    };
    let desc = texture_desc(size, format, flags);
    let state = if output {
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS
    } else {
        D3D12_RESOURCE_STATE_COPY_DEST
    };
    let texture = committed(device, &desc, D3D12_HEAP_TYPE_DEFAULT, state)?;
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut total = 0u64;
    // SAFETY: a plain query for one subresource.
    unsafe {
        device.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total));
    }
    let buffer = committed(
        device,
        &buffer_desc(total, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    )?;
    Ok(Target {
        texture,
        buffer,
        pitch: footprint.Footprint.RowPitch / texel,
        footprint,
    })
}

impl Targets {
    /// The targets for `size`, the albedo (1 everywhere, sqrt-encoded as
    /// the denoiser wants) filled on `list`.
    fn make(device: &ID3D12Device, list: &ID3D12GraphicsCommandList, size: [u32; 2]) -> windows::core::Result<Targets> {
        let half4 = DXGI_FORMAT_R16G16B16A16_FLOAT;
        let albedo_desc = texture_desc(size, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE);
        let albedo = committed(device, &albedo_desc, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COPY_DEST)?;
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        // SAFETY: a plain query; the upload buffer is mapped and filled once,
        // and kept by the targets until the list has run (it is retired with
        // them, never freed during the run).
        unsafe {
            device.GetCopyableFootprints(&albedo_desc, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total));
        }
        let upload = committed(
            device,
            &buffer_desc(total, D3D12_RESOURCE_FLAG_NONE),
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        // SAFETY: an upload buffer of `total` bytes.
        unsafe {
            let mut mapped = null_mut();
            upload.Map(0, None, Some(&mut mapped))?;
            std::ptr::write_bytes(mapped.cast::<u8>(), 0xff, total as usize);
            upload.Unmap(0, None);
            list.CopyTextureRegion(
                &D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&albedo),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                },
                0,
                0,
                0,
                &D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&upload),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                },
                None,
            );
            list.ResourceBarrier(&[crate::host::transition(
                &albedo,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATES(HOST_READ as i32),
            )]);
        }
        // Kept for the copy (the run keeps every targets' resources).
        std::mem::forget(upload);
        Ok(Targets {
            size,
            signal: target(device, size, half4, 8, false)?,
            depth: target(device, size, DXGI_FORMAT_R32_FLOAT, 4, false)?,
            normals: target(device, size, half4, 8, false)?,
            output: target(device, size, half4, 8, true)?,
            albedo,
        })
    }
}

/// An ffx description of a 2D texture of ours.
fn described(texture: &ID3D12Resource, format: u32, size: [u32; 2], usage: u32, state: u32) -> Resource {
    Resource {
        resource: texture.as_raw(),
        description: [2, format, size[0], size[1], 1, 1, 0, usage],
        state,
    }
}

/// The ffx format of a motion-vector texture's DXGI format.
pub(crate) fn motion_format(format: DXGI_FORMAT) -> Option<u32> {
    Some(match format {
        DXGI_FORMAT_R16G16_FLOAT => FORMAT_RG16F,
        DXGI_FORMAT_R32G32_FLOAT => FORMAT_RG32F,
        DXGI_FORMAT_R16G16B16A16_FLOAT => FORMAT_RGBA16F,
        _ => return None,
    })
}

/// The camera the projection is built from.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Camera {
    /// Near and far plane in metres (far 0: infinite).
    pub near: f32,
    pub far: f32,
    /// Tangent of half the vertical field of view.
    pub tan_y: f32,
}

impl Camera {
    /// From the upscaler's camera; the stand-in's (`crate::ambient`) where
    /// it gave none that makes sense.
    pub(crate) fn of(u: Option<&Upscaled>) -> Camera {
        let mut camera = Camera {
            near: 0.1,
            far: 0.0,
            tan_y: 0.45,
        };
        let Some(u) = u else { return camera };
        let ok = |v: f32| v.is_finite() && v > 0.0;
        // (Reversed depth: the title may give near and far either way round.)
        let (near, far) = (u.near.min(u.far), u.near.max(u.far));
        if ok(near) && near < 10.0 {
            camera.near = near;
            camera.far = if ok(far) && far > near && far < 1.0e6 { far } else { 0.0 };
        } else if ok(far) && far < 10.0 && !ok(near) {
            camera.near = far;
        }
        if ok(u.fov) && u.fov < 3.0 {
            camera.tan_y = (u.fov * 0.5).tan();
        }
        camera
    }

    /// The unjittered right-handed projection of reversed depth, row
    /// vectors (`v' = vM`): what the title's depth holds for a point of
    /// signed linear depth -z (finite far, or infinite).
    fn projection(&self, aspect: f32) -> [[f32; 4]; 4] {
        let ys = 1.0 / self.tan_y;
        let xs = ys / aspect;
        let (a, b) = if self.far > self.near {
            let (n, f) = (self.near, self.far);
            (n / (f - n), n * f / (f - n))
        } else {
            (0.0, self.near)
        };
        [
            [xs, 0.0, 0.0, 0.0],
            [0.0, ys, 0.0, 0.0],
            [0.0, 0.0, a, -1.0],
            [0.0, 0.0, b, 0.0],
        ]
    }
}

const IDENTITY: [[f32; 4]; 4] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

/// One resolve's light to denoise, as views in the heap the list has set.
pub(crate) struct Inputs<'a> {
    /// The title's resolved light (R32_UINT holding R9G9B9E5, unordered
    /// access) and depth (shader resource), in the bound heap.
    pub light: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The heap they are in, set again after the denoiser (it sets its own).
    pub heap: &'a ID3D12DescriptorHeap,
    /// The light's size.
    pub size: [u32; 2],
    /// The title's motion vectors as a host texture in [`HOST_READ`], with
    /// its ffx format, and the scale that makes them `PreviousUV -
    /// CurrentUV`.
    pub motion: &'a ID3D12Resource,
    pub motion_format: u32,
    pub motion_scale: [f32; 2],
    pub camera: Camera,
    /// The frame (one more each frame; another jump is a new start).
    pub frame: u64,
    pub reset: bool,
}

/// Records the denoise of a resolve's light on `list`, right after the
/// resolve (see the module's comment). Replaces the list's compute root
/// signature, pipeline and heaps. Whether anything was recorded.
pub(crate) fn denoise(device: &ID3D12Device, list: &ID3D12GraphicsCommandList, inputs: &Inputs) -> bool {
    if OFF.load(Ordering::Acquire) {
        return false;
    }
    let Some(binding) = BINDING.get() else {
        return false;
    };
    let mut session = session();
    let s = session.get_or_insert_with(Session::new);
    if !make_context(s, device, inputs.size, 0) {
        return false;
    }
    let Some((_, max, _)) = s.context.as_ref() else {
        return false;
    };
    if inputs.size[0] > max[0] || inputs.size[1] > max[1] {
        off(format!(
            "the title's light ({:?}) is larger than the context was made for ({max:?})",
            inputs.size
        ));
        return false;
    }
    if s.passes.is_none() {
        match Passes::make(device) {
            Ok(p) => s.passes = Some(p),
            Err(e) => {
                off(format!("the passes around the denoiser did not build ({e})"));
                return false;
            }
        }
    }
    if s.targets.as_ref().is_none_or(|t| t.size != inputs.size) {
        match Targets::make(device, list, inputs.size) {
            Ok(t) => {
                if let Some(old) = s.targets.replace(t) {
                    s.retired.push(old);
                }
            }
            Err(e) => {
                off(format!("no textures for the denoiser ({e})"));
                return false;
            }
        }
    }
    // The frame index: one more each frame, else (a frame without a
    // resolve, two in one frame) a new start, which the provider takes from
    // the jump.
    let index = inputs.frame as u32;
    let continues = s.last_index.is_some_and(|last| index == last.wrapping_add(1));
    s.last_index = Some(index);
    let (Some(passes), Some(t), Some((context, ..))) = (s.passes.as_ref(), s.targets.as_ref(), s.context.as_mut())
    else {
        return false;
    };
    let [width, height] = inputs.size;
    let words: [u32; 12] = [
        width,
        height,
        inputs.camera.near.to_bits(),
        inputs.camera.far.to_bits(),
        inputs.camera.tan_y.to_bits(),
        HIT_METRES.to_bits(),
        t.signal.pitch,
        t.depth.pitch,
        t.normals.pitch,
        t.output.pitch,
        0,
        0,
    ];
    let groups = [width.div_ceil(8), height.div_ceil(8)];
    let state = |s: u32| D3D12_RESOURCE_STATES(s as i32);
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let copy_src = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let copy_dst = D3D12_RESOURCE_STATE_COPY_DEST;
    let read = state(HOST_READ);
    let ours = [&t.signal, &t.depth, &t.normals];
    // SAFETY: an open list with the heap of the views set; the title's
    // program has just used both views, so their textures are in the states
    // these views need; our resources are in their resting states (see
    // `Targets`) and the run keeps them.
    unsafe {
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            ..Default::default()
        };
        list.ResourceBarrier(std::slice::from_ref(&barrier));
        // 1. The inputs, into our buffers.
        list.SetComputeRootSignature(&passes.prepare.0);
        list.SetComputeRoot32BitConstants(0, 12, words.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, inputs.depth);
        list.SetComputeRootDescriptorTable(2, inputs.light);
        list.SetComputeRootUnorderedAccessView(3, t.signal.buffer.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(4, t.depth.buffer.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(5, t.normals.buffer.GetGPUVirtualAddress());
        list.SetPipelineState(&passes.prepare.1);
        list.Dispatch(groups[0], groups[1], 1);
        // 2. The buffers into the textures the denoiser reads.
        let mut before: Vec<_> = ours
            .iter()
            .map(|i| crate::host::transition(&i.buffer, uav, copy_src))
            .collect();
        list.ResourceBarrier(&before);
        for i in ours {
            copy_into(list, &i.texture, &i.buffer, i.footprint);
        }
        before.clear();
        before.extend(ours.iter().map(|i| crate::host::transition(&i.texture, copy_dst, read)));
        before.extend(ours.iter().map(|i| crate::host::transition(&i.buffer, copy_src, uav)));
        list.ResourceBarrier(&before);
    }
    // 3. The denoiser.
    let aspect = width as f32 / height.max(1) as f32;
    let mut diffuse = DispatchIndirectDiffuse {
        header: header(DISPATCH_INDIRECT_DIFFUSE),
        signal: Signal {
            input: described(&t.signal.texture, FORMAT_RGBA16F, inputs.size, 0, STATE_READ),
            output: described(&t.output.texture, FORMAT_RGBA16F, inputs.size, 2, STATE_UAV),
            checkerboard_origin: 0,
        },
    };
    let mut dispatch = DispatchDenoiser {
        header: Header {
            kind: DISPATCH_DENOISER,
            next: &raw mut diffuse.header,
        },
        list: list.as_raw(),
        linear_depth: described(&t.depth.texture, FORMAT_R32F, inputs.size, 0, STATE_READ),
        motion: Resource {
            resource: inputs.motion.as_raw(),
            description: {
                // SAFETY: a plain query of a live texture.
                let desc = unsafe { inputs.motion.GetDesc() };
                [2, inputs.motion_format, desc.Width as u32, desc.Height, 1, 1, 0, 0]
            },
            state: STATE_READ,
        },
        normals: described(&t.normals.texture, FORMAT_RGBA16F, inputs.size, 0, STATE_READ),
        specular_albedo: Resource::NONE,
        diffuse_albedo: described(&t.albedo, FORMAT_RGBA8, inputs.size, 0, STATE_READ),
        motion_scale: [inputs.motion_scale[0], inputs.motion_scale[1], 0.0],
        jitter: [0.0, 0.0],
        camera_delta: [0.0, 0.0, 0.0],
        view: IDENTITY,
        projection: inputs.camera.projection(aspect),
        depth_bounds: [0.0, FARTHEST],
        render_size: inputs.size,
        frame_index: index,
        flags: if inputs.reset || !continues { DISPATCH_RESET } else { 0 },
    };
    // SAFETY: a dispatch chain of live objects on an open list.
    let code = unsafe { (binding.dispatch)(&mut **context, &mut dispatch.header) };
    if code != OK {
        off(format!(
            "the provider refused the denoise (code {code}, size {:?}, motion format {})",
            inputs.size, inputs.motion_format
        ));
        return true;
    }
    // 4. The denoised light back into the title's image.
    // SAFETY: as above; the denoiser left our textures in the states it was
    // told, and set heaps of its own: the title's is set again.
    unsafe {
        let out = &t.output;
        list.ResourceBarrier(&[
            crate::host::transition(&out.texture, uav, copy_src),
            crate::host::transition(&out.buffer, uav, copy_dst),
        ]);
        copy_from(list, &out.texture, &out.buffer, out.footprint);
        let mut back: Vec<_> = ours.iter().map(|i| crate::host::transition(&i.texture, read, copy_dst)).collect();
        back.push(crate::host::transition(&out.texture, copy_src, uav));
        back.push(crate::host::transition(&out.buffer, copy_dst, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE));
        list.ResourceBarrier(&back);
        list.SetDescriptorHeaps(&[Some(inputs.heap.clone())]);
        list.SetComputeRootSignature(&passes.compose.0);
        list.SetComputeRoot32BitConstants(0, 12, words.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, inputs.light);
        list.SetComputeRootShaderResourceView(2, out.buffer.GetGPUVirtualAddress());
        list.SetPipelineState(&passes.compose.1);
        list.Dispatch(groups[0], groups[1], 1);
        list.ResourceBarrier(&[
            crate::host::transition(&out.buffer, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, uav),
            D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                ..Default::default()
            },
        ]);
    }
    let done = DENOISED.fetch_add(1, Ordering::Relaxed) + 1;
    if done == 1 {
        tracing::info!(
            size = ?inputs.size,
            motion_format = inputs.motion_format,
            motion_scale = ?inputs.motion_scale,
            camera = ?inputs.camera,
            "FidelityFX Ray Regeneration: first denoise of the title's indirect light"
        );
    }
    if s.logged.elapsed().as_secs() >= 10 {
        let seconds = s.logged.elapsed().as_secs_f64();
        tracing::info!(
            frames = done - s.denoised_then,
            per_second = format_args!("{:.1}", (done - s.denoised_then) as f64 / seconds),
            "FidelityFX Ray Regeneration: indirect light denoised"
        );
        s.logged = Instant::now();
        s.denoised_then = done;
    }
    true
}

/// Copies `buffer` (laid out as `footprint`) into `texture`.
///
/// # Safety
/// An open list; the resources in the copy states.
unsafe fn copy_into(
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    buffer: &ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    // SAFETY: borrowed pointers for the call.
    unsafe {
        list.CopyTextureRegion(
            &D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            },
            0,
            0,
            0,
            &D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            },
            None,
        );
    }
}

/// Copies `texture` into `buffer` (laid out as `footprint`).
///
/// # Safety
/// As [`copy_into`].
unsafe fn copy_from(
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    buffer: &ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    // SAFETY: borrowed pointers for the call.
    unsafe {
        list.CopyTextureRegion(
            &D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            },
            0,
            0,
            0,
            &D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            },
            None,
        );
    }
}

/// R9G9B9E5 as the title's resolve writes it (and the passes read it).
pub(crate) fn pack_rgb9e5(c: [f32; 3]) -> u32 {
    let c = c.map(|v| if v.is_finite() { v.clamp(0.0, 65408.0) } else { 0.0 });
    let top = c[0].max(c[1]).max(c[2]);
    let mut e = ((top.max(1e-9).log2().floor() as i32) + 16).clamp(0, 31);
    let mut scale = 2f32.powi(24 - e);
    if top * scale >= 511.5 {
        e = (e + 1).min(31);
        scale = 2f32.powi(24 - e);
    }
    let m = c.map(|v| ((v * scale + 0.5) as u32).min(511));
    m[0] | (m[1] << 9) | (m[2] << 18) | ((e as u32) << 27)
}

pub(crate) fn unpack_rgb9e5(v: u32) -> [f32; 3] {
    let scale = 2f32.powi((v >> 27) as i32 - 24);
    [v & 511, (v >> 9) & 511, (v >> 18) & 511].map(|m| m as f32 * scale)
}

/// Throwaway check that the DLL in `dir` makes Ray Regeneration on this PC:
/// its own device, a stand-in for the title's resolved light (a gradient
/// under heavy per-frame noise, R9G9B9E5), its depth (a wall 5 m away) and
/// still motion vectors, `frames` frames through the same passes and calls
/// a run makes ([`denoise`]), and the context destroyed again. Lines to
/// print; an error if anything was refused or nothing was denoised.
/// `checked`: with the D3D12 debug layer (where it is installed) and the
/// provider's validation, which also make it slower; without them the
/// card's time is the one a run pays.
pub fn probe(dir: &Path, frames: u32, checked: bool) -> Result<Vec<String>, String> {
    probe_inner(dir, frames.max(2), checked).map_err(|e| {
        let why = WHY_OFF.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if why.is_empty() || e.contains(&why) {
            e
        } else {
            format!("{e}: {why}")
        }
    })
}

/// A small generator for the probe's noise.
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
}

fn probe_inner(dir: &Path, frames: u32, checked: bool) -> Result<Vec<String>, String> {
    use windows::Win32::Graphics::Dxgi::*;
    let error = |e: windows::core::Error| e.to_string();
    // The render size of the FSR 4K quality preset.
    let (width, height) = (2560u32, 1440u32);
    let size = [width, height];
    let near = 0.1f32;
    let wall = 5.0f32;
    let mut lines = Vec::new();
    // SAFETY: plain object creation; everything is released at the end.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(error)?;
        let adapter: IDXGIAdapter1 = factory
            .EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            .map_err(error)?;
        let name = adapter
            .GetDesc1()
            .map(|d| String::from_utf16_lossy(&d.Description))
            .unwrap_or_default();
        lines.push(format!("adapter        {}", name.trim_end_matches('\0')));
        let mut debug: Option<ID3D12Debug> = None;
        let layer = checked
            && D3D12GetDebugInterface(&mut debug).is_ok()
            && debug.inspect(|d| d.EnableDebugLayer()).is_some();
        lines.push(format!(
            "debug layer    {}",
            if layer {
                "on"
            } else if checked {
                "not installed"
            } else {
                "off (--unchecked)"
            }
        ));
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&adapter, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0, &mut device)
            .map_err(error)?;
        let device = device.ok_or("no device")?;
        let binding = load(dir, &device)?;
        lines.push(format!("offered        {}", binding.offered.join(", ")));
        BINDING.set(binding).map_err(|_| "loaded twice")?;
        let binding = BINDING.get().ok_or("unloaded")?;
        // The context, with the provider's own checks on.
        let made = Instant::now();
        {
            let mut session = session();
            let s = session.get_or_insert_with(Session::new);
            if !make_context(s, &device, size, if checked { ENABLE_VALIDATION } else { 0 }) {
                return Err(WHY_OFF.lock().unwrap_or_else(|e| e.into_inner()).clone());
            }
            let (_, _, version) = s.context.as_ref().ok_or("no context")?;
            lines.push(format!(
                "context        {} (API {}.{}.{}, validation {}), made in {} ms",
                binding.offered.first().map_or("?", String::as_str),
                *version >> 22,
                (*version >> 12) & 0x3ff,
                *version & 0xfff,
                if checked { "on" } else { "off" },
                made.elapsed().as_millis()
            ));
        }
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
            .map_err(error)?;
        let allocator: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(error)?;
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
            .map_err(error)?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(error)?;
        let mut fenced = 0u64;
        let mut run = |list: &ID3D12GraphicsCommandList| -> Result<(), String> {
            list.Close().map_err(error)?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(error)?)]);
            fenced += 1;
            queue.Signal(&fence, fenced).map_err(error)?;
            while fence.GetCompletedValue() < fenced {
                std::thread::yield_now();
            }
            if device.GetDeviceRemovedReason().is_err() {
                return Err(format!("the device was removed ({:?})", device.GetDeviceRemovedReason()));
            }
            allocator.Reset().map_err(error)?;
            list.Reset(&allocator, None).map_err(error)?;
            Ok(())
        };
        // The title's stand-ins: light (unordered access), depth and motion
        // vectors (read), each filled from an upload buffer.
        let light = committed(
            &device,
            &texture_desc(size, DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )
        .map_err(error)?;
        let depth = committed(
            &device,
            &texture_desc(size, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE),
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )
        .map_err(error)?;
        let motion = committed(
            &device,
            &texture_desc(size, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE),
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )
        .map_err(error)?;
        let pitch = (width * 4).next_multiple_of(256);
        let bytes = u64::from(pitch * height);
        let upload = |fill: &dyn Fn(u32, u32) -> u32| -> Result<ID3D12Resource, String> {
            let b = committed(
                &device,
                &buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE),
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            )
            .map_err(error)?;
            let mut mapped = null_mut();
            b.Map(0, None, Some(&mut mapped)).map_err(error)?;
            for y in 0..height {
                let row = mapped.cast::<u8>().add((y * pitch) as usize).cast::<u32>();
                for x in 0..width {
                    row.add(x as usize).write(fill(x, y));
                }
            }
            b.Unmap(0, None);
            Ok(b)
        };
        let footprint = |format| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: format,
                Width: width,
                Height: height,
                Depth: 1,
                RowPitch: pitch,
            },
        };
        let depth_bytes = upload(&|_, _| (near / wall).to_bits())?;
        let motion_bytes = upload(&|_, _| 0)?;
        copy_into(&list, &depth, &depth_bytes, footprint(DXGI_FORMAT_R32_FLOAT));
        copy_into(&list, &motion, &motion_bytes, footprint(DXGI_FORMAT_R16G16_FLOAT));
        list.ResourceBarrier(&[
            crate::host::transition(&depth, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            crate::host::transition(&motion, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATES(HOST_READ as i32)),
        ]);
        run(&list)?;
        // The views, as the title's heap would hold them.
        let heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 2,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            })
            .map_err(error)?;
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        let (cpu, gpu) = (heap.GetCPUDescriptorHandleForHeapStart(), heap.GetGPUDescriptorHandleForHeapStart());
        device.CreateShaderResourceView(
            &depth,
            Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_FLOAT,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            }),
            cpu,
        );
        device.CreateUnorderedAccessView(
            &light,
            None,
            Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_UINT,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                ..Default::default()
            }),
            D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: cpu.ptr + step as usize,
            },
        );
        let views = (gpu, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + u64::from(step) });
        // What comes back of the last frame.
        let readback = committed(
            &device,
            &buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE),
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )
        .map_err(error)?;
        let base = |x: u32, y: u32| {
            let t = x as f32 / width as f32;
            [0.2 + 0.6 * t, 0.25 + 0.5 * t, 0.3 + 0.3 * (y as f32 / height as f32)]
        };
        let mut noise = Noise(0x9e37_79b9_7f4a_7c15);
        let mut in_error = 0.0f64;
        // The card's time for the denoise and the passes around it.
        let timestamps: ID3D12QueryHeap = {
            let mut out: Option<ID3D12QueryHeap> = None;
            device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC {
                        Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                        Count: 2,
                        NodeMask: 0,
                    },
                    &mut out,
                )
                .map_err(error)?;
            out.ok_or("no query heap")?
        };
        let times = committed(
            &device,
            &buffer_desc(16, D3D12_RESOURCE_FLAG_NONE),
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )
        .map_err(error)?;
        let frequency = queue.GetTimestampFrequency().map_err(error)? as f64;
        let mut card_ms = Vec::new();
        let mut denoised = 0;
        for frame in 1..=u64::from(frames) {
            // A noisy frame: each pixel's light times a factor in [0, 2).
            let mut factors = vec![0f32; (width * height) as usize];
            for f in factors.iter_mut() {
                *f = 2.0 * noise.next();
            }
            let noisy = upload(&|x, y| pack_rgb9e5(base(x, y).map(|v| v * factors[(y * width + x) as usize])))?;
            if frame == u64::from(frames) {
                in_error = error_of(&|x, y| {
                    let v = pack_rgb9e5(base(x, y).map(|v| v * factors[(y * width + x) as usize]));
                    unpack_rgb9e5(v)
                }, &base, width, height);
            }
            if frame > 1 {
                list.ResourceBarrier(&[crate::host::transition(
                    &light,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
            }
            copy_into(&list, &light, &noisy, footprint(DXGI_FORMAT_R32_UINT));
            list.ResourceBarrier(&[crate::host::transition(
                &light,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            let inputs = Inputs {
                light: views.1,
                depth: views.0,
                heap: &heap,
                size,
                motion: &motion,
                motion_format: FORMAT_RG16F,
                motion_scale: [1.0 / width as f32, 1.0 / height as f32],
                camera: Camera {
                    near,
                    far: 0.0,
                    tan_y: 0.45,
                },
                frame,
                reset: frame == 1,
            };
            list.EndQuery(&timestamps, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            if denoise(&device, &list, &inputs) {
                denoised += 1;
            }
            list.EndQuery(&timestamps, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            list.ResolveQueryData(&timestamps, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &times, 0);
            if frame == u64::from(frames) {
                list.ResourceBarrier(&[crate::host::transition(
                    &light,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                copy_from(&list, &light, &readback, footprint(DXGI_FORMAT_R32_UINT));
                list.ResourceBarrier(&[crate::host::transition(
                    &light,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            run(&list)?;
            let mut mapped = null_mut();
            times.Map(0, None, Some(&mut mapped)).map_err(error)?;
            let [a, b] = mapped.cast::<[u64; 2]>().read();
            times.Unmap(0, None);
            if frame > 1 {
                card_ms.push(b.saturating_sub(a) as f64 * 1000.0 / frequency);
            }
            if OFF.load(Ordering::Acquire) {
                break;
            }
        }
        card_ms.sort_by(f64::total_cmp);
        let median = card_ms.get(card_ms.len() / 2).copied().unwrap_or(0.0);
        let most = card_ms.last().copied().unwrap_or(0.0);
        lines.push(format!(
            "denoised       {denoised} of {frames} frames at {width}x{height}: {median:.2} ms of the card's time a frame (median; at most {most:.2}), passes and copies included"
        ));
        // How far the last frame is from the light without noise.
        let mut mapped = null_mut();
        readback.Map(0, None, Some(&mut mapped)).map_err(error)?;
        let out = |x: u32, y: u32| {
            let row = mapped.cast::<u8>().add((y * pitch) as usize).cast::<u32>();
            unpack_rgb9e5(row.add(x as usize).read())
        };
        let out_error = error_of(&out, &base, width, height);
        let finite = (0..height).all(|y| (0..width).all(|x| out(x, y).iter().all(|v| v.is_finite())));
        readback.Unmap(0, None);
        lines.push(format!(
            "noise          {:.3} in, {:.3} out (relative RMS error of the last frame against the light without noise)",
            in_error, out_error
        ));
        let failed = OFF
            .load(Ordering::Acquire)
            .then(|| WHY_OFF.lock().unwrap_or_else(|e| e.into_inner()).clone());
        // Destroyed again.
        if let Some((context, ..)) = session().take().and_then(|mut s| s.context.take()) {
            let code = (binding.destroy)(context, null());
            lines.push(format!("destroyed      denoiser context: code {code}"));
            if code != OK {
                return Err(format!("the denoiser context was not destroyed (code {code})"));
            }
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
                    (m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0)
                        .then(|| CStr::from_ptr(m.pDescription.cast()).to_string_lossy().into_owned())
                })
                .collect();
            lines.push(format!("debug layer    {} errors", errors.len()));
            lines.extend(errors.iter().take(8).map(|e| format!("  {e}")));
            if !errors.is_empty() {
                return Err(format!("the debug layer reported errors ({})", lines.join("; ")));
            }
        }
        if let Some(why) = failed {
            return Err(why);
        }
        if denoised < frames {
            return Err(format!("only {denoised} of {frames} frames were denoised ({})", lines.join("; ")));
        }
        if !finite {
            return Err(format!("the denoised light is not finite everywhere ({})", lines.join("; ")));
        }
        // (NaN counts as no less noisy.)
        if out_error.is_nan() || out_error >= in_error * 0.5 {
            return Err(format!("the light came back no less noisy ({})", lines.join("; ")));
        }
    }
    Ok(lines)
}

/// The relative RMS error of `got` against `want` over the picture, a
/// border of 8 texels left out.
fn error_of(got: &dyn Fn(u32, u32) -> [f32; 3], want: &dyn Fn(u32, u32) -> [f32; 3], width: u32, height: u32) -> f64 {
    let mut sum = 0.0f64;
    let mut n = 0u64;
    for y in 8..height - 8 {
        for x in 8..width - 8 {
            let (g, w) = (got(x, y), want(x, y));
            let luma = |c: [f32; 3]| f64::from(0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]);
            let e = (luma(g) - luma(w)) / luma(w).max(1e-6);
            sum += e * e;
            n += 1;
        }
    }
    (sum / n.max(1) as f64).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb9e5_round_trips_as_the_passes_pack_it() {
        for c in [[0.0, 0.0, 0.0], [0.25, 0.5, 1.0], [3.0, 0.01, 120.0], [1.0e-3, 2.0e-3, 4.0e-3]] {
            let back = unpack_rgb9e5(pack_rgb9e5(c));
            let top = c.iter().copied().fold(0.0f32, f32::max);
            for (a, b) in c.iter().zip(back) {
                assert!((a - b).abs() <= top / 256.0 + 1e-9, "{c:?} came back as {back:?}");
            }
        }
        assert_eq!(unpack_rgb9e5(pack_rgb9e5([f32::NAN, f32::INFINITY, -1.0])), [0.0; 3]);
    }

    #[test]
    fn the_projection_gives_the_titles_reversed_depth() {
        let camera = Camera { near: 0.1, far: 0.0, tan_y: 0.45 };
        let m = camera.projection(16.0 / 9.0);
        // A point 5 m ahead, right-handed: z = -5.
        let v = [0.0f32, 0.0, -5.0, 1.0];
        let clip: Vec<f32> = (0..4).map(|j| (0..4).map(|i| v[i] * m[i][j]).sum()).collect();
        assert!((clip[2] / clip[3] - 0.1 / 5.0).abs() < 1e-6);
        // A finite far plane: depth 1 at the near plane, 0 at the far.
        let camera = Camera { near: 0.1, far: 1000.0, tan_y: 0.45 };
        let m = camera.projection(1.0);
        for (z, d) in [(0.1f32, 1.0f32), (1000.0, 0.0)] {
            let v = [0.0f32, 0.0, -z, 1.0];
            let clip: Vec<f32> = (0..4).map(|j| (0..4).map(|i| v[i] * m[i][j]).sum()).collect();
            assert!((clip[2] / clip[3] - d).abs() < 1e-4, "{z}: {}", clip[2] / clip[3]);
        }
    }

    #[test]
    fn the_upscalers_camera_is_taken_where_it_makes_sense() {
        let mut u = Upscaled {
            motion: 1,
            motion_scale: [1.0; 2],
            render_size: [2560, 1440],
            near: 0.15,
            far: f32::INFINITY,
            fov: 1.0,
            reset: false,
        };
        let c = Camera::of(Some(&u));
        assert_eq!((c.near, c.far), (0.15, 0.0));
        assert!((c.tan_y - 0.5f32.tan()).abs() < 1e-6);
        // Reversed: the title may give them the other way round.
        (u.near, u.far) = (2000.0, 0.2);
        let c = Camera::of(Some(&u));
        assert_eq!((c.near, c.far), (0.2, 2000.0));
        u.fov = f32::NAN;
        u.near = f32::NAN;
        let c = Camera::of(Some(&u));
        assert_eq!(c.tan_y, 0.45);
        assert_eq!(Camera::of(None).near, 0.1);
    }

    #[test]
    fn motion_vector_formats_have_ffx_formats() {
        assert_eq!(motion_format(DXGI_FORMAT_R16G16_FLOAT), Some(FORMAT_RG16F));
        assert_eq!(motion_format(DXGI_FORMAT_R32G32_FLOAT), Some(FORMAT_RG32F));
        assert_eq!(motion_format(DXGI_FORMAT_R8G8_UNORM), None);
    }

    /// Without the PC build, nothing is made and nothing is off by mistake.
    #[test]
    fn without_the_dll_ray_regeneration_is_not_wanted() {
        let dir = tempfile::tempdir().unwrap();
        assert!(dll_path(dir.path()).unwrap_err().contains(DLL));
        assert!(BINDING.get().is_none());
        assert!(!wanted());
    }

    /// The passes compile with the system's compiler and the host takes them.
    #[test]
    fn the_passes_build() {
        let Some(host) = crate::host::host() else {
            return;
        };
        Passes::make(&host.device).expect("the passes");
    }
}
