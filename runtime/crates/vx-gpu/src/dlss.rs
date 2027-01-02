//! NVIDIA DLSS or AMD FSR in place of the title's FidelityFX upscaler
//! (on by default; `REVIVE_UPSCALER=off` leaves the title as it is).
//!
//! The title calls FidelityFX through four imports of
//! `amd_fidelityfx_loader_xbox.dll`; `apps/victory` puts [`create_context`],
//! [`destroy_context`], [`query`] and [`dispatch`] in their slots, so the
//! console's FidelityFX code never runs. The descriptions are FidelityFX's
//! public API (`ffx_api.h`, `ffx_upscale.h`): a context is an object of
//! ours, made for DLSS or for FSR ([`crate::fsr`]) as the upscaler taken
//! when the title makes it. On a DLSS context the jitter queries are
//! answered as FSR answers them, and a dispatch is a DLSS evaluation
//! recorded into the title's host list where the dispatch stands; on an
//! FSR context both are AMD's runtime's. The title picks the FidelityFX path
//! only on a Series S; `apps/victory` detours its pick, after [`prepare`]
//! or [`crate::fsr::prepare`] said one of the two is ready.
//!
//! DittoSR ([`DITTO`]) is a third answer, on the FSR path with its own
//! FidelityFX runtime ([`crate::ffx::Library::Ditto`]).
//!
//! Which upscaler answers (the title's own, DLSS or FSR), and at what part
//! of the output size the title renders for DLSS or FSR, is asked for at any
//! time ([`ask_upscaler`], [`ask_scale`]: the layer's settings) and taken up
//! where the title takes up its own
//! settings: at its start and at its frame reset, which makes the
//! render-size targets, the upscaler and its context again from sizes it
//! asks for anew: every reset
//! destroys the title's FidelityFX context and makes it again (its callback
//! 18, "FidelityFX upscaler (FSR)"), so a change between DLSS and FSR is
//! a context of the other kind. The reset's
//! callback that sets those sizes is detoured ([`resetting`]) and what is
//! asked is taken there, so every size the reset reads is the new one and
//! none read before it is; outside a reset the title is answered as it was
//! at the last. A change asks the title for the reset by the request its
//! own settings raise, on the title's render thread as it begins a frame
//! ([`render_frame_begins`]). The thread matters: the render thread tests
//! the request twice at a frame's end, before and after it lets the update
//! thread go on. A reset found at the first test runs while the update
//! thread waits; one found only at the second runs while the update thread
//! builds the next frame, which is then recorded with pointers the reset
//! freed (the cascade shadows' shader instance, for one). Raised on the
//! render thread at its frame's begin, the request is there at the first test.
//!
//! NGX is called by function pointer from the driver's core library
//! (`_nvngx.dll`), not linked: nothing of NVIDIA's is part of this program.
//! Its parameter maps are a C++ interface, called through its table of
//! virtual functions, whose layout is checked at start ([`Layout`]).

mod bias_mask;

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_SAMPLER_DESC, ID3D12Resource};
use windows::core::Interface;

use crate::object::This;

/// The title's upscaler is answered by DLSS or FSR where the host has one
/// (checked when the title loads; with neither, the title keeps its own).
/// `REVIVE_UPSCALER=off` (or `0`, its number) leaves the title's own, unhooked.
pub fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| wanted_for(std::env::var("REVIVE_UPSCALER").ok().as_deref()))
}

/// [`wanted`] for the variable's value: every value but `off` or `0`, the
/// settings' off by its text or its number (`vx_hle::settings`).
fn wanted_for(value: Option<&str>) -> bool {
    value.is_none_or(|v| {
        let v = v.trim();
        !(v.eq_ignore_ascii_case("off") || v == "0")
    })
}

#[cfg(test)]
mod wanted_tests {
    use super::wanted_for;

    #[test]
    fn upscaler_off_by_text_or_number_is_unhooked() {
        assert!(wanted_for(None));
        for off in ["off", " OFF ", "0", " 0 "] {
            assert!(!wanted_for(Some(off)), "{off:?}");
        }
        for on in ["dlss", "fsr", "dittosr", "xess", "1", "2", "3", "4", ""] {
            assert!(wanted_for(Some(on)), "{on:?}");
        }
    }
}

/// The upscalers: the title's own (TAA2), DLSS, FSR, DittoSR, XeSS.
pub const OWN: u32 = 0;
pub const DLSS: u32 = 1;
pub const FSR: u32 = 2;
pub const DITTO: u32 = 3;
pub const XESS: u32 = 4;
/// Asked for: the default ([`ask_upscaler`]).
const DEFAULT: u32 = u32::MAX;

/// What is asked for: the upscaler, and the render size as a part of the
/// output size (an `f32`'s bits; default `2/3` = console-native Quality parity).
static ASKED_UPSCALER: AtomicU32 = AtomicU32::new(DEFAULT);
static ASKED_SCALE: AtomicU32 = AtomicU32::new((2.0_f32 / 3.0_f32).to_bits());

/// What the title is answered with: the scale's bits, the upscaler above
/// them ([`UPSCALER_SHIFT`]); nothing until the title first asks.
static TAKEN: AtomicU64 = AtomicU64::new(NOT_TAKEN);
const NOT_TAKEN: u64 = u64::MAX;
const UPSCALER_SHIFT: u32 = 32;

/// Coherent render/display ratio snapshot for automatic sampler LOD mip-bias (`crate::mip_bias`).
static MIP_BIAS_RATIO: crate::mip_bias::RatioSnapshot = crate::mip_bias::RatioSnapshot::new();

/// Why DLSS, FSR, DittoSR, and XeSS, by their number less one, cannot answer in this run.
static MISSING: [OnceLock<String>; 4] = [const { OnceLock::new() }; 4];

/// The title's request for its frame reset (`g_frame_reset_request`, a
/// byte), as an address; 0 where the reset is not hooked, and what is asked
/// later than the start is then for the next start.
static RESET_REQUEST: AtomicUsize = AtomicUsize::new(0);

/// The title's render thread tells its frames' begins
/// ([`render_frame_begins`]); without them the request is not raised.
static RENDER_THREAD: AtomicBool = AtomicBool::new(false);

/// Why neither DLSS nor FSR answers in this run, where neither can.
static NOT_USED: OnceLock<String> = OnceLock::new();

/// Both sides of the title's render size are multiples of this: it makes
/// targets of a half, a quarter and a sixteenth of the size rounding down
/// and counts the 16-pixel tiles they hold rounding up.
const GRID: i32 = 16;

/// The most tiles of [`GRID`] pixels a side of the render size has (ported
/// from `larpcity/larp#6127`, GPL-3.0-or-later). The title's tiled lighting
/// lists a tile as `y << 8 | x`, with nothing of `x` masked: tile 256 of a
/// row is listed as tile 0 of another, so past pixel 4096 no tile is lit.
const MAX_TILES: i32 = 256;

/// Whether `upscaler` can answer in this run.
fn ready(upscaler: u32) -> bool {
    match upscaler {
        DLSS => NGX.get().is_some(),
        FSR => crate::fsr::ready(crate::ffx::Library::Amd),
        DITTO => crate::fsr::ready(crate::ffx::Library::Ditto),
        XESS => crate::xess::ready(),
        _ => true,
    }
}

fn name(upscaler: u32) -> &'static str {
    match upscaler {
        DLSS => "DLSS",
        FSR => "FSR",
        DITTO => "DittoSR",
        XESS => "XeSS",
        _ => "the title's own",
    }
}

/// The upscaler of what is asked or taken.
fn upscaler_of(taken: u64) -> u32 {
    (taken >> UPSCALER_SHIFT) as u32
}

/// Resolves `asked` against `is_ready`: explicit `DLSS` falls back to `FSR`
/// when DLSS is unavailable and FSR is ready (ported from `Androtim/MiniXS` #477,
/// GPL-3.0-or-later), while explicit `OWN`, `FSR`, `DITTO`, and `XESS` stay untouched.
fn resolve_upscaler(asked: u32, is_ready: impl Fn(u32) -> bool) -> (u32, bool) {
    match asked {
        DEFAULT => ([DLSS, FSR, XESS].into_iter().find(|&u| is_ready(u)).unwrap_or(OWN), false),
        DLSS if !is_ready(DLSS) && is_ready(FSR) => (FSR, true),
        u if is_ready(u) => (u, false),
        _ => (OWN, false),
    }
}

fn parse_xess_env(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let v = v.trim();
        v.eq_ignore_ascii_case("xess") || v == "4"
    })
}

fn env_xess_requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_xess_env(std::env::var("REVIVE_UPSCALER").ok().as_deref()))
}

fn ensure_xess_prepared() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| match crate::xess::prepare() {
        Ok(line) => tracing::info!("upscaler: XeSS ready ({line})"),
        Err(why) => {
            tracing::warn!("upscaler: XeSS unavailable: {why}");
            missing(XESS, &why);
        }
    });
}

/// Only an explicit Off choice allows the native TAA startup path. An
/// unavailable SDK falling back to the title's own upscaler is not a request.
pub fn off_requested() -> bool {
    if std::env::var_os("REVIVE_UPSCALER").is_some() {
        !wanted()
    } else {
        effective_asked_upscaler() == OWN
    }
}

fn effective_asked_upscaler() -> u32 {
    match ASKED_UPSCALER.load(Relaxed) {
        DEFAULT if env_xess_requested() => XESS,
        other => other,
    }
}

/// The upscaler asked for, as it can answer: the default is DLSS where it
/// is ready, else FSR where it is, else XeSS where it is, else the title's own;
/// explicit `DLSS` falls back to `FSR` when DLSS is unavailable on this GPU and
/// FSR is ready; any other asked upscaler that is not ready leaves the title's
/// own ([`status`] says why).
fn asked_upscaler() -> u32 {
    let asked = effective_asked_upscaler();
    if asked == XESS || (asked == DEFAULT && !ready(DLSS) && !ready(FSR) && std::env::var_os("REVIVE_XESS_PATH").is_some()) {
        ensure_xess_prepared();
    }
    let (resolved, fell_back_to_fsr) = resolve_upscaler(asked, ready);
    if fell_back_to_fsr {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Relaxed) {
            tracing::info!("DLSS unavailable on this GPU; falling back to FSR");
        }
    }
    resolved
}

fn asked_for() -> u64 {
    u64::from(ASKED_SCALE.load(Relaxed)) | u64::from(asked_upscaler()) << UPSCALER_SHIFT
}

/// Asks for an upscaler: [`OWN`], [`DLSS`], [`FSR`], [`DITTO`], or [`XESS`];
/// `None` (or any other number) for the default. From any thread, taken at the
/// title's frame reset (module comment).
pub fn ask_upscaler(which: Option<u32>) {
    let which = which.filter(|w| matches!(*w, OWN | DLSS | FSR | DITTO | XESS)).unwrap_or(DEFAULT);
    ASKED_UPSCALER.store(which, Relaxed);
}

/// `upscaler` ([`DLSS`] or [`FSR`]) cannot answer in this run: why, for
/// [`status`].
pub fn missing(upscaler: u32, why: &str) {
    if let Some(slot) = upscaler.checked_sub(1).and_then(|i| MISSING.get(i as usize)) {
        let _ = slot.set(why.to_owned());
    }
}

/// Asks for a render size of `scale` of the output size (to the title's
/// grid: [`render_size`]); from any thread, taken at the title's frame
/// reset.
pub fn ask_scale(scale: f64) {
    ASKED_SCALE.store((scale as f32).to_bits(), Relaxed);
}

/// The title's frame reset is hooked ([`resetting`] is called from it) and
/// its request is the byte at `request`.
pub fn reset_hooked(request: usize) {
    RESET_REQUEST.store(request, Relaxed);
}

/// The begin of the render thread's frames is hooked
/// ([`render_frame_begins`] is called from it).
pub fn render_thread_hooked() {
    RENDER_THREAD.store(true, Relaxed);
}

/// Neither DLSS nor FSR can answer in this run: why, for [`status`].
pub fn not_used(why: &str) {
    let _ = NOT_USED.set(why.to_owned());
}

/// What is asked for is taken while the title runs.
pub fn live() -> bool {
    NOT_USED.get().is_none() && RESET_REQUEST.load(Relaxed) != 0 && RENDER_THREAD.load(Relaxed)
}

/// The switch of [`defer_reset`].
pub const DEFER_RESET_SWITCH: &str = "REVIVE_DEFER_UPSCALER_RESET";

/// The words [`DEFER_RESET_SWITCH`] takes.
const DEFER_RESET_WORDS: [&str; 9] = ["auto", "1", "on", "true", "yes", "0", "off", "false", "no"];

/// Whether a change of the upscaler or its mode made in the settings menu
/// (F10) waits for the next start instead of being taken at the title's
/// frame reset while it runs (the menu still saves it and says so). A hang
/// guard: of nine device removals (`0x887A0006`) in users' logs, five came
/// one to three seconds after such a change was taken at the frame reset,
/// which makes the upscaler's context and the render-size targets again
/// while frames are in flight.
///
/// `REVIVE_DEFER_UPSCALER_RESET`: `auto` (the default: unset, empty, or a
/// value that is none of its words) defers on AMD hosts only; `1` (or another
/// on word) on every host; `0` (or another off word) never defers, so F10
/// changes are taken live as before. Read once; the host is asked at each
/// call (the menu asks after the device is made). Before the device is made,
/// `auto` does not defer.
///
/// Ported from skuza-oss/vodka (`LARP_DEFER_UPSCALER_RESET`) via
/// VGLALALA/vodka-rdna (GPL-3.0-or-later).
pub fn defer_reset() -> bool {
    static ASKED: OnceLock<Option<bool>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        defer_reset_asked(vx_core::switch::word_in(
            DEFER_RESET_SWITCH,
            std::env::var_os(DEFER_RESET_SWITCH).as_deref(),
            &DEFER_RESET_WORDS,
        ))
    });
    defer_reset_for(crate::host::host().is_some_and(|h| h.is_amd()), asked)
}

/// What a word of [`DEFER_RESET_WORDS`] asks for: `None` (`auto`) leaves it
/// to the host, and so does no word (unset, empty, or a value that is none of
/// them): `auto` is the default.
fn defer_reset_asked(word: Option<&str>) -> Option<bool> {
    let word = word?;
    match word.to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// [`defer_reset`] on an AMD host (`amd`) or another.
fn defer_reset_for(amd: bool, asked: Option<bool>) -> bool {
    asked.unwrap_or(amd)
}

/// For the settings menu: how the upscaler stands against what was asked
/// for: which answers (and FSR's version), why one asked is not there, or
/// when what is asked is taken; empty with nothing to say.
pub fn status() -> String {
    if let Some(why) = NOT_USED.get() {
        return vx_core::i18n::format("status.not_there", &[why]);
    }
    let mut said = Vec::new();
    let asked = effective_asked_upscaler();
    if asked == XESS {
        ensure_xess_prepared();
    }
    if matches!(asked, DLSS | FSR | DITTO | XESS) && !ready(asked) {
        let why = MISSING[asked as usize - 1]
            .get()
            .map(String::as_str)
            .unwrap_or_else(|| vx_core::i18n::text("status.not_readied"));
        said.push(vx_core::i18n::format("status.upscaler_missing", &[&name(asked), &why]));
    }
    match TAKEN.load(Relaxed) {
        taken if taken != NOT_TAKEN && taken != asked_for() => {
            let key = if live() { "status.waits_frame_reset" } else { "status.taken_next_start" };
            said.push(vx_core::i18n::text(key).to_owned());
        }
        taken => match upscaler_of(if taken == NOT_TAKEN { asked_for() } else { taken }) {
            DLSS => said.push(vx_core::i18n::text("status.dlss_answers").to_owned()),
            DITTO => said.push(match crate::fsr::version(crate::ffx::Library::Ditto) {
                Some(v) => vx_core::i18n::format("status.ditto_version_answers", &[&v]),
                None => vx_core::i18n::text("status.ditto_answers").to_owned(),
            }),
            FSR => said.push(match crate::fsr::version(crate::ffx::Library::Amd) {
                Some(v) => vx_core::i18n::format("status.fsr_version_answers", &[&v]),
                None => vx_core::i18n::text("status.fsr_answers").to_owned(),
            }),
            XESS => said.push(match crate::xess::version() {
                Some(v) => format!("XeSS {v} answers."),
                None => "XeSS answers.".to_owned(),
            }),
            _ => {}
        },
    }
    said.join(" ")
}

/// What the title is answered with: at its first question what is asked,
/// from then on what its last frame reset took ([`resetting`]).
fn taken() -> u64 {
    let asked = asked_for();
    match TAKEN.compare_exchange(NOT_TAKEN, asked, Relaxed, Relaxed) {
        Ok(_) => asked,
        Err(taken) => taken,
    }
}

/// The title's render thread begins a frame: while what is asked is not
/// what the title was answered with, its request for the frame reset is
/// raised, here and on this thread so that the frame's end finds it at its
/// first test (module comment), and at every frame until the reset has
/// taken it.
pub fn render_frame_begins() {
    let request = RESET_REQUEST.load(Relaxed);
    let taken = TAKEN.load(Relaxed);
    if request != 0 && taken != NOT_TAKEN && taken != asked_for() {
        // SAFETY: the title's global in its mapped image, a byte its own
        // code sets to 1 (`frame_reset_request`) and reads on its update
        // and render threads.
        unsafe { (request as *mut u8).write_volatile(1) };
    }
}

/// The upscaler that answers as the title was last told, or as asked
/// before it was told anything (for the settings menu): [`OWN`], [`DLSS`]
/// or [`FSR`].
pub(crate) fn upscaler() -> u32 {
    upscaler_of(match TAKEN.load(Relaxed) {
        NOT_TAKEN => asked_for(),
        taken => taken,
    })
}

/// DLSS or FSR answers as the title was last told, or as asked before it
/// was told anything (for the settings menu).
pub(crate) fn on() -> bool {
    upscaler() != OWN
}

/// Active upscaler `render / display` ratio for automatic texture LOD mip-bias
/// (`crate::mip_bias`), falling back to the requested scale before the first
/// dispatch when a layer upscaler is active.
pub(crate) fn mip_bias_ratio() -> Option<f32> {
    if let Some(ratio) = MIP_BIAS_RATIO.load() {
        return Some(ratio);
    }
    let taken = TAKEN.load(Relaxed);
    if taken == NOT_TAKEN || upscaler_of(taken) == OWN {
        return None;
    }
    let scale = f32::from_bits(taken as u32);
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

/// Applies the configured `REVIVE_MIP_BIAS` policy to a console sampler
/// descriptor (`crate::sampler::console`).
#[inline]
pub(crate) fn adjust_sampler_mip_bias(desc: D3D12_SAMPLER_DESC, native_bias: f32) -> D3D12_SAMPLER_DESC {
    crate::mip_bias::adjust_console(desc, native_bias)
}

/// The title's frame reset is about to set its output and render size, the
/// first thing it makes again: what is asked is taken from here on.
pub fn resetting() {
    crate::mochi::reset();
    crate::slotfree::frame_reset();
    crate::cardmem::frame_reset();
    crate::finer_textures::reset();
    MIP_BIAS_RATIO.clear();
    crate::rr::reset_guides(None);
    let asked = asked_for();
    let was = TAKEN.swap(asked, Relaxed);
    if was != NOT_TAKEN && upscaler_of(was) == DLSS && upscaler_of(asked) != DLSS {
        // Ray Reconstruction goes with DLSS: no dispatch comes that would let these go.
        crate::rr::release_guides();
    }
    if was != asked {
        tracing::info!(
            upscaler = name(upscaler_of(asked)),
            scale = f32::from_bits(asked as u32),
            "upscaler: the settings' choice taken at the title's frame reset"
        );
    }
}

/// DLSS or FSR answers in place of the title's own upscaler (for the
/// detour of its pick): the layer answers the title's FidelityFX path.
pub fn answers() -> bool {
    wanted() && NOT_USED.get().is_none() && upscaler_of(taken()) != OWN
}

/// The render size on the path DLSS or FSR answers for an output of `width` x
/// `height`: the scale taken of it ([`scaled_size`]), held to [`MAX_TILES`]
/// tiles per side so the title's tiled lighting reaches every pixel.
pub fn render_size(width: i32, height: i32) -> (i32, i32) {
    let choice = taken();
    let asked = f64::from(f32::from_bits(choice as u32));
    let scale = render_scale(width, height, asked, upscaler_of(choice));
    let (w, h) = scaled_size(width, height, scale);
    if scale < asked {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                asked,
                scale,
                output = format_args!("{width}x{height}"),
                render = format_args!("{w}x{h}"),
                "upscaler: the render size is held to 4096 pixels a side, the most the title's tiled lighting reaches \
                 (said once)"
            );
        }
    }
    // (For the performance HUD: one store, read a few times a second.)
    let sides = [w, h, width, height].map(|v| u64::from(v.clamp(0, 0xFFFF) as u16));
    RENDER_SIZE.store(sides[0] | sides[1] << 16 | sides[2] << 32 | sides[3] << 48, Relaxed);
    // The split of large indirect dispatches is bounded by every size the
    // title renders at (`REVIVE_SMART_SPLIT`).
    crate::indirect::note_render_size(w.max(0) as u32, h.max(0) as u32);
    crate::indirect::note_render_size(width.max(0) as u32, height.max(0) as u32);
    (w, h)
}

/// XeSS Ultra Performance needs at least one third of each axis. At 1440p,
/// rounding the requested width to the nearest grid line would give 848,
/// below the 853/854 minimum. Pick one scale for both axes so the image
/// keeps its shape, half a pixel inside the first legal rounding interval.
/// The lighting limit and SDK range checks still apply.
fn render_scale(width: i32, height: i32, asked: f64, provider: u32) -> f64 {
    let scale = if provider == XESS && width >= GRID && height >= GRID {
        let minimum = |side: i32| {
            let n = f64::from(side);
            let grid = f64::from(GRID);
            let first_line = (n / (3.0 * grid)).ceil() * grid;
            (first_line - grid / 2.0 + 0.5) / n
        };
        asked.max(minimum(width)).max(minimum(height))
    } else {
        asked
    };
    lit_scale(width, height, scale)
}

/// `scale`, or the largest one that keeps both sides of the render size
/// within [`MAX_TILES`]: one scale for the two, so the picture keeps its
/// shape.
fn lit_scale(width: i32, height: i32, scale: f64) -> f64 {
    let longest = f64::from(width.max(height).max(1));
    scale.min(f64::from(MAX_TILES * GRID) / longest)
}

/// Each side `scale` of the output's, to the nearest line of the title's
/// grid ([`GRID`]) that is not past the output's. At native scale (`>= 1.0`),
/// preserves the exact output dimensions so non-multiple-of-16 heights like
/// 1080p do not drop 8 scanlines (`larpcity/larp#6803`, GPL-3.0-or-later).
fn scaled_size(width: i32, height: i32, scale: f64) -> (i32, i32) {
    if scale >= 1.0 {
        return (width.max(1), height.max(1));
    }
    let side = |output: i32| {
        let lines = (f64::from(output) * scale / f64::from(GRID) + 0.5).floor() as i32;
        lines.min(output / GRID).max(1) * GRID
    };
    (side(width), side(height))
}

/// The last render size [`render_size`] gave and the output it was for (each side in 16 bits),
/// 0 before the first.
static RENDER_SIZE: AtomicU64 = AtomicU64::new(0);

/// For the performance HUD (`crate::overlay::hud`): the upscaler that answers as the title was
/// last told and the part of the output it renders at; none while the title's own upscales or
/// before it was told anything. Reads only.
pub(crate) fn hud_upscaler() -> Option<(&'static str, f32)> {
    let taken = TAKEN.load(Relaxed);
    if taken == NOT_TAKEN || !wanted() || NOT_USED.get().is_some() {
        return None;
    }
    let upscaler = upscaler_of(taken);
    (upscaler != OWN).then(|| (name(upscaler), f32::from_bits(taken as u32)))
}

/// For the performance HUD: the last render size the title was given on the path DLSS or FSR
/// answers, and the output size it was for ([`render_size`]).
pub(crate) fn hud_render_size() -> Option<((u32, u32), (u32, u32))> {
    let v = RENDER_SIZE.load(Relaxed);
    let side = |at: u32| (v >> at & 0xFFFF) as u32;
    (v != 0).then(|| ((side(0), side(16)), (side(32), side(48))))
}

// FidelityFX API constants (`ffx_api.h`, `ffx_upscale.h`).
const FFX_OK: u32 = 0;
const FFX_ERROR: u32 = 1;
const FFX_UNKNOWN_DESCTYPE: u32 = 2;
const FFX_PARAMETER: u32 = 6;
const CREATE_UPSCALE: u64 = 0x0001_0000;
const DISPATCH_UPSCALE: u64 = 0x0001_0001;
const QUERY_PHASE_COUNT: u64 = 0x0001_0004;
const QUERY_JITTER_OFFSET: u64 = 0x0001_0005;
const QUERY_GPU_MEMORY: u64 = 0x0001_0008;
/// `FFX_UPSCALE_ENABLE_*` create flags.
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTERED: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_DEPTH_INFINITE: u32 = 1 << 4;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

// NGX constants (`nvsdk_ngx_defs.h`).
const NGX_VERSION_API: u32 = 0x15;
const NGX_ENGINE_CUSTOM: i32 = 0;
const NGX_FEATURE_SUPER_SAMPLING: i32 = 1;
const NGX_FEATURE_SUPER_SAMPLING_DENOISING: i32 = 13;
const DLSS_IS_HDR: i32 = 1 << 0;
const DLSS_MV_LOW_RES: i32 = 1 << 1;
const DLSS_MV_JITTERED: i32 = 1 << 2;
const DLSS_DEPTH_INVERTED: i32 = 1 << 3;
const DLSS_AUTO_EXPOSURE: i32 = 1 << 6;
/// `NVSDK_NGX_DLSS_Hint_Render_Preset_K`: first Transformer model; default for
/// DLAA / Ultra Quality / Quality / Balanced on Ada+ and all modes on RTX 20/30
/// (ported from `larpcity/larp#6611`, GPL-3.0-or-later, and NVIDIA `nvsdk_ngx_defs.h`).
const PRESET_K: u32 = 11;
/// `NVSDK_NGX_DLSS_Hint_Render_Preset_L`: second-gen Transformer model default
/// for Ultra Performance on Ada/Blackwell (`nvsdk_ngx_defs.h`).
const PRESET_L: u32 = 12;
/// `NVSDK_NGX_DLSS_Hint_Render_Preset_M`: second-gen Transformer model default
/// for Performance on Ada/Blackwell (`nvsdk_ngx_defs.h`).
const PRESET_M: u32 = 13;

/// `NVSDK_NGX_SUCCEED`.
pub(crate) fn succeeded(result: u32) -> bool {
    result & 0xFFF0_0000 != 0xBAD0_0000
}

/// What NGX's header says of a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResultName {
    /// The header's name for it, without the `NVSDK_NGX_Result_` or
    /// `NVSDK_NGX_Result_FAIL_` before it.
    pub name: &'static str,
    /// The header's comment on it, in short.
    pub meaning: &'static str,
}

/// The name and meaning NGX's header gives a failure (`NVSDK_NGX_Result`).
/// None: a success, or a failure the header has no name for.
///
/// From `include/nvsdk_ngx_defs.h` of NVIDIA/DLSS (commit 9981c63), lines
/// 96 to 178; each arm names the line of its value.
pub(crate) fn result_name(result: u32) -> Option<ResultName> {
    let (name, meaning) = match result {
        // Line 102.
        0xBAD0_0000 => ("Fail", "a failure of no named kind"),
        // Line 106.
        0xBAD0_0001 => (
            "FeatureNotSupported",
            "not supported by this system, card or graphics API",
        ),
        // Line 113.
        0xBAD0_0002 => (
            "PlatformError",
            "an error in the graphics API, the operating system or a library NGX uses, such as NvAPI",
        ),
        // Line 118.
        0xBAD0_0003 => (
            "FeatureAlreadyExists",
            "a feature with the same parameters exists already",
        ),
        // Line 121.
        0xBAD0_0004 => ("FeatureNotFound", "no feature of this handle was found"),
        // Line 125.
        0xBAD0_0005 => (
            "InvalidParameter",
            "a parameter had the wrong value or type, or a required one was missing",
        ),
        // Line 130.
        0xBAD0_0006 => (
            "ScratchBufferTooSmall",
            "a scratch buffer was needed, and none or too small a one was given",
        ),
        // Line 134.
        0xBAD0_0007 => ("NotInitialized", "NGX was not initialised"),
        // Line 138.
        0xBAD0_0008 => (
            "UnsupportedInputFormat",
            "an input buffer has a format that is not supported",
        ),
        // Line 143.
        0xBAD0_0009 => (
            "RWFlagMissing",
            "an output buffer does not allow unordered access",
        ),
        // Line 146.
        0xBAD0_000A => ("MissingInput", "a required input was not given"),
        // Line 150.
        0xBAD0_000B => (
            "UnableToInitializeFeature",
            "the feature could not be initialised, likely because its library was not found",
        ),
        // Line 154.
        0xBAD0_000C => ("OutOfDate", "a newer driver or feature library is needed"),
        // Line 158.
        0xBAD0_000D => ("OutOfGPUMemory", "not enough GPU memory"),
        // Line 161.
        0xBAD0_000E => (
            "UnsupportedFormat",
            "a buffer has a format that is not supported",
        ),
        // Line 165.
        0xBAD0_000F => (
            "UnableToWriteToAppDataPath",
            "NGX has no permission to write to its data folder",
        ),
        // Line 169.
        0xBAD0_0010 => (
            "UnsupportedParameter",
            "a parameter or its value is not supported by this version",
        ),
        // Line 173.
        0xBAD0_0011 => (
            "Denied",
            "NVIDIA has restricted the feature for this application",
        ),
        // Line 177.
        0xBAD0_0012 => (
            "NotImplemented",
            "not implemented in this version of NGX, the driver or the feature library",
        ),
        _ => return None,
    };
    Some(ResultName { name, meaning })
}

/// A result code as a message shows it: the number, and where the header
/// names it ([`result_name`]) the name and meaning, as in
/// `0xbad00005 (InvalidParameter: a parameter had the wrong value ...)`.
pub(crate) fn result_text(result: u32) -> String {
    match result_name(result) {
        Some(ResultName { name, meaning }) => format!("{result:#x} ({name}: {meaning})"),
        None => format!("{result:#x}"),
    }
}

/// A feature's `FeatureInitResult` capability parameter as a message shows
/// it: a result code ([`result_text`]) NGX gives as a signed integer, or
/// that NGX gave none.
pub(crate) fn init_result_text(init_result: Option<i32>) -> String {
    init_result.map_or("not given".to_owned(), |result| result_text(result as u32))
}

#[cfg(test)]
mod defer_reset_tests {
    use super::{DEFER_RESET_SWITCH, DEFER_RESET_WORDS, defer_reset_asked, defer_reset_for};
    use std::ffi::OsStr;

    fn asked(value: Option<&str>) -> Option<bool> {
        defer_reset_asked(vx_core::switch::word_in(DEFER_RESET_SWITCH, value.map(OsStr::new), &DEFER_RESET_WORDS))
    }

    #[test]
    fn upscaler_changes_wait_for_the_next_start_on_amd_by_default() {
        for (amd, value, wanted) in [
            // `auto` by default: AMD hosts wait, others take F10 changes live.
            (true, None, true),
            (false, None, false),
            (true, Some(""), true),
            (false, Some(""), false),
            (true, Some("maybe"), true),
            (false, Some("maybe"), false),
            // Off words: live on every host.
            (true, Some("0"), false),
            (true, Some("off"), false),
            (true, Some("No"), false),
            // `auto`: on AMD hosts only.
            (true, Some("auto"), true),
            (true, Some(" AUTO "), true),
            (false, Some("auto"), false),
            // On words: every host.
            (false, Some("1"), true),
            (true, Some("1"), true),
            (false, Some("Yes"), true),
        ] {
            assert_eq!(defer_reset_for(amd, asked(value)), wanted, "amd {amd}, {value:?}");
        }
    }
}

#[cfg(test)]
mod result_tests {
    use super::{init_result_text, result_name, result_text, succeeded};

    /// Every failure of the header's `NVSDK_NGX_Result`, in its order.
    const NAMES: [(u32, &str); 19] = [
        (0xBAD0_0000, "Fail"),
        (0xBAD0_0001, "FeatureNotSupported"),
        (0xBAD0_0002, "PlatformError"),
        (0xBAD0_0003, "FeatureAlreadyExists"),
        (0xBAD0_0004, "FeatureNotFound"),
        (0xBAD0_0005, "InvalidParameter"),
        (0xBAD0_0006, "ScratchBufferTooSmall"),
        (0xBAD0_0007, "NotInitialized"),
        (0xBAD0_0008, "UnsupportedInputFormat"),
        (0xBAD0_0009, "RWFlagMissing"),
        (0xBAD0_000A, "MissingInput"),
        (0xBAD0_000B, "UnableToInitializeFeature"),
        (0xBAD0_000C, "OutOfDate"),
        (0xBAD0_000D, "OutOfGPUMemory"),
        (0xBAD0_000E, "UnsupportedFormat"),
        (0xBAD0_000F, "UnableToWriteToAppDataPath"),
        (0xBAD0_0010, "UnsupportedParameter"),
        (0xBAD0_0011, "Denied"),
        (0xBAD0_0012, "NotImplemented"),
    ];

    #[test]
    fn every_failure_of_the_header_has_its_name() {
        for (at, (result, name)) in NAMES.into_iter().enumerate() {
            assert_eq!(result, 0xBAD0_0000 + at as u32, "{name}");
            assert!(!succeeded(result), "{name}");
            assert_eq!(
                result_name(result).map(|named| named.name),
                Some(name),
                "{result:#x}"
            );
        }
    }

    #[test]
    fn every_name_has_a_meaning_of_its_own() {
        let meanings: std::collections::BTreeSet<&str> = NAMES
            .iter()
            .filter_map(|&(result, _)| result_name(result))
            .map(|named| named.meaning)
            .collect();
        assert_eq!(meanings.len(), NAMES.len(), "{meanings:?}");
        assert!(meanings.iter().all(|meaning| !meaning.is_empty()));
    }

    #[test]
    fn a_result_the_header_names_is_shown_with_its_name_and_meaning() {
        assert_eq!(
            result_text(0xBAD0_0005),
            "0xbad00005 (InvalidParameter: a parameter had the wrong value or type, or a required one was missing)"
        );
        assert_eq!(
            result_text(0xBAD0_0000),
            "0xbad00000 (Fail: a failure of no named kind)"
        );
        assert!(result_text(0xBAD0_0012).starts_with("0xbad00012 (NotImplemented: "));
    }

    #[test]
    fn a_result_the_header_does_not_name_is_shown_as_its_number() {
        // One past the header's last, a success and a number of another library's.
        for (result, shown) in [
            (0xBAD0_0013, "0xbad00013"),
            (1, "0x1"),
            (0x8007_000E, "0x8007000e"),
        ] {
            assert_eq!(result_name(result), None, "{shown}");
            assert_eq!(result_text(result), shown);
        }
    }

    #[test]
    fn a_feature_init_result_is_shown_as_the_result_code_it_is() {
        // 0xBAD0000B as NGX gives it, in a signed integer.
        let shown = init_result_text(Some(0xBAD0_000B_u32 as i32));
        assert!(
            shown.starts_with("0xbad0000b (UnableToInitializeFeature: "),
            "{shown}"
        );
        assert_eq!(init_result_text(Some(1)), "0x1");
        assert_eq!(init_result_text(None), "not given");
    }
}

// The core's exports (`nvsdk_ngx.h`; `__cdecl`, the Win64 convention).
type InitProjectId = unsafe extern "C" fn(
    project: *const u8,
    engine: i32,
    engine_version: *const u8,
    data_path: *const u16,
    device: *mut c_void,
    version: u32,
    info: *const CommonInfo,
) -> u32;
pub(crate) type GetParams = unsafe extern "C" fn(out: *mut *mut Params) -> u32;
pub(crate) type DestroyParams = unsafe extern "C" fn(params: *mut Params) -> u32;
pub(crate) type CreateFeature =
    unsafe extern "C" fn(list: *mut c_void, feature: i32, params: *mut Params, handle: *mut *mut c_void) -> u32;
pub(crate) type EvaluateFeature =
    unsafe extern "C" fn(list: *mut c_void, handle: *const c_void, params: *const Params, progress: *const c_void) -> u32;
pub(crate) type ReleaseFeature = unsafe extern "C" fn(handle: *mut c_void) -> u32;
type LogCallback = unsafe extern "C" fn(message: *const u8, level: u32, feature: i32);

/// `NVSDK_NGX_FeatureCommonInfo`.
#[repr(C)]
struct CommonInfo {
    paths: *const *const u16,
    path_count: u32,
    internal: *mut c_void,
    log: Option<LogCallback>,
    log_level: u32,
    other_sinks_off: bool,
}

/// `NVSDK_NGX_Parameter`: a C++ object, its virtual function table first.
#[repr(C)]
pub(crate) struct Params {
    vtable: *const usize,
}

/// Where each `Set` and `Get` overload of `NVSDK_NGX_Parameter` is in its
/// table. Declared: `Set` for u64, f32, f64, u32, i32, D3D11, D3D12,
/// pointer, the same eight `Get`, then `Reset`. MSVC places the overloads
/// of one name in reverse order of declaration; which layout the core has
/// is found at start ([`probe`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    set_u32: usize,
    set_i32: usize,
    set_f32: usize,
    set_d3d12: usize,
    set_pointer: usize,
    get_u32: usize,
    get_i32: usize,
    get_f32: usize,
    name: &'static str,
}

const LAYOUTS: [Layout; 2] = [
    Layout {
        set_u32: 4,
        set_i32: 3,
        set_f32: 6,
        set_d3d12: 1,
        set_pointer: 0,
        get_u32: 12,
        get_i32: 11,
        get_f32: 14,
        name: "overloads in reverse order",
    },
    Layout {
        set_u32: 3,
        set_i32: 4,
        set_f32: 1,
        set_d3d12: 6,
        set_pointer: 7,
        get_u32: 11,
        get_i32: 12,
        get_f32: 9,
        name: "overloads in declared order",
    },
];

/// A parameter map of NGX's and the layout of its table.
#[derive(Clone, Copy)]
pub(crate) struct Map {
    pub(crate) params: *mut Params,
    pub(crate) layout: Layout,
}

impl Map {
    fn slot(&self, index: usize) -> usize {
        // SAFETY: a live map from the core; its table has 17 entries and
        // every index here is below that.
        unsafe { (*self.params).vtable.add(index).read() }
    }

    pub(crate) fn set_u32(&self, name: &std::ffi::CStr, value: u32) {
        // SAFETY: the table's entry for this overload ([`Layout`]).
        let f: unsafe extern "C" fn(*mut Params, *const u8, u32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_u32)) };
        // SAFETY: a live map and a terminated name.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_i32(&self, name: &std::ffi::CStr, value: i32) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, i32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_i32)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_f32(&self, name: &std::ffi::CStr, value: f32) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, f32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_f32)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_resource(&self, name: &std::ffi::CStr, value: *mut c_void) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, *mut c_void) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_d3d12)) };
        // SAFETY: as `set_u32`; NGX holds no reference to the resource.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    /// A pointer the feature reads at its evaluation (a matrix): it must stay
    /// valid until then.
    pub(crate) fn set_pointer(&self, name: &std::ffi::CStr, value: *const c_void) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, *const c_void) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_pointer)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    /// A `Get` overload into eight bytes (wider than any of the kinds read).
    fn get(&self, index: usize, name: &std::ffi::CStr) -> Option<u64> {
        let mut out = 0u64;
        // SAFETY: the table's entry; every overload takes a pointer to at
        // most eight bytes.
        let f: unsafe extern "C" fn(*const Params, *const u8, *mut u64) -> u32 =
            unsafe { std::mem::transmute(self.slot(index)) };
        // SAFETY: a live map, a terminated name and eight writable bytes.
        let result = unsafe { f(self.params, name.as_ptr().cast(), &mut out) };
        succeeded(result).then_some(out)
    }

    pub(crate) fn get_i32(&self, name: &std::ffi::CStr) -> Option<i32> {
        self.get(self.layout.get_i32, name).map(|v| v as u32 as i32)
    }

    pub(crate) fn get_u32(&self, name: &std::ffi::CStr) -> Option<u32> {
        self.get(self.layout.get_u32, name).map(|v| v as u32)
    }
}

/// The core's functions and what init gave.
pub(crate) struct Ngx {
    pub(crate) capability: GetParams,
    pub(crate) allocate: GetParams,
    pub(crate) destroy: DestroyParams,
    pub(crate) create: CreateFeature,
    pub(crate) evaluate: EvaluateFeature,
    pub(crate) release: ReleaseFeature,
    pub(crate) layout: Layout,
    arch: crate::mfg::Arch,
    preset_override: Option<u32>,
    negate_jitter: bool,
    rr_available: bool,
    dlssd_major: u16,
}

// SAFETY: function pointers into the core, and plain values.
unsafe impl Send for Ngx {}
// SAFETY: as above; calls into NGX go under [`LOCK`].
unsafe impl Sync for Ngx {}

static NGX: OnceLock<Ngx> = OnceLock::new();

/// NGX, once [`prepare`] made it ready.
pub(crate) fn ngx() -> Option<&'static Ngx> {
    NGX.get()
}

/// Whether NGX reported `SuperSamplingDenoising.Available == 1` (`nvngx_dlssd.dll`).
pub(crate) fn rr_available() -> bool {
    NGX.get().is_some_and(|n| n.rr_available)
}

/// Major file version of `nvngx_dlssd.dll` (e.g. `310` for DLSS 4 `310.9.16.0`),
/// or `0` when no versioned `nvngx_dlssd.dll` was found.
pub(crate) fn dlssd_major() -> u16 {
    if let Some(ngx) = NGX.get() {
        return ngx.dlssd_major;
    }
    probe_dlssd_version(model_folder().as_deref()).map_or(0, |v| v[0])
}

/// NGX's calls are not thread-safe: every one goes under this.
static LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A UTF-16 string, terminated.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// The folders the registry names for NGX's core, in the order NVIDIA's
/// own loader reads them (`nvsdk_ngx_loader.h`): the driver's keys (a
/// driver installed into the driver store), then the older location, which
/// is the one Wine and Proton set. The loader's first source, a query of
/// the adapter for the same path, is not made.
fn core_folders() -> Vec<String> {
    [
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\Parameters\NGXCore", "NGXPath"),
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\NGXCore", "NGXPath"),
        (r"SOFTWARE\NVIDIA Corporation\Global\NGXCore", "FullPath"),
    ]
    .into_iter()
    .filter_map(|(key, value)| registry_text(key, value))
    .collect()
}

/// A text value under `HKEY_LOCAL_MACHINE`.
fn registry_text(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(key);
    let value = wide(value);
    let mut buffer = vec![0u16; 1024];
    let mut bytes = (buffer.len() * 2) as u32;
    // SAFETY: terminated strings and a buffer of `bytes` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

/// Loads NGX's core: from the registry's folders, else by name.
fn load_core() -> Result<(usize, String), String> {
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let mut tried = Vec::new();
    let named = core_folders().into_iter().map(|folder| format!(r"{}\_nvngx.dll", folder.trim_end_matches('\\')));
    for path in named.chain(["_nvngx.dll".to_owned(), "nvngx.dll".to_owned()]) {
        let w = wide(&path);
        // SAFETY: a terminated path.
        let module = unsafe { LoadLibraryW(w.as_ptr()) };
        if !module.is_null() {
            return Ok((module as usize, path));
        }
        tried.push(path);
    }
    Err(format!("no NGX core ({})", tried.join(", ")))
}

fn export(module: usize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: a loaded module and a terminated name.
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!("the NGX core has no {}", name.to_string_lossy())),
    }
}

/// The model folder (`REVIVE_DLSS_PATH`), `dlss\` beside `revive-runtime.exe`, or
/// `%LOCALAPPDATA%\ReVIve\sdk\dlss` (installed by `launcher-web`'s 1-click DLSS 4
/// SDK installer): NGX looks for its models there after the program's own folder.
pub(crate) fn model_folder() -> Option<String> {
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(std::path::Path::to_path_buf));
    resolve_model_folder(
        std::env::var("REVIVE_DLSS_PATH").ok(),
        exe_dir.as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
    )
}

fn resolve_model_folder(
    env_path: Option<String>,
    exe_dir: Option<&std::path::Path>,
    local_appdata: Option<&std::ffi::OsStr>,
) -> Option<String> {
    folder_of(env_path)
        .or_else(|| {
            exe_dir
                .map(|d| d.join("dlss"))
                .filter(|d| d.is_dir())
                .map(|d| d.display().to_string())
        })
        .or_else(|| {
            local_appdata
                .filter(|v| !v.to_string_lossy().trim().is_empty())
                .map(|d| std::path::PathBuf::from(d).join("ReVIve").join("sdk").join("dlss"))
                .filter(|d| d.is_dir())
                .map(|d| d.display().to_string())
        })
}

/// The folder a variable of the value `value` names: none where it is not
/// set, empty or blank.
fn folder_of(value: Option<String>) -> Option<String> {
    value.filter(|folder| !folder.trim().is_empty())
}

/// Locates the file range of the PE `.rsrc` data directory (`IMAGE_DIRECTORY_ENTRY_RESOURCE = 2`)
/// within `header` (the leading bytes of a PE32 or PE32+ image).
fn pe_resource_file_range(header: &[u8]) -> Option<(u64, usize)> {
    let u16_at = |off: usize| Some(u16::from_le_bytes(header.get(off..off + 2)?.try_into().ok()?));
    let u32_at = |off: usize| Some(u32::from_le_bytes(header.get(off..off + 4)?.try_into().ok()?));
    if u16_at(0)? != 0x5A4D {
        return None;
    }
    let pe = u32_at(0x3C)? as usize;
    if header.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let coff = pe.checked_add(4)?;
    let num_sections = usize::from(u16_at(coff + 2)?);
    let opt_size = usize::from(u16_at(coff + 16)?);
    let opt = coff.checked_add(20)?;
    if opt_size < 24 {
        return None;
    }
    let (num_rva_off, dd_off) = match u16_at(opt)? {
        0x010B => (opt.checked_add(92)?, opt.checked_add(96)?),
        0x020B => (opt.checked_add(108)?, opt.checked_add(112)?),
        _ => return None,
    };
    if dd_off.checked_add(24)? > opt.checked_add(opt_size)? || u32_at(num_rva_off)? <= 2 {
        return None;
    }
    let rsrc_rva = u32_at(dd_off + 16)?;
    let rsrc_size = u32_at(dd_off + 20)?;
    if rsrc_rva == 0 || rsrc_size == 0 {
        return None;
    }
    let sections = opt.checked_add(opt_size)?;
    for i in 0..num_sections {
        let s = sections.checked_add(i.checked_mul(40)?)?;
        let virt_size = u32_at(s + 8)?;
        let virt_addr = u32_at(s + 12)?;
        let raw_size = u32_at(s + 16)?;
        let raw_ptr = u32_at(s + 20)?;
        let span = virt_size.max(raw_size);
        if rsrc_rva >= virt_addr && rsrc_rva < virt_addr.saturating_add(span) {
            let delta = rsrc_rva - virt_addr;
            if delta >= raw_size {
                return None;
            }
            let avail = (raw_size - delta).min(rsrc_size) as usize;
            return Some((u64::from(raw_ptr) + u64::from(delta), avail));
        }
    }
    None
}

/// Scans `slice` for a `VS_FIXEDFILEINFO` block (`dwSignature == 0xFEEF04BD` and
/// `dwStrucVersion == 0x00010000`) and returns `[major, minor, build, revision]`.
fn scan_vs_fixed_file_info(slice: &[u8]) -> Option<[u16; 4]> {
    const MARKER: [u8; 8] = [0xBD, 0x04, 0xEF, 0xFE, 0x00, 0x00, 0x01, 0x00];
    let at = slice.windows(MARKER.len()).position(|w| w == MARKER)?;
    let ms = u32::from_le_bytes(slice.get(at + 8..at + 12)?.try_into().ok()?);
    let ls = u32::from_le_bytes(slice.get(at + 12..at + 16)?.try_into().ok()?);
    Some([(ms >> 16) as u16, ms as u16, (ls >> 16) as u16, ls as u16])
}

/// Extracts `VS_FIXEDFILEINFO` file version `[major, minor, build, revision]` from a PE
/// byte buffer (or synthetic resource slice), scoping to `.rsrc` when valid PE headers exist.
fn pe_file_version_bytes(bytes: &[u8]) -> Option<[u16; 4]> {
    if let Some((offset, size)) = pe_resource_file_range(bytes)
        && let Ok(start) = usize::try_from(offset)
        && let Some(rsrc) = start.checked_add(size).and_then(|end| bytes.get(start..end))
        && let Some(ver) = scan_vs_fixed_file_info(rsrc)
    {
        return Some(ver);
    }
    scan_vs_fixed_file_info(bytes)
}

/// Reads `VS_FIXEDFILEINFO` file version from a DLL on disk without mapping the entire
/// multi-megabyte NGX model binary when its `.rsrc` directory is reachable via PE headers.
fn pe_file_version_path(path: &std::path::Path) -> Option<[u16; 4]> {
    use std::io::{Read, Seek, SeekFrom};
    const MAX_RSRC_READ: usize = 8 * 1024 * 1024;
    const MAX_FALLBACK_READ: u64 = 128 * 1024 * 1024;
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 4096];
    let n = file.read(&mut header).ok()?;
    if let Some((offset, size)) = pe_resource_file_range(&header[..n])
        && size <= MAX_RSRC_READ
        && file.seek(SeekFrom::Start(offset)).is_ok()
    {
        let mut rsrc = vec![0u8; size];
        if file.read_exact(&mut rsrc).is_ok()
            && let Some(ver) = scan_vs_fixed_file_info(&rsrc)
        {
            return Some(ver);
        }
    }
    let len = file.metadata().ok()?.len();
    if len > MAX_FALLBACK_READ {
        return None;
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut all = Vec::with_capacity(len as usize);
    file.read_to_end(&mut all).ok()?;
    pe_file_version_bytes(&all)
}

/// Probes `nvngx_dlssd.dll`'s `VS_FIXEDFILEINFO` version: first from any loaded
/// `nvngx_dlssd.dll` module in this process, else from `model` or the executable's folder.
fn probe_dlssd_version(model: Option<&str>) -> Option<[u16; 4]> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    const DLL: &str = "nvngx_dlssd.dll";
    let name = wide(DLL);
    // SAFETY: terminated UTF-16 module name.
    let module = unsafe { GetModuleHandleW(name.as_ptr()) };
    if !module.is_null() {
        let mut buf = [0u16; 1024];
        // SAFETY: valid module handle and writable UTF-16 buffer of `buf.len()` code units.
        let len = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if let Some(slice) = buf.get(..len).filter(|s| !s.is_empty() && s.len() < buf.len()) {
            let loaded_path = std::path::PathBuf::from(std::ffi::OsString::from_wide(slice));
            if let Some(v) = pe_file_version_path(&loaded_path) {
                return Some(v);
            }
        }
    }
    if let Some(folder) = model {
        let candidate = std::path::Path::new(folder).join(DLL);
        if let Some(v) = pe_file_version_path(&candidate) {
            return Some(v);
        }
    }
    let exe_candidate = std::env::current_exe().ok()?.parent()?.join(DLL);
    pe_file_version_path(&exe_candidate)
}

#[cfg(test)]
#[test]
fn a_variable_that_is_unset_empty_or_blank_names_no_folder() {
    for value in [None, Some(""), Some("  "), Some("\t")] {
        assert_eq!(folder_of(value.map(str::to_owned)), None, "{value:?}");
    }
    let named = Some(r"C:\ReVIve\bin\dlss".to_owned());
    assert_eq!(folder_of(named.clone()), named);
}

/// NGX's own log lines (`REVIVE_DLSS_LOG=1`).
unsafe extern "C" fn ngx_log(message: *const u8, _level: u32, _feature: i32) {
    if message.is_null() {
        return;
    }
    // SAFETY: NGX passes a terminated string, valid for the call.
    let text = unsafe { std::ffi::CStr::from_ptr(message.cast()) };
    // This callback is registered only when REVIVE_DLSS_LOG=1. Keep it at INFO
    // so an opt-in NGX capture is available in ordinary release builds too;
    // the release logging cap intentionally filters DEBUG events.
    tracing::info!(
        "NGX: the library says: {}",
        text.to_string_lossy().trim_end()
    );
}

/// Which layout the core's parameter maps have: an integer and a float set
/// and read back on a map of its own. None if neither layout reads them.
fn probe(allocate: GetParams, destroy: DestroyParams) -> Option<Layout> {
    for layout in LAYOUTS {
        let mut params = std::ptr::null_mut();
        // SAFETY: the core's export; it writes the map's pointer.
        if !succeeded(unsafe { allocate(&mut params) }) || params.is_null() {
            return None;
        }
        let map = Map { params, layout };
        map.set_u32(c"ReVIve.probe.u32", 0x1234_5678);
        map.set_f32(c"ReVIve.probe.f32", 2.5);
        let whole = map.get_u32(c"ReVIve.probe.u32") == Some(0x1234_5678)
            && map.get(layout.get_f32, c"ReVIve.probe.f32").map(|v| v as u32) == Some(2.5f32.to_bits());
        // SAFETY: a map from `allocate`.
        unsafe { destroy(params) };
        if whole {
            return Some(layout);
        }
    }
    None
}

/// The preset NGX is asked when `REVIVE_DLSS_PRESET` names none: K before
/// Ada, M from Ada on and on any other adapter (ported from
/// `larpcity/larp#6611`, GPL-3.0-or-later).
fn default_preset(arch: crate::mfg::Arch) -> u32 {
    use crate::mfg::Arch;
    match arch {
        Arch::AmpereTuring => PRESET_K,
        Arch::Ada | Arch::Blackwell | Arch::Other => PRESET_M,
    }
}

/// Official NVIDIA DLSS 4.5 / 310.5.3 per-mode Transformer preset assignment
/// (`nvsdk_ngx_defs.h`):
/// - On Ada/Blackwell (FP8 Tensor Cores): Preset K (11) for DLAA, UltraQuality,
///   Quality, and Balanced; Preset M (13) for Performance; Preset L (12) for
///   UltraPerformance.
/// - On Turing/Ampere (no FP8 Tensor Cores): Preset K (11) for all modes.
/// - Explicit `REVIVE_DLSS_PRESET` overrides every mode hint.
fn mode_presets(arch: crate::mfg::Arch, preset_override: Option<u32>) -> [(&'static std::ffi::CStr, u32); 6] {
    if let Some(p) = preset_override {
        return [
            (c"DLSS.Hint.Render.Preset.DLAA", p),
            (c"DLSS.Hint.Render.Preset.Quality", p),
            (c"DLSS.Hint.Render.Preset.Balanced", p),
            (c"DLSS.Hint.Render.Preset.Performance", p),
            (c"DLSS.Hint.Render.Preset.UltraPerformance", p),
            (c"DLSS.Hint.Render.Preset.UltraQuality", p),
        ];
    }
    let (perf, ultra_perf) = match arch {
        crate::mfg::Arch::AmpereTuring => (PRESET_K, PRESET_K),
        crate::mfg::Arch::Ada | crate::mfg::Arch::Blackwell | crate::mfg::Arch::Other => (PRESET_M, PRESET_L),
    };
    [
        (c"DLSS.Hint.Render.Preset.DLAA", PRESET_K),
        (c"DLSS.Hint.Render.Preset.Quality", PRESET_K),
        (c"DLSS.Hint.Render.Preset.Balanced", PRESET_K),
        (c"DLSS.Hint.Render.Preset.Performance", perf),
        (c"DLSS.Hint.Render.Preset.UltraPerformance", ultra_perf),
        (c"DLSS.Hint.Render.Preset.UltraQuality", PRESET_K),
    ]
}

/// The preset hints a feature is made with: Ray Reconstruction's own where
/// `rr_preset` is given, else Super Resolution's ([`mode_presets`]).
///
/// The two features read hints of different names (`nvsdk_ngx_defs_dlssd.h`
/// and `nvsdk_ngx_defs.h`): under Super Resolution's names, Ray
/// Reconstruction ignores `REVIVE_RR_PRESET` and uses its library's default.
fn preset_hints(
    arch: crate::mfg::Arch,
    preset_override: Option<u32>,
    rr_preset: Option<u32>,
) -> [(&'static std::ffi::CStr, u32); 6] {
    let Some(p) = rr_preset else { return mode_presets(arch, preset_override) };
    [
        (c"RayReconstruction.Hint.Render.Preset.DLAA", p),
        (c"RayReconstruction.Hint.Render.Preset.Quality", p),
        (c"RayReconstruction.Hint.Render.Preset.Balanced", p),
        (c"RayReconstruction.Hint.Render.Preset.Performance", p),
        (c"RayReconstruction.Hint.Render.Preset.UltraPerformance", p),
        (c"RayReconstruction.Hint.Render.Preset.UltraQuality", p),
    ]
}

/// The settings' Super Resolution model (0: by card and mode).
static ASKED_PRESET: AtomicU32 = AtomicU32::new(0);

/// Asks for a Super Resolution model (`None`: by card and mode), taken at the next dispatch,
/// which makes the feature anew if it was made with another.
pub fn ask_preset(preset: Option<u32>) {
    ASKED_PRESET.store(preset.unwrap_or(0), Relaxed);
}

/// What `REVIVE_DLSS_PRESET` names as a preset number; `None` for nothing, or nothing known.
pub fn named_preset(raw: &str) -> Option<u32> {
    (!raw.trim().is_empty()).then(|| parse_preset(Some(raw), 0).ok()).flatten()
}

/// The preset every mode is asked with: the variable's, else the settings' (`dlss_model`).
fn chosen_preset(named: Option<u32>, asked: u32) -> Option<u32> {
    named.or((asked != 0).then_some(asked))
}

/// Whether DLSS is what upscales as the settings stand: chosen, or the default's pick.
pub fn in_use() -> bool {
    resolve_upscaler(effective_asked_upscaler(), ready).0 == DLSS
}

fn preset_for_quality(arch: crate::mfg::Arch, preset_override: Option<u32>, quality: i32) -> u32 {
    if let Some(p) = preset_override {
        return p;
    }
    match (arch, quality) {
        (crate::mfg::Arch::AmpereTuring, _) => PRESET_K,
        (_, 0) => PRESET_M,
        (_, 3) => PRESET_L,
        _ => PRESET_K,
    }
}

/// The preset asked (`REVIVE_DLSS_PRESET`: a letter or the number), else
/// `default`, and whether `REVIVE_DLSS_PRESET` named it. Read once, at NGX's
/// start: a value it does not know is said once.
fn preset(default: u32) -> (u32, bool) {
    let value = std::env::var("REVIVE_DLSS_PRESET").ok();
    let named = value.as_deref().is_some_and(|v| !v.trim().is_empty());
    match parse_preset(value.as_deref(), default) {
        Ok(preset) => (preset, named),
        Err(v) => {
            tracing::warn!(
                "REVIVE_DLSS_PRESET=\"{v}\" is no preset NGX has (A to O, or 0 to 15): \
                 preset {} is asked",
                preset_name(default)
            );
            (default, false)
        }
    }
}

/// `REVIVE_DLSS_PRESET`'s value as NGX's preset number: `A`..`O` are 1..15,
/// and a number is taken as it is if NGX has it (0, its default, to 15).
/// Unset or blank is `default`; anything else is the trimmed value, refused.
fn parse_preset(value: Option<&str>, default: u32) -> Result<u32, &str> {
    let v = value.unwrap_or("").trim();
    if v.is_empty() {
        return Ok(default);
    }
    match v.parse::<u32>() {
        Ok(n @ 0..=15) => Ok(n),
        Ok(_) => Err(v),
        Err(_) => match v.as_bytes() {
            [c] if c.is_ascii_alphabetic() => {
                let upper = c.to_ascii_uppercase();
                if (b'A'..=b'O').contains(&upper) {
                    Ok(u32::from(upper - b'A') + 1)
                } else {
                    Err(v)
                }
            }
            _ => Err(v),
        },
    }
}

fn preset_name(preset: u32) -> String {
    match preset {
        1..=15 => char::from(b'A' + (preset - 1) as u8).to_string(),
        n => n.to_string(),
    }
}

/// Makes NGX ready on the host device, before the title runs: loads the
/// core, initialises it with a project identifier, asks whether DLSS is
/// there and checks the parameter maps' layout. Ok: the line to print;
/// Err: why DLSS is not used.
pub fn prepare() -> Result<String, String> {
    let _zone = vx_tracy::zone!("upscaler: prepare");
    let host = crate::host::host().ok_or("no host D3D12 device")?;
    let (module, core) = load_core()?;
    let init = export(module, c"NVSDK_NGX_D3D12_Init_ProjectID")?;
    let get_capability = export(module, c"NVSDK_NGX_D3D12_GetCapabilityParameters")?;
    let allocate = export(module, c"NVSDK_NGX_D3D12_AllocateParameters")?;
    let destroy = export(module, c"NVSDK_NGX_D3D12_DestroyParameters")?;
    let create = export(module, c"NVSDK_NGX_D3D12_CreateFeature")?;
    let evaluate = export(module, c"NVSDK_NGX_D3D12_EvaluateFeature")?;
    let release = export(module, c"NVSDK_NGX_D3D12_ReleaseFeature")?;
    // SAFETY: the core's exports, of these signatures (`nvsdk_ngx.h`).
    let (init, get_capability, allocate, destroy, create, evaluate, release): (
        InitProjectId,
        GetParams,
        GetParams,
        DestroyParams,
        CreateFeature,
        EvaluateFeature,
        ReleaseFeature,
    ) = unsafe {
        (
            std::mem::transmute::<usize, InitProjectId>(init),
            std::mem::transmute::<usize, GetParams>(get_capability),
            std::mem::transmute::<usize, GetParams>(allocate),
            std::mem::transmute::<usize, DestroyParams>(destroy),
            std::mem::transmute::<usize, CreateFeature>(create),
            std::mem::transmute::<usize, EvaluateFeature>(evaluate),
            std::mem::transmute::<usize, ReleaseFeature>(release),
        )
    };
    // The model's folder, searched after the program's own (or `dlss\` beside `revive-runtime.exe`).
    let model = model_folder();
    // Kept for the run: NGX may look in the folder after init returns.
    let paths: &'static [*const u16] = Box::leak(
        model.as_deref().map(|p| Box::leak(wide(p).into_boxed_slice()).as_ptr()).into_iter().collect(),
    );
    let log = std::env::var_os("REVIVE_DLSS_LOG").is_some_and(|v| v == "1");
    let info: &'static CommonInfo = Box::leak(Box::new(CommonInfo {
        paths: if paths.is_empty() { std::ptr::null() } else { paths.as_ptr() },
        path_count: paths.len() as u32,
        internal: std::ptr::null_mut(),
        log: log.then_some(ngx_log as LogCallback),
        log_level: u32::from(log),
        other_sinks_off: false,
    }));
    // NGX writes its own files (logs) under this folder.
    let data = wide(&std::env::temp_dir().to_string_lossy());
    // A project identifier of ours (GUID form), engine "custom".
    const PROJECT: &std::ffi::CStr = c"6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10";
    // SAFETY: the export, with terminated strings, the live host device and
    // an information block that outlives the call.
    let result = unsafe {
        init(
            PROJECT.as_ptr().cast(),
            NGX_ENGINE_CUSTOM,
            c"1.0".as_ptr().cast(),
            data.as_ptr(),
            host.device.as_raw(),
            NGX_VERSION_API,
            info,
        )
    };
    if !succeeded(result) {
        return Err(format!(
            "NGX init refused ({}; core {core})",
            result_text(result)
        ));
    }
    let layout = probe(allocate, destroy).ok_or("NGX's parameter maps have neither known layout")?;
    let mut caps = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { get_capability(&mut caps) };
    if !succeeded(result) || caps.is_null() {
        return Err(format!(
            "NGX gave no capability parameters ({})",
            result_text(result)
        ));
    }
    let map = Map { params: caps, layout };
    let available = map.get_i32(c"SuperSampling.Available");
    let old_driver = map.get_i32(c"SuperSampling.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"SuperSampling.FeatureInitResult");
    let rr_available = map.get_i32(c"SuperSamplingDenoising.Available") == Some(1);
    // SAFETY: a map from `get_capability`, which the caller destroys.
    unsafe { destroy(caps) };
    if old_driver.is_some_and(|v| v != 0) {
        return Err("DLSS needs a newer driver".to_owned());
    }
    if available != Some(1) {
        return Err(format!(
            "DLSS is not available (SuperSampling.Available {available:?}, FeatureInitResult {}; \
             model folder {})",
            init_result_text(init_result),
            model.as_deref().unwrap_or("none: REVIVE_DLSS_PATH unset")
        ));
    }
    let arch = crate::mfg::arch();
    let (preset, named) = preset(default_preset(arch));
    let preset_override = named.then_some(preset);
    let preset_desc = if let Some(p) = preset_override {
        format!("preset {} (REVIVE_DLSS_PRESET)", preset_name(p))
    } else if arch == crate::mfg::Arch::AmpereTuring {
        "preset K (default for RTX 20/30)".to_owned()
    } else {
        "presets K/M/L (DLAA-Balanced K, Perf M, UltraPerf L)".to_owned()
    };
    let negate_jitter = parse_negate_jitter(std::env::var("REVIVE_DLSS_JITTER").ok().as_deref());
    let dlssd_version = probe_dlssd_version(model.as_deref());
    let dlssd_major = dlssd_version.map_or(0, |v| v[0]);
    let _ = NGX.set(Ngx {
        capability: get_capability,
        allocate,
        destroy,
        create,
        evaluate,
        release,
        layout,
        arch,
        preset_override,
        negate_jitter,
        rr_available,
        dlssd_major,
    });
    let rr_note = match (rr_available, dlssd_version) {
        (true, _) if crate::rt::explicitly_off() => ", Ray Reconstruction idle (RT off)".to_owned(),
        (true, Some([maj, min, bld, rev])) => {
            format!(", Ray Reconstruction ready (nvngx_dlssd v{maj}.{min}.{bld}.{rev})")
        }
        (true, None) => ", Ray Reconstruction ready".to_owned(),
        (false, _) => String::new(),
    };
    Ok(format!(
        "NGX core {core}, model folder {}, {preset_desc}, parameter maps with {}{rr_note}{}",
        model.as_deref().unwrap_or("none (the program's own)"),
        layout.name,
        if negate_jitter { ", jitter negated (REVIVE_DLSS_JITTER=negate)" } else { "" }
    ))
}

/// `REVIVE_DLSS_JITTER=negate`, as [`vx_core::switch::word`] reads it.
fn parse_negate_jitter(value: Option<&str>) -> bool {
    let value = value.map(std::ffi::OsStr::new);
    vx_core::switch::word_in("REVIVE_DLSS_JITTER", value, &["negate"]).is_some()
}

/// The title's mode pick went through the detour: `picked` is what the
/// title's function gave, `answered` what the title is told.
pub fn mode_picked(picked: u32, answered: u32) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if picked != answered && !SAID.swap(true, Relaxed) {
        tracing::debug!(picked, answered, "upscaler: the title's mode pick answered with FidelityFX in place of its own, run by DLSS or FSR");
    }
    FORCED.fetch_add(u64::from(picked != answered), Relaxed);
}

/// A DLSS Super Resolution or Ray Reconstruction feature and the parameter map
/// it is evaluated with. Released when the last share goes: the context's, and
/// each host list's that evaluated it (`HostList::hold`), let go once it has run.
struct Feature {
    handle: usize,
    params: usize,
    history: History,
    /// Render and output size it was made for.
    render: [u32; 2],
    output: [u32; 2],
    quality: i32,
    /// Made to find the exposure itself (the context's flag, or a dispatch
    /// without an exposure texture).
    auto_exposure: bool,
    /// `None`: Super Resolution; `Some(packed)`: Ray Reconstruction with
    /// packed (`true`) or separate (`false`) roughness.
    packed: Option<bool>,
    /// The model it was made with ([`FeatureRequest::preset`]).
    preset: u32,
}

/// Only the dispatch following a successful evaluation can reproject from
/// this feature's history. The title's motion vectors span one frame.
#[derive(Default)]
struct History {
    /// Context dispatches start at one. Zero means the feature has no history.
    next_dispatch: AtomicU64,
}

impl History {
    /// Called under the NGX lock, together with the evaluation.
    fn needs_reset(&self, dispatch: u64, title_reset: bool) -> bool {
        title_reset || self.next_dispatch.load(Relaxed) != dispatch
    }

    /// Whether the feature has a history that `dispatch` does not follow:
    /// one or more dispatches since its last evaluation never reached NGX.
    fn skipped(&self, dispatch: u64) -> bool {
        let next = self.next_dispatch.load(Relaxed);
        next != 0 && next != dispatch
    }

    fn evaluated(&self, dispatch: u64, result: u32) {
        self.next_dispatch.store(if succeeded(result) { dispatch.wrapping_add(1) } else { 0 }, Relaxed);
    }
}

impl Drop for Feature {
    fn drop(&mut self) {
        let Some(ngx) = NGX.get() else { return };
        let _held = lock();
        // SAFETY: a handle and a map from the core, used by nothing that is
        // still to run (every list that evaluated it held a share).
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = %result_text(result), "DLSS: a feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
        RELEASED.fetch_add(1, Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FeatureRequest {
    render: [u32; 2],
    output: [u32; 2],
    quality: i32,
    auto_exposure: bool,
    packed: Option<bool>,
    /// The models asked: Super Resolution's (`None`: by card and mode) and Ray Reconstruction's.
    sr_preset: Option<u32>,
    rr_preset: u32,
}

impl FeatureRequest {
    /// The model that the feature this asks for is made with on a card of `arch`: the one by card
    /// and mode where none is asked, so that asking for that very one makes no feature anew.
    fn preset(&self, arch: crate::mfg::Arch) -> u32 {
        if self.packed.is_some() { self.rr_preset } else { preset_for_quality(arch, self.sr_preset, self.quality) }
    }
}

struct FeatureSlot<T = Feature> {
    feature: Option<Arc<T>>,
    /// A refused creation is only retried with a different request.
    refused: Option<FeatureRequest>,
}

impl<T> Default for FeatureSlot<T> {
    fn default() -> Self {
        Self { feature: None, refused: None }
    }
}

impl<T> FeatureSlot<T> {
    fn install_standby(&mut self, standby: &Option<Arc<T>>) {
        debug_assert!(self.feature.is_none());
        self.feature.clone_from(standby);
    }
}

/// A context the title made.
struct Context {
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    feature: Mutex<FeatureSlot>,
    rr_feature: Mutex<FeatureSlot>,
    camera_cut: Mutex<crate::dlssfg::CameraCutTracker>,
    /// Includes dispatches for which the title's list or inputs were unavailable.
    dispatches: AtomicU64,
    /// Dispatches in a row that Ray Reconstruction drew ([`spare_sr_goes`]).
    rr_run: AtomicU64,
    /// Made for FSR or DittoSR: the runtime's side ([`crate::fsr`]); none otherwise.
    fsr: Option<crate::fsr::Context>,
    /// Made for Intel XeSS: the runtime's side ([`crate::xess`]); none otherwise.
    xess: Option<crate::xess::Context>,
}

/// Notes a camera view-mode toggle so the next upscaler dispatch resets
/// temporal history across all upscalers and frame generators.
pub fn note_view_mode_toggle() {
    crate::dlssfg::note_view_mode_toggle();
}

/// Since the start: features made and released, the detour's answers that
/// were not the title's.
static CREATED: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);
static FORCED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: evaluations, failed evaluations or creations,
/// resets asked, dispatches with nothing recorded (no host list or
/// resource), dispatches without an exposure texture, queries by type
/// (phase count, jitter, memory, other), and descriptions not known.
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static NO_EXPOSURE: AtomicU64 = AtomicU64::new(0);
static QUERIES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The last dispatch's render and output size.
static SIZES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// The jitter passed since the last report: x and y, least and most.
static JITTER: Mutex<Option<[f32; 4]>> = Mutex::new(None);
/// Diagnostics: the pre-exposure passed since the last report, least and
/// most, and how many were not finite.
#[cfg(feature = "diagnostics")]
static PRE_EXPOSURE: Mutex<Option<([f32; 2], u64)>> = Mutex::new(None);

/// Diagnostics: what a dispatch asks, as far as it stays the same from
/// frame to frame: the five resources (colour, depth, motion vectors,
/// exposure, output), the render and output sizes, a reset, and whether
/// the pre-exposure and the frame's time are finite and above 0.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Asked {
    resources: [usize; 5],
    sizes: [u32; 4],
    reset: bool,
    sound: [bool; 2],
}

/// Diagnostics: a line at each dispatch that asks something other than the
/// one before it ([`Asked`]), the first 200: the log then has the frame at
/// which the title changed a resource, asked a reset or passed a value no
/// evaluation can use (a picture that goes black and stays so after a
/// change of scene is one of these, or is not the upscaler's).
#[cfg(feature = "diagnostics")]
fn asked(now: Asked, pre_exposure: f32, frame_ms: f32) {
    static LAST: Mutex<Option<Asked>> = Mutex::new(None);
    static SAID: AtomicU64 = AtomicU64::new(0);
    {
        let mut p = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner());
        let p = p.get_or_insert(([f32::MAX, f32::MIN], 0));
        if pre_exposure.is_finite() {
            p.0 = [p.0[0].min(pre_exposure), p.0[1].max(pre_exposure)];
        } else {
            p.1 += 1;
        }
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last == Some(now) {
        return;
    }
    let first = last.is_none();
    *last = Some(now);
    drop(last);
    if first || SAID.fetch_add(1, Relaxed) >= 200 {
        return;
    }
    let [colour, depth, vectors, exposure, output] = now.resources;
    tracing::debug!(
        frame = crate::frame::current(),
        colour = format_args!("{colour:#x}"),
        depth = format_args!("{depth:#x}"),
        motion_vectors = format_args!("{vectors:#x}"),
        exposure = format_args!("{exposure:#x}"),
        output = format_args!("{output:#x}"),
        render = format_args!("{}x{}", now.sizes[0], now.sizes[1]),
        upscale = format_args!("{}x{}", now.sizes[2], now.sizes[3]),
        reset = now.reset,
        pre_exposure,
        frame_ms,
        "upscaler: a dispatch asks other than the one before it"
    );
}

fn header_type(desc: *const u8) -> u64 {
    // SAFETY: the title passes a description, its type first.
    unsafe { desc.cast::<u64>().read_unaligned() }
}

fn read<T: Copy>(desc: *const u8, offset: usize) -> T {
    // SAFETY: a field of the description the title passed, by the layout
    // of `ffx_upscale.h`.
    unsafe { desc.add(offset).cast::<T>().read_unaligned() }
}

/// `ffxCreateContext(context, description, allocator)`: a context for the
/// upscaler taken ([`upscaler_of`]), fixed for its life; with the title's
/// own taken (the title took the FidelityFX path itself), for the default.
/// A context is written whatever the runtime answered: the title does not
/// test the result (`gctx_ffx_fsr_create_context_q`).
pub extern "system" fn create_context(context: *mut *mut c_void, desc: *const u8, _alloc: *const c_void) -> u32 {
    let _zone = vx_tracy::zone!("upscaler: create context");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != CREATE_UPSCALE {
        once_unknown("create", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    let upscaler = match upscaler_of(taken()) {
        OWN => [DLSS, FSR, DITTO, XESS].into_iter().find(|&u| ready(u)).unwrap_or(DLSS),
        u => u,
    };
    let (fsr, xess, code) = match upscaler {
        FSR | DITTO => {
            let library = if upscaler == DITTO { crate::ffx::Library::Ditto } else { crate::ffx::Library::Amd };
            let (fsr, code) = crate::fsr::create(library, desc);
            (Some(fsr), None, code)
        }
        XESS => {
            let (xess, code) = crate::xess::create(desc);
            (None, Some(xess), code)
        }
        _ => (None, None, FFX_OK),
    };
    let ctx = Context {
        flags: read(desc, 0x10),
        max_render: [read(desc, 0x14), read(desc, 0x18)],
        max_upscale: [read(desc, 0x1C), read(desc, 0x20)],
        feature: Mutex::new(FeatureSlot::default()),
        rr_feature: Mutex::new(FeatureSlot::default()),
        camera_cut: Mutex::new(crate::dlssfg::CameraCutTracker::default()),
        dispatches: AtomicU64::new(0),
        rr_run: AtomicU64::new(0),
        fsr,
        xess,
    };
    tracing::info!(
        upscaler = name(upscaler),
        flags = format_args!("{:#x}", ctx.flags),
        hdr = ctx.flags & FFX_HDR != 0,
        depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0,
        auto_exposure = ctx.flags & FFX_AUTO_EXPOSURE != 0,
        max_render = format_args!("{}x{}", ctx.max_render[0], ctx.max_render[1]),
        max_upscale = format_args!("{}x{}", ctx.max_upscale[0], ctx.max_upscale[1]),
        "upscaler: the title made its FidelityFX context"
    );
    // SAFETY: the title's slot for the context.
    unsafe { context.write(Box::into_raw(Box::new(ctx)).cast()) };
    code
}

/// `ffxDestroyContext(context, allocator)`.
pub extern "system" fn destroy_context(context: *mut *mut c_void, _alloc: *const c_void) -> u32 {
    if context.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`; the title destroys it once.
    let ctx = unsafe { Box::from_raw(ctx.cast::<Context>()) };
    if ctx.fsr.is_some() || ctx.xess.is_some() {
        crate::mochi::reset();
    }
    drop(ctx);
    // SAFETY: the title's slot.
    unsafe { context.write(std::ptr::null_mut()) };
    tracing::debug!("upscaler: the title destroyed its FidelityFX context");
    FFX_OK
}

/// FSR's Halton number (`ffx_fsr3upscaler.cpp` `halton`).
fn halton(index: i32, base: i32) -> f32 {
    let (mut f, mut result) = (1.0f32, 0.0f32);
    let mut current = index;
    while current > 0 {
        f /= base as f32;
        result += f * (current % base) as f32;
        current = (current as f32 / base as f32).floor() as i32;
    }
    result
}

/// `ffxQuery(context, description)`: on an FSR context the runtime's
/// answer ([`crate::fsr::query`]), else answered here.
pub extern "system" fn query(context: *mut *mut c_void, desc: *mut u8) -> u32 {
    if desc.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = if context.is_null() { std::ptr::null_mut() } else { unsafe { context.read() } };
    if !ctx.is_null() {
        // SAFETY: made by `create_context`, alive until the title destroys
        // it.
        let ctx = unsafe { &*ctx.cast::<Context>() };
        if let Some(fsr) = &ctx.fsr
            && let Some(code) = crate::fsr::query(fsr, desc)
        {
            let i = match header_type(desc) {
                QUERY_PHASE_COUNT => 0,
                QUERY_JITTER_OFFSET => 1,
                _ => 2,
            };
            QUERIES[i].fetch_add(1, Relaxed);
            return code;
        }
    }
    let desc = desc.cast_const();
    match header_type(desc) {
        QUERY_PHASE_COUNT => {
            QUERIES[0].fetch_add(1, Relaxed);
            let render: u32 = read(desc, 0x10);
            let display: u32 = read(desc, 0x14);
            let out: *mut i32 = read(desc, 0x18);
            if render == 0 || out.is_null() {
                return FFX_PARAMETER;
            }
            // As FSR: 8 times the ratio of pixel areas.
            let count = (8.0f32 * (display as f32 / render as f32).powf(2.0)) as i32;
            // SAFETY: the title's out pointer.
            unsafe { out.write(count) };
            FFX_OK
        }
        QUERY_JITTER_OFFSET => {
            QUERIES[1].fetch_add(1, Relaxed);
            let index: i32 = read(desc, 0x10);
            let count: i32 = read(desc, 0x14);
            let (x, y): (*mut f32, *mut f32) = (read(desc, 0x18), read(desc, 0x20));
            if count <= 0 || x.is_null() || y.is_null() {
                return FFX_PARAMETER;
            }
            let i = index.rem_euclid(count) + 1;
            // SAFETY: the title's out pointers.
            unsafe {
                x.write(halton(i, 2) - 0.5);
                y.write(halton(i, 3) - 0.5);
            }
            FFX_OK
        }
        QUERY_GPU_MEMORY => {
            QUERIES[2].fetch_add(1, Relaxed);
            let out: *mut u64 = read(desc, 0x10);
            if out.is_null() {
                return FFX_PARAMETER;
            }
            // SAFETY: `FfxApiEffectMemoryUsage`: total, aliasable.
            unsafe {
                out.write_unaligned(0);
                out.add(1).write_unaligned(0);
            }
            FFX_OK
        }
        other => {
            QUERIES[3].fetch_add(1, Relaxed);
            once_unknown("query", other);
            FFX_UNKNOWN_DESCTYPE
        }
    }
}

fn once_unknown(call: &str, kind: u64) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!(call, kind = format_args!("{kind:#x}"), "DLSS: a FidelityFX description of a kind not answered (said once)");
    }
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result = %result_text(result),
            "DLSS: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// The perf-quality value for a render-to-output ratio. A size on the
/// title's grid ([`GRID`]) lies a little to either side of its mode's
/// ratio.
fn perf_quality(ratio: f32) -> i32 {
    match ratio {
        r if r >= 0.98 => 5,  // DLAA
        r if r >= 0.65 => 2,  // MaxQuality (0.667)
        r if r >= 0.57 => 1,  // Balanced (0.58)
        r if r >= 0.49 => 0,  // MaxPerf (0.5)
        _ => 3,               // UltraPerformance (0.333)
    }
}

/// Makes a DLSS Super Resolution or Ray Reconstruction feature on `list`.
fn make_feature(
    ngx: &Ngx,
    ctx: &Context,
    list: *mut c_void,
    request: FeatureRequest,
) -> Option<Feature> {
    let _zone = vx_tracy::zone!("upscaler: make the feature");
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        once_failed("allocating a parameter map", result);
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    let FeatureRequest { render, output, quality, auto_exposure, packed, sr_preset, rr_preset } = request;
    let mut flags = 0;
    if ctx.flags & FFX_HDR != 0 {
        flags |= DLSS_IS_HDR;
    }
    if ctx.flags & FFX_DISPLAY_RESOLUTION_MV == 0 {
        flags |= DLSS_MV_LOW_RES;
    }
    if ctx.flags & FFX_MV_JITTERED != 0 {
        flags |= DLSS_MV_JITTERED;
    }
    if ctx.flags & FFX_DEPTH_INVERTED != 0 {
        flags |= DLSS_DEPTH_INVERTED;
    }
    if auto_exposure {
        flags |= DLSS_AUTO_EXPOSURE;
    }
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", render[0]);
    map.set_u32(c"Height", render[1]);
    map.set_u32(c"OutWidth", output[0]);
    map.set_u32(c"OutHeight", output[1]);
    map.set_i32(c"PerfQualityValue", quality);
    map.set_i32(c"DLSS.Feature.Create.Flags", flags);
    map.set_i32(c"DLSS.Enable.Output.Subrects", 0);
    map.set_i32(c"FreeMemOnReleaseFeature", 1);

    let rr_preset = packed.map(|_| rr_preset);
    for (hint, preset) in preset_hints(ngx.arch, sr_preset, rr_preset) {
        map.set_u32(hint, preset);
    }
    let (feature_id, kind_label, chosen_preset) = if let (Some(roughness_packed), Some(rr_preset)) = (packed, rr_preset) {
        map.set_i32(c"DLSS.Denoise.Mode", 1);
        map.set_i32(c"DLSS.Roughness.Mode", i32::from(roughness_packed));
        map.set_i32(c"DLSS.Use.HW.Depth", 1);
        (NGX_FEATURE_SUPER_SAMPLING_DENOISING, "Ray Reconstruction", rr_preset)
    } else {
        (NGX_FEATURE_SUPER_SAMPLING, "DLSS", preset_for_quality(ngx.arch, sr_preset, quality))
    };

    let mut handle = std::ptr::null_mut();
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the DLSS feature is made");
    // SAFETY: an open host list, a map of the core's and its out pointer.
    let result = unsafe { (ngx.create)(list, feature_id, params, &mut handle) };
    memory("right after the DLSS feature is made");
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        if packed.is_none() {
            once_failed("creating the feature", result);
        }
        return None;
    }
    CREATED.fetch_add(1, Relaxed);
    tracing::info!(
        render = format_args!("{}x{}", render[0], render[1]),
        output = format_args!("{}x{}", output[0], output[1]),
        perf_quality = quality,
        preset = preset_name(chosen_preset),
        flags = format_args!("{flags:#x}"),
        "{kind_label}: feature made"
    );
    Some(Feature {
        handle: handle as usize,
        params: params as usize,
        history: History::default(),
        render,
        output,
        quality,
        auto_exposure,
        packed,
        preset: request.preset(ngx.arch),
    })
}

fn ensure_feature(
    ngx: &Ngx,
    ctx: &Context,
    slot: &Mutex<FeatureSlot>,
    raw: *mut c_void,
    render: [u32; 2],
    request: FeatureRequest,
) -> (Option<Arc<Feature>>, bool) {
    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    if slot.feature.as_ref().is_some_and(|f| {
        f.output == request.output
            && f.quality == request.quality
            && render[0] <= f.render[0]
            && render[1] <= f.render[1]
            && (f.auto_exposure || !request.auto_exposure)
            && f.packed == request.packed
            && f.preset == request.preset(ngx.arch)
    }) {
        return (slot.feature.clone(), false);
    }
    if slot.refused == Some(request) {
        return (None, false);
    }
    let feature = {
        let _held = lock();
        make_feature(ngx, ctx, raw, request).map(Arc::new)
    };
    slot.refused = feature.is_none().then_some(request);
    let old = std::mem::replace(&mut slot.feature, feature.clone());
    drop(slot);
    drop(old);
    (feature, true)
}

fn release_idle(slot: &Mutex<FeatureSlot>) -> bool {
    slot.lock().unwrap_or_else(|e| e.into_inner()).feature.take().is_some()
}

fn enabled_by_default(name: &str) -> bool {
    match std::env::var(name) {
        Ok(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"),
        Err(_) => true,
    }
}

/// Keep the DLSS Super Resolution feature resident while DLSS Ray Reconstruction
/// is active (`REVIVE_DLSS_KEEP_SR`: `1` always, `0`/`off` never; unset, until
/// [`spare_sr_goes`]).
fn keep_sr_with_rr() -> Option<bool> {
    static KEEP: OnceLock<Option<bool>> = OnceLock::new();
    *KEEP.get_or_init(|| {
        std::env::var_os("REVIVE_DLSS_KEEP_SR").map(|_| enabled_by_default("REVIVE_DLSS_KEEP_SR"))
    })
}

/// Dispatches in a row Ray Reconstruction draws before the spare goes, so that
/// a mode still settling does not make and free it in turn.
const SPARE_SR_RUN: u64 = 30;

/// Whether the Super Resolution feature beside Ray Reconstruction is let go
/// of. One frame without the G-buffer makes it, and at 3440x1440 it then holds
/// some 250 MB that a full card needs for what the frame draws to.
fn spare_sr_goes(keep: Option<bool>, rr_run: u64, tight: impl FnOnce() -> bool) -> bool {
    match keep {
        Some(keep) => !keep,
        None => rr_run >= SPARE_SR_RUN && tight(),
    }
}

fn prewarm_sr_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled_by_default("REVIVE_RR_PREWARM_SR"))
}

fn standby_request(rr: FeatureRequest, resident: bool, refused: Option<FeatureRequest>) -> Option<FeatureRequest> {
    let sr = FeatureRequest { packed: None, ..rr };
    (!resident && refused != Some(sr)).then_some(sr)
}

fn prewarm_room(budget: u64, used: u64) -> bool {
    budget >= 10 << 30 && budget.saturating_sub(used) >= 2 << 30
}

pub(crate) fn effective_frustum_aspect(camera_aspect: Option<f32>, render: [u32; 2]) -> f32 {
    camera_aspect
        .filter(|a| a.is_finite() && (0.1..=10.0).contains(a))
        .unwrap_or_else(|| render[0] as f32 / render[1].max(1) as f32)
}

pub(crate) fn view_to_clip(planes: [f32; 2], fov: f32, aspect: f32, depth_inverted: bool) -> Option<[[f32; 4]; 4]> {
    let near = planes[0].min(planes[1]);
    let far = planes[0].max(planes[1]);
    if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect.is_finite() && (0.1..=10.0).contains(&aspect)) {
        return None;
    }
    let sx = 1.0 / ((fov / 2.0).tan() * aspect);
    let sy = 1.0 / (fov / 2.0).tan();
    let (a, b) = if depth_inverted {
        (near / (far - near), near * far / (far - near))
    } else {
        (far / (near - far), near * far / (near - far))
    };
    Some([[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]])
}

/// The title's pre-exposure where DLSS can use it (finite and positive), else 1.
fn sanitize_pre_exposure(pre_exposure: f32) -> f32 {
    if pre_exposure.is_finite() && pre_exposure > 0.0 { pre_exposure } else { 1.0 }
}

#[allow(clippy::too_many_arguments)]
fn set_eval_common(
    map: &Map,
    color: *mut c_void,
    out: *mut c_void,
    depth: *mut c_void,
    vectors: *mut c_void,
    exposure: Option<*mut c_void>,
    jitter: [f32; 2],
    scale: [f32; 2],
    render: [u32; 2],
    frame_ms: f32,
    pre_exposure: f32,
    reset: bool,
) {
    map.set_resource(c"Color", color);
    map.set_resource(c"Output", out);
    map.set_resource(c"Depth", depth);
    map.set_resource(c"MotionVectors", vectors);
    map.set_resource(c"ExposureTexture", exposure.unwrap_or(std::ptr::null_mut()));
    map.set_f32(c"Jitter.Offset.X", jitter[0]);
    map.set_f32(c"Jitter.Offset.Y", jitter[1]);
    map.set_f32(c"MV.Scale.X", if scale[0] == 0.0 { 1.0 } else { scale[0] });
    map.set_f32(c"MV.Scale.Y", if scale[1] == 0.0 { 1.0 } else { scale[1] });
    map.set_i32(c"Reset", i32::from(reset));
    map.set_f32(c"Sharpness", 0.0);
    map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", render[0]);
    map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", render[1]);
    map.set_f32(c"DLSS.Pre.Exposure", sanitize_pre_exposure(pre_exposure));
    map.set_f32(c"DLSS.Exposure.Scale", 1.0);
    map.set_f32(c"FrameTimeDeltaInMsec", frame_ms);
}

/// A title resource's host copy, made readable as a draw's shader view is
/// (`draw.rs` `readable`): the title hands its upscaler inputs in a layout
/// shaders read them in.
fn input(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    input_resource(list, resource).map(ID3D12Resource::as_raw)
}

/// As [`input`], the host copy itself (for [`crate::fsr`] and [`crate::xess`]).
pub(crate) fn input_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    resolved_input(list, resource, crate::resource::alias_of(resource))
}

/// Resolves `resource` to its host texture after applying a pre-fetched format-alias
/// lookup (`source`).
pub(crate) fn resolved_input<'a>(
    list: &crate::host::HostList,
    resource: This,
    source: Option<This>,
) -> Option<&'a ID3D12Resource> {
    const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
    if resource.is_null() {
        return None;
    }
    let aliased = source.is_some_and(|source| crate::texture::alias(list, resource, source));
    #[cfg(feature = "diagnostics")]
    if !aliased
        && let Some(t) = crate::resource::host_resource(resource)
        && crate::texture::title_written(t)
    {
        crate::texture::used(resource);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = aliased;
    crate::list::uses(list, resource, NON_PIXEL_SHADER_RESOURCE);
    crate::resource::host_resource(resource)
}

/// The output's host copy: the title hands its upscaler an output in the
/// unordered access layout.
fn output(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    output_resource(list, resource).map(ID3D12Resource::as_raw)
}

/// Current host layout of flattened subresource 0 of `resource` on `list` when it is
/// safe for an in-list SRV compute pass to read (either already holding
/// `ACCESS_SHADER_RESOURCE` with zero barriers, or transitioned in `list` so it can be
/// bracketed without guessing `LayoutBefore`).
fn srv_input_layout(list: &crate::host::HostList, resource: This) -> Option<u32> {
    let copy = crate::resource::host_copy_made(resource)?;
    if copy.rest().is_some() {
        return Some(crate::barriers::LAYOUT_SHADER_RESOURCE);
    }
    list.flush_pending_barriers();
    match list.layout_of_now_sourced(&copy, 0) {
        Some((layout, sourced))
            if layout != crate::barriers::LAYOUT_UNDEFINED
                && (sourced || crate::barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE)) =>
        {
            Some(layout)
        }
        _ => None,
    }
}

/// As [`output`], the host copy itself (for [`crate::fsr`] and [`crate::xess`]).
pub(crate) fn output_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    const UNORDERED_ACCESS: u32 = 0x8;
    if resource.is_null() {
        return None;
    }
    crate::list::uses(list, resource, UNORDERED_ACCESS);
    crate::resource::host_resource(resource)
}

// Reactive mask slot (`FfxApiResource` at offset 0xD8 in `ffxDispatchDescUpscale`).
// The title may leave the reactive mask in its producer's UAV layout; transition
// cleanly via enhanced barriers and restore via RAII guard (`skuza-oss/vodka`, GPL-3.0-or-later).
const MASK_READ: u32 = 0x40; // D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
const MASK_OFFSET: usize = 0xD8;
const MASK_STATE: usize = MASK_OFFSET + std::mem::offset_of!(crate::ffx::Resource, state);
const _: () = assert!(MASK_STATE == 0x100);

/// RAII guard restoring the reactive mask texture to its producer layout on drop,
/// covering both RR evaluation, SR fallback, and early error exits.
pub(crate) struct RestoreMask<F: Fn(u32, u32)> {
    transition: F,
    before: u32,
}

impl<F: Fn(u32, u32)> Drop for RestoreMask<F> {
    fn drop(&mut self) {
        (self.transition)(MASK_READ, self.before);
    }
}

/// Validates and transitions a title reactive mask resource into compute-shader
/// readable state if needed, returning `(resource, restore_guard)`.
pub(crate) fn reactive_input<T, F: Fn(u32, u32)>(
    state: Option<u32>,
    placed_alias: bool,
    transition: F,
    input: impl FnOnce() -> Option<T>,
) -> (Option<T>, Option<RestoreMask<F>>) {
    let Some(state) = state else { return (None, None) };
    let Some(before) = crate::ffx::texture_legacy_state(state) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                state = format_args!("{state:#x}"),
                "upscaler: skipping title reactive mask with unsupported texture state (said once)"
            );
        }
        return (None, None);
    };
    let restore = (!placed_alias && before & MASK_READ == 0).then(|| {
        transition(before, MASK_READ);
        RestoreMask { transition, before }
    });
    match input() {
        Some(resource) => (Some(resource), restore),
        None => (None, None),
    }
}

/// What the card's time in the feature's making and evaluation goes under
/// (`crate::cardzones`).
pub(crate) const CARD_UPSCALING: &str = "layer: DLSS upscaling";

/// Report the first successful XeSS or DLSS evaluation. FSR and DittoSR
/// log their own dispatch sizes in fsr::dispatch.
fn first_dispatch(upscaler: &'static str, render: [u32; 2], upscale: [u32; 2]) {
    crate::native_denoiser::on_dispatch(upscaler, render);
    crate::finer_textures::drawn(render, upscale);
    static LOGGED: OnceLock<()> = OnceLock::new();
    LOGGED.get_or_init(|| {
        tracing::info!(
            upscaler,
            render = format_args!("{}x{}", render[0], render[1]),
            upscale = format_args!("{}x{}", upscale[0], upscale[1]),
            "upscaler: first upscaler dispatch succeeded"
        );
    });
}

/// `ffxDispatch(context, description)`: dispatches FSR/DittoSR ([`crate::fsr::dispatch`]),
/// Intel XeSS ([`crate::xess::dispatch`]), or NVIDIA DLSS SR / Ray Reconstruction.
pub extern "system" fn dispatch(context: *mut *mut c_void, desc: *const u8) -> u32 {
    let _zone = vx_tracy::zone!("upscaler: evaluate");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != DISPATCH_UPSCALE {
        once_unknown("dispatch", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`, alive until the title destroys it.
    let ctx = unsafe { &*ctx.cast::<Context>() };
    let title_list = read::<usize>(desc, 0x10) as This;
    // `FfxApiResource`: the resource first, 0x30 bytes each.
    let resource = |offset: usize| read::<usize>(desc, offset) as This;
    let (color, depth, vectors, exposure, out) =
        (resource(0x18), resource(0x48), resource(0x78), resource(0xA8), resource(0x138));
    let title_mask = resource(MASK_OFFSET);
    let mut jitter: [f32; 2] = [read(desc, 0x168), read(desc, 0x16C)];
    if ctx.fsr.is_none() && ctx.xess.is_none() && NGX.get().is_some_and(|ngx| ngx.negate_jitter) {
        jitter = [-jitter[0], -jitter[1]];
    }
    let scale: [f32; 2] = [read(desc, 0x170), read(desc, 0x174)];
    let render: [u32; 2] = [read(desc, 0x178), read(desc, 0x17C)];
    let upscale: [u32; 2] = [read(desc, 0x180), read(desc, 0x184)];
    let frame_ms: f32 = read(desc, 0x190);
    let pre_exposure: f32 = read(desc, 0x194);
    let ffx_reset = read::<u8>(desc, 0x198) != 0;
    let camera = crate::dlssfg::title_camera();
    let engine_camera_cut = ctx
        .camera_cut
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .observe(
            crate::dlssfg::camera_cut_reset_enabled(),
            camera.as_ref(),
            frame_ms,
            crate::dlssfg::view_mode_generation(),
        );
    let reset = ffx_reset || engine_camera_cut;
    let planes: [f32; 2] = [read(desc, 0x19C), read(desc, 0x1A0)];
    let fov: f32 = read(desc, 0x1A4);
    let meters: f32 = read(desc, 0x1A8);
    let depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0;
    let depth_infinite = ctx.flags & FFX_DEPTH_INFINITE != 0;
    let dispatch_flags: u32 = read(desc, 0x1AC);
    if dispatch_flags != 0 && ctx.fsr.is_none() && ctx.xess.is_none() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(flags = format_args!("{dispatch_flags:#x}"), "DLSS: a dispatch has FidelityFX flags DLSS has no input for (said once)");
        }
    }
    for (i, v) in render.iter().chain(&upscale).enumerate() {
        SIZES[i].store(*v, Relaxed);
    }
    if crate::mip_bias::needs_ratio() {
        MIP_BIAS_RATIO.publish(render, upscale);
    }
    {
        let mut j = JITTER.lock().unwrap_or_else(|e| e.into_inner());
        let j = j.get_or_insert([f32::MAX, f32::MIN, f32::MAX, f32::MIN]);
        *j = [j[0].min(jitter[0]), j[1].max(jitter[0]), j[2].min(jitter[1]), j[3].max(jitter[1])];
    }
    #[cfg(feature = "diagnostics")]
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                render = format_args!("{}x{}", render[0], render[1]),
                upscale = format_args!("{}x{}", upscale[0], upscale[1]),
                jitter = format_args!("{} {}", jitter[0], jitter[1]),
                motion_scale = format_args!("{} {}", scale[0], scale[1]),
                frame_ms,
                pre_exposure,
                reset,
                exposure_given = !exposure.is_null(),
                reactive_given = !title_mask.is_null(),
                upscaler = if ctx.fsr.is_some() {
                    "FSR"
                } else if ctx.xess.is_some() {
                    "XeSS"
                } else {
                    "DLSS"
                },
                "upscaler: the title's first dispatch inputs"
            );
        }
    }
    #[cfg(feature = "diagnostics")]
    asked(
        Asked {
            resources: [color, depth, vectors, exposure, out].map(|r| r as usize),
            sizes: [render[0], render[1], upscale[0], upscale[1]],
            reset,
            sound: [pre_exposure.is_finite() && pre_exposure > 0.0, frame_ms.is_finite() && frame_ms > 0.0],
        },
        pre_exposure,
        frame_ms,
    );
    if let Some(fsr) = &ctx.fsr {
        let code = crate::fsr::dispatch(fsr, ctx.flags, desc, title_list, reset);
        if code == FFX_OK {
            crate::finer_textures::drawn(render, upscale);
        }
        return code;
    }
    if let Some(xess) = &ctx.xess {
        let mut code = FFX_ERROR;
        let mut ran = false;
        let reactive_state: u32 = read(desc, MASK_STATE);
        crate::list::with_state(title_list, |list, state| {
            ran = true;
            let asked = crate::xess::Dispatch {
                color,
                depth,
                vectors,
                // FfxApiResource states for depth, motion and output.
                states: [0x48, 0x78, 0x138].map(|offset| {
                    read(desc, offset + std::mem::offset_of!(crate::ffx::Resource, state))
                }),
                exposure,
                reactive: title_mask,
                reactive_state,
                output: out,
                jitter,
                vectors_scale: scale,
                render,
                upscale,
                pre_exposure,
                reset,
            };
            let Ok(actual_reset) = crate::xess::dispatch(xess, list, state, &asked) else {
                crate::dlssfg::missed_upscale(Some(title_list));
                return;
            };
            code = FFX_OK;
            crate::dlssfg::dispatched(
                list,
                title_list,
                &crate::dlssfg::Dispatched {
                    depth,
                    vectors,
                    depth_state: read(desc, 0x48 + std::mem::offset_of!(crate::ffx::Resource, state)),
                    vectors_state: read(desc, 0x78 + std::mem::offset_of!(crate::ffx::Resource, state)),
                    render,
                    upscale,
                    vectors_scale: scale,
                    jitter,
                    reset: actual_reset,
                    planes,
                    fov,
                    meters,
                    depth_inverted,
                    depth_infinite,
                    vectors_jittered: ctx.flags & FFX_MV_JITTERED != 0,
                    vectors_at_output: ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                },
            );
        });
        if !ran {
            xess.missed();
            crate::dlssfg::missed_upscale(None);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    list = format_args!("{:#x}", title_list as usize),
                    "XeSS: a dispatch recorded nothing; the list the title named has no host list (said once)"
                );
            }
        }
        if code == FFX_OK {
            first_dispatch("XeSS", render, upscale);
        }
        return code;
    }
    let Some(ngx) = NGX.get() else { return FFX_ERROR };
    let dispatch = ctx.dispatches.fetch_add(1, Relaxed).wrapping_add(1);
    let mut evaluated_reset: Option<bool> = None;
    let mut ran = false;
    let (title_color, title_depth, title_vectors) = (color, depth, vectors);
    if reset {
        crate::rr::reset_guides(Some(crate::queue::presented() + 1));
    }
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        let color_res = input_resource(list, title_color).cloned();
        let depth_res = input_resource(list, depth).cloned();
        let vectors_res = input_resource(list, vectors).cloned();
        let found = (
            color_res.as_ref().map(Interface::as_raw),
            depth_res.as_ref().map(Interface::as_raw),
            vectors_res.as_ref().map(Interface::as_raw),
            output(list, out),
        );
        let ((Some(color), Some(depth), Some(vectors), Some(out)), (Some(depth_tex), Some(vectors_tex))) =
            (found, (depth_res.as_ref(), vectors_res.as_ref()))
        else {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    colour = found.0.is_some(),
                    depth = found.1.is_some(),
                    motion_vectors = found.2.is_some(),
                    output = found.3.is_some(),
                    "DLSS: a dispatch recorded nothing; a resource the title named has no host copy (false), and the \
                     output keeps what it had (said once; counted)"
                );
            }
            return;
        };
        let exposure = input(list, exposure);
        if exposure.is_none() {
            NO_EXPOSURE.fetch_add(1, Relaxed);
        }
        let mask_state = (bias_mask::use_title()
            && !title_mask.is_null()
            && crate::resource::host_side(title_mask).is_some())
            .then(|| read::<u32>(desc, MASK_STATE));
        let mask_alias = mask_state.and_then(|_| crate::resource::alias_of(title_mask));
        let (reactive, restore_mask) = reactive_input(
            mask_state,
            mask_alias.is_some(),
            |from, to| crate::barriers::title_transition(list, title_mask as usize, u32::MAX, from, to),
            || resolved_input(list, title_mask, mask_alias).map(ID3D12Resource::as_raw),
        );
        let raw = list.list.as_raw();
        let wanted_render = [ctx.max_render[0].max(render[0]), ctx.max_render[1].max(render[1])];
        let auto_exposure = ctx.flags & FFX_AUTO_EXPOSURE != 0 || exposure.is_none();
        let quality = perf_quality(render[0] as f32 / upscale[0].max(1) as f32);
        let request = FeatureRequest {
            render: wanted_render,
            output: upscale,
            quality,
            auto_exposure,
            packed: None,
            sr_preset: chosen_preset(ngx.preset_override, ASKED_PRESET.load(Relaxed)),
            rr_preset: crate::rr::preset(),
        };

        let rr_reset = reset || crate::rr::switching(true);
        let depth_layout = srv_input_layout(list, title_depth);
        let mv_layout = srv_input_layout(list, title_vectors);
        if let Some(guides) = crate::rr::prepare_guides(
            list,
            render,
            ctx.flags,
            color_res.as_ref(),
            depth_tex,
            depth_layout,
            vectors_tex,
            mv_layout,
            jitter,
            scale,
            depth_inverted,
            rr_reset,
            planes,
            fov,
        ) {
            let rr_request = FeatureRequest { packed: Some(guides.packed), ..request };
            let (feature, made) = ensure_feature(ngx, ctx, &ctx.rr_feature, raw, render, rr_request);
            if let Some(feature) = feature {
                crate::cardzones::own(list, "layer: DLSS Ray Reconstruction");
                let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
                let wtv = guides.view.map(|v| v.world_to_view);
                let frustum_aspect = effective_frustum_aspect(camera.as_ref().map(|c| c.aspect), render);
                let vtc = view_to_clip(planes, fov, frustum_aspect, depth_inverted);
                let rr_reactive = bias_mask::for_dispatch(true, reactive, guides.reactive.as_ref().map(Interface::as_raw));
                let (result, effective_reset) = {
                    let _held = lock();
                    let effective_reset = feature.history.needs_reset(dispatch, rr_reset);
                    set_eval_common(&map, color, out, depth, vectors, exposure, jitter, scale, render, frame_ms, pre_exposure, effective_reset);
                    map.set_resource(c"DLSS.Input.DiffuseAlbedo", guides.albedo.as_raw());
                    map.set_resource(c"DLSS.Input.SpecularAlbedo", guides.specular.as_raw());
                    map.set_resource(c"GBuffer.Normals", guides.normals.as_raw());
                    map.set_resource(c"GBuffer.Roughness", guides.roughness.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw));
                    map.set_resource(c"DLSSD.SpecularHitDistance", guides.hit.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw));
                    map.set_resource(c"DLSS.Input.Bias.Current.Color.Mask", rr_reactive.unwrap_or(std::ptr::null_mut()));
                    map.set_resource(c"GBuffer.SpecularMvec", guides.specular_mv.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw));
                    map.set_pointer(c"WorldToViewMatrix", wtv.as_ref().map_or(std::ptr::null(), |m| m.as_ptr().cast()));
                    map.set_pointer(c"ViewToClipMatrix", vtc.as_ref().map_or(std::ptr::null(), |m| m.as_ptr().cast()));
                    // SAFETY: open host list, live RR feature, guide textures and parameter map.
                    let result = unsafe { (ngx.evaluate)(raw, feature.handle as *const c_void, map.params, std::ptr::null()) };
                    feature.history.evaluated(dispatch, result);
                    (result, effective_reset)
                };
                state.after_foreign(list);
                list.hold(Box::new(feature));
                if succeeded(result) {
                    evaluated_reset = Some(effective_reset);
                    let rr_run = ctx.rr_run.fetch_add(1, Relaxed) + 1;
                    if spare_sr_goes(keep_sr_with_rr(), rr_run, crate::cardmem::tight) {
                        if release_idle(&ctx.feature) {
                            tracing::info!(
                                rr_run,
                                "DLSS: the Super Resolution model is let go of, Ray Reconstruction draws and the card \
                                 is nearly full or REVIVE_DLSS_KEEP_SR=0"
                            );
                        }
                    } else if made && prewarm_sr_enabled() {
                        let mut slot = ctx.feature.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(sr) = standby_request(rr_request, slot.feature.is_some(), slot.refused)
                            && crate::cardmem::figures().is_some_and(|m| prewarm_room(m.budget, m.used))
                        {
                            let standby = {
                                let _held = lock();
                                make_feature(ngx, ctx, raw, sr).map(Arc::new)
                            };
                            slot.install_standby(&standby);
                            drop(slot);
                            state.after_foreign(list);
                            if let Some(feature) = standby {
                                list.hold(Box::new(feature));
                            }
                        }
                    }
                    crate::rr::took(true);
                    crate::rr::eval_succeeded();
                } else {
                    crate::rr::eval_failed(result);
                }
            } else {
                if made || guides.converted {
                    state.after_foreign(list);
                }
                crate::rr::creation_failed();
            }
        }

        if evaluated_reset.is_none() {
            ctx.rr_run.store(0, Relaxed);
            if !crate::rr::ready() && release_idle(&ctx.rr_feature) {
                crate::rr::release_guides();
            }
            crate::cardzones::own(list, CARD_UPSCALING);
            let (feature, made) = ensure_feature(ngx, ctx, &ctx.feature, raw, render, request);
            let Some(feature) = feature else {
                if made {
                    state.after_foreign(list);
                    crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
                }
                return;
            };
            crate::cardzones::own(list, "layer: upscaler (DLSS)");
            let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
            crate::cardzones::own(list, CARD_UPSCALING);
            let sr_reset = reset || crate::rr::switching(false);
            let sr_reactive = bias_mask::for_dispatch(false, reactive, None);
            let (result, effective_reset) = {
                let _held = lock();
                if feature.history.skipped(dispatch) && !sr_reset {
                    static SAID: AtomicU64 = AtomicU64::new(0);
                    if SAID.fetch_add(1, Relaxed) < 3 {
                        tracing::info!(
                            dispatch,
                            "DLSS: history restarted, the upscaler did not get the dispatch before this one (said 3 times at most)"
                        );
                    }
                }
                let effective_reset = feature.history.needs_reset(dispatch, sr_reset);
                set_eval_common(&map, color, out, depth, vectors, exposure, jitter, scale, render, frame_ms, pre_exposure, effective_reset);
                map.set_resource(c"DLSS.Input.Bias.Current.Color.Mask", sr_reactive.unwrap_or(std::ptr::null_mut()));
                // SAFETY: an open host list, a live feature and its map.
                let result = unsafe { (ngx.evaluate)(raw, feature.handle as *const c_void, map.params, std::ptr::null()) };
                feature.history.evaluated(dispatch, result);
                (result, effective_reset)
            };
            state.after_foreign(list);
            list.hold(Box::new(feature));
            if succeeded(result) {
                evaluated_reset = Some(effective_reset);
                crate::rr::took(false);
            } else {
                once_failed("evaluating", result);
            }
        }

        drop(restore_mask);
        if let Some(effective_reset) = evaluated_reset {
            EVALUATED.fetch_add(1, Relaxed);
            RESETS.fetch_add(u64::from(effective_reset), Relaxed);
            crate::sharpen::record(list, state, out, ctx.flags & FFX_HDR != 0);
            crate::dlssfg::dispatched(
                list,
                title_list,
                &crate::dlssfg::Dispatched {
                    depth: title_depth,
                    vectors: title_vectors,
                    depth_state: read(
                        desc,
                        0x48 + std::mem::offset_of!(crate::ffx::Resource, state),
                    ),
                    vectors_state: read(
                        desc,
                        0x78 + std::mem::offset_of!(crate::ffx::Resource, state),
                    ),
                    render,
                    upscale,
                    vectors_scale: scale,
                    jitter,
                    reset: effective_reset,
                    planes,
                    fov,
                    meters,
                    depth_inverted,
                    depth_infinite,
                    vectors_jittered: ctx.flags & FFX_MV_JITTERED != 0,
                    vectors_at_output: ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                },
            );
        }
        crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
    });
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                list = format_args!("{:#x}", title_list as usize),
                "DLSS: a dispatch recorded nothing; the list the title named has no host list, and the output keeps \
                 what it had (said once; counted)"
            );
        }
    }
    if evaluated_reset.is_some() {
        first_dispatch("DLSS", render, upscale);
        FFX_OK
    } else {
        crate::dlssfg::missed_upscale(ran.then_some(title_list));
        FFX_ERROR
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT, DITTO, DLSS, FSR, GRID, History, MAX_TILES, OWN, default_preset, lit_scale, parse_negate_jitter,
        parse_preset, resolve_upscaler, scaled_size,
    };
    use crate::mfg::Arch;

    const NGX_SUCCESS: u32 = 1;
    const NGX_FAIL: u32 = 0xBAD0_0000;

    /// The render size for an output and a scale asked for.
    fn rendered(width: i32, height: i32, scale: f64) -> (i32, i32) {
        scaled_size(width, height, lit_scale(width, height, scale))
    }

    #[test]
    fn xess_minimum_scale_survives_grid_rounding() {
        let size = |w, h, scale, provider| scaled_size(w, h, super::render_scale(w, h, scale, provider));
        let third = f64::from(1.0f32 / 3.0);
        assert_eq!(size(2560, 1440, third, super::XESS), (864, 480));
        assert_eq!(size(2560, 1600, third, super::XESS), (864, 544));
        assert_eq!(size(3840, 2160, 0.33, super::XESS), (1280, 720));
        assert_eq!(size(1920, 1080, 1.0, super::XESS), (1920, 1080));
        assert_eq!(size(5120, 1440, 1.0, super::XESS), (4096, 1152));
        for provider in [DLSS, FSR, DITTO] {
            assert_eq!(size(2560, 1440, third, provider), (848, 480));
        }
    }

    #[test]
    fn a_render_size_stays_within_the_tiles_the_lighting_lists() {
        assert_eq!(rendered(5120, 1440, 1.0), (4096, 1152));
        assert_eq!(rendered(5120, 2880, 1.0), (4096, 2304));
        assert_eq!(rendered(7680, 2160, 2.0 / 3.0), (4096, 1152));
        for (width, height) in [(5120, 1440), (5120, 2160), (5120, 2880), (7680, 2160), (7680, 4320), (2160, 5120)] {
            for scale in [1.0, 0.95, 0.81, 0.8, 0.77, 0.58, 1.0 / 3.0] {
                let (w, h) = rendered(width, height, scale);
                let tile = [(w - 1) / GRID, (h - 1) / GRID];
                assert!(tile.iter().all(|&t| t < MAX_TILES), "{width}x{height} at {scale}: {w}x{h}");
                let listed = tile[1] << 8 | tile[0];
                assert_eq!([listed & 0xff, listed >> 8], tile);
            }
        }
    }

    #[test]
    fn a_render_size_the_lighting_reaches_is_the_one_asked_for() {
        assert_eq!(rendered(5120, 1440, f64::from(0.77f32)), (3936, 1104));
        assert_eq!(rendered(5120, 1440, f64::from(2.0f32 / 3.0)), (3408, 960));
        assert_eq!(rendered(5120, 1440, f64::from(0.58f32)), (2976, 832));
        assert_eq!(rendered(5120, 1440, 0.5), (2560, 720));
        for (width, height) in [(1920, 1080), (2560, 1440), (3440, 1440), (3840, 2160)] {
            for scale in [1.0, 0.77, 0.5] {
                assert_eq!(lit_scale(width, height, scale), scale);
            }
        }
        assert_eq!(rendered(3840, 2160, 1.0), (3840, 2160));
    }

    #[test]
    fn the_dlss_preset_is_a_letter_or_a_number_ngx_knows_else_refused() {
        for default in [11, 13] {
            for value in [None, Some(""), Some("  "), Some("\t")] {
                assert_eq!(parse_preset(value, default), Ok(default), "{value:?}");
            }
        }
        assert_eq!(parse_preset(Some("L"), 13), Ok(12));
        assert_eq!(parse_preset(Some(" k "), 13), Ok(11));
        assert_eq!(parse_preset(Some("13"), 13), Ok(13));
        assert_eq!(parse_preset(Some("0"), 13), Ok(0));
        assert_eq!(parse_preset(Some("15"), 13), Ok(15));
        for default in [11, 13] {
            for value in ["Z", " z ", "KL", "16", "99", "-1", "1.5"] {
                assert_eq!(parse_preset(Some(value), default), Err(value.trim()), "{value:?}");
            }
        }
    }

    #[test]
    fn default_preset_is_k_before_ada_and_m_from_ada_on() {
        assert_eq!(default_preset(Arch::AmpereTuring), 11);
        assert_eq!(default_preset(Arch::Ada), 13);
        assert_eq!(default_preset(Arch::Blackwell), 13);
        assert_eq!(default_preset(Arch::Other), 13);
    }

    #[test]
    fn the_variable_wins_over_the_settings_dlss_model() {
        assert_eq!(super::chosen_preset(None, 0), None);
        assert_eq!(super::chosen_preset(None, super::PRESET_L), Some(super::PRESET_L));
        assert_eq!(super::chosen_preset(Some(super::PRESET_K), super::PRESET_L), Some(super::PRESET_K));
        assert_eq!(super::chosen_preset(Some(0), super::PRESET_L), Some(0));
        assert_eq!(super::named_preset(" "), None);
        assert_eq!(super::named_preset("l"), Some(super::PRESET_L));
        assert_eq!(super::named_preset("z"), None);
    }

    #[test]
    fn an_asked_preset_wins_over_the_architecture_default() {
        let k = default_preset(Arch::AmpereTuring);
        assert_eq!(parse_preset(Some("M"), k), Ok(13));
        assert_eq!(parse_preset(Some("0"), k), Ok(0));
        assert_eq!(parse_preset(Some("K"), default_preset(Arch::Ada)), Ok(11));
    }

    #[test]
    fn negate_jitter_flag_trims_environment_whitespace() {
        assert!(parse_negate_jitter(Some("negate")));
        assert!(parse_negate_jitter(Some(" negate \r\n")));
        assert!(!parse_negate_jitter(None));
        assert!(!parse_negate_jitter(Some("")));
        assert!(!parse_negate_jitter(Some("on")));
        assert!(!parse_negate_jitter(Some("negated")));
    }

    #[test]
    fn negate_jitter_word_ignores_case() {
        assert!(parse_negate_jitter(Some("NEGATE")));
        assert!(parse_negate_jitter(Some(" Negate\r")));
    }

    #[test]
    fn a_missed_dispatch_resets_history_once() {
        let history = History::default();
        assert!(history.needs_reset(1, false));
        history.evaluated(1, NGX_SUCCESS);
        assert!(!history.needs_reset(2, false));
        // Dispatch 2 has no host list or input, so NGX never sees it.
        assert!(history.needs_reset(3, false));
        history.evaluated(3, NGX_SUCCESS);
        assert!(!history.needs_reset(4, false));
    }

    #[test]
    fn a_failed_camera_cut_is_retried_on_the_next_evaluation() {
        let history = History::default();
        history.evaluated(1, NGX_SUCCESS);
        assert!(history.needs_reset(2, true));
        history.evaluated(2, NGX_FAIL);
        assert!(history.needs_reset(3, false));
        history.evaluated(3, NGX_FAIL);
        assert!(history.needs_reset(4, false));
        history.evaluated(4, NGX_SUCCESS);
        assert!(!history.needs_reset(5, false));
        assert!(History::default().needs_reset(5, false));
    }

    #[test]
    fn only_a_history_a_dispatch_does_not_follow_counts_as_skipped() {
        let history = History::default();
        // A new feature and one whose evaluation failed have no history to skip from.
        assert!(!history.skipped(1));
        history.evaluated(1, NGX_SUCCESS);
        assert!(!history.skipped(2));
        assert!(history.skipped(3));
        history.evaluated(3, NGX_FAIL);
        assert!(!history.skipped(4));
    }

    #[test]
    fn dlss_falls_back_to_fsr_when_dlss_unavailable_and_fsr_ready() {
        assert_eq!(resolve_upscaler(DLSS, |u| matches!(u, FSR | OWN)), (FSR, true));
        assert_eq!(resolve_upscaler(DLSS, |u| matches!(u, DLSS | FSR | OWN)), (DLSS, false));
        assert_eq!(resolve_upscaler(DLSS, |u| u == OWN), (OWN, false));
        assert_eq!(resolve_upscaler(OWN, |u| matches!(u, FSR | OWN)), (OWN, false));
        assert_eq!(resolve_upscaler(FSR, |u| matches!(u, DLSS | OWN)), (OWN, false));
        assert_eq!(resolve_upscaler(DITTO, |u| matches!(u, FSR | OWN)), (OWN, false));
        assert_eq!(resolve_upscaler(DEFAULT, |u| matches!(u, FSR | OWN)), (FSR, false));
        assert_eq!(resolve_upscaler(DEFAULT, |u| matches!(u, super::XESS | OWN)), (super::XESS, false));
        assert_eq!(resolve_upscaler(super::XESS, |u| matches!(u, super::XESS | OWN)), (super::XESS, false));
        assert_eq!(resolve_upscaler(super::XESS, |u| matches!(u, FSR | OWN)), (OWN, false));
        assert!(super::parse_xess_env(Some("xess")));
        assert!(super::parse_xess_env(Some(" XeSS ")));
        assert!(super::parse_xess_env(Some("4")));
        assert!(!super::parse_xess_env(Some("fsr")));
        assert!(!super::parse_xess_env(None));
    }

    #[test]
    fn native_1080p_preserves_all_scanlines() {
        assert_eq!(rendered(1920, 1080, 1.0), (1920, 1080));
        assert_eq!(rendered(2560, 1440, 1.0), (2560, 1440));
        assert_eq!(rendered(3440, 1440, 1.0), (3440, 1440));
        assert_eq!(rendered(3840, 2160, 1.0), (3840, 2160));
        // Sub-native scales remain aligned to 16-pixel tiles.
        assert_eq!(rendered(1920, 1080, 2.0 / 3.0), (1280, 720));
        assert_eq!(rendered(1920, 1080, 0.5), (960, 544));
    }

    #[test]
    fn per_mode_presets_match_official_nvidia_defaults_and_override() {
        let ada: Vec<u32> = super::mode_presets(Arch::Ada, None).into_iter().map(|(_, p)| p).collect();
        assert_eq!(ada, vec![super::PRESET_K, super::PRESET_K, super::PRESET_K, super::PRESET_M, super::PRESET_L, super::PRESET_K]);
        let bw: Vec<u32> = super::mode_presets(Arch::Blackwell, None).into_iter().map(|(_, p)| p).collect();
        assert_eq!(bw, ada);
        let amp: Vec<u32> = super::mode_presets(Arch::AmpereTuring, None).into_iter().map(|(_, p)| p).collect();
        assert_eq!(amp, vec![super::PRESET_K; 6]);
        let forced: Vec<u32> = super::mode_presets(Arch::Ada, Some(10)).into_iter().map(|(_, p)| p).collect();
        assert_eq!(forced, vec![10; 6]);
    }

    #[test]
    fn ray_reconstruction_preset_goes_under_its_own_hint_names() {
        const MODES: [&str; 6] = ["DLAA", "Quality", "Balanced", "Performance", "UltraPerformance", "UltraQuality"];
        for arch in [Arch::Blackwell, Arch::Ada, Arch::AmpereTuring, Arch::Other] {
            // `REVIVE_DLSS_PRESET` is Super Resolution's and does not reach Ray Reconstruction.
            for sr_override in [None, Some(super::PRESET_K)] {
                let hints = super::preset_hints(arch, sr_override, Some(5));
                for ((name, preset), mode) in hints.into_iter().zip(MODES) {
                    assert_eq!(name.to_str(), Ok(format!("RayReconstruction.Hint.Render.Preset.{mode}").as_str()));
                    assert_eq!(preset, 5);
                }
            }
        }
    }

    #[test]
    fn super_resolution_hints_are_unchanged_without_ray_reconstruction() {
        for arch in [Arch::Blackwell, Arch::Ada, Arch::AmpereTuring, Arch::Other] {
            for sr_override in [None, Some(0), Some(10)] {
                let hints = super::preset_hints(arch, sr_override, None);
                assert_eq!(hints, super::mode_presets(arch, sr_override));
                assert!(hints.iter().all(|(name, _)| name.to_bytes().starts_with(b"DLSS.Hint.Render.Preset.")));
            }
        }
    }

    #[test]
    fn sanitize_pre_exposure_guards_non_finite_and_non_positive() {
        assert_eq!(super::sanitize_pre_exposure(0.0), 1.0);
        assert_eq!(super::sanitize_pre_exposure(-0.0), 1.0);
        assert_eq!(super::sanitize_pre_exposure(-2.5), 1.0);
        assert_eq!(super::sanitize_pre_exposure(f32::NAN), 1.0);
        assert_eq!(super::sanitize_pre_exposure(f32::INFINITY), 1.0);
        assert_eq!(super::sanitize_pre_exposure(f32::NEG_INFINITY), 1.0);
        assert_eq!(super::sanitize_pre_exposure(0.25), 0.25);
        assert_eq!(super::sanitize_pre_exposure(4.0), 4.0);
    }

    #[test]
    fn reactive_mask_missing_or_invalid_does_not_bind_or_transition() {
        for state in [None, Some(0), Some(1 << 7), Some(1 << 6), Some(0x8000_0004), Some(2 | 4)] {
            let (input, restore) = super::reactive_input::<u32, _>(
                state,
                false,
                |_, _| panic!("unexpected barrier"),
                || panic!("unexpected input"),
            );
            assert_eq!(input, None);
            assert!(restore.is_none());
        }
    }

    #[test]
    fn reactive_mask_alias_and_compute_read_skip_transitions() {
        let (input, restore) = super::reactive_input(
            Some(crate::ffx::STATE_UNORDERED_ACCESS),
            true,
            |_, _| panic!("producer state does not apply to format alias"),
            || Some(7),
        );
        assert_eq!(input, Some(7));
        assert!(restore.is_none());

        for state in [4, 4 | 8, 4 | 16] {
            let (input, restore) = super::reactive_input(
                Some(state),
                false,
                |_, _| panic!("compute read needs no transition"),
                || Some(7),
            );
            assert_eq!(input, Some(7));
            assert!(restore.is_none());
        }
    }

    #[test]
    fn reactive_mask_restores_layout_on_normal_and_early_exit() {
        use std::cell::RefCell;
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Step { Barrier(u32, u32), Lookup, Eval }
        for (state, before) in [(1, 0), (2, 8), (8, 0x80), (16, 0x800), (32, 0x400), (256, 4), (512, 0x10)] {
            for found in [false, true] {
                let trace = RefCell::new(Vec::new());
                {
                    let (input, restore) = super::reactive_input(
                        Some(state),
                        false,
                        |from, to| trace.borrow_mut().push(Step::Barrier(from, to)),
                        || {
                            trace.borrow_mut().push(Step::Lookup);
                            found.then_some(7)
                        },
                    );
                    if found {
                        assert_eq!(input, Some(7));
                        trace.borrow_mut().push(Step::Eval);
                        drop(restore);
                    } else {
                        assert_eq!(input, None);
                        assert!(restore.is_none());
                    }
                }
                let mut expected = vec![Step::Barrier(before, 0x40), Step::Lookup];
                if found {
                    expected.push(Step::Eval);
                }
                expected.push(Step::Barrier(0x40, before));
                assert_eq!(trace.into_inner(), expected);
            }
        }
    }

    #[test]
    fn rr_standby_and_prewarm_budget_guards() {
        let rr = super::FeatureRequest {
            render: [1280, 720],
            output: [1920, 1080],
            quality: 2,
            auto_exposure: true,
            packed: Some(true),
            sr_preset: None,
            rr_preset: 4,
        };
        let sr = super::FeatureRequest { packed: None, ..rr };
        // Each feature goes by its own model: another one for Ray Reconstruction leaves
        // Super Resolution's feature as it is, and the other way round.
        let arch = crate::mfg::Arch::AmpereTuring;
        assert_eq!((rr.preset(arch), sr.preset(arch)), (4, super::PRESET_K));
        // Auto's own model asked by name is the same model; another is not.
        let named = |preset| super::FeatureRequest { sr_preset: Some(preset), ..sr }.preset(arch);
        assert_eq!(named(super::PRESET_K), sr.preset(arch));
        assert_ne!(named(super::PRESET_M), sr.preset(arch));
        let other = super::FeatureRequest { sr_preset: Some(super::PRESET_K), ..rr };
        assert_eq!(other.preset(arch), rr.preset(arch));
        assert_eq!(super::FeatureRequest { rr_preset: 5, ..sr }.preset(arch), sr.preset(arch));
        assert_eq!(super::standby_request(rr, false, None), Some(sr));
        assert_eq!(super::standby_request(rr, true, None), None);
        assert_eq!(super::standby_request(rr, false, Some(sr)), None);
        assert!(!super::prewarm_room(8 << 30, 1 << 30));
        assert!(!super::prewarm_room(11 << 30, 10 << 30));
        assert!(super::prewarm_room(11 << 30, 9 << 30));
    }

    #[test]
    fn the_spare_sr_model_goes_only_from_a_full_card_once_rr_has_settled() {
        use super::{SPARE_SR_RUN, spare_sr_goes};
        assert!(!spare_sr_goes(None, SPARE_SR_RUN - 1, || true));
        assert!(!spare_sr_goes(None, SPARE_SR_RUN, || false));
        assert!(spare_sr_goes(None, SPARE_SR_RUN, || true));
        assert!(!spare_sr_goes(Some(true), SPARE_SR_RUN, || true));
        assert!(spare_sr_goes(Some(false), 1, || false));
    }

    #[test]
    fn view_to_clip_prefers_unrounded_camera_aspect_and_falls_back_cleanly() {
        // 1920x1080 at 0.5 scale rounds to 960x544 (16-pixel GRID skew: 960/544 = 1.7647 vs 16/9 = 1.7778).
        let render = [960, 544];
        let exact_aspect = 16.0f32 / 9.0;
        assert_eq!(super::effective_frustum_aspect(Some(exact_aspect), render), exact_aspect);
        assert_eq!(super::effective_frustum_aspect(Some(0.1), render), 0.1);
        assert_eq!(super::effective_frustum_aspect(Some(10.0), render), 10.0);
        let fallback = 960.0f32 / 544.0;
        for invalid in [None, Some(f32::NAN), Some(f32::INFINITY), Some(0.05), Some(10.5), Some(-1.77)] {
            assert_eq!(super::effective_frustum_aspect(invalid, render), fallback, "{invalid:?}");
        }

        let fov = std::f32::consts::FRAC_PI_2; // 90 deg -> tan(45 deg) = 1.0 -> sy = 1.0, sx = 1.0 / aspect
        let vtc_exact = super::view_to_clip([0.1, 1000.0], fov, exact_aspect, true).expect("valid projection");
        let vtc_skewed = super::view_to_clip([0.1, 1000.0], fov, fallback, true).expect("fallback projection");
        assert!((vtc_exact[0][0] - 9.0 / 16.0).abs() < 1e-6);
        assert!((vtc_exact[1][1] - 1.0).abs() < 1e-6);
        assert!((vtc_exact[0][0] - vtc_skewed[0][0]).abs() > 1e-3, "16-pixel grid skew eliminated");
        assert!(super::view_to_clip([0.1, 1000.0], fov, 0.1, true).is_some());
        assert!(super::view_to_clip([0.1, 1000.0], fov, 10.0, true).is_some());
    }

    fn vs_fixed_file_info(structure: u32, version: [u16; 4]) -> Vec<u8> {
        let [major, minor, build, revision] = version.map(u32::from);
        [0xFEEF_04BD, structure, (major << 16) | minor, (build << 16) | revision]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()
    }

    #[test]
    fn pe_version_reader_extracts_dlssd_310_and_system_dll_versions() {
        // Synthetic PE/resource stream with a false signature in code before `.rsrc`.
        let mut fake = vec![0x4D, 0x5A, 0x90, 0x00];
        fake.extend(vs_fixed_file_info(0x00D8_850F, [999, 1, 2, 3]));
        fake.extend(vs_fixed_file_info(0x0001_0000, [310, 9, 16, 0]));
        assert_eq!(super::pe_file_version_bytes(&fake), Some([310, 9, 16, 0]));
        assert_eq!(super::pe_file_version_bytes(b"not a versioned binary"), None);

        // Real PE32+ `.rsrc` directory walk on `System32\d3d12.dll`.
        let sys_dll = std::path::Path::new(r"C:\Windows\System32\d3d12.dll");
        if sys_dll.is_file() {
            let ver = super::pe_file_version_path(sys_dll).expect("System32\\d3d12.dll version");
            assert!(ver[0] >= 10, "expected Windows 10+ major version, got {ver:?}");
        }
    }

    #[test]
    fn model_folder_falls_back_to_local_appdata_revive_sdk_dlss() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("revive_dlss_folder_test_{stamp}"));
        let exe_dir = root.join("bin");
        let appdata = root.join("appdata");
        let sdk_dlss = appdata.join("ReVIve").join("sdk").join("dlss");
        std::fs::create_dir_all(&exe_dir).unwrap();

        // Neither `<exe>\dlss` nor `%LOCALAPPDATA%\ReVIve\sdk\dlss` exists yet.
        assert_eq!(super::resolve_model_folder(None, Some(&exe_dir), Some(appdata.as_os_str())), None);

        // Create `%LOCALAPPDATA%\ReVIve\sdk\dlss`: picked when `REVIVE_DLSS_PATH` and `<exe>\dlss` are absent.
        std::fs::create_dir_all(&sdk_dlss).unwrap();
        assert_eq!(
            super::resolve_model_folder(None, Some(&exe_dir), Some(appdata.as_os_str())),
            Some(sdk_dlss.display().to_string())
        );

        // `<exe>\dlss` takes priority over `%LOCALAPPDATA%\ReVIve\sdk\dlss`.
        let beside_dlss = exe_dir.join("dlss");
        std::fs::create_dir_all(&beside_dlss).unwrap();
        assert_eq!(
            super::resolve_model_folder(None, Some(&exe_dir), Some(appdata.as_os_str())),
            Some(beside_dlss.display().to_string())
        );

        // Explicit `REVIVE_DLSS_PATH` takes highest priority.
        assert_eq!(
            super::resolve_model_folder(Some(r"D:\Custom\DLSS".to_owned()), Some(&exe_dir), Some(appdata.as_os_str())),
            Some(r"D:\Custom\DLSS".to_owned())
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}

/// The report's line (diagnostics builds): what was counted since the last.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    crate::mip_bias::report();
    if NGX.get().is_none()
        && !crate::fsr::ready(crate::ffx::Library::Amd)
        && !crate::fsr::ready(crate::ffx::Library::Ditto)
        && !crate::xess::ready()
    {
        return;
    }
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    let jitter = JITTER.lock().unwrap_or_else(|e| e.into_inner()).take();
    let jitter = jitter.map_or("none".to_owned(), |j| format!("x {:.3}..{:.3}, y {:.3}..{:.3}", j[0], j[1], j[2], j[3]));
    let s: Vec<u32> = SIZES.iter().map(|v| v.load(Relaxed)).collect();
    let pre = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let pre = pre.map_or("none".to_owned(), |(p, bad)| format!("{}..{}, {bad} not finite", p[0], p[1]));
    let fsr = crate::fsr::report(frames);
    let xess = crate::xess::report(frames);
    tracing::debug!(
        "  upscaler (REVIVE_UPSCALER) per frame: DLSS {:.2} evaluated, {:.2} failed, {:.2} resets, {:.2} dispatches \
         with nothing recorded (no host list or resource), {:.2} without an exposure texture; {fsr}; {xess}; queries {:.2} \
         phase counts, {:.2} jitters, {:.2} memory, {:.2} other; jitter passed {jitter}; pre-exposure passed {pre}; \
         last render {}x{}, output {}x{}; since the start {} DLSS features made, {} released, {} mode picks answered \
         with FidelityFX",
        per(&EVALUATED),
        per(&FAILED),
        per(&RESETS),
        per(&SKIPPED),
        per(&NO_EXPOSURE),
        per(&QUERIES[0]),
        per(&QUERIES[1]),
        per(&QUERIES[2]),
        per(&QUERIES[3]),
        s[0],
        s[1],
        s[2],
        s[3],
        CREATED.load(Relaxed),
        RELEASED.load(Relaxed),
        FORCED.load(Relaxed),
    );
}
