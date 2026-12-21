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
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};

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
/// Serializes the driver's calls (the SDK's are not to overlap).
static GIVING: Mutex<()> = Mutex::new(());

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

/// One game tick's start, on the title's update thread, before the tick
/// reads the pad: on while no frame is generated, told off once when
/// generation starts. The mode is given at every tick, as the SDK asks.
///
/// Outside the game there is no tick, so the driver is not called there;
/// the last mode it was given stands. Turning the option off (the menu) is
/// given at the next tick, once, and then nothing.
pub fn tick_start() {
    let wanted = wanted();
    // Off, and the driver is not on (never told, or already told off):
    // nothing to load or take back. This is all a tick costs without the
    // option, before and after it was ever on.
    if !wanted && GIVEN.load(Relaxed) != MODE_ON {
        return;
    }
    let run = should_run(wanted, fg_enabled());
    let mode = if run { MODE_ON } else { MODE_OFF };
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    let given = GIVEN.load(Relaxed);
    // Off, and the driver already knows (or was never told): nothing more
    // to say.
    if !run && given != MODE_ON {
        return;
    }
    // Only a tick that runs Anti-Lag 2 may create the interface: frame
    // generation starting or the option going off uses the one there is.
    let fresh = run && API.get().is_none();
    let Some(api) = api(run) else {
        return;
    };
    // An interface made at this tick was given MODE_ON by `create`: that was
    // this tick's Update, and a second would count as another frame.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
    fn api_data_v1_carries_the_sdk_layout_and_modes() {
        assert_eq!(std::mem::size_of::<ApiDataV1>(), 32);
        assert_eq!((MODE_ON, MODE_OFF), (1, 2));
        assert_ne!(NONE, MODE_ON);
        assert_ne!(NONE, MODE_OFF);

        let on = ApiDataV1::mode(MODE_ON);
        assert_eq!(on.size, 32);
        assert_eq!(on.version, 1);
        assert_eq!(on.mode, MODE_ON);
        assert!(on.control.is_null());
        assert_eq!(on.control_len, 0);
        assert_eq!(on.max_fps, 0);

        let off = ApiDataV1::mode(MODE_OFF);
        assert_eq!((off.size, off.version, off.mode), (32, 1, MODE_OFF));
    }

    #[repr(C)]
    struct FakeObject {
        vtbl: *const Vtbl,
        updates: AtomicU32,
        releases: AtomicU32,
        size: AtomicU32,
        version: AtomicU32,
        mode: AtomicU32,
        control: AtomicUsize,
        control_len: AtomicU32,
        max_fps: AtomicU32,
    }

    static FAKE_VTBL: Vtbl = Vtbl {
        _query: 0,
        _add_ref: 0,
        release: fake_release,
        update: fake_update,
    };

    unsafe extern "system" fn fake_update(this: *mut c_void, data: *mut c_void) -> HRESULT {
        let o = unsafe { &*(this as *const FakeObject) };
        let d = unsafe { &*(data as *const ApiDataV1) };
        o.updates.fetch_add(1, Ordering::Relaxed);
        o.size.store(d.size, Ordering::Relaxed);
        o.version.store(d.version, Ordering::Relaxed);
        o.mode.store(d.mode, Ordering::Relaxed);
        o.control.store(d.control as usize, Ordering::Relaxed);
        o.control_len.store(d.control_len, Ordering::Relaxed);
        o.max_fps.store(d.max_fps, Ordering::Relaxed);
        HRESULT(if d.mode == MODE_OFF {
            0x8000_4005u32 as i32
        } else {
            0
        })
    }

    unsafe extern "system" fn fake_release(this: *mut c_void) -> u32 {
        let o = unsafe { &*(this as *const FakeObject) };
        o.releases.fetch_add(1, Ordering::Relaxed);
        0
    }

    #[test]
    fn api_update_and_drop_call_through_the_vtable() {
        let mut obj = FakeObject {
            vtbl: &FAKE_VTBL,
            updates: AtomicU32::new(0),
            releases: AtomicU32::new(0),
            size: AtomicU32::new(0),
            version: AtomicU32::new(0),
            mode: AtomicU32::new(0),
            control: AtomicUsize::new(1),
            control_len: AtomicU32::new(9),
            max_fps: AtomicU32::new(9),
        };
        let api = Api((&mut obj as *mut FakeObject).cast());
        let hr = api.update(MODE_ON);
        assert!(hr.is_ok(), "{hr:?}");
        assert_eq!(obj.updates.load(Ordering::Relaxed), 1);
        assert_eq!(obj.size.load(Ordering::Relaxed), 32);
        assert_eq!(obj.version.load(Ordering::Relaxed), 1);
        assert_eq!(obj.mode.load(Ordering::Relaxed), MODE_ON);
        assert_eq!(obj.control.load(Ordering::Relaxed), 0);
        assert_eq!(obj.control_len.load(Ordering::Relaxed), 0);
        assert_eq!(obj.max_fps.load(Ordering::Relaxed), 0);
        assert_eq!(obj.releases.load(Ordering::Relaxed), 0);

        // A refused update comes back as the driver's error, with the mode sent.
        let hr = api.update(MODE_OFF);
        assert!(hr.is_err());
        assert_eq!(obj.mode.load(Ordering::Relaxed), MODE_OFF);
        assert_eq!(obj.updates.load(Ordering::Relaxed), 2);
        assert_eq!(obj.releases.load(Ordering::Relaxed), 0);

        drop(api);
        assert_eq!(obj.releases.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn status_is_empty_while_off_and_waits_for_the_next_tick_once_asked() {
        set(false);
        assert!(!wanted());
        assert!(!fg_enabled());
        assert_eq!(status(), "");

        // Off: a tick start touches neither the driver nor the mode it was given.
        let given_before = GIVEN.load(Relaxed);
        let asked_before = ASKED.load(Relaxed);
        tick_start();
        assert_eq!(GIVEN.load(Relaxed), given_before);
        assert_eq!(ASKED.load(Relaxed), asked_before);
        assert_eq!(status(), "");

        // Asked for, no interface made yet, no frame generation: the next tick is named.
        assert!(API.get().is_none(), "another test made the interface");
        set(true);
        assert!(wanted());
        assert_eq!(status(), vx_core::i18n::text("status.antilag2_next_tick"));

        set(false);
        assert_eq!(status(), "");
    }
}
