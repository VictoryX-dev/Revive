//! One operator-triggered, fence-checked capture of the actual upscaler colours.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R9G9B9E5_SHAREDEXP, DXGI_FORMAT_R16G16B16A16_FLOAT,
};

use crate::host::HostList;

const MAX_BYTES: usize = 16 << 20;
const FENCE_TIMEOUT: Duration = Duration::from_millis(200);
static CLAIMED: AtomicBool = AtomicBool::new(false);
static RECORDED: AtomicBool = AtomicBool::new(false);
static HOTKEY_READY: AtomicBool = AtomicBool::new(false);
static HOTKEY_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Claims one capture after F9 in the focused title window or an empty marker.
pub(crate) fn claim() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    if CLAIMED.load(Ordering::Acquire) {
        return None;
    }
    let dir = DIR
        .get_or_init(|| {
            let path = PathBuf::from(std::env::var_os("VICTORY_FSR_COLOR_CAPTURE")?);
            if path.is_absolute()
                && let Ok(dir) = path.canonicalize()
                && dir.is_dir()
                && outside_workspace(&dir)
            {
                HOTKEY_READY.store(true, Ordering::Release);
                return Some(dir);
            }
            tracing::warn!(
                "FSR colour capture requires an existing absolute directory outside the repository"
            );
            None
        })
        .as_deref()?;
    let go = dir.join("go");
    let marker = std::fs::symlink_metadata(&go).is_ok_and(|m| m.is_file() && m.len() == 0);
    if !marker && !HOTKEY_REQUESTED.load(Ordering::Acquire) {
        return None;
    }
    let done = dir.join("go.done");
    if (marker && std::fs::symlink_metadata(&done).is_ok())
        || CLAIMED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return None;
    }
    if marker && let Err(error) = std::fs::rename(go, done) {
        CLAIMED.store(false, Ordering::Release);
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(
            || tracing::warn!(%error, "FSR colour capture could not consume the marker"),
        );
        return None;
    }
    let trigger = if marker { "go" } else { "F9" };
    tracing::info!(directory = %dir.display(), trigger, "FSR colour capture claimed");
    Some(dir)
}

pub(crate) fn request_from_window() {
    if HOTKEY_READY.load(Ordering::Acquire) && !CLAIMED.load(Ordering::Acquire) {
        HOTKEY_REQUESTED.store(true, Ordering::Release);
    }
}

pub(crate) fn has_recorded() -> bool {
    RECORDED.load(Ordering::Acquire)
}

pub(crate) fn recorded() {
    RECORDED.store(true, Ordering::Release);
}

pub(crate) fn discarded() {
    if RECORDED.swap(false, Ordering::AcqRel) {
        tracing::warn!("FSR colour capture list was discarded before a verified submission");
    }
}

pub(crate) struct Readback {
    buffer: ID3D12Resource,
    format: i32,
    extent: [u32; 2],
    offset: usize,
    row_pitch: usize,
    row_bytes: usize,
}

/// Records the exact active mip-0 extent of a single-slice colour texture.
/// The caller has already made the texture a copy source on this list.
pub(crate) fn record(
    list: &HostList,
    device: &ID3D12Device,
    texture: &ID3D12Resource,
    active: [u32; 2],
) -> Option<Readback> {
    // SAFETY: the caller holds this resource while recording.
    let desc = unsafe { texture.GetDesc() };
    let bytes_per_pixel = match desc.Format {
        DXGI_FORMAT_R16G16B16A16_FLOAT => 8,
        DXGI_FORMAT_R9G9B9E5_SHAREDEXP => 4,
        _ => {
            tracing::warn!(
                format = desc.Format.0,
                "FSR colour capture skipped an unsupported format"
            );
            return None;
        }
    };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
        || desc.Width != u64::from(active[0])
        || desc.Height != active[1]
        || active.contains(&0)
    {
        tracing::warn!(
            ?active,
            width = desc.Width,
            height = desc.Height,
            "FSR colour capture requires a single-slice, single-sample texture matching the active extent"
        );
        return None;
    }
    let row_bytes = (active[0] as usize).checked_mul(bytes_per_pixel)?;
    let row_pitch =
        row_bytes.checked_next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT as usize)?;
    let rows = active[1] as usize;
    if row_pitch
        .checked_mul(rows)
        .is_none_or(|size| size > MAX_BYTES)
    {
        tracing::warn!(
            ?active,
            format = desc.Format.0,
            "FSR colour capture stage exceeds 16 MiB"
        );
        return None;
    }
    let Some((buffer, footprint)) = super::read_back(device, &list.list, texture) else {
        tracing::warn!(
            ?active,
            "FSR colour capture could not allocate a readback buffer"
        );
        return None;
    };
    // Keep the command's destination through list recycle even if the
    // submission receipt is missing, the device goes away or the wait expires.
    list.keep(&buffer);
    let offset = usize::try_from(footprint.Offset).ok()?;
    let end = offset.checked_add(mapped_extent(rows, row_pitch, row_bytes)?)?;
    // SAFETY: the freshly allocated readback buffer is live.
    let capacity = unsafe { buffer.GetDesc() }.Width;
    if footprint.Footprint.Format != desc.Format
        || footprint.Footprint.Width != active[0]
        || footprint.Footprint.Height != active[1]
        || footprint.Footprint.Depth != 1
        || footprint.Footprint.RowPitch as usize != row_pitch
        || capacity < end as u64
        || capacity > MAX_BYTES as u64
    {
        tracing::warn!(
            ?active,
            capacity,
            "FSR colour capture received an unexpected readback footprint"
        );
        return None;
    }
    Some(Readback {
        buffer,
        format: desc.Format.0,
        extent: active,
        offset,
        row_pitch,
        row_bytes,
    })
}

pub(crate) struct Probe {
    pub(crate) dir: &'static Path,
    pub(crate) input: Readback,
    pub(crate) output: Option<Readback>,
    pub(crate) render: [u32; 2],
    pub(crate) upscale: [u32; 2],
    pub(crate) pre_exposure: f32,
    pub(crate) jitter: [f32; 2],
    pub(crate) title_list: usize,
    pub(crate) asked_when_recorded: u64,
}

fn mapped_extent(rows: usize, row_pitch: usize, row_bytes: usize) -> Option<usize> {
    if row_bytes == 0 || row_bytes > row_pitch {
        return None;
    }
    rows.checked_sub(1)?
        .checked_mul(row_pitch)?
        .checked_add(row_bytes)
}

fn unpadded_rows(
    source: &[u8],
    rows: usize,
    row_pitch: usize,
    row_bytes: usize,
) -> Option<Vec<u8>> {
    let required = mapped_extent(rows, row_pitch, row_bytes)?;
    if required > source.len() || required > MAX_BYTES {
        return None;
    }
    let mut packed = Vec::with_capacity(rows * row_bytes);
    for row in 0..rows {
        let start = row * row_pitch;
        packed.extend_from_slice(&source[start..start + row_bytes]);
    }
    Some(packed)
}

struct Colour {
    extent: [u32; 2],
    format: i32,
    row_bytes: usize,
    pixels: Vec<u8>,
}

impl Readback {
    /// The caller has checked this copy's fence and holds the submission
    /// lock, so a replay cannot write to the buffer while this runs.
    fn colours(self) -> Option<Colour> {
        let rows = self.extent[1] as usize;
        let len = mapped_extent(rows, self.row_pitch, self.row_bytes)?;
        let range = D3D12_RANGE {
            Begin: self.offset,
            End: self.offset.checked_add(len)?,
        };
        let mut data = std::ptr::null_mut();
        // SAFETY: validated footprint, a completed copy, and a live readback buffer.
        let pixels = unsafe {
            self.buffer.Map(0, Some(&range), Some(&mut data)).ok()?;
            let pixels = if data.is_null() {
                None
            } else {
                let source = std::slice::from_raw_parts(data.cast::<u8>().add(self.offset), len);
                unpadded_rows(source, rows, self.row_pitch, self.row_bytes)
            };
            self.buffer
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            pixels?
        };
        Some(Colour {
            extent: self.extent,
            format: self.format,
            row_bytes: self.row_bytes,
            pixels,
        })
    }
}

/// Called once under the submission lock, after the list's queue signal.
pub(crate) fn finish(probe: Probe, fence: &ID3D12Fence, value: Option<u64>) {
    RECORDED.store(false, Ordering::Release);
    let Some(value) = value else {
        tracing::warn!("FSR colour capture was submitted without a verified fence signal");
        return;
    };
    let began = Instant::now();
    let completed = loop {
        // SAFETY: the host's fence is live under its submission lock.
        let completed = unsafe { fence.GetCompletedValue() };
        if crate::host::fence_reached(completed, value) {
            break completed;
        }
        if completed == u64::MAX || began.elapsed() >= FENCE_TIMEOUT {
            tracing::warn!(
                fence = value,
                completed_fence = completed,
                wait_us = began.elapsed().as_micros() as u64,
                "FSR colour capture could not verify GPU completion"
            );
            return;
        }
        std::thread::sleep(
            Duration::from_millis(1).min(FENCE_TIMEOUT.saturating_sub(began.elapsed())),
        );
    };
    let wait_us = began.elapsed().as_micros() as u64;
    let Probe {
        dir,
        input,
        output,
        render,
        upscale,
        pre_exposure,
        jitter,
        title_list,
        asked_when_recorded,
    } = probe;
    let Some(input) = input.colours() else {
        tracing::warn!(
            fence = value,
            wait_us,
            "FSR colour capture input could not be mapped"
        );
        return;
    };
    let output = output.and_then(|back| match back.colours() {
        Some(colour) => Some(colour),
        None => {
            tracing::warn!(
                fence = value,
                "FSR colour capture output could not be mapped"
            );
            None
        }
    });
    let overhead_us = began.elapsed().as_micros() as u64;
    tracing::info!(
        title_list,
        asked_when_recorded,
        fence = value,
        completed_fence = completed,
        wait_us,
        overhead_us,
        input_bytes = input.pixels.len(),
        output_bytes = output.as_ref().map_or(0, |colour| colour.pixels.len()),
        "FSR colour capture copied completed GPU rows"
    );
    let write = move || {
        let written = (|| -> io::Result<()> {
            write_new(dir, "fsr-input.raw", &input.pixels)?;
            if let Some(output) = &output {
                write_new(dir, "fsr-output.raw", &output.pixels)?;
            }
            let mut metadata = format!(
                "fence={value}\ncompleted_fence={completed}\nwait_us={wait_us}\noverhead_us={overhead_us}\ntitle_list={title_list:#x}\nasked_when_recorded={asked_when_recorded}\nrender_width={}\nrender_height={}\nupscale_width={}\nupscale_height={}\npre_exposure={pre_exposure}\njitter_x={}\njitter_y={}\n",
                render[0], render[1], upscale[0], upscale[1], jitter[0], jitter[1],
            );
            metadata.push_str(&stage_metadata("input", &input));
            if let Some(output) = &output {
                metadata.push_str(&stage_metadata("output", output));
            } else {
                metadata.push_str("output_captured=false\n");
            }
            write_new(dir, "fsr-color.txt", metadata.as_bytes())
        })();
        match written {
            Ok(()) => {
                tracing::info!(directory = %dir.display(), fence = value, "FSR colour capture saved")
            }
            Err(error) => {
                tracing::warn!(directory = %dir.display(), fence = value, %error, "FSR colour capture write failed")
            }
        }
    };
    if let Err(error) = std::thread::Builder::new()
        .name("victory-fsr-color".into())
        .spawn(write)
    {
        tracing::warn!(fence = value, %error, "FSR colour capture writer could not start");
    }
}

fn stage_metadata(stage: &str, colour: &Colour) -> String {
    format!(
        "{stage}_captured=true\n{stage}_width={}\n{stage}_height={}\n{stage}_format={}\n{stage}_row_bytes={}\n{stage}_bytes={}\n",
        colour.extent[0],
        colour.extent[1],
        colour.format,
        colour.row_bytes,
        colour.pixels.len(),
    )
}

fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let dir = dir.canonicalize()?;
    if !outside_workspace(&dir) {
        return Err(io::Error::other(
            "FSR colour capture destination is inside a repository",
        ));
    }
    let path = dir.join(name);
    victory_core::ensure_outside_repo(&path).map_err(io::Error::other)?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(bytes)
}

fn outside_workspace(dir: &Path) -> bool {
    // The Rust workspace marker is under runtime/. The checkout's .git
    // also covers sibling folders, including ignored distribution folders.
    victory_core::ensure_outside_repo(dir).is_ok()
        && !dir
            .ancestors()
            .any(|ancestor| ancestor.join(".git").exists())
}

#[cfg(test)]
mod tests {
    use super::{mapped_extent, unpadded_rows};

    #[test]
    fn capture_drops_padding_and_accepts_an_unpadded_final_row() {
        let padded = [1, 2, 0, 0, 3, 4];
        assert_eq!(unpadded_rows(&padded, 2, 4, 2), Some(vec![1, 2, 3, 4]));
        assert_eq!(unpadded_rows(&padded[..5], 2, 4, 2), None);
        assert_eq!(mapped_extent(2, 2, 3), None);
        assert_eq!(mapped_extent(2, usize::MAX, 1), None);
    }
}
