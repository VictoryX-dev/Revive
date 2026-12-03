//! What this run is, for the overlay's header and its last lines
//! (`crate::host::panel`): the build, the console, the CPU placement, and the
//! FidelityFX effects that serve the title, with their versions.
//!
//! The upscaler is victory-hle's (`modules::fidelityfx`), which depends on
//! this crate and not the other way round: it tells what it selected and the
//! sizes of each upscaling. The rest is read where it is decided.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// This build's version and commit (`scripts/package.ps1`,
/// `scripts/dev-build.ps1`: `VICTORYX_VERSION`, `VICTORYX_COMMIT`), as the
/// executable read them at its own compilation and told [`set_build`]: this
/// crate does not read them, so a new commit recompiles only the executable.
/// `DEV` if it was not told.
pub fn build() -> &'static str {
    BUILD.get().map_or("DEV", String::as_str)
}

static BUILD: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The executable's version and commit, once at start ([`build`]).
pub fn set_build(version: Option<&str>, commit: Option<&str>) {
    let line = match (version, commit) {
        (Some(v), Some(c)) if !v.is_empty() && !c.is_empty() => format!("V{v} {c}"),
        (Some(v), _) if !v.is_empty() => v.to_owned(),
        _ => return,
    };
    let _ = BUILD.set(line);
}

/// The PC upscaler's version (the SDK's provider name, `4.1.2` or `3.1.5`).
static UPSCALER: Mutex<Option<String>> = Mutex::new(None);
/// The last upscaling's render and output sizes, `width << 32 | height`.
static RENDER: AtomicU64 = AtomicU64::new(0);
static OUTPUT: AtomicU64 = AtomicU64::new(0);

/// The PC upscaler serves the title's: `version`, as the SDK names it.
pub fn upscaler(version: &str) {
    *UPSCALER.lock().unwrap_or_else(|e| e.into_inner()) = Some(version.to_owned());
}

/// An upscaling of `render` to `output` (every one: two plain stores).
pub fn upscaled(render: [u32; 2], output: [u32; 2]) {
    let pack = |[w, h]: [u32; 2]| u64::from(w) << 32 | u64::from(h);
    RENDER.store(pack(render), Ordering::Relaxed);
    OUTPUT.store(pack(output), Ordering::Relaxed);
}

/// The PC upscaler: its version, and the last upscaling's render and output
/// sizes (`None` before the first).
pub(crate) fn upscaling() -> Option<(String, Option<([u32; 2], [u32; 2])>)> {
    let version = UPSCALER.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    let unpack = |v: u64| [(v >> 32) as u32, v as u32];
    let (render, output) = (
        RENDER.load(Ordering::Relaxed),
        OUTPUT.load(Ordering::Relaxed),
    );
    let sizes = (render != 0 && output != 0).then(|| (unpack(render), unpack(output)));
    Some((version, sizes))
}

/// FSR's name for the scale of an upscaling (by width): its presets are 1.5x
/// Quality, 1.7x Balanced, 2x Performance and 3x Ultra Performance, and 1x is
/// anti-aliasing only; another scale is given as a number.
pub(crate) fn preset(render: [u32; 2], output: [u32; 2]) -> String {
    if render[0] == 0 {
        return "?".into();
    }
    let ratio = output[0] as f32 / render[0] as f32;
    let named = [
        (1.0, "NATIVE AA"),
        (1.5, "QUALITY"),
        (1.7, "BALANCED"),
        (2.0, "PERFORMANCE"),
        (3.0, "ULTRA PERF"),
    ];
    named
        .iter()
        .find(|(r, _)| (ratio - r).abs() < 0.04)
        .map_or_else(|| format!("{ratio:.2}X"), |(_, n)| (*n).to_owned())
}

/// The CPU placement in force (`crate::placement`): `AUTO`, `VCACHE`,
/// `APART` or `OFF`.
pub(crate) fn placement() -> &'static str {
    match crate::placement::decision() {
        d if !d.active => "OFF",
        d if d.process_default => "VCACHE",
        d if d.mode == crate::placement::Mode::Apart => "APART",
        _ => "AUTO",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_named_by_their_scale() {
        assert_eq!(preset([2560, 1440], [3840, 2160]), "QUALITY");
        assert_eq!(preset([2259, 1270], [3840, 2160]), "BALANCED");
        assert_eq!(preset([1920, 1080], [3840, 2160]), "PERFORMANCE");
        assert_eq!(preset([1280, 720], [3840, 2160]), "ULTRA PERF");
        assert_eq!(preset([2560, 1440], [2560, 1440]), "NATIVE AA");
        assert_eq!(preset([2000, 1125], [3840, 2160]), "1.92X");
        assert_eq!(preset([0, 0], [3840, 2160]), "?");
    }

    #[test]
    fn sizes_come_back_as_given() {
        upscaler("4.1.2");
        upscaled([2560, 1440], [3840, 2160]);
        let (version, sizes) = upscaling().unwrap();
        assert_eq!(version, "4.1.2");
        assert_eq!(sizes, Some(([2560, 1440], [3840, 2160])));
    }
}
