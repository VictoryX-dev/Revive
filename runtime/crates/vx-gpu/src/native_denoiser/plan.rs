//! The pure parts of `REVIVE_NATIVE_DENOISER` and `REVIVE_FSR_RR` ([`super`]):
//! the switch words, precedence resolution, FidelityFX denoiser description
//! types, DXGI format names for the guide report, where the two vendors'
//! denoiser libraries are looked for, and the report's lines. No D3D12 and
//! no I/O: what the glue in [`super`] gathers comes here as plain values
//! (`rustc --test plan.rs`).

/// The bridge switch's name.
pub const SWITCH: &str = "REVIVE_NATIVE_DENOISER";
/// Direct override switch for AMD FSR Ray Regeneration (`1`/`on`/`true` forces
/// on; `0`/`off`/`false` forces off; wins ahead of [`SWITCH`] and F10 settings).
pub const FSR_RR_SWITCH: &str = "REVIVE_FSR_RR";

pub(crate) const FSR_PREPARE: &str = "layer: FSR Ray Regeneration prepare";
pub(crate) const FSR_DISPATCH: &str = "layer: FSR Ray Regeneration dispatch";
pub(crate) const FSR_SCATTER: &str = "layer: FSR Ray Regeneration scatter";

/// NVIDIA's Ray Reconstruction library (`NVSDK_NGX_Feature_RayReconstruction`,
/// `SuperSamplingDenoising` in the parameter names): NGX loads it from the
/// model folder or the program's own.
pub const NGX_RR_DLL: &str = "nvngx_dlssd.dll";
/// `NVSDK_NGX_Feature_SuperSamplingDenoising` (`nvsdk_ngx_defs.h`).
pub const NGX_FEATURE_RAY_RECONSTRUCTION: i32 = 13;

/// AMD's FSR Ray Regeneration provider, beside `amd_fidelityfx_loader_dx12.dll`.
pub const FFX_DENOISER_DLL: &str = "amd_fidelityfx_denoiser_dx12.dll";
/// `FFX_API_EFFECT_MASK` (`ffx_api.h`).
pub const FFX_EFFECT_MASK: u32 = 0x00ff_0000;
/// `FFX_API_EFFECT_ID_DENOISER` (`ffx_api.h`).
pub const FFX_EFFECT_DENOISER: u32 = 0x0005_0000;

/// `FFX_API_MAKE_EFFECT_SUB_ID(effect, sub)` (`ffx_api.h`).
pub const fn ffx_effect_sub_id(effect: u32, sub: u32) -> u32 {
    (effect & FFX_EFFECT_MASK) | (sub & !FFX_EFFECT_MASK)
}

/// `FFX_API_CREATE_CONTEXT_DESC_TYPE_DENOISER` (`ffx_denoiser.h`): the exact
/// creation descriptor type `ffxQueryDescGetVersions` (`amd_fidelityfx_loader_dx12.dll`
/// and `amd_fidelityfx_denoiser_dx12.dll`) expects (`0x0005_0001`, matching how
/// `CREATE_FRAMEGENERATION` is `0x0002_0001`).
pub const FFX_CREATE_DENOISER: u64 = ffx_effect_sub_id(FFX_EFFECT_DENOISER, 0x01) as u64;
/// `FFX_API_DISPATCH_DESC_TYPE_DENOISER`.
pub const FFX_DISPATCH_DENOISER: u64 = ffx_effect_sub_id(FFX_EFFECT_DENOISER, 0x41) as u64;
/// `FFX_API_QUERY_DESC_TYPE_DENOISER_GPU_MEMORY_USAGE`.
pub const FFX_QUERY_DENOISER_GPU_MEMORY: u64 = ffx_effect_sub_id(FFX_EFFECT_DENOISER, 0x82) as u64;

/// What `REVIVE_NATIVE_DENOISER` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The default: nothing is read, reported or changed by [`SWITCH`].
    Off,
    /// Report only: library presence, NGX's answer, the G-buffer guides.
    Probe,
    /// The report, and DLSS Ray Reconstruction on where `REVIVE_RR` names
    /// nothing (an explicit `REVIVE_RR` or the settings still win).
    DlssRr,
    /// The report with the FidelityFX denoiser's versions on this device, and
    /// AMD FSR Ray Regeneration enabled where `REVIVE_FSR_RR` is not forced off.
    Ffx,
}

impl Mode {
    pub fn word(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Probe => "probe",
            Mode::DlssRr => "dlss-rr",
            Mode::Ffx => "ffx",
        }
    }

    /// Whether the mode writes the report.
    pub fn reports(self) -> bool {
        self != Mode::Off
    }

    /// What the mode asks of Ray Reconstruction: on for `dlss-rr`, nothing
    /// (the earlier answer stands) otherwise.
    pub fn rr_request(self) -> Option<bool> {
        (self == Mode::DlssRr).then_some(true)
    }
}

/// Parses an explicit boolean override (`REVIVE_FSR_RR`):
/// `1` / `on` / `true` -> `Some(true)`, `0` / `off` / `false` -> `Some(false)`,
/// unset or unrecognized -> `None`.
pub fn parse_bool_switch(value: Option<&str>) -> Option<bool> {
    let word = value?.trim();
    if word.eq_ignore_ascii_case("1")
        || word.eq_ignore_ascii_case("on")
        || word.eq_ignore_ascii_case("true")
    {
        Some(true)
    } else if word.eq_ignore_ascii_case("0")
        || word.eq_ignore_ascii_case("off")
        || word.eq_ignore_ascii_case("false")
    {
        Some(false)
    } else {
        None
    }
}

/// Resolves whether AMD FSR Ray Regeneration is requested according to precedence:
/// 1. `fsr_rr_env` (`REVIVE_FSR_RR`) wins first when explicitly `Some(true)` or `Some(false)`.
/// 2. Else `mode == Mode::Ffx` (`REVIVE_NATIVE_DENOISER=ffx`) enables it.
/// 3. Else `asked` (`ask_ffx` from `settings.ini` / F10 `ray_regeneration`, default `false`).
pub const fn resolve_ffx_requested(
    fsr_rr_env: Option<bool>,
    mode: Mode,
    asked: Option<bool>,
) -> bool {
    if let Some(forced) = fsr_rr_env {
        return forced;
    }
    if matches!(mode, Mode::Ffx) {
        return true;
    }
    match asked {
        Some(on) => on,
        None => false,
    }
}

/// The switch's value as a mode. Unset, empty or blank is [`Mode::Off`]; a
/// word it does not know is an error (the caller says so once and runs off).
pub fn parse_mode(value: Option<&str>) -> Result<Mode, String> {
    let Some(raw) = value else { return Ok(Mode::Off) };
    let word = raw.trim();
    if word.is_empty() {
        return Ok(Mode::Off);
    }
    match word.to_ascii_lowercase().as_str() {
        "off" | "0" | "false" | "no" => Ok(Mode::Off),
        "probe" | "1" | "on" | "true" | "yes" => Ok(Mode::Probe),
        "dlss-rr" | "dlss_rr" | "dlssrr" | "rr" => Ok(Mode::DlssRr),
        "ffx" | "amd" | "amdnr" | "fsr-rr" => Ok(Mode::Ffx),
        _ => Err(format!("{SWITCH}=\"{word}\" is not off, probe, dlss-rr or ffx; off is used")),
    }
}

/// The DXGI format's name, short, for the formats a G-buffer, depth or
/// hit-distance target here is made of; `None` for the rest.
pub fn format_name(format: u32) -> Option<&'static str> {
    Some(match format {
        0 => "UNKNOWN",
        2 => "RGBA32F",
        6 => "RGB32F",
        9 => "RGBA16_TYPELESS",
        10 => "RGBA16F",
        11 => "RGBA16_UNORM",
        13 => "RGBA16_SNORM",
        16 => "RG32F",
        20 => "D32F_S8X24",
        23 => "RGB10A2_TYPELESS",
        24 => "RGB10A2_UNORM",
        26 => "R11G11B10F",
        27 => "RGBA8_TYPELESS",
        28 => "RGBA8_UNORM",
        29 => "RGBA8_UNORM_SRGB",
        33 => "RG16_TYPELESS",
        34 => "RG16F",
        35 => "RG16_UNORM",
        37 => "RG16_SNORM",
        39 => "R32_TYPELESS",
        40 => "D32F",
        41 => "R32F",
        42 => "R32_UINT",
        44 => "R24G8_TYPELESS",
        45 => "D24_S8",
        48 => "RG8_TYPELESS",
        49 => "RG8_UNORM",
        53 => "R16_TYPELESS",
        54 => "R16F",
        55 => "D16",
        56 => "R16_UNORM",
        60 => "R8_TYPELESS",
        61 => "R8_UNORM",
        87 => "BGRA8_UNORM",
        90 => "BGRA8_TYPELESS",
        91 => "BGRA8_UNORM_SRGB",
        _ => return None,
    })
}

/// `RGBA8_UNORM_SRGB(29)`, or `fmt 77` for one [`format_name`] has no name for.
pub fn format_label(format: u32) -> String {
    match format_name(format) {
        Some(name) => format!("{name}({format})"),
        None => format!("fmt {format}"),
    }
}

/// What each guide is called by the two denoisers' APIs: NGX's parameter
/// name (`nvsdk_ngx_defs_dlssd.h`) and the field of `ffxDispatchDescDenoiser`
/// (`ffx_denoiser.h`, SDK 2.3 layout). `role` is the name [`crate::rr`]'s map uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuideRole {
    pub role: &'static str,
    pub ngx: &'static str,
    pub ffx: &'static str,
}

pub const GUIDES: [GuideRole; 8] = [
    GuideRole { role: "albedo", ngx: "DLSS.Input.DiffuseAlbedo", ffx: "diffuseAlbedo (sqrt-encoded unless NON_ENCODED_ALBEDO)" },
    GuideRole { role: "specular", ngx: "DLSS.Input.SpecularAlbedo", ffx: "specularAlbedo (sqrt-encoded unless NON_ENCODED_ALBEDO)" },
    GuideRole { role: "normals", ngx: "GBuffer.Normals", ffx: "normals.rg (octahedral)" },
    GuideRole { role: "roughness", ngx: "GBuffer.Roughness (or normals.a, DLSS.Roughness.Mode)", ffx: "normals.b (linear roughness)" },
    GuideRole { role: "specmv", ngx: "GBuffer.SpecularMvec", ffx: "(none)" },
    GuideRole { role: "hit", ngx: "DLSSD.SpecularHitDistance", ffx: "specular radiance .a (ray length)" },
    GuideRole { role: "depth", ngx: "Depth (the upscaler dispatch's)", ffx: "linearDepth (signed linear view depth)" },
    GuideRole { role: "motion", ngx: "MotionVectors (the upscaler dispatch's)", ffx: "motionVectors.rg (+ .b linear depth delta)" },
];

pub fn guide(role: &str) -> Option<&'static GuideRole> {
    GUIDES.iter().find(|g| g.role == role)
}

/// The paths `name` is looked for at, one per folder given, in order, the
/// same folder once.
pub fn dll_candidates(folders: &[Option<&str>], name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for folder in folders.iter().flatten() {
        let folder = folder.trim().trim_end_matches(['\\', '/']);
        if folder.is_empty() {
            continue;
        }
        let path = format!(r"{folder}\{name}");
        if !out.iter().any(|p| p.eq_ignore_ascii_case(&path)) {
            out.push(path);
        }
    }
    out
}

/// One colour slot of the tracked G-buffer pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotFact {
    pub slot: usize,
    /// The guides [`crate::rr`]'s map reads from the slot.
    pub roles: Vec<&'static str>,
    /// The format the pass's map expects of the view (0: a null slot).
    pub view_format: u32,
    /// The target bound there when the pass was last seen: width, height, format.
    pub texture: Option<(u64, u32, u32)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GBufferFacts {
    pub pass_key: String,
    pub size: [u32; 2],
    /// The frame the pass was last bound in, and the frame now.
    pub frame: u64,
    pub now: u64,
    pub slots: Vec<SlotFact>,
}

/// What the report says, as the glue found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    pub mode: Mode,
    pub upscaler: &'static str,
    pub render: [u32; 2],
    pub dispatch: u64,
    pub ngx_rr_available: bool,
    pub rr_dll_searched: Vec<String>,
    pub rr_dll_found: Vec<String>,
    pub rr_status: String,
    pub ffx_loader: bool,
    pub ffx_dll_searched: Vec<String>,
    pub ffx_dll_found: Option<String>,
    pub ffx_versions: Vec<String>,
    pub ffx_status: String,
    pub gbuffer: Result<GBufferFacts, String>,
    pub hit_captured: bool,
    pub view_captured: bool,
}

fn found_or_searched(found: &[String], searched: &[String]) -> String {
    if !found.is_empty() {
        format!("found at {}", found.join("; "))
    } else if searched.is_empty() {
        "not looked for (no folder known)".to_owned()
    } else {
        format!("not found in {}", searched.join("; "))
    }
}

/// The report's lines, in order.
pub fn report(f: &Facts) -> Vec<String> {
    let mut lines = vec![format!(
        "mode {}, upscaler {}, render {}x{}, upscaler dispatch #{}",
        f.mode.word(),
        f.upscaler,
        f.render[0],
        f.render[1],
        f.dispatch
    )];
    lines.push(format!(
        "NGX SuperSamplingDenoising (feature {NGX_FEATURE_RAY_RECONSTRUCTION}) {}; {NGX_RR_DLL} {}; Ray Reconstruction: {}",
        if f.ngx_rr_available { "available" } else { "unavailable" },
        found_or_searched(&f.rr_dll_found, &f.rr_dll_searched),
        f.rr_status
    ));
    let ffx_found: Vec<String> = f.ffx_dll_found.iter().cloned().collect();
    lines.push(format!(
        "FidelityFX loader {}; {FFX_DENOISER_DLL} {}; denoiser versions (create {FFX_CREATE_DENOISER:#x}): {}; FSR Ray Regeneration: {}",
        if f.ffx_loader { "loaded" } else { "not loaded" },
        found_or_searched(&ffx_found, &f.ffx_dll_searched),
        if !f.ffx_loader {
            "not asked (no loader)".to_owned()
        } else if f.ffx_versions.is_empty() {
            "none offered on this device".to_owned()
        } else {
            f.ffx_versions.join(", ")
        },
        f.ffx_status
    ));
    match &f.gbuffer {
        Err(why) => lines.push(format!("G-buffer guides: {why}")),
        Ok(g) => {
            lines.push(format!(
                "G-buffer {} at {}x{} ({}), last bound {} frame(s) ago",
                g.pass_key,
                g.size[0],
                g.size[1],
                if g.size == f.render { "the render size" } else { "NOT the render size: RR falls back to SR" },
                g.now.saturating_sub(g.frame)
            ));
            for s in &g.slots {
                let texture = match s.texture {
                    Some((w, h, fmt)) => format!("{w}x{h} {}", format_label(fmt)),
                    None if s.view_format == 0 => "null".to_owned(),
                    None => "not held".to_owned(),
                };
                let roles = if s.roles.is_empty() {
                    "no guide".to_owned()
                } else {
                    s.roles
                        .iter()
                        .map(|r| match guide(r) {
                            Some(g) => format!("{r} -> {}", g.ngx),
                            None => (*r).to_owned(),
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                lines.push(format!("  slot {}: view {}, target {texture}, {roles}", s.slot, format_label(s.view_format)));
            }
        }
    }
    lines.push(format!(
        "specular hit distance {}; camera view {}",
        if f.hit_captured { "captured" } else { "never captured (DLSSD.SpecularHitDistance is null)" },
        if f.view_captured { "captured" } else { "never captured (N.V for specular albedo is a constant)" }
    ));
    lines.push(format!(
        "REVIVE_CARD_TIMES=1 reports GPU time by pass (DLSS: \"layer: DLSS Ray Reconstruction\", \"layer: DLSS upscaling\". \
         FSR: \"{FSR_PREPARE}\", \"{FSR_DISPATCH}\", \"{FSR_SCATTER}\", \"layer: FSR upscaling\")"
    ));
    lines.push(verdict(f));
    lines
}

fn verdict(f: &Facts) -> String {
    match f.mode {
        Mode::Off => "off".to_owned(),
        Mode::Probe => "probe: nothing changed".to_owned(),
        Mode::DlssRr if !f.ngx_rr_available => format!(
            "dlss-rr: NGX offers no Ray Reconstruction here; put {NGX_RR_DLL} beside the DLSS models (REVIVE_DLSS_PATH or dlss\\) on an RTX card"
        ),
        Mode::DlssRr if f.upscaler != "DLSS" => {
            format!("dlss-rr: the upscaler is {}, not DLSS; Ray Reconstruction runs only in place of DLSS SR", f.upscaler)
        }
        Mode::DlssRr => "dlss-rr: Ray Reconstruction asked (as REVIVE_RR=1)".to_owned(),
        Mode::Ffx if f.ffx_dll_found.is_none() => {
            format!("ffx: no {FFX_DENOISER_DLL} beside the FidelityFX loader; nothing to bridge")
        }
        Mode::Ffx if f.upscaler != "FSR" => {
            format!("ffx: the upscaler is {}, not FSR; FSR Ray Regeneration runs only with FSR upscaling", f.upscaler)
        }
        Mode::Ffx if f.ffx_loader && f.ffx_versions.is_empty() => format!(
            "ffx: the FidelityFX runtime offers no denoiser here; {FFX_DENOISER_DLL} requires RDNA 4 (RX 9000+)"
        ),
        Mode::Ffx => format!("ffx: FSR Ray Regeneration asked (as {FSR_RR_SWITCH}=1)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_empty_and_off_words_are_off() {
        for v in [None, Some(""), Some("  "), Some("off"), Some("0"), Some("FALSE"), Some("no")] {
            assert_eq!(parse_mode(v), Ok(Mode::Off), "{v:?}");
        }
    }

    #[test]
    fn mode_words_parse_trimmed_and_case_blind() {
        assert_eq!(parse_mode(Some(" Probe ")), Ok(Mode::Probe));
        assert_eq!(parse_mode(Some("1")), Ok(Mode::Probe));
        assert_eq!(parse_mode(Some("DLSS-RR")), Ok(Mode::DlssRr));
        assert_eq!(parse_mode(Some("rr")), Ok(Mode::DlssRr));
        assert_eq!(parse_mode(Some("ffx")), Ok(Mode::Ffx));
        assert_eq!(parse_mode(Some("amdnr")), Ok(Mode::Ffx));
        let err = parse_mode(Some("nrd")).unwrap_err();
        assert!(err.contains(SWITCH) && err.contains("nrd"), "{err}");
    }

    #[test]
    fn fsr_rr_switch_precedence_honors_env_then_mode_then_settings() {
        assert_eq!(parse_bool_switch(None), None);
        assert_eq!(parse_bool_switch(Some("")), None);
        assert_eq!(parse_bool_switch(Some("auto")), None);
        for on in ["1", " on ", "TRUE", "True"] {
            assert_eq!(parse_bool_switch(Some(on)), Some(true), "{on}");
        }
        for off in ["0", " off ", "FALSE", "False"] {
            assert_eq!(parse_bool_switch(Some(off)), Some(false), "{off}");
        }

        // 1. REVIVE_FSR_RR wins first over both Mode::Ffx and ask_ffx.
        for mode in [Mode::Off, Mode::Probe, Mode::DlssRr, Mode::Ffx] {
            for asked in [None, Some(false), Some(true)] {
                assert!(resolve_ffx_requested(Some(true), mode, asked));
                assert!(!resolve_ffx_requested(Some(false), mode, asked));
            }
        }
        // 2. Without REVIVE_FSR_RR, Mode::Ffx enables FSR Ray Regeneration.
        for asked in [None, Some(false), Some(true)] {
            assert!(resolve_ffx_requested(None, Mode::Ffx, asked));
        }
        // 3. Otherwise, ask_ffx controls it (default false).
        for mode in [Mode::Off, Mode::Probe, Mode::DlssRr] {
            assert!(!resolve_ffx_requested(None, mode, None));
            assert!(!resolve_ffx_requested(None, mode, Some(false)));
            assert!(resolve_ffx_requested(None, mode, Some(true)));
        }
    }

    #[test]
    fn only_dlss_rr_asks_for_ray_reconstruction_and_off_reports_nothing() {
        assert_eq!(Mode::Off.rr_request(), None);
        assert_eq!(Mode::Probe.rr_request(), None);
        assert_eq!(Mode::Ffx.rr_request(), None);
        assert_eq!(Mode::DlssRr.rr_request(), Some(true));
        assert!(!Mode::Off.reports());
        assert!(Mode::Probe.reports() && Mode::DlssRr.reports() && Mode::Ffx.reports());
        for m in [Mode::Off, Mode::Probe, Mode::DlssRr, Mode::Ffx] {
            assert_eq!(parse_mode(Some(m.word())), Ok(m));
        }
    }

    #[test]
    fn ffx_denoiser_description_types_match_the_sdk_headers() {
        assert_eq!(FFX_CREATE_DENOISER, 0x0005_0001);
        assert_eq!(FFX_DISPATCH_DENOISER, 0x0005_0041);
        assert_eq!(FFX_QUERY_DENOISER_GPU_MEMORY, 0x0005_0082);
        // The upscaler's create type is effect 1, sub 0, as `ffx.rs` has it.
        assert_eq!(ffx_effect_sub_id(0x0001_0000, 0), 0x0001_0000);
    }

    #[test]
    fn the_built_in_gbuffer_formats_have_names() {
        // `rr::BUILT_IN`: pass:29/28/28/28/34/28; hit 41 | 54; specmv 16 | 34.
        for f in [29, 28, 34, 41, 54, 16, 10, 2, 6] {
            assert!(format_name(f).is_some(), "{f}");
        }
        assert_eq!(format_label(29), "RGBA8_UNORM_SRGB(29)");
        assert_eq!(format_label(77), "fmt 77");
    }

    #[test]
    fn every_rr_map_role_has_both_api_names() {
        for role in ["albedo", "specular", "normals", "roughness", "specmv", "hit", "depth", "motion"] {
            let g = guide(role).unwrap_or_else(|| panic!("{role}"));
            assert!(!g.ngx.is_empty() && !g.ffx.is_empty());
        }
        assert!(guide("nonsense").is_none());
    }

    #[test]
    fn dll_candidates_skip_missing_and_repeated_folders() {
        let got = dll_candidates(&[Some(r"C:\m\"), None, Some("  "), Some(r"c:\M"), Some("D:/x/")], NGX_RR_DLL);
        assert_eq!(got, vec![r"C:\m\nvngx_dlssd.dll".to_owned(), r"D:/x\nvngx_dlssd.dll".to_owned()]);
        assert!(dll_candidates(&[None], FFX_DENOISER_DLL).is_empty());
    }

    fn facts(mode: Mode) -> Facts {
        Facts {
            mode,
            upscaler: "DLSS",
            render: [1920, 1080],
            dispatch: 1,
            ngx_rr_available: false,
            rr_dll_searched: vec![r"E:\g\dlss\nvngx_dlssd.dll".to_owned()],
            rr_dll_found: Vec::new(),
            rr_status: "Off".to_owned(),
            ffx_loader: true,
            ffx_dll_searched: vec![r"E:\g\fidelityfx\amd_fidelityfx_denoiser_dx12.dll".to_owned()],
            ffx_dll_found: Some(r"E:\g\fidelityfx\amd_fidelityfx_denoiser_dx12.dll".to_owned()),
            ffx_versions: vec!["1.2.1 (0x1)".to_owned()],
            ffx_status: "Off".to_owned(),
            gbuffer: Ok(GBufferFacts {
                pass_key: "pass:29/28/28/28/34/28".to_owned(),
                size: [1920, 1080],
                frame: 10,
                now: 11,
                slots: vec![
                    SlotFact { slot: 0, roles: vec!["albedo"], view_format: 29, texture: Some((1920, 1080, 27)) },
                    SlotFact { slot: 1, roles: vec!["normals", "roughness"], view_format: 28, texture: Some((1920, 1080, 27)) },
                    SlotFact { slot: 3, roles: vec![], view_format: 28, texture: None },
                ],
            }),
            hit_captured: false,
            view_captured: false,
        }
    }

    #[test]
    fn the_report_names_libraries_guides_and_gaps() {
        let text = report(&facts(Mode::Probe)).join("\n");
        assert!(text.contains("mode probe, upscaler DLSS, render 1920x1080"), "{text}");
        assert!(text.contains("SuperSamplingDenoising (feature 13) unavailable"), "{text}");
        assert!(text.contains(r"nvngx_dlssd.dll not found in E:\g\dlss\nvngx_dlssd.dll"), "{text}");
        assert!(text.contains("denoiser versions (create 0x50001): 1.2.1 (0x1); FSR Ray Regeneration: Off"), "{text}");
        assert!(text.contains("G-buffer pass:29/28/28/28/34/28 at 1920x1080 (the render size), last bound 1 frame(s) ago"), "{text}");
        assert!(text.contains("slot 0: view RGBA8_UNORM_SRGB(29), target 1920x1080 RGBA8_TYPELESS(27), albedo -> DLSS.Input.DiffuseAlbedo"));
        assert!(text.contains("slot 1: view RGBA8_UNORM(28)") && text.contains("roughness -> GBuffer.Roughness"));
        assert!(text.contains("slot 3: view RGBA8_UNORM(28), target not held, no guide"), "{text}");
        assert!(text.contains("DLSSD.SpecularHitDistance is null"));
        assert!(text.contains("REVIVE_CARD_TIMES=1"));
        for pass in ["prepare", "dispatch", "scatter"] {
            assert!(text.contains(&format!("\"layer: FSR Ray Regeneration {pass}\"")));
        }
        assert!(text.contains("\"layer: FSR upscaling\""));
        assert!(text.contains("\"layer: DLSS upscaling\""));
        assert!(text.ends_with("probe: nothing changed"), "{text}");
    }

    #[test]
    fn verdicts_say_what_is_missing() {
        let rr = report(&facts(Mode::DlssRr));
        assert!(rr.last().unwrap().contains("put nvngx_dlssd.dll beside the DLSS models"));
        let mut ready = facts(Mode::DlssRr);
        ready.ngx_rr_available = true;
        ready.upscaler = "FSR";
        assert!(report(&ready).last().unwrap().contains("the upscaler is FSR, not DLSS"));
        ready.upscaler = "DLSS";
        assert!(report(&ready).last().unwrap().contains("as REVIVE_RR=1"));
        let mut ffx = facts(Mode::Ffx);
        assert!(report(&ffx).last().unwrap().contains("the upscaler is DLSS, not FSR"));
        ffx.upscaler = "FSR";
        assert!(report(&ffx).last().unwrap().contains("as REVIVE_FSR_RR=1"));
        ffx.ffx_versions.clear();
        assert!(report(&ffx).last().unwrap().contains("requires RDNA 4"));
        ffx.ffx_dll_found = None;
        ffx.ffx_loader = false;
        let lines = report(&ffx);
        assert!(lines[2].contains("not loaded") && lines[2].contains("not asked (no loader)"), "{}", lines[2]);
        assert!(lines.last().unwrap().contains("nothing to bridge"));
    }

    #[test]
    fn a_missing_gbuffer_and_a_size_mismatch_are_said() {
        let mut f = facts(Mode::Probe);
        f.gbuffer = Err("pass:29/28/28/28/34/28 not seen yet".to_owned());
        assert!(report(&f).iter().any(|l| l == "G-buffer guides: pass:29/28/28/28/34/28 not seen yet"));
        let mut f = facts(Mode::Probe);
        if let Ok(g) = &mut f.gbuffer {
            g.size = [960, 540];
        }
        assert!(report(&f).iter().any(|l| l.contains("NOT the render size")));
    }
}
