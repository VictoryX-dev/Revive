//! Letterbox bars and frame generation (`VICTORY_FG_BARS`, on with
//! `VICTORY_FSR_FG`).
//!
//! In cutscenes the title draws black bars over the top and bottom of a
//! picture it rendered and upscaled whole (its upscaler's output stays the
//! full screen: 1280x720 to 1920x1080 in the run of 2026-11-29 23:18, bars
//! or not). FSR frame generation moves pixels by the title's motion vectors,
//! which run under the bars too, so the scenery's colours are pulled into
//! the bars along their edges: a strip of streaks in the black bar of every
//! generated picture. AMD's frame-interpolation guide ("Letterboxing or
//! pillarboxing") names this case: `generationRect` only helps when the
//! upscaler's own output is the smaller picture; a smaller rect over a
//! full-screen upscale misplaces every motion vector.
//!
//! So the bars are put back after the generation instead. At each present
//! two narrow strips near the left and right edges of the presented picture
//! (and of the picture without the interface, to tell where the bars are
//! drawn) are copied into a read-back buffer; a few presents later their
//! rows say how many rows at the top and the bottom are black across both
//! ([`extent`]); three such readings in a row that agree make the bars
//! ([`Steady`]). While there are bars, the presenter copies those rows of
//! the presented picture into a buffer of ours (four in turn), and the swap
//! chain's present callback copies them over every generated picture of
//! that present (`crate::framegen`): the generated picture shows the real
//! picture's bars, and whatever the title drew in them (subtitles), as the
//! real picture after it does. A buffer, not a texture: it is written on
//! our queue and read on the swap chain's present queue, and a buffer has
//! no state to carry between them (each queue promotes it from common).
//!
//! What a wrong reading costs: rows taken from the real picture instead of
//! the generated one, which are not interpolated (as FSR does itself outside
//! its rect). Bars that go away are dropped at the first reading without
//! them (a few presents late).

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// `VICTORY_FG_BARS` (on; `0` off; A/B-able in diagnostics builds).
pub(crate) fn wanted() -> bool {
    crate::toggled!("VICTORY_FG_BARS")
}

/// Pixels of each strip read across a row.
pub(crate) const STRIP: u32 = 64;

/// Readings that must agree before bars are taken.
const AGREE: usize = 3;

/// Rows two readings of one bar may differ by.
const SLACK: u32 = 2;

/// Where the two strips of a picture `width` wide start: a 32nd of the
/// width in from each edge (subtitles are not drawn there), `None` if the
/// picture is too narrow for them.
pub(crate) fn strips(width: u32) -> Option<[u32; 2]> {
    let inset = width / 32;
    (width >= 4 * STRIP && inset + STRIP <= width / 2).then(|| [inset, width - inset - STRIP])
}

/// Bytes of a pixel of `format`, if its black can be told.
pub(crate) fn pixel_bytes(format: DXGI_FORMAT) -> Option<u32> {
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM => Some(4),
        DXGI_FORMAT_R16G16B16A16_FLOAT => Some(8),
        _ => None,
    }
}

/// A row pitch for a strip of `format`, as a footprint needs it.
pub(crate) fn pitch(format: DXGI_FORMAT) -> Option<u32> {
    pixel_bytes(format).map(|b| (STRIP * b).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT))
}

fn half(bits: u16) -> f32 {
    let exponent = (bits >> 10) & 0x1f;
    let mantissa = f32::from(bits & 0x3ff);
    let magnitude = match exponent {
        0 => mantissa * 2f32.powi(-24),
        0x1f => f32::INFINITY,
        e => (1.0 + mantissa / 1024.0) * 2f32.powi(i32::from(e) - 15),
    };
    if bits & 0x8000 != 0 { -magnitude } else { magnitude }
}

/// Whether the pixel `px` of `format` is black: each colour at most 2 of
/// 255 (alpha left out); `None` for a format this does not read.
pub(crate) fn black(format: DXGI_FORMAT, px: &[u8]) -> Option<bool> {
    Some(match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM => px.get(..3)?.iter().all(|&c| c <= 2),
        DXGI_FORMAT_R10G10B10A2_UNORM => {
            let v = u32::from_le_bytes(px.get(..4)?.try_into().ok()?);
            [0, 10, 20].iter().all(|&s| (v >> s) & 0x3ff <= 8)
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT => (0..3).all(|i| {
            let c = half(u16::from_le_bytes([px[2 * i], px[2 * i + 1]]));
            c.abs() <= 2.0 / 255.0
        }),
        _ => return None,
    })
}

/// Whether each row of a strip read back (`rows` rows `pitch` apart) is
/// black across its [`STRIP`] pixels.
pub(crate) fn black_rows(format: DXGI_FORMAT, bytes: &[u8], pitch: usize, rows: usize) -> Option<Vec<bool>> {
    let px = pixel_bytes(format)? as usize;
    (0..rows)
        .map(|r| {
            let row = bytes.get(r * pitch..r * pitch + STRIP as usize * px)?;
            row.chunks_exact(px).try_fold(true, |all, p| Some(all && black(format, p)?))
        })
        .collect()
}

/// The bars a reading shows: rows black at the top and at the bottom (each
/// row black in every strip, `black[r]`). A side counts from a 40th of the
/// height (at least 8 rows) to a quarter of it; a picture black all through
/// (a fade) has none.
pub(crate) fn extent(black: &[bool]) -> [u32; 2] {
    let h = black.len();
    let top = black.iter().take_while(|&&b| b).count();
    if top == h {
        return [0, 0];
    }
    let bottom = black.iter().rev().take_while(|&&b| b).count();
    let (least, most) = ((h / 40).max(8), h / 4);
    [top, bottom].map(|n| if (least..=most).contains(&n) { n as u32 } else { 0 })
}

/// The last readings, and the bars they agree on.
#[derive(Default)]
pub(crate) struct Steady {
    readings: std::collections::VecDeque<[u32; 2]>,
}

impl Steady {
    /// Takes a reading; the bars now: on each side, the fewest rows of the
    /// last [`AGREE`] readings if they all have that bar and differ by at
    /// most [`SLACK`] rows, else none.
    pub(crate) fn read(&mut self, reading: [u32; 2]) -> [u32; 2] {
        self.readings.push_back(reading);
        if self.readings.len() > AGREE {
            self.readings.pop_front();
        }
        [0, 1].map(|side| {
            let rows = self.readings.iter().map(|r| r[side]);
            let (least, most) = (rows.clone().min().unwrap_or(0), rows.max().unwrap_or(0));
            if self.readings.len() == AGREE && least > 0 && most - least <= SLACK { least } else { 0 }
        })
    }

    /// No reading can be had (another size, the switch off): no bars.
    pub(crate) fn forget(&mut self) {
        self.readings.clear();
    }
}

/// Where the bars of a reading are drawn: in the title's scene (the picture
/// without the interface is black there too) or in its interface plane
/// (it is not). `scene_black[r]`: that picture's rows; `None` without it.
pub(crate) fn drawn_in(bars: [u32; 2], scene_black: Option<&[bool]>) -> &'static str {
    let Some(scene) = scene_black else {
        return "unknown (no picture without the interface)";
    };
    let h = scene.len();
    let rows = (0..bars[0] as usize).chain(h - bars[1] as usize..h);
    let (mut black, mut all) = (0usize, 0usize);
    for r in rows {
        all += 1;
        black += usize::from(scene[r]);
    }
    match (black, all) {
        (_, 0) => "nowhere",
        (b, a) if b == a => "the scene plane (the picture without the interface is black there too)",
        (0, _) => "the interface plane (the scene goes on under them)",
        _ => "both planes (partly under the interface)",
    }
}

/// Where a picture's bars go in a buffer: the row pitch, and where the
/// bottom bar's rows begin (the top bar's at 0), and the bytes in all.
pub(crate) fn layout(width: u32, format: DXGI_FORMAT, [top, bottom]: [u32; 2]) -> Option<(u32, u64, u64)> {
    let pitch = (width * pixel_bytes(format)?).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
    let below = (u64::from(top) * u64::from(pitch)).next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT));
    Some((pitch, below, below + u64::from(bottom) * u64::from(pitch)))
}

/// What a present's generated pictures get back: the rows of the bars
/// (`top` rows from the top, `bottom` from the bottom) of a picture of
/// `size` and `format`, in `buffer` as [`layout`] places them.
#[derive(Clone)]
pub(crate) struct Restore {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) top: u32,
    pub(crate) bottom: u32,
    pub(crate) size: (u32, u32),
    pub(crate) format: DXGI_FORMAT,
}

// SAFETY: a free-threaded resource, read by the card only.
unsafe impl Send for Restore {}

impl Restore {
    /// Copies the bars of `picture` (copy source) into the buffer (`into`)
    /// or from the buffer over `picture` (copy destination).
    ///
    /// # Safety
    /// An open list; a live texture of the restore's size and format in
    /// the state said; the buffer in the common state (promoted).
    pub(crate) unsafe fn copy(&self, list: &ID3D12GraphicsCommandList, picture: &ID3D12Resource, into: bool) {
        let (width, height) = self.size;
        let Some((pitch, below, _)) = layout(width, self.format, [self.top, self.bottom]) else {
            return;
        };
        for (y, rows, offset) in [(0, self.top, 0), (height - self.bottom, self.bottom, below)] {
            if rows == 0 {
                continue;
            }
            let placed = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: borrowed for the call; the location does not release it.
                pResource: unsafe { std::mem::transmute_copy(&self.buffer) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: offset,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: self.format,
                            Width: width,
                            Height: rows,
                            Depth: 1,
                            RowPitch: pitch,
                        },
                    },
                },
            };
            let whole = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above.
                pResource: unsafe { std::mem::transmute_copy(picture) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            // SAFETY: as the caller says.
            unsafe {
                if into {
                    let part = D3D12_BOX { left: 0, top: y, front: 0, right: width, bottom: y + rows, back: 1 };
                    list.CopyTextureRegion(&placed, 0, 0, 0, &whole, Some(&part));
                } else {
                    let part = D3D12_BOX { left: 0, top: 0, front: 0, right: width, bottom: rows, back: 1 };
                    list.CopyTextureRegion(&whole, 0, y, 0, &placed, Some(&part));
                }
            }
        }
    }
}

/// A buffer on the card of `bytes`, in the common state.
pub(crate) fn buffer(device: &ID3D12Device, bytes: u64) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a buffer of ours (zeroed, as committed ones are).
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)?;
    }
    made.ok_or_else(windows::core::Error::empty)
}

/// One read-back of the strips: the buffer, the submission after which it
/// can be read (0: at once), the picture's height and format, and whether
/// the picture without the interface was read too.
struct Slot {
    buffer: ID3D12Resource,
    after: u64,
    taken: Option<(u32, DXGI_FORMAT, bool)>,
}

/// The presenter's watch on the bars.
pub(crate) struct Watch {
    slots: Vec<Slot>,
    /// Size and format the slots were made for.
    made_for: (u32, u32, DXGI_FORMAT),
    steady: Steady,
    bars: [u32; 2],
    buffers: Vec<ID3D12Resource>,
    next_buffer: usize,
    said: u32,
}

/// Read-backs in the air at once.
const SLOTS: usize = 4;
/// Buffers of bars in turn (a present's generated pictures read one while
/// the next presents are made).
const BUFFERS: usize = 4;

impl Watch {
    pub(crate) fn new() -> Self {
        Watch {
            slots: Vec::new(),
            made_for: (0, 0, DXGI_FORMAT_UNKNOWN),
            steady: Steady::default(),
            bars: [0, 0],
            buffers: Vec::new(),
            next_buffer: 0,
            said: 0,
        }
    }

    /// Reads what has come back, and records on `list` the strips of `back`
    /// (`size`, `format`, in the copy-destination state, left so) and of
    /// `hudless` (in the all-shader-resource state, left so) into a free
    /// read-back, and with bars their rows into one of our buffers, which
    /// is returned for the present's generated pictures, with the read-back
    /// used ([`Watch::sent`] says when it can be read). `finished`: the last
    /// submission the card has run.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record(
        &mut self,
        host: &crate::host::Host,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        hudless: Option<&ID3D12Resource>,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
        finished: u64,
        frame: u64,
    ) -> (Option<usize>, Option<Restore>) {
        let (Some(xs), Some(pitch)) = (strips(width), pitch(format)) else {
            self.steady.forget();
            self.bars = [0, 0];
            return (None, None);
        };
        if self.made_for != (width, height, format) {
            // Every submission was waited for at a resize: nothing reads them.
            self.slots.clear();
            self.buffers.clear();
            self.steady.forget();
            self.bars = [0, 0];
            self.made_for = (width, height, format);
        }
        self.take_readings(height, pitch, finished, frame);
        let size = 4 * u64::from(pitch) * u64::from(height);
        if self.slots.len() < SLOTS && self.slots.iter().all(|s| s.taken.is_some()) {
            if let Some(buffer) = host.read_back_buffer(size) {
                self.slots.push(Slot { buffer, after: 0, taken: None });
            }
        }
        let free = self.slots.iter().position(|s| s.taken.is_none());
        // SAFETY: an open list of the presenter's; live textures in the
        // states said; a read-back no submission in the air writes.
        unsafe {
            let copy_source = D3D12_RESOURCE_STATE_COPY_SOURCE;
            let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST;
            let read = D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE;
            let mut pre = vec![crate::host::transition(back, copy_dest, copy_source)];
            if let (Some(h), Some(_)) = (hudless, free) {
                pre.push(crate::host::transition(h, read, copy_source));
            }
            list.ResourceBarrier(&pre);
            if let Some(i) = free {
                let slot = &mut self.slots[i];
                let pictures = [Some(back), hudless];
                for (p, picture) in pictures.iter().enumerate() {
                    let Some(picture) = picture else { continue };
                    for (s, &x) in xs.iter().enumerate() {
                        let offset = (2 * p + s) as u64 * u64::from(pitch) * u64::from(height);
                        let target = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(&slot.buffer),
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                    Offset: offset,
                                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                        Format: format,
                                        Width: STRIP,
                                        Height: height,
                                        Depth: 1,
                                        RowPitch: pitch,
                                    },
                                },
                            },
                        };
                        let source = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(*picture),
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                        };
                        let part = D3D12_BOX { left: x, top: 0, front: 0, right: x + STRIP, bottom: height, back: 1 };
                        list.CopyTextureRegion(&target, 0, 0, 0, &source, Some(&part));
                    }
                }
                slot.taken = Some((height, format, hudless.is_some()));
                slot.after = u64::MAX;
            }
            let restore = self.restore(host, list, back, (width, height), format);
            let mut post = vec![crate::host::transition(back, copy_source, copy_dest)];
            if let (Some(h), Some(_)) = (hudless, free) {
                post.push(crate::host::transition(h, copy_source, read));
            }
            list.ResourceBarrier(&post);
            (free, restore)
        }
    }

    /// The submission the read-back `slot` went in (0: waited for).
    pub(crate) fn sent(&mut self, slot: Option<usize>, after: u64) {
        if let Some(s) = slot.and_then(|i| self.slots.get_mut(i)) {
            s.after = after;
        }
    }

    fn take_readings(&mut self, height: u32, pitch: u32, finished: u64, frame: u64) {
        for i in 0..self.slots.len() {
            let Some((h, format, with_scene)) = self.slots[i].taken else { continue };
            if self.slots[i].after > finished {
                continue;
            }
            self.slots[i].taken = None;
            if h != height {
                continue;
            }
            let rows = height as usize;
            let part = pitch as usize * rows;
            let mut mapped = std::ptr::null_mut();
            // SAFETY: a read-back the card has finished writing; mapped,
            // read and unmapped here.
            let read = unsafe {
                if self.slots[i].buffer.Map(0, None, Some(&mut mapped)).is_err() {
                    continue;
                }
                let bytes = std::slice::from_raw_parts(mapped.cast::<u8>(), 4 * part);
                let strip = |n: usize| black_rows(format, &bytes[n * part..(n + 1) * part], pitch as usize, rows);
                let both = |a: Option<Vec<bool>>, b: Option<Vec<bool>>| -> Option<Vec<bool>> {
                    Some(a?.iter().zip(b?).map(|(x, y)| *x && y).collect())
                };
                let shown = both(strip(0), strip(1));
                let scene = if with_scene { both(strip(2), strip(3)) } else { None };
                self.slots[i].buffer.Unmap(0, None);
                (shown, scene)
            };
            let (Some(shown), scene) = read else { continue };
            let before = self.bars;
            self.bars = self.steady.read(extent(&shown));
            if self.bars != before && self.said < 40 {
                self.said += 1;
                let origin = drawn_in(self.bars, scene.as_deref());
                if self.bars == [0, 0] {
                    tracing::info!(frame, "frame generation: letterbox bars gone (VICTORY_FG_BARS)");
                } else {
                    tracing::info!(
                        frame,
                        top = self.bars[0],
                        bottom = self.bars[1],
                        drawn_in = origin,
                        "frame generation: letterbox bars found; generated pictures get them back from the real picture (VICTORY_FG_BARS)"
                    );
                }
            }
        }
    }

    /// With bars: their rows of `back` (copy source) into our next buffer.
    unsafe fn restore(
        &mut self,
        host: &crate::host::Host,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) -> Option<Restore> {
        let [top, bottom] = self.bars;
        if top + bottom == 0 {
            return None;
        }
        if self.buffers.is_empty() {
            // Room for the most bars [`extent`] takes: a quarter each side.
            let most = layout(width, format, [height / 4, height / 4])?.2;
            match (0..BUFFERS).map(|_| buffer(&host.device, most)).collect::<windows::core::Result<Vec<_>>>() {
                Ok(made) => self.buffers = made,
                Err(e) => {
                    tracing::warn!(error = %e, "frame generation: no buffer for the letterbox bars; they are left to the generation");
                    self.bars = [0, 0];
                    return None;
                }
            }
        }
        let buffer = self.buffers[self.next_buffer].clone();
        self.next_buffer = (self.next_buffer + 1) % BUFFERS;
        let restore = Restore { buffer, top, bottom, size: (width, height), format };
        // SAFETY: as [`Watch::record`]'s; the buffer is promoted from common.
        unsafe { restore.copy(list, back, true) };
        Some(restore)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(top: usize, bottom: usize, h: usize) -> Vec<bool> {
        (0..h).map(|r| r < top || r >= h - bottom).collect()
    }

    #[test]
    fn cinema_bars_are_read_from_both_edges() {
        // 2.39:1 in 1920x1080: 138 rows each.
        assert_eq!(extent(&rows(138, 138, 1080)), [138, 138]);
        // Only the bottom.
        assert_eq!(extent(&rows(0, 140, 1080)), [0, 140]);
    }

    #[test]
    fn thin_lines_tall_blacks_and_fades_are_not_bars() {
        assert_eq!(extent(&rows(3, 5, 1080)), [0, 0], "a few dark rows");
        assert_eq!(extent(&rows(400, 400, 1080)), [0, 0], "more than a quarter");
        assert_eq!(extent(&vec![true; 1080]), [0, 0], "a black picture");
        assert_eq!(extent(&vec![false; 1080]), [0, 0]);
    }

    #[test]
    fn bars_are_taken_after_three_readings_that_agree_and_dropped_at_once() {
        let mut s = Steady::default();
        assert_eq!(s.read([138, 138]), [0, 0]);
        assert_eq!(s.read([138, 139]), [0, 0]);
        assert_eq!(s.read([139, 138]), [138, 138]);
        assert_eq!(s.read([138, 0]), [138, 0], "the bottom one went");
        assert_eq!(s.read([0, 0]), [0, 0]);
        // Readings that wander more than the slack are not bars.
        let mut s = Steady::default();
        for r in [100, 120, 140] {
            assert_eq!(s.read([r, r]), [0, 0]);
        }
    }

    #[test]
    fn black_is_told_in_each_format_the_swap_chain_has() {
        let rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
        assert_eq!(black(rgba, &[0, 1, 2, 255]), Some(true));
        assert_eq!(black(rgba, &[0, 0, 3, 255]), Some(false));
        let r10 = DXGI_FORMAT_R10G10B10A2_UNORM;
        assert_eq!(black(r10, &(3u32 << 30 | 8 << 20 | 8 << 10 | 8).to_le_bytes()), Some(true));
        assert_eq!(black(r10, &(9u32 << 10).to_le_bytes()), Some(false));
        let fp16 = DXGI_FORMAT_R16G16B16A16_FLOAT;
        // 0, -0, 0.004 and 1.0 alpha.
        let px = [0x0000u16, 0x8000, 0x1c19, 0x3c00].iter().flat_map(|h| h.to_le_bytes()).collect::<Vec<_>>();
        assert_eq!(black(fp16, &px), Some(true));
        let px = [0x0000u16, 0x2400, 0, 0x3c00].iter().flat_map(|h| h.to_le_bytes()).collect::<Vec<_>>();
        assert_eq!(black(fp16, &px), Some(false), "1/64");
        assert_eq!(black(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, &[0; 4]), None);
    }

    #[test]
    fn a_strip_is_black_only_if_every_pixel_is() {
        let rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
        let pitch = pitch(rgba).unwrap() as usize;
        assert_eq!(pitch, 256);
        let mut bytes = vec![0u8; pitch * 3];
        bytes[pitch + 63 * 4] = 40; // the last pixel of row 1
        assert_eq!(black_rows(rgba, &bytes, pitch, 3), Some(vec![true, false, true]));
    }

    #[test]
    fn the_bars_are_laid_out_as_copies_need() {
        let rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
        // 1920 RGBA pixels are 7680 bytes, already a multiple of 256.
        assert_eq!(layout(1920, rgba, [138, 138]), Some((7680, 138 * 7680, 2 * 138 * 7680)));
        // A pitch that is not a multiple of 512 (21 x 256) moves the bottom
        // bar after an odd number of rows to the next 512 bytes.
        let (pitch, below, bytes) = layout(1344, rgba, [1, 2]).unwrap();
        assert_eq!(pitch, 5376);
        assert_eq!(below, 5632);
        assert_eq!(bytes, below + 2 * 5376);
        assert_eq!(layout(1920, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, [1, 1]), None);
    }

    #[test]
    fn the_strips_keep_off_the_middle() {
        assert_eq!(strips(1920), Some([60, 1920 - 60 - 64]));
        assert_eq!(strips(200), None);
    }

    /// On the card: a picture with bars is read until they are taken, and
    /// the rows kept, put back over a grey picture, read as the same bars.
    #[test]
    fn bars_drawn_on_the_card_are_found_kept_and_put_back() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping letterbox read-back: no D3D12 device");
            return;
        };
        let (w, h, format) = (1920u32, 1080u32, DXGI_FORMAT_R8G8B8A8_UNORM);
        let texture = |state: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(w),
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let mut made = None;
            unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }.unwrap();
            made.unwrap()
        };
        let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
        let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let read = D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE;
        // The shown picture: grey, with 138 black rows at the top and the
        // bottom; the picture without the interface: grey all through (the
        // bars are in the interface plane); a second picture, grey.
        let (shown, scene, other) = (texture(target), texture(target), texture(target));
        let run = |record: &mut dyn FnMut(&ID3D12GraphicsCommandList)| {
            let list = host.new_list().unwrap();
            record(&list.list);
            list.close();
            host.execute(&[&list]);
            unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
        };
        run(&mut |l| unsafe {
            let grey = [0.5, 0.5, 0.5, 1.0];
            for t in [&shown, &scene, &other] {
                l.ClearRenderTargetView(host.rtv(Some(t), None), &grey, None);
            }
            let bars = [(0, 138), (h as i32 - 138, h as i32)].map(|(top, bottom)| windows::Win32::Foundation::RECT {
                left: 0,
                top,
                right: w as i32,
                bottom,
            });
            l.ClearRenderTargetView(host.rtv(Some(&shown), None), &[0.0, 0.0, 0.0, 1.0], Some(&bars));
            l.ResourceBarrier(&[
                crate::host::transition(&shown, target, copy_dest),
                crate::host::transition(&scene, target, read),
                crate::host::transition(&other, target, copy_dest),
            ]);
        });
        let watch = |picture: &ID3D12Resource, hudless: Option<&ID3D12Resource>| -> Option<Restore> {
            let mut watch = Watch::new();
            let mut last = None;
            for frame in 0..5 {
                let got = std::cell::RefCell::new((None, None));
                run(&mut |l| *got.borrow_mut() = watch.record(host, l, picture, hudless, (w, h), format, 0, frame));
                let (slot, restore) = got.into_inner();
                watch.sent(slot, 0);
                last = restore.or(last);
            }
            last
        };
        let kept = watch(&shown, Some(&scene)).expect("the bars were taken");
        assert_eq!((kept.top, kept.bottom, kept.size), (138, 138, (w, h)));
        run(&mut |l| unsafe { kept.copy(l, &other, false) });
        let again = watch(&other, None).expect("the bars put back are bars");
        assert_eq!((again.top, again.bottom), (138, 138));
    }

    #[test]
    fn where_the_bars_are_drawn_is_told_by_the_picture_without_the_interface() {
        let h = 1080;
        assert!(drawn_in([138, 138], Some(&rows(138, 138, h))).starts_with("the scene plane"));
        assert!(drawn_in([138, 138], Some(&vec![false; h])).starts_with("the interface plane"));
        assert!(drawn_in([138, 138], Some(&rows(138, 0, h))).starts_with("both"));
        assert!(drawn_in([138, 138], None).starts_with("unknown"));
    }
}
