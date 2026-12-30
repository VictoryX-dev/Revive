//! AMD FSR frame generation (`4.0.2` ML on RDNA 4 / `3.1.x` elsewhere), plus
//! the unified swap-chain proxy wrapper [`Proxy`] hosting either AMD's
//! FidelityFX DX12 proxy swap chain (`REVIVE_FSR_PROXY=1`) or Intel's XeSS
//! Frame Generation proxy swap chain ([`crate::xefg::Presentation`]).
//!
//! Upgrades over baseline:
//! - Full FidelityFX SDK 2.0 `ffx_framegeneration.h` flags: `ASYNC_WORKLOAD_SUPPORT`
//!   (async compute queue overlap on AMD proxy path via `REVIVE_FSR_PROXY_ASYNC`,
//!   default on when proxy is enabled) and `DEPTH_INFINITE`.
//! - Accurate HDR transfer function + luminance metadata for both scRGB
//!   (`R16G16B16A16_FLOAT`) and HDR10 PQ (`R10G10B10A2_UNORM` when `hdr::hdr_active()`),
//!   matching AMD's `ffx_opticalflow_prepare_luma.h`.
//! - Rotating HUD-less support on the AMD proxy path (`VGLALALA/vodka-rdna` `20b03d55`)
//!   and `ffx::device_removed()` safety guards (`skuza-oss/vodka`, GPL-3.0-or-later).
//! - Semver-aware version matching shared with [`crate::fsr`] (`larpcity/larp#5254`).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::{ID3D12CommandQueue, ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::Win32::Graphics::Dxgi::{DXGI_SWAP_CHAIN_DESC1, IDXGIFactory2, IDXGISwapChain3, IDXGISwapChain4};
use windows::core::Interface;

use crate::ffx::{self, Header, OK, Resource};

pub(crate) mod earlier;

/// `REVIVE_FSR_FG_PLAIN_PICTURE`, on by default: AMD's generator is given
/// the title's picture in a texture no shader may write, like one of a swap
/// chain. Its library (3.1.6) makes another, worse frame of the same picture
/// where shaders may (`D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS`): what comes
/// out from behind a moving thing is smeared. Ported from Xiaohu
/// (GPL-3.0-or-later); the finding is Mandy's (CREDITS.md). `0`/`off`: as before,
/// to compare; to go once it was seen on every FSR version the launcher offers.
pub(crate) fn plain_picture() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| plain_picture_of(std::env::var("REVIVE_FSR_FG_PLAIN_PICTURE").ok().as_deref()))
}

fn plain_picture_of(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// `FfxApiCreateContextFramegenerationFlags` (`ffx_framegeneration.h`).
pub(crate) const ASYNC_WORKLOAD_SUPPORT: u32 = 1 << 0;
const MOTION_VECTORS_AT_OUTPUT: u32 = 1 << 1;
const MOTION_VECTORS_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const DEPTH_INFINITE: u32 = 1 << 4;
const HIGH_DYNAMIC_RANGE: u32 = 1 << 5;

/// `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`.
const NO_SWAP_CHAIN: u32 = 1 << 3;

/// `FFX_API_*_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_*_DX12` (`ffx_api_framegeneration_dx12.h`).
const REGISTER_UI_RESOURCE: u64 = 0x0003_0002;
const CREATE_SWAP_CHAIN: u64 = 0x0003_0006;
const WAIT_FOR_PRESENTS: u64 = 0x0003_0007;
const SWAP_CHAIN_VERSION: u64 = 0x0003_000B;

/// `FfxApiUiCompositionFlags`: premultiplied alpha (`planes.rs` uses `ONE`, `INV_SRC_ALPHA`)
/// and synchronous internal copy inside `Present()` so our UI surface stays safe to reuse.
const UI_PREMUL_ALPHA: u32 = 1 << 0;
const UI_DOUBLE_BUFFER: u32 = 1 << 1;

/// `FFX_FRAMEGENERATION_SWAPCHAIN_DX12_VERSION` (4.0.0).
const SWAP_CHAIN_HEADERS_VERSION: u32 = 4 << 22;

/// `ffxConfigureDescFrameGenerationSwapChainRegisterUiResourceDX12`.
#[repr(C)]
struct RegisterUiDesc {
    header: Header,
    ui_resource: Resource,
    flags: u32,
}

/// `ffxCreateContextDescFrameGenerationSwapChainForHwndDX12`.
#[repr(C)]
struct SwapChainDesc {
    header: Header,
    output: *mut *mut c_void,
    hwnd: HWND,
    desc: *const DXGI_SWAP_CHAIN_DESC1,
    fullscreen_desc: *const c_void,
    factory: *mut c_void,
    queue: *mut c_void,
}

/// `FFX_FRAMEGENERATION_VERSION`: 4.0.2.
const HEADERS_VERSION: u32 = (4 << 22) | 2;

/// `FfxApiBackbufferTransferFunction`.
const TRANSFER_SRGB: u32 = 0;
const TRANSFER_PQ: u32 = 1;
const TRANSFER_SCRGB: u32 = 2;

/// `ffxCreateContextDescFrameGeneration`.
#[repr(C)]
struct CreateDesc {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    format: u32,
}

/// `ffxCreateContextDescFrameGenerationVersion`.
#[repr(C)]
struct CreateVersion {
    header: Header,
    version: u32,
}

/// `ffxOverrideVersion`.
#[repr(C)]
struct OverrideVersion {
    header: Header,
    id: u64,
}

/// Parses a dotted FidelityFX provider version (`"4.1.2"`) into a sortable
/// numeric tuple (`larpcity/larp#5254`, GPL-3.0-or-later).
pub(crate) fn parse_version_tuple(name: &str) -> (u32, u32, u32) {
    let mut parts = name.trim().split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

/// Whether a context of `library` runs AMD's learned generator (4.x, the RX
/// 9000's), by the version its runtime names (`"4.0.2"`; any words ahead of it
/// left out), not the analytical one (3.1). A version not named counts as the
/// learned one: [`earlier`] given to the 3.1 generator alone leaves it be.
fn learned_of(library: ffx::Library, provider: &str) -> bool {
    let major = provider
        .find(|c: char| c.is_ascii_digit())
        .map(|at| parse_version_tuple(&provider[at..]).0)
        .filter(|&major| major > 0);
    matches!(library, ffx::Library::Amd) && major.is_none_or(|major| major >= 4)
}

/// Whether `name` (`"4.1.2"`) matches a user version prefix (`"4"`, `"4.1"`, `"4.1.2"`).
pub(crate) fn version_matches(requested: &str, name: &str) -> bool {
    let req = requested.trim();
    let cand = name.trim();
    cand == req || cand.starts_with(&format!("{req}."))
}

/// The version id `REVIVE_FSR_FG_VERSION` asks for (highest matching semver),
/// if it names one the card offers.
fn pinned_version(library: ffx::Library) -> Option<(u64, String)> {
    static PINNED: std::sync::OnceLock<Option<(u64, String)>> = std::sync::OnceLock::new();
    PINNED
        .get_or_init(|| {
            let asked = std::env::var("REVIVE_FSR_FG_VERSION").ok()?.trim().to_owned();
            if asked.is_empty() || asked.eq_ignore_ascii_case("default") {
                return None;
            }
            let offered = ffx::versions(library, ffx::CREATE_FRAMEGENERATION);
            let found = offered
                .iter()
                .filter(|(_, name)| version_matches(&asked, name))
                .max_by(|(id_a, name_a), (id_b, name_b)| {
                    parse_version_tuple(name_a)
                        .cmp(&parse_version_tuple(name_b))
                        .then_with(|| id_a.cmp(id_b))
                })
                .cloned();
            match &found {
                Some((_, name)) => {
                    tracing::info!(asked, version = %name, "FSR frame generation: version pinned by REVIVE_FSR_FG_VERSION");
                }
                None => tracing::warn!(
                    asked,
                    offered = ?offered.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(),
                    "FSR frame generation: REVIVE_FSR_FG_VERSION names no version the card offers; the newest is taken"
                ),
            }
            found
        })
        .clone()
}

/// `ffxConfigureDescFrameGeneration`.
#[repr(C)]
struct Configure {
    header: Header,
    swap_chain: *mut c_void,
    present_callback: *const c_void,
    present_callback_context: *mut c_void,
    generation_callback: *const c_void,
    generation_callback_context: *mut c_void,
    enabled: bool,
    allow_async: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    frame: u64,
}

/// `ffxDispatchDescFrameGenerationPrepareV2`.
#[repr(C)]
struct Prepare {
    header: Header,
    frame: u64,
    flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    frame_ms: f32,
    reset: bool,
    near: f32,
    far: f32,
    fov: f32,
    meters: f32,
    depth: Resource,
    vectors: Resource,
    position: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    forward: [f32; 3],
}

/// `ffxDispatchDescFrameGeneration`.
#[repr(C)]
struct Generate {
    header: Header,
    list: *mut c_void,
    picture: Resource,
    outputs: [Resource; 4],
    count: u32,
    reset: bool,
    transfer: u32,
    luminance: [f32; 2],
    rect: [i32; 4],
    frame: u64,
}

/// `FfxApiEffectMemoryUsage` and `ffxQueryDescFrameGenerationGetGPUMemoryUsage`.
#[repr(C)]
#[derive(Default)]
struct MemoryUsage {
    total: u64,
    aliasable: u64,
}

#[repr(C)]
struct MemoryQuery {
    header: Header,
    usage: *mut MemoryUsage,
}

// The headers' layouts on x64.
const _: () = {
    assert!(std::mem::size_of::<Resource>() == 48);
    assert!(std::mem::size_of::<CreateDesc>() == 40);
    assert!(std::mem::size_of::<Configure>() == 144);
    assert!(std::mem::size_of::<Prepare>() == 232);
    assert!(std::mem::size_of::<Generate>() == 312);
    assert!(std::mem::size_of::<SwapChainDesc>() == 64);
    assert!(std::mem::size_of::<RegisterUiDesc>() == 72);
    assert!(std::mem::size_of::<CreateVersion>() == 24);
    assert!(std::mem::size_of::<ffx::OverrideVersion>() == 24);
};

/// Resolves `(is_hdr, transfer_function, [min_nits, max_nits])` per official
/// AMD `ffx_opticalflow_prepare_luma.h` and `ffx_framegeneration.h`.
pub(crate) fn transfer_and_luminance(
    picture: DXGI_FORMAT,
    hdr_pq_active: bool,
    display_info: Option<[f32; 3]>,
) -> (bool, u32, [f32; 2]) {
    if picture == DXGI_FORMAT_R16G16B16A16_FLOAT {
        // scRGB: `ffxscRGBToLinear` normalizes `(value - min/80) / ((max - min)/80)`.
        // Use host display HDR range when HDR is enabled so highlights >80 nits
        // are not clipped; keep `[0.0, 80.0]` for SDR linear FP16 windows.
        let lum = match display_info {
            Some([min, max, _]) if max > 80.0 && max.is_finite() => [min.clamp(0.0, max - 1.0), max],
            _ => [0.0, 80.0],
        };
        (true, TRANSFER_SCRGB, lum)
    } else if picture == DXGI_FORMAT_R10G10B10A2_UNORM && hdr_pq_active {
        let lum = match display_info {
            Some([min, max, _]) if max > 80.0 && max.is_finite() => [min.clamp(0.0, max - 1.0), max],
            _ => [0.0, 1000.0],
        };
        (true, TRANSFER_PQ, lum)
    } else {
        (false, TRANSFER_SRGB, [0.0, 0.0])
    }
}

/// The context's creation flags for these inputs and pictures; a context
/// is made again when they change.
pub(crate) fn flags(
    depth_inverted: bool,
    depth_infinite: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    picture: DXGI_FORMAT,
    async_workload: bool,
) -> u32 {
    let (is_hdr, _, _) = transfer_and_luminance(picture, crate::hdr::hdr_active(), crate::hdr::display_info());
    let mut flags = 0;
    for (on, flag) in [
        (async_workload, ASYNC_WORKLOAD_SUPPORT),
        (depth_inverted, DEPTH_INVERTED),
        (depth_infinite, DEPTH_INFINITE),
        (vectors_jittered, MOTION_VECTORS_JITTERED),
        (vectors_at_output, MOTION_VECTORS_AT_OUTPUT),
        (is_hdr, HIGH_DYNAMIC_RANGE),
    ] {
        if on {
            flags |= flag;
        }
    }
    flags
}

/// Whether `REVIVE_FSR_PROXY_ASYNC` enables async compute overlap inside AMD's
/// proxy swap chain (default ON when `REVIVE_FSR_PROXY=1`; set `0`/`off` to force sync).
pub(crate) fn proxy_async_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("REVIVE_FSR_PROXY_ASYNC")
            .ok()
            .is_none_or(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// A frame generation context of the runtime's.
pub(crate) struct Context {
    /// The runtime that made it.
    library: ffx::Library,
    handle: ffx::Context,
    /// The number of the next frame given to it.
    next: AtomicU64,
    /// The version the runtime runs for it, as it names it.
    pub(crate) provider: String,
    /// The card memory it took, in bytes (0: not said).
    pub(crate) memory: u64,
    /// AMD's learned generator (4.x), not the analytical one (3.1).
    learned: bool,
    /// The frame's depth and motion made anew for AMD's generator ([`earlier`]).
    earlier: earlier::Earlier,
}

// SAFETY: the runtime's handle, used under [`crate::dlssfg`]'s lock.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

impl Drop for Context {
    fn drop(&mut self) {
        if ffx::device_removed() {
            return;
        }
        let Some(api) = ffx::api(self.library) else { return };
        // SAFETY: a context the runtime made.
        let result = unsafe { (api.destroy)(&mut self.handle, std::ptr::null()) };
        if result != OK {
            tracing::warn!(result, generator = self.library.name(), "frame generation: the context could not be destroyed");
        }
    }
}

/// What one generation is given.
pub(crate) struct Frame<'a> {
    /// The swap chain the pictures are shown on.
    pub swap_chain: *mut c_void,
    /// Our copies of the frame's depth and motion vectors, in the state of
    /// a shader's read outside the pixel stage.
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    /// The title's picture, in the same state; and the generated one's
    /// texture, in the state of unordered access (unused on the proxy path).
    pub picture: &'a ID3D12Resource,
    pub output: Option<&'a ID3D12Resource>,
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    pub render: [u32; 2],
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub planes: [f32; 2],
    pub fov: f32,
    pub meters: f32,
    pub frame_ms: f32,
    pub reset: bool,
    pub position: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    /// From this camera's clip space to that of the frame before (rows to the
    /// left); none after a reset. And whether the motion vectors are as large
    /// as the picture. For [`earlier`].
    pub to_earlier: Option<[[f32; 4]; 4]>,
    pub vectors_at_output: bool,
    /// The colour without the interface (`crate::hudless`), or a rotating
    /// copy on the proxy path (`PROXY_HUDLESS_RING`).
    pub hudless: Option<&'a ID3D12Resource>,
}

impl Context {
    /// The runtime that made it.
    pub(crate) fn library(&self) -> ffx::Library {
        self.library
    }

    /// A context for pictures of `size` and `format`, from inputs of
    /// `render` at most, with creation `flags` ([`flags`]).
    pub(crate) fn make(
        library: ffx::Library,
        size: [u32; 2],
        format: DXGI_FORMAT,
        render: [u32; 2],
        flags: u32,
    ) -> Result<Context, String> {
        if ffx::device_removed() {
            return Err("the host D3D12 device was removed".to_owned());
        }
        let api = ffx::api(library).ok_or("no FidelityFX runtime")?;
        let create = |pin: Option<u64>| -> Result<(u32, ffx::Context), String> {
            let mut backend = ffx::backend().ok_or("no host device")?;
            let mut over = OverrideVersion {
                header: Header { kind: ffx::OVERRIDE_VERSION, next: &mut backend.header },
                id: pin.unwrap_or(0),
            };
            let after: *mut Header = if pin.is_some() { &mut over.header } else { &mut backend.header };
            let mut version = CreateVersion {
                header: Header { kind: ffx::CREATE_FRAMEGENERATION_VERSION, next: after },
                version: HEADERS_VERSION,
            };
            let mut desc = CreateDesc {
                header: Header { kind: ffx::CREATE_FRAMEGENERATION, next: &mut version.header },
                flags,
                display: size,
                max_render: render,
                format: ffx::surface_format(format),
            };
            let mut handle: ffx::Context = std::ptr::null_mut();
            // SAFETY: a chain of descriptions that live until the call returns;
            // no allocation callbacks.
            let result = unsafe { (api.create)(&mut handle, &mut desc.header, std::ptr::null()) };
            Ok((result, handle))
        };
        let pinned = if matches!(library, ffx::Library::Amd) { pinned_version(library) } else { None };
        let (mut result, mut handle) = create(pinned.as_ref().map(|(id, _)| *id))?;
        if pinned.is_some() && (result != OK || handle.is_null()) {
            if !handle.is_null() {
                // SAFETY: non-null partial handle returned on a failed create.
                unsafe { (api.destroy)(&mut handle, std::ptr::null()) };
            }
            tracing::warn!(result, "FSR frame generation: the pinned version was refused; made with the newest instead");
            (result, handle) = create(None)?;
        }
        if result != OK || handle.is_null() {
            if !handle.is_null() {
                // SAFETY: non-null partial handle returned on a failed create.
                unsafe { (api.destroy)(&mut handle, std::ptr::null()) };
            }
            return Err(format!("the context could not be made (FidelityFX {result})"));
        }
        let provider = ffx::provider(library, &mut handle).unwrap_or_else(|| match library {
            ffx::Library::Amd => "?".to_owned(),
            ffx::Library::Ditto => "DittoSR".to_owned(),
        });
        let mut usage = MemoryUsage::default();
        let mut query = MemoryQuery { header: Header::new(ffx::QUERY_FRAMEGENERATION_GPU_MEMORY_USAGE), usage: &mut usage };
        // SAFETY: a context the runtime made; it writes the usage.
        let memory = if unsafe { (api.query)(&mut handle, &mut query.header) } == OK { usage.total } else { 0 };
        let learned = learned_of(library, &provider);
        Ok(Context { library, handle, next: AtomicU64::new(0), provider, memory, learned, earlier: earlier::Earlier::new() })
    }

    /// `depth_vectors`: the depth and motion given (`f`'s, or [`earlier`]'s).
    fn prepare(
        &self,
        list: &ID3D12GraphicsCommandList,
        f: &Frame,
        depth_vectors: [&ID3D12Resource; 2],
        proxy: bool,
        allow_async: bool,
    ) -> Result<u64, String> {
        if ffx::device_removed() {
            return Err("the host D3D12 device was removed".to_owned());
        }
        let api = ffx::api(self.library).ok_or("no FidelityFX runtime")?;
        let frame = self.next.fetch_add(1, Relaxed);
        let rect = [0, 0, f.size[0] as i32, f.size[1] as i32];
        let mut handle = self.handle;
        let flags = if proxy { 0 } else { NO_SWAP_CHAIN };
        let hudless = f.hudless.map_or(Resource::NONE, |t| ffx::resource(t, ffx::STATE_COMPUTE_READ));
        let configure = Configure {
            header: Header::new(ffx::CONFIGURE_FRAMEGENERATION),
            swap_chain: f.swap_chain,
            present_callback: std::ptr::null(),
            present_callback_context: std::ptr::null_mut(),
            generation_callback: if proxy { proxy_generate as *const c_void } else { std::ptr::null() },
            generation_callback_context: if proxy { self.handle } else { std::ptr::null_mut() },
            enabled: true,
            allow_async: proxy && allow_async,
            hudless,
            flags,
            only_generated: false,
            rect,
            frame,
        };
        // SAFETY: a context the runtime made and a description that lives until the call returns.
        let result = unsafe { (api.configure)(&mut handle, &configure.header) };
        if result != OK {
            return Err(format!("configuring returned FidelityFX {result}"));
        }
        let frame_ms = if f.frame_ms.is_finite() { f.frame_ms.clamp(0.1, 250.0) } else { 16.667 };
        let meters = prepare_meters(f.meters);
        let prepare = Prepare {
            header: Header::new(match self.library {
                ffx::Library::Amd => ffx::DISPATCH_FRAMEGENERATION_PREPARE_V2,
                ffx::Library::Ditto => ffx::DISPATCH_FRAMEGENERATION_PREPARE,
            }),
            frame,
            flags,
            list: list.as_raw(),
            render: f.render,
            jitter: f.jitter,
            vectors_scale: f.vectors_scale.map(|v| if v == 0.0 || !v.is_finite() { 1.0 } else { v }),
            frame_ms,
            reset: f.reset,
            near: f.planes[0],
            far: f.planes[1],
            fov: f.fov,
            meters,
            depth: ffx::resource(depth_vectors[0], ffx::STATE_COMPUTE_READ),
            vectors: ffx::resource(depth_vectors[1], ffx::STATE_COMPUTE_READ),
            position: f.position,
            up: f.up,
            right: f.right,
            forward: f.forward,
        };
        // SAFETY: as above; an open list of ours and live textures.
        let result = unsafe { (api.dispatch)(&mut handle, &prepare.header) };
        if result != OK {
            return Err(format!("the preparation returned FidelityFX {result}"));
        }
        Ok(frame)
    }

    /// Records the generation of the frame before `f`'s picture on `list`;
    /// Err: the call that failed and its code.
    pub(crate) fn generate(&self, list: &ID3D12GraphicsCommandList, f: &Frame) -> Result<(), String> {
        let output = f.output.ok_or("no output texture for manual frame generation")?;
        // Recorded ahead of the preparation that reads what it writes.
        let made_anew = match self.library {
            ffx::Library::Amd => self.earlier.given(list, f, f.hudless, self.learned),
            ffx::Library::Ditto => None,
        };
        let depth_vectors = made_anew.as_ref().map_or([f.depth, f.vectors], |[depth, vectors]| [depth, vectors]);
        let frame = self.prepare(list, f, depth_vectors, false, false)?;
        let api = ffx::api(self.library).ok_or("no FidelityFX runtime")?;
        let rect = [0, 0, f.size[0] as i32, f.size[1] as i32];
        let mut handle = self.handle;
        let mut outputs = [Resource::NONE; 4];
        outputs[0] = ffx::resource(output, ffx::STATE_UNORDERED_ACCESS);
        let (_, transfer, luminance) =
            transfer_and_luminance(f.format, crate::hdr::hdr_active(), crate::hdr::display_info());
        let generate = Generate {
            header: Header::new(ffx::DISPATCH_FRAMEGENERATION),
            list: list.as_raw(),
            picture: ffx::resource(f.picture, ffx::STATE_COMPUTE_READ),
            outputs,
            count: 1,
            reset: f.reset,
            transfer,
            luminance,
            rect,
            frame,
        };
        // SAFETY: as above.
        let result = unsafe { (api.dispatch)(&mut handle, &generate.header) };
        if result != OK {
            return Err(format!("the generation returned FidelityFX {result}"));
        }
        Ok(())
    }
}

/// Frames generated and failed inside AMD's FidelityFX swap-chain callback.
static PROXY_GENERATED: AtomicU64 = AtomicU64::new(0);
static PROXY_FAILED: AtomicU64 = AtomicU64::new(0);

/// Cumulative `(generated, failed)` callback counts of [`FsrProxy`].
pub(crate) fn proxy_stats() -> (u64, u64) {
    (PROXY_GENERATED.load(Relaxed), PROXY_FAILED.load(Relaxed))
}

unsafe extern "C" fn proxy_generate(desc: *mut Header, user: *mut c_void) -> u32 {
    if ffx::device_removed() {
        PROXY_FAILED.fetch_add(1, Relaxed);
        return ffx::ERROR;
    }
    let mut handle = user;
    let Some(api) = ffx::api(ffx::Library::Amd) else {
        PROXY_FAILED.fetch_add(1, Relaxed);
        return ffx::ERROR;
    };
    // SAFETY: `user` is a live AMD FG context handle and `desc` is owned by the runtime for this call.
    let result = unsafe { (api.dispatch)(&mut handle, desc) };
    if result == OK {
        PROXY_GENERATED.fetch_add(1, Relaxed);
    } else {
        PROXY_FAILED.fetch_add(1, Relaxed);
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| tracing::warn!(result, "FSR proxy: generation callback returned error (said once)"));
    }
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| tracing::info!(result, "FSR proxy: first generation callback completed"));
    result
}

/// Resolves `REVIVE_FSR_PROXY`: strictly gated to native Windows AMD GPUs
/// (`is_amd && !on_wine`) and opt-in (`default off`).
fn parse_proxy_setting(setting: Option<&str>, is_amd: bool, on_wine: bool) -> bool {
    if !is_amd || on_wine {
        return false;
    }
    matches!(
        setting.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

/// The view-space-to-meters factor given to FSR frame generation's prepare: 0 (unknown to
/// the runtime, as skuza-oss/vodka and larp-more-better give it) unless
/// `REVIVE_FSR_FG_METERS` is `title` (or `1`/`on`), when the title's own factor is given,
/// as before. The title's value is logged once.
fn prepare_meters(title: f32) -> f32 {
    static SETTING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let use_title = *SETTING.get_or_init(|| meters_from_title(std::env::var("REVIVE_FSR_FG_METERS").ok().as_deref()));
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::info!(
            title,
            given = use_title,
            "FSR frame generation: the title's view-space-to-meters factor ({}; REVIVE_FSR_FG_METERS=title gives it)",
            if use_title { "given" } else { "0 given instead" }
        );
    }
    meters_for(title, use_title)
}

/// `REVIVE_FSR_FG_METERS`: whether the title's factor is given (`title`, `1`, `on`, `true`,
/// `yes`); anything else, and unset, gives 0.
fn meters_from_title(setting: Option<&str>) -> bool {
    matches!(
        setting.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("title" | "1" | "on" | "true" | "yes")
    )
}

/// The factor given: the title's when it is a usable one and asked for, else 0.
fn meters_for(title: f32, use_title: bool) -> f32 {
    if use_title && title.is_finite() && title >= 0.0 { title } else { 0.0 }
}

fn proxy_enabled(is_amd: bool, on_wine: bool) -> bool {
    static SETTING: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let setting = SETTING.get_or_init(|| std::env::var("REVIVE_FSR_PROXY").ok());
    parse_proxy_setting(setting.as_deref(), is_amd, on_wine)
}

/// Whether `REVIVE_FSR_PROXY_UI` uses AMD's separate UI composition pass when
/// the title presents separate overlay planes (on unless `0`/`off`/`false`/`no`).
pub(crate) fn proxy_ui_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("REVIVE_FSR_PROXY_UI")
            .ok()
            .is_none_or(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// Whether `format` is supported by AMD's FidelityFX DX12 proxy swap chain.
pub(crate) fn proxy_format_supported(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R10G10B10A2_UNORM
    )
}

/// Picks a DX12 swap-chain provider `(version_id, name)` from `offered`
/// (`4.x` on RDNA 4, else newest — e.g. `3.1.7` on RDNA 2/3).
fn pick_swap_chain_version(offered: &[(u64, String)]) -> Option<(u64, &str)> {
    offered
        .iter()
        .find(|(_, n)| n.starts_with("4."))
        .or_else(|| offered.first())
        .map(|(id, name)| (*id, name.as_str()))
}

/// Builds the two FidelityFX version descriptors chained onto `SwapChainDesc`.
fn swap_chain_version_descs(offered: &[(u64, String)]) -> Option<(CreateVersion, ffx::OverrideVersion, &str)> {
    let (picked_id, picked_name) = pick_swap_chain_version(offered)?;
    let header_version = CreateVersion { header: Header::new(SWAP_CHAIN_VERSION), version: SWAP_CHAIN_HEADERS_VERSION };
    let override_version =
        ffx::OverrideVersion { header: Header::new(ffx::OVERRIDE_VERSION), version_id: picked_id };
    Some((header_version, override_version, picked_name))
}

/// What the proxy's generator context is made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProxyKey {
    size: [u32; 2],
    /// The context's `maxRenderSize`: each frame states its own size, at most
    /// this, at its preparation.
    render: [u32; 2],
    format: DXGI_FORMAT,
    flags: u32,
}

impl ProxyKey {
    /// The key of the context to make for frames of `wanted`; None: the one
    /// made for `current` holds them. A render size inside the made one keeps
    /// the context: a title's dynamic resolution would otherwise drain the
    /// presents and make it again at every step. A larger one grows it to hold
    /// both, so sizes that differ in either direction settle. An empty size is
    /// held by none: the runtime refuses it, as it does at a first making.
    fn remade(current: Option<Self>, wanted: Self) -> Option<Self> {
        let Some(current) = current.filter(|c| Self { render: wanted.render, ..*c } == wanted && !wanted.render.contains(&0))
        else {
            return Some(wanted);
        };
        let render = [0, 1].map(|i| current.render[i].max(wanted.render[i]));
        (render != current.render).then_some(Self { render, ..wanted })
    }
}

/// AMD FidelityFX DX12 frame-interpolation proxy swap chain state.
pub(crate) struct FsrProxy {
    handle: ffx::Context,
    swap_chain: *mut c_void,
    generator: Option<(ProxyKey, Context)>,
    armed: bool,
    ui_registered: bool,
}

// SAFETY: accessed only under the host presenter lock; callbacks are drained
// via `WAIT_FOR_PRESENTS` before replacement or destruction.
unsafe impl Send for FsrProxy {}

impl FsrProxy {
    fn create(
        is_amd: bool,
        factory: &IDXGIFactory2,
        queue: &ID3D12CommandQueue,
        hwnd: HWND,
        desc: &DXGI_SWAP_CHAIN_DESC1,
    ) -> Option<(IDXGISwapChain3, Self)> {
        if !proxy_enabled(is_amd, crate::host::on_wine())
            || crate::slfg::ready()
            || !proxy_format_supported(desc.Format)
        {
            return None;
        }
        let api = ffx::api(ffx::Library::Amd)?;
        let offered = ffx::versions(ffx::Library::Amd, CREATE_SWAP_CHAIN);
        let (mut version, mut override_version, picked_name) = match swap_chain_version_descs(&offered) {
            Some(found) => found,
            None => {
                tracing::info!("FSR proxy: FidelityFX runtime offers no DX12 swap-chain provider; using manual pacer");
                return None;
            }
        };
        version.header.next = &mut override_version.header;
        let mut output = std::ptr::null_mut();
        let mut request = SwapChainDesc {
            header: Header { kind: CREATE_SWAP_CHAIN, next: &mut version.header },
            output: &mut output,
            hwnd,
            desc,
            fullscreen_desc: std::ptr::null(),
            factory: factory.as_raw(),
            queue: queue.as_raw(),
        };
        let mut proxy = Self {
            handle: std::ptr::null_mut(),
            swap_chain: std::ptr::null_mut(),
            generator: None,
            armed: false,
            ui_registered: false,
        };
        // SAFETY: `request` and its linked descriptors remain live across creation.
        let result = unsafe { (api.create)(&mut proxy.handle, &mut request.header, std::ptr::null()) };
        if result != OK || output.is_null() || proxy.handle.is_null() {
            tracing::warn!(
                result,
                picked = picked_name,
                "FSR proxy: could not create swap chain; falling back to manual pacer"
            );
            return None;
        }
        // SAFETY: FidelityFX returns an owned COM reference to `IDXGISwapChain4`.
        let raw_chain = unsafe { IDXGISwapChain4::from_raw(output) };
        let Ok(chain) = raw_chain.cast::<IDXGISwapChain3>() else {
            drop(proxy);
            drop(raw_chain);
            return None;
        };
        proxy.swap_chain = chain.as_raw();
        let running = ffx::provider(ffx::Library::Amd, &mut proxy.handle).unwrap_or_else(|| picked_name.to_owned());
        let names: Vec<&str> = offered.iter().map(|(_, n)| n.as_str()).collect();
        tracing::info!(
            provider = %running,
            picked = picked_name,
            offered = ?names,
            async_compute = proxy_async_enabled(),
            format = desc.Format.0,
            "FSR proxy: AMD FidelityFX swap chain enabled (opt-in via REVIVE_FSR_PROXY=1)"
        );
        Some((chain, proxy))
    }

    fn remade(&self, wanted: ProxyKey) -> Option<ProxyKey> {
        ProxyKey::remade(self.generator.as_ref().map(|(current, _)| *current), wanted)
    }

    /// Whether frames of `render` (their own size, not the most) need another
    /// generator context than the one made.
    pub(crate) fn needs_generator(&self, size: [u32; 2], render: [u32; 2], format: DXGI_FORMAT, flags: u32) -> bool {
        self.remade(ProxyKey { size, render, format, flags }).is_some()
    }

    /// Caller must wait on any in-flight `PREPARE_V2` command list before replacing.
    pub(crate) fn ensure_generator(
        &mut self,
        size: [u32; 2],
        render: [u32; 2],
        format: DXGI_FORMAT,
        flags: u32,
        swap_chain: *mut c_void,
    ) -> Result<Option<(String, u64)>, String> {
        let Some(key) = self.remade(ProxyKey { size, render, format, flags }) else { return Ok(None) };
        self.disable(swap_chain);
        let context = Context::make(ffx::Library::Amd, size, format, key.render, flags)?;
        let info = (context.provider.clone(), context.memory);
        self.generator = Some((key, context));
        Ok(Some(info))
    }

    pub(crate) fn prepare(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        f: &Frame,
        flags: u32,
    ) -> Result<(), String> {
        let _ = self.ensure_generator(f.size, f.render, f.format, flags, f.swap_chain)?;
        self.swap_chain = f.swap_chain;
        self.armed = true;
        let allow_async = flags & ASYNC_WORKLOAD_SUPPORT != 0;
        let result = {
            let (_, context) = self.generator.as_ref().expect("created above");
            context.prepare(list, f, [f.depth, f.vectors], true, allow_async)
        };
        if let Err(err) = result {
            self.disable(f.swap_chain);
            return Err(err);
        }
        Ok(())
    }

    pub(crate) fn register_ui(&mut self, ui: Option<&ID3D12Resource>) -> bool {
        if ui.is_none() && !self.ui_registered {
            return true;
        }
        if ffx::device_removed() {
            self.ui_registered = false;
            return ui.is_none();
        }
        let Some(api) = ffx::api(ffx::Library::Amd).filter(|_| !self.handle.is_null()) else {
            self.ui_registered = false;
            return ui.is_none();
        };
        let (ui_resource, flags) = match ui {
            Some(tex) => (ffx::resource(tex, ffx::STATE_PIXEL_COMPUTE_READ), UI_PREMUL_ALPHA | UI_DOUBLE_BUFFER),
            None => (Resource::NONE, 0),
        };
        let desc = RegisterUiDesc { header: Header::new(REGISTER_UI_RESOURCE), ui_resource, flags };
        // SAFETY: live proxy context; `UI_DOUBLE_BUFFER` copies `ui_resource` inside `Present()`.
        let result = unsafe { (api.configure)(&mut self.handle, &desc.header) };
        if result == OK {
            self.ui_registered = ui.is_some();
            if ui.is_some() {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::info!(
                        "FSR proxy: separate premultiplied UI composition active (REVIVE_FSR_PROXY_UI=0 to blend on backbuffer)"
                    );
                });
            }
            true
        } else {
            if ui.is_some() {
                static WARNED: std::sync::Once = std::sync::Once::new();
                WARNED.call_once(|| {
                    tracing::warn!(result, "FSR proxy: RegisterUiResource failed; blending UI onto backbuffer (said once)");
                });
            } else {
                static UNREG_WARNED: std::sync::Once = std::sync::Once::new();
                UNREG_WARNED.call_once(|| {
                    tracing::warn!(
                        result,
                        "FSR proxy: RegisterUiResource(None) failed; retaining registered state for retry (said once)"
                    );
                });
            }
            false
        }
    }

    pub(crate) fn disable(&mut self, swap_chain: *mut c_void) {
        self.register_ui(None);
        if !self.armed {
            return;
        }
        if ffx::device_removed() {
            self.armed = false;
            return;
        }
        let Some(api) = ffx::api(ffx::Library::Amd) else {
            self.armed = false;
            return;
        };
        if let Some((_, generator)) = self.generator.as_ref()
            && !swap_chain.is_null()
        {
            let config = Configure {
                header: Header::new(ffx::CONFIGURE_FRAMEGENERATION),
                swap_chain,
                present_callback: std::ptr::null(),
                present_callback_context: std::ptr::null_mut(),
                generation_callback: std::ptr::null(),
                generation_callback_context: std::ptr::null_mut(),
                enabled: false,
                allow_async: false,
                hudless: Resource::NONE,
                flags: 0,
                only_generated: false,
                rect: [0; 4],
                frame: generator.next.fetch_add(1, Relaxed),
            };
            let mut gen_handle = generator.handle;
            // SAFETY: live generator context and proxy swap chain; detaches callback first.
            unsafe { (api.configure)(&mut gen_handle, &config.header) };
        }
        if !self.handle.is_null() {
            // SAFETY: drains any pending interpolated presentation on the proxy thread.
            unsafe { (api.dispatch)(&mut self.handle, &mut Header::new(WAIT_FOR_PRESENTS)) };
        }
        self.armed = false;
    }
}

impl Drop for FsrProxy {
    fn drop(&mut self) {
        self.disable(self.swap_chain);
        if ffx::device_removed() {
            self.handle = std::ptr::null_mut();
            return;
        }
        if let Some(api) = ffx::api(ffx::Library::Amd).filter(|_| !self.handle.is_null()) {
            // Drain and destroy the proxy swap-chain context BEFORE `self.generator` drops.
            // SAFETY: `self.handle` is a live swap-chain context; callbacks were detached above.
            unsafe {
                (api.dispatch)(&mut self.handle, &mut Header::new(WAIT_FOR_PRESENTS));
                (api.destroy)(&mut self.handle, std::ptr::null());
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

/// Unified swap-chain proxy slot owned by the host presenter (`host.rs`):
/// hosts either AMD's FidelityFX proxy swap chain (`Fsr`) or Intel's XeSS
/// Frame Generation compute-queue proxy swap chain (`XeFg`).
pub(crate) enum Proxy {
    Fsr(FsrProxy),
    XeFg(Box<crate::xefg::Presentation>),
}

impl Proxy {
    /// Creates either an Intel XeFG proxy swap chain (when `REVIVE_XESS_FG` /
    /// `frame_generator=xefg` is requested) or AMD's FidelityFX proxy swap chain
    /// (when `REVIVE_FSR_PROXY=1`).
    pub(crate) fn create(
        is_amd: bool,
        factory: &IDXGIFactory2,
        queue: &ID3D12CommandQueue,
        hwnd: HWND,
        desc: &DXGI_SWAP_CHAIN_DESC1,
    ) -> Option<(IDXGISwapChain3, Self)> {
        if crate::xefg::requested()
            && !crate::slfg::ready()
            && let Some(host) = crate::host::host()
            && let Some((chain, xefg)) =
                crate::xefg::Presentation::create(factory, &host.device, queue, hwnd, desc, !crate::host::on_wine())
        {
            return Some((chain, Self::XeFg(Box::new(xefg))));
        }
        FsrProxy::create(is_amd, factory, queue, hwnd, desc).map(|(c, p)| (c, Self::Fsr(p)))
    }

    pub(crate) fn as_fsr_mut(&mut self) -> Option<&mut FsrProxy> {
        match self {
            Self::Fsr(p) => Some(p),
            Self::XeFg(_) => None,
        }
    }

    pub(crate) fn as_xefg_mut(&mut self) -> Option<&mut crate::xefg::Presentation> {
        match self {
            Self::XeFg(p) => Some(p),
            Self::Fsr(_) => None,
        }
    }

    pub(crate) fn is_armed(&self) -> bool {
        match self {
            Self::Fsr(p) => p.armed,
            Self::XeFg(p) => p.is_armed(),
        }
    }

    pub(crate) fn disable(&mut self, swap_chain: *mut c_void) {
        match self {
            Self::Fsr(p) => p.disable(swap_chain),
            Self::XeFg(p) => p.disable_and_wait(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_is_plain_unless_turned_off() {
        for on in [None, Some(""), Some("1"), Some("on"), Some("what")] {
            assert!(plain_picture_of(on), "{on:?}");
        }
        for off in ["0", "off", " OFF ", "false", "no"] {
            assert!(!plain_picture_of(Some(off)), "{off}");
        }
    }

    #[test]
    fn the_learned_generator_is_amd_s_4_x_or_one_not_named() {
        use ffx::Library::{Amd, Ditto};
        assert!(learned_of(Amd, "4.0.2") && learned_of(Amd, "FSR 4.1.0") && learned_of(Amd, "?"));
        assert!(!learned_of(Amd, "3.1.7") && !learned_of(Amd, "FidelityFX 3.1.4"));
        assert!(!learned_of(Ditto, "4.0.2") && !learned_of(Ditto, "DittoSR"));
    }

    #[test]
    fn meters_are_zero_unless_the_title_s_are_asked_for() {
        for unset_or_other in [None, Some(""), Some("0"), Some("off"), Some("zero")] {
            assert!(!meters_from_title(unset_or_other), "{unset_or_other:?}");
        }
        for asked in ["title", " Title ", "1", "on", "true", "yes"] {
            assert!(meters_from_title(Some(asked)), "{asked}");
        }
        assert_eq!(meters_for(0.01, false), 0.0);
        assert_eq!(meters_for(0.01, true), 0.01);
        assert_eq!(meters_for(f32::NAN, true), 0.0);
        assert_eq!(meters_for(-1.0, true), 0.0);
    }

    #[test]
    fn proxy_generator_is_kept_for_render_sizes_inside_the_made_one() {
        let key = |render| ProxyKey { size: [3840, 2160], render, format: DXGI_FORMAT_R8G8B8A8_UNORM, flags: 0 };
        let made = key([2560, 1440]);
        assert_eq!(ProxyKey::remade(None, made), Some(made));
        for inside in [[2560, 1440], [2558, 1440], [2560, 1438], [1920, 1080]] {
            assert_eq!(ProxyKey::remade(Some(made), key(inside)), None, "{inside:?}");
        }
        assert_eq!(ProxyKey::remade(Some(made), key([3000, 1700])), Some(key([3000, 1700])));
        // Larger one way only: the new context holds both, and neither makes it again.
        let both = key([2600, 1440]);
        assert_eq!(ProxyKey::remade(Some(made), key([2600, 1400])), Some(both));
        assert_eq!(ProxyKey::remade(Some(both), made), None);
        assert_eq!(ProxyKey::remade(Some(both), key([2600, 1400])), None);
        assert_eq!(ProxyKey::remade(Some(made), key([0, 1080])), Some(key([0, 1080])));
        // Anything else that differs makes it again, for the wanted size alone.
        let small = key([1920, 1080]);
        for other in [
            ProxyKey { size: [2560, 1440], ..small },
            ProxyKey { format: DXGI_FORMAT_R10G10B10A2_UNORM, ..small },
            ProxyKey { flags: DEPTH_INVERTED, ..small },
        ] {
            assert_eq!(ProxyKey::remade(Some(made), other), Some(other));
        }
    }

    #[test]
    fn pick_swap_chain_version_prefers_4_x_and_falls_back_to_newest() {
        let both = vec![(1, "4.0.1".to_owned()), (2, "4.0.0".to_owned()), (3, "3.1.7".to_owned())];
        assert_eq!(pick_swap_chain_version(&both), Some((1, "4.0.1")));
        let future = vec![(50, "4.1.0".to_owned()), (2, "4.0.0".to_owned())];
        assert_eq!(pick_swap_chain_version(&future), Some((50, "4.1.0")));
        let rdna4_reordered = vec![(3, "3.1.7".to_owned()), (2, "4.0.0".to_owned())];
        assert_eq!(pick_swap_chain_version(&rdna4_reordered), Some((2, "4.0.0")));
        let rdna3 = vec![(9, "3.1.7".to_owned()), (10, "3.1.6".to_owned())];
        assert_eq!(pick_swap_chain_version(&rdna3), Some((9, "3.1.7")));
        assert_eq!(pick_swap_chain_version(&[]), None);
    }

    #[test]
    fn swap_chain_version_descs_requests_3_1_7_provider_id_with_header_abi_intact() {
        let rdna2_or_3 = vec![(0x0003_0001_0007, "3.1.7".to_owned()), (0x0003_0001_0006, "3.1.6".to_owned())];
        let (header_ver, override_ver, name) = swap_chain_version_descs(&rdna2_or_3).expect("3.1.7 selected");
        assert_eq!(name, "3.1.7");
        assert_eq!(header_ver.header.kind, SWAP_CHAIN_VERSION);
        assert_eq!(header_ver.version, SWAP_CHAIN_HEADERS_VERSION);
        assert_eq!(override_ver.header.kind, ffx::OVERRIDE_VERSION);
        assert_eq!(override_ver.version_id, 0x0003_0001_0007);

        let rdna4 = vec![(0x0003_0001_0007, "3.1.7".to_owned()), (0x0004_0000_0000, "4.0.0".to_owned())];
        let (header_ver, override_ver, name) = swap_chain_version_descs(&rdna4).expect("4.0.0 selected");
        assert_eq!(name, "4.0.0");
        assert_eq!(header_ver.version, SWAP_CHAIN_HEADERS_VERSION);
        assert_eq!(override_ver.version_id, 0x0004_0000_0000);

        assert!(swap_chain_version_descs(&[]).is_none());
    }

    #[test]
    fn proxy_setting_is_opt_in_and_native_amd_only() {
        assert!(!parse_proxy_setting(None, true, false));
        assert!(!parse_proxy_setting(None, false, false));
        assert!(!parse_proxy_setting(None, true, true));
        assert!(!parse_proxy_setting(None, false, true));
        for off in ["", "   ", "0", " 0 ", "off", "OFF", "false", "no", "maybe"] {
            assert!(!parse_proxy_setting(Some(off), true, false), "off={off:?}");
        }
        for on in ["1", " 1 ", "on", "ON", "true", "yes"] {
            assert!(parse_proxy_setting(Some(on), true, false), "on={on:?}");
            assert!(!parse_proxy_setting(Some(on), false, false), "non-amd={on:?}");
            assert!(!parse_proxy_setting(Some(on), true, true), "wine-amd={on:?}");
            assert!(!parse_proxy_setting(Some(on), false, true), "wine-other={on:?}");
        }
    }

    #[test]
    fn hdr_transfer_handles_scrgb_pq_and_sdr_luminance_correctly() {
        // HDR10 PQ with display metadata
        let (hdr, tf, lum) = transfer_and_luminance(DXGI_FORMAT_R10G10B10A2_UNORM, true, Some([0.05, 1000.0, 400.0]));
        assert_eq!((hdr, tf, lum), (true, TRANSFER_PQ, [0.05, 1000.0]));
        // HDR10 PQ fallback without metadata
        let (hdr, tf, lum) = transfer_and_luminance(DXGI_FORMAT_R10G10B10A2_UNORM, true, None);
        assert_eq!((hdr, tf, lum), (true, TRANSFER_PQ, [0.0, 1000.0]));
        // R10G10B10A2 without HDR active stays SDR
        let (hdr, tf, lum) = transfer_and_luminance(DXGI_FORMAT_R10G10B10A2_UNORM, false, None);
        assert_eq!((hdr, tf, lum), (false, TRANSFER_SRGB, [0.0, 0.0]));
        // scRGB FP16 with HDR display metadata uses display peak nits (no 80-nit clipping!)
        let (hdr, tf, lum) = transfer_and_luminance(DXGI_FORMAT_R16G16B16A16_FLOAT, true, Some([0.0, 1000.0, 500.0]));
        assert_eq!((hdr, tf, lum), (true, TRANSFER_SCRGB, [0.0, 1000.0]));
        // scRGB FP16 SDR window stays [0.0, 80.0]
        let (hdr, tf, lum) = transfer_and_luminance(DXGI_FORMAT_R16G16B16A16_FLOAT, false, None);
        assert_eq!((hdr, tf, lum), (true, TRANSFER_SCRGB, [0.0, 80.0]));
        // Plain RGBA8 SDR
        let (hdr, tf, lum) = transfer_and_luminance(DXGI_FORMAT_R8G8B8A8_UNORM, false, None);
        assert_eq!((hdr, tf, lum), (false, TRANSFER_SRGB, [0.0, 0.0]));
    }

    #[test]
    fn semver_matching_and_tuple_ordering() {
        assert!(version_matches("4", "4.1.2"));
        assert!(version_matches("4.1", "4.1.2"));
        assert!(version_matches("4.1.2", "4.1.2"));
        assert!(!version_matches("4.1", "4.10.0"));
        assert!(parse_version_tuple("4.1.2") > parse_version_tuple("4.0.9"));
        assert!(parse_version_tuple("3.1.10") > parse_version_tuple("3.1.6"));
    }
}
