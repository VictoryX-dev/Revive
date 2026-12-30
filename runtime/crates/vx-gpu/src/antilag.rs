//! AMD Radeon Anti-Lag 2 (the F10 menu's option, or `VICTORYX_ANTILAG2=1`; off
//! by default): asks the AMD driver (`amdxc64.dll`,
//! `AmdExtD3DCreateInterface`) to pace each frame's game tick right before
//! the title reads input.
//!
//! Ported from `eikkapine/jaxe` snapshot `amd` `09023980`, via RedHex
//! `9ef8e0d3`.
//!
//! The SDK asks for its `Update` immediately before the application reads
//! the frame's input, which for this title is the start of a game tick on
//! its update thread (`apps/victory` `hooks::ingame_ticking`, before
//! `reflex::tick_begin`). The submit thread runs the frame a tick or two
//! after the update that read the input, so a call there would pace the
//! wrong frame; the update thread is where Reflex sleeps for the same
//! reason ([`crate::reflex`]). Outside the game (menus, the loading screen)
//! no tick runs and the driver is not called: the last mode it was given
//! stands until the next tick.
//!
//! - Off by default: nothing is looked for, loaded or called until the
//!   option is asked for ([`set`], from the settings at start or from the
//!   menu while the title runs). The ask reaches the driver at the next
//!   game tick; turning it off gives the driver `MODE_OFF` at that tick,
//!   once, and then nothing more (the interface stays, unused).
//! - Automatically off while frame generation runs (Anti-Lag 2 and
//!   generated frames both pace the queue): the driver is told off once as
//!   soon as [`crate::dlssfg`] or Streamline's DLSS-G generates, and on
//!   again once it stops.
//! - A silent no-op, logged once, when the AMD driver extension is
//!   unavailable: a card of another make (`amdxc64.dll` not loaded) or a
//!   driver that does not export `AmdExtD3DCreateInterface`/refuses the
//!   interface. The tick path then costs one atomically-loaded flag.
//!
//! Windows only; on other targets the module is empty (the caller is the
//! Windows-only title hook in `apps/victory`).

#![cfg(windows)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use windows::core::{GUID, HRESULT, Interface};

/// `IAmdExtAntiLagApi` (`44085fbe-e839-40c5-bf38-0ebc5ab4d0a6`).
const IID_ANTI_LAG: GUID = GUID::from_u128(0x44085fbe_e839_40c5_bf38_0ebc5ab4d0a6);

/// SDK `APIData_v1`: 32 bytes.
#[repr(C)]
struct ApiDataV1 {
    size: u32,
    version: u32,
    /// [`MODE_ON`] or [`MODE_OFF`].
    mode: u32,
    control: *const u8,
    control_len: u32,
    max_fps: u32,
}
const _: () = assert!(std::mem::size_of::<ApiDataV1>() == 32);

/// The SDK's modes (`ffx_antilag2_dx12.h`: 0 quiet, 1 on, 2 off).
const MODE_ON: u32 = 1;
const MODE_OFF: u32 = 2;

impl ApiDataV1 {
    fn mode(mode: u32) -> ApiDataV1 {
        ApiDataV1 { size: 32, version: 1, mode, control: std::ptr::null(), control_len: 0, max_fps: 0 }
    }
}

/// `IUnknown` + `Update`.
#[repr(C)]
struct Vtbl {
    _query: usize,
    _add_ref: usize,
    release: unsafe extern "system" fn(this: *mut c_void) -> u32,
    update: unsafe extern "system" fn(this: *mut c_void, data: *mut c_void) -> HRESULT,
}

struct Api(*mut c_void);
// SAFETY: driver interface is invoked serially at tick_start(), matching SDK rules.
unsafe impl Send for Api {}
// SAFETY: shared through the OnceLock; every call on it (`update`) is made
// with GIVING held, so no two overlap.
unsafe impl Sync for Api {}

impl Api {
    /// The SDK's `Update`: the mode (and no frame cap), once per frame.
    fn update(&self, mode: u32) -> HRESULT {
        let mut data = ApiDataV1::mode(mode);
        // SAFETY: live interface returned by AmdExtD3DCreateInterface; first word is its vtable;
        // `data` lives through the call.
        unsafe {
            let vtbl = *(self.0 as *const *const Vtbl);
            ((*vtbl).update)(self.0, (&raw mut data).cast())
        }
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        // SAFETY: `Api` owns the one reference AmdExtD3DCreateInterface handed
        // out; releasing it once here frees an interface `create()` refused.
        unsafe {
            let vtbl = *(self.0 as *const *const Vtbl);
            ((*vtbl).release)(self.0);
        }
    }
}

/// What the layer's settings ask for: off until they give a value (the
/// file, `VICTORYX_ANTILAG2`, or the F10 menu, through `vx_hle::settings`).
static WANTED: AtomicBool = AtomicBool::new(false);
/// The mode last given to the driver ([`MODE_ON`] or [`MODE_OFF`]),
/// [`NONE`] before the first tick that gave one.
static GIVEN: AtomicU32 = AtomicU32::new(NONE);
/// The ask the driver was last given [`GIVEN`] for: whether the layer was
/// asked for Anti-Lag 2 at that call, which tells a change of the option
/// from one of frame generation in the log.
static ASKED: AtomicBool = AtomicBool::new(false);
const NONE: u32 = u32::MAX;
/// Monotonic timestamp (nanoseconds, `>= 1`; `0` before the first tick) of
/// the most recent [`tick_start`], so [`sync_when_idle`] only touches the
/// driver during menus, loading screens, or pause (`> 100 ms` without an
/// `ingame_tick`).
static LAST_TICK_NS: AtomicU64 = AtomicU64::new(0);
const IDLE_SYNC_NS: u64 = 100_000_000;
/// Serializes the driver's calls (the SDK's are not to overlap).
static GIVING: Mutex<()> = Mutex::new(());

fn monotonic_ns() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    (START.get_or_init(Instant::now).elapsed().as_nanos() as u64).saturating_add(1)
}

#[inline]
fn tick_is_idle(now_ns: u64, last_tick_ns: u64) -> bool {
    last_tick_ns == 0 || now_ns.saturating_sub(last_tick_ns) > IDLE_SYNC_NS
}

/// Decides whether the driver needs an `Update(mode)` call now:
/// - On a simulation tick (`is_tick`): sends `MODE_ON` every tick while
///   active (required by AMD's SDK for per-frame input pacing), and sends
///   `MODE_OFF` once when disabling or yielding to frame generation.
/// - On an origin frame wait (`!is_tick`): syncs enable/disable transitions
///   only when `ingame_tick` has been idle for `> 100 ms` (`tick_idle`) and
///   `given != desired_mode`, never emitting per-frame pacing updates from
///   the submit thread.
#[inline]
fn plan_sync(wanted: bool, fg_on: bool, given: u32, is_tick: bool, tick_idle: bool) -> Option<u32> {
    let run = should_run(wanted, fg_on);
    let mode = if run { MODE_ON } else { MODE_OFF };
    if !run && given != MODE_ON {
        return None;
    }
    if is_tick {
        Some(mode)
    } else if tick_idle && given != mode {
        Some(mode)
    } else {
        None
    }
}

/// Asks for Anti-Lag 2 (`on`) or for it off, from any thread at any time:
/// the settings do this at start and the menu while the title runs. The
/// driver hears it at the next game tick; while off, nothing is loaded.
pub fn set(on: bool) {
    WANTED.store(on, Relaxed);
}

/// For the settings menu: how Anti-Lag 2 stands now. Empty while it runs;
/// otherwise why it cannot, or where the last change went.
pub fn status() -> String {
    if !wanted() {
        return String::new();
    }
    // The driver's absence first: frame generation stopping would not help.
    if let Some(Err(why)) = API.get() {
        return vx_core::i18n::format("status.not_there", &[why]);
    }
    if fg_enabled() {
        return vx_core::i18n::text("status.antilag2_frame_generation").to_owned();
    }
    match API.get() {
        Some(Ok(_)) if GIVEN.load(Relaxed) == MODE_ON => String::new(),
        _ => vx_core::i18n::text("status.antilag2_next_tick").to_owned(),
    }
}

pub(crate) fn should_run(wanted: bool, fg_enabled: bool) -> bool {
    wanted && !fg_enabled
}

fn wanted() -> bool {
    WANTED.load(Relaxed)
}

/// Whether frames are being generated: the same condition `crate::dlssfg`
/// takes its generation gate by, so Anti-Lag yields exactly while a
/// generated frame is pacing the queue.
///
/// - ReVIve's own NGX/FSR path: a count was taken at a present
///   (`generated_each() != 0`);
/// - Streamline's DLSS-G: it owns the frame generation and a count is asked
///   for (`slfg::live() && dlssfg::asked_count() != 0`), since that backend
///   generates at each present without a count of ours.
fn fg_enabled() -> bool {
    crate::dlssfg::generated_each() != 0
        || (crate::slfg::live() && crate::dlssfg::asked_count() != 0)
}

/// The driver's interface, or why there is none; looked for at the first
/// tick that asks for it, and never while the option is off.
static API: OnceLock<Result<Api, String>> = OnceLock::new();

/// The driver's interface: `make` allows the first call to create it.
fn api(make: bool) -> Option<&'static Api> {
    let loaded = if make {
        API.get_or_init(|| {
            let made = crate::host::host()
                .map(|h| h.device.clone())
                .ok_or_else(|| "no host device".to_owned())
                .and_then(|device| create(&device));
            match &made {
                Ok(_) => tracing::info!("Anti-Lag 2 active"),
                Err(why) => tracing::info!("Anti-Lag 2 requested but unavailable: {why}"),
            }
            made
        })
    } else {
        API.get()?
    };
    loaded.as_ref().ok()
}

fn create(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> Result<Api, String> {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows::core::s;
    type Create = unsafe extern "system" fn(
        outer: *mut c_void,
        riid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT;
    // SAFETY: queries already-loaded AMD D3D12 user-mode driver DLL.
    let module = unsafe { GetModuleHandleA(s!("amdxc64.dll")) }
        .map_err(|_| "amdxc64.dll not loaded".to_owned())?;
    // SAFETY: resolves documented AMD extension factory export.
    let proc = unsafe { GetProcAddress(module, s!("AmdExtD3DCreateInterface")) }
        .ok_or_else(|| "driver does not export AmdExtD3DCreateInterface".to_owned())?;
    // SAFETY: matches AMD Anti-Lag 2 SDK factory signature.
    let create_fn: Create = unsafe { std::mem::transmute(proc) };
    let mut out = std::ptr::null_mut();
    // SAFETY: host D3D12 device passed as outer IUnknown; out is local stack storage.
    let hr = unsafe { create_fn(device.as_raw(), &IID_ANTI_LAG, &mut out) };
    if hr.is_err() || out.is_null() {
        return Err(format!("driver returned no IAmdExtAntiLagApi ({hr:?})"));
    }
    let api = Api(out);
    let hr = api.update(MODE_ON);
    if hr.is_err() {
        return Err(format!("driver refused Anti-Lag 2 initialization ({hr:?})"));
    }
    Ok(api)
}

/// Applies `mode` (`MODE_ON` or `MODE_OFF`) to the driver under [`GIVING`].
fn apply_mode_locked(wanted: bool, mode: u32) {
    let given = GIVEN.load(Relaxed);
    let run = mode == MODE_ON;
    if !run && given != MODE_ON {
        return;
    }
    if run && API.get().is_none() && crate::host::host_if_initialized().is_none() {
        return;
    }
    // Only a call that turns Anti-Lag 2 on may create the interface: frame
    // generation starting or the option going off uses the one there is.
    let fresh = run && API.get().is_none();
    let Some(api) = api(run) else {
        return;
    };
    // An interface made at this call was given MODE_ON by `create`: that was
    // this frame's Update, and a second would count as another frame.
    let hr = if fresh { HRESULT(0) } else { api.update(mode) };
    if hr.is_err() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(?hr, run, "Anti-Lag 2: the driver refused a tick's update (said once)"));
    } else if given != NONE && run != (given == MODE_ON) {
        if wanted != ASKED.load(Relaxed) {
            tracing::info!("Anti-Lag 2 {}", if run { "on" } else { "off" });
        } else {
            tracing::info!("Anti-Lag 2: frame generation {}", if run { "stopped, on again" } else { "started, off" });
        }
    }
    ASKED.store(wanted, Relaxed);
    GIVEN.store(mode, Relaxed);
}

/// One game tick's start, on the title's update thread, before the tick
/// reads the pad: on while no frame is generated, told off once when
/// generation starts. The mode is given at every tick, as the SDK asks.
pub fn tick_start() {
    LAST_TICK_NS.store(monotonic_ns(), Relaxed);
    let wanted = wanted();
    if !wanted && GIVEN.load(Relaxed) != MODE_ON {
        return;
    }
    let fg_on = fg_enabled();
    if plan_sync(wanted, fg_on, GIVEN.load(Relaxed), true, false).is_none() {
        return;
    }
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(mode) = plan_sync(wanted, fg_on, GIVEN.load(Relaxed), true, false) {
        apply_mode_locked(wanted, mode);
    }
}

/// Syncs Anti-Lag 2 enable/disable state from `WaitFrameEventX(ORIGIN)` during
/// menus, pause, or loading screens when `ingame_tick` has not run for
/// `> 100 ms`. Does not emit per-frame pacing updates once [`GIVEN`] already
/// matches the target mode.
pub(crate) fn sync_when_idle() {
    let wanted = wanted();
    let given = GIVEN.load(Relaxed);
    if !wanted && given != MODE_ON {
        return;
    }
    if matches!(API.get(), Some(Err(_))) {
        return;
    }
    let fg_on = fg_enabled();
    let run = should_run(wanted, fg_on);
    let desired = if run { MODE_ON } else { MODE_OFF };
    if given == desired {
        return;
    }
    let now_ns = monotonic_ns();
    if !tick_is_idle(now_ns, LAST_TICK_NS.load(Relaxed)) {
        return;
    }
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    let idle = tick_is_idle(monotonic_ns(), LAST_TICK_NS.load(Relaxed));
    if let Some(mode) = plan_sync(wanted, fg_on, GIVEN.load(Relaxed), false, idle) {
        apply_mode_locked(wanted, mode);
    }
}

#[cfg(test)]
mod tests {
    use super::{IDLE_SYNC_NS, MODE_OFF, MODE_ON, NONE, plan_sync, set, should_run, tick_is_idle, wanted};

    #[test]
    fn antilag2_starts_off_is_asked_and_yields_to_framegen() {
        // Off until the settings ask; asking loads nothing.
        assert!(!wanted());
        set(true);
        assert!(wanted());
        set(false);
        assert!(!wanted());

        assert!(!should_run(false, false));
        assert!(!should_run(false, true));
        assert!(should_run(true, false));
        assert!(!should_run(true, true));
    }

    #[test]
    fn idle_menu_sync_applies_mode_transitions_only_after_100ms_without_ingame_tick() {
        // Before any ingame_tick (last_tick_ns == 0), tick is considered idle.
        assert!(tick_is_idle(1, 0));
        // Within 100 ms of an ingame_tick, not idle; strictly past 100 ms, idle.
        let t0 = 500_000_000u64;
        assert!(!tick_is_idle(t0 + 16_666_667, t0));
        assert!(!tick_is_idle(t0 + IDLE_SYNC_NS, t0));
        assert!(tick_is_idle(t0 + IDLE_SYNC_NS + 1, t0));

        // Default off: never touches driver on tick or idle.
        assert_eq!(plan_sync(false, false, NONE, true, false), None);
        assert_eq!(plan_sync(false, false, NONE, false, true), None);

        // Enabled on main menu / pause (idle > 100 ms): transitions NONE -> MODE_ON once, then stops calling Update.
        assert_eq!(plan_sync(true, false, NONE, false, true), Some(MODE_ON));
        assert_eq!(plan_sync(true, false, MODE_ON, false, true), None);

        // Active gameplay (is_tick = true): calls Update(MODE_ON) every tick, while origin wait (!tick_idle) defers.
        assert_eq!(plan_sync(true, false, MODE_ON, true, false), Some(MODE_ON));
        assert_eq!(plan_sync(true, false, MODE_OFF, false, false), None);
        assert_eq!(plan_sync(false, false, MODE_ON, false, false), None);

        // Paused > 100 ms and user turns Frame Generation ON or Anti-Lag 2 OFF: transitions MODE_ON -> MODE_OFF once.
        assert_eq!(plan_sync(true, true, MODE_ON, false, true), Some(MODE_OFF));
        assert_eq!(plan_sync(true, true, MODE_OFF, false, true), None);
        assert_eq!(plan_sync(false, false, MODE_ON, false, true), Some(MODE_OFF));
        assert_eq!(plan_sync(false, false, MODE_OFF, false, true), None);
    }
}
