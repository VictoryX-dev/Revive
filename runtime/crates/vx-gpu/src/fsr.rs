//! AMD FSR in place of the title's FidelityFX upscaler: the second answer
//! of [`crate::dlss`], whose four entry points pass a context made for FSR
//! here. The title's descriptions are FidelityFX's public API, the same
//! structures AMD's PC runtime takes ([`crate::ffx`]), so FSR is the title's
//! own calls passed on with what names the console replaced by the host's:
//! the backend description, the command list and the resources.
//!
//! The runtime picks the newest upscaler the card has (FSR 4 on the AMD
//! cards that have it, else FSR 3.1); [`version`] says which.
//!
//! The third answer of [`crate::dlss`], DittoSR, is the same path on its
//! own runtime ([`ffx::Library::Ditto`]): a context remembers the runtime
//! that made it, and its queries and dispatches go to that one.
//!
//! AMD's documents ask that every input be readable by a compute shader
//! when the dispatch is recorded, and the output writable
//! (`super-resolution-upscaler.md`, "Input resources"). A title texture's
//! host texture is driven by enhanced barriers alone (`crate::barriers`),
//! and is in the layout the title's barriers leave it in: the state the
//! title states in the description. So each resource is stated as the
//! title states it where that holds the read or unordered access the
//! runtime needs; one stated without (the title's reactive and
//! transparency masks, left as its mask pass wrote them,
//! `gctx_ffx_dispatch_pass_q`) is moved for the dispatch and back by a
//! transition of the title's kind ([`crate::barriers::title_transition`])
//! AFTER resolving any aliased host copies (`VGLALALA/vodka-rdna` `20b03d55`).
//!
//! History gap tracking (`Upscaler`), partial-context cleanup + version
//! override fallback (`larpcity/larp#5254`), and FidelityFX SDK 2.0 input
//! sanitization / KeyValue tuning follow `ffx_upscale.h` and `skuza-oss/vodka`
//! (GPL-3.0-or-later).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

use crate::ffx::{self, Header};
use crate::object::This;

/// `ffxCreateContextDescUpscale`.
#[repr(C)]
#[derive(Clone, Copy)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    message: Option<Message>,
}

/// `ffxCreateContextDescUpscaleVersion`: the version of the headers the
/// descriptions' layout is from.
#[repr(C)]
struct UpscaleVersion {
    header: Header,
    version: u32,
}

/// `ffxApiMessage`.
type Message = unsafe extern "C" fn(kind: u32, text: *const u16);

/// `ffxDispatchDescUpscale` (its booleans as bytes, as the title writes
/// them).
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    /// Colour (0), depth (1), motion vectors (2), exposure (3), reactive (4),
    /// transparency and composition (5), output (6).
    resources: [ffx::Resource; 7],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    render: [u32; 2],
    upscale: [u32; 2],
    sharpen: u8,
    sharpness: f32,
    frame_ms: f32,
    pre_exposure: f32,
    reset: u8,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    flags: u32,
}

const _: () = {
    assert!(std::mem::size_of::<ffx::Resource>() == 0x30);
    assert!(std::mem::size_of::<CreateUpscale>() == 0x30);
    assert!(std::mem::offset_of!(DispatchUpscale, jitter) == 0x168);
    assert!(std::mem::offset_of!(DispatchUpscale, sharpness) == 0x18C);
    assert!(std::mem::offset_of!(DispatchUpscale, reset) == 0x198);
    assert!(std::mem::size_of::<DispatchUpscale>() == 0x1B0);
};

const RESOURCE_COUNT: usize = 7;
const OUTPUT: usize = 6;
/// The inputs the dispatch cannot do without: colour, depth, motion vectors.
const REQUIRED: [usize; 3] = [0, 1, 2];

/// `FFX_UPSCALE_ENABLE_*` create flags the frame generation is told.
const DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const MV_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const DEPTH_INFINITE: u32 = 1 << 4;
/// FSR's optional automatic exposure adjustment (`FFX_UPSCALE_ENABLE_AUTO_EXPOSURE`, 0x20).
const AUTO_EXPOSURE: u32 = 1 << 5;

static WITHOUT_AUTO_EXPOSURE: OnceLock<bool> = OnceLock::new();
static PRE_EXPOSURE: OnceLock<Option<f32>> = OnceLock::new();

fn parse_without_auto_exposure(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn without_auto_exposure() -> bool {
    *WITHOUT_AUTO_EXPOSURE.get_or_init(|| {
        parse_without_auto_exposure(std::env::var("REVIVE_FSR_AUTO_EXPOSURE").ok().as_deref())
    })
}

fn parse_pre_exposure(value: Option<&str>) -> Option<f32> {
    value?
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
}

fn pre_exposure_override() -> Option<f32> {
    *PRE_EXPOSURE
        .get_or_init(|| parse_pre_exposure(std::env::var("REVIVE_FSR_PRE_EXPOSURE").ok().as_deref()))
}

/// Sanitizes `preExposure` per `ffx_upscale.h` ("must be > 0.0f").
#[inline]
fn sanitize_pre_exposure(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 1.0 }
}

/// Sanitizes `frameTimeDelta` (ms) to a finite positive frame interval.
#[inline]
fn sanitize_frame_ms(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v.clamp(0.1, 250.0) } else { 16.667 }
}

/// Sanitizes `motionVectorScale` components (zero / non-finite -> 1.0).
#[inline]
fn sanitize_vectors_scale(scale: [f32; 2]) -> [f32; 2] {
    scale.map(|v| if v.is_finite() && v != 0.0 { v } else { 1.0 })
}

/// Optional FidelityFX SDK 2.0 KeyValue float overrides (`ffx_upscale.h`).
fn apply_key_value_overrides(library: ffx::Library, context: &mut ffx::Context) {
    if library != ffx::Library::Amd {
        return;
    }
    const KEYS: [(&str, u64, f32, f32); 5] = [
        ("REVIVE_FSR_VELOCITY_FACTOR", ffx::CONFIGURE_UPSCALE_KEY_FVELOCITYFACTOR, 0.0, 1.0),
        ("REVIVE_FSR_REACTIVE_SCALE", ffx::CONFIGURE_UPSCALE_KEY_FREACTIVENESSSCALE, 0.0, 16.0),
        ("REVIVE_FSR_SHADING_CHANGE_SCALE", ffx::CONFIGURE_UPSCALE_KEY_FSHADINGCHANGESCALE, 0.0, 16.0),
        ("REVIVE_FSR_ACCUMULATION_ADDED", ffx::CONFIGURE_UPSCALE_KEY_FACCUMULATIONADDEDPERFRAME, 0.0, 1.0),
        ("REVIVE_FSR_MIN_DISOCCLUSION", ffx::CONFIGURE_UPSCALE_KEY_FMINDISOCCLUSIONACCUMULATION, -1.0, 1.0),
    ];
    for (env, key, min, max) in KEYS {
        let Ok(raw) = std::env::var(env) else { continue };
        let Some(val) = raw.trim().parse::<f32>().ok().filter(|v| v.is_finite()) else {
            tracing::warn!(env, value = %raw, "FSR: ignoring invalid float override");
            continue;
        };
        let clamped = val.clamp(min, max);
        let code = ffx::configure_upscale_f32(library, context, key, clamped);
        if code == ffx::OK {
            tracing::info!(env, key, value = clamped, "FSR: configured FidelityFX upscale key/value");
        } else {
            tracing::warn!(env, key, value = clamped, code, "FSR: FidelityFX runtime refused upscale key/value");
        }
    }
}

/// Each runtime's answer ([`ffx::Library`]), at the first ask.
static PREPARED: [OnceLock<Result<String, String>>; 2] = [const { OnceLock::new() }; 2];

/// Makes a runtime ready ([`crate::ffx::prepare`]) and checks that it
/// offers an upscaler on the host device. Ok: the line to print; Err: why
/// it is not used.
pub fn prepare(library: ffx::Library) -> Result<String, String> {
    PREPARED[library as usize]
        .get_or_init(|| {
            let line = ffx::prepare(library)?;
            if ffx::versions(library, ffx::CREATE_UPSCALE).is_empty() {
                return Err(format!("the FidelityFX runtime offers no upscaler on this device ({line})"));
            }
            Ok(line)
        })
        .clone()
}

/// The runtime can answer: [`prepare`] found it and an upscaler.
pub fn ready(library: ffx::Library) -> bool {
    PREPARED[library as usize].get().is_some_and(Result::is_ok)
}

/// The version the last context made runs, as the runtime names it.
static RUNNING: [Mutex<Option<String>>; 2] = [const { Mutex::new(None) }; 2];

/// The version that answers: the one the last context made runs, else the
/// newest the runtime offers (the one it picks).
pub fn version(library: ffx::Library) -> Option<String> {
    let running = RUNNING[library as usize].lock().unwrap_or_else(|e| e.into_inner()).clone();
    running.or_else(|| {
        if ready(library) { ffx::versions(library, ffx::CREATE_UPSCALE).into_iter().next().map(|v| v.1) } else { None }
    })
}

/// Tracks a context's handle and whether a dispatch gap occurred since the last
/// successful evaluation (ported from `skuza-oss/vodka` `fsr.rs`, GPL-3.0-or-later).
/// Only a successful dispatch clears `gap`, ensuring FSR 4 / 3.1 resets temporal
/// history whenever an earlier dispatch was skipped or failed.
struct Upscaler {
    handle: ffx::Context,
    gap: bool,
}

impl Upscaler {
    fn record(&mut self, requested: bool, dispatch: impl FnOnce(&mut ffx::Context, bool) -> u32) -> (u32, bool) {
        let reset = requested || self.gap;
        let result = dispatch(&mut self.handle, reset);
        self.gap = result != ffx::OK;
        (result, reset)
    }
}

/// Snapshot of the latest FSR upscaler dispatch parameters, published for
/// companion temporal passes (such as FSR Ray Regeneration) so they share
/// exact render/motion resolution, subpixel jitter, MV scale, depth convention,
/// and camera-cut reset epochs.
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(dead_code)]
pub(crate) struct FsrFrameParams {
    pub render: [u32; 2],
    pub motion_size: [u32; 2],
    pub jitter: [f32; 2],
    pub mv_scale: [f32; 2],
    pub depth_inverted: bool,
    pub reset_epoch: u64,
}

struct FrameParamsState {
    latest: Option<FsrFrameParams>,
    reset_epoch: u64,
}

static FRAME_PARAMS: parking_lot::Mutex<FrameParamsState> =
    parking_lot::Mutex::new(FrameParamsState {
        latest: None,
        reset_epoch: 0,
    });

fn publish_frame_params(
    render: [u32; 2],
    motion_size: [u32; 2],
    jitter: [f32; 2],
    mv_scale: [f32; 2],
    depth_inverted: bool,
    effective_reset: bool,
) -> FsrFrameParams {
    let mut state = FRAME_PARAMS.lock();
    if effective_reset {
        state.reset_epoch = state.reset_epoch.wrapping_add(1);
    }
    let params = FsrFrameParams {
        render,
        motion_size,
        jitter,
        mv_scale,
        depth_inverted,
        reset_epoch: state.reset_epoch,
    };
    state.latest = Some(params);
    params
}

/// Returns the most recently published [`FsrFrameParams`], or `None` before
/// the first FSR upscaler dispatch.
#[allow(dead_code)]
pub(crate) fn latest_frame_params() -> Option<FsrFrameParams> {
    FRAME_PARAMS.lock().latest
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn set_frame_params_for_test(params: Option<FsrFrameParams>) {
    let mut state = FRAME_PARAMS.lock();
    state.reset_epoch = params.map_or(0, |p| p.reset_epoch);
    state.latest = params;
}

/// The runtime's context. Destroyed when the last share goes: the title's
/// context's, and each host list's that recorded a dispatch of it
/// ([`crate::host::HostList::hold`]), let go once it has run: the runtime
/// releases its resources at once.
struct Runtime {
    /// The runtime that made it.
    library: ffx::Library,
    /// One caller at a time (`crate::ffx::Api`).
    context: Mutex<Upscaler>,
}

impl Runtime {
    fn missed(&self) {
        self.context.lock().unwrap_or_else(|e| e.into_inner()).gap = true;
    }

    fn has_gap(&self) -> bool {
        self.context.lock().unwrap_or_else(|e| e.into_inner()).gap
    }
}

// SAFETY: the runtime's handle, used under its lock.
unsafe impl Send for Runtime {}
// SAFETY: as above.
unsafe impl Sync for Runtime {}

impl Drop for Runtime {
    fn drop(&mut self) {
        let Some(api) = ffx::api(self.library) else { return };
        let context = self.context.get_mut().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a context the runtime made, used by nothing still to run.
        let result = unsafe { (api.destroy)(&mut context.handle, std::ptr::null()) };
        if result != ffx::OK {
            tracing::warn!(result, upscaler = self.library.name(), "upscaler: a FidelityFX context could not be destroyed");
        }
        DESTROYED.fetch_add(1, Relaxed);
    }
}

/// The FSR side of a context the title made: the runtime's, if it made one.
pub(crate) struct Context {
    runtime: Option<Arc<Runtime>>,
}

/// Since the start: contexts made and destroyed, and refused.
static CREATED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: dispatches recorded, failed, and with nothing
/// recorded (no host list, resource or context).
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

/// The runtime's messages, the first 50.
unsafe extern "C" fn message(kind: u32, text: *const u16) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if text.is_null() || SAID.fetch_add(1, Relaxed) >= 50 {
        return;
    }
    let mut len = 0;
    // SAFETY: the runtime passes a terminated string, valid for the call.
    while unsafe { text.add(len).read() } != 0 {
        len += 1;
    }
    // SAFETY: `len` characters, read above.
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    let kind = if kind == 0 { "error" } else { "warning" };
    tracing::warn!(kind, "upscaler: the FidelityFX runtime says: {}", text.trim_end());
}

/// The version description in the chain of the title's creation, if it has
/// one.
fn title_version(desc: *const u8) -> Option<u32> {
    // SAFETY: the title's description, its header first.
    let mut next = unsafe { desc.cast::<Header>().read_unaligned() }.next;
    // (The title chains two: its console backend's and the version.)
    for _ in 0..8 {
        if next.is_null() {
            return None;
        }
        // SAFETY: a description of the title's chain.
        let header = unsafe { next.read_unaligned() };
        if header.kind == ffx::CREATE_UPSCALE_VERSION {
            // SAFETY: `ffxCreateContextDescUpscaleVersion`.
            return Some(unsafe { next.cast::<UpscaleVersion>().read_unaligned() }.version);
        }
        next = header.next;
    }
    None
}

/// Links `backend` -> optional `version_desc` -> optional `override_header` for
/// `api.create`, clearing trailing `next` pointers so unlinking on fallback
/// retry leaves no dangling link (ported from `larpcity/larp#5254`, GPL-3.0-or-later).
fn link_create_chain(
    backend: &mut Header,
    version_desc: Option<&mut Header>,
    override_header: Option<&mut Header>,
) {
    backend.next = std::ptr::null_mut();
    let ov_ptr = match override_header {
        Some(ov) => {
            ov.next = std::ptr::null_mut();
            ov as *mut Header
        }
        None => std::ptr::null_mut(),
    };
    if let Some(ver) = version_desc {
        ver.next = ov_ptr;
        backend.next = ver as *mut Header;
    } else {
        backend.next = ov_ptr;
    }
}

/// Return codes meaning the pinned `OVERRIDE_VERSION` provider is unavailable
/// or incompatible so retrying unpinned is appropriate (`larpcity/larp#5254`).
fn is_override_refusal(result: u32) -> bool {
    matches!(
        result,
        ffx::NO_PROVIDER | ffx::UNKNOWN_DESCTYPE | ffx::PROVIDER_NO_SUPPORT_NEW_DESCTYPE
    )
}

/// Invokes `call_create` with the linked chain; if an override node was
/// attached and refused, destroys any partial context handle, unlinks the
/// override, and retries once unpinned (`larpcity/larp#5254`).
fn create_context_with_fallback(
    create_header: &mut Header,
    backend: &mut Header,
    mut version_desc: Option<&mut Header>,
    override_header: Option<&mut Header>,
    requested: &str,
    mut call_create: impl FnMut(&mut ffx::Context, &mut Header) -> u32,
    mut call_destroy: impl FnMut(&mut ffx::Context) -> u32,
) -> (ffx::Context, u32) {
    let mut cleanup_failed = |ctx: &mut ffx::Context| {
        if !ctx.is_null() {
            let destroy_result = call_destroy(ctx);
            if destroy_result != ffx::OK {
                tracing::warn!(
                    destroy_result,
                    "FSR: failed to destroy partial FidelityFX context after failed create"
                );
            }
            *ctx = std::ptr::null_mut();
        }
    };

    let has_override = override_header.is_some();
    link_create_chain(backend, version_desc.as_deref_mut(), override_header);
    create_header.next = backend as *mut Header;
    let mut context: ffx::Context = std::ptr::null_mut();
    let mut result = call_create(&mut context, create_header);
    if result != ffx::OK {
        cleanup_failed(&mut context);
        if has_override && is_override_refusal(result) {
            tracing::warn!(
                result,
                requested,
                "FSR: pinned upscaler version (REVIVE_FSR_VERSION) was refused; retrying with the runtime's default"
            );
            link_create_chain(backend, version_desc, None);
            create_header.next = backend as *mut Header;
            result = call_create(&mut context, create_header);
            if result != ffx::OK {
                cleanup_failed(&mut context);
            }
        }
    }
    (context, result)
}

#[derive(Debug, PartialEq, Eq)]
enum VersionOverride<'a> {
    None,
    Matched { id: u64, selected: &'a str },
    Unmatched { requested: &'a str },
}

fn resolve_version_override<'a>(
    library: ffx::Library,
    raw: Option<&'a str>,
    available: &'a [(u64, String)],
) -> VersionOverride<'a> {
    if library != ffx::Library::Amd {
        return VersionOverride::None;
    }
    let Some(want) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return VersionOverride::None;
    };
    let best = available
        .iter()
        .filter(|(_, name)| crate::fsrfg::version_matches(want, name))
        .max_by(|(id_a, name_a), (id_b, name_b)| {
            crate::fsrfg::parse_version_tuple(name_a)
                .cmp(&crate::fsrfg::parse_version_tuple(name_b))
                .then_with(|| id_a.cmp(id_b))
        });
    match best {
        Some((id, name)) => VersionOverride::Matched { id: *id, selected: name.as_str() },
        None => VersionOverride::Unmatched { requested: want },
    }
}

/// The title's `ffxCreateContextDescUpscale` made on the PC runtime: its
/// flags and sizes, its version description, the host device's backend in
/// place of its console's, and a message callback of ours (the title gives
/// none). Returns the context and the runtime's result; a refused context
/// has no runtime, and its dispatches record nothing.
pub(crate) fn create(library: ffx::Library, desc: *const u8) -> (Context, u32) {
    let _zone = vx_tracy::zone!("upscaler: FidelityFX context");
    let name = library.name();
    // SAFETY: the title's description of this type.
    let title = unsafe { desc.cast::<CreateUpscale>().read_unaligned() };
    let refused = |why: &str, result: u32| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::error!(
            result,
            "{name}: the title's upscaler context was not made: {why}; its dispatches record nothing and the output \
             keeps what it had"
        );
        (Context { runtime: None }, if result == ffx::OK { ffx::ERROR } else { result })
    };
    if ffx::device_removed() {
        return refused("the host D3D12 device was removed", ffx::ERROR);
    }
    let Some(api) = ffx::api(library) else { return refused("no FidelityFX runtime", ffx::ERROR) };
    let Some(mut backend) = ffx::backend() else { return refused("no host device", ffx::ERROR) };
    let version = title_version(desc);
    let mut version_desc = UpscaleVersion { header: Header::new(ffx::CREATE_UPSCALE_VERSION), version: version.unwrap_or(0) };
    let env_version = (library == ffx::Library::Amd)
        .then(|| std::env::var("REVIVE_FSR_VERSION").ok())
        .flatten();
    let requested = env_version.as_deref().map(str::trim).unwrap_or("");
    let mut override_desc = if !requested.is_empty() {
        let offered = ffx::versions(library, ffx::CREATE_UPSCALE);
        match resolve_version_override(library, Some(requested), &offered) {
            VersionOverride::Matched { id, selected } => {
                tracing::info!(
                    requested,
                    selected = %selected,
                    id = format_args!("{id:#x}"),
                    "FSR: overriding upscaler version (REVIVE_FSR_VERSION)"
                );
                Some(ffx::OverrideVersion {
                    header: Header::new(ffx::OVERRIDE_VERSION),
                    version_id: id,
                })
            }
            VersionOverride::Unmatched { requested } => {
                static SAID: std::sync::Once = std::sync::Once::new();
                let names: Vec<&str> = offered.iter().map(|(_, n)| n.as_str()).collect();
                SAID.call_once(|| {
                    tracing::warn!(
                        requested,
                        ?names,
                        "FSR: REVIVE_FSR_VERSION names no version the runtime offers; its own pick is made (said once)"
                    );
                });
                None
            }
            VersionOverride::None => None,
        }
    } else {
        None
    };
    let mut create = CreateUpscale {
        header: Header::new(ffx::CREATE_UPSCALE),
        flags: if library == ffx::Library::Amd && without_auto_exposure() {
            title.flags & !AUTO_EXPOSURE
        } else {
            title.flags
        },
        max_render: title.max_render,
        max_upscale: title.max_upscale,
        message: Some(message as Message),
    };
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the upscaler's FidelityFX context is made");
    let (mut context, result) = create_context_with_fallback(
        &mut create.header,
        &mut backend.header,
        version.is_some().then_some(&mut version_desc.header),
        override_desc.as_mut().map(|ov| &mut ov.header),
        requested,
        |ctx, header| {
            // SAFETY: the runtime's call with a chain of our descriptions, alive
            // for the call.
            unsafe { (api.create)(ctx, header, std::ptr::null()) }
        },
        |ctx| {
            // SAFETY: a non-null partial handle returned on a failed create.
            unsafe { (api.destroy)(ctx, std::ptr::null()) }
        },
    );
    memory("right after the upscaler's FidelityFX context is made");
    if result != ffx::OK || context.is_null() {
        return refused("the runtime refused it", result);
    }
    CREATED.fetch_add(1, Relaxed);
    let running = ffx::provider(library, &mut context);
    let reqs = ffx::upscale_resource_requirements(library, &mut context);
    apply_key_value_overrides(library, &mut context);
    tracing::info!(
        flags = format_args!("{:#x}", create.flags),
        title_flags = format_args!("{:#x}", title.flags),
        auto_exposure = create.flags & AUTO_EXPOSURE != 0,
        pre_exposure = if library == ffx::Library::Amd {
            pre_exposure_override()
        } else {
            None
        },
        max_render = format_args!("{}x{}", title.max_render[0], title.max_render[1]),
        max_upscale = format_args!("{}x{}", title.max_upscale[0], title.max_upscale[1]),
        headers = version.map_or("none".to_owned(), |v| format!("{}.{}.{}", v >> 22, (v >> 12) & 0x3FF, v & 0xFFF)),
        runs = running.as_deref().unwrap_or("?"),
        required_inputs = reqs.map(|(r, _)| format!("{r:#x}")),
        optional_inputs = reqs.map(|(_, o)| format!("{o:#x}")),
        "{name}: the title's upscaler context made"
    );
    *RUNNING[library as usize].lock().unwrap_or_else(|e| e.into_inner()) = running;
    let upscaler = Upscaler { handle: context, gap: true };
    (Context { runtime: Some(Arc::new(Runtime { library, context: Mutex::new(upscaler) })) }, ffx::OK)
}

/// `ffxQuery` on an FSR context: the jitter phase count, jitter offset and
/// memory queries passed to the runtime on its context, with no chain (each
/// is a header, plain values and out pointers into the title's memory).
/// None: not passed (no runtime context, or another query), for
/// [`crate::dlss::query`] to answer.
pub(crate) fn query(ctx: &Context, desc: *mut u8) -> Option<u32> {
    if ffx::device_removed() {
        return None;
    }
    let runtime = ctx.runtime.as_ref()?;
    let api = ffx::api(runtime.library)?;
    // SAFETY: the title's description, its header first.
    let kind = unsafe { desc.cast::<Header>().read_unaligned() }.kind;
    let size = match kind {
        ffx::QUERY_UPSCALE_JITTER_PHASE_COUNT => 0x20,
        ffx::QUERY_UPSCALE_JITTER_OFFSET => 0x28,
        ffx::QUERY_UPSCALE_GPU_MEMORY => 0x18,
        _ => return None,
    };
    let mut copy = [0u64; 5];
    // SAFETY: the title's description of `size` bytes, into ours of 40.
    unsafe { std::ptr::copy_nonoverlapping(desc.cast_const(), copy.as_mut_ptr().cast::<u8>(), size) };
    copy[1] = 0;
    let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the runtime's context and a description of the type it names.
    Some(unsafe { (api.query)(&mut context.handle, copy.as_mut_ptr().cast()) })
}

/// `FfxApiResourceState` bits as legacy D3D12 states (re-exported for tests/callers).
#[allow(dead_code)]
pub(crate) fn legacy_state(state: u32) -> u32 {
    ffx::legacy_state(state)
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result,
            "upscaler (FidelityFX): a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// What the card's time in a dispatch of `library`'s upscaler goes under
/// (`crate::cardzones`).
pub(crate) fn card_name(library: ffx::Library) -> &'static str {
    match library {
        ffx::Library::Amd => "layer: FSR upscaling",
        ffx::Library::Ditto => "layer: DittoSR upscaling",
    }
}

/// Stack-only missing-required-slot bitmask (`REQUIRED` + `OUTPUT`) so
/// `dispatch` performs zero heap allocations per frame.
#[inline]
fn missing_mask(present: [bool; RESOURCE_COUNT]) -> u8 {
    let mut mask = 0u8;
    for i in REQUIRED {
        if !present[i] {
            mask |= 1 << i;
        }
    }
    if !present[OUTPUT] {
        mask |= 1 << OUTPUT;
    }
    mask
}

/// Bitmask of the optional inputs (exposure 3, reactive 4, transparency 5) the
/// title names with an unsupported `FfxApiResourceState`: the dispatch runs
/// without them. Asked of every named one before its host copy is, so a write
/// or unknown bit beside the compute read, or a format alias, does not pass
/// unseen and a dropped input records no copy.
#[inline]
fn unsupported_optional_mask(states: [u32; RESOURCE_COUNT], is_named: [bool; RESOURCE_COUNT]) -> u8 {
    (3..=5)
        .filter(|&i| is_named[i] && ffx::texture_legacy_state(states[i]).is_none())
        .fold(0, |mask, i| mask | 1 << i)
}

/// Plan of resource state transitions required around an FSR dispatch,
/// computed entirely on the stack with zero heap allocations.
struct TransitionPlan {
    /// `(slot, from_legacy, to_legacy)` entries.
    entries: [(usize, u32, u32); RESOURCE_COUNT],
    len: usize,
    /// Bitmask of slots whose `FfxApiResource::state` should be updated to `needs(i)`.
    moved_mask: u8,
}

impl TransitionPlan {
    /// `has_host` is false for the slots of [`unsupported_optional_mask`].
    #[inline]
    fn compute(
        states: [u32; RESOURCE_COUNT],
        has_host: [bool; RESOURCE_COUNT],
        is_alias: [bool; RESOURCE_COUNT],
    ) -> Self {
        let mut plan = Self {
            entries: [(0, 0, 0); RESOURCE_COUNT],
            len: 0,
            moved_mask: 0,
        };
        for i in 0..RESOURCE_COUNT {
            if !has_host[i] {
                continue;
            }
            let need = if i == OUTPUT { ffx::STATE_UNORDERED_ACCESS } else { ffx::STATE_COMPUTE_READ };
            if states[i] & need != 0 {
                continue;
            }
            // Format aliases copy into an untracked placed texture in COMMON
            // during `input_resource`; do not transition them from the title's
            // producer layout.
            if is_alias[i] {
                plan.moved_mask |= 1 << i;
                continue;
            }
            plan.entries[plan.len] = (i, ffx::legacy_state(states[i]), ffx::legacy_state(need));
            plan.len += 1;
            plan.moved_mask |= 1 << i;
        }
        plan
    }

    #[inline]
    fn as_slice(&self) -> &[(usize, u32, u32)] {
        &self.entries[..self.len]
    }
}

/// Stack-allocated routing of [`TransitionPlan`] entries into batched scoped
/// Enhanced Barriers (`barriers::around`) vs legacy `title_transition`,
/// deduplicated by host `ID3D12Resource` pointer so a resource referenced by
/// multiple slots never emits duplicate barriers in a single `Barrier()` call.
struct BarrierRoute {
    batched: [(usize, u32); RESOURCE_COUNT],
    batched_len: usize,
    legacy: [(usize, u32, u32); RESOURCE_COUNT],
    legacy_len: usize,
}

impl BarrierRoute {
    /// `title_only(slot, from_layout)`: the host texture is not in the layout
    /// the title states, so only `title_transition` may move it.
    #[inline]
    fn from_plan(
        plan: &TransitionPlan,
        raw_handles: [usize; RESOURCE_COUNT],
        title_only: impl Fn(usize, u32) -> bool,
    ) -> Self {
        let mut route = Self {
            batched: [(0, 0); RESOURCE_COUNT],
            batched_len: 0,
            legacy: [(0, 0, 0); RESOURCE_COUNT],
            legacy_len: 0,
        };
        let mut seen_raw = [0usize; RESOURCE_COUNT];
        let mut seen_len = 0usize;
        for &(i, from, to) in plan.as_slice() {
            let from_layout = crate::barriers::state_layout(from);
            if i != OUTPUT && from_layout == crate::barriers::LAYOUT_SHADER_RESOURCE {
                // Enhanced Barriers use one `LAYOUT_SHADER_RESOURCE` for both
                // pixel and compute reads; no transition is needed.
                continue;
            }
            let raw = raw_handles[i];
            if raw != 0 {
                if seen_raw[..seen_len].contains(&raw) {
                    continue;
                }
                seen_raw[seen_len] = raw;
                seen_len += 1;
            }
            if i != OUTPUT
                && raw != 0
                && from_layout != crate::barriers::LAYOUT_COMMON
                && from_layout != crate::barriers::LAYOUT_UNDEFINED
                && !title_only(i, from_layout)
            {
                route.batched[route.batched_len] = (i, from_layout);
                route.batched_len += 1;
            } else {
                route.legacy[route.legacy_len] = (i, from, to);
                route.legacy_len += 1;
            }
        }
        route
    }

    #[inline]
    fn batched_slice(&self) -> &[(usize, u32)] {
        &self.batched[..self.batched_len]
    }

    #[inline]
    fn legacy_slice(&self) -> &[(usize, u32, u32)] {
        &self.legacy[..self.legacy_len]
    }
}

#[inline]
fn effective_dispatch_reset(ffx_reset: u8, force_reset: bool) -> bool {
    ffx_reset != 0 || force_reset
}

/// `ffxDispatch` on an FSR context: the title's description recorded by the
/// runtime into the title's host list where the dispatch stands, with the
/// host list and host resources in place of the title's (each described as
/// the host texture is, the runtime's views being made of it), and the
/// layer's sharpening ([`crate::sharpen`]; the title asks none).
pub(crate) fn dispatch(
    ctx: &Context,
    ctx_flags: u32,
    desc: *const u8,
    title_list: This,
    force_reset: bool,
) -> u32 {
    let _zone = vx_tracy::zone!("upscaler: FSR dispatch");
    // SAFETY: the title's description of this type.
    let title = unsafe { desc.cast::<DispatchUpscale>().read_unaligned() };
    let mut code = ffx::ERROR;
    let mut ran = false;
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        if ffx::device_removed() {
            if let Some(runtime) = &ctx.runtime {
                runtime.missed();
            }
            SKIPPED.fetch_add(1, Relaxed);
            crate::dlssfg::missed_upscale(Some(title_list));
            return;
        }
        let Some(runtime) = ctx.runtime.clone() else {
            SKIPPED.fetch_add(1, Relaxed);
            crate::dlssfg::missed_upscale(Some(title_list));
            return;
        };
        let Some(api) = ffx::api(runtime.library) else {
            runtime.missed();
            SKIPPED.fetch_add(1, Relaxed);
            crate::dlssfg::missed_upscale(Some(title_list));
            return;
        };
        // Time the dispatch as its own zone in the `REVIVE_CARD_TIMES` sums.
        crate::cardzones::own(list, "layer: upscaler (FSR)");
        let named = title.resources.map(|r| r.resource as This);
        let states = title.resources.map(|r| r.state);
        let dropped = unsupported_optional_mask(states, named.map(|n| !n.is_null()));
        if dropped != 0 {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Relaxed) {
                tracing::warn!(
                    mask = format_args!("{dropped:#x}"),
                    "FSR: skipped optional input(s) with unsupported FfxApiResourceState (said once)"
                );
            }
        }
        // Resolve host resources (including any format-alias copies) BEFORE
        // emitting state transitions (`VGLALALA/vodka-rdna` `20b03d55`) so
        // aliased inputs (e.g. reactive mask / motion vectors) are copied before
        // entering `COMPUTE_READ`. Zero heap allocations via fixed stack arrays.
        let mut host: [Option<&ID3D12Resource>; RESOURCE_COUNT] = [None; RESOURCE_COUNT];
        let mut is_alias = [false; RESOURCE_COUNT];
        for i in 0..RESOURCE_COUNT {
            if named[i].is_null() || dropped & (1 << i) != 0 {
                continue;
            }
            // The alias is looked up once, for the copy and for the plan.
            let source = crate::resource::alias_of(named[i]);
            is_alias[i] = source.is_some();
            host[i] = match i {
                OUTPUT => crate::dlss::output_resource(list, named[i]),
                _ => crate::dlss::resolved_input(list, named[i], source),
            };
        }
        let present = host.map(|h| h.is_some());
        let miss = missing_mask(present);
        if miss != 0 {
            runtime.missed();
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                let missing: Vec<usize> = (0..RESOURCE_COUNT).filter(|&i| miss & (1 << i) != 0).collect();
                tracing::warn!(
                    missing = ?missing,
                    "upscaler (FidelityFX): a dispatch recorded nothing; a resource the title named (by its place: colour 0, depth 1, \
                     motion vectors 2, output 6) has no host copy, and the output keeps what it had (said once; counted)"
                );
            }
            crate::dlssfg::missed_upscale(Some(title_list));
            return;
        }
        let plan = TransitionPlan::compute(states, present, is_alias);
        // Emit targeted batched Enhanced Barriers (`barriers::around` -> exact
        // layout sync/access, zero `SYNC_ALL / ACCESS_COMMON` full-GPU drains)
        // for standard input layout transitions (such as reactive & transparency
        // masks left in UAV layout), falling back to `title_transition` only
        // for uncommon/output/common transitions. Deduplicated by host resource.
        let raw_handles = host.map(|h| h.map_or(0, |r| r.as_raw() as usize));
        // A depth texture's unordered access is its twin's, and a texture of
        // the layer's own was moved by its use above (`HostList::own_use`): a
        // barrier out of the title's layout would be invalid on either.
        let route = BarrierRoute::from_plan(&plan, raw_handles, |i, from_layout| {
            (from_layout == crate::barriers::LAYOUT_UNORDERED_ACCESS && crate::resource::depth_and_unordered(named[i]))
                || crate::resource::host_copy(named[i]).is_some_and(|copy| copy.rest().is_some())
        });
        // Pack targeted barriers into inline stack arrays (zero heap allocations).
        let mut before_arr: [std::mem::MaybeUninit<crate::barriers::Texture>; RESOURCE_COUNT] =
            [const { std::mem::MaybeUninit::uninit() }; RESOURCE_COUNT];
        let mut after_arr: [std::mem::MaybeUninit<crate::barriers::Texture>; RESOURCE_COUNT] =
            [const { std::mem::MaybeUninit::uninit() }; RESOURCE_COUNT];
        let mut batch_len = 0usize;
        for &(i, from_layout) in route.batched_slice() {
            if let Some(h) = host[i] {
                let [b, a] = crate::barriers::around(
                    h,
                    crate::barriers::WHOLE,
                    from_layout,
                    crate::barriers::ACCESS_SHADER_RESOURCE,
                );
                before_arr[batch_len].write(b);
                after_arr[batch_len].write(a);
                batch_len += 1;
            }
        }
        if batch_len > 0 {
            // SAFETY: indices `0..batch_len` were initialized above.
            let slice = unsafe { std::slice::from_raw_parts_mut(before_arr.as_mut_ptr().cast(), batch_len) };
            if list.is_compute() {
                crate::barriers::sanitize_compute_textures(slice);
            }
            crate::barriers::record_textures7(&list.list7, slice);
        }
        for &(i, from, to) in route.legacy_slice() {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, from, to);
        }
        let mut d = title;
        d.header.next = std::ptr::null_mut();
        d.command_list = list.list.as_raw();
        for (i, resource) in d.resources.iter_mut().enumerate() {
            let need = if i == OUTPUT { ffx::STATE_UNORDERED_ACCESS } else { ffx::STATE_COMPUTE_READ };
            let stated = if (plan.moved_mask & (1 << i)) != 0 { need } else { title.resources[i].state };
            *resource = match host[i] {
                Some(h) => ffx::resource(h, stated),
                None => ffx::Resource::NONE,
            };
        }
        {
            static FIRST_DISPATCH: AtomicBool = AtomicBool::new(false);
            if !FIRST_DISPATCH.swap(true, Relaxed) {
                tracing::info!(
                    upscaler = runtime.library.name(),
                    render = format_args!("{}x{}", d.render[0], d.render[1]),
                    upscale = format_args!("{}x{}", d.upscale[0], d.upscale[1]),
                    exposure = d.resources[3].resource as usize != 0,
                    reactive = d.resources[4].resource as usize != 0,
                    reactive_fmt = d.resources[4].description.format,
                    reactive_state = format_args!("{:#x}", title.resources[4].state),
                    transparency = d.resources[5].resource as usize != 0,
                    transparency_fmt = d.resources[5].description.format,
                    pre_exposure = d.pre_exposure,
                    frame_ms = d.frame_ms,
                    moved_mask = format_args!("{:#x}", plan.moved_mask),
                    "FSR: first upscaler dispatch inputs audited"
                );
            }
        }
        let sharpness = crate::sharpen::strength();
        d.sharpen = u8::from(sharpness > 0.0);
        d.sharpness = sharpness;
        d.vectors_scale = sanitize_vectors_scale(d.vectors_scale);
        d.frame_ms = sanitize_frame_ms(d.frame_ms);
        d.pre_exposure = if runtime.library == ffx::Library::Amd {
            pre_exposure_override().unwrap_or_else(|| sanitize_pre_exposure(d.pre_exposure))
        } else {
            sanitize_pre_exposure(d.pre_exposure)
        };
        let requested_reset = effective_dispatch_reset(title.reset, force_reset);
        let motion_desc = d.resources[2].description;
        let motion_size = if motion_desc.width > 0 && motion_desc.height > 0 {
            [motion_desc.width, motion_desc.height]
        } else if ctx_flags & DISPLAY_RESOLUTION_MV != 0 {
            d.upscale
        } else {
            d.render
        };
        let effective_reset_pre = requested_reset || runtime.has_gap();
        publish_frame_params(
            d.render,
            motion_size,
            d.jitter,
            d.vectors_scale,
            ctx_flags & DEPTH_INVERTED != 0,
            effective_reset_pre,
        );
        if crate::native_denoiser::ffx_active() || crate::native_denoiser::mode().reports() {
            crate::rr::note_view(d.render);
        }
        crate::native_denoiser::on_dispatch(runtime.library.name(), d.render);
        crate::cardzones::own(list, card_name(runtime.library));
        let (result, reset) = {
            let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
            context.record(requested_reset, |handle, reset| {
                d.reset = u8::from(reset);
                // SAFETY: the runtime's context, an open host list and live host resources.
                unsafe { (api.dispatch)(handle, &d.header) }
            })
        };
        // Give the optional pass the title's original states before restoring
        // layouts. The rewritten FFX descriptions alone cannot prove them.
        if result == ffx::OK && runtime.library == ffx::Library::Amd && crate::mochi::enabled()
            && let (Some(output), Some(depth), Some(motion)) = (host[OUTPUT], host[1], host[2])
        {
            crate::mochi::record(list, crate::mochi::Pass {
                context: std::ptr::from_ref(ctx) as usize,
                target: named[OUTPUT],
                states: [states[1], states[2], states[OUTPUT]],
                inputs_aliased: is_alias[1] || is_alias[2],
                output,
                depth,
                motion,
                render: d.render,
                display: d.upscale,
                vector_scale: d.vectors_scale,
                pre_exposure: d.pre_exposure,
                flags: ctx_flags,
                reset,
            });
        }
        if batch_len > 0 {
            // SAFETY: indices `0..batch_len` were initialized above.
            let slice = unsafe { std::slice::from_raw_parts_mut(after_arr.as_mut_ptr().cast(), batch_len) };
            if list.is_compute() {
                crate::barriers::sanitize_compute_textures(slice);
            }
            crate::barriers::record_textures7(&list.list7, slice);
        }
        for &(i, from, to) in route.legacy_slice() {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, to, from);
        }
        // The runtime left the list in a state of its own.
        state.after_foreign(list);
        // The list's run needs the context: destroyed only after it.
        list.hold(Box::new(runtime.clone()));
        if result != ffx::OK {
            crate::dlssfg::missed_upscale(Some(title_list));
            once_failed("dispatching", result);
            crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
            return;
        }
        EVALUATED.fetch_add(1, Relaxed);
        code = ffx::OK;
        // The frame's depth, motion vectors and camera, for the frame
        // generated at its present.
        crate::dlssfg::dispatched(
            list,
            title_list,
            &crate::dlssfg::Dispatched {
                depth: named[1],
                vectors: named[2],
                depth_state: title.resources[1].state,
                vectors_state: title.resources[2].state,
                render: title.render,
                upscale: title.upscale,
                vectors_scale: sanitize_vectors_scale(title.vectors_scale),
                jitter: title.jitter,
                reset,
                planes: title.planes,
                fov: title.fov,
                meters: title.meters,
                depth_inverted: ctx_flags & DEPTH_INVERTED != 0,
                depth_infinite: ctx_flags & DEPTH_INFINITE != 0,
                vectors_jittered: ctx_flags & MV_JITTERED != 0,
                vectors_at_output: ctx_flags & DISPLAY_RESOLUTION_MV != 0,
            },
        );
        crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
    });
    if !ran {
        if let Some(runtime) = &ctx.runtime {
            runtime.missed();
        }
        crate::dlssfg::missed_upscale(None);
        SKIPPED.fetch_add(1, Relaxed);
    }
    code
}

/// The FSR part of the upscaler's report line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "FidelityFX (FSR, DittoSR) {:.2} dispatched, {:.2} failed, {:.2} with nothing recorded (no host list, resource or context); since \
         the start {} contexts made, {} destroyed, {} refused",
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

    fn walk_kinds(head: *const Header) -> Vec<u64> {
        let mut kinds = Vec::new();
        let mut cur = head;
        while !cur.is_null() {
            // SAFETY: test-local chain of valid Header structs.
            let h = unsafe { &*cur };
            kinds.push(h.kind);
            cur = h.next;
        }
        kinds
    }

    #[test]
    fn auto_exposure_override_only_disables_explicitly() {
        assert!(!parse_without_auto_exposure(None));
        assert!(!parse_without_auto_exposure(Some("1")));
        assert!(!parse_without_auto_exposure(Some("on")));
        assert!(!parse_without_auto_exposure(Some(" true ")));
        assert!(parse_without_auto_exposure(Some("0")));
        assert!(parse_without_auto_exposure(Some(" off ")));
        assert!(parse_without_auto_exposure(Some("FALSE")));
        assert!(parse_without_auto_exposure(Some("no")));
    }

    #[test]
    fn pre_exposure_override_accepts_only_positive_finite_floats() {
        assert_eq!(parse_pre_exposure(None), None);
        assert_eq!(parse_pre_exposure(Some("0.25")), Some(0.25));
        assert_eq!(parse_pre_exposure(Some(" 1.0 ")), Some(1.0));
        assert_eq!(parse_pre_exposure(Some("0")), None);
        assert_eq!(parse_pre_exposure(Some("-0.25")), None);
        assert_eq!(parse_pre_exposure(Some("NaN")), None);
        assert_eq!(parse_pre_exposure(Some("inf")), None);
        assert_eq!(parse_pre_exposure(Some("invalid")), None);
    }

    #[test]
    fn dispatch_scalars_sanitize_bad_inputs() {
        assert_eq!(sanitize_pre_exposure(0.0), 1.0);
        assert_eq!(sanitize_pre_exposure(-2.0), 1.0);
        assert_eq!(sanitize_pre_exposure(f32::NAN), 1.0);
        assert_eq!(sanitize_pre_exposure(f32::INFINITY), 1.0);
        assert_eq!(sanitize_pre_exposure(0.5), 0.5);
        assert_eq!(sanitize_frame_ms(0.0), 16.667);
        assert_eq!(sanitize_frame_ms(-5.0), 16.667);
        assert_eq!(sanitize_frame_ms(f32::NAN), 16.667);
        assert_eq!(sanitize_frame_ms(16.0), 16.0);
        assert_eq!(sanitize_frame_ms(999.0), 250.0);
        assert_eq!(sanitize_vectors_scale([0.0, f32::NAN]), [1.0, 1.0]);
        assert_eq!(sanitize_vectors_scale([-2560.0, -1440.0]), [-2560.0, -1440.0]);
    }

    #[test]
    fn history_gap_forces_reset_until_dispatch_succeeds() {
        let mut u = Upscaler { handle: std::ptr::null_mut(), gap: false };
        let (res, reset) = u.record(false, |_, r| {
            assert!(!r);
            ffx::OK
        });
        assert_eq!((res, reset), (ffx::OK, false));
        // Simulate a failed dispatch -> sets gap=true.
        let (res, reset) = u.record(false, |_, r| {
            assert!(!r);
            ffx::ERROR
        });
        assert_eq!((res, reset), (ffx::ERROR, false));
        assert!(u.gap);
        // Next dispatch fails again -> still resets, stays gapped.
        let (res, reset) = u.record(false, |_, r| {
            assert!(r);
            ffx::ERROR
        });
        assert_eq!((res, reset), (ffx::ERROR, true));
        assert!(u.gap);
        // Succeeds -> consumes reset and clears gap.
        let (res, reset) = u.record(false, |_, r| {
            assert!(r);
            ffx::OK
        });
        assert_eq!((res, reset), (ffx::OK, true));
        assert!(!u.gap);
        // Subsequent dispatch runs cleanly without reset.
        let (res, reset) = u.record(false, |_, r| {
            assert!(!r);
            ffx::OK
        });
        assert_eq!((res, reset), (ffx::OK, false));
        // Engine camera-cut reset forces reset even when title.reset == 0 and gap is false.
        assert!(!effective_dispatch_reset(0, false));
        assert!(effective_dispatch_reset(1, false));
        assert!(effective_dispatch_reset(0, true));
        let (res, reset) = u.record(effective_dispatch_reset(0, true), |_, r| {
            assert!(r);
            ffx::OK
        });
        assert_eq!((res, reset), (ffx::OK, true));
    }

    #[test]
    fn unsupported_optional_states_are_dropped_despite_a_compute_read_bit() {
        const READ: u32 = ffx::STATE_COMPUTE_READ;
        let mask = |states: [u32; 3], named: [bool; 3]| {
            let mut all = [0; RESOURCE_COUNT];
            let mut is_named = [true; RESOURCE_COUNT];
            all[3..6].copy_from_slice(&states);
            is_named[3..6].copy_from_slice(&named);
            // (The states of 0 in the required slots are never judged here.)
            unsupported_optional_mask(all, is_named)
        };
        // Compute read beside a write, common, unknown or no-texture bit.
        for bad in [0, READ | 1 << 1, READ | 1 << 0, READ | 1 << 5, READ | 1 << 6, READ | 1 << 8, READ | 1 << 9, READ | 1 << 31] {
            assert_eq!(mask([READ, bad, READ], [true; 3]), 1 << 4, "{bad:#x}");
            assert_eq!(mask([bad; 3], [true; 3]), 0b0011_1000, "{bad:#x}");
            // One the title does not name has no state to judge.
            assert_eq!(mask([bad; 3], [false; 3]), 0, "{bad:#x}");
        }
        // Reads combine, and lone write layouts are moved by the plan.
        for good in [READ, READ | 1 << 3, READ | 1 << 4, 1 << 3, 1 << 0, 1 << 1, 1 << 5, 1 << 8, 1 << 9] {
            assert_eq!(mask([good; 3], [true; 3]), 0, "{good:#x}");
        }
    }

    #[test]
    fn transition_plan_skips_aliases_and_dropped_optional_inputs() {
        // Color(0), Depth(1), MV(2) already in COMPUTE_READ; Exposure(3) null;
        // Reactive(4) in UAV (1<<1); Transparency(5) malformed (0), so dropped
        // before it has a host copy; Output(6) in UAV.
        let states = [
            ffx::STATE_COMPUTE_READ,
            ffx::STATE_COMPUTE_READ,
            ffx::STATE_COMPUTE_READ,
            0,
            ffx::STATE_UNORDERED_ACCESS,
            0,
            ffx::STATE_UNORDERED_ACCESS,
        ];
        let is_named = [true, true, true, false, true, true, true];
        let dropped = unsupported_optional_mask(states, is_named);
        assert_eq!(dropped, 1 << 5);
        let has_host = std::array::from_fn(|i| is_named[i] && dropped & (1 << i) == 0);
        let is_alias = [false; RESOURCE_COUNT];
        let plan = TransitionPlan::compute(states, has_host, is_alias);
        assert_eq!(plan.as_slice(), &[(4, 0x8, 0x40)]);
        assert_eq!(plan.moved_mask, 1 << 4);

        // If reactive (slot 4) is a format alias, do not emit title_transition.
        let mut aliased = [false; RESOURCE_COUNT];
        aliased[4] = true;
        let plan2 = TransitionPlan::compute(states, has_host, aliased);
        assert!(plan2.as_slice().is_empty());
        assert_eq!(plan2.moved_mask, 1 << 4);
    }

    #[test]
    fn barrier_route_deduplicates_shared_resources_and_skips_shader_resource() {
        // Slot 0 in PIXEL_READ (1<<3 -> 0x80 -> LAYOUT_SHADER_RESOURCE, skip);
        // Slots 4 & 5 both in UAV pointing to the SAME host resource (0x4000 -> dedup to 1);
        // Slot 3 in COMMON (1<<0 -> 0 -> legacy fallback);
        // Slot 6 (OUTPUT) in PIXEL_READ (1<<3 -> must NOT skip: goes to legacy fallback).
        let states = [
            1 << 3,                       // PIXEL_READ -> LAYOUT_SHADER_RESOURCE
            ffx::STATE_COMPUTE_READ,      // already ready
            ffx::STATE_COMPUTE_READ,      // already ready
            1 << 0,                       // COMMON -> legacy fallback
            ffx::STATE_UNORDERED_ACCESS,  // UAV -> batched
            ffx::STATE_UNORDERED_ACCESS,  // UAV -> same raw handle as slot 4 -> deduped
            1 << 3,                       // OUTPUT in PIXEL_READ -> legacy fallback
        ];
        let has_host = [true; RESOURCE_COUNT];
        let is_alias = [false; RESOURCE_COUNT];
        let plan = TransitionPlan::compute(states, has_host, is_alias);
        let raws = [0x1000, 0x2000, 0x3000, 0x3500, 0x4000, 0x4000, 0x6000];
        let route = BarrierRoute::from_plan(&plan, raws, |_, _| false);
        assert_eq!(route.batched_slice(), &[(4, crate::barriers::LAYOUT_UNORDERED_ACCESS)]);
        assert_eq!(route.legacy_slice(), &[(3, 0, 0x40), (6, 0x80, 0x8)]);
    }

    #[test]
    fn barrier_route_leaves_untracked_layouts_to_title_transition() {
        // Depth (1) in UAV is its twin's; reactive (4) is the layer's own
        // texture; transparency (5) is an ordinary one.
        let mut states = [ffx::STATE_COMPUTE_READ; RESOURCE_COUNT];
        for i in [1, 4, 5, OUTPUT] {
            states[i] = ffx::STATE_UNORDERED_ACCESS;
        }
        let plan = TransitionPlan::compute(states, [true; RESOURCE_COUNT], [false; RESOURCE_COUNT]);
        let raws = std::array::from_fn(|i| 0x1000 * (i + 1));
        let route = BarrierRoute::from_plan(&plan, raws, |i, from| {
            assert_eq!(from, crate::barriers::LAYOUT_UNORDERED_ACCESS);
            matches!(i, 1 | 4)
        });
        assert_eq!(route.batched_slice(), &[(5, crate::barriers::LAYOUT_UNORDERED_ACCESS)]);
        assert_eq!(route.legacy_slice(), &[(1, 0x8, 0x40), (4, 0x8, 0x40)]);
        // The runtime is still told that all three are readable.
        assert_eq!(plan.moved_mask, 1 << 1 | 1 << 4 | 1 << 5);
    }

    #[test]
    fn create_context_retries_unpinned_and_cleans_partial_handle() {
        let partial = 0xDEAD_0001usize as ffx::Context;
        let good = 0x1234usize as ffx::Context;
        let mut create = Header::new(ffx::CREATE_UPSCALE);
        let mut backend = Header::new(ffx::CREATE_BACKEND_DX12);
        let mut version = Header::new(ffx::CREATE_UPSCALE_VERSION);
        let mut ov = Header::new(ffx::OVERRIDE_VERSION);
        let mut calls = Vec::new();
        let mut destroyed = Vec::new();
        let (ctx, res) = create_context_with_fallback(
            &mut create,
            &mut backend,
            Some(&mut version),
            Some(&mut ov),
            "4",
            |out, head| {
                let kinds = walk_kinds(head);
                let pinned = kinds.contains(&ffx::OVERRIDE_VERSION);
                calls.push(kinds);
                if pinned {
                    *out = partial;
                    ffx::NO_PROVIDER
                } else {
                    *out = good;
                    ffx::OK
                }
            },
            |ctx| {
                destroyed.push(*ctx);
                ffx::OK
            },
        );
        assert_eq!((ctx, res), (good, ffx::OK));
        assert_eq!(destroyed, vec![partial]);
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0],
            vec![ffx::CREATE_UPSCALE, ffx::CREATE_BACKEND_DX12, ffx::CREATE_UPSCALE_VERSION, ffx::OVERRIDE_VERSION]
        );
        assert_eq!(calls[1], vec![ffx::CREATE_UPSCALE, ffx::CREATE_BACKEND_DX12, ffx::CREATE_UPSCALE_VERSION]);
    }

    #[test]
    fn version_override_picks_highest_semver_and_gates_to_amd() {
        let offered = vec![
            (1, "3.1.5".to_owned()),
            (2, "3.1.6".to_owned()),
            (3, "4.1.2".to_owned()),
            (4, "4.0.1".to_owned()),
        ];
        assert_eq!(
            resolve_version_override(ffx::Library::Amd, Some("3"), &offered),
            VersionOverride::Matched { id: 2, selected: "3.1.6" }
        );
        assert_eq!(
            resolve_version_override(ffx::Library::Amd, Some("4"), &offered),
            VersionOverride::Matched { id: 3, selected: "4.1.2" }
        );
        assert_eq!(
            resolve_version_override(ffx::Library::Ditto, Some("4"), &offered),
            VersionOverride::None
        );
        assert_eq!(
            resolve_version_override(ffx::Library::Amd, Some("9"), &offered),
            VersionOverride::Unmatched { requested: "9" }
        );
    }

    #[test]
    fn frame_params_publish_updates_fields_and_increments_reset_epoch_on_resets() {
        set_frame_params_for_test(None);
        assert_eq!(latest_frame_params(), None);

        // Initial dispatch after context creation has `effective_reset = true` -> epoch 1.
        let p1 = publish_frame_params([1706, 960], [2560, 1440], [0.25, -0.125], [-1706.0, -960.0], true, true);
        assert_eq!(
            p1,
            FsrFrameParams {
                render: [1706, 960],
                motion_size: [2560, 1440],
                jitter: [0.25, -0.125],
                mv_scale: [-1706.0, -960.0],
                depth_inverted: true,
                reset_epoch: 1,
            }
        );
        assert_eq!(latest_frame_params(), Some(p1));

        // Steady-state frame (`effective_reset = false`) updates jitter/sizes without bumping `reset_epoch`.
        let p2 = publish_frame_params([1706, 960], [2560, 1440], [-0.25, 0.375], [-1706.0, -960.0], true, false);
        assert_eq!(p2.reset_epoch, 1);
        assert_eq!(p2.jitter, [-0.25, 0.375]);
        assert_eq!(latest_frame_params(), Some(p2));

        // Camera cut / history reset (`effective_reset = true`) increments `reset_epoch` to 2.
        let p3 = publish_frame_params([1920, 1080], [1920, 1080], [0.0, 0.0], [1.0, 1.0], false, true);
        assert_eq!(p3.reset_epoch, 2);
        assert_eq!(p3.render, [1920, 1080]);
        assert_eq!(p3.motion_size, [1920, 1080]);
        assert!(!p3.depth_inverted);
        assert_eq!(latest_frame_params(), Some(p3));

        // Test override helper syncs both `latest` and `reset_epoch`.
        let injected = FsrFrameParams {
            render: [1280, 720],
            motion_size: [1280, 720],
            jitter: [0.1, -0.1],
            mv_scale: [-1280.0, -720.0],
            depth_inverted: true,
            reset_epoch: 41,
        };
        set_frame_params_for_test(Some(injected));
        assert_eq!(latest_frame_params(), Some(injected));
        let p4 = publish_frame_params([1280, 720], [1280, 720], [0.2, -0.2], [-1280.0, -720.0], true, true);
        assert_eq!(p4.reset_epoch, 42);

        set_frame_params_for_test(None);
        assert_eq!(latest_frame_params(), None);
    }

    #[test]
    fn benchmark_zero_alloc_dispatch_plan_vs_legacy_vecs() {
        let states = [
            ffx::STATE_COMPUTE_READ,
            ffx::STATE_COMPUTE_READ,
            ffx::STATE_COMPUTE_READ,
            ffx::STATE_COMPUTE_READ,
            ffx::STATE_UNORDERED_ACCESS,
            ffx::STATE_UNORDERED_ACCESS,
            ffx::STATE_UNORDERED_ACCESS,
        ];
        let has_host = [true, true, true, false, true, true, true];
        let is_alias = [false; RESOURCE_COUNT];
        let iters = 200_000u32;

        // Baseline: 3 Vec allocations per dispatch (original origin/main pattern).
        let t_old = std::time::Instant::now();
        let mut sink_old = 0usize;
        for _ in 0..iters {
            let needs = |i: usize| if i == OUTPUT { ffx::STATE_UNORDERED_ACCESS } else { ffx::STATE_COMPUTE_READ };
            let moved: Vec<(usize, u32, u32)> = (0..RESOURCE_COUNT)
                .filter(|&i| has_host[i] && states[i] & needs(i) == 0)
                .map(|i| (i, ffx::legacy_state(states[i]), ffx::legacy_state(needs(i))))
                .collect();
            let host: Vec<bool> = has_host.into_iter().collect();
            let missing: Vec<usize> = REQUIRED.into_iter().chain([OUTPUT]).filter(|&i| !host[i]).collect();
            sink_old = sink_old.wrapping_add(moved.len() + missing.len());
        }
        let d_old = t_old.elapsed();

        // New: zero-allocation stack TransitionPlan + missing_mask.
        let t_new = std::time::Instant::now();
        let mut sink_new = 0usize;
        for _ in 0..iters {
            let plan = TransitionPlan::compute(states, has_host, is_alias);
            let miss = missing_mask(has_host);
            sink_new = sink_new.wrapping_add(plan.len + usize::from(miss));
        }
        let d_new = t_new.elapsed();

        assert_eq!(sink_old, sink_new);
        let old_ns = d_old.as_nanos() as f64 / f64::from(iters);
        let new_ns = d_new.as_nanos() as f64 / f64::from(iters);
        eprintln!(
            "[bench] fsr::dispatch prep ({iters} iters): legacy 3-Vec={old_ns:.1} ns vs zero-alloc stack={new_ns:.1} ns ({:.2}x faster)",
            old_ns / new_ns.max(0.01)
        );
    }

    #[test]
    fn benchmark_batched_scoped_barriers_vs_legacy_sync_all_on_gpu() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;

        let Some(host) = crate::host::host() else {
            return;
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 2560,
            Height: 1440,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        // SAFETY: temporary committed textures, query heap, readback buffer, and fence on live D3D12 device.
        unsafe {
            let mut t0: Option<ID3D12Resource> = None;
            let mut t1: Option<ID3D12Resource> = None;
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &tex_desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None, &mut t0)
                .unwrap();
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &tex_desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None, &mut t1)
                .unwrap();
            let (t0, t1) = (t0.unwrap(), t1.unwrap());

            let mut query_heap: Option<ID3D12QueryHeap> = None;
            host.device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 },
                    &mut query_heap,
                )
                .unwrap();
            let query_heap = query_heap.unwrap();
            let rb_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let mut readback: Option<ID3D12Resource> = None;
            host.device
                .CreateCommittedResource(
                    &rb_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 16,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_UNKNOWN,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )
                .unwrap();
            let readback = readback.unwrap();
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let (_, freq) = host.queue_clock(crate::queues::GRAPHICS).unwrap_or((0, 1));
            let mut fence_val = 0u64;

            let [mut b0_scoped, mut a0_scoped] = crate::barriers::around(
                &t0,
                crate::barriers::WHOLE,
                crate::barriers::LAYOUT_UNORDERED_ACCESS,
                crate::barriers::ACCESS_SHADER_RESOURCE,
            );
            let [mut b1_scoped, mut a1_scoped] = crate::barriers::around(
                &t1,
                crate::barriers::WHOLE,
                crate::barriers::LAYOUT_UNORDERED_ACCESS,
                crate::barriers::ACCESS_SHADER_RESOURCE,
            );
            let before_scoped = [b0_scoped, b1_scoped];
            let after_scoped = [a0_scoped, a1_scoped];

            // Legacy `title_transition` pattern: `SYNC_ALL / ACCESS_COMMON`, 1 barrier call per resource.
            b0_scoped.sync = [crate::barriers::SYNC_ALL, crate::barriers::SYNC_ALL];
            b0_scoped.access = [crate::barriers::ACCESS_COMMON, crate::barriers::ACCESS_COMMON];
            b1_scoped.sync = [crate::barriers::SYNC_ALL, crate::barriers::SYNC_ALL];
            b1_scoped.access = [crate::barriers::ACCESS_COMMON, crate::barriers::ACCESS_COMMON];
            a0_scoped.sync = [crate::barriers::SYNC_ALL, crate::barriers::SYNC_ALL];
            a0_scoped.access = [crate::barriers::ACCESS_COMMON, crate::barriers::ACCESS_COMMON];
            a1_scoped.sync = [crate::barriers::SYNC_ALL, crate::barriers::SYNC_ALL];
            a1_scoped.access = [crate::barriers::ACCESS_COMMON, crate::barriers::ACCESS_COMMON];

            const PAIRS: u32 = 128;
            const RUNS: u32 = 8;

            let mut measure = |scoped: bool| -> (f64, f64) {
                let mut cpu_ns_sum = 0.0f64;
                let mut gpu_us_sum = 0.0f64;
                for run in 0..=RUNS {
                    let list = host.new_list().unwrap();
                    list.list.EndQuery(&query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                    let t_cpu = std::time::Instant::now();
                    for _ in 0..PAIRS {
                        if scoped {
                            crate::barriers::record_textures7(&list.list7, &before_scoped);
                            crate::barriers::record_textures7(&list.list7, &after_scoped);
                        } else {
                            crate::barriers::record_textures7(&list.list7, &[b0_scoped]);
                            crate::barriers::record_textures7(&list.list7, &[b1_scoped]);
                            crate::barriers::record_textures7(&list.list7, &[a0_scoped]);
                            crate::barriers::record_textures7(&list.list7, &[a1_scoped]);
                        }
                    }
                    let cpu_ns = t_cpu.elapsed().as_nanos() as f64 / f64::from(PAIRS);
                    list.list.EndQuery(&query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                    list.list.ResolveQueryData(&query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &readback, 0);
                    list.close();
                    fence_val += 1;
                    host.run_own(&list.list, &fence, fence_val).unwrap();
                    while fence.GetCompletedValue() < fence_val {
                        std::thread::yield_now();
                    }
                    list.release();
                    if run > 0 {
                        cpu_ns_sum += cpu_ns;
                        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                        readback.Map(0, None, Some(&mut ptr)).unwrap();
                        let ts = std::slice::from_raw_parts(ptr.cast::<u64>(), 2);
                        let dt = ts[1].saturating_sub(ts[0]);
                        gpu_us_sum += (dt as f64) * 1e6 / (freq.max(1) as f64) / f64::from(PAIRS);
                        readback.Unmap(0, None);
                    }
                }
                (cpu_ns_sum / f64::from(RUNS), gpu_us_sum / f64::from(RUNS))
            };

            let (legacy_cpu, legacy_gpu) = measure(false);
            let (scoped_cpu, scoped_gpu) = measure(true);
            eprintln!(
                "[bench] fsr::dispatch barriers (2 textures UAV<->SRV on host GPU): legacy per-res SYNC_ALL cpu={legacy_cpu:.0} ns gpu={legacy_gpu:.2} us vs batched scoped cpu={scoped_cpu:.0} ns ({:.2}x faster) gpu={scoped_gpu:.2} us ({:.2}x faster)",
                legacy_cpu / scoped_cpu.max(1.0),
                legacy_gpu / scoped_gpu.max(0.001)
            );
        }
    }
}
