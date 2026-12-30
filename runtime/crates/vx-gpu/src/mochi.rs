//! Optional native Mochi pass on the resolved FSR/XeSS image. The VNR 2
//! layout, flag meanings and fence contract follow the public interoperability
//! example in JaxeMaster/Jaxe 12b52233 (crates/jaxe-gpu/src/nr.rs), which
//! documents the vodka-rdna bridge to mochizuki0323's renderer. No proxy,
//! model, SDK or bridge is distributed here.

use std::ffi::{CStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Once, OnceLock};

use parking_lot::Mutex;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ID3D12Resource,
};
use windows::core::Interface;

use crate::amdgen::AmdGen;
use crate::host::HostList;
use crate::object::This;

const DLL: &str = "vodka_nr.dll";
const ABI: u32 = 2;
const HDR: u32 = 1;
const REVERSE_Z: u32 = 2;
const RESET: u32 = 4;
const AUTO_EXPOSURE: u32 = 8;

#[repr(C)]
struct Frame {
    size: u32,
    flags: u32,
    commands: *mut c_void,
    output: *mut c_void,
    depth: *mut c_void,
    motion: *mut c_void,
    exposure: *mut c_void,
    display_size: [u32; 2],
    motion_size: [u32; 2],
    depth_size: [u32; 2],
    motion_to_uv: [f32; 2],
    pre_exposure: f32,
    reuse_frames: u32,
    scale: f32,
    reserved: u32,
}

const _: () = {
    assert!(size_of::<Frame>() == 96);
    assert!(std::mem::offset_of!(Frame, display_size) == 48);
    assert!(std::mem::offset_of!(Frame, motion_to_uv) == 72);
    assert!(std::mem::offset_of!(Frame, scale) == 88);
};

struct Module(usize);

impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: owns a LoadLibraryExW reference. A successful load stays
        // in API for the life of the process, including list retirement.
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0 as _) };
    }
}

struct Api {
    _module: Module,
    record: unsafe extern "C" fn(*const Frame, *mut u64) -> u32,
    done: unsafe extern "C" fn(u64),
    release: unsafe extern "C" fn() -> u32,
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();
static FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();

pub(crate) fn enabled() -> bool {
    FOLDER
        .get_or_init(|| {
            std::env::var_os("REVIVE_MOCHI_PATH")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
        })
        .is_some()
}

fn library(dir: &Path) -> Result<PathBuf, String> {
    if !dir.is_absolute() {
        return Err("REVIVE_MOCHI_PATH must name an absolute directory".into());
    }
    let path = dir.join(DLL);
    if !path.is_file() {
        return Err(format!("missing {DLL}"));
    }
    let models = dir.join("dlssnr-amd");
    if !["CC_SMALL_FP8.bin", "CC_SILVER_AARDWOLD.bin"]
        .iter()
        .any(|model| {
            models
                .join(model)
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() > 0)
        })
    {
        return Err("missing model in dlssnr-amd".into());
    }
    Ok(path)
}

fn load(dir: &Path) -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    };
    let host = crate::host::host().ok_or("no D3D12 device")?;
    if crate::host::on_wine()
        || !host.is_amd()
        || !matches!(host.amd_generation(), Some(AmdGen::Rdna3 | AmdGen::Rdna4))
    {
        return Err("requires a supported RX 7000 or 9000 on Windows".into());
    }
    let path = library(dir)?;
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: absolute, explicitly requested path. Dependencies are resolved
    // only in the bridge directory and System32.
    let module = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let module = Module(module as usize);
    let symbol = |name: &CStr| {
        // SAFETY: the module is alive and name is terminated.
        unsafe { GetProcAddress(module.0 as _, name.as_ptr().cast()) }
            .map(|p| p as usize)
            .ok_or_else(|| format!("missing {}", name.to_string_lossy()))
    };
    // SAFETY: verify the bridge version before calling any ABI-specific export.
    let version = unsafe {
        std::mem::transmute::<usize, unsafe extern "C" fn() -> u32>(symbol(c"vnr_abi")?)()
    };
    if version != ABI {
        return Err(format!("unsupported VNR ABI {version}, expected {ABI}"));
    }
    // SAFETY: the VNR 2 entry points use the C layout checked above. Resolve
    // all functions before giving the bridge the live host device.
    unsafe {
        let create = std::mem::transmute::<usize, unsafe extern "C" fn(*mut c_void) -> u32>(
            symbol(c"vnr_create")?,
        );
        let api = Api {
            record: std::mem::transmute::<usize, unsafe extern "C" fn(*const Frame, *mut u64) -> u32>(
                symbol(c"vnr_record")?,
            ),
            done: std::mem::transmute::<usize, unsafe extern "C" fn(u64)>(symbol(
                c"vnr_frame_done",
            )?),
            release: std::mem::transmute::<usize, unsafe extern "C" fn() -> u32>(symbol(
                c"vnr_release",
            )?),
            _module: module,
        };
        let code = create(host.device.as_raw());
        if code != 0 {
            return Err(format!("device initialization failed ({code})"));
        }
        Ok(api)
    }
}

fn ready() -> Option<&'static Api> {
    static START: Once = Once::new();
    let dir = FOLDER.get()?.as_ref()?;
    START.call_once(|| {
        let task = move || {
            let result = load(dir);
            if let Err(why) = &result {
                tracing::warn!(why, "Mochi unavailable, keeping ordinary upscaling");
            }
            let _ = API.set(result);
        };
        if let Err(error) = std::thread::Builder::new()
            .name("Mochi loader".into())
            .spawn(task)
        {
            tracing::warn!(%error, "Mochi loader could not start");
        }
    });
    API.get()?.as_ref().ok()
}

pub(crate) struct Pass<'a> {
    pub context: usize,
    pub target: This,
    /// Original FFX declarations for depth, motion and output.
    pub states: [u32; 3],
    pub inputs_aliased: bool,
    pub output: &'a ID3D12Resource,
    pub depth: &'a ID3D12Resource,
    pub motion: &'a ID3D12Resource,
    pub render: [u32; 2],
    pub display: [u32; 2],
    pub vector_scale: [f32; 2],
    pub pre_exposure: f32,
    pub flags: u32,
    pub reset: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Geometry {
    render: [u32; 2],
    display: [u32; 2],
    flags: u32,
}

impl Geometry {
    fn frame(self, scale: [f32; 2], exposure: f32, reset: bool) -> Option<Frame> {
        if self.render.contains(&0) || self.display.contains(&0) {
            return None;
        }
        // FFX high-resolution motion vectors are in display pixels. The
        // bridge expects normalized UVs and keeps the original sign.
        let motion_size = if self.flags & 2 != 0 {
            self.display
        } else {
            self.render
        };
        let normalize = |axis: usize| {
            let v = scale[axis];
            (if v.is_finite() && v != 0.0 { v } else { 1.0 }) / motion_size[axis] as f32
        };
        // Keep 4K output in place, but evaluate the network at half size.
        let scale = (1080.0 / self.display[1] as f32)
            .min(1920.0 / self.display[0] as f32)
            .clamp(0.5, 1.0);
        let mut flags = AUTO_EXPOSURE;
        if self.flags & 1 != 0 {
            flags |= HDR;
        }
        if self.flags & 8 != 0 {
            flags |= REVERSE_Z;
        }
        if reset {
            flags |= RESET;
        }
        Some(Frame {
            size: size_of::<Frame>() as u32,
            flags,
            commands: std::ptr::null_mut(),
            output: std::ptr::null_mut(),
            depth: std::ptr::null_mut(),
            motion: std::ptr::null_mut(),
            // Avoid taking ownership of a title exposure texture whose layout
            // varies by upscaler. The bridge computes its own auto exposure.
            exposure: std::ptr::null_mut(),
            display_size: self.display,
            motion_size,
            depth_size: self.render,
            motion_to_uv: [normalize(0), normalize(1)],
            pre_exposure: if exposure.is_finite() && exposure > 0.0 {
                exposure
            } else {
                1.0
            },
            reuse_frames: 0,
            scale,
            reserved: 0,
        })
    }
}

const MAX_ERRORS: u32 = 8;
// The title's submit thread counts the frames, not the thread recording the
// upscale. Two upscales in a row can find the count unchanged or two ahead,
// with no frame lost between them.
const MAX_FRAME_STEP: u64 = 2;
struct History {
    previous: Option<Geometry>,
    context: usize,
    frame: u64,
    errors: u32,
}

impl History {
    fn missed(&mut self) {
        self.previous = None;
    }

    fn follows(&self, geometry: Geometry, context: usize, frame: u64) -> bool {
        self.previous == Some(geometry)
            && self.context == context
            && frame
                .checked_sub(self.frame)
                .is_some_and(|step| step <= MAX_FRAME_STEP)
    }

    fn finish(&mut self, geometry: Geometry, result: u32) {
        self.previous = (result == 0).then_some(geometry);
        // 1 means the asynchronous model build is still in progress.
        self.errors = if result <= 1 {
            0
        } else {
            self.errors.saturating_add(1)
        };
    }
}

static HISTORY: Mutex<History> = Mutex::new(History {
    previous: None,
    context: 0,
    frame: 0,
    errors: 0,
});

// A reset may precede the final frame's fence. Do not start a new pass
// while the old session is draining. The retirement path must never take
// HISTORY, since it can already hold a list lock needed by record().
type Release = unsafe extern "C" fn() -> u32;
static DRAIN: Mutex<Option<Release>> = Mutex::new(None);

fn draining(request: Option<Release>) -> bool {
    let mut pending = DRAIN.lock();
    let Some(release) = request.or(*pending) else {
        return false;
    };
    // SAFETY: all requests come from the resident bridge. It reports busy
    // while it has outstanding frame tickets and accepts a retry after done.
    *pending = (unsafe { release() } != 0).then_some(release);
    pending.is_some()
}

pub(crate) fn reset() {
    if let Some(Ok(api)) = API.get() {
        let mut history = HISTORY.lock();
        if history.errors < MAX_ERRORS {
            history.previous = None;
            draining(Some(api.release));
        }
    }
}

// A bridge ticket can be returned on waiting and failed calls too. Defer it
// until the list is retired or discarded, independently of the recording lock.
struct Ticket {
    token: u64,
    done: unsafe extern "C" fn(u64),
}

impl Drop for Ticket {
    fn drop(&mut self) {
        // SAFETY: one owner per nonzero token, module held by API.
        unsafe { (self.done)(self.token) };
        draining(None);
    }
}

fn covers(desc: D3D12_RESOURCE_DESC, size: [u32; 2]) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.SampleDesc.Count == 1
        && desc.Width >= u64::from(size[0])
        && desc.Height >= size[1]
}

/// A rewritten FFX state alone is insufficient: an alias can stay in COMMON
/// and an unknown source state can lose bits when converted to a legacy state.
fn states_ready(states: [u32; 3], inputs_aliased: bool) -> bool {
    !inputs_aliased
        && states[2] == crate::ffx::STATE_UNORDERED_ACCESS
        && states[..2]
            .iter()
            .all(|&state| crate::ffx::texture_legacy_state(state).is_some_and(|v| v & 0x40 != 0))
}

/// The bridge brackets the entire output. Only a single subresource with
/// a UAV layout established in this list can be transitioned as a whole.
fn output_ready(out: D3D12_RESOURCE_DESC, size: [u32; 2], layout: Option<(u32, bool)>) -> bool {
    covers(out, size)
        && out.MipLevels == 1
        && out
            .Flags
            .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        && layout == Some((crate::barriers::LAYOUT_UNORDERED_ACCESS, true))
}

fn compatible(list: &HostList, pass: &Pass<'_>, frame: &Frame) -> bool {
    if list.is_compute()
        || crate::resource::alias_of(pass.target).is_some()
        || crate::resource::depth_and_unordered(pass.target)
        || pass.output == pass.depth
        || pass.output == pass.motion
        || pass.depth == pass.motion
    {
        return false;
    }
    let Some(copy) = crate::resource::host_copy_made(pass.target) else {
        return false;
    };
    if copy.rest().is_some() || copy.shape() != [1, 1, 1] || &copy.texture != pass.output {
        return false;
    }
    let layout = list.layout_of_now_sourced(&copy, 0);
    // SAFETY: all three resources are retained by the calling upscaler.
    unsafe {
        let out = pass.output.GetDesc();
        output_ready(out, frame.display_size, layout)
            && covers(pass.depth.GetDesc(), frame.depth_size)
            && covers(pass.motion.GetDesc(), frame.motion_size)
    }
}

/// Called between a successful upscale and the upscaler's after_foreign.
/// The caller has already made depth and motion compute-readable.
pub(crate) fn record(list: &HostList, pass: Pass<'_>) {
    if !states_ready(pass.states, pass.inputs_aliased) {
        // A skipped frame can still fall within the submit counter's jitter.
        HISTORY.lock().missed();
        return;
    }
    let Some(api) = ready() else { return };
    let mut history = HISTORY.lock();
    if history.errors >= MAX_ERRORS || draining(None) {
        return;
    }
    let geometry = Geometry {
        render: pass.render,
        display: pass.display,
        flags: pass.flags,
    };
    let number = crate::frame::current();
    let reset = pass.reset || !history.follows(geometry, pass.context, number);
    let Some(mut frame) = geometry.frame(pass.vector_scale, pass.pre_exposure, reset) else {
        history.missed();
        return;
    };
    if !compatible(list, &pass, &frame) {
        static WARN: Once = Once::new();
        WARN.call_once(|| tracing::warn!("Mochi skipped an incompatible output, input or queue"));
        history.missed();
        return;
    }
    frame.commands = list.list.as_raw();
    frame.output = pass.output.as_raw();
    frame.depth = pass.depth.as_raw();
    frame.motion = pass.motion.as_raw();
    let mut token = 0;
    crate::cardzones::own(list, "layer: native Mochi");
    list.mark_work();
    // The bridge enters and leaves the in-place image in COMMON. Restore UAV
    // even on bypass, before the upscaler restores the title's original state.
    let transition = |from, to| {
        crate::barriers::title_transition(list, pass.target as usize, u32::MAX, from, to)
    };
    transition(0x8, 0);
    // SAFETY: VNR 2 frame, open list, live resources held by this list.
    let result = unsafe { (api.record)(&frame, &mut token) };
    transition(0, 0x8);
    if token != 0 {
        list.hold(Box::new(Ticket {
            token,
            done: api.done,
        }));
    }
    let first = history.previous.is_none();
    history.context = pass.context;
    history.frame = number;
    history.finish(geometry, result);
    if first && result == 0 {
        tracing::info!(display = ?pass.display, scale = frame.scale, "native Mochi recorded");
    } else if history.errors == 1 {
        tracing::warn!(result, "Mochi did not record this frame");
    } else if history.errors == MAX_ERRORS {
        tracing::warn!(
            result,
            "Mochi disabled after repeated errors, keeping ordinary upscaling"
        );
        draining(Some(api.release));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

    const UHD: Geometry = Geometry {
        display: [3840, 2160],
        render: [1920, 1080],
        flags: 1 | 8,
    };

    #[test]
    fn optional_pass_requires_unambiguous_input_and_output_states() {
        use crate::ffx::{STATE_COMPUTE_READ as READ, STATE_UNORDERED_ACCESS as UAV};
        assert!(states_ready([READ, READ | 8, UAV], false));
        assert!(!states_ready([READ, READ, UAV], true));
        for invalid in [0, 1, 8, UAV, READ | UAV, READ | (1 << 31)] {
            assert!(!states_ready([invalid, READ, UAV], false));
            assert!(!states_ready([READ, invalid, UAV], false));
        }
        for invalid in [0, 1, READ, UAV | READ, UAV | (1 << 31)] {
            assert!(!states_ready([READ, READ, invalid], false));
        }
    }

    #[test]
    fn whole_output_transition_requires_one_mip_and_in_list_uav() {
        use crate::barriers::{LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS};
        let out = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 3840,
            Height: 2160,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let uav = Some((LAYOUT_UNORDERED_ACCESS, true));
        assert!(output_ready(out, UHD.display, uav));
        for levels in [0, 2] {
            let chain = D3D12_RESOURCE_DESC {
                MipLevels: levels,
                ..out
            };
            assert!(!output_ready(chain, UHD.display, uav));
        }
        for layout in [
            None,
            Some((LAYOUT_UNORDERED_ACCESS, false)),
            Some((LAYOUT_COMMON, true)),
        ] {
            assert!(!output_ready(out, UHD.display, layout));
        }
    }

    #[test]
    fn post_upscale_motion_uses_the_producer_extent_and_sign() {
        let f = UHD.frame([-1920., 1080.], 0.25, true).unwrap();
        assert_eq!(f.flags, HDR | REVERSE_Z | RESET | AUTO_EXPOSURE);
        assert_eq!(f.motion_to_uv, [-1., 1.]);
        assert_eq!(f.depth_size, UHD.render);
        assert_eq!(f.motion_size, UHD.render);
        assert_eq!(f.display_size, UHD.display);
        assert_eq!(f.scale, 0.5);
        assert_eq!(f.pre_exposure, 0.25);
        let g = Geometry { flags: 2, ..UHD };
        let f = g.frame([-1920., 1080.], f32::NAN, false).unwrap();
        assert_eq!(f.flags, AUTO_EXPOSURE);
        assert_eq!(f.motion_size, UHD.display);
        assert_eq!(f.motion_to_uv, [-0.5, 0.5]);
        assert_eq!(f.pre_exposure, 1.);
        assert!(f.exposure.is_null());
    }

    #[test]
    fn invalid_inputs_never_divide_by_zero() {
        for g in [
            Geometry {
                render: [0, 900],
                ..UHD
            },
            Geometry {
                display: [3840, 0],
                ..UHD
            },
        ] {
            assert!(g.frame([1., 1.], 1., true).is_none());
        }
        let f = UHD.frame([f32::INFINITY, 0.], -1., false).unwrap();
        assert_eq!(f.motion_to_uv, [1. / 1920., 1. / 1080.]);
        assert_eq!(f.pre_exposure, 1.);
    }

    #[test]
    fn building_invalidates_history_without_counting_as_failure() {
        let mut h = History {
            previous: Some(UHD),
            context: 4,
            frame: 41,
            errors: 0,
        };
        assert!(h.follows(UHD, 4, 42));
        assert!(!h.follows(UHD, 5, 42));
        assert!(!h.follows(Geometry { flags: 1, ..UHD }, 4, 42));
        for _ in 0..MAX_ERRORS * 2 {
            h.finish(UHD, 1);
        }
        assert!(h.previous.is_none());
        assert_eq!(h.errors, 0);
        h.finish(UHD, 2);
        h.finish(UHD, 0);
        assert!(h.previous == Some(UHD));
        assert_eq!(h.errors, 0);
        for _ in 0..MAX_ERRORS {
            h.finish(UHD, 2);
        }
        assert!(h.previous.is_none());
        assert_eq!(h.errors, MAX_ERRORS);
    }

    #[test]
    fn frame_count_jitter_keeps_history_and_a_gap_drops_it() {
        let mut h = History {
            previous: Some(UHD),
            context: 4,
            frame: 41,
            errors: 0,
        };
        // One upscale a frame, the submit thread now late, now early.
        for frame in [41, 43, 44, 44, 46] {
            assert!(h.follows(UHD, 4, frame), "{} to {frame}", h.frame);
            h.frame = frame;
            h.finish(UHD, 0);
        }
        assert!(!h.follows(UHD, 4, 45));
        assert!(!h.follows(UHD, 4, 49));
        assert!(!h.follows(UHD, 4, u64::MAX));
        // A known skip overrides the two-frame tolerance without a bridge error.
        h.missed();
        assert!(!h.follows(UHD, 4, 48));
        assert_eq!(h.errors, 0);
    }

    #[test]
    fn missing_bridge_or_model_never_loads_a_library() {
        assert!(library(Path::new("nr")).is_err());
        let dir = std::env::temp_dir().join(format!("revive-mochi-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        assert!(library(&dir).unwrap_err().contains(DLL));
        std::fs::write(dir.join(DLL), []).unwrap();
        let model = dir.join("dlssnr-amd/CC_SMALL_FP8.bin");
        std::fs::create_dir(dir.join("dlssnr-amd")).unwrap();
        std::fs::write(&model, []).unwrap();
        assert!(library(&dir).unwrap_err().contains("model"));
        std::fs::write(model, [1]).unwrap();
        assert_eq!(library(&dir).unwrap(), dir.join(DLL));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pending_release_retries_only_until_the_last_ticket() {
        static TOKEN: AtomicU64 = AtomicU64::new(0);
        static CALLS: AtomicU64 = AtomicU64::new(0);
        unsafe extern "C" fn done(token: u64) {
            TOKEN.fetch_add(token, SeqCst);
        }
        unsafe extern "C" fn release() -> u32 {
            CALLS.fetch_add(1, SeqCst);
            u32::from(TOKEN.load(SeqCst) != 7)
        }
        let ticket = Ticket { token: 7, done };
        assert!(draining(Some(release)));
        assert_eq!(TOKEN.load(SeqCst), 0);
        drop(ticket);
        assert!(!draining(None));
        assert_eq!(TOKEN.load(SeqCst), 7);
        assert_eq!(CALLS.load(SeqCst), 2);
    }

    #[test]
    #[ignore = "isolated D3D12 device, no external DLL or model"]
    fn ticket_lives_until_list_retirement() {
        static DONE: AtomicU64 = AtomicU64::new(0);
        unsafe extern "C" fn done(token: u64) {
            DONE.fetch_add(token, SeqCst);
        }
        let host = crate::host::host().expect("D3D12 device");
        let list = host.new_list().unwrap();
        list.mark_work();
        list.hold(Box::new(Ticket { token: 42, done }));
        list.close();
        assert_eq!(DONE.load(SeqCst), 0);
        host.execute(&[&list]);
        list.reset();
        assert_eq!(DONE.load(SeqCst), 42);
        list.close();
        drop(list);
        assert_eq!(DONE.load(SeqCst), 42);
    }
}
