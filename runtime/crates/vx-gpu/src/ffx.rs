//! AMD's FidelityFX runtime on the host: the loader
//! `amd_fidelityfx_loader_dx12.dll` and the effect libraries beside it
//! (`amd_fidelityfx_upscaler_dx12.dll`, `amd_fidelityfx_framegeneration_dx12.dll`),
//! from the folder `REVIVE_FSR_PATH` names. FSR upscaling ([`crate::dlss`])
//! and FSR frame generation ([`crate::dlssfg`]) call it through [`api`].
//!
//! The runtime is loaded and called by function pointer, not linked:
//! nothing of AMD's is part of this program. Its API is the public one of
//! the SDK's headers (`ffx_api.h`, `dx12/ffx_api_dx12.h`, `ffx_upscale.h`,
//! `ffx_framegeneration.h`): five calls taking chains of descriptions, each
//! headed by its type and the next in the chain. The loader picks, for each
//! effect, the newest version the device has (FSR 4 on the AMD cards that
//! have it, else FSR 3.1); [`prepare`] says which versions it offers.
//!
//! A second runtime of the same API is DittoSR ([`Library::Ditto`]): one
//! DLL, `amd_fidelityfx_dx12.dll` of its build, from the folder
//! `REVIVE_DITTOSR_PATH` names, else `dittosr\` beside `revive-runtime.exe`. It answers
//! the upscaler itself and, with `frame_gen=1` in the `dittosr.ini` beside
//! it, frame generation with a context of its own (prepare and dispatch
//! alone, as [`crate::fsrfg`] drives it). Without AMD's DLL beside it (as
//! `amd_fidelityfx_dx12.orig.dll`) it is DittoSR alone. Its menu and its
//! keys are left off in that ini (`menu_key=0`: no hook of the swap chain or
//! the queues; `reload_key=0`, `toggle_key=0`: F9 and F10 are the layer's).

use std::ffi::{OsStr, c_void};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use windows::core::Interface;

pub(crate) mod denoiser;

pub(crate) const LOADER_DLL: &str = "amd_fidelityfx_loader_dx12.dll";
pub(crate) const DENOISER_DLL: &str = "amd_fidelityfx_denoiser_dx12.dll";

/// `ffxReturnCode_t` values (`FfxApiReturnCodes`, `ffx_api.h`).
pub const OK: u32 = 0;
pub const ERROR: u32 = 1;
pub const UNKNOWN_DESCTYPE: u32 = 2;
pub const RUNTIME_ERROR: u32 = 3;
pub const NO_PROVIDER: u32 = 4;
pub const MEMORY: u32 = 5;
pub const PARAMETER: u32 = 6;
pub const PROVIDER_NO_SUPPORT_NEW_DESCTYPE: u32 = 7;

/// Description types (`ffx_api.h`, `ffx_api_dx12.h`, `ffx_upscale.h`,
/// `ffx_framegeneration.h`).
pub const QUERY_GET_VERSIONS: u64 = 4;
/// `FFX_API_DESC_TYPE_OVERRIDE_VERSION` (`ffxOverrideVersion`): chained to a
/// creation, it pins the effect to one version id of [`versions`].
pub const OVERRIDE_VERSION: u64 = 5;
pub const QUERY_GET_PROVIDER_VERSION: u64 = 6;
pub const CREATE_BACKEND_DX12: u64 = 0x0000_0002;
pub const CREATE_UPSCALE: u64 = 0x0001_0000;
pub const DISPATCH_UPSCALE: u64 = 0x0001_0001;
pub const QUERY_UPSCALE_JITTER_PHASE_COUNT: u64 = 0x0001_0004;
pub const QUERY_UPSCALE_JITTER_OFFSET: u64 = 0x0001_0005;
pub const DISPATCH_UPSCALE_GENERATEREACTIVEMASK: u64 = 0x0001_0006;
pub const CONFIGURE_UPSCALE_KEYVALUE: u64 = 0x0001_0007;
pub const QUERY_UPSCALE_GPU_MEMORY: u64 = 0x0001_0008;
pub const QUERY_UPSCALE_RESOURCE_REQUIREMENTS: u64 = 0x0001_000A;
pub const CREATE_UPSCALE_VERSION: u64 = 0x0001_000B;
pub const CREATE_FRAMEGENERATION: u64 = 0x0002_0001;
pub const CONFIGURE_FRAMEGENERATION: u64 = 0x0002_0002;
pub const DISPATCH_FRAMEGENERATION: u64 = 0x0002_0003;
pub const DISPATCH_FRAMEGENERATION_PREPARE: u64 = 0x0002_0004;
pub const DISPATCH_FRAMEGENERATION_PREPARE_CAMERAINFO: u64 = 0x0002_000A;
pub const QUERY_FRAMEGENERATION_GPU_MEMORY_USAGE: u64 = 0x0002_0007;
pub const DISPATCH_FRAMEGENERATION_PREPARE_V2: u64 = 0x0002_000C;
pub const CREATE_FRAMEGENERATION_VERSION: u64 = 0x0002_000E;

/// `FfxApiConfigureUpscaleKey` (`ffx_upscale.h`, FidelityFX SDK 2.0).
pub const CONFIGURE_UPSCALE_KEY_FVELOCITYFACTOR: u64 = 0;
pub const CONFIGURE_UPSCALE_KEY_FREACTIVENESSSCALE: u64 = 1;
pub const CONFIGURE_UPSCALE_KEY_FSHADINGCHANGESCALE: u64 = 2;
pub const CONFIGURE_UPSCALE_KEY_FACCUMULATIONADDEDPERFRAME: u64 = 3;
pub const CONFIGURE_UPSCALE_KEY_FMINDISOCCLUSIONACCUMULATION: u64 = 4;

/// `FfxApiResourceState`: the state a resource named in a description is
/// in, and is left in, around the call that records with it.
pub const STATE_UNORDERED_ACCESS: u32 = 1 << 1;
pub const STATE_COMPUTE_READ: u32 = 1 << 2;
pub const STATE_PIXEL_COMPUTE_READ: u32 = (1 << 3) | (1 << 2);

/// `FfxApiResourceState` bits as the legacy D3D12 states the runtime's
/// barriers give them (`ffxGetDX12StateFromResourceState`).
pub(crate) fn legacy_state(state: u32) -> u32 {
    const MAP: [(u32, u32); 9] = [
        (STATE_UNORDERED_ACCESS, 0x8),
        (STATE_COMPUTE_READ, 0x40),
        (1 << 3, 0x80),   // pixel read
        (1 << 4, 0x800),  // copy source
        (1 << 5, 0x400),  // copy destination
        (1 << 6, 0x200),  // indirect argument
        (1 << 8, 0x4),    // render target
        (1 << 9, 0x10),   // depth attachment
        (1 << 0, 0),      // common
    ];
    MAP.iter().filter(|(bit, _)| state & bit != 0).fold(0, |s, (_, legacy)| s | legacy)
}

/// Validates a texture's `FfxApiResourceState` before converting to legacy
/// D3D12 state bits (ported from `skuza-oss/vodka` `ffx.rs`, GPL-3.0-or-later).
/// Read states may combine; write layouts must stand alone; empty/unknown bits
/// return `None` instead of aliasing `COMMON`.
pub(crate) fn texture_legacy_state(state: u32) -> Option<u32> {
    const READS: u32 = STATE_PIXEL_COMPUTE_READ | (1 << 4);
    const SINGLE: u32 = (1 << 0) | STATE_UNORDERED_ACCESS | (1 << 5) | (1 << 8) | (1 << 9);
    let readable = state != 0 && state & !READS == 0;
    (readable || (state.is_power_of_two() && state & SINGLE != 0)).then(|| legacy_state(state))
}

/// `ffxConfigureDescUpscaleKeyValue` (`ffx_upscale.h`).
#[repr(C)]
pub struct ConfigureUpscaleKeyValue {
    pub header: Header,
    pub key: u64,
    pub u64_val: u64,
    pub ptr: *mut c_void,
}

/// `ffxQueryDescUpscaleGetResourceRequirements` (`ffx_upscale.h`).
#[repr(C)]
pub struct UpscaleResourceRequirements {
    pub header: Header,
    pub required_resources: u64,
    pub optional_resources: u64,
}

/// `ffxOverrideVersion`: forces a specific FidelityFX provider version ID
/// (e.g. forcing FSR 3.1.x on RDNA 4 via `REVIVE_FSR_VERSION=3`).
#[repr(C)]
pub struct OverrideVersion {
    pub header: Header,
    pub version_id: u64,
}

/// `FfxApiResourceDescription`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ResourceDescription {
    pub kind: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mip_count: u32,
    pub flags: u32,
    pub usage: u32,
}

/// `FfxApiResource`: a resource named in a description.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Resource {
    pub resource: *mut c_void,
    pub description: ResourceDescription,
    pub state: u32,
}

impl Resource {
    /// None named.
    pub const NONE: Resource = Resource {
        resource: std::ptr::null_mut(),
        description: ResourceDescription { kind: 0, format: 0, width: 0, height: 0, depth: 0, mip_count: 0, flags: 0, usage: 0 },
        state: 0,
    };
}

/// `ffxApiGetSurfaceFormatDX12`: a DXGI format as the runtime names it
/// (0, unknown, for the ones it has none for).
pub fn surface_format(format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> u32 {
    use windows::Win32::Graphics::Dxgi::Common::*;
    match format {
        DXGI_FORMAT_R32G32B32A32_TYPELESS => 1,
        DXGI_FORMAT_R32G32B32A32_UINT => 2,
        DXGI_FORMAT_R32G32B32A32_FLOAT => 3,
        DXGI_FORMAT_R16G16B16A16_FLOAT => 4,
        DXGI_FORMAT_R32G32_FLOAT => 6,
        DXGI_FORMAT_X32_TYPELESS_G8X24_UINT | DXGI_FORMAT_X24_TYPELESS_G8_UINT | DXGI_FORMAT_R8_UINT => 7,
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24_UNORM_X8_TYPELESS | DXGI_FORMAT_R32_UINT => 8,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => 9,
        DXGI_FORMAT_R8G8B8A8_UNORM => 10,
        DXGI_FORMAT_R8G8B8A8_SNORM => 11,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => 12,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => 13,
        DXGI_FORMAT_B8G8R8A8_UNORM => 14,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => 15,
        DXGI_FORMAT_R11G11B10_FLOAT => 16,
        DXGI_FORMAT_R10G10B10A2_UNORM => 17,
        DXGI_FORMAT_R16G16_FLOAT => 18,
        DXGI_FORMAT_R16G16_UINT => 19,
        DXGI_FORMAT_R16_FLOAT => 21,
        DXGI_FORMAT_R16_UINT => 22,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_UNORM => 23,
        DXGI_FORMAT_R16_SNORM => 24,
        DXGI_FORMAT_R8_UNORM | DXGI_FORMAT_A8_UNORM => 25,
        DXGI_FORMAT_R8G8_UNORM => 26,
        DXGI_FORMAT_R8G8_UINT => 27,
        DXGI_FORMAT_R32G8X24_TYPELESS
        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
        | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        | DXGI_FORMAT_D32_FLOAT
        | DXGI_FORMAT_R32_FLOAT => 28,
        DXGI_FORMAT_R9G9B9E5_SHAREDEXP => 29,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => 30,
        DXGI_FORMAT_R32G32_TYPELESS => 31,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => 32,
        DXGI_FORMAT_R16G16_TYPELESS => 33,
        DXGI_FORMAT_R16_TYPELESS => 34,
        DXGI_FORMAT_R8_TYPELESS => 35,
        DXGI_FORMAT_R8G8_TYPELESS => 36,
        DXGI_FORMAT_R32_TYPELESS => 37,
        DXGI_FORMAT_R8_SNORM => 39,
        _ => 0,
    }
}

/// `ffxApiGetResourceDX12`: a texture of the host device in `state`, as a
/// description names it.
pub fn resource(texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource, state: u32) -> Resource {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE1D, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    use windows::Win32::Graphics::Dxgi::Common::*;
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    /// `FfxApiResourceUsage`.
    const DEPTH_TARGET: u32 = 1 << 2;
    const STENCIL_TARGET: u32 = 1 << 5;
    const UAV: u32 = 1 << 1;
    let mut usage = match desc.Format {
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_D32_FLOAT => DEPTH_TARGET,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => DEPTH_TARGET | STENCIL_TARGET,
        _ => 0,
    };
    if desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        usage |= UAV;
    }
    // `FfxApiResourceType` (`ffxApiGetResourceDX12`): buffer 0, 1D 1, 2D 2,
    // cube 3 (a 2D texture of six layers), 3D 4.
    let kind = match (desc.Dimension, desc.DepthOrArraySize) {
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, _) => 1,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 6) => 3,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, _) => 2,
        (D3D12_RESOURCE_DIMENSION_TEXTURE3D, _) => 4,
        _ => 0,
    };
    Resource {
        resource: texture.as_raw(),
        description: ResourceDescription {
            kind,
            format: surface_format(desc.Format),
            width: desc.Width as u32,
            height: desc.Height,
            depth: u32::from(desc.DepthOrArraySize),
            mip_count: u32::from(desc.MipLevels),
            flags: 0,
            usage,
        },
        state,
    }
}

/// `ffxApiHeader`: every description starts with one.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub kind: u64,
    pub next: *mut Header,
}

impl Header {
    pub const fn new(kind: u64) -> Self {
        Self { kind, next: std::ptr::null_mut() }
    }
}

/// `ffxCreateBackendDX12Desc`: chained to an effect's creation, the device
/// it runs on.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BackendDx12 {
    pub header: Header,
    pub device: *mut c_void,
}

/// Alias matching AMD's `ffxCreateBackendDX12Desc` header struct name.
#[allow(dead_code)]
pub(crate) type CreateBackendDX12Desc = BackendDx12;

/// `ffxQueryDescGetVersions`.
#[repr(C)]
struct GetVersions {
    header: Header,
    create_desc_type: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const u8,
}

/// `ffxQueryGetProviderVersion`.
#[repr(C)]
pub struct ProviderVersion {
    pub header: Header,
    pub id: u64,
    pub name: *const u8,
}

pub type Context = *mut c_void;
type Create = unsafe extern "C" fn(*mut Context, *mut Header, *const c_void) -> u32;
type Destroy = unsafe extern "C" fn(*mut Context, *const c_void) -> u32;
type Configure = unsafe extern "C" fn(*mut Context, *const Header) -> u32;
type Query = unsafe extern "C" fn(*mut Context, *mut Header) -> u32;
type Dispatch = unsafe extern "C" fn(*mut Context, *const Header) -> u32;

/// The runtime's five calls. A context is not thread-safe
/// (`frame-interpolation-api.md`, "Thread safety"): each is used under a
/// lock of its own.
pub struct Api {
    pub create: Create,
    pub destroy: Destroy,
    pub configure: Configure,
    pub query: Query,
    pub dispatch: Dispatch,
}

/// The FidelityFX runtimes the layer can load: AMD's, and DittoSR's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Library {
    Amd,
    Ditto,
}

impl Library {
    fn index(self) -> usize {
        self as usize
    }

    /// The upscaler's name in lines and the menu.
    pub fn name(self) -> &'static str {
        match self {
            Library::Amd => "FSR",
            Library::Ditto => "DittoSR",
        }
    }
}

static API: [OnceLock<Api>; 2] = [const { OnceLock::new() }; 2];

/// The runtime, once [`prepare`] loaded it.
pub fn api(library: Library) -> Option<&'static Api> {
    API[library.index()].get()
}

/// Whether the host D3D12 device is already removed (ported from
/// `skuza-oss/vodka` `ffx.rs`, GPL-3.0-or-later). Avoids calling into
/// FidelityFX DLLs that dereference null device objects after TDR.
pub fn device_removed() -> bool {
    crate::descriptor::host::device_removed().is_some()
}

/// Queries the required and optional input resource bitmasks reported by the
/// active upscaler provider (`ffxQueryDescUpscaleGetResourceRequirements`).
pub fn upscale_resource_requirements(library: Library, context: &mut Context) -> Option<(u64, u64)> {
    let api = api(library)?;
    let mut q = UpscaleResourceRequirements {
        header: Header::new(QUERY_UPSCALE_RESOURCE_REQUIREMENTS),
        required_resources: 0,
        optional_resources: 0,
    };
    // SAFETY: live context created by `library` and stack-owned query descriptor.
    if unsafe { (api.query)(context, &mut q.header) } == OK {
        Some((q.required_resources, q.optional_resources))
    } else {
        None
    }
}

/// Configures a float key/value override on an upscaler context
/// (`ffxConfigureDescUpscaleKeyValue`, FidelityFX SDK 2.0 `ffx_upscale.h`).
pub fn configure_upscale_f32(library: Library, context: &mut Context, key: u64, mut value: f32) -> u32 {
    let Some(api) = api(library) else { return ERROR };
    let desc = ConfigureUpscaleKeyValue {
        header: Header::new(CONFIGURE_UPSCALE_KEYVALUE),
        key,
        u64_val: 0,
        ptr: std::ptr::from_mut(&mut value).cast(),
    };
    // SAFETY: live context and stack-owned `desc`/`value` alive across the call.
    unsafe { (api.configure)(context, &desc.header) }
}

/// A [`BackendDx12`] for the host device; `None` before the device is made.
pub fn backend() -> Option<BackendDx12> {
    let host = crate::host::host()?;
    Some(BackendDx12 { header: Header::new(CREATE_BACKEND_DX12), device: host.device.as_raw() })
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn export(module: usize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: a loaded module and a terminated name.
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!("the FidelityFX loader has no {}", name.to_string_lossy())),
    }
}

/// The versions the runtime offers on `device` for an effect,
/// newest first as the runtime lists them: `(id, name)`.
pub(crate) fn versions_for_device(library: Library, create_desc_type: u64, device: *mut c_void) -> Vec<(u64, String)> {
    if device.is_null() {
        return Vec::new();
    }
    let Some(api) = api(library) else { return Vec::new() };
    let mut count = 0u64;
    let mut q = GetVersions {
        header: Header::new(QUERY_GET_VERSIONS),
        create_desc_type,
        device,
        count: &mut count,
        ids: std::ptr::null_mut(),
        names: std::ptr::null_mut(),
    };
    // SAFETY: the runtime's query with no context; it writes the count.
    if unsafe { (api.query)(std::ptr::null_mut(), &mut q.header) } != OK || count == 0 {
        return Vec::new();
    }
    let mut ids = vec![0u64; count as usize];
    let mut names = vec![std::ptr::null::<u8>(); count as usize];
    q.ids = ids.as_mut_ptr();
    q.names = names.as_mut_ptr();
    // SAFETY: arrays of `count` entries, as the first call said.
    if unsafe { (api.query)(std::ptr::null_mut(), &mut q.header) } != OK {
        return Vec::new();
    }
    ids.iter()
        .zip(&names)
        .take(count as usize)
        .map(|(&id, &name)| {
            let text = if name.is_null() {
                String::from("?")
            } else {
                // SAFETY: a terminated string the runtime keeps.
                unsafe { std::ffi::CStr::from_ptr(name.cast()) }.to_string_lossy().into_owned()
            };
            (id, text)
        })
        .collect()
}

/// The versions the runtime offers on the host device for an effect,
/// newest first as the runtime lists them: (id, name).
pub fn versions(library: Library, create_desc_type: u64) -> Vec<(u64, String)> {
    let Some(host) = crate::host::host() else { return Vec::new() };
    versions_for_device(library, create_desc_type, host.device.as_raw())
}

/// Parses a PE file's `VS_FIXEDFILEINFO` version resource (`[major, minor, build, revision]`).
fn file_version_bytes(file: &[u8]) -> Option<[u16; 4]> {
    let start = [0xFEEF_04BD_u32.to_le_bytes(), 0x0001_0000_u32.to_le_bytes()].concat();
    let at = file.windows(start.len()).position(|w| w == start)?;
    let u32_at = |off: usize| Some(u32::from_le_bytes(file.get(off..off + 4)?.try_into().ok()?));
    let (most, least) = (u32_at(at + 8)?, u32_at(at + 12)?);
    Some([
        (most >> 16) as u16,
        most as u16,
        (least >> 16) as u16,
        least as u16,
    ])
}

/// Reads the `VS_FIXEDFILEINFO` file version (`[major, minor, build, revision]`) of a DLL on disk.
#[allow(dead_code)]
pub(crate) fn file_version(path: &Path) -> Option<[u16; 4]> {
    let bytes = std::fs::read(path).ok()?;
    file_version_bytes(&bytes)
}

/// The version a made context runs, as the runtime names it.
pub fn provider(library: Library, context: &mut Context) -> Option<String> {
    let api = api(library)?;
    let mut q = ProviderVersion { header: Header::new(QUERY_GET_PROVIDER_VERSION), id: 0, name: std::ptr::null() };
    // SAFETY: a context the runtime made; it writes the name's pointer.
    if unsafe { (api.query)(context, &mut q.header) } != OK || q.name.is_null() {
        return None;
    }
    // SAFETY: a terminated string the runtime keeps.
    Some(unsafe { std::ffi::CStr::from_ptr(q.name.cast()) }.to_string_lossy().into_owned())
}

/// Loads a runtime once the host device is made: AMD's from
/// `REVIVE_FSR_PATH`, DittoSR's from `REVIVE_DITTOSR_PATH` (else `dittosr\`
/// beside `revive-runtime.exe`). Ok: the line to print, with the versions offered on
/// this device; Err: why it is not there. Calling again returns the first
/// answer.
pub fn prepare(library: Library) -> Result<String, String> {
    static ANSWER: [OnceLock<Result<String, String>>; 2] = [const { OnceLock::new() }; 2];
    ANSWER[library.index()].get_or_init(|| load(library)).clone()
}

/// Resolves `<exe_dir>\<dir_name>` as a fallback folder beside `revive-runtime.exe`.
fn beside_exe(dir_name: &str) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("the executable's folder is not known ({e})"))?;
    let beside = exe.parent().map(|d| d.join(dir_name)).ok_or("the executable has no folder")?;
    Ok(beside.display().to_string())
}

fn clean_env_folder(raw: Option<&OsStr>) -> Option<PathBuf> {
    let raw = raw?;
    let path = match raw.to_str() {
        Some(s) => {
            let trimmed = s.trim().trim_matches('"').trim();
            if trimmed.is_empty() {
                return None;
            }
            PathBuf::from(trimmed)
        }
        None => {
            if raw.is_empty() {
                return None;
            }
            PathBuf::from(raw)
        }
    };
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")) {
        path.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf)
    } else {
        Some(path)
    }
}

/// Ordered candidate folders for AMD FidelityFX SDK DLLs:
/// 1. `REVIVE_FSR_PATH` (when non-empty)
/// 2. `<exe_dir>\fidelityfx`
/// 3. `<exe_dir>\fsr`
/// 4. `%LOCALAPPDATA%\ReVIve\sdk\fidelityfx` (only when `LOCALAPPDATA` is absolute)
pub(crate) fn amd_candidate_folders_in(
    fsr_path_env: Option<&OsStr>,
    exe_dir: Option<&Path>,
    local_appdata: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::with_capacity(4);
    let mut push_unique = |dir: PathBuf| {
        if dir.as_os_str().is_empty() {
            return;
        }
        let key = dir.join(LOADER_DLL);
        let key_lossy = key.to_string_lossy();
        if !out
            .iter()
            .any(|existing| existing.join(LOADER_DLL).to_string_lossy().eq_ignore_ascii_case(&key_lossy))
        {
            out.push(dir);
        }
    };
    if let Some(env_dir) = clean_env_folder(fsr_path_env) {
        push_unique(env_dir);
    }
    if let Some(dir) = exe_dir.filter(|p| !p.as_os_str().is_empty()) {
        push_unique(dir.join("fidelityfx"));
        push_unique(dir.join("fsr"));
    }
    if let Some(appdata) = local_appdata.filter(|p| !p.as_os_str().is_empty() && p.is_absolute()) {
        push_unique(appdata.join("ReVIve").join("sdk").join("fidelityfx"));
    }
    out
}

fn resolve_amd_sdk_folder_in(
    fsr_path_env: Option<&OsStr>,
    exe_dir: Option<&Path>,
    local_appdata: Option<&Path>,
) -> Option<PathBuf> {
    let candidates = amd_candidate_folders_in(fsr_path_env, exe_dir, local_appdata);
    candidates
        .iter()
        .find(|dir| dir.join(LOADER_DLL).is_file())
        .or_else(|| candidates.iter().find(|dir| dir.is_dir()))
        .cloned()
}

fn resolve_amd_loader_dll_in(
    fsr_path_env: Option<&OsStr>,
    exe_dir: Option<&Path>,
    local_appdata: Option<&Path>,
) -> Result<PathBuf, String> {
    let candidates = amd_candidate_folders_in(fsr_path_env, exe_dir, local_appdata);
    if let Some(dir) = candidates.iter().find(|dir| dir.join(LOADER_DLL).is_file()) {
        return Ok(dir.join(LOADER_DLL));
    }
    if let Some(env_dir) = clean_env_folder(fsr_path_env) {
        return Ok(env_dir.join(LOADER_DLL));
    }
    Err(
        "REVIVE_FSR_PATH unset (and no fidelityfx\\ or fsr\\ folder beside the executable, nor %LOCALAPPDATA%\\ReVIve\\sdk\\fidelityfx\\)"
            .to_owned(),
    )
}

static LOADED_AMD_FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// Returns the resolved folder holding `amd_fidelityfx_loader_dx12.dll`, or the
/// first existing folder among the 4 AMD FidelityFX SDK search candidates.
#[allow(dead_code)]
pub(crate) fn amd_sdk_folder() -> Option<PathBuf> {
    if let Some(loaded) = LOADED_AMD_FOLDER.get() {
        return Some(loaded.clone());
    }
    let fsr_env = vx_core::env::var_os("REVIVE_FSR_PATH");
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    resolve_amd_sdk_folder_in(fsr_env.as_deref(), exe_dir.as_deref(), local_appdata.as_deref())
}

/// The DLL to load for `library`, or why there is none to look for.
fn library_path(library: Library) -> Result<String, String> {
    match library {
        Library::Amd => {
            let fsr_env = vx_core::env::var_os("REVIVE_FSR_PATH");
            let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
            let local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
            resolve_amd_loader_dll_in(fsr_env.as_deref(), exe_dir.as_deref(), local_appdata.as_deref())
                .map(|p| p.display().to_string())
        }
        Library::Ditto => {
            let named = |var: &str| vx_core::env::var(var).ok().filter(|p| !p.trim().is_empty());
            let folder = match named("REVIVE_DITTOSR_PATH") {
                Some(folder) => folder,
                None => beside_exe("dittosr")?,
            };
            Ok(format!(r"{}\amd_fidelityfx_dx12.dll", folder.trim_end_matches(['\\', '/'])))
        }
    }
}

/// Preloads `<folder>\amd_fidelityfx_denoiser_dx12.dll` if present so AMD's
/// `amd_fidelityfx_loader_dx12.dll` reuses the already-loaded module handle
/// even when the SDK lives outside `<exe_dir>` (e.g. `%LOCALAPPDATA%\ReVIve\sdk\fidelityfx`).
/// Missing or unloadable denoiser DLLs never fail upscaler or frame generation loading.
fn preload_amd_denoiser(folder: &Path) {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    let denoiser_path = folder.join(DENOISER_DLL);
    if !denoiser_path.is_file() {
        tracing::debug!(
            path = %denoiser_path.display(),
            "FidelityFX: optional denoiser provider DLL not present"
        );
        return;
    }
    let w = wide(&denoiser_path.display().to_string());
    // SAFETY: NUL-terminated UTF-16 absolute/resolved path to an existing file.
    let module = unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if module.is_null() {
        tracing::debug!(
            path = %denoiser_path.display(),
            "FidelityFX: optional denoiser provider DLL could not be preloaded; continuing without denoiser"
        );
    } else {
        tracing::debug!(
            path = %denoiser_path.display(),
            version = ?file_version(&denoiser_path),
            "FidelityFX: preloaded denoiser provider DLL"
        );
    }
}

/// Loads the `Library` DLL exports once and populates [`API`] without requiring
/// `crate::host::host()` (so callers that already hold an `ID3D12Device` can
/// load the AMD FidelityFX runtime directly).
pub(crate) fn ensure_loaded_api(library: Library) -> Result<(&'static Api, String), String> {
    static LOADED_PATH: [OnceLock<Result<String, String>>; 2] = [const { OnceLock::new() }; 2];
    let path_res = LOADED_PATH[library.index()].get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
        let path = library_path(library)?;
        let path_ref = Path::new(&path);
        if !path_ref.is_file() {
            return Err(format!("no {path}"));
        }
        let w = wide(&path);
        // SAFETY: a terminated path. The altered search finds the effect
        // libraries the loader loads from its own folder.
        let module = unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if module.is_null() {
            return Err(format!("{path} could not be loaded"));
        }
        if library == Library::Amd
            && let Some(folder) = path_ref.parent()
        {
            let _ = LOADED_AMD_FOLDER.set(folder.to_path_buf());
            preload_amd_denoiser(folder);
        }
        let module = module as usize;
        let (create, destroy, configure, query, dispatch) = (
            export(module, c"ffxCreateContext")?,
            export(module, c"ffxDestroyContext")?,
            export(module, c"ffxConfigure")?,
            export(module, c"ffxQuery")?,
            export(module, c"ffxDispatch")?,
        );
        // SAFETY: the loader's exports, of these signatures (`ffx_api.h`).
        let api = unsafe {
            Api {
                create: std::mem::transmute::<usize, Create>(create),
                destroy: std::mem::transmute::<usize, Destroy>(destroy),
                configure: std::mem::transmute::<usize, Configure>(configure),
                query: std::mem::transmute::<usize, Query>(query),
                dispatch: std::mem::transmute::<usize, Dispatch>(dispatch),
            }
        };
        let _ = API[library.index()].set(api);
        Ok(path)
    });
    let path = path_res.as_ref().map_err(Clone::clone)?;
    let api = API[library.index()].get().ok_or_else(|| "FidelityFX API table missing after load".to_owned())?;
    Ok((api, path.clone()))
}

fn load(library: Library) -> Result<String, String> {
    crate::host::host().ok_or("no host D3D12 device")?;
    let (_, path) = ensure_loaded_api(library)?;
    let names = |kind| {
        let v: Vec<String> = versions(library, kind).into_iter().map(|(_, name)| name).collect();
        if v.is_empty() { "none".to_owned() } else { v.join(", ") }
    };
    let upscaler = names(CREATE_UPSCALE);
    match library {
        Library::Amd => {
            let framegeneration = names(CREATE_FRAMEGENERATION);
            Ok(format!("FidelityFX loader {path}; upscaler versions {upscaler}; frame generation versions {framegeneration}"))
        }
        // (DittoSR lists no frame generation versions: its own context is
        // made where its ini has `frame_gen=1`.)
        Library::Ditto => Ok(format!("DittoSR {path}; upscaler versions {upscaler}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vx-gpu-ffx-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[test]
    fn amd_candidate_folders_follow_four_step_priority_and_reject_relative_appdata() {
        let candidates = amd_candidate_folders_in(
            Some(OsStr::new(r#" "D:\custom_ffx" "#)),
            Some(Path::new(r"E:\runtime")),
            Some(Path::new(r"C:\LocalAppData")),
        );
        assert_eq!(
            candidates,
            vec![
                PathBuf::from(r"D:\custom_ffx"),
                PathBuf::from(r"E:\runtime\fidelityfx"),
                PathBuf::from(r"E:\runtime\fsr"),
                PathBuf::from(r"C:\LocalAppData\ReVIve\sdk\fidelityfx"),
            ]
        );

        // Relative LOCALAPPDATA and empty REVIVE_FSR_PATH are rejected.
        let rel = amd_candidate_folders_in(
            Some(OsStr::new("   ")),
            Some(Path::new(r"E:\runtime")),
            Some(Path::new(r"relative\appdata")),
        );
        assert_eq!(
            rel,
            vec![
                PathBuf::from(r"E:\runtime\fidelityfx"),
                PathBuf::from(r"E:\runtime\fsr"),
            ]
        );
    }

    #[test]
    fn amd_discovery_prefers_loader_dll_in_priority_order_and_falls_back_to_existing_folder() {
        let root = scratch_dir("discovery");
        let env_dir = root.join("env_ffx");
        let exe_dir = root.join("exe");
        let exe_fidelityfx = exe_dir.join("fidelityfx");
        let exe_fsr = exe_dir.join("fsr");
        let appdata = root.join("appdata");
        let sdk_fidelityfx = appdata.join("ReVIve").join("sdk").join("fidelityfx");

        std::fs::create_dir_all(&exe_fidelityfx).unwrap();
        std::fs::create_dir_all(&sdk_fidelityfx).unwrap();

        // No loader DLL yet: `resolve_amd_sdk_folder_in` returns the first existing candidate (`exe\fidelityfx`).
        assert_eq!(
            resolve_amd_sdk_folder_in(None, Some(&exe_dir), Some(&appdata)),
            Some(exe_fidelityfx.clone())
        );
        assert!(resolve_amd_loader_dll_in(None, Some(&exe_dir), Some(&appdata)).is_err());

        // Install loader DLL in `%LOCALAPPDATA%\ReVIve\sdk\fidelityfx`: wins over empty `exe\fidelityfx`!
        std::fs::write(sdk_fidelityfx.join(LOADER_DLL), b"MZ").unwrap();
        assert_eq!(
            resolve_amd_sdk_folder_in(None, Some(&exe_dir), Some(&appdata)),
            Some(sdk_fidelityfx.clone())
        );
        assert_eq!(
            resolve_amd_loader_dll_in(None, Some(&exe_dir), Some(&appdata)).unwrap(),
            sdk_fidelityfx.join(LOADER_DLL)
        );

        // Install loader DLL in `exe\fsr`: step 3 beats step 4 (`%LOCALAPPDATA%`).
        std::fs::create_dir_all(&exe_fsr).unwrap();
        std::fs::write(exe_fsr.join(LOADER_DLL), b"MZ").unwrap();
        assert_eq!(
            resolve_amd_sdk_folder_in(None, Some(&exe_dir), Some(&appdata)),
            Some(exe_fsr.clone())
        );

        // Install loader DLL in `exe\fidelityfx`: step 2 beats step 3 (`exe\fsr`).
        std::fs::write(exe_fidelityfx.join(LOADER_DLL), b"MZ").unwrap();
        assert_eq!(
            resolve_amd_sdk_folder_in(None, Some(&exe_dir), Some(&appdata)),
            Some(exe_fidelityfx.clone())
        );

        // Install loader DLL in `REVIVE_FSR_PATH`: step 1 beats step 2 (`exe\fidelityfx`).
        std::fs::create_dir_all(&env_dir).unwrap();
        std::fs::write(env_dir.join(LOADER_DLL), b"MZ").unwrap();
        assert_eq!(
            resolve_amd_sdk_folder_in(Some(env_dir.as_os_str()), Some(&exe_dir), Some(&appdata)),
            Some(env_dir.clone())
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn surface_format_maps_denoiser_formats_to_ffx_api_types_enum() {
        use windows::Win32::Graphics::Dxgi::Common::*;
        assert_eq!(surface_format(DXGI_FORMAT_R16G16B16A16_FLOAT), 4);
        assert_eq!(surface_format(DXGI_FORMAT_R10G10B10A2_UNORM), 17);
        assert_eq!(surface_format(DXGI_FORMAT_R32_FLOAT), 28);
        assert_eq!(surface_format(DXGI_FORMAT_R16G16_FLOAT), 18);
        assert_eq!(surface_format(DXGI_FORMAT_R8G8B8A8_UNORM), 10);
    }

    #[test]
    fn file_version_parses_vs_fixedfileinfo() {
        let mut blob = vec![0u8; 32];
        let words: [u32; 4] = [
            0xFEEF_04BD,
            0x0001_0000,
            (1 << 16) | 2,
            (1 << 16) | 4555,
        ];
        for w in words {
            blob.extend_from_slice(&w.to_le_bytes());
        }
        blob.extend_from_slice(&[0u8; 16]);
        assert_eq!(file_version_bytes(&blob), Some([1, 2, 1, 4555]));
        assert_eq!(file_version_bytes(b"not a pe"), None);
    }
}
