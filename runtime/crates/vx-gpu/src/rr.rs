//! DLSS Ray Reconstruction (`NVSDK_NGX_Feature_SuperSamplingDenoising = 13`) in place of
//! DLSS Super Resolution when `VICTORYX_RR=1` or runtime settings enable it.
//!
//! Converts the title's G-buffer targets into linear diffuse albedo (`RGBA16F`),
//! integrated specular albedo (`RGBA16F`, `EnvBRDFApprox2`), and world-space normals + linear
//! roughness (`RGBA16F`, decoded from 24-bit octahedral normals and `1 - gloss`). Falls back to
//! DLSS Super Resolution transparently on any frame whose G-buffer or HDR input is absent.
//!
//! Ported from `skuza-oss/vodka` (GPL-3.0-or-later).

mod convert;
pub(crate) mod gbuffer;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::*};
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
    *LIMIT.get_or_init(|| guide_age_limit(&std::env::var("VICTORYX_RR_FRESH_FRAMES").unwrap_or_default()))
}

/// Override from settings: 0 = unset (use env), 1 = off, 2 = on.
static ASKED_OVERRIDE: AtomicU8 = AtomicU8::new(0);
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static FAILED_IN_A_ROW: AtomicU64 = AtomicU64::new(0);
static USED: AtomicU64 = AtomicU64::new(0);
static FELL_BACK: AtomicU64 = AtomicU64::new(0);
static LAST_TAKEN: AtomicU8 = AtomicU8::new(0);
static SWITCHES: AtomicU64 = AtomicU64::new(0);
static HIT: Mutex<Option<(Arc<HostTexture>, u64)>> = Mutex::new(None);
static VIEW: Mutex<Option<(View, u64)>> = Mutex::new(None);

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
            // `VICTORYX_RR` first; `VICTORYX_NATIVE_DENOISER=dlss-rr` only where it names nothing.
            *ENV.get_or_init(|| env_flag("VICTORYX_RR").or_else(crate::native_denoiser::rr_request).unwrap_or(false))
        }
    }
}

pub(crate) fn ready() -> bool {
    // Shared by G-buffer tracking and gather(). Returning false here goes
    // directly to SR without recording a failed RR attempt or changing settings.
    asked() && crate::dlss::rr_available() && !GIVEN_UP.load(Relaxed) && !crate::rt::explicitly_off()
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

/// Ray Reconstruction render preset (`VICTORYX_RR_PRESET`, default `F = 6`).
pub(crate) fn preset() -> u32 {
    static PRESET: OnceLock<u32> = OnceLock::new();
    *PRESET.get_or_init(|| {
        let raw = std::env::var("VICTORYX_RR_PRESET").unwrap_or_default();
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" => 0,
            "a" => 1,
            "b" => 2,
            "c" => 3,
            "d" => 4,
            "e" => 5,
            "f" => 6,
            "g" => 7,
            "j" => 10,
            "k" => 11,
            "l" => 12,
            "m" => 13,
            _ => 6,
        }
    })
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
        let raw = std::env::var("VICTORYX_RR_GBUFFER").ok();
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
        let (w, h) = (render[0] as f32, render[1] as f32);
        let aspect = w / h;
        let grid = 16.0f32;
        let min_aspect = ((w - grid).max(1.0) / (h + grid)).min(0.99 * aspect);
        let max_aspect = ((w + grid) / (h - grid).max(1.0)).max(1.01 * aspect);
        if !camera.aspect.is_finite()
            || !(0.1..=10.0).contains(&camera.aspect)
            || !(min_aspect..=max_aspect).contains(&camera.aspect)
        {
            return None;
        }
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
        Some(View { world_to_view, view_to_world, position: at, scale: [sy / camera.aspect, sy] })
    }
}

/// Notes the camera of the frame whose upscaler dispatch is recorded on this
/// thread ([`View::of_camera`] of `crate::dlssfg::title_camera`), for
/// [`gather`]: without it NGX gets no `WorldToViewMatrix` and the specular
/// guide a constant N·V. Read here, where frame generation reads it, since the
/// title picks the record by the drawing thread's flags.
pub(crate) fn note_view(render: [u32; 2]) {
    if camera_off() {
        return;
    }
    let Some(camera) = crate::dlssfg::title_camera() else {
        return;
    };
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
        return;
    };
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::info!(forward = ?view.view_to_world[2], position = ?view.position, "Ray Reconstruction: captured camera view");
    }
    *VIEW.lock().unwrap_or_else(|e| e.into_inner()) = Some((view, crate::queue::presented() + 1));
}

/// Where the title keeps its reflections' specular hit distance: the
/// reflections' trace (`shaders/replace/41d9434155880e8a.compute.hlsl`,
/// `RaytraceVBuffer_RayBinning_ShaderBinning_Mixed`) stores each traced ray's
/// committed distance from the surface it left, or -1 where it hit nothing
/// (`h_RWTexture2D_float4_169_576`), in the texture of the view at byte
/// `offset` of the table its user-data dword `user` names (`_169`, dword 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HitTrace {
    pub hash: &'static str,
    pub user: u32,
    pub offset: u64,
}

const HIT_TRACE: HitTrace = HitTrace { hash: "41d9434155880e8a", user: 5, offset: 576 };

/// Whether a dispatch is looked at for [`note_hit_distance`]: Ray
/// Reconstruction ready and its hit-distance guide on. Two loads where it is off.
pub(crate) fn wants_hit() -> bool {
    ready() && !hit_off()
}

/// The [`HitTrace`] of the program `hash`, if it is the reflections' trace.
pub(crate) fn hit_trace(hash: &str) -> Option<HitTrace> {
    (hash == HIT_TRACE.hash).then_some(HIT_TRACE)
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
    *HIT.lock().unwrap_or_else(|e| e.into_inner()) = Some((tex, crate::queue::presented() + 1));
}

/// Hit-distance formats the convert pass reads (`convert::hit_srv_format`):
/// R32 and R16, float or typeless.
fn hit_format_taken(format: u32) -> bool {
    matches!(format, 39 | 41 | 53 | 54)
}

/// Whether a specular hit distance ([`note_hit_distance`]) and a camera view
/// ([`note_view`]) are held now, for `VICTORYX_NATIVE_DENOISER`'s report.
pub(crate) fn captured() -> (bool, bool) {
    (
        HIT.lock().unwrap_or_else(|e| e.into_inner()).is_some(),
        VIEW.lock().unwrap_or_else(|e| e.into_inner()).is_some(),
    )
}

/// For `VICTORYX_NATIVE_DENOISER`'s report: the G-buffer map in force and,
/// per colour slot, the guides read from it and the target bound there when
/// the pass was last seen (at `render`, else the newest size seen).
pub(crate) fn guide_facts(render: [u32; 2]) -> Result<crate::native_denoiser::plan::GBufferFacts, String> {
    use crate::native_denoiser::plan::{GBufferFacts, SlotFact};
    let map = match map() {
        None => return Err("VICTORYX_RR_GBUFFER=none: no G-buffer pass is tracked".to_owned()),
        Some(Err(why)) => return Err(format!("VICTORYX_RR_GBUFFER invalid: {why}")),
        Some(Ok(map)) => map,
    };
    let pass_key = gbuffer::pass_key(&map.pass);
    let Some(bound) = gbuffer::latest_for(render).or_else(gbuffer::latest) else {
        return Err(format!("{pass_key} not seen yet (VICTORYX_RR_PROBE=<frames> dumps every pass's bindings)"));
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
    Ok(GBufferFacts { pass_key, size: bound.size, frame: bound.frame, now: crate::queue::presented() + 1, slots })
}

fn turned_off(cell: &OnceLock<bool>, var: &str) -> bool {
    *cell.get_or_init(|| env_flag(var) == Some(false))
}

fn camera_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    turned_off(&OFF, "VICTORYX_RR_CAMERA")
}

fn translation_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    turned_off(&OFF, "VICTORYX_RR_TRANSLATION")
}

fn hit_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    turned_off(&OFF, "VICTORYX_RR_HIT")
}

fn view(fresh: &std::ops::RangeInclusive<u64>) -> Option<View> {
    if camera_off() {
        return None;
    }
    let (mut v, frame) = (*VIEW.lock().unwrap_or_else(|e| e.into_inner()))?;
    if !fresh.contains(&frame) {
        return None;
    }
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
    gbuffer::reset(keep_frame);
    let _ = HIT.lock().unwrap_or_else(|e| e.into_inner()).take_if(|(_, frame)| Some(*frame) != keep_frame);
    let _ = VIEW.lock().unwrap_or_else(|e| e.into_inner()).take_if(|(_, frame)| Some(*frame) != keep_frame);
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

pub(crate) fn gather(
    list: &HostList,
    render: [u32; 2],
    flags: u32,
    color: Option<&ID3D12Resource>,
) -> Option<Guides> {
    if !ready() {
        return None;
    }
    let map = match map() {
        None => return fallback("VICTORYX_RR_GBUFFER=none disables G-buffer detection"),
        Some(Err(why)) => return fallback(&format!("VICTORYX_RR_GBUFFER invalid: {why}")),
        Some(Ok(map)) => map,
    };
    if flags & FFX_HDR == 0 {
        return fallback("colour input is not HDR");
    }
    let now = crate::queue::presented() + 1;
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
    let fresh = now.saturating_sub(limit)..=now;
    if !fresh.contains(&bound.frame) {
        return fallback(&format!("G-buffer {} not bound in the last {limit} frames", gbuffer::pass_key(&map.pass)));
    }
    let mut held = Vec::new();
    // The title's hit distance, and the layout it is in at this point of the
    // list (`HostList::layout_of_now_sourced`: accepted only when a barrier in
    // this command list established the layout so `LayoutBefore` cannot come
    // from an unsubmitted sibling list). Only the convert pass reads it: it
    // resamples the half-size texture to the render size and gives the trace's
    // misses (-1) the guide's "no hit".
    let mut hit = None;
    if !hit_off() && map.converts() {
        let noted = HIT.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some((res, frame)) = noted
            && fresh.contains(&frame)
            && res.shape() == [1, 1, 1]
            // SAFETY: a live D3D12 texture the `HostTexture` owns.
            && hit_format_taken(unsafe { res.texture.GetDesc() }.Format.0 as u32)
        {
            list.flush_pending_barriers();
            match list.layout_of_now_sourced(&res, 0) {
                Some((layout, true)) if layout != crate::barriers::LAYOUT_UNDEFINED => {
                    if let Ok(tex) = prepared_host_texture(list, &res, "specular hit distance", &mut held, [1, 1]) {
                        hit = Some((tex, layout));
                    }
                }
                Some((_, false)) => {
                    static CROSS_LIST_HIT_LOGGED: AtomicBool = AtomicBool::new(false);
                    if !CROSS_LIST_HIT_LOGGED.swap(true, Relaxed) {
                        tracing::info!(
                            "Ray Reconstruction: specular hit distance layout was not set in the upscaler list; skipping hit-distance guide"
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
    note_view(render);
    let view = view(&fresh);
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
        let specular_mv = map
            .specular_motion
            .and_then(|slot| slot_tex(slot, "specular motion vectors").ok())
            .filter(|t| {
                // SAFETY: live D3D12 texture returned by `slot_tex`.
                matches!(unsafe { t.GetDesc() }.Format.0, 16 | 34)
            });
        let hit_in = hit.as_ref().map(|(texture, layout)| convert::Hit { texture, layout: *layout });
        let made = match convert::record(list, render, convert::Kinds::of(map), &inputs, hit_in, color, view) {
            Ok(m) => m,
            Err(why) => return fallback(&why),
        };
        let convert::Outputs { albedo, specular, normals, hit, reactive } = made;
        return Some(Guides {
            albedo,
            specular,
            normals,
            roughness: None,
            hit,
            reactive,
            specular_mv,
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
    fn default_rr_preset_is_f() {
        assert_eq!(preset(), 6);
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
    fn only_the_reflections_trace_feeds_the_hit_distance() {
        let trace = hit_trace("41d9434155880e8a").expect("the reflections' trace");
        // `_169 = _65_m0[1].y` (user-data dword 5); the store at `_169 + 576u`.
        assert_eq!((trace.user, trace.offset), (5, 576));
        assert_eq!(trace.offset % 32, 0, "a whole table entry");
        assert!(hit_trace("6d7fe7745ab9c6d8").is_none());
        assert!(hit_trace("41d9434155880e8b").is_none());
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
