//! `revive-runtime nv-profile`: NVIDIA's shader heap for the game, through the driver's own profiles.
//!
//! Originally ported from Darner (`nvprofile.rs`, GPL-3.0-or-later).
//! DXCache settings and collision handling are adapted from Xiaohu.
//! The driver keeps compiled pipelines in a shader heap of 512 MiB by default.
//! A larger heap mitigates exhaustion. The separate on-disk DXCache can use a
//! dedicated directory and a per-profile size limit.

use std::ffi::c_void;
use std::path::{Component, Path, PathBuf, Prefix};

use anyhow::{Context, Result, bail};

/// The driver setting: the size of the shader heap, in bytes (a DWORD).
pub const SHADER_HEAP_SETTING: u32 = 0x001A_BC0F;
const SHADER_DISK_CACHE_PATH: u32 = 0x0019_9FFF;
const SHADER_DISK_CACHE_MAX_SIZE: u32 = 0x00AC_8497;
const SHADER_DISK_CACHE_ENABLED: u32 = 0x0019_8FFF;
const UNLIMITED: u32 = u32::MAX;
const MIN_DXCACHE_MIB: u32 = 4096;
const MAX_DXCACHE_MIB: u32 = 1_048_576;
const MAX_DXCACHE_DIR_UTF16: usize = 230; // Leave room for the driver's .nvph filename.
const NVDRS_DWORD_TYPE: u32 = 0;
const NVDRS_WSTRING_TYPE: u32 = 3;
/// Our profile's name.
pub const PROFILE: &str = "ReVIve (shader heap)";
/// Our profile's name before Project ReVIve's rename: found, updated and removed as ours, so that
/// an older install's profile is not left behind (or doubled).
pub const OLD_PROFILES: [&str; 1] = ["VictoryX (shader heap)"];
/// The runtime's executable, and its name before the rename (older installs, kept in the profile).
pub const EXES: [&str; 2] = ["revive-runtime.exe", "victory.exe"];
/// The sizes offered, MiB.
pub const SIZES_MB: [u32; 2] = [1024, 2048];

const UNICODE_LEN: usize = 2048;
type Unicode = [u16; UNICODE_LEN];

const OK: i32 = 0;
const SETTING_NOT_FOUND: i32 = -160;
const PROFILE_NOT_FOUND: i32 = -163;
const EXECUTABLE_NOT_FOUND: i32 = -166;
const INVALID_USER_PRIVILEGE: i32 = -137;
const ACCESS_DENIED: i32 = -175;

/// What a refused write of the driver's settings says to the user: NvAPI
/// answers [`INVALID_USER_PRIVILEGE`] outside an administrator prompt, and
/// depending on the driver it does so already at the first write (setting,
/// profile, application), not only when the session is saved.
fn write_failed(call: &str, status: i32) -> anyhow::Error {
    if matches!(status, INVALID_USER_PRIVILEGE | ACCESS_DENIED) {
        anyhow::anyhow!(
            "{call}: the driver refused the change ({status}): run this from an administrator prompt (right-click Terminal or PowerShell, Run as administrator)"
        )
    } else {
        anyhow::anyhow!("{call} failed ({status})")
    }
}

const fn version<T>(v: u32) -> u32 {
    size_of::<T>() as u32 | (v << 16)
}

#[repr(C)]
struct Profile {
    version: u32,
    name: Unicode,
    gpu_support: u32,
    is_predefined: u32,
    num_apps: u32,
    num_settings: u32,
}

#[repr(C)]
struct Application {
    version: u32,
    is_predefined: u32,
    app_name: Unicode,
    friendly_name: Unicode,
    launcher: Unicode,
}

#[repr(C)]
struct Setting {
    version: u32,
    name: Unicode,
    id: u32,
    kind: u32,
    location: u32,
    is_current_predefined: u32,
    is_predefined_valid: u32,
    predefined: [u8; 4100],
    current: [u8; 4100],
}

const _: () = assert!(size_of::<Profile>() == 4116);
const _: () = assert!(size_of::<Application>() == 12296);
const _: () = assert!(size_of::<Setting>() == 12320);

impl Setting {
    fn new(id: u32, kind: u32) -> Box<Self> {
        let mut setting = zeroed::<Self>();
        setting.version = version::<Self>(1);
        setting.id = id;
        setting.kind = kind;
        setting
    }

    fn dword(id: u32, value: u32) -> Box<Self> {
        let mut setting = Self::new(id, NVDRS_DWORD_TYPE);
        setting.current[..4].copy_from_slice(&value.to_le_bytes());
        setting
    }

    fn wstring(id: u32, value: &str) -> Result<Box<Self>> {
        if value.contains('\0') || value.encode_utf16().count() >= UNICODE_LEN {
            bail!("invalid NVIDIA DRS string for setting {id:#010x}");
        }
        let mut setting = Self::new(id, NVDRS_WSTRING_TYPE);
        for (pair, unit) in setting.current.chunks_exact_mut(2).zip(value.encode_utf16()) {
            pair.copy_from_slice(&unit.to_le_bytes());
        }
        Ok(setting)
    }

    fn dword_value(&self) -> u32 {
        u32::from_le_bytes(self.current[..4].try_into().expect("4 bytes"))
    }

    fn wstring_value(&self) -> String {
        let units: Vec<u16> = self.current[..2 * UNICODE_LEN]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .take_while(|&unit| unit != 0)
            .collect();
        String::from_utf16_lossy(&units)
    }
}

fn unicode(s: &str) -> Box<Unicode> {
    let mut out = Box::new([0u16; UNICODE_LEN]);
    for (slot, unit) in out.iter_mut().take(UNICODE_LEN - 1).zip(s.encode_utf16()) {
        *slot = unit;
    }
    out
}

fn from_unicode(s: &Unicode) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

fn zeroed<T>() -> Box<T> {
    // SAFETY: every structure here is plain integers and arrays of them; all zero is valid.
    unsafe { Box::new(std::mem::zeroed()) }
}

pub fn bytes_of(mb: u32) -> u32 {
    mb << 20
}

/// Capture the real executable before `REVIVE_HOST_NAME` masks it for mods.
#[cfg(test)]
pub fn own_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| EXES[0].to_owned())
}

pub fn exe_names(own: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let candidates = EXES
        .into_iter()
        .chain(own)
        .chain(extra.iter().map(String::as_str));
    for name in candidates {
        let name = name.rsplit(['\\', '/']).next().unwrap_or(name).trim();
        if name.is_empty() {
            continue;
        }
        let name = if name.to_ascii_lowercase().ends_with(".exe") {
            name.to_owned()
        } else {
            format!("{name}.exe")
        };
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    names
}

/// DRS accepts a DOS/UNC path for lookup, but applications are registered by basename.
fn lookup_name(exe: &str) -> Result<String> {
    let mut name = exe.replace('/', "\\");
    if name.contains('\0') || name.split('\\').any(|part| part.ends_with(['.', ' '])) {
        bail!("invalid executable name: {exe:?}");
    }
    let path = Path::new(&name);
    match path.components().next() {
        Some(Component::Prefix(prefix)) if path.is_absolute() => match prefix.kind() {
            Prefix::VerbatimDisk(_) => name.replace_range(..4, ""),
            Prefix::VerbatimUNC(_, _) => name.replace_range(..8, r"\\"),
            Prefix::Disk(_) | Prefix::UNC(_, _) => (),
            _ => bail!("expected a DOS or UNC executable path"),
        },
        Some(Component::Normal(_)) if !name.contains(['\\', ':']) => (),
        _ => bail!("use a full executable path or a bare executable name"),
    }
    let file = basename(&name);
    if file.is_empty() || file.contains([':', '*', '?', '"', '<', '>', '|']) || file.chars().any(|c| c.is_control()) {
        bail!("invalid executable basename: {file:?}");
    }
    if !file.to_ascii_lowercase().ends_with(".exe") {
        name.push_str(".exe");
    }
    if name.encode_utf16().count() >= UNICODE_LEN {
        bail!("executable name exceeds the NVIDIA DRS string limit");
    }
    Ok(name)
}

pub fn own_path() -> Option<String> {
    lookup_name(std::env::current_exe().ok()?.to_str()?).ok()
}

fn basename(exe: &str) -> &str {
    exe.rsplit('\\').next().unwrap_or(exe)
}

pub fn parse_dxcache_mb(raw: &str) -> std::result::Result<u32, String> {
    if raw.eq_ignore_ascii_case("unlimited") {
        return Ok(UNLIMITED);
    }
    raw.parse::<u32>()
        .ok()
        .filter(|mb| (MIN_DXCACHE_MIB..=MAX_DXCACHE_MIB).contains(mb))
        .ok_or_else(|| format!("use {MIN_DXCACHE_MIB}..={MAX_DXCACHE_MIB} MiB or unlimited"))
}

fn normalize_dxcache_dir(path: &Path) -> Result<(String, u8)> {
    let raw = path.to_str().context("DXCache path is not valid Unicode")?;
    let raw = raw.replace('/', "\\");
    let mut parts = Path::new(&raw).components();
    let (Some(Component::Prefix(prefix)), Some(Component::RootDir)) = (parts.next(), parts.next()) else {
        bail!("DXCache needs an absolute local DOS path");
    };
    let drive = match prefix.kind() {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive.to_ascii_uppercase(),
        _ => bail!("DXCache needs an absolute local DOS path"),
    };
    let mut normalized = format!("{}:", char::from(drive));
    for part in parts {
        let Component::Normal(part) = part else {
            bail!("DXCache path contains a relative component");
        };
        let part = part.to_str().context("DXCache path is not valid Unicode")?;
        if part.ends_with(['.', ' ']) || part.contains(['\0', ':', '*', '?', '"', '<', '>', '|']) {
            bail!("invalid DXCache path component: {part:?}");
        }
        normalized.push('\\');
        normalized.push_str(part);
    }
    if normalized.len() == 2 || normalized.encode_utf16().count() > MAX_DXCACHE_DIR_UTF16 {
        bail!("DXCache needs a dedicated subdirectory at most {MAX_DXCACHE_DIR_UTF16} UTF-16 units long");
    }
    Ok((normalized, drive))
}

fn prepare_dxcache_dir(path: &Path) -> Result<String> {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    // Win32 DRIVE_FIXED and DRIVE_RAMDISK. Both are supported by the reference.
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_RAMDISK: u32 = 6;
    let (dir, drive) = normalize_dxcache_dir(path)?;
    let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: root is a NUL-terminated drive root, for example C:\.
    if !matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, DRIVE_FIXED | DRIVE_RAMDISK) {
        bail!("NVIDIA DXCache requires a local fixed drive or RAM disk");
    }
    vx_core::config::cache_dir_at(Path::new(&dir))?;
    Ok(dir)
}

type Session = *mut c_void;
type Handle = *mut c_void;

struct Api {
    create_session: unsafe extern "C" fn(*mut Session) -> i32,
    destroy_session: unsafe extern "C" fn(Session) -> i32,
    load_settings: unsafe extern "C" fn(Session) -> i32,
    save_settings: unsafe extern "C" fn(Session) -> i32,
    find_profile: unsafe extern "C" fn(Session, *const u16, *mut Handle) -> i32,
    create_profile: unsafe extern "C" fn(Session, *mut Profile, *mut Handle) -> i32,
    delete_profile: unsafe extern "C" fn(Session, Handle) -> i32,
    create_application: unsafe extern "C" fn(Session, Handle, *mut Application) -> i32,
    find_application: unsafe extern "C" fn(Session, *const u16, *mut Handle, *mut Application) -> i32,
    set_setting: unsafe extern "C" fn(Session, Handle, *mut Setting) -> i32,
    get_setting: unsafe extern "C" fn(Session, Handle, u32, *mut Setting) -> i32,
    get_profile_info: unsafe extern "C" fn(Session, Handle, *mut Profile) -> i32,
    get_current_global_profile: unsafe extern "C" fn(Session, *mut Handle) -> i32,
}

impl Api {
    fn load() -> Result<Self> {
        use windows_sys::Win32::System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        };
        let name: Vec<u16> = "nvapi64.dll\0".encode_utf16().collect();
        let module = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            bail!("nvapi64.dll is not on this PC: no NVIDIA driver, nothing to do");
        }
        let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }
            .context("nvapi64.dll has no nvapi_QueryInterface")?;
        let query: unsafe extern "C" fn(u32) -> *mut c_void = unsafe { std::mem::transmute(query) };
        let get = |id: u32, what: &str| -> Result<*mut c_void> {
            let f = unsafe { query(id) };
            if f.is_null() {
                bail!("this NVIDIA driver does not give {what}")
            } else {
                Ok(f)
            }
        };
        let initialize = get(0x0150_E828, "NvAPI_Initialize")?;
        let status =
            unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(initialize)() };
        if status != OK {
            bail!("NvAPI_Initialize failed ({status}): no NVIDIA card in use?");
        }
        unsafe {
            Ok(Self {
                create_session: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut Session) -> i32>(get(0x0694_D52E, "NvAPI_DRS_CreateSession")?),
                destroy_session: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(get(0xDAD9_CFF8, "NvAPI_DRS_DestroySession")?),
                load_settings: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(get(0x375D_BD6B, "NvAPI_DRS_LoadSettings")?),
                save_settings: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(get(0xFCBC_7E14, "NvAPI_DRS_SaveSettings")?),
                find_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *const u16, *mut Handle) -> i32>(get(0x7E4A_9A0B, "NvAPI_DRS_FindProfileByName")?),
                create_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *mut Profile, *mut Handle) -> i32>(get(0xCC17_6068, "NvAPI_DRS_CreateProfile")?),
                delete_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle) -> i32>(get(0x1709_3206, "NvAPI_DRS_DeleteProfile")?),
                create_application: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, *mut Application) -> i32>(get(0x4347_A9DE, "NvAPI_DRS_CreateApplication")?),
                find_application: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *const u16, *mut Handle, *mut Application) -> i32>(get(0xEEE5_66B2, "NvAPI_DRS_FindApplicationByName")?),
                set_setting: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, *mut Setting) -> i32>(get(0x577D_D202, "NvAPI_DRS_SetSetting")?),
                get_setting: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, u32, *mut Setting) -> i32>(get(0x73BF_8338, "NvAPI_DRS_GetSetting")?),
                get_profile_info: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, *mut Profile) -> i32>(get(0x61CD_6FD6, "NvAPI_DRS_GetProfileInfo")?),
                get_current_global_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *mut Handle) -> i32>(
                    get(0x617B_FF9F, "NvAPI_DRS_GetCurrentGlobalProfile")?,
                ),
            })
        }
    }
}

struct Drs {
    api: Api,
    session: Session,
}

impl Drs {
    fn open() -> Result<Self> {
        let api = Api::load()?;
        let mut session: Session = std::ptr::null_mut();
        let status = unsafe { (api.create_session)(&mut session) };
        if status != OK {
            bail!("NvAPI_DRS_CreateSession failed ({status})");
        }
        let drs = Self { api, session };
        let status = unsafe { (drs.api.load_settings)(drs.session) };
        if status != OK {
            bail!("NvAPI_DRS_LoadSettings failed ({status})");
        }
        Ok(drs)
    }

    fn find_profile(&self, name: &str) -> Result<Option<Handle>> {
        let name = unicode(name);
        let mut handle: Handle = std::ptr::null_mut();
        match unsafe { (self.api.find_profile)(self.session, name.as_ptr(), &mut handle) } {
            OK => Ok(Some(handle)),
            PROFILE_NOT_FOUND => Ok(None),
            status => bail!("NvAPI_DRS_FindProfileByName failed ({status})"),
        }
    }

    fn profile_of(&self, exe: &str) -> Result<Option<(Handle, String)>> {
        let name = unicode(exe);
        let mut handle: Handle = std::ptr::null_mut();
        let mut app = zeroed::<Application>();
        app.version = version::<Application>(1);
        match unsafe { (self.api.find_application)(self.session, name.as_ptr(), &mut handle, &mut *app) } {
            OK => Ok(Some((handle, self.profile_name(handle)?))),
            EXECUTABLE_NOT_FOUND => Ok(None),
            status => bail!("NvAPI_DRS_FindApplicationByName({exe}) failed ({status})"),
        }
    }

    fn profile_name(&self, handle: Handle) -> Result<String> {
        let mut info = zeroed::<Profile>();
        info.version = version::<Profile>(1);
        let status = unsafe { (self.api.get_profile_info)(self.session, handle, &mut *info) };
        if status != OK {
            bail!("NvAPI_DRS_GetProfileInfo failed ({status})");
        }
        Ok(from_unicode(&info.name))
    }

    fn global_profile(&self) -> Result<Handle> {
        let mut handle = std::ptr::null_mut();
        let status = unsafe { (self.api.get_current_global_profile)(self.session, &mut handle) };
        if status != OK {
            bail!("NvAPI_DRS_GetCurrentGlobalProfile failed ({status})");
        }
        Ok(handle)
    }

    fn setting(&self, profile: Handle, id: u32, kind: u32) -> Result<Option<Box<Setting>>> {
        let mut setting = Setting::new(id, kind);
        match unsafe { (self.api.get_setting)(self.session, profile, id, &mut *setting) } {
            OK if setting.kind == kind => Ok(Some(setting)),
            OK => bail!("NVIDIA setting {id:#010x} has type {}, expected {kind}", setting.kind),
            SETTING_NOT_FOUND => Ok(None),
            status => bail!("NvAPI_DRS_GetSetting({id:#010x}) failed ({status})"),
        }
    }

    fn heap(&self, profile: Handle) -> Result<Option<u32>> {
        Ok(self.setting(profile, SHADER_HEAP_SETTING, NVDRS_DWORD_TYPE)?.map(|setting| setting.dword_value()))
    }

    fn set(&self, profile: Handle, setting: &mut Setting) -> Result<()> {
        let id = setting.id;
        let status = unsafe { (self.api.set_setting)(self.session, profile, setting) };
        if status != OK {
            return Err(write_failed(&format!("NvAPI_DRS_SetSetting({id:#010x})"), status));
        }
        Ok(())
    }

    fn create_profile(&self, name: &str) -> Result<Handle> {
        let mut profile = zeroed::<Profile>();
        profile.version = version::<Profile>(1);
        profile.name = *unicode(name);
        let mut handle: Handle = std::ptr::null_mut();
        let status = unsafe { (self.api.create_profile)(self.session, &mut *profile, &mut handle) };
        if status != OK {
            return Err(write_failed("NvAPI_DRS_CreateProfile", status));
        }
        Ok(handle)
    }

    fn add_app(&self, profile: Handle, exe: &str) -> Result<()> {
        let mut app = zeroed::<Application>();
        app.version = version::<Application>(1);
        app.app_name = *unicode(exe);
        app.friendly_name = *unicode(exe);
        let status = unsafe { (self.api.create_application)(self.session, profile, &mut *app) };
        if status != OK {
            let call = format!("NvAPI_DRS_CreateApplication({exe})");
            return Err(write_failed(&call, status));
        }
        Ok(())
    }

    fn delete_profile(&self, profile: Handle) -> Result<()> {
        let status = unsafe { (self.api.delete_profile)(self.session, profile) };
        if status != OK {
            return Err(write_failed("NvAPI_DRS_DeleteProfile", status));
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        match unsafe { (self.api.save_settings)(self.session) } {
            OK => Ok(()),
            status => Err(write_failed("NvAPI_DRS_SaveSettings", status)),
        }
    }
}

impl Drop for Drs {
    fn drop(&mut self) {
        unsafe { (self.api.destroy_session)(self.session) };
    }
}

fn describe(value: Option<u32>) -> String {
    match value {
        Some(bytes) => format!("{} MiB (0x{bytes:08X})", bytes >> 20),
        None => "not set (the driver's 512 MiB)".to_owned(),
    }
}

/// Check whether a basename write would affect the profile that applies to the actual path.
fn effective_profile<H: Copy + PartialEq>(
    exe: &str,
    mut find: impl FnMut(&str) -> Result<Option<(H, String)>>,
) -> Result<(Option<(H, String)>, bool)> {
    let effective = find(exe)?;
    let bare = basename(exe);
    let same_profile = bare == exe
        || find(bare)
            .is_ok_and(|by_name| by_name.map(|(handle, _)| handle) == effective.as_ref().map(|(handle, _)| *handle));
    Ok((effective, same_profile))
}

pub fn status(extra: &[String]) -> Result<()> {
    let own = own_path().context("cannot determine the current executable path")?;
    let mut names = vec![own.clone()];
    for exe in EXES.into_iter().chain(extra.iter().map(String::as_str)) {
        let name = lookup_name(exe)?;
        if !names.iter().any(|other| other.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }

    let drs = Drs::open()?;
    let global = drs.global_profile()?;
    let mut reported = Vec::new();
    for exe in names {
        let (app, same_profile) = effective_profile(&exe, |key| drs.profile_of(key))?;
        let label = if same_profile { basename(&exe) } else { &exe };
        if reported.iter().any(|name: &String| name.eq_ignore_ascii_case(label)) {
            continue;
        }
        reported.push(label.to_owned());
        let (handle, name) = match &app {
            Some((handle, name)) => (*handle, format!("profile \"{name}\"")),
            None => (global, "in no application profile".to_owned()),
        };
        let heap = describe(drs.heap(handle)?);
        println!("{label}: {name}, shader heap {heap}, {}", describe_dxcache(&drs, handle)?);
        if !same_profile {
            println!("{label}: basename lookup resolves differently. Check the path in NVIDIA Profile Inspector.");
        }
    }
    println!("NVIDIA global profile: {}", describe_dxcache(&drs, global)?);
    Ok(())
}

fn describe_dxcache(drs: &Drs, handle: Handle) -> Result<String> {
    let dir = drs
        .setting(handle, SHADER_DISK_CACHE_PATH, NVDRS_WSTRING_TYPE)?
        .map(|setting| setting.wstring_value())
        .filter(|dir| !dir.is_empty());
    let cap = drs.setting(handle, SHADER_DISK_CACHE_MAX_SIZE, NVDRS_DWORD_TYPE)?.map(|setting| setting.dword_value());
    let enabled =
        drs.setting(handle, SHADER_DISK_CACHE_ENABLED, NVDRS_DWORD_TYPE)?.map(|setting| setting.dword_value());
    let dir = dir.unwrap_or_else(|| "driver default".to_owned());
    let cap = match cap {
        Some(UNLIMITED) => "unlimited".to_owned(),
        Some(mb) => format!("{mb} MiB"),
        None => "driver default".to_owned(),
    };
    let enabled = match enabled {
        Some(0) => "off",
        Some(_) => "on",
        None => "driver default",
    };
    Ok(format!("DXCache {enabled}, directory \"{dir}\", cap {cap}"))
}

#[derive(Debug, PartialEq, Eq)]
pub enum HeapTarget {
    Ours,
    Existing(String),
    ByPath,
}

pub struct HeapRead {
    pub mb: Option<u32>,
    pub target: HeapTarget,
}

/// Read the profile that actually applies to the executable before its name is masked.
pub fn query_heap(exe: &str) -> Option<HeapRead> {
    let drs = Drs::open().ok()?;
    let (app, same_profile) = effective_profile(exe, |key| drs.profile_of(key)).ok()?;
    let (handle, name) = match &app {
        Some((handle, name)) => (*handle, Some(name)),
        None => (drs.global_profile().ok()?, None),
    };
    let target = match (same_profile, name) {
        (false, _) => HeapTarget::ByPath,
        (true, Some(name)) if !is_ours(name) => HeapTarget::Existing(name.clone()),
        (true, _) => HeapTarget::Ours,
    };
    Some(HeapRead { mb: drs.heap(handle).ok()?.map(|bytes| bytes >> 20), target })
}

pub struct InstallOptions {
    pub heap_mb: Option<u32>,
    pub dxcache_dir: Option<PathBuf>,
    pub dxcache_mb: Option<u32>,
    pub allow_existing_profile: bool,
}

impl InstallOptions {
    fn settings(&self, prepare_dir: impl FnOnce(&Path) -> Result<String>) -> Result<Vec<Box<Setting>>> {
        let mut settings = Vec::new();
        if let Some(mb) = self.heap_mb {
            settings.push(Setting::dword(SHADER_HEAP_SETTING, bytes_of(mb)));
        }
        if let Some(dir) = &self.dxcache_dir {
            let path = prepare_dir(dir)?;
            settings.push(Setting::wstring(SHADER_DISK_CACHE_PATH, &path)?);
        }
        if let Some(cap) = self.dxcache_mb.or(self.dxcache_dir.as_ref().map(|_| UNLIMITED)) {
            settings.push(Setting::dword(SHADER_DISK_CACHE_MAX_SIZE, cap));
            settings.push(Setting::dword(SHADER_DISK_CACHE_ENABLED, 1));
        }
        Ok(settings)
    }
}

trait ProfileEditor {
    type Handle: Copy + PartialEq;

    fn profile_of(&self, exe: &str) -> Result<Option<(Self::Handle, String)>>;
    fn find_profile(&self, name: &str) -> Result<Option<Self::Handle>>;
    fn create_profile(&self, name: &str) -> Result<Self::Handle>;
    fn add_app(&self, profile: Self::Handle, exe: &str) -> Result<()>;
    fn set(&self, profile: Self::Handle, setting: &mut Setting) -> Result<()>;
    fn save(&self) -> Result<()>;
}

impl ProfileEditor for Drs {
    type Handle = Handle;

    fn profile_of(&self, exe: &str) -> Result<Option<(Handle, String)>> {
        Drs::profile_of(self, exe)
    }

    fn find_profile(&self, name: &str) -> Result<Option<Handle>> {
        Drs::find_profile(self, name)
    }

    fn create_profile(&self, name: &str) -> Result<Handle> {
        Drs::create_profile(self, name)
    }

    fn add_app(&self, profile: Handle, exe: &str) -> Result<()> {
        Drs::add_app(self, profile, exe)
    }

    fn set(&self, profile: Handle, setting: &mut Setting) -> Result<()> {
        Drs::set(self, profile, setting)
    }

    fn save(&self) -> Result<()> {
        Drs::save(self)
    }
}

pub fn install(opts: &InstallOptions, extra: &[String]) -> Result<()> {
    if let Some(mb) = opts.heap_mb
        && !SIZES_MB.contains(&mb)
    {
        bail!("--mb {mb}: use 1024 or 2048");
    }
    if opts.heap_mb.is_none() && opts.dxcache_dir.is_none() && opts.dxcache_mb.is_none() {
        bail!("specify --mb, --isolate-dxcache, --dxcache-dir, or --dxcache-mb");
    }

    let own = own_path().context("cannot determine the current executable path")?;
    let extra: Vec<String> = extra.iter().map(|exe| lookup_name(exe)).collect::<Result<_>>()?;
    let names = exe_names(Some(&own), &extra);
    let drs = Drs::open()?;
    install_with(&drs, opts, &own, &extra, &names, prepare_dxcache_dir)
}

fn install_with<B: ProfileEditor>(
    drs: &B,
    opts: &InstallOptions,
    own: &str,
    extra: &[String],
    names: &[String],
    prepare_dir: impl FnOnce(&Path) -> Result<String>,
) -> Result<()> {
    // Preflight the real path and any extra full paths before creating a cache or staging writes.
    for exe in std::iter::once(own).chain(extra.iter().map(String::as_str)).filter(|exe| basename(exe) != *exe) {
        let (_, same_profile) = effective_profile(exe, |key| drs.profile_of(key))?;
        if !same_profile {
            bail!("{exe}: basename lookup resolves differently. Check the path in NVIDIA Profile Inspector.");
        }
    }

    let mut profiles = Vec::new();
    let mut unassigned = Vec::new();
    for exe in names {
        if let Some((handle, name)) = drs.profile_of(exe)? {
            if !is_ours(&name) && !opts.allow_existing_profile {
                bail!(
                    "{exe} belongs to NVIDIA profile \"{name}\". Reassign it in NVIDIA Profile Inspector \
                     or explicitly pass --allow-existing-profile to update that shared profile."
                );
            }
            if !profiles.iter().any(|(other, _)| *other == handle) {
                profiles.push((handle, name));
            }
        } else {
            unassigned.push(exe);
        }
    }
    let settings = opts.settings(prepare_dir)?;
    if !unassigned.is_empty() {
        // Keep the existing ReVIve profile, including builds before the rename.
        let mut ours = None;
        for name in std::iter::once(PROFILE).chain(OLD_PROFILES) {
            if let Some(handle) = drs.find_profile(name)? {
                ours = Some((handle, name));
                break;
            }
        }
        let (handle, name) = match ours {
            Some(found) => found,
            None => (drs.create_profile(PROFILE)?, PROFILE),
        };
        for exe in unassigned {
            drs.add_app(handle, exe)?;
        }
        if !profiles.iter().any(|(other, _)| *other == handle) {
            profiles.push((handle, name.to_owned()));
        }
    }
    for (handle, _) in &profiles {
        for setting in &settings {
            // DRS takes a mutable pointer. Keep each profile's payload independent.
            let mut value = Setting::new(setting.id, setting.kind);
            value.current.copy_from_slice(&setting.current);
            drs.set(*handle, &mut value)?;
        }
    }
    // DRS stages all mutations in this session until SaveSettings.
    drs.save()?;
    for (_, name) in profiles {
        if is_ours(&name) {
            println!("updated NVIDIA profile \"{name}\"");
        } else {
            println!(
                "updated shared NVIDIA profile \"{name}\" by request. Use NVIDIA Profile Inspector to revert changes to it."
            );
        }
    }
    println!("Restart the game to use the new settings. Run revive-runtime nv-profile to verify them.");
    Ok(())
}

/// Whether a profile of that name is ours (under its name now or before the rename).
fn is_ours(name: &str) -> bool {
    PROFILE.eq_ignore_ascii_case(name) || OLD_PROFILES.iter().any(|old| old.eq_ignore_ascii_case(name))
}

pub fn remove() -> Result<()> {
    let drs = Drs::open()?;
    let mut removed = Vec::new();
    for name in std::iter::once(PROFILE).chain(OLD_PROFILES) {
        if let Some(handle) = drs.find_profile(name)? {
            drs.delete_profile(handle)?;
            removed.push(name);
        }
    }
    if removed.is_empty() {
        println!("there is no profile \"{PROFILE}\": nothing to remove");
        return Ok(());
    }
    drs.save()?;
    for name in removed {
        println!("removed the profile \"{name}\"; the driver's own settings apply again");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_write_asks_for_an_administrator_prompt() {
        let refused = write_failed("NvAPI_DRS_SetSetting", INVALID_USER_PRIVILEGE).to_string();
        assert!(refused.contains("administrator prompt"), "{refused}");
        assert!(refused.starts_with("NvAPI_DRS_SetSetting"), "{refused}");
        let other = write_failed("NvAPI_DRS_SetSetting", SETTING_NOT_FOUND).to_string();
        assert_eq!(other, "NvAPI_DRS_SetSetting failed (-160)");
    }

    #[test]
    fn the_profile_lists_both_runtime_names_and_owns_its_old_name() {
        let names = exe_names(Some(r"C:\ReVIve\revive-runtime.exe"), &["game".to_owned()]);
        assert_eq!(names, ["revive-runtime.exe", "victory.exe", "game.exe"]);
        assert!(is_ours("ReVIve (shader heap)") && is_ours("VictoryX (shader heap)"));
        assert!(!is_ours("Some game"));
    }
}

#[cfg(test)]
mod install_tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Debug, PartialEq, Eq)]
    enum Edit {
        Create,
        Add(u32, String),
        Dword(u32, u32, u32),
        Wstring(u32, u32, String),
        Save,
    }

    #[derive(Default)]
    struct MockDrs {
        apps: Vec<(&'static str, u32, &'static str)>,
        legacy: Option<u32>,
        refuse_setting: Option<u32>,
        edits: RefCell<Vec<Edit>>,
    }

    impl ProfileEditor for MockDrs {
        type Handle = u32;

        fn profile_of(&self, exe: &str) -> Result<Option<(u32, String)>> {
            Ok(self
                .apps
                .iter()
                .find(|(key, _, _)| key.eq_ignore_ascii_case(exe))
                .map(|&(_, handle, name)| (handle, name.to_owned())))
        }

        fn find_profile(&self, name: &str) -> Result<Option<u32>> {
            Ok(if name == OLD_PROFILES[0] { self.legacy } else { None })
        }

        fn create_profile(&self, _: &str) -> Result<u32> {
            self.edits.borrow_mut().push(Edit::Create);
            Ok(1)
        }

        fn add_app(&self, profile: u32, exe: &str) -> Result<()> {
            self.edits.borrow_mut().push(Edit::Add(profile, exe.to_owned()));
            Ok(())
        }

        fn set(&self, profile: u32, setting: &mut Setting) -> Result<()> {
            if self.refuse_setting == Some(setting.id) {
                bail!("mock driver refused the setting");
            }
            let edit = match setting.kind {
                NVDRS_DWORD_TYPE => Edit::Dword(profile, setting.id, setting.dword_value()),
                NVDRS_WSTRING_TYPE => Edit::Wstring(profile, setting.id, setting.wstring_value()),
                kind => panic!("unexpected setting type {kind}"),
            };
            self.edits.borrow_mut().push(edit);
            Ok(())
        }

        fn save(&self) -> Result<()> {
            self.edits.borrow_mut().push(Edit::Save);
            Ok(())
        }
    }

    const OWN: &str = r"C:\ReVIve\revive-runtime.exe";
    const DXDIR: &str = r"D:\cache\révive\nv-dxcache";

    fn opts() -> InstallOptions {
        InstallOptions {
            heap_mb: Some(2048),
            dxcache_dir: Some(DXDIR.into()),
            dxcache_mb: None,
            allow_existing_profile: false,
        }
    }

    fn perform(drs: &MockDrs, opts: &InstallOptions) -> Result<()> {
        install_with(drs, opts, OWN, &[], &exe_names(Some(OWN), &[]), |path| Ok(normalize_dxcache_dir(path)?.0))
    }

    #[test]
    fn isolated_cache_stages_exact_driver_payloads_and_saves_once() {
        let drs = MockDrs::default();
        perform(&drs, &opts()).unwrap();
        assert_eq!(
            *drs.edits.borrow(),
            [
                Edit::Create,
                Edit::Add(1, "revive-runtime.exe".to_owned()),
                Edit::Add(1, "victory.exe".to_owned()),
                Edit::Dword(1, 0x001A_BC0F, 0x8000_0000),
                Edit::Wstring(1, 0x0019_9FFF, DXDIR.to_owned()),
                Edit::Dword(1, 0x00AC_8497, u32::MAX),
                Edit::Dword(1, 0x0019_8FFF, 1),
                Edit::Save,
            ]
        );
    }

    #[test]
    fn a_foreign_legacy_alias_is_refused_before_any_mutation() {
        let drs = MockDrs { apps: vec![("victory.exe", 2, "Other Game")], ..Default::default() };
        let error = install_with(&drs, &opts(), OWN, &[], &exe_names(Some(OWN), &[]), |_| {
            panic!("collision must precede directory creation")
        })
        .unwrap_err();
        assert!(error.to_string().contains("Other Game"));
        assert!(error.to_string().contains("--allow-existing-profile"));
        assert!(drs.edits.borrow().is_empty());

        let opts = InstallOptions { dxcache_mb: Some(8192), allow_existing_profile: true, ..opts() };
        perform(&drs, &opts).unwrap();
        let edits = drs.edits.borrow();
        for profile in [1, 2] {
            assert!(edits.contains(&Edit::Dword(profile, SHADER_DISK_CACHE_MAX_SIZE, 8192)));
            assert!(edits.contains(&Edit::Dword(profile, SHADER_DISK_CACHE_ENABLED, 1)));
        }
        assert_eq!(edits.iter().filter(|e| **e == Edit::Save).count(), 1);
    }

    #[test]
    fn path_collision_refuses_even_an_opted_in_write() {
        let drs =
            MockDrs { apps: vec![(OWN, 2, "Path Profile"), (basename(OWN), 3, "Bare Profile")], ..Default::default() };
        let opts = InstallOptions { allow_existing_profile: true, ..opts() };
        let err = perform(&drs, &opts).unwrap_err();
        assert!(err.to_string().contains("basename lookup resolves differently"));
        assert!(drs.edits.borrow().is_empty());
        let (found, same) = effective_profile(OWN, |key| drs.profile_of(key)).unwrap();
        assert!(!same);
        assert_eq!(found, Some((2, "Path Profile".to_owned())));
    }

    #[test]
    fn existing_legacy_profile_is_reused_and_heap_only_does_not_touch_disk_settings() {
        let drs = MockDrs { legacy: Some(2), apps: vec![("victory.exe", 2, OLD_PROFILES[0])], ..Default::default() };
        let opts = InstallOptions { heap_mb: Some(1024), dxcache_dir: None, ..opts() };
        perform(&drs, &opts).unwrap();
        assert_eq!(
            *drs.edits.borrow(),
            [
                Edit::Add(2, "revive-runtime.exe".to_owned()),
                Edit::Dword(2, SHADER_HEAP_SETTING, 0x4000_0000),
                Edit::Save,
            ]
        );
    }

    #[test]
    fn failed_driver_write_never_reaches_save() {
        let drs = MockDrs { refuse_setting: Some(SHADER_DISK_CACHE_ENABLED), ..Default::default() };
        assert!(perform(&drs, &opts()).is_err());
        assert!(!drs.edits.borrow().contains(&Edit::Save));
    }

    #[test]
    fn wstring_is_utf16le_and_does_not_truncate() {
        let s = Setting::wstring(SHADER_DISK_CACHE_PATH, "é😀").unwrap();
        assert_eq!(&s.current[..8], &[0xe9, 0, 0x3d, 0xd8, 0, 0xde, 0, 0]);
        assert_eq!(s.wstring_value(), "é😀");
        assert!(Setting::wstring(SHADER_DISK_CACHE_PATH, "a\0b").is_err());
        assert!(Setting::wstring(SHADER_DISK_CACHE_PATH, &"a".repeat(UNICODE_LEN)).is_err());
    }

    #[test]
    fn path_and_basename_lookups_use_the_same_executable_suffix() {
        assert_eq!(lookup_name(r"C:\Game\revive-runtime").unwrap(), r"C:\Game\revive-runtime.exe");
        assert_eq!(lookup_name(r"\\?\D:\Game\revive-runtime.exe").unwrap(), r"D:\Game\revive-runtime.exe");
        assert_eq!(lookup_name("Revive.EXE").unwrap(), "Revive.EXE");
        assert!(lookup_name("*.exe").is_err());
    }

    #[test]
    fn cache_paths_and_caps_obey_driver_limits() {
        assert_eq!(
            normalize_dxcache_dir(Path::new(r"\\?\d:\Cache\revive")).unwrap(),
            (r"D:\Cache\revive".to_owned(), b'D')
        );
        for bad in [r"D:\", r"\\server\share\revive", r"D:relative", r"D:\Cache\..\Target", r"D:\Target."] {
            assert!(normalize_dxcache_dir(Path::new(bad)).is_err(), "{bad}");
        }
        let long = format!(r"C:\{}", "🦊".repeat(114));
        assert!(normalize_dxcache_dir(Path::new(&long)).is_err());
        assert_eq!(parse_dxcache_mb("UNLIMITED"), Ok(u32::MAX));
        assert_eq!(parse_dxcache_mb("4096"), Ok(4096));
        assert!(parse_dxcache_mb("4095").is_err());
        assert!(parse_dxcache_mb("1048577").is_err());
    }
}
