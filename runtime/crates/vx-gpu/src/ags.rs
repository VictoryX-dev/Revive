//! Native AMD GPU Services (AGS 6.3.1) D3D12 device creation and shader-intrinsic
//! capability queries for Radeon discrete GPUs and APUs on Windows.
//!
//! AMD's D3D12 user-mode driver (`amdxc64.dll`) recognizes driver-registered application
//! profiles and lowers HLSL shader-intrinsic patterns (`intrinsics16`: `ReadFirstLane`,
//! `ReadLane`, `LaneID`, `Swizzle`, `Ballot`, `MBCount`, `Med3`, barycentrics;
//! `intrinsics17`: `WaveReduce`, `WaveScan`; `intrinsics19`: `DrawIndex`, `AtomicU64`)
//! into single hardware instructions only on an `ID3D12Device` created through
//! `agsDriverExtensionsDX12_CreateDevice`.
//!
//! Controlled by `REVIVE_AMD_AGS`:
//! - `auto` (default): enabled on native Windows AMD discrete/APU adapters
//!   (`vendor_id == 0x1002`, non-software) when not running under Wine.
//! - `0` / `off`: disabled; `amd_ags_x64.dll` is never searched or loaded.
//! - `1` / `on`: forces an AGS device creation attempt on hardware adapters.
//!
//! Safe DLL discovery (`discover_dll`) searches only explicit absolute paths in order:
//! 1. `REVIVE_AGS_PATH` (optional folder or full `.dll` path override, when absolute)
//! 2. `<exe_dir>\amd_ags_x64.dll`
//! 3. `<exe_dir>\ags\amd_ags_x64.dll`
//! 4. `<exe_dir>\fidelityfx\amd_ags_x64.dll`
//! 5. `%LOCALAPPDATA%\ReVIve\sdk\ags\amd_ags_x64.dll`
//!
//! Bare relative / current-working-directory paths are never searched or passed to
//! `LoadLibraryExW`, preventing CWD DLL planting. Whenever `amd_ags_x64.dll` is absent,
//! disabled, non-AMD, under Wine, or returns a non-zero `AGSReturnCode`, [`try_create_device`]
//! degrades silently to `None` so `host.rs` falls back to standard `D3D12CreateDevice`.
//!
//! Attribution:
//! - C ABI struct layouts, version macro, return codes, and extension bitmasks from
//!   `ags_lib/inc/amd_ags.h` of AMD GPU Services (AGS) SDK v6.3.1
//!   (<https://github.com/GPUOpen-LibrariesAndSDKs/AGS_SDK/tree/v6.3.1>, MIT License,
//!   Copyright (c) 2025 Advanced Micro Devices, Inc.).
//! - Process-lifetime `AGSContext` retention and `agsDriverExtensionsDX12_CreateDevice`
//!   integration adapted from `shadowdev002/EngineHook`
//!   (`crates/enginehook-d3d12/src/{ags.rs,device_ags.rs}`, `GPL-3.0-or-later`).

use std::ffi::{CStr, c_char, c_void};
use std::mem::{offset_of, size_of};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL;
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::Win32::Graphics::Dxgi::{DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
    LoadLibraryExW,
};
use windows::core::{GUID, HSTRING, Interface, PCSTR};

/// Official x64 AMD GPU Services runtime DLL filename.
pub const LIBRARY: &str = "amd_ags_x64.dll";

/// PCI vendor ID for Advanced Micro Devices, Inc.
pub const VENDOR_AMD: u32 = 0x1002;

/// `AGS_MAKE_VERSION(6, 3, 1)` (`0x0180_3001`), matching the ABI layouts below.
pub const VERSION: i32 = (6 << 22) | (3 << 12) | 1;

/// `AGS_DX12_SHADER_INTRINSICS_SPACE_ID` (`2147420894` / `0x7FFF_0ADE`) from `amd_ags.h` 6.3.1:
/// the driver-reserved D3D12 register space assumed automatically when [`SHADER_INTRINSICS_UAV_SLOT`]
/// (`uavSlot = 0`, `register(u0, space2147420894)`) is passed to `agsDriverExtensionsDX12_CreateDevice`.
pub const SHADER_INTRINSICS_SPACE_ID: u32 = 0x7FFF_0ADE;

/// Default UAV register slot (`u0` in [`SHADER_INTRINSICS_SPACE_ID`]) passed in
/// `AGSDX12ExtensionParams::uavSlot`.
pub const SHADER_INTRINSICS_UAV_SLOT: u32 = 0;

/// Application / engine identifier registered with the AMD driver via `AGSDX12ExtensionParams`.
pub const APP_NAME: &str = "ReVIve";

/// `AGSDX12ExtensionsSupported` bit positions from `amd_ags.h` v6.3.1.
pub mod bits {
    /// Radeon Software 16.9.2+: `ReadFirstLane`, `ReadLane`, `LaneID`, `Swizzle`,
    /// `Ballot`, `MBCount`, `Med3`, barycentrics.
    pub const INTRINSICS16: u32 = 1 << 0;
    /// Radeon Software 17.9.1+: `WaveReduce`, `WaveScan`.
    pub const INTRINSICS17: u32 = 1 << 1;
    /// Radeon Software 17.9.1+: command-list user markers.
    pub const USER_MARKERS: u32 = 1 << 2;
    /// Radeon Software 17.9.1+: voluntary driver profile registration.
    pub const APP_REGISTRATION: u32 = 1 << 3;
    /// Radeon Software 19.5.1+: custom UAV bind slot in `space0`.
    pub const UAV_BIND_SLOT: u32 = 1 << 4;
    /// Radeon Software 19.12.2+: `DrawIndex`, `AtomicU64`.
    pub const INTRINSICS19: u32 = 1 << 5;
    /// Radeon Software 20.2.1+: `BaseVertex` intrinsic.
    pub const BASE_VERTEX: u32 = 1 << 6;
    /// Radeon Software 20.2.1+: `BaseInstance` intrinsic.
    pub const BASE_INSTANCE: u32 = 1 << 7;
    /// Radeon Software 20.5.1+: `GetWaveSize` intrinsic.
    pub const GET_WAVE_SIZE: u32 = 1 << 8;
    /// Radeon Software 20.5.1+: explicit float conversion intrinsics.
    pub const FLOAT_CONVERSION: u32 = 1 << 9;
    /// Radeon Software 20.11.2+: `ReadLaneAt` intrinsic.
    pub const READ_LANE_AT: u32 = 1 << 10;
    /// Radeon Software 20.11.2+: RDNA 2+ DXR ray hit token.
    pub const RAY_HIT_TOKEN: u32 = 1 << 11;
    /// Radeon Software 23.1.1+: shader clock intrinsics.
    pub const SHADER_CLOCK: u32 = 1 << 12;
}

/// Runtime policy parsed from `REVIVE_AMD_AGS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Default: attempt on native Windows AMD (`0x1002`) hardware adapters when not on Wine.
    Auto,
    /// Disabled (`=0` / `off`).
    Off,
    /// Forced attempt on hardware adapters (`=1` / `on`).
    On,
}

/// Parses a `REVIVE_AMD_AGS` environment value (`auto` default).
pub fn parse_mode(raw: Option<&str>) -> Mode {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Mode::Auto;
    };
    match trimmed.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" | "disable" | "disabled" => Mode::Off,
        "1" | "on" | "true" | "yes" | "force" | "enable" | "enabled" => Mode::On,
        "auto" | "default" => Mode::Auto,
        _ => Mode::Auto,
    }
}

/// Current `REVIVE_AMD_AGS` mode from the process environment.
pub fn configured_mode() -> Mode {
    let val = std::env::var("REVIVE_AMD_AGS").ok();
    parse_mode(val.as_deref())
}

/// Decides whether AGS device creation should be attempted for an adapter.
#[inline]
pub const fn should_attempt(mode: Mode, vendor_id: u32, is_software: bool, on_wine: bool) -> bool {
    if is_software {
        return false;
    }
    match mode {
        Mode::Off => false,
        Mode::Auto => vendor_id == VENDOR_AMD && !on_wine,
        Mode::On => true,
    }
}

/// `AGSConfiguration` (`amd_ags.h` 6.3.1).
#[repr(C)]
struct Configuration {
    alloc_callback: *const c_void,
    free_callback: *const c_void,
}

/// `AGSGPUInfo` (`amd_ags.h` 6.3.1).
#[repr(C)]
struct GpuInfo {
    driver_version: *const c_char,
    radeon_software_version: *const c_char,
    num_devices: i32,
    devices: *const c_void,
}

/// `AGSDX12DeviceCreationParams` (`amd_ags.h` 6.3.1).
#[repr(C)]
struct CreationParams {
    adapter: *mut c_void,
    iid: GUID,
    feature_level: D3D_FEATURE_LEVEL,
}

/// `AGSDX12ExtensionParams` (`amd_ags.h` 6.3.1).
#[repr(C)]
struct ExtensionParams {
    app_name: *const u16,
    engine_name: *const u16,
    app_version: u32,
    engine_version: u32,
    uav_slot: u32,
}

/// `AGSDX12ReturnedParams` (`amd_ags.h` 6.3.1).
#[repr(C)]
struct ReturnedParams {
    device: *mut c_void,
    extensions_supported: u32,
}

#[cfg(target_arch = "x86_64")]
const _: () = {
    assert!(VERSION == 0x0180_3001);
    assert!(size_of::<Configuration>() == 16);
    assert!(size_of::<GpuInfo>() == 32);
    assert!(size_of::<CreationParams>() == 32);
    assert!(size_of::<ExtensionParams>() == 32);
    assert!(size_of::<ReturnedParams>() == 16);
    assert!(offset_of!(CreationParams, adapter) == 0);
    assert!(offset_of!(CreationParams, iid) == 8);
    assert!(offset_of!(CreationParams, feature_level) == 24);
    assert!(offset_of!(ExtensionParams, app_name) == 0);
    assert!(offset_of!(ExtensionParams, engine_name) == 8);
    assert!(offset_of!(ExtensionParams, app_version) == 16);
    assert!(offset_of!(ExtensionParams, engine_version) == 20);
    assert!(offset_of!(ExtensionParams, uav_slot) == 24);
    assert!(offset_of!(ReturnedParams, device) == 0);
    assert!(offset_of!(ReturnedParams, extensions_supported) == 8);
};

type InitializeFn =
    unsafe extern "C" fn(i32, *const Configuration, *mut *mut c_void, *mut GpuInfo) -> i32;
type CreateDeviceFn = unsafe extern "C" fn(
    *mut c_void,
    *const CreationParams,
    *const ExtensionParams,
    *mut ReturnedParams,
) -> i32;

/// Diagnostic reason when AGS cannot create a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Path was not an existing absolute file or `LoadLibraryExW` refused it.
    Library,
    /// `amd_ags_x64.dll` did not export `agsInitialize` or `agsDriverExtensionsDX12_CreateDevice`.
    Export,
    /// `agsInitialize` returned a non-zero `AGSReturnCode` (e.g. `6` = no AMD driver).
    Initialize(i32),
    /// `agsDriverExtensionsDX12_CreateDevice` returned a non-zero `AGSReturnCode` or null device.
    Create(i32),
}

struct Context {
    raw: usize,
    create_device: CreateDeviceFn,
    radeon_software: Option<String>,
}

/// Process-lifetime `AGSContext`. Intentionally never deinitialized: devices created by
/// `agsDriverExtensionsDX12_CreateDevice` attach the `AGSContext*` via `SetPrivateData` and
/// hold internal state in it for the lifetime of the D3D12 device.
static CONTEXT: OnceLock<Result<Context, Refusal>> = OnceLock::new();

/// Bit 32 marks an active AGS host device; bits 0..31 store `AGSDX12ExtensionsSupported`.
const ACTIVE_BIT: u64 = 1 << 32;
static STATE: AtomicU64 = AtomicU64::new(0);

/// Tracks `(ID3D12Device raw ptr, extensions_supported)` for devices created through AGS during
/// adapter probing so [`commit_selected_device`] can pin [`STATE`] to the winning host device.
static CREATED_DEVICES: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());

#[inline]
const fn pack_state(active: bool, extensions: u32) -> u64 {
    if active {
        ACTIVE_BIT | (extensions as u64)
    } else {
        0
    }
}

#[inline]
const fn unpack_extensions(packed: u64) -> u32 {
    if (packed & ACTIVE_BIT) != 0 {
        packed as u32
    } else {
        0
    }
}

/// Whether the active host `ID3D12Device` was created via AMD AGS 6.3.1.
#[inline]
pub fn active() -> bool {
    (STATE.load(Ordering::Acquire) & ACTIVE_BIT) != 0
}

/// Raw `AGSDX12ExtensionsSupported` bitmask reported for the active AGS device (`0` when inactive).
#[inline]
pub fn extensions() -> u32 {
    unpack_extensions(STATE.load(Ordering::Acquire))
}

/// Whether AMD DX12 `intrinsics16` (`ReadFirstLane`, `ReadLane`, `LaneID`, `Swizzle`, `Ballot`,
/// `MBCount`, `Med3`, barycentrics) is active on the host device.
#[inline]
pub fn intrinsics16_supported() -> bool {
    (extensions() & bits::INTRINSICS16) != 0
}

/// Whether AMD DX12 `intrinsics17` (`WaveReduce`, `WaveScan`) is active on the host device.
#[inline]
pub fn intrinsics17_supported() -> bool {
    (extensions() & bits::INTRINSICS17) != 0
}

/// Whether AMD DX12 `intrinsics19` (`DrawIndex`, `AtomicU64`) is active on the host device.
#[inline]
pub fn intrinsics19_supported() -> bool {
    (extensions() & bits::INTRINSICS19) != 0
}

/// Pins [`active`] and [`extensions`] to the final `ID3D12Device` selected by `host.rs`
/// (clearing AGS state if a hybrid multi-GPU system probed an AMD adapter first and later
/// selected a non-AGS discrete adapter).
pub fn commit_selected_device(device: &ID3D12Device) {
    let raw = device.as_raw() as usize;
    let found = CREATED_DEVICES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .rev()
        .find(|&&(ptr, _)| ptr == raw)
        .map(|&(_, ext)| ext);
    match found {
        Some(ext) => STATE.store(pack_state(true, ext), Ordering::Release),
        None => STATE.store(0, Ordering::Release),
    }
}

/// Builds the ordered list of safe, strictly-absolute candidate paths for `amd_ags_x64.dll`:
/// `REVIVE_AGS_PATH` -> `<exe_dir>\amd_ags_x64.dll` -> `<exe_dir>\ags\amd_ags_x64.dll` ->
/// `<exe_dir>\fidelityfx\amd_ags_x64.dll` -> `%LOCALAPPDATA%\ReVIve\sdk\ags\amd_ags_x64.dll`.
///
/// Any relative path is rejected so CWD can never be searched.
pub(crate) fn candidate_dll_paths(
    ags_path_env: Option<&Path>,
    exe_dir: Option<&Path>,
    local_appdata: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(5);
    if let Some(override_path) = ags_path_env.filter(|p| !p.as_os_str().is_empty() && p.is_absolute()) {
        let candidate = if override_path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("dll"))
        {
            override_path.to_path_buf()
        } else {
            override_path.join(LIBRARY)
        };
        out.push(candidate);
    }
    if let Some(dir) = exe_dir.filter(|p| p.is_absolute()) {
        out.push(dir.join(LIBRARY));
        out.push(dir.join("ags").join(LIBRARY));
        out.push(dir.join("fidelityfx").join(LIBRARY));
    }
    if let Some(appdata) = local_appdata.filter(|p| p.is_absolute()) {
        out.push(appdata.join("ReVIve").join("sdk").join("ags").join(LIBRARY));
    }
    out
}

pub(crate) fn discover_dll_in(
    ags_path_env: Option<&Path>,
    exe_dir: Option<&Path>,
    local_appdata: Option<&Path>,
) -> Option<PathBuf> {
    candidate_dll_paths(ags_path_env, exe_dir, local_appdata)
        .into_iter()
        .find(|p| p.is_absolute() && p.is_file())
}

/// Discovers an installed `amd_ags_x64.dll` along the safe absolute search chain.
pub fn discover_dll() -> Option<PathBuf> {
    let env_override = std::env::var_os("REVIVE_AGS_PATH")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty());
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    discover_dll_in(
        env_override.as_deref(),
        exe_dir.as_deref(),
        local_appdata.as_deref(),
    )
}

fn initialize_from_path(library: &Path) -> Result<Context, Refusal> {
    if !library.is_absolute() || !library.is_file() {
        return Err(Refusal::Library);
    }
    let wide_path = HSTRING::from(library.as_os_str());
    // SAFETY: `library` is verified absolute; `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32`
    // restricts dependency resolution to the DLL's own directory and `%SystemRoot%\System32`, never CWD.
    let module = unsafe {
        LoadLibraryExW(
            &wide_path,
            None,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    }
    .map_err(|_| Refusal::Library)?;

    // SAFETY: NUL-terminated C export names matching `amd_ags.h` 6.3.1 (`extern "C"` ABI on x86_64).
    let (init_fn, create_fn) = unsafe {
        let init_raw = GetProcAddress(module, PCSTR(c"agsInitialize".as_ptr().cast()))
            .ok_or(Refusal::Export)?;
        let create_raw = GetProcAddress(
            module,
            PCSTR(c"agsDriverExtensionsDX12_CreateDevice".as_ptr().cast()),
        )
        .ok_or(Refusal::Export)?;
        (
            std::mem::transmute::<unsafe extern "system" fn() -> isize, InitializeFn>(init_raw),
            std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateDeviceFn>(create_raw),
        )
    };

    let config = Configuration {
        alloc_callback: std::ptr::null(),
        free_callback: std::ptr::null(),
    };
    let mut raw_ctx: *mut c_void = std::ptr::null_mut();
    let mut info = GpuInfo {
        driver_version: std::ptr::null(),
        radeon_software_version: std::ptr::null(),
        num_devices: 0,
        devices: std::ptr::null(),
    };
    // SAFETY: valid stack out-pointers matching `agsInitialize` (`amd_ags.h` 6.3.1).
    let code = unsafe { init_fn(VERSION, &raw const config, &raw mut raw_ctx, &raw mut info) };
    if code != 0 || raw_ctx.is_null() {
        return Err(Refusal::Initialize(code));
    }

    let radeon_software = (!info.radeon_software_version.is_null()).then(|| {
        // SAFETY: `agsInitialize` populates `radeon_software_version` with a NUL-terminated string
        // owned by the live `AGSContext`.
        unsafe { CStr::from_ptr(info.radeon_software_version) }
            .to_string_lossy()
            .into_owned()
    });

    Ok(Context {
        raw: raw_ctx as usize,
        create_device: create_fn,
        radeon_software,
    })
}

fn context(library: &Path) -> Result<&'static Context, Refusal> {
    CONTEXT
        .get_or_init(|| initialize_from_path(library))
        .as_ref()
        .map_err(|e| *e)
}

fn create_with_library(
    library: &Path,
    adapter: &IDXGIAdapter1,
    app_name: &str,
    feature_level: D3D_FEATURE_LEVEL,
) -> Result<(ID3D12Device, u32, Option<&'static str>), Refusal> {
    let ctx = context(library)?;
    let creation = CreationParams {
        adapter: adapter.as_raw(),
        iid: ID3D12Device::IID,
        feature_level,
    };
    let wide_name: Vec<u16> = app_name.encode_utf16().chain(std::iter::once(0)).collect();
    let ext = ExtensionParams {
        app_name: wide_name.as_ptr(),
        engine_name: wide_name.as_ptr(),
        app_version: 0,
        engine_version: 0,
        uav_slot: SHADER_INTRINSICS_UAV_SLOT,
    };
    let mut returned = ReturnedParams {
        device: std::ptr::null_mut(),
        extensions_supported: 0,
    };
    // AGS documents no thread-safety guarantees for concurrent device creation.
    static CREATE_LOCK: Mutex<()> = Mutex::new(());
    let _guard = CREATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: `ctx.raw` is a live process-lifetime `AGSContext*`; parameter structs live on the stack.
    let code = unsafe {
        (ctx.create_device)(
            ctx.raw as *mut c_void,
            &raw const creation,
            &raw const ext,
            &raw mut returned,
        )
    };
    if code != 0 || returned.device.is_null() {
        return Err(Refusal::Create(code));
    }
    // SAFETY: on `AGS_SUCCESS` with non-null `pDevice`, AGS transfers one owned COM reference of `ID3D12Device::IID`.
    let device = unsafe { ID3D12Device::from_raw(returned.device) };
    Ok((
        device,
        returned.extensions_supported,
        ctx.radeon_software.as_deref(),
    ))
}

/// Attempts to create an `ID3D12Device` on `adapter` at `feature_level` via AMD AGS 6.3.1.
///
/// Returns `None` silently whenever disabled (`REVIVE_AMD_AGS=0`), non-AMD (under `auto`),
/// software/WARP, running under Wine (under `auto`), `amd_ags_x64.dll` is not installed, or
/// AGS refuses initialization or device creation — allowing `host.rs` to fall back cleanly to
/// standard `D3D12CreateDevice`.
pub fn try_create_device(
    adapter: &IDXGIAdapter1,
    feature_level: D3D_FEATURE_LEVEL,
) -> Option<ID3D12Device> {
    // SAFETY: live DXGI adapter queried by value.
    let desc = unsafe { adapter.GetDesc1() }.ok()?;
    let is_software = (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0;
    let mode = configured_mode();
    if !should_attempt(mode, desc.VendorId, is_software, crate::host::on_wine()) {
        return None;
    }
    let Some(library) = discover_dll() else {
        tracing::debug!("AMD AGS: amd_ags_x64.dll not installed; using standard D3D12CreateDevice");
        return None;
    };
    match create_with_library(&library, adapter, APP_NAME, feature_level) {
        Ok((device, ext, radeon_sw)) => {
            let raw = device.as_raw() as usize;
            CREATED_DEVICES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((raw, ext));
            STATE.store(pack_state(true, ext), Ordering::Release);
            tracing::info!(
                library = %library.display(),
                radeon_software = radeon_sw.unwrap_or("unknown"),
                extensions = format_args!("{ext:#06x}"),
                intrinsics16 = (ext & bits::INTRINSICS16) != 0,
                intrinsics17 = (ext & bits::INTRINSICS17) != 0,
                intrinsics19 = (ext & bits::INTRINSICS19) != 0,
                "host device: created D3D12 device via AMD AGS 6.3.1"
            );
            Some(device)
        }
        Err(refusal) => {
            tracing::debug!(
                ?refusal,
                library = %library.display(),
                "AMD AGS: unavailable for adapter; falling back to standard D3D12CreateDevice"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!(
                "revive-vx-gpu-ags-test-{tag}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn switch_parsing_and_adapter_gating_follow_policy() {
        assert_eq!(parse_mode(None), Mode::Auto);
        assert_eq!(parse_mode(Some("")), Mode::Auto);
        assert_eq!(parse_mode(Some("   ")), Mode::Auto);
        assert_eq!(parse_mode(Some("auto")), Mode::Auto);
        assert_eq!(parse_mode(Some("AUTO")), Mode::Auto);
        assert_eq!(parse_mode(Some("default")), Mode::Auto);
        assert_eq!(parse_mode(Some("unrecognized-token")), Mode::Auto);

        for off in ["0", "off", "OFF", "false", "no", "disable", "disabled", " 0 "] {
            assert_eq!(parse_mode(Some(off)), Mode::Off, "token `{off}`");
        }
        for on in ["1", "on", "ON", "true", "yes", "force", "enable", "enabled", " on "] {
            assert_eq!(parse_mode(Some(on)), Mode::On, "token `{on}`");
        }

        // Auto: native Windows AMD hardware adapters only (never Wine, non-AMD, or WARP).
        assert!(should_attempt(Mode::Auto, VENDOR_AMD, false, false));
        assert!(!should_attempt(Mode::Auto, VENDOR_AMD, false, true));
        assert!(!should_attempt(Mode::Auto, VENDOR_AMD, true, false));
        assert!(!should_attempt(Mode::Auto, 0x10de, false, false));
        assert!(!should_attempt(Mode::Auto, 0x8086, false, false));

        // Off: never attempts on any configuration.
        assert!(!should_attempt(Mode::Off, VENDOR_AMD, false, false));
        assert!(!should_attempt(Mode::Off, VENDOR_AMD, false, true));

        // On: forces attempt on hardware adapters, still skips software WARP.
        assert!(should_attempt(Mode::On, VENDOR_AMD, false, false));
        assert!(should_attempt(Mode::On, 0x10de, false, false));
        assert!(!should_attempt(Mode::On, VENDOR_AMD, true, false));
    }

    #[test]
    #[cfg(target_arch = "x86_64")]
    fn repr_c_abi_layouts_and_offsets_match_ags_6_3_1_header() {
        assert_eq!(VERSION, 0x0180_3001);
        assert_eq!(SHADER_INTRINSICS_SPACE_ID, 0x7FFF_0ADE);
        assert_eq!(SHADER_INTRINSICS_SPACE_ID, 2_147_420_894);
        assert_eq!(SHADER_INTRINSICS_UAV_SLOT, 0);

        assert_eq!(size_of::<Configuration>(), 16);
        assert_eq!(offset_of!(Configuration, alloc_callback), 0);
        assert_eq!(offset_of!(Configuration, free_callback), 8);

        assert_eq!(size_of::<GpuInfo>(), 32);
        assert_eq!(offset_of!(GpuInfo, driver_version), 0);
        assert_eq!(offset_of!(GpuInfo, radeon_software_version), 8);
        assert_eq!(offset_of!(GpuInfo, num_devices), 16);
        assert_eq!(offset_of!(GpuInfo, devices), 24);

        assert_eq!(size_of::<CreationParams>(), 32);
        assert_eq!(offset_of!(CreationParams, adapter), 0);
        assert_eq!(offset_of!(CreationParams, iid), 8);
        assert_eq!(offset_of!(CreationParams, feature_level), 24);

        assert_eq!(size_of::<ExtensionParams>(), 32);
        assert_eq!(offset_of!(ExtensionParams, app_name), 0);
        assert_eq!(offset_of!(ExtensionParams, engine_name), 8);
        assert_eq!(offset_of!(ExtensionParams, app_version), 16);
        assert_eq!(offset_of!(ExtensionParams, engine_version), 20);
        assert_eq!(offset_of!(ExtensionParams, uav_slot), 24);

        assert_eq!(size_of::<ReturnedParams>(), 16);
        assert_eq!(offset_of!(ReturnedParams, device), 0);
        assert_eq!(offset_of!(ReturnedParams, extensions_supported), 8);

        assert_eq!(bits::INTRINSICS16, 1 << 0);
        assert_eq!(bits::INTRINSICS17, 1 << 1);
        assert_eq!(bits::USER_MARKERS, 1 << 2);
        assert_eq!(bits::APP_REGISTRATION, 1 << 3);
        assert_eq!(bits::UAV_BIND_SLOT, 1 << 4);
        assert_eq!(bits::INTRINSICS19, 1 << 5);
        assert_eq!(bits::RAY_HIT_TOKEN, 1 << 11);
        assert_eq!(bits::SHADER_CLOCK, 1 << 12);
    }

    #[test]
    fn dll_discovery_follows_priority_order_and_rejects_relative_cwd_paths() {
        let root = TempDir::new("discover");
        let override_dir = root.0.join("custom_override");
        let exe_dir = root.0.join("bin");
        let exe_ags = exe_dir.join("ags");
        let exe_ffx = exe_dir.join("fidelityfx");
        let appdata = root.0.join("LocalAppData");
        let appdata_ags = appdata.join("ReVIve").join("sdk").join("ags");
        for d in [&override_dir, &exe_dir, &exe_ags, &exe_ffx, &appdata_ags] {
            std::fs::create_dir_all(d).unwrap();
        }

        // Relative paths are always ignored (prevents CWD DLL planting).
        let rel_candidates = candidate_dll_paths(
            Some(Path::new("relative_ags")),
            Some(Path::new(".")),
            Some(Path::new("relative_appdata")),
        );
        assert!(rel_candidates.is_empty(), "{rel_candidates:?}");
        assert_eq!(
            initialize_from_path(Path::new("amd_ags_x64.dll")).err(),
            Some(Refusal::Library)
        );

        // When no DLL exists anywhere, discovery returns None cleanly.
        assert_eq!(
            discover_dll_in(Some(&override_dir), Some(&exe_dir), Some(&appdata)),
            None
        );

        // Walk priority bottom-up (5 -> 4 -> 3 -> 2 -> 1).
        let p5 = appdata_ags.join(LIBRARY);
        std::fs::write(&p5, b"stub5").unwrap();
        assert_eq!(
            discover_dll_in(Some(&override_dir), Some(&exe_dir), Some(&appdata)),
            Some(p5)
        );

        let p4 = exe_ffx.join(LIBRARY);
        std::fs::write(&p4, b"stub4").unwrap();
        assert_eq!(
            discover_dll_in(Some(&override_dir), Some(&exe_dir), Some(&appdata)),
            Some(p4)
        );

        let p3 = exe_ags.join(LIBRARY);
        std::fs::write(&p3, b"stub3").unwrap();
        assert_eq!(
            discover_dll_in(Some(&override_dir), Some(&exe_dir), Some(&appdata)),
            Some(p3)
        );

        let p2 = exe_dir.join(LIBRARY);
        std::fs::write(&p2, b"stub2").unwrap();
        assert_eq!(
            discover_dll_in(Some(&override_dir), Some(&exe_dir), Some(&appdata)),
            Some(p2)
        );

        let p1 = override_dir.join(LIBRARY);
        std::fs::write(&p1, b"stub1").unwrap();
        assert_eq!(
            discover_dll_in(Some(&override_dir), Some(&exe_dir), Some(&appdata)),
            Some(p1.clone())
        );

        // Direct absolute `.dll` file path in `REVIVE_AGS_PATH` is also accepted.
        assert_eq!(
            discover_dll_in(Some(&p1), Some(&exe_dir), Some(&appdata)),
            Some(p1)
        );
    }

    #[test]
    fn missing_library_and_packed_extension_bits_degrade_gracefully() {
        let root = TempDir::new("missing");
        let absent = root.0.join(LIBRARY);
        assert_eq!(initialize_from_path(&absent).err(), Some(Refusal::Library));

        assert_eq!(unpack_extensions(pack_state(false, u32::MAX)), 0);
        let packed = pack_state(true, bits::INTRINSICS16 | bits::INTRINSICS19);
        assert_ne!(packed & ACTIVE_BIT, 0);
        let ext = unpack_extensions(packed);
        assert_ne!(ext & bits::INTRINSICS16, 0);
        assert_eq!(ext & bits::INTRINSICS17, 0);
        assert_ne!(ext & bits::INTRINSICS19, 0);

        // Default process state when no AGS device has been created is inactive with all bits false.
        if !active() {
            assert_eq!(extensions(), 0);
            assert!(!intrinsics16_supported());
            assert!(!intrinsics17_supported());
            assert!(!intrinsics19_supported());
        }
    }

    #[test]
    fn try_create_device_returns_none_gracefully_when_dll_is_absent_or_non_amd() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return;
        };
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(0) }) else {
            return;
        };
        // Unless `amd_ags_x64.dll` happens to be installed beside the test runner binary on a real
        // Radeon host, `try_create_device` must return `None` without panicking; if it is installed
        // on a native Radeon host and succeeds, `active()` must match.
        let got = try_create_device(&adapter, D3D_FEATURE_LEVEL_12_0);
        assert_eq!(got.is_some(), active());
    }
}
