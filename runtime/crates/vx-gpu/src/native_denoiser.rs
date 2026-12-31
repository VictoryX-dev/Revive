//! `REVIVE_NATIVE_DENOISER=off|probe|dlss-rr|ffx` (default `off`) and
//! `REVIVE_FSR_RR=0|1`: native vendor ray-tracing denoiser bridges for NVIDIA
//! DLSS Ray Reconstruction (`nvngx_dlssd.dll`, NGX feature 13) and AMD FSR Ray
//! Regeneration (`amd_fidelityfx_denoiser_dx12.dll`, FidelityFX Denoiser).
//!
//! - `off`: nothing is read or changed by `REVIVE_NATIVE_DENOISER`; every
//!   upscaler dispatch pays one `OnceLock` read unless `REVIVE_FSR_RR=1` or
//!   `ray_regeneration` (`ask_ffx`) enables FSR Ray Regeneration.
//! - `probe`: at the 1st and the 600th upscaler dispatch the log gets what a
//!   tester's bundle needs: whether NGX offers Ray Reconstruction and where
//!   `nvngx_dlssd.dll` was looked for, whether the FidelityFX loader is loaded
//!   and which denoiser versions it offers on this device, the tracked G-buffer
//!   pass with each slot's size, format and the guide [`crate::rr`] reads from
//!   it, and whether the hit distance and camera view guides were ever captured.
//! - `dlss-rr`: the probe, and Ray Reconstruction on where `REVIVE_RR` and
//!   the settings name nothing ([`crate::rr::asked`]).
//! - `ffx`: the probe, and AMD FSR Ray Regeneration enabled in place of the
//!   title's temporal reflection resolve when FSR upscaling is active (unless
//!   `REVIVE_FSR_RR=0` forces it off).
//!
//! The pure parts (words, precedence, description types, the report's text) are
//! in [`plan`]; the D3D12 compute prepare/scatter passes and FidelityFX
//! indirect-specular denoiser execution live in [`ffx_pass`].

mod ffx_pass;
pub mod plan;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};

pub use plan::Mode;

/// Stashed unmodulated spatial reflection outputs captured ahead of the
/// temporal reflection resolve on the same command list (`list_key`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpatialStash {
    pub raw_radiance: usize,
    pub raw_hit: usize,
}

/// Title resources bound to the intercepted temporal reflection resolve pass.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TemporalInputs {
    pub list_key: usize,
    pub hw_depth: usize,
    pub motion_vectors: usize,
    pub gi_flags: usize,
    pub ray_ids: usize,
    pub fallback_traced: usize,
    pub out_written: usize,
    pub out_history: usize,
    pub out_packed: usize,
    pub out_packed_uav_fmt: i32,
}

/// Settings override (`settings.ini` / F10 `ray_regeneration`):
/// 0 = unset (`None`), 1 = off (`Some(false)`), 2 = on (`Some(true)`).
static ASKED_FFX: AtomicU8 = AtomicU8::new(0);

fn fsr_rr_env() -> Option<bool> {
    static ENV: OnceLock<Option<bool>> = OnceLock::new();
    *ENV.get_or_init(|| plan::parse_bool_switch(std::env::var(plan::FSR_RR_SWITCH).ok().as_deref()))
}

fn asked_ffx_option() -> Option<bool> {
    match ASKED_FFX.load(Relaxed) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// Whether FSR Ray Regeneration is requested under the 3-level precedence:
/// `REVIVE_FSR_RR` > `REVIVE_NATIVE_DENOISER=ffx` > `ask_ffx` (default `false`).
pub(crate) fn ffx_requested() -> bool {
    plan::resolve_ffx_requested(fsr_rr_env(), mode(), asked_ffx_option())
}

/// Called by `vx-hle` settings (`ray_regeneration` in `settings.ini` / F10 menu).
pub fn ask_ffx(on: Option<bool>) {
    let code = match on {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    ASKED_FFX.store(code, Relaxed);
    if !ffx_requested() {
        ffx_pass::release_resources();
    }
}

/// Human-readable live status string for the F10 menu row (`Target::RayRegeneration`).
pub fn ffx_status() -> String {
    ffx_pass::status(ffx_requested(), fsr_rr_env())
}

/// Fast per-dispatch gate called by `draw::denoise_hook`: true iff FSR Ray Regeneration
/// is requested (`REVIVE_FSR_RR` / `REVIVE_NATIVE_DENOISER=ffx` / `ask_ffx(Some(true))`),
/// active upscaler is FSR (`crate::dlss::upscaler() == 2`), and the denoiser context
/// has not permanently failed with `NO_PROVIDER` / unsupported GPU.
#[inline]
pub(crate) fn ffx_active() -> bool {
    ffx_requested() && crate::dlss::upscaler() == crate::dlss::FSR && !ffx_pass::is_unsupported()
}

/// Stashes raw reflection radiance and hit-distance resource keys produced on
/// `list_key` for consumption by the subsequent temporal resolve on that list.
pub(crate) fn stash_spatial_inputs(list_key: usize, stash: SpatialStash) {
    ffx_pass::stash_spatial_inputs(list_key, stash);
}

/// Records `DenoisePrepare` -> `ffx::denoiser::Context::dispatch_indirect_specular` ->
/// `DenoiseScatterOut` in place of the title's temporal reflection resolve.
/// Returns `Err` before mutating title outputs whenever frame parameters, guides,
/// or hardware support are unavailable so the caller runs its safe fallback.
pub(crate) fn record_ffx_reflections(
    list: &crate::host::HostList,
    inputs: &TemporalInputs,
) -> Result<(), &'static str> {
    ffx_pass::record_ffx_reflections(list, inputs)
}

/// The mode asked, read once; a word it does not know is said once and runs off.
pub fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match plan::parse_mode(std::env::var(plan::SWITCH).ok().as_deref()) {
        Ok(mode) => {
            if mode.reports() {
                tracing::info!(mode = mode.word(), "{}: experimental native denoiser bridge", plan::SWITCH);
            }
            mode
        }
        Err(why) => {
            tracing::warn!("{why}");
            Mode::Off
        }
    })
}

/// What the mode asks of Ray Reconstruction where nothing else does.
pub(crate) fn rr_request() -> Option<bool> {
    mode().rr_request()
}

static DISPATCHES: AtomicU64 = AtomicU64::new(0);
/// The upscaler dispatches the report is written at: the first, and one
/// about ten seconds into play at 60 fps, when the G-buffer pass has settled.
const REPORT_AT: [u64; 2] = [1, 600];

/// Each upscaler dispatch the layer records (DLSS, XeSS, FSR, DittoSR).
pub(crate) fn on_dispatch(upscaler: &'static str, render: [u32; 2]) {
    if !mode().reports() {
        return;
    }
    let n = DISPATCHES.fetch_add(1, Relaxed) + 1;
    if !REPORT_AT.contains(&n) {
        return;
    }
    for line in plan::report(&facts(upscaler, render, n)) {
        tracing::info!("{}: {line}", plan::SWITCH);
    }
}

fn exe_dir() -> Option<std::path::PathBuf> {
    std::env::current_exe().ok().and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
}

fn existing(paths: &[String]) -> Vec<String> {
    paths.iter().filter(|p| std::path::Path::new(p.as_str()).is_file()).cloned().collect()
}

/// The FidelityFX denoiser versions the loader offers on the host device,
/// asked once (the query may load the provider library).
fn ffx_versions() -> Vec<String> {
    static VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
    VERSIONS
        .get_or_init(|| {
            if crate::ffx::device_removed() {
                return Vec::new();
            }
            let mut offered = crate::ffx::denoiser::supported_versions();
            if offered.is_empty() {
                offered = crate::ffx::versions(crate::ffx::Library::Amd, plan::FFX_CREATE_DENOISER);
            }
            offered.into_iter().map(|(id, name)| format!("{name} ({id:#x})")).collect()
        })
        .clone()
}

fn local_appdata_sdk_folder() -> Option<String> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|p| !p.is_empty())?;
    Some(std::path::PathBuf::from(base).join(r"ReVIve\sdk\fidelityfx").display().to_string())
}

fn facts(upscaler: &'static str, render: [u32; 2], dispatch: u64) -> plan::Facts {
    let exe = exe_dir();
    let beside = |name: &str| exe.as_ref().map(|d| d.join(name).display().to_string());
    let exe_text = exe.as_ref().map(|d| d.display().to_string());

    let model = crate::dlss::model_folder();
    let rr_dll_searched = plan::dll_candidates(&[model.as_deref(), exe_text.as_deref()], plan::NGX_RR_DLL);
    let rr_dll_found = existing(&rr_dll_searched);

    let fsr_path = std::env::var("REVIVE_FSR_PATH").ok().filter(|p| !p.trim().is_empty());
    let amd_sdk = crate::ffx::amd_sdk_folder().map(|p| p.display().to_string());
    let local_sdk = local_appdata_sdk_folder();
    let (fidelityfx, fsr) = (beside("fidelityfx"), beside("fsr"));
    let ffx_dll_searched = plan::dll_candidates(
        &[
            fsr_path.as_deref(),
            amd_sdk.as_deref(),
            fidelityfx.as_deref(),
            fsr.as_deref(),
            local_sdk.as_deref(),
        ],
        plan::FFX_DENOISER_DLL,
    );
    let ffx_dll_found = existing(&ffx_dll_searched).into_iter().next();
    let ffx_loader = crate::ffx::api(crate::ffx::Library::Amd).is_some();
    let ffx_versions = if ffx_loader { ffx_versions() } else { Vec::new() };

    let (hit_captured, view_captured) = crate::rr::captured();
    plan::Facts {
        mode: mode(),
        upscaler,
        render,
        dispatch,
        ngx_rr_available: crate::dlss::rr_available(),
        rr_dll_searched,
        rr_dll_found,
        rr_status: crate::rr::status(),
        ffx_loader,
        ffx_dll_searched,
        ffx_dll_found,
        ffx_versions,
        ffx_status: ffx_status(),
        gbuffer: crate::rr::guide_facts(render),
        hit_captured,
        view_captured,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_appdata_sdk_folder_is_included_in_ffx_search_candidates() {
        let local_sdk = local_appdata_sdk_folder();
        let candidates = plan::dll_candidates(
            &[Some(r"E:\game\fidelityfx"), local_sdk.as_deref()],
            plan::FFX_DENOISER_DLL,
        );
        assert_eq!(candidates[0], r"E:\game\fidelityfx\amd_fidelityfx_denoiser_dx12.dll");
        if local_sdk.is_some() {
            assert!(
                candidates.iter().any(|c| c.ends_with(r"ReVIve\sdk\fidelityfx\amd_fidelityfx_denoiser_dx12.dll")),
                "{candidates:?}"
            );
        }
    }

    #[test]
    fn ask_ffx_status_gate_and_stash_roundtrip() {
        ask_ffx(None);
        let status_off = ffx_status();
        assert!(!status_off.is_empty());

        ask_ffx(Some(true));
        let status_on = ffx_status();
        assert!(!status_on.is_empty());
        // Gate depends on active upscaler == FSR (2).
        let expected_gate = crate::dlss::upscaler() == crate::dlss::FSR && !ffx_pass::is_unsupported();
        assert_eq!(ffx_active(), expected_gate);

        stash_spatial_inputs(0xDEAD_BEEF, SpatialStash { raw_radiance: 1, raw_hit: 2 });
        ask_ffx(Some(false));
        ask_ffx(None);

        let dummy_inputs = TemporalInputs {
            list_key: 0xDEAD_BEEF,
            hw_depth: 0,
            motion_vectors: 0,
            gi_flags: 0,
            ray_ids: 0,
            fallback_traced: 0,
            out_written: 0,
            out_history: 0,
            out_packed: 0,
            out_packed_uav_fmt: 0,
        };
        assert_eq!(dummy_inputs.list_key, 0xDEAD_BEEF);
        if let Some(host) = crate::host::host()
            && let Ok(list) = host.new_list()
        {
            stash_spatial_inputs(0xCAFE_1234, SpatialStash { raw_radiance: 10, raw_hit: 20 });
            let inputs = TemporalInputs { list_key: 0xCAFE_1234, ..dummy_inputs };
            assert!(record_ffx_reflections(&list, &inputs).is_err());
            assert!(list.untouched(), "early fallback must not mutate HostList");
            list.close();
            list.release();
        }
    }
}
