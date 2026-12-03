//! SDR profiles for the title's PC FidelityFX dispatch (`VICTORY_FSR`;
//! Series X also at the output size asked for, `VICTORY_FSR_OUTPUT`; the
//! older `VICTORY_FSR_4K` is the same at 3840x2160).
//!
//! How the sizes come about (retail 1.0.2.1, image offsets):
//!
//! - **Output.** The title's output size is its settings' (3840x2160 as a
//!   Series X wrote them). For another output the settings' size is
//!   replaced where the title applies it (`victory_loader::resolution`'s
//!   `OUTPUT` and `POOL_CHECK`, the same code `VICTORY_OUTPUT` writes); the
//!   back buffers, the FidelityFX context's largest output and every
//!   upscaling's output follow it, and so do the swap chain, frame
//!   generation's display size and the panel's scale (all made for the
//!   picture the title presents). An output below the title's own makes it
//!   pick its levels of detail wrongly (2026-11-27), so the launcher never
//!   asks for one, and on Series S none can be asked for: the title keeps
//!   its own Series S output ([`FsrProfile::output`] `None`).
//! - **Upscaler.** The picker (+0x7e93f0) returns 7 (FidelityFX) only on
//!   Series S (+0x75140, the device type) and only with bit 0x40 of a
//!   capability byte (+0x7b9846e) set, else 6 (the title's own). Here it
//!   returns 7 on either console. On Series S that is what the console
//!   itself does: FidelityFX is the Series S build's own upscaler, served
//!   by its console DLL (`amd_fidelityfx_loader_xbox.dll`) without
//!   `VICTORY_FSR` and by AMD's PC DLL with it.
//! - **Render size.** FidelityFX's render-size method (+0x28ef680)
//!   multiplies the output by a scale: 1.0 on Series X, 2/3 on Series S
//!   (it asks +0x75140 too, and records the SDK quality mode, 1 on Series
//!   S, at +0x90). Here it always takes the scaled branch and records the
//!   preset's mode; for presets other than quality the scale it loads is a
//!   literal of ours. So the title renders at output x preset scale, and
//!   `quality` on Series S is the console's own 2/3.
use anyhow::{Context, Result, bail, ensure};
use victory_loader::PreparedImage;
use victory_loader::resolution::{self, MODES, OUTPUT, POOL_CHECK, parse_output};

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SDR_MODE: u32 = 0x0615_c100;
const STOCK_SDR_MODE: [u8; 16] = [0, 15, 0, 0, 112, 8, 0, 0, 60, 0, 0, 0, 1, 0, 0, 0];

/// The output `VICTORY_FSR_4K` always has, and `VICTORY_FSR`'s without an
/// output asked for.
pub(crate) const OUTPUT_4K: [u32; 2] = [3840, 2160];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FsrPreset {
    /// FSR native AA: rendered at the output size (the title's own Series X
    /// scale, 1.0), FSR as anti-aliasing only.
    Native,
    Quality,
    Balanced,
    Performance,
}

impl FsrPreset {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "native" => Some(Self::Native),
            "quality" => Some(Self::Quality),
            "balanced" => Some(Self::Balanced),
            "performance" => Some(Self::Performance),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Quality => "quality",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }

    // AMD SDK FFX_UPSCALE_QUALITY_MODE values and ratios (0, native AA, is
    // also what the title records on Series X).
    pub(crate) fn mode(self) -> u8 {
        match self {
            Self::Native => 0,
            Self::Quality => 1,
            Self::Balanced => 2,
            Self::Performance => 3,
        }
    }

    pub(crate) fn render_scale(self) -> f32 {
        match self {
            Self::Native => 1.0,
            Self::Quality => 2.0 / 3.0,
            Self::Balanced => 1.0 / 1.7,
            Self::Performance => 0.5,
        }
    }

    /// The size the title renders at for `output`, as its render-size
    /// method computes it (a float product, truncated).
    pub(crate) fn render_size(self, output: [u32; 2]) -> [u32; 2] {
        output.map(|size| (size as f32 * self.render_scale()) as u32)
    }
}

/// A PC FSR profile: the preset and the title's output size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FsrProfile {
    pub(crate) preset: FsrPreset,
    /// The output written at load; `None`: the title's own output, never
    /// written (Series S without `VICTORY_FSR_OUTPUT`). Its size is in the
    /// log at the first upscaling (`FidelityFX upscalings in the last ...`).
    pub(crate) output: Option<[u32; 2]>,
    /// `--console series-s`.
    pub(crate) series_s: bool,
}

impl FsrProfile {
    /// The size the title renders at, when the output is known.
    pub(crate) fn render_size(self) -> Option<[u32; 2]> {
        self.output.map(|output| self.preset.render_size(output))
    }

    /// The profile the environment asks for: `VICTORY_FSR=<preset>` with
    /// `VICTORY_FSR_OUTPUT=<w>x<h>` (or `VICTORY_OUTPUT`; 3840x2160 without
    /// either), or `VICTORY_FSR_4K=<preset>`; on Series S (`series_s`)
    /// `VICTORY_FSR=<preset>` alone, at the title's own output. `None`
    /// without FSR. Every combination the runtime cannot do is an error
    /// here, before the title starts.
    pub(crate) fn requested(series_s: bool) -> Result<Option<Self>> {
        Self::from_env(
            |name| match std::env::var(name) {
                Ok(value) => Ok(Some(value)),
                Err(std::env::VarError::NotPresent) => Ok(None),
                Err(error) => Err(anyhow::Error::from(error).context(name.to_owned())),
            },
            series_s,
        )
    }

    fn from_env(get: impl Fn(&str) -> Result<Option<String>>, series_s: bool) -> Result<Option<Self>> {
        // Unset, empty, `0` and `off` are off.
        let preset = |name: &str| -> Result<Option<FsrPreset>> {
            let Some(value) = get(name)? else {
                return Ok(None);
            };
            let value = value.trim().to_ascii_lowercase();
            if matches!(value.as_str(), "" | "0" | "off") {
                return Ok(None);
            }
            FsrPreset::from_name(&value).map(Some).with_context(|| {
                format!("{name}={value}: expected native, quality, balanced, performance or 0")
            })
        };
        let size = |name: &str| -> Result<Option<[u32; 2]>> {
            let Some(value) = get(name)?.filter(|v| !v.trim().is_empty()) else {
                return Ok(None);
            };
            parse_output(&value)
                .map(|(w, h)| Some([w, h]))
                .with_context(|| {
                    format!(
                        "{name}={value}: expected one of the title's output modes: {}",
                        modes()
                    )
                })
        };
        let general = preset("VICTORY_FSR")?;
        let alias = preset("VICTORY_FSR_4K")?;
        let fsr_output = size("VICTORY_FSR_OUTPUT")?;
        let preset = match (general, alias) {
            (None, None) => {
                ensure!(
                    fsr_output.is_none(),
                    "VICTORY_FSR_OUTPUT needs VICTORY_FSR (native, quality, balanced or performance)"
                );
                return Ok(None);
            }
            (Some(a), Some(b)) if a != b => bail!(
                "VICTORY_FSR={} and VICTORY_FSR_4K={} disagree: set one of them",
                a.name(),
                b.name()
            ),
            (Some(p), _) | (None, Some(p)) => p,
        };
        // The FSR profile sets the upscaler and its render scale itself.
        for name in [
            "VICTORY_RENDER_SCALE",
            "VICTORY_FFX_SCALE",
            "VICTORY_UPSCALER",
        ] {
            if get(name)?.is_some_and(|v| !v.trim().is_empty()) {
                bail!(
                    "{name} cannot be combined with FSR (VICTORY_FSR / VICTORY_FSR_4K): the FSR preset sets the upscaler and its render scale; unset {name}"
                );
            }
        }
        if series_s {
            // Series S: the title's own output (1920x1080), or with
            // `VICTORY_FSR_OUTPUT` a larger one (the back buffers' pool is
            // made larger for it, `grow_series_s_back_buffers`). One below
            // the title's own would break its levels of detail.
            ensure!(
                alias.is_none(),
                "VICTORY_FSR_4K is the Series X 4K output; with --console series-s use VICTORY_FSR={} (and VICTORY_FSR_OUTPUT for an output above the title's own)",
                preset.name()
            );
            ensure!(
                get("VICTORY_OUTPUT")?.is_none_or(|v| v.trim().is_empty()),
                "VICTORY_OUTPUT cannot be set with --console series-s and FSR: use VICTORY_FSR_OUTPUT (2560x1440 or 3840x2160)"
            );
            if let Some([w, h]) = fsr_output {
                ensure!(
                    [w, h] != SERIES_S_OUTPUT && w >= SERIES_S_OUTPUT[0] && h >= SERIES_S_OUTPUT[1],
                    "VICTORY_FSR_OUTPUT={w}x{h} with --console series-s: only an output above the title's own Series S output ({}) can be set (one below it breaks its levels of detail; the title's own is the default)",
                    show(SERIES_S_OUTPUT)
                );
            }
            return Ok(Some(Self { preset, output: fsr_output, series_s: true }));
        }
        let output = match (fsr_output, size("VICTORY_OUTPUT")?) {
            (Some(a), Some(b)) if a != b => bail!(
                "VICTORY_FSR_OUTPUT={} and VICTORY_OUTPUT={} disagree: with FSR the title's output is VICTORY_FSR_OUTPUT; unset VICTORY_OUTPUT",
                show(a),
                show(b)
            ),
            (Some(a), _) | (None, Some(a)) => a,
            (None, None) => OUTPUT_4K,
        };
        if alias.is_some() {
            ensure!(
                output == OUTPUT_4K,
                "VICTORY_FSR_4K always outputs 3840x2160, but {} was asked for; use VICTORY_FSR={} VICTORY_FSR_OUTPUT={} instead",
                show(output),
                preset.name(),
                show(output)
            );
        }
        Ok(Some(Self { preset, output: Some(output), series_s: false }))
    }

    /// The output for the log: the size, or the title's own.
    pub(crate) fn output_text(self) -> String {
        self.output.map_or_else(|| "the title's own output".to_owned(), show)
    }
}

fn show([w, h]: [u32; 2]) -> String {
    format!("{w}x{h}")
}

fn modes() -> String {
    MODES
        .iter()
        .map(|&(w, h)| show([w, h]))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `VICTORY_FSR_FG`: AMD FidelityFX frame generation beside the FSR
/// upscaler (off by default; `1` on, `debug` on with the provider's tear,
/// reset and pacing lines drawn, `0` or unset off). `Some(debug)` when
/// asked for.
pub(crate) fn frame_generation_requested() -> Result<Option<bool>> {
    match std::env::var("VICTORY_FSR_FG") {
        Err(std::env::VarError::NotPresent) => Ok(None),
        Ok(value) => frame_generation_from(&value)
            .with_context(|| format!("VICTORY_FSR_FG={value}: expected 1, debug or 0")),
        Err(error) => Err(error.into()),
    }
}

/// `VICTORY_FSR_RR`: AMD FidelityFX Ray Regeneration (FSR's ray denoiser)
/// on the title's ray-traced indirect light, beside the FSR 4K upscaler and
/// only with the structure builder (`VICTORY_BVH_BUILDER=1`). Off by
/// default; `1` on, `0` or unset off.
pub(super) fn ray_regeneration_requested() -> Result<RayRegeneration> {
    match std::env::var("VICTORY_FSR_RR") {
        Err(std::env::VarError::NotPresent) => Ok(RayRegeneration::Off),
        Ok(value) => ray_regeneration_from(&value)
            .with_context(|| format!("VICTORY_FSR_RR={value}: expected 1, unverified or 0")),
        Err(error) => Err(error.into()),
    }
}

/// What `VICTORY_FSR_RR` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RayRegeneration {
    Off,
    /// `1`: asked for; the title's denoiser stays while the inputs are
    /// unverified.
    Requested,
    /// `unverified`: the denoiser runs on the inputs as they are.
    Unverified,
}

fn ray_regeneration_from(value: &str) -> Option<RayRegeneration> {
    match value.trim() {
        "" | "0" => Some(RayRegeneration::Off),
        "1" => Some(RayRegeneration::Requested),
        "unverified" => Some(RayRegeneration::Unverified),
        _ => None,
    }
}

/// Whether the title's rays are asked for (`VICTORY_BVH_BUILDER=1`, as
/// `victory_gpu::pipeline` reads it).
pub(super) fn ray_tracing_requested() -> bool {
    std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1")
}

/// The A/B switches of what the PC upscaler is handed (and frame
/// generation and Ray Regeneration with it), and of which upscaler:
/// `VICTORY_FSR_JITTER=title|negate|off`, `VICTORY_FSR_MV=title|negate|flipy|render`,
/// `VICTORY_FSR_PROVIDER=4|3`. Unset, each is the title's own (and FSR
/// 4.1.2 where offered).
pub(crate) fn temporal_requested() -> Result<(
    victory_hle::modules::fidelityfx::Temporal,
    victory_hle::modules::fidelityfx::Provider,
)> {
    temporal_from(|name| match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(anyhow::Error::from(error).context(name.to_owned())),
    })
}

fn temporal_from(
    get: impl Fn(&str) -> Result<Option<String>>,
) -> Result<(
    victory_hle::modules::fidelityfx::Temporal,
    victory_hle::modules::fidelityfx::Provider,
)> {
    use victory_hle::modules::fidelityfx::{JitterMode, MotionMode, Provider, Temporal};
    let jitter = match get("VICTORY_FSR_JITTER")? {
        None => JitterMode::Title,
        Some(v) => JitterMode::parse(&v)
            .with_context(|| format!("VICTORY_FSR_JITTER={v}: expected title, negate or off"))?,
    };
    let motion = match get("VICTORY_FSR_MV")? {
        None => MotionMode::Title,
        Some(v) => MotionMode::parse(&v)
            .with_context(|| format!("VICTORY_FSR_MV={v}: expected title, negate, flipy or render"))?,
    };
    let provider = match get("VICTORY_FSR_PROVIDER")? {
        None => Provider::Fsr4,
        Some(v) => Provider::parse(&v)
            .with_context(|| format!("VICTORY_FSR_PROVIDER={v}: expected 4 or 3"))?,
    };
    Ok((Temporal { jitter, motion }, provider))
}

fn frame_generation_from(value: &str) -> Option<Option<bool>> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "0" => Some(None),
        "1" => Some(Some(false)),
        "debug" => Some(Some(true)),
        _ => None,
    }
}

/// Patches the image for `profile`'s preset and checks the bytes the
/// output size is written over at load (`apply_output`). The image does not
/// depend on the output size.
/// The title's heap sizes, one row per console (retail 1.0.2.1, .rdata):
/// the total, then nine heaps. +0x1e1ced0 picks the row (+0x75140), copies
/// the nine to 0x1471bf9b0, and +0x1e1cf60 makes each heap from its size.
const HEAP_ROWS: u32 = 0x0618_6250;
const HEAP_ROW: u32 = 0x50;
/// Heap 2: the graphics heap the title's render targets come from
/// (+0x1e1d418 sets up its allocator, 0x1471c2808).
const GRAPHICS_HEAP: u32 = 8 + 2 * 8;
const SERIES_S_TOTAL: u64 = 0x2_17c0_0000;
const SERIES_S_GRAPHICS: u64 = 1_277 << 20;
const SERIES_X_GRAPHICS: u64 = 2_199 << 20;
/// +0x1d488a0 sizes the pool of the frame's transient render targets in
/// 64 KiB pages: `mov eax, 0x1290` (Series S, 297 MB) / `mov esi, 0x2c60`
/// (Series X, 710 MB), picked by the console (+0x75140); +0x2473e20 breaks
/// (+0x2473e88) when a frame's targets need more.
const TRANSIENT_PAGES: u32 = 0x01d4_88ac;
const TRANSIENT_PAGES_CODE: [u8; 10] = [0xb8, 0x90, 0x12, 0, 0, 0xbe, 0x60, 0x2c, 0, 0];
const SERIES_X_TRANSIENT_PAGES: u32 = 0x2c60;

/// The title's own Series S output.
const SERIES_S_OUTPUT: [u32; 2] = [1920, 1080];
/// +0x247ad10 sizes the back buffers' pool by console (+0x75140):
/// `mov eax, 0x5200000` (Series S, 82 MB) / `mov ecx, 0x4000000` (Series X,
/// 64 MB); +0x247af25 breaks when more than 2 MB of it is left over, so the
/// pool holds what the title's own output needs and no more.
const BACK_BUFFER_POOL: u32 = 0x0247_ad45;
const BACK_BUFFER_POOL_CODE: [u8; 10] = [0xb8, 0, 0, 0x20, 0x05, 0xb9, 0, 0, 0, 0x04];
const SERIES_S_BACK_BUFFERS: u64 = 0x520_0000;

/// The back buffers' pool for a Series S output of `[w, h]`: the title's
/// own 82 MB for 1920x1080, as many times more as the output has pixels, on
/// 2 MiB steps.
fn series_s_back_buffers([w, h]: [u32; 2]) -> u64 {
    let own = u64::from(SERIES_S_OUTPUT[0]) * u64::from(SERIES_S_OUTPUT[1]);
    let asked = u64::from(w) * u64::from(h);
    (SERIES_S_BACK_BUFFERS * asked).div_ceil(own).next_multiple_of(2 << 20).max(SERIES_S_BACK_BUFFERS)
}

/// A Series S output above the title's own: its back buffers' pool made as
/// much larger as the output's pixels (the left-over check is jumped over
/// by [`apply_output`], as for any output but Series X's 4K).
fn grow_series_s_back_buffers(image: &mut PreparedImage, output: [u32; 2]) -> Result<u64> {
    ensure!(
        *field::<10>(image, BACK_BUFFER_POOL)? == BACK_BUFFER_POOL_CODE,
        "Unexpected Series S back buffer pool code: an output above the title's own Series S output cannot be set"
    );
    let pool = series_s_back_buffers(output);
    *field::<4>(image, BACK_BUFFER_POOL + 1)? = u32::try_from(pool)?.to_le_bytes();
    tracing::info!(
        output = ?output,
        pool_mb = pool >> 20,
        "Series S output above the title's own: its back buffers' pool made larger for it"
    );
    Ok(pool - SERIES_S_BACK_BUFFERS)
}

/// FSR native on Series S: the title renders full-size targets, and Series
/// S's graphics heap (1,277 MB, for its 2/3 render scale) runs out at the
/// first frame (the owner's runs of 2026-11-28 14:38 and 14:39 stopped at
/// the title's out-of-memory break, +0x2219650, allocating a 1920x1080
/// target of 0x882000 bytes). It is made Series X's (2,199 MB, for
/// 2560x1440 targets), with the row's total to match, and the title is
/// told of that much more title memory. Its pool of the frame's transient
/// targets is made Series X's too (297 MB to 710 MB, in that heap's room):
/// the run of 2026-11-28 14:52, with the heap alone, stopped at +0x2473e88,
/// a frame's targets needing 432 MB. Returns the bytes added.
fn grow_series_s_graphics_heap(image: &mut PreparedImage) -> Result<u64> {
    let qword = |image: &mut PreparedImage, rva: u32| -> Result<u64> { Ok(u64::from_le_bytes(*field::<8>(image, rva)?)) };
    let s_row = HEAP_ROWS;
    let x_row = HEAP_ROWS + HEAP_ROW;
    ensure!(
        qword(image, s_row)? == SERIES_S_TOTAL
            && qword(image, s_row + GRAPHICS_HEAP)? == SERIES_S_GRAPHICS
            && qword(image, x_row + GRAPHICS_HEAP)? == SERIES_X_GRAPHICS,
        "Unexpected Series S heap sizes: FSR native on Series S cannot make room for its render targets"
    );
    ensure!(
        *field::<10>(image, TRANSIENT_PAGES)? == TRANSIENT_PAGES_CODE,
        "Unexpected Series S transient target pool code: FSR native on Series S cannot make room for its render targets"
    );
    // `mov eax, imm32`: the Series S page count becomes Series X's.
    *field::<4>(image, TRANSIENT_PAGES + 1)? = SERIES_X_TRANSIENT_PAGES.to_le_bytes();
    let added = SERIES_X_GRAPHICS - SERIES_S_GRAPHICS;
    *field::<8>(image, s_row + GRAPHICS_HEAP)? = SERIES_X_GRAPHICS.to_le_bytes();
    *field::<8>(image, s_row)? = (SERIES_S_TOTAL + added).to_le_bytes();
    tracing::info!(
        graphics_heap_mb = SERIES_X_GRAPHICS >> 20,
        added_mb = added >> 20,
        transient_mb = (u64::from(SERIES_X_TRANSIENT_PAGES) << 16) >> 20,
        "FSR native on Series S: the title's graphics heap and its pool of transient targets made Series X's size, for full-size render targets"
    );
    Ok(added)
}

pub(crate) fn prepare_fsr(image: &mut PreparedImage, profile: FsrProfile) -> Result<()> {
    let preset = profile.preset;
    ensure!(
        image.original_hash.to_hex().as_str() == RETAIL_BUILD,
        "FSR is unavailable for this game build (only the retail 1.0.2.1 build has a profile)"
    );
    ensure!(
        *field::<16>(image, SDR_MODE)? == STOCK_SDR_MODE,
        "Unexpected Series X SDR mode"
    );
    ensure!(
        *field::<4>(image, 0x0615_d95c)? == (2.0f32 / 3.0).to_le_bytes(),
        "Unexpected Series X FSR scene scale"
    );
    ensure!(
        *field::<8>(image, 0x007e_9421)? == [0xb8, 6, 0, 0, 0, 0x0f, 0x45, 0xc1],
        "Unexpected Series X temporal renderer selection"
    );
    ensure!(
        *field::<14>(image, 0x028e_f69a)?
            == [
                0x0f, 0xb6, 0xc0, 0x41, 0x89, 0x86, 0x90, 0, 0, 0, 0x84, 0xc0, 0x75, 0x0a
            ],
        "Unexpected Series X FSR render size selection"
    );
    for site in [&OUTPUT, &POOL_CHECK] {
        ensure!(
            bytes(image, site.at as u32, site.bytes.len())? == site.bytes,
            "Unexpected bytes at the title's {} (title+{:#x}): the output size {} cannot be set",
            site.what,
            site.at,
            profile.output_text()
        );
    }
    const NATIVE_LOAD: u32 = 0x028e_f6a8;
    const QUALITY_LOAD: u32 = 0x028e_f6b2;
    if preset != FsrPreset::Quality {
        ensure!(
            *field::<10>(image, NATIVE_LOAD)?
                == [0xc5, 0xfa, 0x10, 0x05, 0x28, 0x78, 0x6d, 0x03, 0xeb, 0x08]
                && *field::<8>(image, QUALITY_LOAD)?
                    == [0xc5, 0xfa, 0x10, 0x05, 0xa2, 0xe2, 0x86, 0x03],
            "Unexpected Series X FSR scale instructions"
        );
    }
    // Series S rendering above its own 1280x720 (native, or an output
    // above its own): room for the larger targets, and for the larger back
    // buffers.
    if profile.series_s && (preset == FsrPreset::Native || profile.output.is_some()) {
        let mut added = grow_series_s_graphics_heap(image)?;
        if let Some(output) = profile.output {
            added += grow_series_s_back_buffers(image, output)?;
        }
        victory_hle::console::add_series_s_title_memory(added as usize);
    }
    // The original selector has already run its capability check. An
    // explicit FSR session uses renderer 7 every time it queries this.
    *field::<8>(image, 0x007e_9421)? = [0xb8, 7, 0, 0, 0, 0x90, 0x90, 0x90];
    // Record the SDK mode and jump to the scaled-scene branch.
    *field::<14>(image, 0x028e_f69a)? = [
        0xb8,
        preset.mode(),
        0,
        0,
        0,
        0x41,
        0x89,
        0x86,
        0x90,
        0,
        0,
        0,
        0xeb,
        0x0a,
    ];
    if preset != FsrPreset::Quality {
        // The jump makes the native-scale instruction unreachable. Reuse
        // its RIP operand bytes for a private literal, leaving the constants
        // used by other passes unchanged.
        let local_scale = NATIVE_LOAD + 4;
        *field::<4>(image, local_scale)? = preset.render_scale().to_le_bytes();
        let displacement = local_scale as i32 - (QUALITY_LOAD as i32 + 8);
        *field::<4>(image, QUALITY_LOAD + 4)? = displacement.to_le_bytes();
    }
    tracing::info!(
        renderer = 7,
        preset = preset.name(),
        quality = preset.mode(),
        scale = preset.render_scale(),
        expected_render = ?profile.render_size(),
        output = profile.output_text(),
        "Selected FSR: the title renders at output x preset scale, FidelityFX upscales to the output"
    );
    Ok(())
}

/// Sets the title's output to `profile`'s where it applies its settings
/// (as `VICTORY_OUTPUT` does; the back buffers' pool check is jumped over
/// below 4K). Nothing is written at 4K (unless `VICTORY_FSR_PATCH_4K=1`)
/// or for the title's own output (Series S).
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet.
pub(crate) unsafe fn apply_output(base: usize, size: usize, profile: FsrProfile) -> Result<()> {
    let Some([w, h]) = profile.output else {
        tracing::info!(
            preset = profile.preset.name(),
            scale = profile.preset.render_scale(),
            "FSR: the title's own Series S output, not patched; it renders at that output x the preset's scale"
        );
        return Ok(());
    };
    // At the console's own 4K output nothing is written, as the original FSR
    // 4K path did: an output below 4K makes the title pick its levels of
    // detail wrongly (low-detail stand-ins in the wrong places, trees
    // switching detail every frame, models loading late; seen at 2560x1440
    // with VICTORY_OUTPUT alone, 2026-11-27), so 4K stays untouched.
    // `VICTORY_FSR_PATCH_4K=1` writes the 4K size anyway (over a size the
    // title saved to its settings earlier).
    let patch_4k = std::env::var("VICTORY_FSR_PATCH_4K").is_ok_and(|v| v == "1") || profile.series_s;
    if [w, h] == OUTPUT_4K && !patch_4k {
        tracing::info!(output = ?[w, h], render = ?profile.render_size(), "FSR: the title's own 4K output, not patched");
        return Ok(());
    }
    let mut sites = vec![(&OUTPUT, resolution::output_code(w, h))];
    if [w, h] != OUTPUT_4K || profile.series_s {
        sites.push((&POOL_CHECK, resolution::pool_check_code()));
    }
    for (site, code) in sites {
        // SAFETY: the caller's promise.
        let done = unsafe { resolution::write(base, size, site, &code) };
        println!(
            "fsr output     {} ({w}x{h}) at title+{:#x}: {done:?}",
            site.what, site.at
        );
        ensure!(
            done == victory_loader::frame_rate::Patched::Done,
            "FSR output {w}x{h}: the title's {} at title+{:#x} was not patched ({done:?})",
            site.what,
            site.at
        );
    }
    tracing::info!(output = ?[w, h], render = ?profile.render_size(), "FSR: the title's output size set");
    Ok(())
}

fn bytes(image: &mut PreparedImage, rva: u32, len: usize) -> Result<&mut [u8]> {
    let offset = image
        .info
        .rva_to_file_offset(rva)
        .context("Display profile field missing")? as usize;
    image
        .bytes
        .get_mut(offset..offset + len)
        .context("Incomplete display profile field")
}

fn field<const N: usize>(image: &mut PreparedImage, rva: u32) -> Result<&mut [u8; N]> {
    bytes(image, rva, N)?
        .try_into()
        .context("Invalid display profile field length")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn frame_generation_switch_values() {
        assert_eq!(frame_generation_from("1"), Some(Some(false)));
        assert_eq!(frame_generation_from(" Debug "), Some(Some(true)));
        assert_eq!(frame_generation_from("0"), Some(None));
        assert_eq!(frame_generation_from(""), Some(None));
        assert_eq!(frame_generation_from("2x"), None);
    }

    fn profile_on(vars: &[(&str, &str)], series_s: bool) -> Result<Option<FsrProfile>> {
        let vars: BTreeMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        FsrProfile::from_env(|name| Ok(vars.get(name).cloned()), series_s)
    }

    fn profile(vars: &[(&str, &str)]) -> Result<Option<FsrProfile>> {
        profile_on(vars, false)
    }

    fn fsr(preset: FsrPreset, output: [u32; 2]) -> Option<FsrProfile> {
        Some(FsrProfile { preset, output: Some(output), series_s: false })
    }

    /// Series S: the preset alone, at the title's own output; every switch
    /// that would set an output of ours is refused with its reason.
    #[test]
    fn series_s_keeps_the_titles_own_output() {
        use FsrPreset::*;
        assert_eq!(profile_on(&[], true).unwrap(), None);
        assert_eq!(profile_on(&[("VICTORY_FSR", "0")], true).unwrap(), None);
        for (name, preset) in [("quality", Quality), ("balanced", Balanced), ("performance", Performance), ("native", Native)] {
            let p = profile_on(&[("VICTORY_FSR", name), ("VICTORY_FSR_FG", "1")], true).unwrap().unwrap();
            assert_eq!(p, FsrProfile { preset, output: None, series_s: true });
            assert_eq!(p.render_size(), None);
            assert_eq!(p.output_text(), "the title's own output");
        }
        // Quality is the console's own Series S scale.
        assert_eq!(Quality.render_scale(), 2.0 / 3.0);
        let refused = |vars: &[(&str, &str)], says: &[&str]| {
            let error = format!("{:#}", profile_on(vars, true).unwrap_err());
            for s in says {
                assert!(error.contains(s), "{error:?} should name {s:?}");
            }
        };
        // An output above the title's own is taken; its own or one below
        // is refused.
        for out in [[2560, 1440], [3840, 2160]] {
            let p = profile_on(&[("VICTORY_FSR", "native"), ("VICTORY_FSR_OUTPUT", &show(out))], true).unwrap().unwrap();
            assert_eq!(p, FsrProfile { preset: Native, output: Some(out), series_s: true });
        }
        for out in ["1920x1080", "1664x936", "1280x720"] {
            refused(
                &[("VICTORY_FSR", "quality"), ("VICTORY_FSR_OUTPUT", out)],
                &["VICTORY_FSR_OUTPUT", "series-s", "levels of detail"],
            );
        }
        refused(
            &[("VICTORY_FSR", "quality"), ("VICTORY_OUTPUT", "2560x1440")],
            &["VICTORY_OUTPUT", "series-s"],
        );
        // The back buffers' pool grows with the output's pixels.
        assert_eq!(series_s_back_buffers([1920, 1080]), 82 << 20);
        assert_eq!(series_s_back_buffers([2560, 1440]), 146 << 20);
        assert_eq!(series_s_back_buffers([3840, 2160]), 328 << 20);
        refused(&[("VICTORY_FSR_4K", "quality")], &["VICTORY_FSR_4K", "VICTORY_FSR=quality"]);
        refused(
            &[("VICTORY_FSR", "quality"), ("VICTORY_FFX_SCALE", "0.5")],
            &["VICTORY_FFX_SCALE", "cannot be combined with FSR"],
        );
        // An output without FSR is still refused as on Series X.
        refused(&[("VICTORY_FSR_OUTPUT", "1920x1080")], &["needs VICTORY_FSR"]);
        // Series X with the same switches is unchanged.
        assert_eq!(profile(&[("VICTORY_FSR", "quality")]).unwrap(), fsr(Quality, [3840, 2160]));
    }

    /// The title's render sizes: output x preset scale, truncated as the
    /// title's float product is.
    #[test]
    fn render_size_is_output_times_preset_scale() {
        use FsrPreset::*;
        for (output, sizes) in [
            (
                [3840, 2160],
                [[3840, 2160], [2560, 1440], [2258, 1270], [1920, 1080]],
            ),
            (
                [2560, 1440],
                [[2560, 1440], [1706, 960], [1505, 847], [1280, 720]],
            ),
            (
                [1920, 1080],
                [[1920, 1080], [1280, 720], [1129, 635], [960, 540]],
            ),
            (
                [1664, 936],
                [[1664, 936], [1109, 624], [978, 550], [832, 468]],
            ),
            (
                [1280, 720],
                [[1280, 720], [853, 480], [752, 423], [640, 360]],
            ),
        ] {
            for (preset, size) in [Native, Quality, Balanced, Performance]
                .into_iter()
                .zip(sizes)
            {
                assert_eq!(
                    preset.render_size(output),
                    size,
                    "{} at {output:?}",
                    preset.name()
                );
                // Never larger than the output, which FidelityFX requires.
                assert!(size[0] <= output[0] && size[1] <= output[1]);
            }
        }
        assert_eq!(
            [Native, Quality, Balanced, Performance].map(FsrPreset::mode),
            [0, 1, 2, 3]
        );
    }

    #[test]
    fn the_switches_give_preset_and_output() {
        use FsrPreset::*;
        assert_eq!(profile(&[]).unwrap(), None);
        assert_eq!(profile(&[("VICTORY_FSR", "0")]).unwrap(), None);
        assert_eq!(profile(&[("VICTORY_FSR_4K", "")]).unwrap(), None);
        // The alias: 4K.
        assert_eq!(
            profile(&[("VICTORY_FSR_4K", "balanced")]).unwrap(),
            fsr(Balanced, [3840, 2160])
        );
        assert_eq!(
            profile(&[
                ("VICTORY_FSR_4K", "quality"),
                ("VICTORY_FSR_OUTPUT", "3840x2160")
            ])
            .unwrap(),
            fsr(Quality, [3840, 2160])
        );
        // The general switch: 4K without an output, else the output asked for.
        assert_eq!(
            profile(&[("VICTORY_FSR", " Performance ")]).unwrap(),
            fsr(Performance, [3840, 2160])
        );
        for output in [
            "1920x1080",
            "2560x1440",
            "3840x2160",
            "1280x720",
            "1664x936",
        ] {
            let (w, h) = parse_output(output).unwrap();
            assert_eq!(
                profile(&[("VICTORY_FSR", "balanced"), ("VICTORY_FSR_OUTPUT", output)]).unwrap(),
                fsr(Balanced, [w, h])
            );
            // VICTORY_OUTPUT serves as the output too.
            assert_eq!(
                profile(&[("VICTORY_FSR", "native"), ("VICTORY_OUTPUT", output)]).unwrap(),
                fsr(Native, [w, h])
            );
        }
        // The same preset in both switches, the same output in both.
        assert_eq!(
            profile(&[
                ("VICTORY_FSR", "quality"),
                ("VICTORY_FSR_4K", "quality"),
                ("VICTORY_FSR_OUTPUT", "3840x2160"),
                ("VICTORY_OUTPUT", "3840x2160"),
            ])
            .unwrap(),
            fsr(Quality, [3840, 2160])
        );
        assert_eq!(
            profile(&[
                ("VICTORY_FSR", "quality"),
                ("VICTORY_FSR_OUTPUT", "2560x1440"),
                ("VICTORY_OUTPUT", "2560x1440"),
            ])
            .unwrap(),
            fsr(Quality, [2560, 1440])
        );
        // Unrelated switches are left to the runtime.
        assert_eq!(
            profile(&[("VICTORY_FSR", "quality"), ("VICTORY_FSR_FG", "1")]).unwrap(),
            fsr(Quality, [3840, 2160])
        );
    }

    #[test]
    fn what_cannot_be_done_is_refused_with_its_reason() {
        let refused = |vars: &[(&str, &str)], says: &[&str]| {
            let error = format!("{:#}", profile(vars).unwrap_err());
            for s in says {
                assert!(error.contains(s), "{error:?} should name {s:?}");
            }
        };
        refused(
            &[("VICTORY_FSR", "ultra")],
            &["VICTORY_FSR=ultra", "native, quality"],
        );
        refused(
            &[("VICTORY_FSR_4K", "native2")],
            &["VICTORY_FSR_4K=native2"],
        );
        refused(
            &[
                ("VICTORY_FSR", "quality"),
                ("VICTORY_FSR_OUTPUT", "1600x900"),
            ],
            &["VICTORY_FSR_OUTPUT=1600x900", "2560x1440"],
        );
        refused(
            &[("VICTORY_FSR", "quality"), ("VICTORY_FSR_OUTPUT", "1440p")],
            &["1440p"],
        );
        refused(
            &[("VICTORY_FSR", "quality"), ("VICTORY_OUTPUT", "3440x1440")],
            &["VICTORY_OUTPUT=3440x1440"],
        );
        refused(
            &[("VICTORY_FSR_OUTPUT", "2560x1440")],
            &["needs VICTORY_FSR"],
        );
        refused(
            &[("VICTORY_FSR", "0"), ("VICTORY_FSR_OUTPUT", "2560x1440")],
            &["needs VICTORY_FSR"],
        );
        refused(
            &[("VICTORY_FSR", "quality"), ("VICTORY_FSR_4K", "balanced")],
            &["VICTORY_FSR=quality", "VICTORY_FSR_4K=balanced", "disagree"],
        );
        refused(
            &[
                ("VICTORY_FSR_4K", "balanced"),
                ("VICTORY_FSR_OUTPUT", "2560x1440"),
            ],
            &[
                "VICTORY_FSR_4K always outputs 3840x2160",
                "VICTORY_FSR=balanced VICTORY_FSR_OUTPUT=2560x1440",
            ],
        );
        refused(
            &[
                ("VICTORY_FSR_4K", "quality"),
                ("VICTORY_OUTPUT", "1920x1080"),
            ],
            &["VICTORY_FSR_4K always outputs 3840x2160"],
        );
        refused(
            &[
                ("VICTORY_FSR", "quality"),
                ("VICTORY_FSR_OUTPUT", "2560x1440"),
                ("VICTORY_OUTPUT", "1920x1080"),
            ],
            &["disagree", "unset VICTORY_OUTPUT"],
        );
        for name in [
            "VICTORY_RENDER_SCALE",
            "VICTORY_FFX_SCALE",
            "VICTORY_UPSCALER",
        ] {
            refused(
                &[("VICTORY_FSR", "quality"), (name, "0.75")],
                &[name, "cannot be combined with FSR"],
            );
        }
        // Without FSR those are not ours to judge.
        assert_eq!(
            profile(&[
                ("VICTORY_RENDER_SCALE", "0.75"),
                ("VICTORY_OUTPUT", "1600x900")
            ])
            .unwrap(),
            None
        );
    }

    #[test]
    fn temporal_switch_values() {
        use victory_hle::modules::fidelityfx::{JitterMode, MotionMode, Provider, Temporal};
        let temporal = |vars: &[(&str, &str)]| {
            let vars: BTreeMap<String, String> =
                vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            temporal_from(|name| Ok(vars.get(name).cloned()))
        };
        assert_eq!(temporal(&[]).unwrap(), (Temporal::default(), Provider::Fsr4));
        assert_eq!(
            temporal(&[
                ("VICTORY_FSR_JITTER", "negate"),
                ("VICTORY_FSR_MV", "flipy"),
                ("VICTORY_FSR_PROVIDER", "3")
            ])
            .unwrap(),
            (Temporal { jitter: JitterMode::Negate, motion: MotionMode::FlipY }, Provider::Fsr3)
        );
        for (name, value, says) in [
            ("VICTORY_FSR_JITTER", "own", "title, negate or off"),
            ("VICTORY_FSR_MV", "2", "title, negate, flipy or render"),
            ("VICTORY_FSR_PROVIDER", "2", "4 or 3"),
        ] {
            let error = format!("{:#}", temporal(&[(name, value)]).unwrap_err());
            assert!(error.contains(name) && error.contains(says), "{error}");
        }
    }

    #[test]
    fn ray_regeneration_switch_values() {
        assert_eq!(ray_regeneration_from("1"), Some(RayRegeneration::Requested));
        assert_eq!(ray_regeneration_from(" 1 "), Some(RayRegeneration::Requested));
        assert_eq!(ray_regeneration_from("unverified"), Some(RayRegeneration::Unverified));
        assert_eq!(ray_regeneration_from("0"), Some(RayRegeneration::Off));
        assert_eq!(ray_regeneration_from(""), Some(RayRegeneration::Off));
        assert_eq!(ray_regeneration_from("on"), None);
    }

    /// FSR native on Series S makes Series S's graphics heap Series X's, and
    /// nothing else of the rows; other presets and Series X leave them be.
    /// (With the retail image only: `VICTORY_DISPLAY_PROFILE_TEST_IMAGE`.)
    #[test]
    fn series_s_native_grows_the_graphics_heap_alone() {
        let Some(path) = std::env::var_os("VICTORY_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let rows = |image: &mut PreparedImage| *field::<{ 2 * HEAP_ROW as usize }>(image, HEAP_ROWS).unwrap();
        let mut stock = victory_loader::prepare(&bytes).unwrap();
        let before = rows(&mut stock);
        let mut image = victory_loader::prepare(&bytes).unwrap();
        prepare_fsr(&mut image, FsrProfile { preset: FsrPreset::Native, output: None, series_s: true }).unwrap();
        let after = rows(&mut image);
        let q = |r: &[u8; 160], at: u32| u64::from_le_bytes(r[at as usize..at as usize + 8].try_into().unwrap());
        assert_eq!(q(&after, GRAPHICS_HEAP), SERIES_X_GRAPHICS);
        let pages = *field::<10>(&mut image, TRANSIENT_PAGES).unwrap();
        assert_eq!(pages, [0xb8, 0x60, 0x2c, 0, 0, 0xbe, 0x60, 0x2c, 0, 0]);
        assert_eq!(q(&after, 0), SERIES_S_TOTAL + SERIES_X_GRAPHICS - SERIES_S_GRAPHICS);
        for at in (8..2 * HEAP_ROW).step_by(8).filter(|&at| at != GRAPHICS_HEAP) {
            assert_eq!(q(&after, at), q(&before, at), "row bytes at +{at:#x}");
        }
        for profile in [
            FsrProfile { preset: FsrPreset::Quality, output: None, series_s: true },
            FsrProfile { preset: FsrPreset::Native, output: Some([2560, 1440]), series_s: false },
        ] {
            let mut image = victory_loader::prepare(&bytes).unwrap();
            prepare_fsr(&mut image, profile).unwrap();
            assert_eq!(rows(&mut image), before, "{profile:?}");
            assert_eq!(*field::<10>(&mut image, TRANSIENT_PAGES).unwrap(), TRANSIENT_PAGES_CODE, "{profile:?}");
            assert_eq!(*field::<10>(&mut image, BACK_BUFFER_POOL).unwrap(), BACK_BUFFER_POOL_CODE, "{profile:?}");
        }
        // Series S at a 1440p output: the heaps as above, and a back buffer
        // pool of 146 MB.
        let mut image = victory_loader::prepare(&bytes).unwrap();
        prepare_fsr(&mut image, FsrProfile { preset: FsrPreset::Quality, output: Some([2560, 1440]), series_s: true }).unwrap();
        assert_eq!(q(&rows(&mut image), GRAPHICS_HEAP), SERIES_X_GRAPHICS);
        let pool = *field::<10>(&mut image, BACK_BUFFER_POOL).unwrap();
        assert_eq!(pool[..5], [0xb8, 0, 0, 0x20, 0x09]);
        assert_eq!(pool[5..], BACK_BUFFER_POOL_CODE[5..]);
    }

    #[test]
    fn fsr_presets_leave_the_stock_scanout_and_settings_viewport() {
        let Some(path) = std::env::var_os("VICTORY_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        for output in [[3840, 2160], [2560, 1440], [1920, 1080]] {
            for preset in [
                FsrPreset::Native,
                FsrPreset::Quality,
                FsrPreset::Balanced,
                FsrPreset::Performance,
            ] {
                let profile = FsrProfile { preset, output: Some(output), series_s: false };
                let size = profile.render_size().unwrap();
                let mut image = victory_loader::prepare(&bytes).unwrap();
                let scanout = *field::<5>(&mut image, 0x0247_ad4a).unwrap();
                let settings = *field::<8>(&mut image, 0x0580_48d4).unwrap();
                prepare_fsr(&mut image, profile).unwrap();
                assert_eq!(*field::<16>(&mut image, SDR_MODE).unwrap(), STOCK_SDR_MODE);
                assert_eq!(*field::<5>(&mut image, 0x0247_ad4a).unwrap(), scanout);
                assert_eq!(*field::<8>(&mut image, 0x0580_48d4).unwrap(), settings);
                assert_eq!(
                    *field::<4>(&mut image, 0x007e_9422).unwrap(),
                    7u32.to_le_bytes()
                );
                assert_eq!(
                    *field::<4>(&mut image, 0x028e_f69b).unwrap(),
                    u32::from(preset.mode()).to_le_bytes()
                );
                // The output sites stay the title's until load.
                assert_eq!(
                    super::bytes(&mut image, OUTPUT.at as u32, OUTPUT.bytes.len()).unwrap(),
                    OUTPUT.bytes
                );
                let disp = i32::from_le_bytes(*field::<4>(&mut image, 0x028e_f6b6).unwrap());
                let reference = 0x028e_f6ba_u32.wrapping_add_signed(disp);
                let scale = f32::from_le_bytes(*field::<4>(&mut image, reference).unwrap());
                assert_eq!(output.map(|w| (w as f32 * scale) as u32), size);
            }
        }
    }
}
