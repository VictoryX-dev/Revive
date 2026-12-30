//! `REVIVE_NATIVE_DENOISER=off|probe|dlss-rr|ffx` (default `off`): an
//! experimental bridge toward the vendors' own ray-tracing denoisers, NVIDIA
//! DLSS Ray Reconstruction (`nvngx_dlssd.dll`, NGX feature 13) and AMD's
//! FidelityFX denoiser (FSR Ray Regeneration, `amd_fidelityfx_denoiser_dx12.dll`).
//!
//! - `off`: nothing is read or changed; every upscaler dispatch pays one
//!   `OnceLock` read.
//! - `probe`: at the 1st and the 600th upscaler dispatch the log gets what a
//!   tester's bundle needs: whether NGX offers Ray Reconstruction and where
//!   `nvngx_dlssd.dll` was looked for, whether the FidelityFX loader is loaded
//!   and which denoiser versions it offers on this device, the tracked G-buffer
//!   pass with each slot's size, format and the guide [`crate::rr`] reads from
//!   it, and whether the hit distance and camera view guides were ever captured.
//! - `dlss-rr`: the probe, and Ray Reconstruction on where `REVIVE_RR` and
//!   the settings name nothing ([`crate::rr::asked`]).
//! - `ffx`: the probe. No FidelityFX denoiser context is made and the title's
//!   own temporal denoising stays: that needs the noisy signals split per
//!   lobe, which the title's passes do not give (see the blueprint).
//!
//! The pure parts (words, description types, the report's text) are in
//! [`plan`].

pub mod plan;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub use plan::Mode;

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
            crate::ffx::versions(crate::ffx::Library::Amd, plan::FFX_CREATE_DENOISER)
                .into_iter()
                .map(|(id, name)| format!("{name} ({id:#x})"))
                .collect()
        })
        .clone()
}

fn facts(upscaler: &'static str, render: [u32; 2], dispatch: u64) -> plan::Facts {
    let exe = exe_dir();
    let beside = |name: &str| exe.as_ref().map(|d| d.join(name).display().to_string());
    let exe_text = exe.as_ref().map(|d| d.display().to_string());

    let model = crate::dlss::model_folder();
    let rr_dll_searched = plan::dll_candidates(&[model.as_deref(), exe_text.as_deref()], plan::NGX_RR_DLL);
    let rr_dll_found = existing(&rr_dll_searched);

    let fsr_path = std::env::var("REVIVE_FSR_PATH").ok().filter(|p| !p.trim().is_empty());
    let (fidelityfx, fsr) = (beside("fidelityfx"), beside("fsr"));
    let ffx_dll_searched =
        plan::dll_candidates(&[fsr_path.as_deref(), fidelityfx.as_deref(), fsr.as_deref()], plan::FFX_DENOISER_DLL);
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
        gbuffer: crate::rr::guide_facts(render),
        hit_captured,
        view_captured,
    }
}
