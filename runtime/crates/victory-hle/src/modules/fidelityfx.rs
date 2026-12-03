//! `amd_fidelityfx_loader_xbox.dll`: AMD FidelityFX's API, served by the
//! host's PC build of it on the host GPU when the user names a folder that
//! holds one (`VICTORY_FIDELITYFX_DIR`) and selects a 4K FSR profile.
//! Other profiles keep the title's own console DLLs.
//!
//! Both builds have the same API (the FidelityFX SDK's, MIT): five functions
//! over chains of descriptions, each starting with a type id and the next
//! one's address; contexts are opaque pointers. The console-specific parts
//! are translated: the backend description names the console device (type
//! 0x0100_0002; on PC type 2 with the host device), and a dispatch names the
//! title's command list and resources (their host list and host copies, in
//! the states the title gives, see `victory_gpu::external`). The rest passes
//! through unchanged: sizes, flags, jitter, motion-vector scale, camera
//! values, the resource descriptions, the context. Only the upscaler: other
//! effects the title asks for (frame generation) are refused. Frame
//! generation of our own (`VICTORY_FSR_FG=1`, [`use_frame_generation`]) is
//! the PC one, fed from each upscaling here (`victory_gpu::framegen`), and so
//! is Ray Regeneration (`VICTORY_FSR_RR=1`, [`use_ray_regeneration`],
//! `victory_gpu::raygen`), which takes the upscaling's motion vectors.
//! NVIDIA's DLSS (`VICTORY_DLSS=1`, `victory_gpu::streamline`) takes an
//! upscaling here in place of the PC upscaler's dispatch, with the same
//! host textures in the same states on the same list; FSR runs any it does
//! not take. DLSS Frame Generation (`VICTORY_FRAMEGEN=1`) is fed from each
//! upscaling too. (From SeggsHaver/VictorEZ 3aa76c9, VIctory-NVIDIA /
//! foxhound.)
#![allow(non_snake_case)]
// Title code calls these through its import table.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::BTreeMap;
use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, OnceLock};

use victory_gpu::object::Object;
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::core::Interface;

use crate::{HleModule, hle_export};

/// The PC build's upscaler, which has the five functions itself.
const DLL: &str = "amd_fidelityfx_upscaler_dx12.dll";

// Return codes.
const OK: u32 = 0;
const UNKNOWN_TYPE: u32 = 2;
const NO_PROVIDER: u32 = 4;
const PARAMETER: u32 = 6;

// Description types.
const CREATE_UPSCALE: u64 = 0x1_0000;
const DISPATCH_UPSCALE: u64 = 0x1_0001;
const CONSOLE_BACKEND: u64 = 0x100_0002;
const HOST_BACKEND: u64 = 2;
const GET_VERSIONS: u64 = 4;
const OVERRIDE_VERSION: u64 = 5;
const GET_PROVIDER_VERSION: u64 = 6;
const MEMORY_USAGE_WITH_DEVICE: u64 = 0x1_0009;
const GET_RENDER_RESOLUTION: u64 = 0x1_0003;
const DISPLAY_RESOLUTION_MOTION_VECTORS: u32 = 1 << 1;

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    kind: u64,
    next: *mut Header,
}

/// An upscaler context: flags, largest render and output sizes, a message
/// callback.
#[repr(C)]
#[derive(Clone, Copy)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_output: [u32; 2],
    message: usize,
}

/// The backend description: a device.
#[repr(C)]
struct Backend {
    header: Header,
    device: *mut c_void,
}

/// A resource, its description (type, format, sizes, mips, flags, usage)
/// and the state it is in.
#[repr(C)]
#[derive(Clone, Copy)]
struct Resource {
    resource: *mut c_void,
    description: [u32; 8],
    state: u32,
}

/// One upscaling: the command list, then colour, depth, motion vectors,
/// exposure, reactive mask, transparency mask and output; then jitter,
/// motion-vector scale, sizes, sharpening, frame time, pre-exposure, reset,
/// camera and flags, which pass through.
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    list: *mut c_void,
    resources: [Resource; 7],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    render_size: [u32; 2],
    upscale_size: [u32; 2],
    settings: [u32; 10],
}

const _: () = assert!(size_of::<CreateUpscale>() == 0x30);
const _: () = assert!(size_of::<Resource>() == 0x30);
const _: () = assert!(size_of::<DispatchUpscale>() == 0x1b0);

/// The versions a backend offers: count in and out, ids, names.
#[repr(C)]
#[derive(Clone, Copy)]
struct GetVersions {
    header: Header,
    create_kind: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MemoryUsageWithDevice {
    header: Header,
    device: *mut c_void,
    max_render: [u32; 2],
    max_output: [u32; 2],
    flags: u32,
    usage: *mut c_void,
}

#[repr(C)]
struct ProviderVersion {
    header: Header,
    id: u64,
    name: *const c_char,
}

#[repr(C)]
struct OverrideVersion {
    header: Header,
    id: u64,
}

type Create = unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32;
type Destroy = unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32;
/// Configure, query and dispatch.
type Call = unsafe extern "C" fn(*mut *mut c_void, *mut Header) -> u32;

struct Host {
    _library: Library,
    create: Create,
    destroy: Destroy,
    configure: Call,
    query: Call,
    dispatch: Call,
    device: ID3D12Device,
    provider_id: u64,
    /// The provider's version as the SDK names it (`4.1.2`, `3.1.5`).
    provider_name: String,
}

struct Library(windows_sys::Win32::Foundation::HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this owns the reference acquired by LoadLibraryExW.
        unsafe {
            windows_sys::Win32::Foundation::FreeLibrary(self.0);
        }
    }
}

// SAFETY: D3D12 devices are free-threaded; the rest is code.
unsafe impl Send for Host {}
// SAFETY: as above.
unsafe impl Sync for Host {}

static HOST: OnceLock<Host> = OnceLock::new();
struct Context {
    // Serializes recording and destruction for this particular temporal history.
    live: Mutex<bool>,
    first_dispatch: std::sync::Once,
    // The FFX API requires pointers in the creation descriptor to remain
    // live through destroy, including our replacement backend.
    creation: CreateChain,
}

struct CreateChain {
    description: Box<CreateUpscale>,
    _backend: Box<Backend>,
    _version: Box<OverrideVersion>,
}

// SAFETY: after Create, the boxed descriptors are retained immutably.
// The device is held by Host; the remaining extension pointers belong
// to the title under the FFX context lifetime contract.
unsafe impl Send for CreateChain {}
// SAFETY: as above, no thread mutates the retained descriptors.
unsafe impl Sync for CreateChain {}

static CONTEXTS: Mutex<BTreeMap<usize, Arc<Context>>> = Mutex::new(BTreeMap::new());

fn fits(extent: [u32; 2], maximum: [u32; 2]) -> bool {
    extent[0] != 0 && extent[1] != 0 && extent[0] <= maximum[0] && extent[1] <= maximum[1]
}

fn dispatch_output(
    render: [u32; 2],
    output: [u32; 2],
    max_render: [u32; 2],
    max_output: [u32; 2],
) -> Option<[u32; 2]> {
    let output = if output == [0, 0] { max_output } else { output };
    (fits(render, max_render) && fits(output, max_output) && fits(render, output)).then_some(output)
}

fn minimum_extent(index: usize, flags: u32, render: [u32; 2], output: [u32; 2]) -> [u32; 2] {
    match index {
        6 => output,
        2 if flags & DISPLAY_RESOLUTION_MOTION_VECTORS != 0 => output,
        3 => [1, 1], // Optional exposure texture.
        _ => render,
    }
}

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

/// Which of the SDK's upscalers to ask for (`VICTORY_FSR_PROVIDER`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Provider {
    /// FSR 4.1.2 where the SDK offers it, else the newest FSR 3.1.
    #[default]
    Fsr4,
    /// The newest FSR 3.1 where offered (the upscaler the title's console
    /// build is made for), else FSR 4.1.2.
    Fsr3,
}

impl Provider {
    /// `VICTORY_FSR_PROVIDER`: `4` (or unset, empty) or `3`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "4" | "fsr4" | "4.1" => Some(Self::Fsr4),
            "3" | "fsr3" | "3.1" => Some(Self::Fsr3),
            _ => None,
        }
    }
}

/// What is handed to FidelityFX in place of the jitter the title gives
/// (`VICTORY_FSR_JITTER`): for an A/B of the sign convention. The title's
/// projection is jittered by its own sequence whatever this says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JitterMode {
    /// As the title gives it (the SDK's convention: minus the projection's
    /// offset in render pixels).
    #[default]
    Title,
    /// Both signs flipped.
    Negate,
    /// Zero: the upscaler is told the frames are not jittered.
    Off,
}

impl JitterMode {
    /// `VICTORY_FSR_JITTER`: `title` (or unset, empty), `negate` or `off`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "title" => Some(Self::Title),
            "negate" | "flip" => Some(Self::Negate),
            "off" | "0" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Negate => "negate",
            Self::Off => "off",
        }
    }

    pub fn apply(self, jitter: [f32; 2]) -> [f32; 2] {
        match self {
            Self::Title => jitter,
            Self::Negate => jitter.map(|v| -v),
            Self::Off => [0.0, 0.0],
        }
    }
}

/// What is handed to FidelityFX in place of the motion-vector scale the
/// title gives (`VICTORY_FSR_MV`): for an A/B of the vectors' units and
/// signs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MotionMode {
    /// As the title gives it (1.0, 1.0: vectors in render pixels).
    #[default]
    Title,
    /// Both signs flipped.
    Negate,
    /// The vertical sign flipped.
    FlipY,
    /// Times the render size, for vectors in UV units (0..1 of the frame).
    Render,
}

impl MotionMode {
    /// `VICTORY_FSR_MV`: `title` (or unset, empty), `negate`, `flipy` or
    /// `render`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "title" => Some(Self::Title),
            "negate" | "flip" => Some(Self::Negate),
            "flipy" | "flip-y" | "flip_y" => Some(Self::FlipY),
            "render" | "uv" => Some(Self::Render),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Negate => "negate",
            Self::FlipY => "flipy",
            Self::Render => "render",
        }
    }

    pub fn apply(self, scale: [f32; 2], render: [u32; 2]) -> [f32; 2] {
        match self {
            Self::Title => scale,
            Self::Negate => scale.map(|v| -v),
            Self::FlipY => [scale[0], -scale[1]],
            Self::Render => [scale[0] * render[0] as f32, scale[1] * render[1] as f32],
        }
    }
}

/// The A/B choices for what the upscaler (and frame generation and Ray
/// Regeneration, which take the same values) is handed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Temporal {
    pub jitter: JitterMode,
    pub motion: MotionMode,
}

static TEMPORAL: Mutex<Temporal> = Mutex::new(Temporal {
    jitter: JitterMode::Title,
    motion: MotionMode::Title,
});

/// Sets what upscalings hand on (`VICTORY_FSR_JITTER`, `VICTORY_FSR_MV`),
/// before the title starts; said once when not the title's own.
pub fn set_temporal(temporal: Temporal) {
    *TEMPORAL.lock().unwrap_or_else(|e| e.into_inner()) = temporal;
    if temporal != Temporal::default() {
        tracing::warn!(
            jitter = temporal.jitter.name(),
            motion_vectors = temporal.motion.name(),
            "FidelityFX: an A/B of the upscaling's inputs: the jitter or motion-vector scale handed on is not the title's (VICTORY_FSR_JITTER, VICTORY_FSR_MV)"
        );
    }
}

fn temporal() -> Temporal {
    *TEMPORAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// What an upscaling hands on of the title's pre-exposure
/// (`VICTORY_FSR_PRE_EXPOSURE`). FSR 3.1 divides the colour by it before
/// accumulating (and multiplies it back on output); a zero or non-finite one
/// gives a picture of infinities that flickers as a whole. The window's line
/// gives the range the title gave.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PreExposure {
    /// As the title gives it.
    #[default]
    Title,
    /// As the title gives it where it is positive and finite, else 1.0.
    Fix,
    /// Always 1.0.
    One,
}

impl PreExposure {
    /// `VICTORY_FSR_PRE_EXPOSURE`: `title` (or unset, empty), `fix` or `1`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "title" => Some(Self::Title),
            "fix" => Some(Self::Fix),
            "1" | "one" => Some(Self::One),
            _ => None,
        }
    }

    pub fn apply(self, value: f32) -> f32 {
        match self {
            Self::Title => value,
            Self::Fix if value.is_finite() && value > 0.0 => value,
            Self::Fix | Self::One => 1.0,
        }
    }
}

/// The A/B switches on what an upscaling is handed beside its jitter and
/// motion vectors, and when it runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Inputs {
    pre_exposure: PreExposure,
    /// `VICTORY_FSR_SHARPEN=off`: the upscaler's own sharpening (RCAS) off
    /// whatever the title asks.
    no_sharpening: bool,
    /// `VICTORY_FSR_SETTLE=1`: the submissions made so far have run before
    /// each upscaling is recorded, so that no two upscalings are on the card
    /// at once (the provider's rings of constants and views are made for a
    /// few frames in flight; the host may have many more lists in the air).
    /// Slow: an A/B only.
    settle: bool,
}

fn inputs() -> Inputs {
    static INPUTS: OnceLock<Inputs> = OnceLock::new();
    *INPUTS.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        let pre_exposure = match var("VICTORY_FSR_PRE_EXPOSURE") {
            None => PreExposure::Title,
            Some(v) => PreExposure::parse(&v).unwrap_or_else(|| {
                tracing::warn!(value = v, "VICTORY_FSR_PRE_EXPOSURE is title, fix or 1: title is used");
                PreExposure::Title
            }),
        };
        let inputs = Inputs {
            pre_exposure,
            no_sharpening: var("VICTORY_FSR_SHARPEN").is_some_and(|v| matches!(v.trim(), "off" | "0")),
            settle: var("VICTORY_FSR_SETTLE").is_some_and(|v| v.trim() == "1"),
        };
        if inputs != Inputs::default() {
            tracing::warn!(
                pre_exposure = ?inputs.pre_exposure,
                sharpening_off = inputs.no_sharpening,
                settle = inputs.settle,
                "FidelityFX: an A/B of the upscaling (VICTORY_FSR_PRE_EXPOSURE, VICTORY_FSR_SHARPEN, VICTORY_FSR_SETTLE)"
            );
        }
        inputs
    })
}

/// What the title gave beside the jitter, over the window of the periodic
/// line: pre-exposure and frame time ranges, how many pre-exposures were not
/// positive and finite (and so were changed under `VICTORY_FSR_PRE_EXPOSURE=fix`),
/// upscalings with sharpening asked, and the dispatch flags seen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Given {
    count: u64,
    pre_exposure: Option<[f32; 2]>,
    bad_pre_exposure: u64,
    frame_ms: Option<[f32; 2]>,
    sharpened: u64,
    flags: u32,
}

impl Given {
    fn note(&mut self, pre_exposure: f32, frame_ms: f32, sharpen: bool, flags: u32) {
        let widen = |r: Option<[f32; 2]>, v: f32| Some(r.map_or([v, v], |[a, b]| [a.min(v), b.max(v)]));
        self.count += 1;
        self.pre_exposure = widen(self.pre_exposure, pre_exposure);
        self.bad_pre_exposure += u64::from(!(pre_exposure.is_finite() && pre_exposure > 0.0));
        self.frame_ms = widen(self.frame_ms, frame_ms);
        self.sharpened += u64::from(sharpen);
        self.flags |= flags;
    }

    fn line(&self, provider: &str, inputs: Inputs) -> Option<String> {
        let [p0, p1] = self.pre_exposure?;
        let [m0, m1] = self.frame_ms.unwrap_or_default();
        Some(format!(
            "FidelityFX {provider} upscalings' other inputs: pre-exposure {p0:.4}..{p1:.4} ({} of {} not positive and finite; \
             VICTORY_FSR_PRE_EXPOSURE={:?}), frame time {m0:.2}..{m1:.2} ms, sharpening asked in {} (VICTORY_FSR_SHARPEN={}), \
             dispatch flags seen {:#x}, settled before each (VICTORY_FSR_SETTLE): {}",
            self.bad_pre_exposure,
            self.count,
            inputs.pre_exposure,
            self.sharpened,
            if inputs.no_sharpening { "off" } else { "title" },
            self.flags,
            inputs.settle,
        ))
    }
}

static GIVEN: Mutex<Given> = Mutex::new(Given {
    count: 0,
    pre_exposure: None,
    bad_pre_exposure: 0,
    frame_ms: None,
    sharpened: 0,
    flags: 0,
});

/// The title's resource descriptions and states, sharpening and flags, said
/// for the first few distinct shapes of an upscaling (the first one, and
/// whenever one of them changes): what the provider is told of each texture
/// next to what the host texture is.
fn say_shape(dispatch: &DispatchUpscale, create_flags: u32, host_formats: &[(usize, u32)]) {
    use std::hash::{Hash, Hasher};
    static SEEN: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for r in &dispatch.resources {
        (r.resource.is_null(), r.description, r.state).hash(&mut h);
    }
    (dispatch.settings[0] & 0xff, dispatch.settings[4] & 0xff, dispatch.settings[9], create_flags, host_formats).hash(&mut h);
    let key = h.finish();
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() >= 8 || seen.contains(&key) {
        return;
    }
    seen.push(key);
    drop(seen);
    let resources: Vec<String> = dispatch
        .resources
        .iter()
        .enumerate()
        .filter(|(_, r)| !r.resource.is_null())
        .map(|(i, r)| {
            let host = host_formats.iter().find(|(at, _)| *at == i).map_or(0, |(_, f)| *f);
            format!("#{i} description {:?} state {:#x} host format {host}", r.description, r.state)
        })
        .collect();
    let s = &dispatch.settings;
    tracing::info!(
        create_flags = format_args!("{create_flags:#x}"),
        sharpening = s[0] & 0xff != 0,
        sharpness = f32::from_bits(s[1]),
        frame_ms = f32::from_bits(s[2]),
        pre_exposure = f32::from_bits(s[3]),
        reset = s[4] & 0xff != 0,
        dispatch_flags = format_args!("{:#x}", s[9]),
        "FidelityFX: an upscaling's shape (resources: {})",
        resources.join("; ")
    );
}

/// The upscalings of a few seconds, for the periodic line: the jitter and
/// motion-vector scale the title gave and those handed on, so that a run
/// shows they move and what range they have.
#[derive(Clone, Debug, Default, PartialEq)]
struct Window {
    count: u64,
    /// Upscalings whose given jitter was zero on both axes.
    zero: u64,
    resets: u64,
    given: Option<Range>,
    handed: Option<Range>,
    scale_given: Option<Range>,
    scale_handed: Option<Range>,
    /// Distinct given jitter values (by bits), up to [`Window::DISTINCT`].
    distinct: Vec<u64>,
    render: [u32; 2],
    output: [u32; 2],
}

/// Least and greatest of each axis.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Range {
    min: [f32; 2],
    max: [f32; 2],
}

impl Range {
    fn of(v: [f32; 2]) -> Self {
        Self { min: v, max: v }
    }

    fn with(self, v: [f32; 2]) -> Self {
        Self {
            min: [self.min[0].min(v[0]), self.min[1].min(v[1])],
            max: [self.max[0].max(v[0]), self.max[1].max(v[1])],
        }
    }

    fn text(self) -> String {
        format!(
            "x {:.3}..{:.3} y {:.3}..{:.3}",
            self.min[0], self.max[0], self.min[1], self.max[1]
        )
    }
}

fn widen(range: &mut Option<Range>, v: [f32; 2]) {
    *range = Some(range.map_or(Range::of(v), |r| r.with(v)));
}

impl Window {
    const DISTINCT: usize = 256;

    #[allow(clippy::too_many_arguments)]
    fn note(
        &mut self,
        given: [f32; 2],
        handed: [f32; 2],
        scale_given: [f32; 2],
        scale_handed: [f32; 2],
        reset: bool,
        render: [u32; 2],
        output: [u32; 2],
    ) {
        self.count += 1;
        self.zero += u64::from(given.iter().all(|v| *v == 0.0));
        self.resets += u64::from(reset);
        widen(&mut self.given, given);
        widen(&mut self.handed, handed);
        widen(&mut self.scale_given, scale_given);
        widen(&mut self.scale_handed, scale_handed);
        // (-0.0 and 0.0 are one value.)
        let key = u64::from((given[0] + 0.0).to_bits()) << 32 | u64::from((given[1] + 0.0).to_bits());
        if self.distinct.len() < Self::DISTINCT && !self.distinct.contains(&key) {
            self.distinct.push(key);
        }
        (self.render, self.output) = (render, output);
    }

    /// The line for the upscalings of `seconds`; `None` without any.
    fn line(&self, seconds: f64, temporal: Temporal) -> Option<String> {
        let (given, handed, scale_given, scale_handed) =
            (self.given?, self.handed?, self.scale_given?, self.scale_handed?);
        let distinct = if self.distinct.len() >= Self::DISTINCT {
            format!("{}+", Self::DISTINCT)
        } else {
            self.distinct.len().to_string()
        };
        Some(format!(
            "FidelityFX upscalings in the last {seconds:.1} s: {} ({:.1} a second), render {:?} to {:?}; \
             jitter given {} ({distinct} distinct, about {} expected; {} at zero), handed on {} \
             (VICTORY_FSR_JITTER={}); motion-vector scale given {}, handed on {} (VICTORY_FSR_MV={}); \
             {} resets",
            self.count,
            self.count as f64 / seconds.max(1e-3),
            self.render,
            self.output,
            given.text(),
            phase_count(self.render, self.output),
            self.zero,
            handed.text(),
            temporal.jitter.name(),
            scale_given.text(),
            scale_handed.text(),
            temporal.motion.name(),
            self.resets,
        ))
    }

    /// Whether every upscaling of a window of `n` or more had no jitter: the
    /// title's sequence does not move (its first one is zero, by its own
    /// sequence, which is not a sign of anything).
    fn stuck(&self, n: u64) -> bool {
        self.count >= n && self.zero == self.count
    }
}

/// The jitter and motion-vector scale an upscaling hands on, for the
/// title's (`given`) under the A/B switches.
///
/// What the title gives (retail 1.0.2.1, image offsets): its upscaler object
/// for renderer 7 (vtable +0x6300b50, at +0x7b98e08) keeps a phase counter
/// (+0x108) and the SDK's phase count (+0x10c, from
/// `GETJITTERPHASECOUNT` after creation, +0x28ef30f). Its jitter method
/// (+0x28ef560, vtable +0x40, called each frame from +0x6e30c0 for every
/// renderer above 1) takes the R2 sequence of the phase (+0x149 is set, so
/// not the SDK's Halton: `frac(0.5 + i * 0.7548776) - 0.5`,
/// `frac(0.5 + i * 0.5698403) - 0.5`, in render pixels), keeps it at +0x118
/// and +0x120 and jitters its projection by `(2x, -2y)` over the render
/// size. The dispatch (+0x28f03db) hands FidelityFX minus that pair, and a
/// motion-vector scale of the literal 1.0 on both axes (+0x5fc6ed8: its
/// vectors are in render pixels), as the SDK's samples do. Phase 0 is the
/// pixel's centre: the first upscaling's jitter is (-0.0, -0.0), which is
/// what a run's first line shows.
fn handed_on(
    temporal: Temporal,
    jitter: [f32; 2],
    scale: [f32; 2],
    render: [u32; 2],
) -> ([f32; 2], [f32; 2]) {
    (temporal.jitter.apply(jitter), temporal.motion.apply(scale, render))
}

/// The SDK's jitter phase count for a render and output width
/// (`ffxFsr3GetJitterPhaseCount`: 8 times the squared ratio), which the
/// title asks for and cycles its own sequence by.
fn phase_count(render: [u32; 2], output: [u32; 2]) -> u32 {
    if render[0] == 0 {
        return 0;
    }
    let ratio = output[0] as f32 / render[0] as f32;
    (8.0 * ratio * ratio) as u32
}

static WINDOW: Mutex<Option<(std::time::Instant, Window)>> = Mutex::new(None);

/// Notes an upscaling; every 5 s the line of the window.
#[allow(clippy::too_many_arguments)]
fn note_upscaling(
    given: [f32; 2],
    handed: [f32; 2],
    scale_given: [f32; 2],
    scale_handed: [f32; 2],
    reset: bool,
    render: [u32; 2],
    output: [u32; 2],
) {
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let (since, w) = window.get_or_insert_with(|| (std::time::Instant::now(), Window::default()));
    w.note(given, handed, scale_given, scale_handed, reset, render, output);
    let seconds = since.elapsed().as_secs_f64();
    if seconds < 5.0 {
        return;
    }
    if let Some(line) = w.line(seconds, temporal()) {
        tracing::info!("{line}");
    }
    let given = std::mem::take(&mut *GIVEN.lock().unwrap_or_else(|e| e.into_inner()));
    let provider = HOST.get().map_or("?", |h| h.provider_name.as_str());
    if let Some(line) = given.line(provider, inputs()) {
        tracing::info!("{line}");
    }
    if w.stuck(30) {
        tracing::warn!(
            upscalings = w.count,
            "FidelityFX: the title's jitter stayed zero for every upscaling of the window: its sequence does not move, and the upscaler cannot resolve what the title dithers"
        );
    }
    *window = None;
}

/// The provider asked for, set by [`use_host_dir_with`].
static PREFERRED: Mutex<Provider> = Mutex::new(Provider::Fsr4);

/// Select the PC provider before the title's import registry is initialized.
pub fn use_host_dir(dir: &Path) -> Result<(), String> {
    use_host_dir_with(dir, Provider::default())
}

/// [`use_host_dir`], asking for `prefer` (`VICTORY_FSR_PROVIDER`).
pub fn use_host_dir_with(dir: &Path, prefer: Provider) -> Result<(), String> {
    *PREFERRED.lock().unwrap_or_else(|e| e.into_inner()) = prefer;
    let (host, version) = load(dir)?;
    HOST.set(host)
        .map_err(|_| String::from("FidelityFX provider already initialized"))?;
    if prefer == Provider::Fsr3 && fsr_3_1_patch(&version).is_some() {
        tracing::warn!(
            version,
            "FidelityFX: FSR 3.1 asked for (VICTORY_FSR_PROVIDER=3), the upscaler the title's console build is made for"
        );
    } else if !is_fsr_4_1_2(&version) {
        tracing::warn!(
            version,
            "FidelityFX: the SDK offers this adapter no FSR 4.1.2; FSR 3.1 is used in its place (its picture differs from 4's)"
        );
    }
    tracing::info!(folder = %dir.display(), version, "FidelityFX: selected PC upscaler");
    victory_gpu::runinfo::upscaler(&version);
    Ok(())
}

/// Whether the host's FidelityFX serves the title's.
pub fn serving() -> bool {
    HOST.get().is_some()
}

/// Frame generation follows each of the title's upscalings.
static FRAME_GENERATION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Adds AMD's PC frame generation (`victory_gpu::framegen`) from `dir` to
/// the upscaler [`use_host_dir`] selected, before the title starts:
/// `debug`, the provider's tear, reset and pacing lines. On an error it
/// stays off (said once there) and the upscaler serves as before.
pub fn use_frame_generation(dir: &Path, debug: bool) -> Result<String, String> {
    if !serving() {
        return Err(String::from("frame generation needs the PC upscaler (VICTORY_FSR or VICTORY_FSR_4K)"));
    }
    let offered = victory_gpu::framegen::use_dir(dir, debug)?;
    FRAME_GENERATION.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(offered)
}

/// Ray Regeneration follows each of the title's upscalings (its motion
/// vectors and camera, for the next resolve of the indirect light).
static RAY_REGENERATION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Adds AMD's PC Ray Regeneration (`victory_gpu::raygen`) from `dir` to the
/// upscaler [`use_host_dir`] selected, before the title starts: the ray
/// denoiser on the title's indirect light, with the motion vectors of its
/// upscalings. On an error it stays off (said once there) and the upscaler
/// serves as before.
pub fn use_ray_regeneration(dir: &Path) -> Result<String, String> {
    if !serving() {
        return Err(String::from("Ray Regeneration needs the PC upscaler's motion vectors (VICTORY_FSR_4K)"));
    }
    let offered = victory_gpu::raygen::use_dir(dir)?;
    RAY_REGENERATION.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(offered)
}

/// A dispatch's resource as frame generation takes it (the same layout).
fn ffx_resource(r: &Resource) -> victory_gpu::framegen::Resource {
    victory_gpu::framegen::Resource { resource: r.resource, description: r.description, state: r.state }
}

fn load(dir: &Path) -> Result<(Host, String), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    };
    // The search flags below want a full path.
    let path = std::path::absolute(dir.join(DLL)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {DLL} there"));
    }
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
    let device = victory_gpu::external::host_device().ok_or("there is no host GPU")?;
    // SAFETY: the SDK's ffxQuery export, with its declared signature.
    let query = unsafe { std::mem::transmute::<*const c_void, Call>(find(c"ffxQuery")?) };
    let (provider_id, version) = select_version(query, &device)?;
    // SAFETY: the API's exports, with its signatures.
    let host = unsafe {
        Host {
            create: std::mem::transmute::<*const c_void, Create>(find(c"ffxCreateContext")?),
            destroy: std::mem::transmute::<*const c_void, Destroy>(find(c"ffxDestroyContext")?),
            configure: std::mem::transmute::<*const c_void, Call>(find(c"ffxConfigure")?),
            query,
            dispatch: std::mem::transmute::<*const c_void, Call>(find(c"ffxDispatch")?),
            _library: library,
            device,
            provider_id,
            provider_name: version.clone(),
        }
    };
    Ok((host, version))
}

fn is_fsr_4_1_2(name: &str) -> bool {
    name.strip_prefix("4.1.2")
        .is_some_and(|suffix| !suffix.starts_with(|c: char| c.is_ascii_digit()))
}

/// The SDK supplies the version id to put in the context creation chain.
fn select_version(query_fn: Call, device: &ID3D12Device) -> Result<(u64, String), String> {
    let mut count = 0u64;
    let mut query = GetVersions {
        header: Header {
            kind: GET_VERSIONS,
            next: null_mut(),
        },
        create_kind: CREATE_UPSCALE,
        device: device.as_raw(),
        count: &mut count,
        ids: null_mut(),
        names: null_mut(),
    };
    // SAFETY: a version query naming the host device.
    let code = unsafe { query_fn(null_mut(), &mut query.header) };
    if code != OK || count == 0 {
        return Err(format!(
            "it offers no upscaler for the host GPU (code {code})"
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
            "upscaler version names could not be queried (code {code})"
        ));
    }
    let mut offered = Vec::new();
    for (id, name) in ids.into_iter().zip(names).take(count as usize) {
        if !name.is_null() {
            // SAFETY: NUL-terminated name owned by the SDK.
            let name = unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned();
            offered.push((id, name));
        }
    }
    let names: Vec<&str> = offered.iter().map(|(_, n)| n.as_str()).collect();
    tracing::info!(offered = names.join(", "), "FidelityFX: upscalers the SDK offers the host GPU");
    let prefer = *PREFERRED.lock().unwrap_or_else(|e| e.into_inner());
    choose_with(offered, prefer)
}

/// [`choose`], with FSR 3.1 first when `prefer` asks for it (and 4.1.2
/// after it, where there is no 3.1).
fn choose_with(offered: Vec<(u64, String)>, prefer: Provider) -> Result<(u64, String), String> {
    if prefer == Provider::Fsr3
        && let Some((_, at)) = offered
            .iter()
            .enumerate()
            .filter_map(|(at, (_, name))| fsr_3_1_patch(name).map(|patch| (patch, at)))
            .max_by_key(|&(patch, _)| patch)
    {
        return Ok(offered.into_iter().nth(at).unwrap());
    }
    choose(offered)
}

/// The patch number of an FSR 3.1 provider's name (`3.1.5` → 5); `None` for
/// any other version (`3.10.0`, `2.3.4`, `4.1.2`).
fn fsr_3_1_patch(name: &str) -> Option<u32> {
    let patch = name.strip_prefix("3.1.")?;
    let digits = patch.len() - patch.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    patch[..digits].parse().ok()
}

/// The provider to ask for, of those the SDK offers for the adapter: FSR
/// 4.1.2 where there is one, otherwise the newest FSR 3.1 (which runs on any
/// D3D12 card; AMD offers 4 on few). With neither, what was offered is said.
fn choose(offered: Vec<(u64, String)>) -> Result<(u64, String), String> {
    if let Some(at) = offered.iter().position(|(_, name)| is_fsr_4_1_2(name)) {
        return Ok(offered.into_iter().nth(at).unwrap());
    }
    let newest = offered
        .iter()
        .enumerate()
        .filter_map(|(at, (_, name))| fsr_3_1_patch(name).map(|patch| (patch, at)))
        .max_by_key(|&(patch, _)| patch);
    match newest {
        Some((_, at)) => Ok(offered.into_iter().nth(at).unwrap()),
        None => {
            let names: Vec<&str> = offered.iter().map(|(_, name)| name.as_str()).collect();
            Err(format!(
                "the SDK offers this adapter neither FSR 4.1.2 nor FSR 3.1 (offered: {}); run without -Fsr4K (VICTORY_FSR_4K)",
                if names.is_empty() { "nothing".into() } else { names.join(", ") }
            ))
        }
    }
}

/// Puts the host backend after the title's upscaler description, in place
/// of the console's backend that follows it (where the title puts it);
/// anywhere else the console's is left for the host DLL to ignore, ours
/// coming first.
fn link(upscale: &mut CreateUpscale, backend: &mut Backend) {
    let after = upscale.header.next;
    // SAFETY: the title's chain.
    backend.header.next = match unsafe { after.as_ref() } {
        Some(h) if h.kind == CONSOLE_BACKEND => h.next,
        _ => after,
    };
    backend.header.kind = HOST_BACKEND;
    upscale.header.next = &raw mut backend.header;
}

/// A FidelityFX resource state as the host resource state it means (as the
/// PC backend reads it); `None` for generic read and indirect arguments,
/// which a host texture cannot be in.
fn host_state(state: u32) -> Option<u32> {
    Some(match state {
        0x1 | 0x80 => 0,  // common, present
        0x2 => 0x8,       // unordered access
        0x4 => 0x40,      // compute read
        0x8 => 0x80,      // pixel read
        0xc => 0xc0,      // both
        0x10 => 0x800,    // copy source
        0x20 => 0x400,    // copy destination
        0x100 => 0x4,     // render target
        0x200 => 0x10,    // depth write
        _ => return None, // generic read, indirect arguments
    })
}

extern "C" fn ffxCreateContext(
    context: *mut *mut c_void,
    desc: *mut Header,
    memory: *const c_void,
) -> u32 {
    let Some(host) = HOST.get() else {
        return NO_PROVIDER;
    };
    if context.is_null() || desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a chain of descriptions.
    let kind = unsafe { (*desc).kind };
    if kind != CREATE_UPSCALE {
        once!(
            warn,
            kind = format_args!("{kind:#x}"),
            "FidelityFX: only the upscaler runs on the host; another effect was refused"
        );
        return NO_PROVIDER;
    }
    // SAFETY: an upscaler description, by its type.
    let mut upscale = Box::new(unsafe { desc.cast::<CreateUpscale>().read() });
    let mut backend = Box::new(Backend {
        header: Header {
            kind: HOST_BACKEND,
            next: null_mut(),
        },
        device: host.device.as_raw(),
    });
    link(&mut upscale, &mut backend);
    let mut requested = Box::new(OverrideVersion {
        header: Header {
            kind: OVERRIDE_VERSION,
            next: backend.header.next,
        },
        id: host.provider_id,
    });
    backend.header.next = &raw mut requested.header;
    // SAFETY: a PC chain; the title's later descriptions live for the call.
    let code = unsafe { (host.create)(context, &mut upscale.header, memory) };
    if code != OK {
        tracing::error!(code, render = ?upscale.max_render, output = ?upscale.max_output, flags = format_args!("{:#x}", upscale.flags), "FidelityFX: the host refused the title's upscaler");
        return code;
    }
    let mut version = ProviderVersion {
        header: Header {
            kind: GET_PROVIDER_VERSION,
            next: null_mut(),
        },
        id: 0,
        name: null(),
    };
    // SAFETY: a provider query on the context just made.
    let query_code = unsafe { (host.query)(context, &mut version.header) };
    // SAFETY: a NUL-terminated name the DLL keeps, if any.
    let name = (!version.name.is_null())
        .then(|| unsafe { CStr::from_ptr(version.name) }.to_string_lossy());
    if query_code != OK
        || version.id != host.provider_id
        || name.as_deref() != Some(host.provider_name.as_str())
    {
        tracing::warn!(
            query_code,
            provider = name.as_deref().unwrap_or("?"),
            requested = host.provider_name,
            "FidelityFX created a different provider than the one requested"
        );
        // SAFETY: the PC provider just created the context with this allocator.
        unsafe { (host.destroy)(context, memory) };
        return NO_PROVIDER;
    }
    // SAFETY: a successful SDK creation wrote an opaque context into this slot.
    tracing::info!(
        provider = name.as_deref().unwrap_or("?"),
        id = format_args!("{:#x}", version.id),
        render = ?upscale.max_render,
        output = ?upscale.max_output,
        flags = format_args!("{:#x}", upscale.flags),
        "FidelityFX: upscaler context on the host"
    );
    // Frame generation's context with the upscaler's (VICTORY_FSR_FG): a
    // creation the title expects to take time, unlike an upscaling.
    if FRAME_GENERATION.load(std::sync::atomic::Ordering::Relaxed) {
        victory_gpu::framegen::upscaler_made(&host.device, upscale.flags, upscale.max_render, upscale.max_output);
    }
    // Ray Regeneration's context with it too (VICTORY_FSR_RR).
    if RAY_REGENERATION.load(std::sync::atomic::Ordering::Relaxed) {
        victory_gpu::raygen::upscaler_made(&host.device, upscale.max_render);
    }
    CONTEXTS.lock().unwrap_or_else(|e| e.into_inner()).insert(
        unsafe { *context } as usize,
        Arc::new(Context {
            live: Mutex::new(true),
            first_dispatch: std::sync::Once::new(),
            creation: CreateChain {
                description: upscale,
                _backend: backend,
                _version: requested,
            },
        }),
    );
    OK
}

extern "C" fn ffxDestroyContext(context: *mut *mut c_void, memory: *const c_void) -> u32 {
    let Some(host) = HOST.get() else {
        return NO_PROVIDER;
    };
    if context.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes its context. Capture its value before destroy clears it.
    let handle = unsafe { *context } as usize;
    let ctx = CONTEXTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&handle)
        .cloned();
    let Some(ctx) = ctx else { return PARAMETER };
    let mut live = ctx.live.lock().unwrap_or_else(|e| e.into_inner());
    if !*live {
        return PARAMETER;
    }
    // The guest releases a context after submitting its frames. The host
    // may still be executing their lists, even after guest Execute returns.
    victory_gpu::external::finish_submitted();
    // What DLSS made for the upscaler goes with it (VICTORY_DLSS).
    victory_gpu::streamline::upscaler_destroyed();
    let code = unsafe { (host.destroy)(context, memory) };
    if code == OK {
        *live = false;
        let mut contexts = CONTEXTS.lock().unwrap_or_else(|e| e.into_inner());
        // A concurrent Create may already have reused the released SDK address.
        if contexts
            .get(&handle)
            .is_some_and(|current| Arc::ptr_eq(current, &ctx))
        {
            contexts.remove(&handle);
        }
    }
    code
}

/// Settings (key-value pairs, debug messages) name nothing console-specific.
extern "C" fn ffxConfigure(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    // SAFETY: the title passes its context and descriptions.
    HOST.get()
        .map_or(NO_PROVIDER, |h| unsafe { (h.configure)(context, desc) })
}

extern "C" fn ffxQuery(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    let Some(host) = HOST.get() else {
        return NO_PROVIDER;
    };
    if desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a description.
    let kind = unsafe { (*desc).kind };
    // Substitute the native device; the SDK returns values through the
    // title's original output pointers in both request structures.
    if kind == GET_VERSIONS {
        let mut query = unsafe { *desc.cast::<GetVersions>() };
        query.device = host.device.as_raw();
        return unsafe { (host.query)(context, &mut query.header) };
    }
    if kind == MEMORY_USAGE_WITH_DEVICE {
        let mut query = unsafe { *desc.cast::<MemoryUsageWithDevice>() };
        query.device = host.device.as_raw();
        return unsafe { (host.query)(context, &mut query.header) };
    }
    // SAFETY: as above.
    let code = unsafe { (host.query)(context, desc) };
    if kind == GET_RENDER_RESOLUTION && code != OK {
        tracing::warn!(
            code,
            "FidelityFX provider refused the render-resolution query"
        );
    }
    code
}

extern "C" fn ffxDispatch(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    let Some(host) = HOST.get() else {
        return NO_PROVIDER;
    };
    if desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a description.
    let kind = unsafe { (*desc).kind };
    if kind != DISPATCH_UPSCALE {
        once!(
            warn,
            kind = format_args!("{kind:#x}"),
            "FidelityFX: only upscaling runs on the host; a dispatch was refused"
        );
        return UNKNOWN_TYPE;
    }
    // SAFETY: an upscaling, by its type.
    let mut dispatch = unsafe { desc.cast::<DispatchUpscale>().read() };
    if context.is_null() {
        once!(warn, "FidelityFX dispatch arrived without a context");
        return PARAMETER;
    }
    if let Some(index) = [0, 1, 2, 6]
        .into_iter()
        .find(|&i| dispatch.resources[i].resource.is_null())
    {
        once!(
            warn,
            index,
            "FidelityFX dispatch is missing a required texture"
        );
        return PARAMETER;
    }
    // SAFETY: the title passes the same opaque context slot as for creation.
    let handle = unsafe { *context } as usize;
    let ctx = CONTEXTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&handle)
        .cloned();
    let Some(ctx) = ctx else {
        once!(
            warn,
            "FidelityFX dispatch referenced an unregistered context"
        );
        return PARAMETER;
    };
    let live = ctx.live.lock().unwrap_or_else(|e| e.into_inner());
    if !*live {
        return PARAMETER;
    }
    let create = &ctx.creation.description;
    let Some(output_size) = dispatch_output(
        dispatch.render_size,
        dispatch.upscale_size,
        create.max_render,
        create.max_output,
    ) else {
        once!(warn, render = ?dispatch.render_size, output = ?dispatch.upscale_size,
            max_render = ?create.max_render, max_output = ?create.max_output,
            "FidelityFX rejected dispatch dimensions outside the context's allocations");
        return PARAMETER;
    };
    let list = dispatch.list.cast::<Object>().cast_const();
    // `VICTORY_FSR_SETTLE=1`: what was submitted before has run (so the
    // last upscaling too) before this one is recorded.
    if inputs().settle {
        victory_gpu::external::finish_submitted();
    }
    victory_gpu::external::record(list, |list| {
        record_dispatch(list, host, context, &ctx, &mut dispatch, output_size)
    })
    .unwrap_or_else(|| {
        once!(
            warn,
            "FidelityFX could not record to the title command list"
        );
        PARAMETER
    })
}

fn record_dispatch(
    list: &victory_gpu::external::Recording<'_>,
    host: &Host,
    context: *mut *mut c_void,
    ctx: &Context,
    dispatch: &mut DispatchUpscale,
    output_size: [u32; 2],
) -> u32 {
    let output = dispatch.resources[6].resource.cast::<Object>();
    #[cfg(feature = "diagnostics")]
    let input_color = dispatch.resources[0].resource.cast::<Object>().cast_const();
    // The title's command list, before the host list takes its place: frame
    // generation pairs the prepare with the present after its submission.
    let title_list = dispatch.list as usize;
    // The title's motion vectors, before their host texture takes their place.
    let title_motion = dispatch.resources[2].resource as usize;
    // Its depth and motion vectors as objects (DLSS Frame Generation copies them).
    let (title_depth_object, title_motion_object) =
        (dispatch.resources[1].resource.cast::<Object>().cast_const(), dispatch.resources[2].resource.cast::<Object>().cast_const());
    // Alive for the call (the list holds them too).
    let mut textures = Vec::new();
    // The host textures in their host states, by index (for DLSS).
    let mut hosted: victory_gpu::streamline::Textures = Default::default();
    let mut backing_extents = [None; 7];
    let mut host_formats = Vec::with_capacity(7);
    for (index, r) in dispatch.resources.iter_mut().enumerate() {
        if r.resource.is_null() {
            continue;
        }
        if index < 6 && list.prepare_input(r.resource.cast::<Object>()).is_none() {
            once!(
                warn,
                index,
                "FidelityFX input could not be prepared on the title command list"
            );
            return PARAMETER;
        }
        let wanted = host_state(r.state);
        let texture = wanted.and_then(|w| {
            list.texture(r.resource.cast::<Object>(), w)
                .filter(|&(_, state)| state == w)
        });
        let Some((texture, _)) = texture else {
            once!(
                warn,
                index,
                state = r.state,
                "FidelityFX: a resource has no host texture in its state; the upscaling did not run"
            );
            return PARAMETER;
        };
        let desc = unsafe { texture.GetDesc() };
        backing_extents[index] = Some((desc.Width, desc.Height));
        let needed = minimum_extent(
            index,
            ctx.creation.description.flags,
            dispatch.render_size,
            output_size,
        );
        if desc.Width < u64::from(needed[0]) || desc.Height < needed[1] {
            once!(
                warn,
                index,
                ?needed,
                width = desc.Width,
                height = desc.Height,
                "FidelityFX resource cannot cover the active dispatch rectangle"
            );
            return PARAMETER;
        }
        host_formats.push((index, desc.Format.0 as u32));
        hosted[index] = wanted.map(|w| (texture.clone(), w));
        r.resource = texture.as_raw();
        textures.push(texture);
    }
    say_shape(dispatch, ctx.creation.description.flags, &host_formats);
    // The A/B switches on the other inputs (`VICTORY_FSR_PRE_EXPOSURE`,
    // `VICTORY_FSR_SHARPEN`), after what the title gave is noted.
    let switches = inputs();
    {
        let s = &mut dispatch.settings;
        GIVEN.lock().unwrap_or_else(|e| e.into_inner()).note(
            f32::from_bits(s[3]),
            f32::from_bits(s[2]),
            s[0] & 0xff != 0,
            s[9],
        );
        s[3] = switches.pre_exposure.apply(f32::from_bits(s[3])).to_bits();
        if switches.no_sharpening {
            // (A C bool: the bytes after it are padding.)
            s[0] &= !0xff;
        }
    }
    once!(info, formats = ?textures.iter().map(|t| {
        // SAFETY: a live texture.
        unsafe { t.GetDesc() }.Format.0
    }).collect::<Vec<_>>(), "FidelityFX: first upscaling, host formats of its textures");
    dispatch.list = list.commands().as_raw();
    // The title's values (A/B switches aside, passed on as they are: the
    // title gives them as the SDK's samples do, see `handed_on`).
    let (jitter_given, scale_given) = (dispatch.jitter, dispatch.motion_scale);
    (dispatch.jitter, dispatch.motion_scale) =
        handed_on(temporal(), jitter_given, scale_given, dispatch.render_size);
    let s = &dispatch.settings;
    let camera = victory_gpu::streamline::Camera {
        jitter: dispatch.jitter,
        motion_scale: dispatch.motion_scale,
        render: dispatch.render_size,
        output: output_size,
        near: f32::from_bits(s[5]),
        far: f32::from_bits(s[6]),
        fov_y: f32::from_bits(s[7]),
        // A C bool: the bytes after it are padding.
        reset: s[4] & 0xff != 0,
        flags: ctx.creation.description.flags,
    };
    // DLSS (VICTORY_DLSS=1) in place of the PC upscaler's dispatch, from the
    // same textures in the same states; the PC upscaler if it did not take it.
    let by_dlss = victory_gpu::streamline::upscaling()
        && victory_gpu::streamline::evaluate(list.commands(), &hosted, &camera, f32::from_bits(s[3])).is_ok();
    let code = if by_dlss {
        OK
    } else {
        if victory_gpu::streamline::upscaling() {
            victory_gpu::streamline::forwarded();
        }
        #[cfg(feature = "diagnostics")]
        let color = match (&hosted[0], &hosted[6]) {
            (Some((_, input_state)), Some((_, output_state))) => Some(victory_gpu::external::FsrColor {
                input: (input_color, *input_state),
                output: (output.cast_const(), *output_state),
                render: dispatch.render_size,
                upscale: output_size,
                pre_exposure: f32::from_bits(s[3]),
                jitter: dispatch.jitter,
                title_list,
            }),
            _ => None,
        };
        // SAFETY: the PC dispatch on host objects. The context is live and locked.
        let mut run = || unsafe { (host.dispatch)(context, &raw mut dispatch.header) };
        #[cfg(feature = "diagnostics")]
        let result = if let Some(color) = color {
            list.observe_fsr_color(color, run)
        } else {
            run()
        };
        #[cfg(not(feature = "diagnostics"))]
        let result = run();
        result
    };
    if code == OK {
        // DLSS Frame Generation (VICTORY_FRAMEGEN=1): the depth and motion
        // vectors this upscaling read, copied for the present it belongs to.
        if victory_gpu::streamline::framegen_noting()
            && let (Some((_, depth_state)), Some((_, motion_state))) = (&hosted[1], &hosted[2])
        {
            victory_gpu::streamline::note_for_framegen(
                list,
                title_list,
                title_depth_object,
                *depth_state,
                title_motion_object,
                *motion_state,
                &camera,
            );
        }
        note_upscaling(
            jitter_given,
            dispatch.jitter,
            scale_given,
            dispatch.motion_scale,
            dispatch.settings[4] & 0xff != 0,
            dispatch.render_size,
            output_size,
        );
        victory_gpu::runinfo::upscaled(dispatch.render_size, output_size);
        victory_gpu::external::output_written(output);
        // Frame generation (VICTORY_FSR_FG): its prepare, on the same list
        // right behind the upscaling, from the same depth, motion vectors,
        // jitter, sizes, frame time and camera, in the same states.
        if FRAME_GENERATION.load(std::sync::atomic::Ordering::Relaxed) {
            let s = &dispatch.settings;
            let frame = victory_gpu::framegen::Frame {
                upscale_flags: ctx.creation.description.flags,
                max_render: ctx.creation.description.max_render,
                render_size: dispatch.render_size,
                jitter: dispatch.jitter,
                motion_scale: dispatch.motion_scale,
                frame_ms: f32::from_bits(s[2]),
                // A C bool: the bytes after it are padding.
                reset: s[4] & 0xff != 0,
                near: f32::from_bits(s[5]),
                far: f32::from_bits(s[6]),
                fov: f32::from_bits(s[7]),
                meters: f32::from_bits(s[8]),
                depth: ffx_resource(&dispatch.resources[1]),
                motion: ffx_resource(&dispatch.resources[2]),
            };
            victory_gpu::framegen::prepare_on(&host.device, title_list, list.commands(), &frame);
        }
        // Ray Regeneration (VICTORY_FSR_RR): the next resolve of the
        // title's indirect light reads these motion vectors and this camera.
        if RAY_REGENERATION.load(std::sync::atomic::Ordering::Relaxed) {
            let s = &dispatch.settings;
            victory_gpu::raygen::upscaled(victory_gpu::raygen::Upscaled {
                motion: title_motion,
                motion_scale: dispatch.motion_scale,
                render_size: dispatch.render_size,
                near: f32::from_bits(s[5]),
                far: f32::from_bits(s[6]),
                fov: f32::from_bits(s[7]),
                reset: s[4] & 0xff != 0,
            });
        }
        ctx.first_dispatch.call_once(|| {
            // The first jitter is zero by the title's own sequence (phase 0
            // of its R2 sequence is the pixel's centre): the periodic line
            // shows the range.
            tracing::info!(render = ?dispatch.render_size, output = ?output_size, ?backing_extents,
                jitter = ?dispatch.jitter, motion_vector_scale = ?dispatch.motion_scale,
                "FidelityFX 4 recorded the title's temporal dispatch (its first jitter is phase 0, the pixel centre: see the 5 s line for the range)");
        });
    } else {
        once!(
            warn,
            code,
            "FidelityFX 4 provider rejected the title dispatch"
        );
    }
    code
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "fidelityfx",
        dlls: &["amd_fidelityfx_loader_xbox.dll"],
        exports: vec![
            hle_export!(ffxConfigure),
            hle_export!(ffxCreateContext),
            hle_export!(ffxDestroyContext),
            hle_export!(ffxDispatch),
            hle_export!(ffxQuery),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_logical_rectangles_against_the_current_context() {
        for display in [[1920, 1080], [2560, 1440], [3840, 2160]] {
            for divisor in [1.0_f32, 1.5, 1.7, 2.0, 3.0] {
                let render = display.map(|v| (v as f32 / divisor) as u32);
                assert_eq!(
                    dispatch_output(render, display, render, display),
                    Some(display)
                );
                assert_eq!(
                    dispatch_output(render, [0, 0], render, display),
                    Some(display)
                );
                assert_eq!(minimum_extent(2, 0x29, render, display), render);
                assert_eq!(minimum_extent(2, 0x2b, render, display), display);
                assert_eq!(minimum_extent(6, 0x29, render, display), display);
                assert_eq!(minimum_extent(3, 0x29, render, display), [1, 1]);
            }
        }
        assert_eq!(
            dispatch_output([0, 720], [0, 0], [1280, 720], [2560, 1440]),
            None
        );
        assert_eq!(
            dispatch_output([1281, 720], [0, 0], [1280, 720], [2560, 1440]),
            None
        );
        assert_eq!(
            dispatch_output([1280, 720], [0, 1440], [1280, 720], [2560, 1440]),
            None
        );
        assert_eq!(
            dispatch_output([1280, 720], [3000, 1440], [1280, 720], [2560, 1440]),
            None
        );
        assert_eq!(
            dispatch_output([1280, 720], [960, 540], [1280, 720], [2560, 1440]),
            None
        );
    }

    fn header(kind: u64, next: *mut Header) -> Header {
        Header { kind, next }
    }

    /// The title's chain: upscaler, console backend, version.
    #[test]
    fn the_console_backend_becomes_the_hosts() {
        let mut version = header(0x1_000b, null_mut());
        let mut console = Backend {
            header: header(CONSOLE_BACKEND, &raw mut version),
            device: 0x1234 as *mut c_void,
        };
        let mut upscale = CreateUpscale {
            header: header(CREATE_UPSCALE, &raw mut console.header),
            flags: 0x29,
            max_render: [1280, 720],
            max_output: [1920, 1080],
            message: 0,
        };
        let mut backend = Backend {
            header: header(0, null_mut()),
            device: 0x5678 as *mut c_void,
        };
        link(&mut upscale, &mut backend);
        assert_eq!(upscale.header.next, &raw mut backend.header);
        assert_eq!(backend.header.kind, HOST_BACKEND);
        assert_eq!(backend.header.next, &raw mut version);
        assert_eq!(backend.device, 0x5678 as *mut c_void);
        // Without a console backend right after it, ours goes in front.
        let mut upscale = CreateUpscale {
            header: header(CREATE_UPSCALE, &raw mut version),
            ..upscale
        };
        link(&mut upscale, &mut backend);
        assert_eq!(backend.header.next, &raw mut version);
    }

    /// Without the PC build the title's own DLL serves its imports.
    #[test]
    fn without_the_dll_the_titles_own_runs() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).err().unwrap().contains(DLL));
        assert!(!serving());
        let symbol = victory_pe::ImportSymbol::Name {
            hint: 0,
            name: "ffxCreateContext".into(),
        };
        let resolver = crate::HleResolver::new(crate::HostPolicy::none());
        assert_eq!(
            resolver.classify("amd_fidelityfx_loader_xbox.dll", &symbol),
            None
        );
    }

    fn offered(names: &[&str]) -> Vec<(u64, String)> {
        names.iter().zip(1..).map(|(name, id)| (id, name.to_string())).collect()
    }

    /// FSR 4.1.2 where the SDK offers it; otherwise the newest 3.1, which
    /// is what a card without FSR 4 is offered; with neither, said so.
    #[test]
    fn the_provider_is_4_1_2_or_else_the_newest_3_1() {
        assert_eq!(choose(offered(&["3.1.5", "4.1.2", "2.3.4"])), Ok((2, "4.1.2".into())));
        assert_eq!(choose(offered(&["4.1.2 (ML)", "3.1.5"])), Ok((1, "4.1.2 (ML)".into())));
        assert_eq!(choose(offered(&["2.3.4", "3.1.4", "3.1.5"])), Ok((3, "3.1.5".into())));
        assert_eq!(choose(offered(&["3.1.10", "3.1.9"])), Ok((1, "3.1.10".into())));
        // Other versions are not taken for either.
        assert_eq!(choose(offered(&["4.1.20", "3.1.5", "3.10.0"])), Ok((2, "3.1.5".into())));
        let none = choose(offered(&["2.3.4", "4.0.3"])).unwrap_err();
        assert!(none.contains("2.3.4, 4.0.3") && none.contains("-Fsr4K"), "{none}");
        assert!(choose(Vec::new()).unwrap_err().contains("nothing"));
        assert_eq!(fsr_3_1_patch("3.1.5"), Some(5));
        assert_eq!(fsr_3_1_patch("3.1.5-beta"), Some(5));
        assert_eq!(fsr_3_1_patch("3.1."), None);
        assert_eq!(fsr_3_1_patch("3.10.0"), None);
        assert_eq!(fsr_3_1_patch("4.1.2"), None);
    }

    /// FSR 3.1 first when asked for, 4.1.2 where there is none.
    #[test]
    fn the_provider_preference_puts_3_1_first() {
        let both = || offered(&["3.1.5", "4.1.2", "3.1.6"]);
        assert_eq!(choose_with(both(), Provider::Fsr4), Ok((2, "4.1.2".into())));
        assert_eq!(choose_with(both(), Provider::Fsr3), Ok((3, "3.1.6".into())));
        assert_eq!(choose_with(offered(&["4.1.2"]), Provider::Fsr3), Ok((1, "4.1.2".into())));
        assert!(choose_with(offered(&["2.3.4"]), Provider::Fsr3).is_err());
        assert_eq!(Provider::parse(""), Some(Provider::Fsr4));
        assert_eq!(Provider::parse(" 3 "), Some(Provider::Fsr3));
        assert_eq!(Provider::parse("fsr4"), Some(Provider::Fsr4));
        assert_eq!(Provider::parse("2"), None);
    }

    /// The title's R2 sequence, as its jitter method computes it.
    fn title_jitter(phase: u32) -> [f32; 2] {
        let r2 = |a: f32| {
            let v = 0.5 + phase as f32 * a;
            v - v.trunc() - 0.5
        };
        // The dispatch hands on minus the method's pair.
        [-r2(0.754_877_6), -r2(0.569_840_3)]
    }

    #[test]
    fn jitter_and_motion_modes_hand_on_what_they_say() {
        let render = [1706, 960];
        let title = Temporal::default();
        // As the title gives them, by default.
        assert_eq!(handed_on(title, [0.25, -0.125], [1.0, 1.0], render), ([0.25, -0.125], [1.0, 1.0]));
        let t = |jitter, motion| Temporal { jitter, motion };
        assert_eq!(
            handed_on(t(JitterMode::Negate, MotionMode::Title), [0.25, -0.125], [1.0, 1.0], render).0,
            [-0.25, 0.125]
        );
        assert_eq!(handed_on(t(JitterMode::Off, MotionMode::Title), [0.25, -0.125], [1.0, 1.0], render).0, [0.0, 0.0]);
        assert_eq!(handed_on(t(JitterMode::Title, MotionMode::Negate), [0.0; 2], [1.0, 1.0], render).1, [-1.0, -1.0]);
        assert_eq!(handed_on(t(JitterMode::Title, MotionMode::FlipY), [0.0; 2], [1.0, 1.0], render).1, [1.0, -1.0]);
        assert_eq!(
            handed_on(t(JitterMode::Title, MotionMode::Render), [0.0; 2], [1.0, -1.0], render).1,
            [1706.0, -960.0]
        );
        for (text, mode) in [("", JitterMode::Title), ("Title", JitterMode::Title), ("negate", JitterMode::Negate), ("off", JitterMode::Off)] {
            assert_eq!(JitterMode::parse(text), Some(mode));
            assert_eq!(JitterMode::parse(mode.name()), Some(mode));
        }
        assert_eq!(JitterMode::parse("own"), None);
        for (text, mode) in [("", MotionMode::Title), ("negate", MotionMode::Negate), ("flip-y", MotionMode::FlipY), ("RENDER", MotionMode::Render)] {
            assert_eq!(MotionMode::parse(text), Some(mode));
            assert_eq!(MotionMode::parse(mode.name()), Some(mode));
        }
        assert_eq!(MotionMode::parse("2"), None);
    }

    /// The first upscaling's (-0.0, -0.0) is phase 0 of the title's
    /// sequence; the window shows the range, the phases and the resets.
    #[test]
    fn the_window_shows_the_titles_jitter_moving() {
        assert_eq!(title_jitter(0), [-0.0, -0.0]);
        assert_eq!(phase_count([1706, 960], [2560, 1440]), 18);
        assert_eq!(phase_count([2560, 1440], [3840, 2160]), 18);
        assert_eq!(phase_count([3840, 2160], [3840, 2160]), 8);
        assert_eq!(phase_count([0, 0], [3840, 2160]), 0);
        let mut w = Window::default();
        for frame in 0..90u32 {
            let j = title_jitter(frame % 18);
            w.note(j, j, [1.0, 1.0], [1.0, 1.0], frame == 40, [1706, 960], [2560, 1440]);
        }
        assert_eq!((w.count, w.zero, w.resets, w.distinct.len()), (90, 5, 1, 18));
        let r = w.given.unwrap();
        // Most of a pixel on both axes, within half a pixel of the centre.
        assert!((0..2).all(|i| r.max[i] - r.min[i] > 0.7 && r.min[i] >= -0.5 && r.max[i] <= 0.5), "{r:?}");
        assert!(!w.stuck(30));
        let line = w.line(3.0, Temporal::default()).unwrap();
        assert!(line.contains("90 (30.0 a second)"), "{line}");
        assert!(line.contains("18 distinct, about 18 expected; 5 at zero"), "{line}");
        assert!(line.contains("VICTORY_FSR_JITTER=title") && line.contains("VICTORY_FSR_MV=title"), "{line}");
        assert!(line.contains("motion-vector scale given x 1.000..1.000 y 1.000..1.000"), "{line}");
        assert!(line.contains("1 resets"), "{line}");
        // A sequence that does not move is said; an empty window has no line.
        let mut still = Window::default();
        for _ in 0..30 {
            still.note([-0.0, -0.0], [0.0; 2], [1.0; 2], [1.0; 2], false, [1706, 960], [2560, 1440]);
        }
        assert!(still.stuck(30) && !still.stuck(31));
        assert_eq!(still.distinct.len(), 1);
        assert_eq!(Window::default().line(5.0, Temporal::default()), None);
    }

    #[test]
    fn pre_exposure_switch_fixes_only_what_cannot_be_divided_by() {
        assert_eq!(PreExposure::parse(""), Some(PreExposure::Title));
        assert_eq!(PreExposure::parse("FIX"), Some(PreExposure::Fix));
        assert_eq!(PreExposure::parse("1"), Some(PreExposure::One));
        assert_eq!(PreExposure::parse("2"), None);
        assert_eq!(PreExposure::Title.apply(0.0), 0.0);
        assert_eq!(PreExposure::Fix.apply(0.25), 0.25);
        assert_eq!(PreExposure::Fix.apply(0.0), 1.0);
        assert_eq!(PreExposure::Fix.apply(f32::NAN), 1.0);
        assert_eq!(PreExposure::Fix.apply(-1.0), 1.0);
        assert_eq!(PreExposure::One.apply(0.25), 1.0);
    }

    #[test]
    fn the_other_inputs_line_counts_what_was_given() {
        assert_eq!(Given::default().line("3.1.5", Inputs::default()), None);
        let mut g = Given::default();
        g.note(1.0, 33.3, true, 0);
        g.note(0.0, 16.7, false, 0x2);
        let line = g.line("3.1.5", Inputs::default()).unwrap();
        assert!(line.contains("pre-exposure 0.0000..1.0000 (1 of 2 not positive and finite"), "{line}");
        assert!(line.contains("frame time 16.70..33.30 ms, sharpening asked in 1"), "{line}");
        assert!(line.contains("dispatch flags seen 0x2"), "{line}");
    }

    #[test]
    fn resource_states_read_as_the_pc_backend_reads_them() {
        assert_eq!(host_state(0xc), Some(0xc0));
        assert_eq!(host_state(0x2), Some(0x8));
        assert_eq!(host_state(0x200), Some(0x10));
        assert_eq!(host_state(0x14), None);
    }
}
