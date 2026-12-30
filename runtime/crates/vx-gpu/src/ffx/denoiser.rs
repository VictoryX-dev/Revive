//! AMD FidelityFX Ray Regeneration / Denoiser C ABI (`ffx_denoiser.h` v1.2.1,
//! FidelityFX SDK 2.4.0, `amd_fidelityfx_denoiser_dx12.dll`).
//!
//! Exposes the exact `#[repr(C)]` descriptor layouts verified against
//! `ffx_denoiser.h` v1.2.1 on `x86_64`, plus a thread-safe RAII [`Context`]
//! wrapper for indirect-specular ray regeneration dispatches on D3D12.

#![allow(dead_code)]

use std::ffi::c_void;
use std::sync::Once;

use parking_lot::Mutex;
use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource};
use windows::core::Interface;

use super::{self as ffx, CreateBackendDX12Desc, Header, Library, OverrideVersion, Resource};

/// `FFX_DENOISER_VERSION` (`1.2.1`: `(1 << 22) | (2 << 12) | 1`).
pub const VERSION_MAJOR: u32 = 1;
pub const VERSION_MINOR: u32 = 2;
pub const VERSION_PATCH: u32 = 1;
pub const VERSION: u32 = (VERSION_MAJOR << 22) | (VERSION_MINOR << 12) | VERSION_PATCH;

/// Effect & descriptor type IDs (`ffx_api.h`, `ffx_denoiser.h` v1.2.1).
pub const EFFECT_ID_DENOISER: u64 = 0x0005_0000;
pub const CREATE_CONTEXT_DESC_TYPE_DENOISER: u64 = 0x0005_0001;
pub const CONFIGURE_DESC_TYPE_DENOISER_KEYVALUE: u64 = 0x0005_0021;
pub const DISPATCH_DESC_TYPE_DENOISER: u64 = 0x0005_0041;
pub const DISPATCH_DESC_TYPE_DENOISER_DOMINANT_LIGHT: u64 = 0x0005_0046;
pub const DISPATCH_DESC_TYPE_DENOISER_INDIRECT_DIFFUSE: u64 = 0x0005_0047;
pub const DISPATCH_DESC_TYPE_DENOISER_INDIRECT_SPECULAR: u64 = 0x0005_0048;
pub const QUERY_DESC_TYPE_DENOISER_GET_DEFAULT_KEYVALUE: u64 = 0x0005_0081;
pub const QUERY_DESC_TYPE_DENOISER_GPU_MEMORY_USAGE: u64 = 0x0005_0082;

/// `FfxApiDenoiserSignalFlags` (`ffx_denoiser.h` v1.2.1).
pub const SIGNAL_AMBIENT_OCCLUSION: u32 = 1 << 0;
pub const SIGNAL_DIRECT_DIFFUSE: u32 = 1 << 1;
pub const SIGNAL_DIRECT_SPECULAR: u32 = 1 << 2;
pub const SIGNAL_DOMINANT_LIGHT_VISIBILITY: u32 = 1 << 3;
pub const SIGNAL_INDIRECT_DIFFUSE: u32 = 1 << 4;
pub const SIGNAL_INDIRECT_SPECULAR: u32 = 1 << 5;
pub const SIGNAL_SPECULAR_OCCLUSION: u32 = 1 << 6;

/// `FfxApiDispatchDenoiserFlags` (`ffx_denoiser.h` v1.2.1).
pub const DISPATCH_RESET: u32 = 1 << 0;
pub const DISPATCH_NON_ENCODED_ALBEDO: u32 = 1 << 1;

/// `ffxCreateContextDescDenoiser` (`ffx_denoiser.h` v1.2.1, `0x28` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct CreateContextDescDenoiser {
    pub header: Header,
    pub version: u32,
    pub max_render_size: [u32; 2],
    pub signal_flags: u32,
    pub checkerboard_signal_flags: u32,
    pub flags: u32,
}

/// `ffxConfigureDescDenoiserKeyValue` (`ffx_denoiser.h` v1.2.1, `0x28` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct ConfigureDescDenoiserKeyValue {
    pub header: Header,
    pub key: u64,
    pub count: u64,
    pub data: *const c_void,
}

/// `FfxApiDenoiserSignal` (`ffx_denoiser.h` v1.2.1, `0x68` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct DenoiserSignal {
    pub input: Resource,
    pub output: Resource,
    pub checkerboard_origin: u32,
}

/// `ffxDispatchDescDenoiser` (`ffx_denoiser.h` v1.2.1, `0x1C0` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct DispatchDescDenoiser {
    pub header: Header,
    pub command_list: *mut c_void,
    pub linear_depth: Resource,
    pub motion_vectors: Resource,
    pub normals: Resource,
    pub specular_albedo: Resource,
    pub diffuse_albedo: Resource,
    pub motion_vector_scale: [f32; 3],
    pub jitter_offsets: [f32; 2],
    pub camera_position_delta: [f32; 3],
    pub view: [[f32; 4]; 4],
    pub projection: [[f32; 4]; 4],
    pub linear_depth_bounds: [f32; 2],
    pub render_size: [u32; 2],
    pub frame_index: u32,
    pub flags: u32,
}

/// `ffxDispatchDescDenoiserDominantLight` (`ffx_denoiser.h` v1.2.1, `0x98` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct DispatchDescDenoiserDominantLight {
    pub header: Header,
    pub signal: DenoiserSignal,
    pub direction: [f32; 3],
    pub emission: [f32; 3],
    pub angular_radius: f32,
}

/// `ffxDispatchDescDenoiserIndirectDiffuse` (`ffx_denoiser.h` v1.2.1, `0x78` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct DispatchDescDenoiserIndirectDiffuse {
    pub header: Header,
    pub signal: DenoiserSignal,
}

/// `ffxDispatchDescDenoiserIndirectSpecular` (`ffx_denoiser.h` v1.2.1, `0x78` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct DispatchDescDenoiserIndirectSpecular {
    pub header: Header,
    pub signal: DenoiserSignal,
}

/// `ffxQueryDescDenoiserGetDefaultKeyValue` (`ffx_denoiser.h` v1.2.1, `0x28` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct QueryDescDenoiserGetDefaultKeyValue {
    pub header: Header,
    pub key: u64,
    pub count: u64,
    pub data: *mut c_void,
}

/// `ffxQueryDescDenoiserGetGPUMemoryUsage` (`ffx_denoiser.h` v1.2.1 lines 536-567, `0x38` bytes).
///
/// Note: Unlike `ffxQueryDescFrameGenerationGetGPUMemoryUsage` (`0x18` bytes),
/// `ffx_denoiser.h` v1.2.1 embeds `device`, `maxRenderSize`, `signalFlags`,
/// `checkerboardSignalFlags`, and `flags` ahead of `gpuMemoryUsage` (at offset `0x30`)
/// so the query works both with a live `ffxContext` and with `nullptr`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct QueryDescDenoiserGpuMemoryUsage {
    pub header: Header,
    pub device: *mut c_void,
    pub max_render_size: [u32; 2],
    pub signal_flags: u32,
    pub checkerboard_signal_flags: u32,
    pub flags: u32,
    pub gpu_memory_usage: *mut [u64; 2],
}

#[cfg(target_arch = "x86_64")]
const _: () = {
    use std::mem::{offset_of, size_of};

    assert!(size_of::<Header>() == 0x10);
    assert!(size_of::<Resource>() == 0x30);

    assert!(offset_of!(CreateContextDescDenoiser, header) == 0x00);
    assert!(offset_of!(CreateContextDescDenoiser, version) == 0x10);
    assert!(offset_of!(CreateContextDescDenoiser, max_render_size) == 0x14);
    assert!(offset_of!(CreateContextDescDenoiser, signal_flags) == 0x1C);
    assert!(offset_of!(CreateContextDescDenoiser, checkerboard_signal_flags) == 0x20);
    assert!(offset_of!(CreateContextDescDenoiser, flags) == 0x24);
    assert!(size_of::<CreateContextDescDenoiser>() == 0x28);

    assert!(size_of::<ConfigureDescDenoiserKeyValue>() == 0x28);

    assert!(offset_of!(DenoiserSignal, input) == 0x00);
    assert!(offset_of!(DenoiserSignal, output) == 0x30);
    assert!(offset_of!(DenoiserSignal, checkerboard_origin) == 0x60);
    assert!(size_of::<DenoiserSignal>() == 0x68);

    assert!(offset_of!(DispatchDescDenoiser, header) == 0x00);
    assert!(offset_of!(DispatchDescDenoiser, command_list) == 0x10);
    assert!(offset_of!(DispatchDescDenoiser, linear_depth) == 0x18);
    assert!(offset_of!(DispatchDescDenoiser, motion_vectors) == 0x48);
    assert!(offset_of!(DispatchDescDenoiser, normals) == 0x78);
    assert!(offset_of!(DispatchDescDenoiser, specular_albedo) == 0xA8);
    assert!(offset_of!(DispatchDescDenoiser, diffuse_albedo) == 0xD8);
    assert!(offset_of!(DispatchDescDenoiser, motion_vector_scale) == 0x108);
    assert!(offset_of!(DispatchDescDenoiser, jitter_offsets) == 0x114);
    assert!(offset_of!(DispatchDescDenoiser, camera_position_delta) == 0x11C);
    assert!(offset_of!(DispatchDescDenoiser, view) == 0x128);
    assert!(offset_of!(DispatchDescDenoiser, projection) == 0x168);
    assert!(offset_of!(DispatchDescDenoiser, linear_depth_bounds) == 0x1A8);
    assert!(offset_of!(DispatchDescDenoiser, render_size) == 0x1B0);
    assert!(offset_of!(DispatchDescDenoiser, frame_index) == 0x1B8);
    assert!(offset_of!(DispatchDescDenoiser, flags) == 0x1BC);
    assert!(size_of::<DispatchDescDenoiser>() == 0x1C0);

    assert!(offset_of!(DispatchDescDenoiserDominantLight, header) == 0x00);
    assert!(offset_of!(DispatchDescDenoiserDominantLight, signal) == 0x10);
    assert!(size_of::<DispatchDescDenoiserDominantLight>() == 0x98);

    assert!(offset_of!(DispatchDescDenoiserIndirectDiffuse, header) == 0x00);
    assert!(offset_of!(DispatchDescDenoiserIndirectDiffuse, signal) == 0x10);
    assert!(size_of::<DispatchDescDenoiserIndirectDiffuse>() == 0x78);

    assert!(offset_of!(DispatchDescDenoiserIndirectSpecular, header) == 0x00);
    assert!(offset_of!(DispatchDescDenoiserIndirectSpecular, signal) == 0x10);
    assert!(size_of::<DispatchDescDenoiserIndirectSpecular>() == 0x78);

    assert!(size_of::<QueryDescDenoiserGetDefaultKeyValue>() == 0x28);

    assert!(offset_of!(QueryDescDenoiserGpuMemoryUsage, header) == 0x00);
    assert!(offset_of!(QueryDescDenoiserGpuMemoryUsage, device) == 0x10);
    assert!(offset_of!(QueryDescDenoiserGpuMemoryUsage, max_render_size) == 0x18);
    assert!(offset_of!(QueryDescDenoiserGpuMemoryUsage, signal_flags) == 0x20);
    assert!(offset_of!(QueryDescDenoiserGpuMemoryUsage, checkerboard_signal_flags) == 0x24);
    assert!(offset_of!(QueryDescDenoiserGpuMemoryUsage, flags) == 0x28);
    assert!(offset_of!(QueryDescDenoiserGpuMemoryUsage, gpu_memory_usage) == 0x30);
    assert!(size_of::<QueryDescDenoiserGpuMemoryUsage>() == 0x38);
};

/// Returns the denoiser provider versions (`(version_id, version_name)`) offered
/// by AMD's FidelityFX loader on the host D3D12 device, newest first.
pub(crate) fn supported_versions() -> Vec<(u64, String)> {
    if ffx::device_removed() {
        return Vec::new();
    }
    if ffx::api(Library::Amd).is_none() && ffx::prepare(Library::Amd).is_err() {
        return Vec::new();
    }
    ffx::versions(Library::Amd, CREATE_CONTEXT_DESC_TYPE_DENOISER)
}

#[derive(Debug, PartialEq, Eq)]
struct SelectedVersion<'a> {
    id: u64,
    name: &'a str,
    pinned: bool,
    unmatched_pin: Option<&'a str>,
}

fn semver_tail(name: &str) -> &str {
    let trimmed = name.trim();
    match trimmed.find(|c: char| c.is_ascii_digit()) {
        Some(idx) => trimmed[idx..].trim(),
        None => trimmed,
    }
}

fn denoiser_version_tuple(name: &str) -> (u32, u32, u32) {
    crate::fsrfg::parse_version_tuple(semver_tail(name))
}

fn denoiser_version_matches(requested: &str, name: &str) -> bool {
    crate::fsrfg::version_matches(requested, name)
        || crate::fsrfg::version_matches(requested, semver_tail(name))
}

fn select_version<'a>(requested: Option<&'a str>, offered: &'a [(u64, String)]) -> Option<SelectedVersion<'a>> {
    if offered.is_empty() {
        return None;
    }
    let newest = || {
        offered
            .iter()
            .max_by(|(id_a, name_a), (id_b, name_b)| {
                denoiser_version_tuple(name_a)
                    .cmp(&denoiser_version_tuple(name_b))
                    .then_with(|| id_a.cmp(id_b))
            })
            .unwrap_or(&offered[0])
    };
    let Some(want) = requested
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
    else {
        let (id, name) = newest();
        return Some(SelectedVersion {
            id: *id,
            name: name.as_str(),
            pinned: false,
            unmatched_pin: None,
        });
    };
    let matched = offered
        .iter()
        .filter(|(_, name)| denoiser_version_matches(want, name))
        .max_by(|(id_a, name_a), (id_b, name_b)| {
            denoiser_version_tuple(name_a)
                .cmp(&denoiser_version_tuple(name_b))
                .then_with(|| id_a.cmp(id_b))
        });
    match matched {
        Some((id, name)) => Some(SelectedVersion {
            id: *id,
            name: name.as_str(),
            pinned: true,
            unmatched_pin: None,
        }),
        None => {
            let (id, name) = newest();
            Some(SelectedVersion {
                id: *id,
                name: name.as_str(),
                pinned: false,
                unmatched_pin: Some(want),
            })
        }
    }
}

fn is_override_refusal(code: u32) -> bool {
    matches!(
        code,
        ffx::NO_PROVIDER | ffx::UNKNOWN_DESCTYPE | ffx::PROVIDER_NO_SUPPORT_NEW_DESCTYPE
    )
}

fn no_provider_message(detail: &str) -> String {
    let sdk_note = match ffx::amd_sdk_folder() {
        Some(dir) => {
            let dll = dir.join(ffx::DENOISER_DLL);
            if dll.is_file() {
                format!("found {}", dll.display())
            } else {
                format!("missing {}", dll.display())
            }
        }
        None => format!("no FidelityFX SDK folder with {}", ffx::DENOISER_DLL),
    };
    format!(
        "GPU/driver does not offer FSR Ray Regeneration ({detail}; requires RDNA 4 / RX 9000+ and {}; {sdk_note})",
        ffx::DENOISER_DLL
    )
}

/// Per-frame guide and noisy/output signal inputs for an indirect-specular
/// FSR Ray Regeneration dispatch (`DISPATCH_DESC_TYPE_DENOISER` chained with
/// `DISPATCH_DESC_TYPE_DENOISER_INDIRECT_SPECULAR`).
pub(crate) struct SpecularDispatch<'a> {
    pub linear_depth: &'a ID3D12Resource,
    pub motion_vectors: &'a ID3D12Resource,
    pub normals: &'a ID3D12Resource,
    pub specular_albedo: &'a ID3D12Resource,
    pub signal_in: &'a ID3D12Resource,
    pub signal_out: &'a ID3D12Resource,
    pub motion_vector_scale: [f32; 3],
    pub jitter_offsets: [f32; 2],
    pub camera_position_delta: [f32; 3],
    pub view: [[f32; 4]; 4],
    pub projection: [[f32; 4]; 4],
    pub linear_depth_bounds: [f32; 2],
    pub render_size: [u32; 2],
    pub frame_index: u32,
    pub flags: u32,
}

/// Thread-safe (`Send + Sync`) RAII wrapper around an AMD FidelityFX denoiser
/// `ffxContext` (`amd_fidelityfx_denoiser_dx12.dll`).
pub(crate) struct Context {
    handle: Mutex<ffx::Context>,
    max_render_size: [u32; 2],
    signal_flags: u32,
    version_name: String,
    gpu_memory_bytes: [u64; 2],
}

// SAFETY: `ffxContext` is serialized through `self.handle` (`parking_lot::Mutex`)
// across all `ffxDispatch` / `ffxQuery` / `ffxConfigure` / `ffxDestroyContext` calls.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Context>();
};

impl Drop for Context {
    fn drop(&mut self) {
        if ffx::device_removed() {
            return;
        }
        let Some(api) = ffx::api(Library::Amd) else { return };
        let handle = self.handle.get_mut();
        if handle.is_null() {
            return;
        }
        // SAFETY: `handle` was created by `api.create` on `Library::Amd` and is exclusively owned here.
        let code = unsafe { (api.destroy)(handle, std::ptr::null()) };
        *handle = std::ptr::null_mut();
        if code != ffx::OK {
            tracing::warn!(
                code,
                version = %self.version_name,
                "FSR Ray Regeneration: ffxDestroyContext(denoiser) returned non-OK"
            );
        }
    }
}

impl Context {
    /// Creates an AMD FidelityFX Ray Regeneration (`ffx_denoiser.h` v1.2.1) context
    /// on `device` for up to `max_render_size` and `signal_flags`.
    pub(crate) fn create(
        device: &ID3D12Device,
        max_render_size: [u32; 2],
        signal_flags: u32,
    ) -> Result<Self, String> {
        if ffx::device_removed() {
            return Err("host D3D12 device was removed".to_owned());
        }
        if max_render_size[0] == 0 || max_render_size[1] == 0 {
            return Err(format!(
                "invalid denoiser max_render_size {}x{}",
                max_render_size[0], max_render_size[1]
            ));
        }
        let (api, _) = ffx::ensure_loaded_api(Library::Amd)?;
        let offered = ffx::versions_for_device(Library::Amd, CREATE_CONTEXT_DESC_TYPE_DENOISER, device.as_raw());
        if offered.is_empty() {
            return Err(no_provider_message("0 denoiser provider versions reported"));
        }

        let env_pin = vx_core::env::var("REVIVE_FSR_RR_VERSION").ok();
        let selected = select_version(env_pin.as_deref(), &offered)
            .ok_or_else(|| no_provider_message("0 denoiser provider versions available"))?;

        if let Some(unmatched) = selected.unmatched_pin {
            static WARNED: Once = Once::new();
            let names: Vec<&str> = offered.iter().map(|(_, n)| n.as_str()).collect();
            WARNED.call_once(|| {
                tracing::warn!(
                    requested = unmatched,
                    ?names,
                    fallback = %selected.name,
                    "FSR Ray Regeneration: REVIVE_FSR_RR_VERSION matched no offered denoiser version; using newest"
                );
            });
        } else if selected.pinned {
            tracing::info!(
                requested = env_pin.as_deref().unwrap_or("").trim(),
                selected = %selected.name,
                id = format_args!("{:#x}", selected.id),
                "FSR Ray Regeneration: pinning denoiser version via REVIVE_FSR_RR_VERSION"
            );
        }

        let try_create = |pin_id: Option<u64>| -> (ffx::Context, u32) {
            let mut override_desc = OverrideVersion {
                header: Header::new(ffx::OVERRIDE_VERSION),
                version_id: pin_id.unwrap_or(0),
            };
            let mut backend = CreateBackendDX12Desc {
                header: Header {
                    kind: ffx::CREATE_BACKEND_DX12,
                    next: if pin_id.is_some() {
                        &mut override_desc.header
                    } else {
                        std::ptr::null_mut()
                    },
                },
                device: device.as_raw(),
            };
            let mut desc = CreateContextDescDenoiser {
                header: Header {
                    kind: CREATE_CONTEXT_DESC_TYPE_DENOISER,
                    next: &mut backend.header,
                },
                version: VERSION,
                max_render_size,
                signal_flags,
                checkerboard_signal_flags: 0,
                flags: 0,
            };
            let mut handle: ffx::Context = std::ptr::null_mut();
            // SAFETY: `desc`, `backend`, and `override_desc` form a valid null-terminated
            // `ffxApiHeader` chain alive on the stack across `ffxCreateContext`.
            let code = unsafe { (api.create)(&mut handle, &mut desc.header, std::ptr::null()) };
            if code != ffx::OK && !handle.is_null() {
                // SAFETY: clean up non-null partial handle returned on a failed create.
                let _ = unsafe { (api.destroy)(&mut handle, std::ptr::null()) };
                handle = std::ptr::null_mut();
            }
            (handle, code)
        };

        let initial_pin = Some(selected.id);
        let (mut handle, mut code) = try_create(initial_pin);
        if (code != ffx::OK || handle.is_null()) && is_override_refusal(code) {
            if selected.pinned {
                tracing::warn!(
                    code,
                    selected = %selected.name,
                    "FSR Ray Regeneration: pinned denoiser version was refused; retrying with runtime default"
                );
            }
            (handle, code) = try_create(None);
        }

        if code == ffx::NO_PROVIDER {
            return Err(no_provider_message("FFX_API_RETURN_NO_PROVIDER (4)"));
        }
        if code != ffx::OK || handle.is_null() {
            return Err(format!(
                "ffxCreateContext(denoiser) failed with FidelityFX return code {code}"
            ));
        }

        let version_name = ffx::provider(Library::Amd, &mut handle)
            .unwrap_or_else(|| selected.name.to_owned());

        let mut gpu_memory_bytes = [0u64; 2];
        let mut mem_query = QueryDescDenoiserGpuMemoryUsage {
            header: Header::new(QUERY_DESC_TYPE_DENOISER_GPU_MEMORY_USAGE),
            device: device.as_raw(),
            max_render_size,
            signal_flags,
            checkerboard_signal_flags: 0,
            flags: 0,
            gpu_memory_usage: &mut gpu_memory_bytes,
        };
        // SAFETY: live denoiser `handle` and valid `QueryDescDenoiserGpuMemoryUsage` (`ffx_denoiser.h` v1.2.1).
        let mem_code = unsafe { (api.query)(&mut handle, &mut mem_query.header) };
        if mem_code != ffx::OK {
            gpu_memory_bytes = [0, 0];
        }

        tracing::info!(
            version = %version_name,
            max_render = format_args!("{}x{}", max_render_size[0], max_render_size[1]),
            signal_flags = format_args!("{signal_flags:#x}"),
            total_vram_kb = gpu_memory_bytes[0] / 1024,
            aliasable_vram_kb = gpu_memory_bytes[1] / 1024,
            "FSR Ray Regeneration: FidelityFX denoiser context created"
        );

        Ok(Self {
            handle: Mutex::new(handle),
            max_render_size,
            signal_flags,
            version_name,
            gpu_memory_bytes,
        })
    }

    pub(crate) fn max_render_size(&self) -> [u32; 2] {
        self.max_render_size
    }

    pub(crate) fn version_name(&self) -> &str {
        &self.version_name
    }

    pub(crate) fn gpu_memory_bytes(&self) -> [u64; 2] {
        self.gpu_memory_bytes
    }

    /// Records an indirect-specular FSR Ray Regeneration dispatch onto `cmd_list`,
    /// chaining `DispatchDescDenoiser` (`0x0005_0041`) -> `DispatchDescDenoiserIndirectSpecular` (`0x0005_0048`).
    ///
    /// Expects input guide & noisy signal textures in `COMPUTE_READ`-compatible states
    /// and `args.signal_out` in `UNORDERED_ACCESS`.
    pub(crate) fn dispatch_indirect_specular(
        &self,
        cmd_list: &ID3D12GraphicsCommandList,
        args: &SpecularDispatch<'_>,
    ) -> Result<(), i32> {
        if ffx::device_removed() {
            return Err(ffx::RUNTIME_ERROR as i32);
        }
        let Some(api) = ffx::api(Library::Amd) else {
            return Err(ffx::ERROR as i32);
        };

        let mut indirect_specular = DispatchDescDenoiserIndirectSpecular {
            header: Header::new(DISPATCH_DESC_TYPE_DENOISER_INDIRECT_SPECULAR),
            signal: DenoiserSignal {
                input: ffx::resource(args.signal_in, ffx::STATE_COMPUTE_READ),
                output: ffx::resource(args.signal_out, ffx::STATE_UNORDERED_ACCESS),
                checkerboard_origin: 0,
            },
        };

        let dispatch_desc = DispatchDescDenoiser {
            header: Header {
                kind: DISPATCH_DESC_TYPE_DENOISER,
                next: &mut indirect_specular.header,
            },
            command_list: cmd_list.as_raw(),
            linear_depth: ffx::resource(args.linear_depth, ffx::STATE_COMPUTE_READ),
            motion_vectors: ffx::resource(args.motion_vectors, ffx::STATE_COMPUTE_READ),
            normals: ffx::resource(args.normals, ffx::STATE_COMPUTE_READ),
            specular_albedo: ffx::resource(args.specular_albedo, ffx::STATE_COMPUTE_READ),
            diffuse_albedo: Resource::NONE,
            motion_vector_scale: args.motion_vector_scale,
            jitter_offsets: args.jitter_offsets,
            camera_position_delta: args.camera_position_delta,
            view: args.view,
            projection: args.projection,
            linear_depth_bounds: args.linear_depth_bounds,
            render_size: args.render_size,
            frame_index: args.frame_index,
            flags: args.flags,
        };

        let mut handle = self.handle.lock();
        if handle.is_null() {
            return Err(ffx::PARAMETER as i32);
        }
        // SAFETY: `handle` is serialized under `self.handle`, `cmd_list` is an open D3D12
        // graphics/compute command list, and `dispatch_desc` -> `indirect_specular` stay live on stack.
        let code = unsafe { (api.dispatch)(&mut *handle, &dispatch_desc.header) };
        if code == ffx::OK {
            Ok(())
        } else {
            Err(code as i32)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denoiser_constants_and_version_encoding_match_ffx_denoiser_h_1_2_1() {
        assert_eq!(VERSION, 0x0040_2001);
        assert_eq!(EFFECT_ID_DENOISER, 0x0005_0000);
        assert_eq!(CREATE_CONTEXT_DESC_TYPE_DENOISER, 0x0005_0001);
        assert_eq!(CONFIGURE_DESC_TYPE_DENOISER_KEYVALUE, 0x0005_0021);
        assert_eq!(DISPATCH_DESC_TYPE_DENOISER, 0x0005_0041);
        assert_eq!(DISPATCH_DESC_TYPE_DENOISER_DOMINANT_LIGHT, 0x0005_0046);
        assert_eq!(DISPATCH_DESC_TYPE_DENOISER_INDIRECT_DIFFUSE, 0x0005_0047);
        assert_eq!(DISPATCH_DESC_TYPE_DENOISER_INDIRECT_SPECULAR, 0x0005_0048);
        assert_eq!(QUERY_DESC_TYPE_DENOISER_GET_DEFAULT_KEYVALUE, 0x0005_0081);
        assert_eq!(QUERY_DESC_TYPE_DENOISER_GPU_MEMORY_USAGE, 0x0005_0082);
        assert_eq!(SIGNAL_INDIRECT_SPECULAR, 32);
        assert_eq!(DISPATCH_RESET, 1);
        assert_eq!(DISPATCH_NON_ENCODED_ALBEDO, 2);
    }

    #[test]
    fn select_version_picks_newest_or_matches_prefix_pin() {
        // Real `amd_fidelityfx_denoiser_dx12.dll` v1.2.1 reports `"FSR Ray Regeneration - 1.2.1"`.
        let offered = vec![
            (10, "FSR Ray Regeneration - 1.2.0".to_owned()),
            (11, "FSR Ray Regeneration - 1.2.1".to_owned()),
            (9, "1.1.4".to_owned()),
        ];
        assert_eq!(
            select_version(None, &offered),
            Some(SelectedVersion {
                id: 11,
                name: "FSR Ray Regeneration - 1.2.1",
                pinned: false,
                unmatched_pin: None,
            })
        );
        assert_eq!(
            select_version(Some("default"), &offered),
            Some(SelectedVersion {
                id: 11,
                name: "FSR Ray Regeneration - 1.2.1",
                pinned: false,
                unmatched_pin: None,
            })
        );
        assert_eq!(
            select_version(Some("1"), &offered),
            Some(SelectedVersion {
                id: 11,
                name: "FSR Ray Regeneration - 1.2.1",
                pinned: true,
                unmatched_pin: None,
            })
        );
        assert_eq!(
            select_version(Some("1.2"), &offered),
            Some(SelectedVersion {
                id: 11,
                name: "FSR Ray Regeneration - 1.2.1",
                pinned: true,
                unmatched_pin: None,
            })
        );
        assert_eq!(
            select_version(Some("1.1"), &offered),
            Some(SelectedVersion {
                id: 9,
                name: "1.1.4",
                pinned: true,
                unmatched_pin: None,
            })
        );
        assert_eq!(
            select_version(Some("1.2.0"), &offered),
            Some(SelectedVersion {
                id: 10,
                name: "FSR Ray Regeneration - 1.2.0",
                pinned: true,
                unmatched_pin: None,
            })
        );
        assert_eq!(
            select_version(Some("2.0"), &offered),
            Some(SelectedVersion {
                id: 11,
                name: "FSR Ray Regeneration - 1.2.1",
                pinned: false,
                unmatched_pin: Some("2.0"),
            })
        );
        assert_eq!(select_version(None, &[]), None);
    }

    /// End-to-end D3D12 hardware smoke test: when AMD FidelityFX 2.4.0 (`amd_fidelityfx_loader_dx12.dll`
    /// and `amd_fidelityfx_denoiser_dx12.dll`) is installed and the host GPU offers the denoiser
    /// (RDNA 4 / RX 9000+), creates a real `denoiser::Context`, builds a 64x64 texture set
    /// (`R32_FLOAT` depth, `R16G16B16A16_FLOAT` motion/albedo/signals, `R10G10B10A2_UNORM` normals),
    /// records `dispatch_indirect_specular`, executes on the D3D12 graphics queue, and verifies
    /// fence completion without TDR or errors.
    #[test]
    fn d3d12_hardware_smoke_create_and_dispatch_indirect_specular_64x64() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;

        let Some(sdk_dir) = ffx::amd_sdk_folder() else {
            eprintln!("[skip] no AMD FidelityFX SDK folder configured; skipping denoiser D3D12 smoke test");
            return;
        };
        if !sdk_dir.join(ffx::LOADER_DLL).is_file() || !sdk_dir.join(ffx::DENOISER_DLL).is_file() {
            eprintln!(
                "[skip] {} lacks loader or denoiser DLL; skipping denoiser D3D12 smoke test",
                sdk_dir.display()
            );
            return;
        }
        let Some(host) = crate::host::host() else {
            eprintln!("[skip] no host D3D12 device; skipping denoiser D3D12 smoke test");
            return;
        };

        let versions = supported_versions();
        eprintln!("[denoiser-smoke] supported_versions = {versions:?}");
        if versions.is_empty() {
            let err = Context::create(&host.device, [64, 64], SIGNAL_INDIRECT_SPECULAR)
                .err()
                .expect("Context::create must return Err when 0 versions are offered");
            assert!(err.contains("FSR Ray Regeneration"), "unexpected error: {err}");
            eprintln!("[skip] host GPU offers 0 denoiser versions ({err})");
            return;
        }

        let ctx = Context::create(&host.device, [64, 64], SIGNAL_INDIRECT_SPECULAR)
            .expect("create FidelityFX denoiser context on RDNA 4 GPU");
        assert_eq!(ctx.max_render_size(), [64, 64]);
        assert!(!ctx.version_name().is_empty());
        eprintln!(
            "[denoiser-smoke] created Context version={} vram_total={}B vram_aliasable={}B",
            ctx.version_name(),
            ctx.gpu_memory_bytes()[0],
            ctx.gpu_memory_bytes()[1]
        );

        let make_tex = |format: DXGI_FORMAT, uav: bool, init_state: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 64,
                Height: 64,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: if uav {
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                } else {
                    D3D12_RESOURCE_FLAG_NONE
                },
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            // SAFETY: valid 64x64 2D texture descriptor on live D3D12 device.
            unsafe {
                host.device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, init_state, None, &mut out)
                    .expect("CreateCommittedResource 64x64")
            };
            out.unwrap()
        };

        let srv_state = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let uav_state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;

        let linear_depth = make_tex(DXGI_FORMAT_R32_FLOAT, false, srv_state);
        let motion_vectors = make_tex(DXGI_FORMAT_R16G16B16A16_FLOAT, false, srv_state);
        let normals = make_tex(DXGI_FORMAT_R10G10B10A2_UNORM, false, srv_state);
        let specular_albedo = make_tex(DXGI_FORMAT_R16G16B16A16_FLOAT, false, srv_state);
        let signal_in = make_tex(DXGI_FORMAT_R16G16B16A16_FLOAT, false, srv_state);
        let signal_out = make_tex(DXGI_FORMAT_R16G16B16A16_FLOAT, true, uav_state);

        let identity = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let proj = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, -1.001, -1.0],
            [0.0, 0.0, -0.1001, 0.0],
        ];

        let list = host.new_list().expect("allocate host command list");
        let dispatch_args = SpecularDispatch {
            linear_depth: &linear_depth,
            motion_vectors: &motion_vectors,
            normals: &normals,
            specular_albedo: &specular_albedo,
            signal_in: &signal_in,
            signal_out: &signal_out,
            motion_vector_scale: [1.0, 1.0, 1.0],
            jitter_offsets: [0.0, 0.0],
            camera_position_delta: [0.0, 0.0, 0.0],
            view: identity,
            projection: proj,
            linear_depth_bounds: [0.01, 10_000.0],
            render_size: [64, 64],
            frame_index: 0,
            flags: DISPATCH_RESET | DISPATCH_NON_ENCODED_ALBEDO,
        };

        ctx.dispatch_indirect_specular(&list.list, &dispatch_args)
            .expect("record indirect specular ray regeneration dispatch (frame 0)");

        // Also record a consecutive temporal accumulation frame (`frame_index = 1`, no reset).
        let frame1_args = SpecularDispatch {
            frame_index: 1,
            flags: DISPATCH_NON_ENCODED_ALBEDO,
            ..dispatch_args
        };
        ctx.dispatch_indirect_specular(&list.list, &frame1_args)
            .expect("record indirect specular ray regeneration dispatch (frame 1)");

        list.close();
        // SAFETY: submit and wait on a dedicated D3D12 fence before dropping resources & denoiser context.
        unsafe {
            let fence: ID3D12Fence = host
                .device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .expect("CreateFence");
            host.run_own(&list.list, &fence, 1).expect("submit denoiser smoke command list");
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }
            list.release();
            assert!(
                host.device.GetDeviceRemovedReason().is_ok(),
                "D3D12 device must remain healthy after denoiser execution"
            );
        }
        eprintln!("[denoiser-smoke] 2-frame 64x64 indirect specular dispatch executed and completed cleanly on GPU!");
    }
}
