//! DLSS Ray Reconstruction (`NVSDK_NGX_Feature_SuperSamplingDenoising = 13`) in place of
//! DLSS Super Resolution when `REVIVE_RR=1` or runtime settings enable it.
//!
//! Converts the title's G-buffer targets into linear diffuse albedo (`RGBA16F`),
//! integrated specular albedo (`RGBA16F`, `EnvBRDFApprox2`), and world-space normals + linear
//! roughness (`RGBA16F`, decoded from 24-bit octahedral normals and `1 - gloss`). Falls back to
//! DLSS Super Resolution transparently on any frame whose G-buffer or HDR input is absent.
//!
//! Ported from `skuza-oss/vodka` (GPL-3.0-or-later).

mod convert;
pub(crate) mod gbuffer;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::HostList;
use crate::object::This;
use crate::resource::HostTexture;

pub const BUILT_IN: &str = "pass:29/28/28/28/34/28,albedo:0,specular:2f0sq,normals:1oct24,roughness:1gloss";

const FFX_HDR: u32 = 1 << 0;
const GIVE_UP_AFTER: u64 = 30;
const MAX_FRESH_FRAMES: u64 = 4;

fn guide_age_limit(value: &str) -> u64 {
    value.trim().parse::<u64>().unwrap_or(MAX_FRESH_FRAMES).clamp(1, MAX_FRESH_FRAMES)
}

fn fresh_frames() -> u64 {
    static LIMIT: OnceLock<u64> = OnceLock::new();
    *LIMIT.get_or_init(|| guide_age_limit(&std::env::var("REVIVE_RR_FRESH_FRAMES").unwrap_or_default()))
}

/// Override from settings: 0 = unset (use env), 1 = off, 2 = on.
static ASKED_OVERRIDE: AtomicU8 = AtomicU8::new(0);
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static FAILED_IN_A_ROW: AtomicU64 = AtomicU64::new(0);
static USED: AtomicU64 = AtomicU64::new(0);
static FELL_BACK: AtomicU64 = AtomicU64::new(0);
static LAST_TAKEN: AtomicU8 = AtomicU8::new(0);
static SWITCHES: AtomicU64 = AtomicU64::new(0);
static HIT: Mutex<Option<(Arc<HostTexture>, GuideStamp)>> = Mutex::new(None);
static VIEW: Mutex<Option<(View, GuideStamp)>> = Mutex::new(None);

/// Recording workers follow the title's origin event. Submission can finish
/// the preceding Present between any two workers, including during a cut.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct GuideStamp {
    origin: u64,
    present: u64,
}

impl GuideStamp {
    fn now() -> Self {
        Self {
            origin: crate::frame::current(),
            present: crate::queue::presented() + 1,
        }
    }

    fn fresh_at(self, now: Self, limit: u64) -> bool {
        let age = now.present.saturating_sub(self.present);
        if self.origin == 0 || now.origin == 0 {
            return age <= limit;
        }
        // Keep a Present backstop even if the origin clock stops advancing.
        now.origin.saturating_sub(self.origin) <= limit && age <= limit + 1
    }

    fn keep(self, cut: Option<Self>) -> bool {
        cut.is_some_and(|now| {
            if self.origin == 0 || now.origin == 0 {
                self.present == now.present
            } else {
                self.origin == now.origin && self.present.abs_diff(now.present) <= 1
            }
        })
    }
}
static PREV_WORLD_TO_CLIP: Mutex<Option<([[f32; 4]; 4], [u32; 2])>> = Mutex::new(None);

/// `NVSDK_NGX_DLSS_Hint_Render_Preset` values valid for DLSS Ray Reconstruction (`nvsdk_ngx_defs_dlssd.h`).
/// Note: presets `G..O` (`7..15`) are Super Resolution-only and invalid for Ray Reconstruction.
const PRESET_D: u32 = 4; // DLSS 4 Transformer model (v310+ default)
const PRESET_E: u32 = 5; // Latest DLSS 4 Transformer model
const PRESET_F: u32 = 6; // Legacy CNN RR2 model (pre-310 fallback)

fn env_flag(name: &str) -> Option<bool> {
    let v = std::env::var(name).ok()?;
    let t = v.trim();
    if t.eq_ignore_ascii_case("1") || t.eq_ignore_ascii_case("on") || t.eq_ignore_ascii_case("true") {
        Some(true)
    } else if t.eq_ignore_ascii_case("0") || t.eq_ignore_ascii_case("off") || t.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

pub fn ask(on: Option<bool>) {
    let code = match on {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    ASKED_OVERRIDE.store(code, Relaxed);
    if !asked() {
        release_guides();
    }
}

pub fn asked() -> bool {
    match ASKED_OVERRIDE.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            static ENV: OnceLock<bool> = OnceLock::new();
            // `REVIVE_RR` first; `REVIVE_NATIVE_DENOISER=dlss-rr` only where it names nothing.
            *ENV.get_or_init(|| env_flag("REVIVE_RR").or_else(crate::native_denoiser::rr_request).unwrap_or(false))
        }
    }
}

pub(crate) fn ready() -> bool {
    // Returning false here goes directly to SR without recording a failed RR
    // attempt or changing settings.
    // It upscales in DLSS's place, so with another upscaler taken it counts as off, whatever
    // the settings keep: nothing is captured or held for it.
    asked()
        && crate::dlss::rr_available()
        && !GIVEN_UP.load(Relaxed)
        && crate::dlss::upscaler() == crate::dlss::DLSS
        && !crate::rt::explicitly_off()
}

#[inline]
fn gbuffer_tracking_active_with(
    rr_ready: bool,
    rt_explicitly_off: impl FnOnce() -> bool,
    ffx_active: impl FnOnce() -> bool,
    mode_reports: impl FnOnce() -> bool,
) -> bool {
    rr_ready || (!rt_explicitly_off() && (ffx_active() || mode_reports()))
}

pub(crate) fn gbuffer_tracking_active() -> bool {
    gbuffer_tracking_active_with(
        ready(),
        crate::rt::explicitly_off,
        crate::native_denoiser::ffx_active,
        || crate::native_denoiser::mode().reports(),
    )
}

/// Off unless asked for: on an RTX 3080 Ti with Ray Reconstruction (preset E, half-resolution
/// reflections) the raw rays left mirrors blocky and shiny floors and ceilings speckled, and
/// the title's own passes gave clean ones. FSR Ray Regeneration does not read this switch.
#[allow(dead_code)]
fn bypass_denoiser_switch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| vx_core::switch::on("REVIVE_RR_BYPASS_DENOISER"))
}

#[inline]
fn should_bypass_title_denoiser(switch_on: bool, rr_ready: bool, active_upscaler: u32, last_taken: u8) -> bool {
    switch_on && rr_ready && active_upscaler == crate::dlss::DLSS && last_taken == 2
}

/// Whether the title's reflection denoiser passes may be bypassed because DLSS Ray
/// Reconstruction is active (`REVIVE_RR_BYPASS_DENOISER`, default off) and evaluated
/// on the immediately preceding frame (`LAST_TAKEN == 2`). Any single-frame fallback
/// to DLSS SR calls [`took(false)`] (`LAST_TAKEN = 1`), restoring the title denoiser immediately.
#[allow(dead_code)]
pub(crate) fn bypass_title_denoiser() -> bool {
    should_bypass_title_denoiser(
        bypass_denoiser_switch(),
        ready(),
        crate::dlss::upscaler(),
        LAST_TAKEN.load(Relaxed),
    )
}

pub fn status() -> String {
    if !crate::dlss::rr_available() {
        return "Unavailable (NGX SuperSamplingDenoising missing; check dlss/nvngx_dlssd.dll).".to_owned();
    }
    if GIVEN_UP.load(Relaxed) {
        return "Fell back to DLSS SR after driver refusals.".to_owned();
    }
    if !asked() {
        return "Off (DLSS Super Resolution active).".to_owned();
    }
    if crate::dlss::upscaler() != crate::dlss::DLSS {
        return "Off while DLSS is not the upscaler.".to_owned();
    }
    if crate::rt::explicitly_off() {
        return "Ray tracing is off. Using DLSS Super Resolution.".to_owned();
    }
    let used = USED.load(Relaxed);
    let fell = FELL_BACK.load(Relaxed);
    if used > 0 {
        format!("Active ({used} upscalings, {fell} SR fallbacks).")
    } else {
        "On (waiting for G-buffer pass).".to_owned()
    }
}

/// D where the library has the transformer models: on an RTX 3080 Ti, E left copies of a moving
/// car's paint on the road it had just uncovered, and D, at the same frame time, did not.
#[inline]
fn default_rr_preset(dlssd_major: u16) -> u32 {
    if dlssd_major >= 310 { PRESET_D } else { PRESET_F }
}

fn parse_rr_preset(raw: Option<&str>, dlssd_major: u16) -> Result<u32, &str> {
    let auto = default_rr_preset(dlssd_major);
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() {
        return Ok(auto);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "auto" | "transformer" => Ok(auto),
        "default" | "0" => Ok(0),
        "a" | "1" => Ok(1),
        "b" | "2" => Ok(2),
        "c" | "3" => Ok(3),
        "d" | "4" => Ok(PRESET_D),
        "e" | "5" => Ok(PRESET_E),
        "f" | "6" | "cnn" => Ok(PRESET_F),
        _ => Err(trimmed),
    }
}

/// Whether `REVIVE_RR_PRESET` leaves the model to the settings file and the menu.
fn names_no_preset(raw: Option<&str>) -> bool {
    raw.is_none_or(|v| v.trim().is_empty() || v.trim().eq_ignore_ascii_case("auto"))
}

/// What `REVIVE_RR_PRESET` names as a preset number; `None` for nothing, or nothing known.
pub fn named_preset(raw: &str) -> Option<u32> {
    if names_no_preset(Some(raw)) {
        return None;
    }
    parse_rr_preset(Some(raw), crate::dlss::dlssd_major()).ok()
}

/// The settings' model (0: by the library), which [`preset`] takes at the next dispatch.
static ASKED_PRESET: AtomicU32 = AtomicU32::new(0);

/// Asks for a Ray Reconstruction model (`None`: the default). Another one than before makes
/// the feature anew at the next dispatch, and gets a try of its own if the last was refused.
pub fn ask_preset(preset: Option<u32>) {
    if ASKED_PRESET.swap(preset.unwrap_or(0), Relaxed) != preset.unwrap_or(0) {
        FAILED_IN_A_ROW.store(0, Relaxed);
        GIVEN_UP.store(false, Relaxed);
    }
}

/// Whether the menu shows Ray Reconstruction's row: while DLSS upscales. Where the card or the
/// library has none the row stays, with its status saying so.
pub fn choosable() -> bool {
    !crate::dlss::rr_available() || crate::dlss::in_use()
}

/// Whether the menu has a use for the model's row: Ray Reconstruction is asked for and there.
pub fn model_choosable() -> bool {
    crate::dlss::in_use() && asked() && crate::dlss::rr_available()
}

fn choose_preset(named: Option<u32>, asked: u32, dlssd_major: u16) -> u32 {
    named.or((asked != 0).then_some(asked)).unwrap_or_else(|| default_rr_preset(dlssd_major))
}

/// Ray Reconstruction render preset: `REVIVE_RR_PRESET`'s, else the settings' (`rr_model`),
/// else `Preset D = 4` when `nvngx_dlssd.dll` is v310+ and `Preset F = 6` on older / unprobed
/// pre-310 binaries.
pub(crate) fn preset() -> u32 {
    static NAMED: OnceLock<Option<u32>> = OnceLock::new();
    let major = crate::dlss::dlssd_major();
    let named = *NAMED.get_or_init(|| {
        let raw = std::env::var("REVIVE_RR_PRESET").ok();
        if names_no_preset(raw.as_deref()) {
            return None;
        }
        match parse_rr_preset(raw.as_deref(), major) {
            Ok(p) => Some(p),
            Err(bad) => {
                let fallback = default_rr_preset(major);
                tracing::warn!(
                    preset = bad,
                    dlssd_major = major,
                    fallback,
                    "Ray Reconstruction: REVIVE_RR_PRESET={bad:?} is not a valid RR preset (default/0, A..F/1..6, auto, transformer, cnn; presets G..O are SR-only); using preset {fallback}"
                );
                None
            }
        }
    });
    choose_preset(named, ASKED_PRESET.load(Relaxed), major)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Roughness {
    Packed,
    Slot(usize),
    Gloss(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Normals {
    Plain,
    Oct24,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Specular {
    Albedo,
    F0,
    F0Squared,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Map {
    pub pass: Vec<u32>,
    pub albedo: usize,
    pub specular: usize,
    pub specular_kind: Specular,
    pub normals: usize,
    pub normals_kind: Normals,
    pub roughness: Roughness,
    pub specular_motion: Option<usize>,
}

fn slot_and_suffix(key: &str, value: &str) -> Result<(usize, String), String> {
    let digits = value.chars().take_while(char::is_ascii_digit).count();
    let slot = value[..digits].parse::<usize>().map_err(|_| format!("{key}: `{value}` is not a slot number"))?;
    Ok((slot, value[digits..].trim().to_ascii_lowercase()))
}

impl Map {
    pub(crate) fn parse(spec: &str) -> Result<Map, String> {
        let mut pass = None;
        let (mut albedo, mut specular, mut normals, mut roughness, mut specular_motion) = (None, None, None, None, None);
        for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (key, value) = part.split_once(':').ok_or_else(|| format!("`{part}` is not key:value"))?;
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
            let plain = |v: &str| match slot_and_suffix(&key, v)? {
                (n, s) if s.is_empty() => Ok(n),
                (_, s) => Err(format!("{key}: `{s}` after the slot means nothing here")),
            };
            match key.as_str() {
                "pass" => {
                    let formats = value
                        .split('/')
                        .map(|f| match f.trim() {
                            "_" => Ok(0),
                            f => f.parse::<u32>().map_err(|_| format!("pass: `{f}` is not a format number")),
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    pass = Some(formats);
                }
                "albedo" => albedo = Some(plain(value)?),
                "specular" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    let kind = match s.as_str() {
                        "" => Specular::Albedo,
                        "f0" => Specular::F0,
                        "f0sq" => Specular::F0Squared,
                        _ => return Err(format!("specular: `{s}` is not f0 or f0sq")),
                    };
                    specular = Some((n, kind));
                }
                "normals" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    let kind = match s.as_str() {
                        "" => Normals::Plain,
                        "oct24" => Normals::Oct24,
                        _ => return Err(format!("normals: `{s}` is not oct24")),
                    };
                    normals = Some((n, kind));
                }
                "roughness" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    if !matches!(s.as_str(), "" | "a" | "gloss") {
                        return Err(format!("roughness: `{s}` is not a or gloss"));
                    }
                    roughness = Some((n, s));
                }
                "specmv" => specular_motion = Some(plain(value)?),
                _ => return Err(format!("unknown key `{key}`")),
            }
        }
        let missing = |name: &str| format!("no {name}");
        let pass = pass.ok_or_else(|| missing("pass"))?;
        let albedo = albedo.ok_or_else(|| missing("albedo"))?;
        let (specular, specular_kind) = specular.ok_or_else(|| missing("specular"))?;
        let (normals, normals_kind) = normals.ok_or_else(|| missing("normals"))?;
        let (rough_slot, how) = roughness.ok_or_else(|| missing("roughness"))?;
        let red_free = normals_kind == Normals::Oct24;
        let roughness = match (how.as_str(), rough_slot == normals) {
            ("a", true) if red_free => return Err(format!("roughness:{rough_slot}a conflicts with oct24 normals")),
            ("a", true) => Roughness::Packed,
            ("a", false) => return Err(format!("roughness:{rough_slot}a must match normals slot ({normals})")),
            (_, true) if !red_free => return Err(format!("roughness:{rough_slot} collides with plain normals")),
            ("gloss", _) => Roughness::Gloss(rough_slot),
            _ => Roughness::Slot(rough_slot),
        };
        let map = Map { pass, albedo, specular, specular_kind, normals, normals_kind, roughness, specular_motion };
        for (name, slot) in map.slots() {
            match map.pass.get(slot) {
                None => return Err(format!("{name}:{slot}: slot past pass length {}", map.pass.len())),
                Some(0) => return Err(format!("{name}:{slot}: null slot")),
                Some(_) => {}
            }
        }
        Ok(map)
    }

    fn slots(&self) -> impl Iterator<Item = (&'static str, usize)> {
        let roughness = match self.roughness {
            Roughness::Packed => None,
            Roughness::Slot(s) | Roughness::Gloss(s) => Some(("roughness", s)),
        };
        [("albedo", self.albedo), ("specular", self.specular), ("normals", self.normals)]
            .into_iter()
            .chain(roughness)
            .chain(self.specular_motion.map(|s| ("specmv", s)))
    }

    fn roughness_slot(&self) -> usize {
        match self.roughness {
            Roughness::Packed => self.normals,
            Roughness::Slot(s) | Roughness::Gloss(s) => s,
        }
    }

    pub(crate) fn converts(&self) -> bool {
        self.normals_kind != Normals::Plain
            || self.specular_kind != Specular::Albedo
            || matches!(self.roughness, Roughness::Gloss(_))
            || self.roughness_slot() == self.normals && self.roughness != Roughness::Packed
            || self.pass.get(self.albedo).is_some_and(|&f| srgb(f))
    }

    fn plain_normals_refused(&self, format: u32) -> Option<String> {
        (self.normals_kind == Normals::Plain && !matches!(format, 2 | 6 | 10))
            .then(|| format!("format {format} is not RGB16F, RGBA16F or RGBA32F"))
    }
}

fn map() -> Option<Result<&'static Map, &'static str>> {
    static MAP: OnceLock<Option<Result<Map, String>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let raw = std::env::var("REVIVE_RR_GBUFFER").ok();
        let spec = raw.as_deref().unwrap_or(BUILT_IN).trim();
        if spec.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(Map::parse(spec))
        }
    })
    .as_ref()
    .map(|r| r.as_ref().map_err(String::as_str))
}

fn srgb(format: u32) -> bool {
    matches!(format, 29 | 72 | 75 | 78 | 91 | 93 | 99)
}

pub(crate) fn typeless(format: u32) -> bool {
    matches!(format, 1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 83 | 90 | 92 | 94 | 97)
}

/// The camera NGX is told of (`WorldToViewMatrix`) and the convert pass reads
/// N·V by: row vectors with the matrix to their right, translation in the
/// fourth row, the camera looking down its negative third axis, as
/// `crate::dlss`'s `ViewToClipMatrix` (and the DLSS-RR guide: "row major
/// order, left multiplication").
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub world_to_view: [[f32; 4]; 4],
    /// Rows right, up and back of the camera in the world, then its position.
    pub view_to_world: [[f32; 4]; 4],
    pub position: [f32; 3],
    /// The projection's `[0][0]` and `[1][1]`: 1 / (tan(fov / 2) * aspect)
    /// and 1 / tan(fov / 2), the render target's aspect.
    pub scale: [f32; 2],
    pub aspect: f32,
    /// Vertical field of view in radians.
    pub fov: f32,
    pub planes: Option<[f32; 2]>,
}

/// Snapshot of the latest validated camera view for cross-denoiser consumers.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct CameraView {
    pub world_to_view: [[f32; 4]; 4],
    pub cam_pos: [f32; 3],
    pub aspect: Option<f32>,
    pub fov: Option<f32>,
    pub planes: Option<[f32; 2]>,
}

/// Extracts world-space `cam_pos` from a rigid-body row-vector `world_to_view` matrix
/// (`p_view = [p_world, 1] * world_to_view`): at `p_world = cam_pos`, `cam_pos * R + t = 0`,
/// so `cam_pos = -t * R^T` (`cam_pos[i] = -(t . row_i(R))`).
pub(crate) fn cam_pos_from_world_to_view(m: &[[f32; 4]; 4]) -> [f32; 3] {
    let t = [f64::from(m[3][0]), f64::from(m[3][1]), f64::from(m[3][2])];
    std::array::from_fn(|i| {
        (-(t[0] * f64::from(m[i][0]) + t[1] * f64::from(m[i][1]) + t[2] * f64::from(m[i][2]))) as f32
    })
}

fn mat4_mul_f64(a: &[[f32; 4]; 4], b: &[[f32; 4]; 4]) -> [[f64; 4]; 4] {
    let mut out = [[0.0_f64; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = (0..4).map(|k| f64::from(a[i][k]) * f64::from(b[k][j])).sum();
        }
    }
    out
}

fn mat4_to_f32(m: &[[f64; 4]; 4]) -> Option<[[f32; 4]; 4]> {
    let out = m.map(|row| row.map(|v| v as f32));
    out.iter().flatten().all(|v| v.is_finite()).then_some(out)
}

fn mat4_inv_f64(m: &[[f64; 4]; 4]) -> Option<[[f32; 4]; 4]> {
    if !m.iter().flatten().all(|v| v.is_finite()) {
        return None;
    }
    let mut aug = [[0.0_f64; 8]; 4];
    for i in 0..4 {
        aug[i][..4].copy_from_slice(&m[i]);
        aug[i][4 + i] = 1.0;
    }
    for col in 0..4 {
        let (pivot_row, pivot_abs) = (col..4)
            .map(|r| (r, aug[r][col].abs()))
            .max_by(|a, b| a.1.total_cmp(&b.1))?;
        if !(pivot_abs > 1e-12) {
            return None;
        }
        if pivot_row != col {
            aug.swap(col, pivot_row);
        }
        let inv_pivot = 1.0 / aug[col][col];
        for c in col..8 {
            aug[col][c] *= inv_pivot;
        }
        for r in 0..4 {
            if r == col {
                continue;
            }
            let factor = aug[r][col];
            if factor != 0.0 {
                for c in col..8 {
                    aug[r][c] -= factor * aug[col][c];
                }
            }
        }
    }
    let mut inv = [[0.0_f64; 4]; 4];
    for i in 0..4 {
        inv[i].copy_from_slice(&aug[i][4..8]);
    }
    mat4_to_f32(&inv)
}

impl View {
    /// The title's camera for the frame (its viewport record, as frame
    /// generation reads it: `crate::dlssfg::Camera`'s rows right, up, back
    /// and position in the world), if it is one: finite, its axes of length
    /// one and at right angles, its field of view plausible and its aspect
    /// the render target's within a hundredth.
    pub(crate) fn of_camera(camera: &crate::dlssfg::Camera, render: [u32; 2]) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [m[i][0], m[i][1], m[i][2]];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        if ![right, up, back, at].iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f32; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f32; 3], b: [f32; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        let fov = camera.fov_degrees.to_radians();
        if !(fov > 0.01 && fov < 3.1) || render[0] == 0 || render[1] == 0 {
            return None;
        }
        if !camera_aspect_fits(camera.aspect, render) {
            return None;
        }
        let near = camera.near.min(camera.far);
        let far = camera.near.max(camera.far);
        let planes = (near.is_finite() && far.is_finite() && near > 0.0 && far > near).then_some([camera.near, camera.far]);
        let sy = 1.0 / (fov * 0.5).tan();
        let world_to_view = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        let view_to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        Some(View {
            world_to_view,
            view_to_world,
            position: at,
            scale: [sy / camera.aspect, sy],
            aspect: camera.aspect,
            fov,
            planes,
        })
    }
}

fn camera_aspect_fits(camera_aspect: f32, render: [u32; 2]) -> bool {
    let (w, h) = (render[0] as f32, render[1] as f32);
    let aspect = w / h;
    let grid = 16.0f32;
    let min_aspect = ((w - grid).max(1.0) / (h + grid)).min(0.99 * aspect);
    let max_aspect = ((w + grid) / (h - grid).max(1.0)).max(1.01 * aspect);
    (0.1..=10.0).contains(&camera_aspect) && (min_aspect..=max_aspect).contains(&camera_aspect)
}

/// Latest validated camera view for `render` (`[width, height]`), refreshing from
/// `crate::dlssfg::title_camera` when called on the upscaler dispatch thread.
#[allow(dead_code)]
pub(crate) fn latest_camera_view(render: [u32; 2]) -> Option<CameraView> {
    if render[0] == 0 || render[1] == 0 {
        return None;
    }
    let v = view(render)?;
    Some(CameraView {
        world_to_view: v.world_to_view,
        cam_pos: cam_pos_from_world_to_view(&v.world_to_view),
        aspect: Some(v.aspect),
        fov: Some(v.fov),
        planes: v.planes,
    })
}

/// Notes the camera of the frame whose upscaler dispatch is recorded on this
/// thread ([`View::of_camera`] of `crate::dlssfg::title_camera`), for
/// [`gather`]: without it NGX gets no `WorldToViewMatrix` and the specular
/// guide a constant N·V. Read here, where frame generation reads it, since the
/// title picks the record by the drawing thread's flags.
pub(crate) fn note_view(render: [u32; 2]) {
    let _ = capture_view(render);
}

fn capture_view(render: [u32; 2]) -> Option<View> {
    if camera_off() {
        return None;
    }
    let camera = crate::dlssfg::title_camera()?;
    let Some(view) = View::of_camera(&camera, render) else {
        static REFUSED: AtomicBool = AtomicBool::new(false);
        if !REFUSED.swap(true, Relaxed) {
            tracing::info!(
                fov = camera.fov_degrees,
                aspect = camera.aspect,
                render = format_args!("{}x{}", render[0], render[1]),
                "Ray Reconstruction: the title's camera is not one of this render size; no camera matrix this frame (said once)"
            );
        }
        return None;
    };
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::info!(forward = ?view.view_to_world[2], position = ?view.position, "Ray Reconstruction: captured camera view");
    }
    let mut cached = VIEW.lock().unwrap_or_else(|e| e.into_inner());
    *cached = Some((view, GuideStamp::now()));
    Some(view)
}

/// Where the title keeps its reflections' specular hit distance: all six
/// `CS_RaytraceVBuffer_*` reflection trace variants store each traced ray's
/// committed distance from the surface it left, or -1 where it hit nothing, in
/// the texture of the view at byte `offset` (`+0x240` = 576 for binned `[32,1,1]`
/// variants, `+0x220` = 544 for unbinned `[8,4,1]` variants) of the table its
/// user-data dword `user` names (dword 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HitTrace {
    pub hash: &'static str,
    pub user: u32,
    pub offset: u64,
}

const HIT_TRACES: [HitTrace; 6] = [
    // Binned `[32, 1, 1]` reflection trace variants (`dw=144`, `+0x240`).
    HitTrace { hash: "41d9434155880e8a", user: 5, offset: 576 },
    HitTrace { hash: "6d7fe7745ab9c6d8", user: 5, offset: 576 },
    HitTrace { hash: "08e50a381bf0a55d", user: 5, offset: 576 },
    HitTrace { hash: "8e5d070d8d4793ea", user: 5, offset: 576 },
    // Unbinned `[8, 4, 1]` reflection trace variants (`dw=136`, `+0x220`).
    HitTrace { hash: "0fa0a1fcb90a8d21", user: 5, offset: 544 },
    HitTrace { hash: "381ef16494cc782d", user: 5, offset: 544 },
];

/// Whether a dispatch is looked at for [`note_hit_distance`]: Ray
/// Reconstruction ready and its hit-distance guide on. Two loads where it is off.
pub(crate) fn wants_hit() -> bool {
    ready() && !hit_off()
}

/// The [`HitTrace`] of the program `hash`, if it is one of the six reflection trace variants.
pub(crate) fn hit_trace(hash: &str) -> Option<HitTrace> {
    HIT_TRACES.into_iter().find(|t| t.hash.eq_ignore_ascii_case(hash))
}

/// Notes the title texture `resource` the reflections' trace stores its hit
/// distances in ([`HitTrace`]), at its dispatch; 0: the view there names none.
pub(crate) fn note_hit_distance(resource: usize) {
    let this = resource as This;
    let tex = (resource != 0 && crate::resource::is_resource(this)).then(|| crate::resource::host_copy_made(this)).flatten();
    let Some(tex) = tex else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                resource = format_args!("{resource:#x}"),
                "Ray Reconstruction: the reflections' trace names no hit-distance texture with a host copy; none this frame (said once)"
            );
        }
        return;
    };
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        // SAFETY: a live D3D12 texture the `HostTexture` owns.
        let desc = unsafe { tex.texture.GetDesc() };
        tracing::info!(
            size = format_args!("{}x{}", desc.Width, desc.Height),
            format = desc.Format.0,
            "Ray Reconstruction: captured the reflections' specular hit distance"
        );
    }
    *HIT.lock().unwrap_or_else(|e| e.into_inner()) = Some((tex, GuideStamp::now()));
}

/// Hit-distance formats the convert pass reads (`convert::hit_srv_format`):
/// R32 and R16, float or typeless.
fn hit_format_taken(format: u32) -> bool {
    matches!(format, 39 | 41 | 53 | 54)
}

/// Whether a specular hit distance ([`note_hit_distance`]) and a camera view
/// ([`note_view`]) are held now, for `REVIVE_NATIVE_DENOISER`'s report.
pub(crate) fn captured() -> (bool, bool) {
    (
        HIT.lock().unwrap_or_else(|e| e.into_inner()).is_some(),
        VIEW.lock().unwrap_or_else(|e| e.into_inner()).is_some(),
    )
}

/// For `REVIVE_NATIVE_DENOISER`'s report: the G-buffer map in force and,
/// per colour slot, the guides read from it and the target bound there when
/// the pass was last seen (at `render`, else the newest size seen).
pub(crate) fn guide_facts(render: [u32; 2]) -> Result<crate::native_denoiser::plan::GBufferFacts, String> {
    use crate::native_denoiser::plan::{GBufferFacts, SlotFact};
    let map = match map() {
        None => return Err("REVIVE_RR_GBUFFER=none: no G-buffer pass is tracked".to_owned()),
        Some(Err(why)) => return Err(format!("REVIVE_RR_GBUFFER invalid: {why}")),
        Some(Ok(map)) => map,
    };
    let pass_key = gbuffer::pass_key(&map.pass);
    let Some(bound) = gbuffer::latest_for(render).or_else(gbuffer::latest) else {
        return Err(format!("{pass_key} not seen yet (REVIVE_RR_PROBE=<frames> dumps every pass's bindings)"));
    };
    let roles: Vec<(&'static str, usize)> = map.slots().collect();
    let slots = map
        .pass
        .iter()
        .enumerate()
        .map(|(slot, &view_format)| {
            let texture = bound.textures.get(slot).and_then(Option::as_ref).map(|t| {
                // SAFETY: a live D3D12 resource the `HostTexture` owns.
                let desc = unsafe { t.texture.GetDesc() };
                (desc.Width, desc.Height, desc.Format.0 as u32)
            });
            SlotFact {
                slot,
                roles: roles.iter().filter(|(_, s)| *s == slot).map(|(role, _)| *role).collect(),
                view_format,
                texture,
            }
        })
        .collect();
    Ok(GBufferFacts {
        pass_key,
        size: bound.size,
        frame: bound.stamp.present,
        now: crate::queue::presented() + 1,
        slots,
    })
}

fn turned_off(cell: &OnceLock<bool>, var: &str) -> bool {
    *cell.get_or_init(|| env_flag(var) == Some(false))
}

fn camera_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    turned_off(&OFF, "REVIVE_RR_CAMERA")
}

fn translation_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    turned_off(&OFF, "REVIVE_RR_TRANSLATION")
}

fn hit_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    turned_off(&OFF, "REVIVE_RR_HIT")
}

fn view(render: [u32; 2]) -> Option<View> {
    if camera_off() {
        return None;
    }
    // Consume this worker's validated viewport directly. Another worker can
    // publish a different camera between capture and a second cache lookup.
    let mut v = capture_view(render).or_else(|| {
        let (v, frame) = (*VIEW.lock().unwrap_or_else(|e| e.into_inner()))?;
        (frame.fresh_at(GuideStamp::now(), fresh_frames()) && camera_aspect_fits(v.aspect, render))
            .then_some(v)
    })?;
    if translation_off() {
        v.world_to_view[3] = [0.0, 0.0, 0.0, 1.0];
    }
    Some(v)
}

fn has_evaluated() -> bool {
    LAST_TAKEN.load(Relaxed) != 0
}

pub(crate) fn switching(by_rr: bool) -> bool {
    let want = if by_rr { 2 } else { 1 };
    let last = LAST_TAKEN.load(Relaxed);
    last != 0 && last != want
}

pub(crate) fn took(by_rr: bool) {
    let want = if by_rr { 2 } else { 1 };
    let before = LAST_TAKEN.swap(want, Relaxed);
    if before != 0 && before != want {
        let switches = SWITCHES.fetch_add(1, Relaxed) + 1;
        if switches <= 10 || switches.is_multiple_of(100) {
            tracing::info!(switches, to = if by_rr { "Ray Reconstruction" } else { "DLSS SR" }, "DLSS: switched denoiser");
        }
    }
}

pub(crate) fn eval_succeeded() {
    FAILED_IN_A_ROW.store(0, Relaxed);
    USED.fetch_add(1, Relaxed);
}

pub(crate) fn creation_failed() {
    let _ = fallback("NGX could not create the Ray Reconstruction feature");
}

pub(crate) fn reset_guides(keep_frame: Option<u64>) {
    let cut = keep_frame.map(|present| GuideStamp {
        origin: crate::frame::current(),
        present,
    });
    gbuffer::reset(cut);
    let _ = HIT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take_if(|(_, stamp)| !stamp.keep(cut));
    let _ = VIEW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take_if(|(_, stamp)| !stamp.keep(cut));
    *PREV_WORLD_TO_CLIP.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub(crate) fn release_guides() {
    reset_guides(None);
    convert::release_targets();
}

pub(crate) fn eval_failed(code: u32) {
    let _ = fallback(&format!("NGX EvaluateFeature refused Ray Reconstruction ({code:#x})"));
    if FAILED_IN_A_ROW.fetch_add(1, Relaxed) + 1 >= GIVE_UP_AFTER && !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!("Ray Reconstruction: {GIVE_UP_AFTER} consecutive NGX refusals; falling back to DLSS SR for this run");
    }
}

pub(crate) struct Guides {
    pub albedo: ID3D12Resource,
    pub specular: ID3D12Resource,
    pub normals: ID3D12Resource,
    pub roughness: Option<ID3D12Resource>,
    pub hit: Option<ID3D12Resource>,
    pub reactive: Option<ID3D12Resource>,
    pub specular_mv: Option<ID3D12Resource>,
    pub packed: bool,
    pub converted: bool,
    pub view: Option<View>,
    _held: Vec<Arc<HostTexture>>,
}

fn fallback(why: &str) -> Option<Guides> {
    FELL_BACK.fetch_add(1, Relaxed);
    static LAST: Mutex<String> = Mutex::new(String::new());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last != why {
        tracing::warn!(
            used = USED.load(Relaxed),
            fell_back = FELL_BACK.load(Relaxed),
            "Ray Reconstruction: {why}; DLSS SR upscales this frame"
        );
        why.clone_into(&mut last);
    }
    None
}

fn prepared_host_texture(
    list: &HostList,
    host_tex: &Arc<HostTexture>,
    name: &str,
    held: &mut Vec<Arc<HostTexture>>,
    least: [u32; 2],
) -> Result<ID3D12Resource, String> {
    // SAFETY: live D3D12 resource owned by `host_tex`.
    let desc = unsafe { host_tex.texture.GetDesc() };
    if desc.Width < u64::from(least[0]) || desc.Height < least[1] {
        return Err(format!("{name} is {}x{}, smaller than render {}x{}", desc.Width, desc.Height, least[0], least[1]));
    }
    list.keep(&host_tex.texture);
    held.push(host_tex.clone());
    Ok(host_tex.texture.clone())
}

#[inline]
fn hit_layout_usable(layout: u32, sourced: bool) -> bool {
    layout != crate::barriers::LAYOUT_UNDEFINED
        && (sourced || crate::barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_guides(
    list: &HostList,
    render: [u32; 2],
    flags: u32,
    color: Option<&ID3D12Resource>,
    depth: &ID3D12Resource,
    depth_layout: Option<u32>,
    mv: &ID3D12Resource,
    mv_layout: Option<u32>,
    jitter: [f32; 2],
    mv_scale: [f32; 2],
    depth_inverted: bool,
    reset: bool,
    planes: [f32; 2],
    fov: f32,
) -> Option<Guides> {
    if !ready() {
        return None;
    }
    let map = match map() {
        None => return fallback("REVIVE_RR_GBUFFER=none disables G-buffer detection"),
        Some(Err(why)) => return fallback(&format!("REVIVE_RR_GBUFFER invalid: {why}")),
        Some(Ok(map)) => map,
    };
    if flags & FFX_HDR == 0 {
        return fallback("colour input is not HDR");
    }
    let bound = if let Some(bound) = gbuffer::latest_for(render) {
        bound
    } else if let Some(other) = gbuffer::latest() {
        return fallback(&format!(
            "G-buffer size {}x{} != render {}x{}",
            other.size[0], other.size[1], render[0], render[1]
        ));
    } else {
        return fallback(&format!("G-buffer {} not yet seen", gbuffer::pass_key(&map.pass)));
    };
    let limit = fresh_frames();
    if !bound.fresh(limit) {
        return fallback(&format!("G-buffer {} not bound in the last {limit} frames", gbuffer::pass_key(&map.pass)));
    }
    let mut held = Vec::new();
    // The title's hit distance, and the layout it is in at this point of the
    // list: accepted either when transitioned in this list (`sourced`) or when
    // an earlier worker list already left it holding `ACCESS_SHADER_RESOURCE`
    // (so `convert::hit_bracket` emits zero barriers and never guesses `LayoutBefore`).
    let mut hit = None;
    if !hit_off() && map.converts() {
        let noted = HIT.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some((res, frame)) = noted
            && frame.fresh_at(GuideStamp::now(), limit)
            && res.shape() == [1, 1, 1]
            // SAFETY: a live D3D12 texture the `HostTexture` owns.
            && hit_format_taken(unsafe { res.texture.GetDesc() }.Format.0 as u32)
        {
            list.flush_pending_barriers();
            match list.layout_of_now_sourced(&res, 0) {
                Some((layout, sourced)) if hit_layout_usable(layout, sourced) => {
                    if let Ok(tex) = prepared_host_texture(list, &res, "specular hit distance", &mut held, [1, 1]) {
                        hit = Some((tex, layout));
                    }
                }
                Some((layout, false)) if !crate::barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE) => {
                    static CROSS_LIST_HIT_LOGGED: AtomicBool = AtomicBool::new(false);
                    if !CROSS_LIST_HIT_LOGGED.swap(true, Relaxed) {
                        tracing::info!(
                            layout,
                            "Ray Reconstruction: specular hit distance layout was not set in the upscaler list and does not hold SHADER_RESOURCE; skipping hit-distance guide"
                        );
                    }
                }
                _ => {}
            }
        }
    }
    let mut slot_tex = |slot: usize, name: &str| -> Result<ID3D12Resource, String> {
        let host_tex = bound
            .textures
            .get(slot)
            .and_then(Option::as_ref)
            .ok_or_else(|| format!("{name}: slot {slot} missing"))?;
        prepared_host_texture(list, host_tex, name, &mut held, render)
    };
    let view = view(render);
    let frustum_aspect = crate::dlss::effective_frustum_aspect(view.map(|v| v.aspect), render);
    let vtc = crate::dlss::view_to_clip(planes, fov, frustum_aspect, depth_inverted).or_else(|| {
        view.and_then(|v| v.planes.and_then(|p| crate::dlss::view_to_clip(p, v.fov, frustum_aspect, depth_inverted)))
    });
    let reprojection = view.zip(vtc).and_then(|(v, vtc)| {
        let w2c_f64 = mat4_mul_f64(&v.world_to_view, &vtc);
        let curr_world_to_clip = mat4_to_f32(&w2c_f64)?;
        let curr_clip_to_world = mat4_inv_f64(&w2c_f64)?;
        let cam_pos = cam_pos_from_world_to_view(&v.world_to_view);
        Some((curr_world_to_clip, curr_clip_to_world, cam_pos))
    });

    if map.converts() {
        let mut cache: Vec<(usize, ID3D12Resource)> = Vec::new();
        let mut get_slot = |slot: usize, name: &str| -> Result<ID3D12Resource, String> {
            if let Some((_, t)) = cache.iter().find(|(s, _)| *s == slot) {
                return Ok(t.clone());
            }
            let t = slot_tex(slot, name)?;
            cache.push((slot, t.clone()));
            Ok(t)
        };
        let albedo_in = match get_slot(map.albedo, "albedo") {
            Ok(t) => t,
            Err(why) => return fallback(&why),
        };
        let normals_in = match get_slot(map.normals, "normals") {
            Ok(t) => t,
            Err(why) => return fallback(&why),
        };
        let rough_in = match get_slot(map.roughness_slot(), "roughness") {
            Ok(t) => t,
            Err(why) => return fallback(&why),
        };
        let specular_in = match get_slot(map.specular, "specular") {
            Ok(t) => t,
            Err(why) => return fallback(&why),
        };
        let inputs = [
            convert::Input { texture: &albedo_in, view_format: map.pass[map.albedo] },
            convert::Input { texture: &normals_in, view_format: map.pass[map.normals] },
            convert::Input { texture: &rough_in, view_format: map.pass[map.roughness_slot()] },
            convert::Input { texture: &specular_in, view_format: map.pass[map.specular] },
        ];
        if let Some(why) = map.plain_normals_refused(convert::view_format(&inputs[1]).0 as u32) {
            return fallback(&format!("normals: {why}"));
        }
        let title_specular_mv = map
            .specular_motion
            .and_then(|slot| slot_tex(slot, "specular motion vectors").ok())
            .filter(|t| {
                // SAFETY: live D3D12 texture returned by `slot_tex`.
                matches!(unsafe { t.GetDesc() }.Format.0, 16 | 34)
            });
        let spec_mv_in = if title_specular_mv.is_none()
            && let (Some((curr_w2c, curr_c2w, cam_pos)), Some(d_layout), Some(m_layout)) =
                (reprojection, depth_layout, mv_layout)
        {
            let prev_w2c = match *PREV_WORLD_TO_CLIP.lock().unwrap_or_else(|e| e.into_inner()) {
                Some((prev_m, prev_size)) if !reset && prev_size == render => prev_m,
                _ => curr_w2c,
            };
            let jitter_ndc = [
                2.0 * jitter[0] / render[0].max(1) as f32,
                -2.0 * jitter[1] / render[1].max(1) as f32,
            ];
            let safe_mv_scale = [
                if mv_scale[0].is_finite() && mv_scale[0].abs() > 1e-8 { mv_scale[0] } else { 1.0 },
                if mv_scale[1].is_finite() && mv_scale[1].abs() > 1e-8 { mv_scale[1] } else { 1.0 },
            ];
            list.keep(depth);
            list.keep(mv);
            Some(convert::SpecMv {
                depth,
                depth_layout: d_layout,
                mv,
                mv_layout: m_layout,
                curr_clip_to_world: curr_c2w,
                prev_world_to_clip: prev_w2c,
                cam_pos,
                depth_inverted,
                jitter_ndc,
                mv_scale: safe_mv_scale,
            })
        } else {
            None
        };
        let hit_in = hit.as_ref().map(|(texture, layout)| convert::Hit { texture, layout: *layout });
        let made = match convert::record(list, render, convert::Kinds::of(map), &inputs, hit_in, color, view, spec_mv_in) {
            Ok(m) => m,
            Err(why) => return fallback(&why),
        };
        *PREV_WORLD_TO_CLIP.lock().unwrap_or_else(|e| e.into_inner()) =
            reprojection.map(|(curr_w2c, _, _)| (curr_w2c, render));
        let convert::Outputs { albedo, specular, normals, hit, reactive, specular_mv: synth_spec_mv } = made;
        return Some(Guides {
            albedo,
            specular,
            normals,
            roughness: None,
            hit,
            reactive,
            specular_mv: title_specular_mv.or(synth_spec_mv),
            packed: true,
            converted: true,
            view,
            _held: held,
        });
    }
    let albedo = match slot_tex(map.albedo, "albedo") {
        Ok(t) => t,
        Err(why) => return fallback(&why),
    };
    let specular = match slot_tex(map.specular, "specular") {
        Ok(t) => t,
        Err(why) => return fallback(&why),
    };
    let normals = match slot_tex(map.normals, "normals") {
        Ok(t) => t,
        Err(why) => return fallback(&why),
    };
    let roughness = match map.roughness {
        Roughness::Packed => None,
        Roughness::Slot(s) | Roughness::Gloss(s) => match slot_tex(s, "roughness") {
            Ok(t) => Some(t),
            Err(why) => return fallback(&why),
        },
    };
    let specular_mv = map.specular_motion.and_then(|s| slot_tex(s, "specular motion vectors").ok());
    *PREV_WORLD_TO_CLIP.lock().unwrap_or_else(|e| e.into_inner()) =
        reprojection.map(|(curr_w2c, _, _)| (curr_w2c, render));
    Some(Guides {
        albedo,
        specular,
        normals,
        roughness,
        hit: None,
        reactive: None,
        specular_mv,
        packed: map.roughness == Roughness::Packed,
        converted: false,
        view,
        _held: held,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn present_crossing_during_recording_preserves_same_origin_only_on_a_cut() {
        let recorded = GuideStamp {
            origin: 120,
            present: 118,
        };
        let lighting = GuideStamp {
            origin: 120,
            present: 119,
        };
        assert!(recorded.keep(Some(lighting)));
        assert!(recorded.fresh_at(lighting, 0));
        assert!(!recorded.keep(None));
        assert!(!recorded.keep(Some(GuideStamp {
            origin: 121,
            ..recorded
        })));
        assert!(recorded.fresh_at(
            GuideStamp {
                origin: 124,
                present: 123
            },
            4
        ));
        assert!(!recorded.fresh_at(
            GuideStamp {
                origin: 125,
                present: 123
            },
            4
        ));
        assert!(!recorded.fresh_at(
            GuideStamp {
                present: 124,
                ..recorded
            },
            4
        ));
        assert!(!recorded.fresh_at(
            GuideStamp {
                origin: 0,
                present: 123
            },
            4
        ));
    }

    #[test]
    fn fade_override_can_only_shorten_the_guide_lifetime() {
        for value in ["", "invalid", "-1", "4", "30", "600"] {
            assert_eq!(guide_age_limit(value), 4);
        }
        assert_eq!(guide_age_limit(" 2 "), 2);
        assert_eq!(guide_age_limit("0"), 1);
    }

    #[test]
    fn built_in_map_matches_default_gbuffer() {
        let map = Map::parse(BUILT_IN).unwrap();
        assert_eq!(map.pass, vec![29, 28, 28, 28, 34, 28]);
        assert_eq!((map.albedo, map.specular, map.normals), (0, 2, 1));
        assert_eq!((map.normals_kind, map.specular_kind, map.roughness), (Normals::Oct24, Specular::F0Squared, Roughness::Gloss(1)));
        assert!(map.converts());
        assert_eq!(map.roughness_slot(), 1);
    }

    #[test]
    fn invalid_mapped_slots_are_rejected_including_optional_inputs() {
        for (suffix, expected) in [
            ("roughness:1", "roughness:1: null slot"),
            ("roughness:3gloss", "roughness:3: slot past pass length 3"),
            ("roughness:0a,specmv:1", "specmv:1: null slot"),
            ("roughness:0a,specmv:3", "specmv:3: slot past pass length 3"),
        ] {
            let spec = format!("pass:10/_/28,albedo:2,specular:2,normals:0,{suffix}");
            assert_eq!(Map::parse(&spec).unwrap_err(), expected);
        }
    }

    #[test]
    fn switching_triggers_reset_only_when_changing_mode() {
        LAST_TAKEN.store(0, Relaxed);
        assert!(!has_evaluated());
        assert!(!switching(true) && !switching(false));
        took(false);
        assert!(has_evaluated());
        assert!(!switching(false));
        assert!(switching(true));
        took(true);
        assert!(has_evaluated());
        assert!(!switching(true));
        assert!(switching(false));
        LAST_TAKEN.store(0, Relaxed);
    }

    #[test]
    fn the_variable_wins_over_the_settings_model_and_the_settings_over_the_default() {
        assert_eq!(choose_preset(None, 0, 310), PRESET_D);
        assert_eq!(choose_preset(None, 0, 307), PRESET_F);
        assert_eq!(choose_preset(None, PRESET_E, 310), PRESET_E);
        assert_eq!(choose_preset(Some(PRESET_F), PRESET_E, 310), PRESET_F);
        assert_eq!(choose_preset(Some(0), PRESET_E, 310), 0, "NGX's own default can be named");
        for raw in [None, Some(""), Some("  "), Some("Auto")] {
            assert!(names_no_preset(raw), "{raw:?}");
        }
        assert!(!names_no_preset(Some("E")));
    }

    #[test]
    fn rr_preset_selects_transformer_d_on_310_plus_and_f_on_pre_310() {
        for auto_word in [None, Some(""), Some("  "), Some("auto"), Some("AUTO"), Some("transformer"), Some("Transformer")] {
            assert_eq!(parse_rr_preset(auto_word, 310), Ok(PRESET_D), "310 {auto_word:?}");
            assert_eq!(parse_rr_preset(auto_word, 311), Ok(PRESET_D), "311 {auto_word:?}");
            assert_eq!(parse_rr_preset(auto_word, 307), Ok(PRESET_F), "307 {auto_word:?}");
            assert_eq!(parse_rr_preset(auto_word, 0), Ok(PRESET_F), "0 {auto_word:?}");
        }
        for major in [0, 307, 310] {
            assert_eq!(parse_rr_preset(Some("default"), major), Ok(0));
            assert_eq!(parse_rr_preset(Some("0"), major), Ok(0));
            assert_eq!(parse_rr_preset(Some("a"), major), Ok(1));
            assert_eq!(parse_rr_preset(Some("1"), major), Ok(1));
            assert_eq!(parse_rr_preset(Some("b"), major), Ok(2));
            assert_eq!(parse_rr_preset(Some("2"), major), Ok(2));
            assert_eq!(parse_rr_preset(Some("c"), major), Ok(3));
            assert_eq!(parse_rr_preset(Some("3"), major), Ok(3));
            assert_eq!(parse_rr_preset(Some("d"), major), Ok(4));
            assert_eq!(parse_rr_preset(Some("4"), major), Ok(4));
            assert_eq!(parse_rr_preset(Some(" E "), major), Ok(5));
            assert_eq!(parse_rr_preset(Some("5"), major), Ok(5));
            assert_eq!(parse_rr_preset(Some("f"), major), Ok(6));
            assert_eq!(parse_rr_preset(Some("6"), major), Ok(6));
            assert_eq!(parse_rr_preset(Some("CNN"), major), Ok(6));
            // SR-only presets G..O (7..15) and unknown tokens are rejected so caller warns once and uses auto default.
            for invalid in ["g", "j", "k", "l", "m", "n", "o", "7", "10", "11", "13", "15", "bogus"] {
                assert_eq!(parse_rr_preset(Some(invalid), major), Err(invalid));
            }
        }
    }

    #[test]
    fn gbuffer_tracking_activates_for_ffx_rr_or_reports_without_ngx() {
        // AMD / non-NGX path: `rr_ready == false`, `ffx_active == true` enables G-buffer tracking.
        assert!(gbuffer_tracking_active_with(false, || false, || true, || false));
        // Report / probe mode without NGX also enables G-buffer tracking.
        assert!(gbuffer_tracking_active_with(false, || false, || false, || true));
        // Explicit RT-off disables non-NGX tracking and short-circuits before querying FFX/mode.
        assert!(!gbuffer_tracking_active_with(
            false,
            || true,
            || panic!("must short-circuit when RT is explicitly off"),
            || panic!("must short-circuit when RT is explicitly off"),
        ));
        // DLSS RR ready enables G-buffer tracking directly and short-circuits.
        assert!(gbuffer_tracking_active_with(
            true,
            || panic!("must short-circuit when DLSS RR is ready"),
            || panic!("must short-circuit when DLSS RR is ready"),
            || panic!("must short-circuit when DLSS RR is ready"),
        ));
        // Neither DLSS RR nor FFX RR nor report mode active -> disabled.
        assert!(!gbuffer_tracking_active_with(false, || false, || false, || false));
        assert_eq!(
            gbuffer_tracking_active(),
            ready()
                || (!crate::rt::explicitly_off()
                    && (crate::native_denoiser::ffx_active() || crate::native_denoiser::mode().reports())),
        );
    }

    #[test]
    fn the_titles_reflection_denoiser_is_kept_unless_the_switch_asks() {
        if vx_core::env::var_os("REVIVE_RR_BYPASS_DENOISER").is_none() {
            assert!(!bypass_denoiser_switch());
        }
    }

    #[test]
    fn bypass_title_denoiser_requires_switch_ready_dlss_and_last_taken_rr() {
        assert!(should_bypass_title_denoiser(true, true, crate::dlss::DLSS, 2));
        // Startup before first RR eval (`0`) or 1-frame fallback to SR (`1`) keeps/restores title denoiser immediately.
        assert!(!should_bypass_title_denoiser(true, true, crate::dlss::DLSS, 0));
        assert!(!should_bypass_title_denoiser(true, true, crate::dlss::DLSS, 1));
        // Switch off, RR not ready, or non-DLSS upscaler never bypasses.
        assert!(!should_bypass_title_denoiser(false, true, crate::dlss::DLSS, 2));
        assert!(!should_bypass_title_denoiser(true, false, crate::dlss::DLSS, 2));
        assert!(!should_bypass_title_denoiser(true, true, crate::dlss::FSR, 2));
        assert!(!should_bypass_title_denoiser(true, true, crate::dlss::XESS, 2));
        assert!(!should_bypass_title_denoiser(true, true, crate::dlss::OWN, 2));

        // Verify live `took(true)` -> `took(false)` transition flips `LAST_TAKEN` 2 -> 1 immediately.
        LAST_TAKEN.store(0, Relaxed);
        assert!(!should_bypass_title_denoiser(true, true, crate::dlss::DLSS, LAST_TAKEN.load(Relaxed)));
        took(true);
        assert!(should_bypass_title_denoiser(true, true, crate::dlss::DLSS, LAST_TAKEN.load(Relaxed)));
        took(false);
        assert!(!should_bypass_title_denoiser(true, true, crate::dlss::DLSS, LAST_TAKEN.load(Relaxed)));
        assert!(!bypass_title_denoiser());
        LAST_TAKEN.store(0, Relaxed);
    }

    #[test]
    fn latest_camera_view_returns_cached_snapshot_with_extracted_cam_pos() {
        let at = [100.0_f32, -250.0, 42.5];
        let render = [2560, 1440];
        let v = View::of_camera(&camera(at, 60.0, 16.0 / 9.0), render).unwrap();
        let frame = GuideStamp::now();
        *VIEW.lock().unwrap_or_else(|e| e.into_inner()) = Some((v, frame));

        assert!(latest_camera_view([0, 1440]).is_none());
        assert!(!camera_aspect_fits(v.aspect, [1440, 1440]));
        assert!(camera_aspect_fits(v.aspect, [1712, 960]));
        if !camera_off() && !translation_off() {
            let snap = latest_camera_view(render).expect("cached camera view");
            for (a, e) in snap.cam_pos.iter().zip(at) {
                assert!((a - e).abs() < 1e-4, "got {:?} vs {at:?}", snap.cam_pos);
            }
            assert_eq!(snap.planes, Some([0.1, 5000.0]));
            assert!((snap.fov.unwrap() - 60.0_f32.to_radians()).abs() < 1e-6);
            assert!((snap.aspect.unwrap() - 16.0 / 9.0).abs() < 1e-6);
        }
        *VIEW.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    #[test]
    fn cam_pos_extraction_and_mat4_inv_f64_roundtrip_arbitrary_rigid_camera() {
        let cam_pos = [100.0_f32, -250.0, 42.5];
        // Arbitrary rotated orthonormal basis (yaw = 37 deg, pitch = -19 deg).
        let (yaw, pitch) = (37.0_f32.to_radians(), (-19.0_f32).to_radians());
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        let right = [cy, 0.0, -sy];
        let back = [sy * cp, -sp, cy * cp];
        let up = [
            back[1] * right[2] - back[2] * right[1],
            back[2] * right[0] - back[0] * right[2],
            back[0] * right[1] - back[1] * right[0],
        ];
        let cam = crate::dlssfg::Camera {
            matrix: [
                [right[0], right[1], right[2], 0.0],
                [up[0], up[1], up[2], 0.0],
                [back[0], back[1], back[2], 0.0],
                [cam_pos[0], cam_pos[1], cam_pos[2], 1.0],
            ],
            near: 0.1,
            far: 5000.0,
            fov_degrees: 65.0,
            aspect: 16.0 / 9.0,
        };
        let view = View::of_camera(&cam, [2560, 1440]).expect("valid camera");
        let origin = times([cam_pos[0], cam_pos[1], cam_pos[2], 1.0], &view.world_to_view);
        for (a, e) in origin.iter().zip([0.0_f32, 0.0, 0.0, 1.0]) {
            assert!((a - e).abs() < 1e-4, "world_to_view origin got {origin:?}");
        }
        let extracted = cam_pos_from_world_to_view(&view.world_to_view);
        for (a, e) in extracted.iter().zip(cam_pos) {
            assert!((a - e).abs() < 1e-4, "extracted {extracted:?} vs {cam_pos:?}");
        }

        // Verify 64-bit world_to_clip * clip_to_world == I and singular matrix returns None.
        let vtc = crate::dlss::view_to_clip([0.1, 5000.0], view.fov, view.aspect, true).unwrap();
        let w2c = mat4_mul_f64(&view.world_to_view, &vtc);
        let c2w = mat4_inv_f64(&w2c).expect("invertible frustum");
        let w2c_f32 = mat4_to_f32(&w2c).unwrap();
        let prod = mat4_mul_f64(&w2c_f32, &c2w);
        for i in 0..4 {
            for j in 0..4 {
                let want = if i == j { 1.0 } else { 0.0 };
                assert!((prod[i][j] - want).abs() < 1e-4, "prod[{i}][{j}] = {}", prod[i][j]);
            }
        }
        assert!(mat4_inv_f64(&[[0.0; 4]; 4]).is_none());
    }

    /// A camera turned a quarter round its up axis, at `at`: right is the
    /// world's -z, back its +x.
    fn camera(at: [f32; 3], fov_degrees: f32, aspect: f32) -> crate::dlssfg::Camera {
        crate::dlssfg::Camera {
            matrix: [
                [0.0, 0.0, -1.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [1.0, 0.0, 0.0, 0.0],
                [at[0], at[1], at[2], 1.0],
            ],
            near: 0.1,
            far: 5000.0,
            fov_degrees,
            aspect,
        }
    }

    fn times(p: [f32; 4], m: &[[f32; 4]; 4]) -> [f32; 4] {
        std::array::from_fn(|j| (0..4).map(|i| p[i] * m[i][j]).sum())
    }

    #[test]
    fn view_world_to_view_maps_camera_position_to_origin() {
        let at = [12.5f32, -34.25, 7.75];
        let view = View::of_camera(&camera(at, 60.0, 16.0 / 9.0), [2560, 1440]).expect("a camera");
        let origin = times([at[0], at[1], at[2], 1.0], &view.world_to_view);
        for (actual, expected) in origin.iter().zip([0.0f32, 0.0, 0.0, 1.0]) {
            assert!((actual - expected).abs() < 1e-5, "got {origin:?}");
        }
        // A point ahead of the camera (along -back, the world's -x) is at -z in its space,
        // one to its right at +x.
        let ahead = times([at[0] - 10.0, at[1], at[2], 1.0], &view.world_to_view);
        assert!((ahead[2] + 10.0).abs() < 1e-4 && ahead[0].abs() < 1e-4, "{ahead:?}");
        let right = times([at[0], at[1], at[2] - 3.0, 1.0], &view.world_to_view);
        assert!((right[0] - 3.0).abs() < 1e-4, "{right:?}");
        // The way back to the world.
        let back = times(ahead, &view.view_to_world);
        assert!((back[0] - (at[0] - 10.0)).abs() < 1e-3 && (back[1] - at[1]).abs() < 1e-3, "{back:?}");
        assert_eq!(view.position, at);
    }

    #[test]
    fn view_scale_is_the_projection_of_crate_dlss() {
        let view = View::of_camera(&camera([0.0; 3], 90.0, 2.0), [2000, 1000]).expect("a camera");
        // tan(45°) = 1: [0][0] = 1 / aspect, [1][1] = 1, as `dlss::view_to_clip`.
        assert!((view.scale[0] - 0.5).abs() < 1e-5 && (view.scale[1] - 1.0).abs() < 1e-5, "{:?}", view.scale);
        // Grid-rounded ultrawide render target (2560x1080 Ultra Performance -> 848x368) keeps exact camera.aspect.
        let uw_aspect = 2560.0f32 / 1080.0;
        let uw_view = View::of_camera(&camera([0.0; 3], 90.0, uw_aspect), [848, 368]).expect("ultrawide camera");
        assert!((uw_view.scale[0] - 1.0 / uw_aspect).abs() < 1e-5);
    }

    #[test]
    fn a_camera_that_is_none_or_of_another_picture_gives_no_view() {
        let render = [2560, 1440];
        assert!(View::of_camera(&camera([0.0; 3], 60.0, 16.0 / 9.0), render).is_some());
        // Another aspect (a picture-in-picture viewport, a mirror).
        assert!(View::of_camera(&camera([0.0; 3], 60.0, 4.0 / 3.0), render).is_none());
        assert!(View::of_camera(&camera([0.0; 3], 60.0, f32::NAN), render).is_none());
        assert!(View::of_camera(&camera([0.0; 3], f32::NAN, 16.0 / 9.0), render).is_none());
        assert!(View::of_camera(&camera([0.0; 3], 0.0, 16.0 / 9.0), render).is_none());
        assert!(View::of_camera(&camera([0.0; 3], 60.0, 16.0 / 9.0), [0, 1440]).is_none());
        let mut scaled = camera([0.0; 3], 60.0, 16.0 / 9.0);
        scaled.matrix[0] = [0.0, 0.0, -2.0, 0.0];
        assert!(View::of_camera(&scaled, render).is_none(), "an axis of length two");
        let mut skew = camera([0.0; 3], 60.0, 16.0 / 9.0);
        skew.matrix[1] = [0.0, 0.8, -0.6, 0.0];
        assert!(View::of_camera(&skew, render).is_none(), "axes not at right angles");
        let mut lost = camera([0.0; 3], 60.0, 16.0 / 9.0);
        lost.matrix[3][1] = f32::NAN;
        assert!(View::of_camera(&lost, render).is_none(), "a position not finite");
    }

    #[test]
    fn all_six_reflection_trace_variants_and_cross_list_srv_layouts_are_accepted() {
        for binned in ["41d9434155880e8a", "6d7fe7745ab9c6d8", "08e50a381bf0a55d", "8e5d070d8d4793ea"] {
            let trace = hit_trace(binned).unwrap_or_else(|| panic!("missing binned trace {binned}"));
            assert_eq!((trace.user, trace.offset), (5, 576), "{binned}");
            assert_eq!(trace.offset % 32, 0);
        }
        for unbinned in ["0fa0a1fcb90a8d21", "381ef16494cc782d"] {
            let trace = hit_trace(unbinned).unwrap_or_else(|| panic!("missing unbinned trace {unbinned}"));
            assert_eq!((trace.user, trace.offset), (5, 544), "{unbinned}");
            assert_eq!(trace.offset % 32, 0);
        }
        assert!(hit_trace("41d9434155880e8b").is_none());

        // Cross-list (`sourced == false`) is accepted whenever the layout already holds SHADER_RESOURCE,
        // and rejected for UAV / UNDEFINED so `LayoutBefore` is never guessed across sibling lists.
        assert!(hit_layout_usable(crate::barriers::LAYOUT_SHADER_RESOURCE, false));
        assert!(hit_layout_usable(crate::barriers::LAYOUT_COMMON, false));
        assert!(hit_layout_usable(crate::barriers::LAYOUT_UNORDERED_ACCESS, true));
        assert!(!hit_layout_usable(crate::barriers::LAYOUT_UNORDERED_ACCESS, false));
        assert!(!hit_layout_usable(crate::barriers::LAYOUT_UNDEFINED, true));
        assert!(!hit_layout_usable(crate::barriers::LAYOUT_UNDEFINED, false));
    }

    #[test]
    fn hit_distance_formats_are_the_r32_and_r16_scalars_the_convert_pass_reads() {
        // R32_TYPELESS, R32_FLOAT, R16_TYPELESS, R16_FLOAT.
        for format in [39, 41, 53, 54] {
            assert!(hit_format_taken(format), "{format}");
        }
        // RGBA32F, RGBA16F, RG32F, RGBA8, RG16F, D32, R16_UNORM, R16_UINT.
        for format in [2, 10, 16, 28, 34, 40, 56, 57] {
            assert!(!hit_format_taken(format), "{format}");
        }
    }
}
