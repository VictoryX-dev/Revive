//! Diagnostics: the run's numbers on the picture (`VICTORY_PANEL=1`; off by
//! default; F3 shows and hides it while our window has the focus): a dark HUD
//! in the VictoryX colours in the upper left corner, under a header with the
//! VictoryX mark and the build, with large coloured FPS, live frame-time
//! graph, GPU/VRAM/RAM stats and per-core CPU bars, and at the bottom what the
//! run is (console, FSR version, preset and sizes, frame generation, Ray
//! Regeneration, ray tracing, CPU placement: `crate::runinfo`), so that a
//! screenshot carries them. Made again twice a second from the counters of the frame-rate
//! line, memory and textures; a frame itself only copies the box out of a
//! buffer in the card's memory onto the swap chain's buffer.
//!
//! While host pipelines are being made (`crate::pipeline::making`), a banner
//! at the top of the picture says how many are left, panel shown or not
//! (`VICTORY_COMPILE_BANNER=0`: none). Ported from crossducking/RAZDA4A-XEN
//! b1f01dd028, GPL-3.0.

use std::collections::VecDeque;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F3};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::{Host, HostList, transition};

/// How often the overlay redraws its buffer.
const EVERY: Duration = Duration::from_millis(250);

/// Base 5x7 glyph bitmap size.
const GLYPH: (u32, u32) = (5, 7);

/// Logical canvas dimensions (1x at <=1600p, 2x at 4K).
const BASE_W: u32 = 540;
const BASE_H: u32 = 456;

/// The header band's height, and where the numbers under it begin.
const HEADER_H: u32 = 30;
const BODY_Y: u32 = 34;
/// Where the run's lines begin (under the numbers' last row).
const RUN_Y: u32 = BODY_Y + 350;
// The run's last line (three of 20, 14 tall) ends inside the box.
const _: () = assert!(RUN_Y + 2 + 2 * 20 + 14 <= BASE_H);

/// The banner of pipelines being made, in logical pixels.
const BANNER_W: u32 = 480;
const BANNER_H: u32 = 56;

/// How many recent frames the live frame-time graph keeps.
const HISTORY: usize = 172;

/// The texts are put into one of these in turn: the card reads the others,
/// at most a second old.
const UPLOADS: usize = 4;

// Palette (sRGB 0..255): the VictoryX mark's near-black, white and red, as
// in the launcher (launcher/src/theme.rs); the state colours as before.
const BG: [u8; 3] = [13, 13, 17];
const HEADER_BG: [u8; 3] = [8, 8, 11];
const BORDER: [u8; 3] = [44, 44, 54];
const GRAPH_BG: [u8; 3] = [8, 8, 11];
const GRAPH_GRID: [u8; 3] = [40, 40, 50];
const GRAPH_FLOOR: [u8; 3] = [112, 62, 34];
const BAR_BG: [u8; 3] = [30, 30, 38];
const BAR_FILL_LO: [u8; 3] = [88, 212, 232];
const BAR_FILL_HI: [u8; 3] = [116, 178, 252];
const BRAND: [u8; 3] = [226, 18, 36];
const LABEL: [u8; 3] = [134, 176, 232];
const WHITE: [u8; 3] = [242, 242, 246];
const MUTED: [u8; 3] = [150, 152, 164];
const SEP: [u8; 3] = [98, 100, 112];
const GREEN: [u8; 3] = [138, 236, 72];
const YELLOW: [u8; 3] = [245, 208, 66];
const ORANGE: [u8; 3] = [246, 134, 54];
const RED: [u8; 3] = [242, 76, 66];

fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PANEL"))
}

/// Whether it is shown now.
fn shown() -> &'static AtomicBool {
    static SHOWN: OnceLock<AtomicBool> = OnceLock::new();
    SHOWN.get_or_init(|| AtomicBool::new(asked()))
}

/// Whether the banner of pipelines being made is shown while there are some
/// (`VICTORY_COMPILE_BANNER=0`: never).
fn banner_on() -> bool {
    crate::toggled!("VICTORY_COMPILE_BANNER")
}

/// F3 was pressed since the last call, with one of our windows in front.
fn pressed() -> bool {
    static DOWN: AtomicBool = AtomicBool::new(false);
    // SAFETY: a plain query.
    let down = unsafe { GetAsyncKeyState(i32::from(VK_F3)) } < 0;
    if DOWN.swap(down, Ordering::Relaxed) || !down {
        return false;
    }
    let mut process = 0;
    // SAFETY: plain queries; room for the answer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    process == std::process::id()
}

/// Seven rows of five dots, the leftmost the highest bit.
#[rustfmt::skip]
const fn glyph(c: u8) -> [u8; 7] {
    match c {
        b'0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        b'1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        b'3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        b'4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        b'5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        b'6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        b'7' => [0b11111, 0b00001, 0b00010, 0b00010, 0b00100, 0b00100, 0b00100],
        b'8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        b'9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        b'A' => [0b00100, 0b01010, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001],
        b'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        b'C' => [0b01111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b01111],
        b'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        b'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        b'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        b'G' => [0b01111, 0b10000, 0b10000, 0b10011, 0b10001, 0b10001, 0b01111],
        b'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        b'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100],
        b'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        b'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        b'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        b'N' => [0b10001, 0b11001, 0b11001, 0b10101, 0b10011, 0b10011, 0b10001],
        b'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        b'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        b'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        b'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        b'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        b'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        b'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        b'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        b'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        b'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        b'.' => [0, 0, 0, 0, 0, 0b01100, 0b01100],
        b'/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        b'-' => [0, 0, 0, 0b11111, 0, 0, 0],
        b'|' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        b'%' => [0b11001, 0b11010, 0b00010, 0b00100, 0b01000, 0b01011, 0b10011],
        b':' => [0, 0b00100, 0b00100, 0, 0b00100, 0b00100, 0],
        b'(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        b')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        b',' => [0, 0, 0, 0, 0, 0b00100, 0b01000],
        b' ' => [0; 7],
        _ => [0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111],
    }
}

/// Integer scale for the swap-chain height: 1x up to 1440p, 2x at 4K.
pub(crate) fn scale(height: u32) -> u32 {
    if height >= 1800 { 2 } else { 1 }
}

/// Bytes per pixel for a supported swap-chain format.
fn bpp(format: DXGI_FORMAT) -> Option<usize> {
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM => Some(4),
        DXGI_FORMAT_R16G16B16A16_FLOAT => Some(8),
        _ => None,
    }
}

/// IEEE 754 binary16 encoding for a non-negative float in `[0, 1]`.
fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xff) as i32 - 127;
    let mant = bits & 0x7f_ffff;
    if exp < -14 {
        return 0;
    }
    let h_exp = ((exp + 15).clamp(0, 31) as u16) << 10;
    let h_mant = (mant >> 13) as u16;
    h_exp | h_mant
}

/// Encodes an RGB colour into `dst` (length == `bpp(format)`).
fn encode(format: DXGI_FORMAT, [r, g, b]: [u8; 3], dst: &mut [u8]) {
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM => dst[..4].copy_from_slice(&[r, g, b, 0xFF]),
        DXGI_FORMAT_B8G8R8A8_UNORM => dst[..4].copy_from_slice(&[b, g, r, 0xFF]),
        DXGI_FORMAT_R10G10B10A2_UNORM => {
            let r10 = (u32::from(r) * 1023 / 255) & 0x3FF;
            let g10 = (u32::from(g) * 1023 / 255) & 0x3FF;
            let b10 = (u32::from(b) * 1023 / 255) & 0x3FF;
            let word = r10 | (g10 << 10) | (b10 << 20) | (0x3 << 30);
            dst[..4].copy_from_slice(&word.to_le_bytes());
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT => {
            let to_h = |c: u8| {
                let s = f32::from(c) / 255.0;
                // Linearize roughly for HDR/scRGB swap chains.
                f32_to_f16(s * s)
            };
            dst[0..2].copy_from_slice(&to_h(r).to_le_bytes());
            dst[2..4].copy_from_slice(&to_h(g).to_le_bytes());
            dst[4..6].copy_from_slice(&to_h(b).to_le_bytes());
            dst[6..8].copy_from_slice(&0x3C00u16.to_le_bytes());
        }
        _ => {}
    }
}

/// Simple RGB software canvas in logical coordinates (`BASE_W x BASE_H`).
struct Canvas {
    w: usize,
    h: usize,
    rgb: Vec<[u8; 3]>,
    /// Added to every `y`: the numbers are painted below the header.
    oy: u32,
}

impl Canvas {
    fn new(w: u32, h: u32, fill: [u8; 3]) -> Canvas {
        Canvas { w: w as usize, h: h as usize, rgb: vec![fill; (w * h) as usize], oy: 0 }
    }

    fn rect(&mut self, x: u32, y: u32, w: u32, h: u32, color: [u8; 3]) {
        let y = y + self.oy;
        let x1 = (x + w).min(self.w as u32) as usize;
        let y1 = (y + h).min(self.h as u32) as usize;
        for yy in (y as usize).min(y1)..y1 {
            self.rgb[yy * self.w + (x as usize).min(x1)..yy * self.w + x1].fill(color);
        }
    }

    fn border(&mut self, x: u32, y: u32, w: u32, h: u32, color: [u8; 3]) {
        if w == 0 || h == 0 {
            return;
        }
        self.rect(x, y, w, 1, color);
        self.rect(x, y + h - 1, w, 1, color);
        self.rect(x, y, 1, h, color);
        self.rect(x + w - 1, y, 1, h, color);
    }

    /// Draws `text` at `(x, y)` with integer glyph pixel size `px` (`2` => 10x14).
    /// Returns the ending `x` coordinate. Dashes are drawn as `-`, other
    /// characters not in ASCII as a box.
    fn text(&mut self, mut x: u32, y: u32, px: u32, color: [u8; 3], text: &str) -> u32 {
        let step = (GLYPH.0 + 1) * px;
        for ch in text.chars() {
            let ch = match ch {
                '\u{2013}' | '\u{2014}' => b'-',
                c if c.is_ascii() => c as u8,
                _ => 0,
            };
            let bits = glyph(ch.to_ascii_uppercase());
            for (row, &mask) in bits.iter().enumerate() {
                if mask == 0 {
                    continue;
                }
                for col in 0..GLYPH.0 {
                    if (mask >> (GLYPH.0 - 1 - col)) & 1 != 0 {
                        self.rect(x + col * px, y + row as u32 * px, px, px, color);
                    }
                }
            }
            x += step;
        }
        x
    }

    /// Fills a convex polygon given in logical pixels, its edge pixels blended
    /// with what is under them by how much of them it covers (4x4 samples).
    fn convex(&mut self, points: &[(f32, f32)], color: [u8; 3]) {
        let inside = |(px, py): (f32, f32)| {
            let mut sign = 0.0f32;
            for (i, &(ax, ay)) in points.iter().enumerate() {
                let (bx, by) = points[(i + 1) % points.len()];
                let cross = (bx - ax) * (py - ay) - (by - ay) * (px - ax);
                if cross != 0.0 {
                    if sign == 0.0 {
                        sign = cross.signum();
                    } else if cross.signum() != sign {
                        return false;
                    }
                }
            }
            true
        };
        let fold = |f: fn(f32, f32) -> f32, start: f32, pick: fn(&(f32, f32)) -> f32| {
            points.iter().map(pick).fold(start, f)
        };
        let x0 = fold(f32::min, f32::MAX, |p| p.0).floor().max(0.0) as usize;
        let x1 = (fold(f32::max, 0.0, |p| p.0).ceil() as usize).min(self.w);
        let y0 = fold(f32::min, f32::MAX, |p| p.1).floor().max(0.0) as usize;
        let y1 = fold(f32::max, 0.0, |p| p.1).ceil() as usize;
        for y in y0..y1 {
            let row = y + self.oy as usize;
            if row >= self.h {
                break;
            }
            for x in x0..x1 {
                let mut covered = 0u32;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let p = (x as f32 + (sx as f32 + 0.5) / 4.0, y as f32 + (sy as f32 + 0.5) / 4.0);
                        covered += u32::from(inside(p));
                    }
                }
                if covered > 0 {
                    let under = &mut self.rgb[row * self.w + x];
                    for (u, c) in under.iter_mut().zip(color) {
                        *u = ((u32::from(*u) * (16 - covered) + u32::from(c) * covered) / 16) as u8;
                    }
                }
            }
        }
    }

    /// Draws `text` with `|` separators rendered in `SEP`.
    fn text_sep(&mut self, mut x: u32, y: u32, px: u32, color: [u8; 3], text: &str) -> u32 {
        for (i, part) in text.split('|').enumerate() {
            if i > 0 {
                x = self.text(x, y, px, SEP, "|");
            }
            x = self.text(x, y, px, color, part);
        }
        x
    }

    /// Packs the logical canvas scaled by `scale` into swap-chain bytes.
    fn pack(&self, scale: u32, format: DXGI_FORMAT, pitch: usize) -> Vec<u8> {
        let bytes = bpp(format).unwrap_or(4);
        let s = scale as usize;
        let out_h = self.h * s;
        let mut out = vec![0u8; pitch * out_h];
        let mut enc = [0u8; 8];
        for y in 0..self.h {
            let top = (y * s) * pitch;
            for x in 0..self.w {
                encode(format, self.rgb[y * self.w + x], &mut enc[..bytes]);
                for i in 0..s {
                    let at = top + (x * s + i) * bytes;
                    out[at..at + bytes].copy_from_slice(&enc[..bytes]);
                }
            }
            for i in 1..s {
                out.copy_within(top..top + pitch, top + i * pitch);
            }
        }
        out
    }
}

/// Private committed bytes of the current process.
fn process_private_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.PagefileUsage as u64
}

/// CPU brand name from CPUID (`0x80000002..=0x80000004`), trimmed.
fn cpu_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        #[cfg(target_arch = "x86_64")]
        {
            let mut raw = [0u8; 48];
            for (i, leaf) in (0x8000_0002u32..=0x8000_0004).enumerate() {
                let r = std::arch::x86_64::__cpuid(leaf);
                raw[i * 16..i * 16 + 4].copy_from_slice(&r.eax.to_le_bytes());
                raw[i * 16 + 4..i * 16 + 8].copy_from_slice(&r.ebx.to_le_bytes());
                raw[i * 16 + 8..i * 16 + 12].copy_from_slice(&r.ecx.to_le_bytes());
                raw[i * 16 + 12..i * 16 + 16].copy_from_slice(&r.edx.to_le_bytes());
            }
            let s = String::from_utf8_lossy(&raw);
            let clean = s
                .trim_matches(|c: char| c == '\0' || c.is_whitespace())
                .replace("8-Core Processor", "")
                .replace("16-Core Processor", "")
                .replace("12-Core Processor", "")
                .replace("6-Core Processor", "")
                .replace("Processor", "");
            clean.split_whitespace().collect::<Vec<_>>().join(" ")
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            "CPU".to_owned()
        }
    })
}

/// Name and dedicated capacity of the adapter used for this sample.
fn gpu_info(host: &Host) -> (String, Option<u64>) {
    let Some(adapter) = host.adapter.as_ref() else {
        return ("GPU".to_owned(), None);
    };
    // SAFETY: plain DXGI descriptor query.
    let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
        return ("GPU".to_owned(), None);
    };
    let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
    let name = String::from_utf16_lossy(&desc.Description[..end]).trim().to_owned();
    (if name.is_empty() { "GPU".to_owned() } else { name }, Some(desc.DedicatedVideoMemory as u64))
}

/// System RAM: `(used_phys, total_phys, used_commit, total_commit)` in bytes.
fn system_memory() -> (u64, u64, u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain sized query.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return (0, 0, 0, 0);
    }
    (
        m.ullTotalPhys.saturating_sub(m.ullAvailPhys),
        m.ullTotalPhys,
        m.ullTotalPageFile.saturating_sub(m.ullAvailPageFile),
        m.ullTotalPageFile,
    )
}

/// Per-logical-CPU utilization tracker via `NtQuerySystemInformation(8)`.
#[derive(Default)]
struct CpuMeter {
    prev: Vec<(i64, i64)>,
    total_pct: f32,
    cores_pct: Vec<f32>,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SysProcPerfInfo {
    idle: i64,
    kernel: i64,
    user: i64,
    dpc: i64,
    interrupt: i64,
    interrupt_count: u32,
    _pad: u32,
}

impl CpuMeter {
    fn sample(&mut self) {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        type NtQuery = unsafe extern "system" fn(u32, *mut u8, u32, *mut u32) -> i32;
        static FN: OnceLock<Option<NtQuery>> = OnceLock::new();
        let query = *FN.get_or_init(|| unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            if ntdll.is_null() {
                return None;
            }
            let p = GetProcAddress(ntdll, c"NtQuerySystemInformation".as_ptr().cast())?;
            Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, NtQuery>(p))
        });
        let Some(query) = query else { return };
        let n = std::thread::available_parallelism().map_or(8, |n| n.get()).min(64);
        let mut buf = vec![SysProcPerfInfo::default(); n];
        let mut ret = 0u32;
        // SystemProcessorPerformanceInformation = 8.
        let status = unsafe {
            query(8, buf.as_mut_ptr().cast(), (buf.len() * size_of::<SysProcPerfInfo>()) as u32, &mut ret)
        };
        if status < 0 {
            return;
        }
        let count = (ret as usize / size_of::<SysProcPerfInfo>()).min(buf.len());
        if count == 0 {
            return;
        }
        let now: Vec<(i64, i64)> = buf[..count].iter().map(|p| (p.idle, p.kernel + p.user)).collect();
        if self.prev.len() == count {
            self.cores_pct.clear();
            let mut sum = 0.0f32;
            for (&(pi, pt), &(ni, nt)) in self.prev.iter().zip(&now) {
                let busy = busy_pct((pi, pt), (ni, nt));
                self.cores_pct.push(busy);
                sum += busy;
            }
            self.total_pct = sum / count as f32;
        }
        self.prev = now;
    }
}

/// The counters read for it. They grow, and go back to 0 with the frame-rate
/// line (right behind a look of ours).
#[derive(Clone, Copy, Default)]
struct Counters([u64; COUNTERS]);

const COUNTERS: usize = 11;

impl Counters {
    fn now() -> Counters {
        use super::{CARD_CLOCK_US, COPY_BACK, PREPARING};
        let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        let record_ns = crate::copystat::peek(crate::copystat::C::RecordNs);
        #[cfg(not(feature = "diagnostics"))]
        let record_ns = 0;
        Counters([
            super::worked(),
            get(&CARD_CLOCK_US[0]),
            get(&CARD_CLOCK_US[1]),
            get(&CARD_CLOCK_US[2]),
            get(&PREPARING[3]),
            get(&COPY_BACK[0]),
            get(&COPY_BACK[1]),
            get(&crate::shadow::CARD_STATS[0]),
            crate::draw::dropped_now(),
            record_ns,
            crate::draw::drawn(),
        ])
    }

    /// What came since `before`, per frame.
    fn since(self, before: Counters, frames: f64) -> [f64; COUNTERS] {
        let mut out = [0.0; COUNTERS];
        for (i, out) in out.iter_mut().enumerate() {
            let (was, is) = (before.0[i], self.0[i]);
            *out = if is >= was { is - was } else { is } as f64 / frames;
        }
        out
    }
}

/// Snapshot of data rendered onto the HUD canvas.
struct Snapshot {
    /// The title's presents a second (with frame generation: the base rate).
    fps: f64,
    /// With frame generation showing generated pictures: all pictures
    /// shown a second, and how many per real one.
    fg: Option<(f64, f64)>,
    frame_ms: f64,
    gpu_ms: f64,
    gpu_pct: u32,
    submit_ms: f64,
    low1_fps: f64,
    max_ms: f64,
    draws: u64,
    dropped: u64,
    width: u32,
    height: u32,
    gpu_name: String,
    // Byte counts. A failed query is distinct from a measured zero.
    vram_local: Option<(u64, u64)>, // process usage, OS budget
    vram_shared: Option<u64>,       // process non-local usage
    vram_free: Option<u64>,         // free in our texture blocks
    vram_state: (&'static str, u32), // `crate::vram` state, largest new side
    vram_rt_gb: f64,
    vram_tex_gb: f64,
    vram_buf_gb: f64,
    vram_bvh_gb: f64,
    vram_other: Option<u64>,
    cpu_name: String,
    cpu_pct: f32,
    cores_pct: Vec<f32>,
    proc_ram_gb: f64,
    sys_ram_used_gb: f64,
    sys_ram_total_gb: f64,
    sys_commit_gb: f64,
    history_ms: Vec<f32>,
    /// What the run is (`crate::runinfo`).
    run: Run,
}

/// What the run is, for the header and the last lines.
#[derive(Clone, Copy, Debug, Default)]
enum BuilderStatus {
    #[default]
    Off,
    Waiting,
    Ready,
}

#[derive(Clone, Debug, Default)]
struct Run {
    /// `V1.0 3743AE3`, or `DEV`.
    build: &'static str,
    /// `Xbox Series X` or `Xbox Series S`.
    console: &'static str,
    /// `AUTO`, `VCACHE` or `OFF`.
    placement: &'static str,
    /// The PC upscaler's version, and the last upscaling's render and output sizes.
    upscaler: Option<(String, Option<([u32; 2], [u32; 2])>)>,
    /// Frame generation's and Ray Regeneration's versions while they run.
    frame_generation: Option<&'static str>,
    ray_regeneration: Option<&'static str>,
    /// Whether translated builder commands are eligible for recording.
    ray_tracing: BuilderStatus,
}

impl Run {
    fn now() -> Run {
        Run {
            build: crate::runinfo::build(),
            console: crate::console::current().name(),
            placement: crate::runinfo::placement(),
            upscaler: crate::runinfo::upscaling(),
            frame_generation: crate::framegen::running_version(),
            ray_regeneration: crate::raygen::running_version(),
            ray_tracing: if crate::pipeline::builder_whole() {
                BuilderStatus::Ready
            } else if crate::pipeline::builder_asked() {
                BuilderStatus::Waiting
            } else {
                BuilderStatus::Off
            },
        }
    }
}

/// The run's three lines (label, value): the console and CPU placement; FSR's
/// version, preset and sizes; frame generation (with how many pictures per
/// real one, `fg_per_real`), Ray Regeneration and ray tracing.
fn run_lines(r: &Run, fg_per_real: Option<f64>) -> [(&'static str, String); 3] {
    let console = r.console.trim_start_matches("Xbox ");
    let fsr = match &r.upscaler {
        None => "OFF".to_owned(),
        Some((version, None)) => format!("{version} | WAITING"),
        Some((version, Some((render, output)))) => format!(
            "{version} {} | {}P TO {}P",
            crate::runinfo::preset(*render, *output),
            render[1],
            output[1]
        ),
    };
    let fg = match (r.frame_generation, fg_per_real) {
        (Some(v), Some(x)) => format!("FG {v} {x:.0}X"),
        (Some(v), None) => format!("FG {v}"),
        (None, _) => "FG OFF".to_owned(),
    };
    let rr = r.ray_regeneration.map_or("RR OFF".to_owned(), |v| format!("RR {v}"));
    let rt = match r.ray_tracing {
        BuilderStatus::Off => "RT OFF",
        BuilderStatus::Waiting => "RT WAIT",
        BuilderStatus::Ready => "RT READY",
    };
    [
        ("CONSOLE", format!("{console} | CPU {}", r.placement)),
        ("FSR", fsr),
        ("EFFECTS", format!("{fg} | {rr} | {rt}")),
    ]
}

/// The VictoryX mark: its pieces in the logo's own 800 x 394 space (as in
/// launcher/src/theme.rs), and which are red.
const MARK: [(&[(f32, f32)], bool); 6] = [
    (&[(0.0, 0.0), (120.0, 0.0), (283.0, 394.0), (213.0, 394.0)], false),
    (&[(378.0, 0.0), (476.0, 0.0), (283.0, 394.0), (213.0, 394.0)], false),
    (&[(358.0, 0.0), (476.0, 0.0), (634.0, 197.0), (516.0, 197.0)], false),
    (&[(516.0, 197.0), (634.0, 197.0), (793.0, 394.0), (675.0, 394.0)], true),
    (&[(678.0, 0.0), (798.0, 0.0), (637.0, 197.0), (517.0, 197.0)], true),
    (&[(517.0, 197.0), (637.0, 197.0), (473.0, 394.0), (353.0, 394.0)], false),
];

/// The header band: the mark, VICTORYX (its X red), and the build on the right.
fn paint_header(c: &mut Canvas, build: &str) {
    c.rect(0, 0, BASE_W, HEADER_H, HEADER_BG);
    c.rect(0, HEADER_H, BASE_W, 2, BRAND);
    let (x, y, height) = (12.0, 7.0, 16.0);
    let scale = height / 394.0;
    for (points, red) in MARK {
        let at: Vec<(f32, f32)> = points.iter().map(|(px, py)| (x + px * scale, y + py * scale)).collect();
        c.convex(&at, if red { BRAND } else { WHITE });
    }
    let end = c.text(54, 8, 2, WHITE, "VICTORY");
    c.text(end, 8, 2, BRAND, "X");
    let build = trunc(build, 20);
    c.text(BASE_W - 14 - build.len() as u32 * 12 + 2, 8, 2, MUTED, &build);
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

fn display_gib(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "N/A".to_owned(), |n| format!("{:.1}", gib(n)))
}

/// The two VRAM lines: the process's use of the card against the system's
/// budget; then what spilled into the PC's memory (shared), what our
/// texture blocks hold free (counted as used by the system, ours to fill or
/// let go), and the card's state with the largest side a new texture copy
/// gets now (`crate::vram`: CALM/ROOMY 1024, TIGHT 512, OVER 256).
fn video_memory_lines(
    local: Option<(u64, u64)>,
    shared: Option<u64>,
    free_in_blocks: Option<u64>,
    state: (&str, u32),
) -> [String; 2] {
    [
        format!(
            "LOCAL {} | BUDGET {} GiB",
            display_gib(local.map(|s| s.0)),
            display_gib(local.map(|s| s.1)),
        ),
        format!(
            "SH {} | FREE {} | {} {}",
            display_gib(shared),
            display_gib(free_in_blocks),
            state.0.to_ascii_uppercase(),
            state.1
        ),
    ]
}

fn fps_color(fps: f64) -> [u8; 3] {
    if fps >= 25.0 {
        GREEN
    } else if fps >= 14.0 {
        YELLOW
    } else {
        ORANGE
    }
}

fn frametime_color(ms: f32) -> [u8; 3] {
    if ms <= 38.0 {
        GREEN
    } else if ms <= 72.0 {
        YELLOW
    } else if ms <= 115.0 {
        ORANGE
    } else {
        RED
    }
}

fn trunc(s: &str, max: usize) -> String {
    if s.len() <= max { s.to_owned() } else { s[..max].to_owned() }
}

/// Paints the full colour HUD canvas.
fn paint_hud(s: &Snapshot) -> Canvas {
    let mut c = Canvas::new(BASE_W, BASE_H, BG);
    paint_header(&mut c, s.run.build);
    c.oy = BODY_Y;

    // 1. Large coloured FPS header: with frame generation the pictures
    // shown, and beside it how many per real frame and the title's rate
    // ("60 FPS (FG 2X, BASE 30)").
    let shown_fps = s.fg.map_or(s.fps, |(shown, _)| shown);
    let fps_str = format!("{:.0} FPS", shown_fps.round());
    c.text(14, 12, 4, fps_color(shown_fps), &fps_str);
    // Subtle FPS decimal & ms badge on the right of the header.
    let badge = match s.fg {
        Some((_, per_real)) => format!("(FG {per_real:.0}X, BASE {:.0})", s.fps),
        None => format!("{:.1} FPS", s.fps),
    };
    c.text(BASE_W - 14 - badge.len() as u32 * 12, 24, 2, MUTED, &badge);

    // 2. Resolution | draws | GPU ms.
    let row2 = format!("{}X{} | {} DRAWS | GPU {:.1}MS", s.width, s.height, s.draws, s.gpu_ms);
    c.text_sep(14, 48, 2, WHITE, &trunc(&row2, 43));

    // 3. Frame | submit | 1% low | max.
    let row3 = format!(
        "FRAME {:.1} | SUB {:.1} | 1% {:.0} | MAX {:.0}",
        s.frame_ms, s.submit_ms, s.low1_fps, s.max_ms
    );
    c.text_sep(14, 68, 2, MUTED, &trunc(&row3, 43));

    // 4. Live frame-time sparkline graph.
    let (gx, gy, gw, gh) = (12u32, 90u32, BASE_W - 24, 76u32);
    c.rect(gx, gy, gw, gh, GRAPH_BG);
    c.border(gx, gy, gw, gh, BORDER);

    // Scale graph ceiling dynamically (min 100 ms, up to 200 ms if spikes exist).
    let peak = s.history_ms.iter().copied().fold(100.0f32, f32::max).min(220.0);
    let max_scale = if peak > 140.0 { 200.0 } else if peak > 90.0 { 133.0 } else { 100.0 };

    // Reference lines at 33 ms (30 FPS) and 66 ms (15 FPS).
    for &ref_ms in &[33.3f32, 66.7f32] {
        if ref_ms < max_scale {
            let ly = gy + gh - 2 - ((ref_ms / max_scale) * (gh - 4) as f32) as u32;
            c.rect(gx + 1, ly, gw - 2, 1, GRAPH_GRID);
            c.text(gx + 4, ly.saturating_sub(8), 1, MUTED, &format!("{:.0}", ref_ms));
        }
    }

    // Bars (3 px wide each, right-aligned so newest frame is on the right).
    let bar_w = 3u32;
    let slots = (gw - 4) / bar_w;
    let n = s.history_ms.len().min(slots as usize);
    let start_x = gx + gw - 2 - (n as u32) * bar_w;
    for (i, &ms) in s.history_ms[s.history_ms.len() - n..].iter().enumerate() {
        let frac = (ms / max_scale).clamp(0.02, 1.0);
        let h = ((frac * (gh - 4) as f32) as u32).max(2);
        let bx = start_x + i as u32 * bar_w;
        let by = gy + gh - 2 - h;
        let top_col = frametime_color(ms);
        // Warm base fill + crisp coloured cap/spike (matches reference style).
        let cap = h.min(if ms > 72.0 { h } else { 5 });
        if h > cap {
            c.rect(bx, by + cap, bar_w - 1, h - cap, GRAPH_FLOOR);
        }
        c.rect(bx, by, bar_w - 1, cap, top_col);
    }

    // 5. Hardware & memory rows.
    let val_x = 104u32;
    let max_chars = ((BASE_W - val_x - 10) / 12) as usize;

    // GPU
    c.text(14, 176, 2, LABEL, "GPU");
    let gpu_line = format!("{} {}%", trunc(&s.gpu_name, max_chars.saturating_sub(5)), s.gpu_pct);
    c.text(val_x, 176, 2, WHITE, &trunc(&gpu_line, max_chars));

    // VRAM
    c.text(14, 196, 2, LABEL, "VRAM");
    let near_budget = s.vram_local.is_some_and(|(used, budget)| {
        budget != 0 && used as f64 / budget as f64 >= 0.92
    });
    let [local, capacity] = video_memory_lines(s.vram_local, s.vram_shared, s.vram_free, s.vram_state);
    c.text_sep(val_x, 196, 2, if near_budget { ORANGE } else { WHITE }, &local);
    c.text_sep(val_x, 216, 2, WHITE, &capacity);

    // VRAM breakdown (Render Targets | Textures/Pool | Card Buffers | BVH Arenas | Other/Driver)
    let vram_detail = format!(
        "RT {:.1} | TX {:.1} | BF {:.1} | BV {:.1} | O {}",
        s.vram_rt_gb, s.vram_tex_gb, s.vram_buf_gb, s.vram_bvh_gb, display_gib(s.vram_other)
    );
    c.text_sep(14, 236, 2, MUTED, &trunc(&vram_detail, 43));

    // CPU + per-core bars
    c.text(14, 256, 2, LABEL, "CPU");
    let cpu_line = format!("{} {:.0}%", trunc(&s.cpu_name, max_chars.saturating_sub(5)), s.cpu_pct);
    c.text(val_x, 256, 2, WHITE, &trunc(&cpu_line, max_chars));

    let cores = s.cores_pct.len().clamp(1, 32);
    let area_w = BASE_W - val_x - 14;
    let gap = 2u32;
    let cw = ((area_w + gap) / cores as u32).saturating_sub(gap).max(4);
    let bar_h = 22u32;
    let bar_y = 276u32;
    for (i, &pct) in s.cores_pct.iter().take(cores).enumerate() {
        let bx = val_x + i as u32 * (cw + gap);
        c.rect(bx, bar_y, cw, bar_h, BAR_BG);
        let fh = ((pct / 100.0) * bar_h as f32).round() as u32;
        if fh > 0 {
            let fh = fh.min(bar_h);
            let col = if pct >= 85.0 { BAR_FILL_HI } else { BAR_FILL_LO };
            c.rect(bx, bar_y + bar_h - fh, cw, fh, col);
        }
    }

    // VICTORY
    c.text(14, 308, 2, LABEL, "VICTORY");
    let vic_line = format!("COMMIT {:.1} GiB | DROP {}", s.proc_ram_gb, s.dropped);
    c.text_sep(val_x, 308, 2, WHITE, &trunc(&vic_line, max_chars));

    // RAM
    c.text(14, 328, 2, LABEL, "RAM");
    let ram_line = format!(
        "{:.1}/{:.1} GiB | CMT {:.1}",
        s.sys_ram_used_gb, s.sys_ram_total_gb, s.sys_commit_gb
    );
    c.text_sep(val_x, 328, 2, WHITE, &trunc(&ram_line, max_chars));

    // 6. What the run is.
    c.oy = 0;
    c.rect(12, RUN_Y - 6, BASE_W - 24, 1, GRAPH_GRID);
    for (i, (label, value)) in run_lines(&s.run, s.fg.map(|(_, per_real)| per_real)).iter().enumerate() {
        let y = RUN_Y + 2 + i as u32 * 20;
        c.text(14, y, 2, LABEL, label);
        let colour = if value == "OFF" { MUTED } else { WHITE };
        c.text_sep(val_x, y, 2, colour, &trunc(value, max_chars));
    }

    c.border(0, 0, BASE_W, BASE_H, BORDER);
    c
}

/// What the banner of pipelines being made says after the number left.
const BANNER_HINT: &str = "run the Native pre-build in the launcher to skip this";

/// The banner while `left` host pipelines are still to be made, of `most`
/// queued at once since the last time there were none.
fn paint_compile_banner(left: u64, most: u64) -> Canvas {
    let mut c = Canvas::new(BANNER_W, BANNER_H, BG);
    c.border(0, 0, BANNER_W, BANNER_H, ORANGE);
    c.text(14, 8, 2, YELLOW, &trunc(&format!("COMPILING SHADERS: {left} LEFT \u{2014}"), 37));
    c.text(14, 27, 1, WHITE, BANNER_HINT);
    let (x, y, w, h) = (14, 40, BANNER_W - 28, 8);
    c.rect(x, y, w, h, BAR_BG);
    let all = most.max(left).max(1);
    let done = all - left.min(all);
    let fill = ((done as f64 / all as f64) * f64::from(w)).round() as u32;
    c.rect(x, y, fill.clamp(8, w), h, YELLOW);
    c
}

/// Where the banner goes: at the top in the middle, or at the bottom where
/// it would cover the panel's box (`panel`: where that is, if shown).
fn banner_origin(screen: (u32, u32), banner: (u32, u32), scale: u32, panel: Option<(u32, u32, u32, u32)>) -> (u32, u32) {
    let (w, h) = (banner.0.min(screen.0), banner.1.min(screen.1));
    let pad = 12 * scale;
    let x = screen.0.saturating_sub(w) / 2;
    let top = pad.min(screen.1.saturating_sub(h));
    if let Some((px, py, pw, ph)) = panel
        && x < px + pw
        && px < x + w
        && top < py + ph
        && py < top + h
    {
        return (x, screen.1.saturating_sub(h + pad));
    }
    (x, top)
}

/// The buffers of a box that size and format.
struct Buffers {
    format: DXGI_FORMAT,
    scale: u32,
    /// The box's size in pixels.
    width: u32,
    height: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    /// The upload written last.
    turn: usize,
    /// It is not in the card's buffer yet.
    fresh: bool,
    /// `card` has already been copied into once and now sits in `COPY_SOURCE`.
    uploaded: bool,
}

// SAFETY: free-threaded resources, and memory only written under the presenter's lock.
unsafe impl Send for Buffers {}

impl Buffers {
    /// For a box of `logical` size at that scale.
    fn new(host: &Host, format: DXGI_FORMAT, scale: u32, logical: (u32, u32)) -> Option<Buffers> {
        let (width, height) = (logical.0 * scale, logical.1 * scale);
        let pitch = (width * bpp(format)? as u32).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(height);
        let uploads = (0..UPLOADS).map(|_| host.upload_buffer(bytes)).collect::<Option<Vec<_>>>()?;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut card: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        unsafe {
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut card)
                .ok()?;
        }
        Some(Buffers { format, scale, width, height, pitch, uploads, card: card?, turn: 0, fresh: false, uploaded: false })
    }

    /// Writes a picture into the next upload buffer. At most every
    /// [`EVERY`]: the card read that buffer a second or more ago.
    fn write(&mut self, canvas: &Canvas) {
        let picture = canvas.pack(self.scale, self.format, self.pitch as usize);
        self.turn = (self.turn + 1) % UPLOADS;
        // SAFETY: a mapped upload buffer of the picture's size, which the card read a second or more ago.
        unsafe { std::ptr::copy_nonoverlapping(picture.as_ptr(), self.uploads[self.turn].1, picture.len()) };
        self.fresh = true;
    }

    fn footprint(&self) -> D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: self.format,
                Width: self.width,
                Height: self.height,
                Depth: 1,
                RowPitch: self.pitch,
            },
        }
    }

    /// The part of the box on a picture of that size, put at `at`.
    fn part(&self, (width, height): (u32, u32), at: (u32, u32)) -> (u32, u32) {
        (self.width.min(width.saturating_sub(at.0)), self.height.min(height.saturating_sub(at.1)))
    }

    /// The box at `at` for frame generation's present callback
    /// ([`Panel::blit`]).
    fn blit(&self, picture: (u32, u32), at: (u32, u32)) -> crate::framegen::Blit {
        crate::framegen::Blit {
            source: self.uploads[self.turn].0.clone(),
            footprint: self.footprint(),
            size: self.part(picture, at),
            at,
        }
    }

    /// Records the copy of the box onto `back` at `at` ([`Panel::draw`]).
    fn copy_to(&mut self, list: &ID3D12GraphicsCommandList, back: &ID3D12Resource, picture: (u32, u32), at: (u32, u32)) {
        let (w, h) = self.part(picture, at);
        // SAFETY: an open list and live resources; the box lies within both.
        unsafe {
            if std::mem::take(&mut self.fresh) {
                if self.uploaded {
                    list.ResourceBarrier(&[transition(
                        &self.card,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                }
                list.CopyResource(&self.card, &self.uploads[self.turn].0);
                list.ResourceBarrier(&[transition(
                    &self.card,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                self.uploaded = true;
            }
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&self.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: self.footprint() },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let part = D3D12_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
            list.CopyTextureRegion(&to, at.0, at.1, 0, &from, Some(&part));
        }
    }
}

/// The banner of pipelines being made.
struct Banner {
    /// Host pipelines left to make, and the most queued at once since there
    /// were none; when there were none last.
    left: u64,
    most: u64,
    none_since: Option<Instant>,
    buffers: Option<Buffers>,
    failed: bool,
    /// What the buffers show, and when that was written.
    written: (u64, u64),
    written_at: Option<Instant>,
}

impl Banner {
    /// A frame was presented.
    fn frame(&mut self, now: Instant) {
        let left = if banner_on() { crate::pipeline::making() } else { 0 };
        if left > 0 {
            (self.left, self.most, self.none_since) = (left, self.most.max(left), None);
        } else if self.left != 0 {
            (self.left, self.none_since) = (0, Some(now));
        } else if self.none_since.is_some_and(|since| now - since >= Duration::from_secs(2)) {
            // (The bar goes on from where it was through short pauses.)
            (self.most, self.none_since) = (0, None);
        }
    }

    /// Its buffers for a picture of that height and format, with what it
    /// says now (at most every [`EVERY`]); `None` while there is nothing
    /// being made.
    fn ready(&mut self, host: &Host, height: u32, format: DXGI_FORMAT) -> Option<&mut Buffers> {
        if self.left == 0 || self.failed {
            return None;
        }
        let scale = scale(height);
        if self.buffers.as_ref().is_none_or(|b| (b.format, b.scale) != (format, scale)) {
            // (What the card may still read stays, as for the panel's.)
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, format, scale, (BANNER_W, BANNER_H));
            self.failed = self.buffers.is_none();
            self.written_at = None;
        }
        let buffers = self.buffers.as_mut()?;
        let now = Instant::now();
        let says = (self.left, self.most);
        if self.written_at.is_none_or(|at| self.written != says && now - at >= EVERY) {
            buffers.write(&paint_compile_banner(says.0, says.1));
            (self.written, self.written_at) = (says, Some(now));
        }
        Some(buffers)
    }
}

/// The panel of a presenter.
pub(super) struct Panel {
    since: Instant,
    frames: u32,
    last: Instant,
    worst: f64,
    /// What this took since the last text.
    cost: Duration,
    before: Counters,
    history: VecDeque<f32>,
    cpu: CpuMeter,
    last_size: (u32, u32),
    snap: Option<Snapshot>,
    changed: bool,
    buffers: Option<Buffers>,
    failed: bool,
    /// Frame generation's pictures shown (real, generated) at the last text.
    shown_before: [u64; 2],
    banner: Banner,
}

impl Panel {
    pub(super) fn new() -> Panel {
        let now = Instant::now();
        Panel {
            since: now,
            frames: 0,
            last: now,
            worst: 0.0,
            cost: Duration::ZERO,
            before: Counters::default(),
            history: VecDeque::with_capacity(HISTORY),
            cpu: CpuMeter::default(),
            last_size: (0, 0),
            snap: None,
            changed: false,
            buffers: None,
            failed: false,
            shown_before: [0, 0],
            banner: Banner {
                left: 0,
                most: 0,
                none_since: None,
                buffers: None,
                failed: false,
                written: (0, 0),
                written_at: None,
            },
        }
    }

    /// A frame was presented; `line`: the counters go back to 0 right behind
    /// this call. (Not shown it asks for the key's state and the pipelines
    /// being made, and no more.)
    pub(super) fn frame(&mut self, line: bool) {
        if pressed() {
            shown().fetch_xor(true, Ordering::Relaxed);
        }
        let now = Instant::now();
        self.banner.frame(now);
        if !shown().load(Ordering::Relaxed) {
            self.frames = 0;
            return;
        }
        let dt_ms = (now - self.last).as_secs_f64() * 1e3;
        if self.frames == 0 && now - self.last > 2 * EVERY {
            (self.since, self.last, self.worst, self.before) = (now, now, 0.0, Counters::now());
            self.shown_before = crate::framegen::shown();
            self.frames = 0;
            self.cpu.sample();
        } else {
            if self.history.len() == HISTORY {
                self.history.pop_front();
            }
            self.history.push_back(dt_ms as f32);
            self.worst = self.worst.max(dt_ms);
            self.last = now;
        }
        self.frames += 1;
        let elapsed = now - self.since;
        if elapsed < EVERY && !(line && elapsed * 2 >= EVERY) {
            return;
        }
        let Some(host) = super::host() else { return };
        self.cpu.sample();
        let frames = f64::from(self.frames);
        let counters = Counters::now();
        let c = counters.since(self.before, frames);
        self.before = counters;

        let ms = elapsed.as_secs_f64() * 1e3 / frames;
        let fps = 1e3 / ms.max(0.001);
        // Frame generation's pictures in the same time, counted by the swap
        // chain's present callback (the title's frames are `frames`).
        let now_shown = crate::framegen::shown();
        let [real, generated] = [0, 1].map(|i| now_shown[i].saturating_sub(self.shown_before[i]));
        self.shown_before = now_shown;
        let fg = (generated > 0).then(|| {
            let all = (real + generated) as f64;
            (all / elapsed.as_secs_f64().max(1e-3), all / real.max(1) as f64)
        });
        let idle = (c[1] / 1e3).min(ms);
        let gpu_ms = (ms - idle).max(0.0);
        let gpu_pct = ((gpu_ms / ms.max(0.001)) * 100.0).clamp(0.0, 100.0).round() as u32;
        let submit_ms = c[0] / 1e3;

        // 1% low FPS from recent history.
        let low1_fps = if !self.history.is_empty() {
            let mut sorted: Vec<f32> = self.history.iter().copied().collect();
            sorted.sort_by(|a, b| a.total_cmp(b));
            let idx = (sorted.len() * 99 / 100).min(sorted.len() - 1);
            1e3 / f64::from(sorted[idx]).max(0.001)
        } else {
            fps
        };

        let private = process_private_bytes();
        let [local, shared] = host.sample_video_memory();
        let all_tex = crate::resource::HOST_TEXTURES[1].load(Ordering::Relaxed);
        let filled_tex = crate::resource::KINDS[1].load(Ordering::Relaxed);
        let rt_bytes = all_tex.saturating_sub(filled_tex);
        // Textures: the host copies the title fills (their tiles too, levels
        // on demand); what our blocks hold free is on the second VRAM line.
        let free_in_blocks = crate::pool::texture_room();
        let tex_bytes = filled_tex + crate::tiles::given_total();
        let [buf_bytes, bvh_bytes] = crate::shadow::vram_breakdown();
        let known = rt_bytes + tex_bytes + free_in_blocks + buf_bytes + bvh_bytes;
        let other = local.map(|s| s.CurrentUsage.saturating_sub(known));
        let (sys_used, sys_total, sys_commit, _) = system_memory();
        let (gpu_name, _dedicated) = gpu_info(host);
        let (state, side) = crate::vram::last();

        self.snap = Some(Snapshot {
            fps,
            fg,
            frame_ms: ms,
            gpu_ms,
            gpu_pct,
            submit_ms,
            low1_fps,
            max_ms: self.worst,
            draws: c[10].round() as u64,
            dropped: c[8].round() as u64,
            width: self.last_size.0,
            height: self.last_size.1,
            gpu_name,
            vram_local: local.map(|s| (s.CurrentUsage, s.Budget)),
            vram_shared: shared.map(|s| s.CurrentUsage),
            vram_free: Some(free_in_blocks),
            vram_state: (state.name(), side),
            vram_rt_gb: gib(rt_bytes),
            vram_tex_gb: gib(tex_bytes),
            vram_buf_gb: gib(buf_bytes),
            vram_bvh_gb: gib(bvh_bytes),
            vram_other: other,
            cpu_name: cpu_name().to_owned(),
            cpu_pct: self.cpu.total_pct,
            cores_pct: self.cpu.cores_pct.clone(),
            proc_ram_gb: gib(private),
            sys_ram_used_gb: gib(sys_used),
            sys_ram_total_gb: gib(sys_total),
            sys_commit_gb: gib(sys_commit),
            history_ms: self.history.iter().copied().collect(),
            run: Run::now(),
        });
        self.changed = true;
        (self.since, self.frames, self.worst) = (now, 0, 0.0);
        self.cost = now.elapsed();
    }

    /// The buffers of the box for a picture of that size and format, the
    /// newest text written into one of them; `None` while it is not shown.
    fn ready(&mut self, host: &Host, (width, height): (u32, u32), format: DXGI_FORMAT) -> Option<&mut Buffers> {
        self.last_size = (width, height);
        if !shown().load(Ordering::Relaxed) || self.failed {
            return None;
        }
        let snap = self.snap.as_ref()?;
        let scale = scale(height);
        if self.buffers.as_ref().is_none_or(|b| (b.format, b.scale) != (format, scale)) {
            // (What the card may still read stays: a picture's size changes once or twice in a run.)
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, format, scale, (BASE_W, BASE_H));
            self.failed = self.buffers.is_none();
            self.changed = true;
        }
        let buffers = self.buffers.as_mut()?;
        if std::mem::take(&mut self.changed) {
            buffers.write(&paint_hud(snap));
        }
        Some(buffers)
    }

    /// The boxes on a picture of that size and format, and where: the
    /// panel's in the upper left corner, the banner's ([`banner_origin`]).
    fn boxes(&mut self, host: &Host, picture: (u32, u32), format: DXGI_FORMAT, mut each: impl FnMut(&mut Buffers, (u32, u32))) {
        let mut covered = None;
        if let Some(panel) = self.ready(host, picture, format) {
            let (w, h) = panel.part(picture, (0, 0));
            covered = Some((0, 0, w, h));
            each(panel, (0, 0));
        }
        if let Some(banner) = self.banner.ready(host, picture.1, format) {
            let at = banner_origin(picture, (banner.width, banner.height), banner.scale, covered);
            each(banner, at);
        }
    }

    /// The boxes for frame generation's present callback
    /// ([`crate::framegen`]), which copies them onto every picture shown,
    /// generated ones too: straight from the upload buffer its text was
    /// written to last (the card reads that from system memory on the swap
    /// chain's own queue, with no state to hand over; the next text goes
    /// into another of the buffers).
    pub(super) fn blit(&mut self, host: &Host, picture: (u32, u32), format: DXGI_FORMAT) -> Vec<crate::framegen::Blit> {
        let mut blits = Vec::new();
        self.boxes(host, picture, format, |b, at| blits.push(b.blit(picture, at)));
        blits
    }

    /// Records the copy of the boxes onto `back`, a buffer of the swap chain
    /// of that size and format in the state to be copied into.
    pub(super) fn draw(&mut self, host: &Host, list: &HostList, back: &ID3D12Resource, picture: (u32, u32), format: DXGI_FORMAT) {
        let began = Instant::now();
        // Not the title's: the frame recorder leaves it out.
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        self.boxes(host, picture, format, |b, at| b.copy_to(&list.list, back, picture, at));
        self.cost += began.elapsed();
    }
}

/// How busy a core was between two reads of its (idle, kernel + user)
/// counters, in percent. A core's counters can step back between two
/// reads (seen on a Ryzen 7 7700): that reads as idle rather than making
/// `clamp(0, negative)` panic on the submitting thread.
fn busy_pct((pi, pt): (i64, i64), (ni, nt): (i64, i64)) -> f32 {
    let span = nt - pt;
    if span <= 0 {
        return 0.0;
    }
    let di = (ni - pi).clamp(0, span) as f32;
    ((1.0 - di / span as f32) * 100.0).clamp(0.0, 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character the HUD uses has its own picture, and no two look alike.
    #[test]
    fn characters_differ() {
        let used: Vec<u8> = (b'0'..=b'9').chain(b'A'..=b'Z').chain(*b"./-|%: (),").collect();
        for (i, a) in used.iter().enumerate() {
            assert_ne!(glyph(*a), glyph(b'#'), "{} has a picture", *a as char);
            assert!(glyph(*a).iter().all(|row| row >> GLYPH.0 == 0));
            for b in &used[i + 1..] {
                assert_ne!(glyph(*a), glyph(*b), "{} {}", *a as char, *b as char);
            }
        }
    }

    #[test]
    fn video_memory_keeps_budget_capacity_and_usage_distinct() {
        let lines = video_memory_lines(Some((17 << 30, 16 << 30)), Some(1 << 29), Some(1 << 28), ("over", 256));
        assert_eq!(lines, ["LOCAL 17.0 | BUDGET 16.0 GiB", "SH 0.5 | FREE 0.2 | OVER 256"]);
        let width = (BASE_W - 104 - 10) / 12;
        let large = video_memory_lines(Some((512 << 30, 256 << 30)), Some(128 << 30), Some(64 << 30), ("tight", 1024));
        for line in large {
            assert!(line.len() <= width as usize, "{line}");
        }
    }

    #[test]
    fn missing_video_memory_samples_stay_unknown() {
        assert_eq!(
            video_memory_lines(None, Some(0), Some(0), ("roomy", 1024)),
            ["LOCAL N/A | BUDGET N/A GiB", "SH 0.0 | FREE 0.0 | ROOMY 1024"],
        );
        assert_eq!(
            video_memory_lines(Some((0, 1 << 30)), None, None, ("calm", 1024)),
            ["LOCAL 0.0 | BUDGET 1.0 GiB", "SH N/A | FREE N/A | CALM 1024"],
        );
    }

    #[test]
    fn a_box_is_painted() {
        let snap = Snapshot {
            fps: 32.0,
            fg: None,
            frame_ms: 31.2,
            gpu_ms: 28.7,
            gpu_pct: 92,
            submit_ms: 19.8,
            low1_fps: 14.0,
            max_ms: 95.0,
            draws: 8903,
            dropped: 0,
            width: 2560,
            height: 1440,
            gpu_name: "AMD RADEON RX 9070 XT".into(),
            vram_local: Some((11 << 30, 13 << 30)),
            vram_shared: Some(4 << 30),
            vram_free: Some(1 << 28),
            vram_state: ("tight", 512),
            vram_rt_gb: 2.8,
            vram_tex_gb: 3.5,
            vram_buf_gb: 1.2,
            vram_bvh_gb: 0.8,
            vram_other: Some(3 << 30),
            cpu_name: "AMD RYZEN 7 9800X3D".into(),
            cpu_pct: 34.0,
            cores_pct: vec![60.0, 40.0, 90.0, 20.0],
            proc_ram_gb: 32.4,
            sys_ram_used_gb: 41.2,
            sys_ram_total_gb: 61.4,
            sys_commit_gb: 48.0,
            history_ms: vec![28.0, 31.0, 85.0, 32.0],
            run: Run {
                build: "V1.0 3743AE3",
                console: "Xbox Series X",
                placement: "VCACHE",
                upscaler: Some(("4.1.2".into(), Some(([2560, 1440], [3840, 2160])))),
                frame_generation: Some("3.1.5"),
                ray_regeneration: Some("1.2.1"),
                ray_tracing: BuilderStatus::Ready,
            },
        };
        let canvas = paint_hud(&snap);
        // With frame generation the header and its badge fit the box too.
        let _ = paint_hud(&Snapshot { fg: Some((60.0, 2.0)), run: Run::default(), ..snap });
        for scale in [1u32, 2] {
            let (width, height) = (BASE_W * scale, BASE_H * scale);
            let pitch = (width * 4).next_multiple_of(256) as usize;
            let packed = canvas.pack(scale, DXGI_FORMAT_R10G10B10A2_UNORM, pitch);
            assert_eq!(packed.len(), pitch * height as usize);
            let mut border = [0u8; 4];
            encode(DXGI_FORMAT_R10G10B10A2_UNORM, BORDER, &mut border);
            assert_eq!(&packed[0..4], &border);
        }
    }

    #[test]
    fn the_run_lines_say_what_runs_and_fit() {
        let full = Run {
            build: "V1.0 3743AE3",
            console: "Xbox Series S",
            placement: "VCACHE",
            upscaler: Some(("4.1.2".into(), Some(([2560, 1440], [3840, 2160])))),
            frame_generation: Some("3.1.5"),
            ray_regeneration: Some("1.2.1"),
            ray_tracing: BuilderStatus::Ready,
        };
        let lines = run_lines(&full, Some(2.0));
        assert_eq!(lines[0], ("CONSOLE", "Series S | CPU VCACHE".to_owned()));
        assert_eq!(lines[1], ("FSR", "4.1.2 QUALITY | 1440P TO 2160P".to_owned()));
        assert_eq!(lines[2], ("EFFECTS", "FG 3.1.5 2X | RR 1.2.1 | RT READY".to_owned()));
        let width = ((BASE_W - 104 - 10) / 12) as usize;
        for (label, value) in &lines {
            assert!(label.len() * 12 <= 90, "{label}");
            assert!(value.len() <= width, "{value}");
        }
        let off = run_lines(&Run { console: "Xbox Series X", placement: "OFF", ..Run::default() }, None);
        assert_eq!(off[1].1, "OFF");
        assert_eq!(off[2].1, "FG OFF | RR OFF | RT OFF");
        let waiting = Run {
            upscaler: Some(("3.1.5".into(), None)),
            ray_tracing: BuilderStatus::Waiting,
            ..Run::default()
        };
        assert_eq!(run_lines(&waiting, None)[1].1, "3.1.5 | WAITING");
        assert_eq!(run_lines(&waiting, None)[2].1, "FG OFF | RR OFF | RT WAIT");
    }

    /// The header carries the mark (red in its right half) over a red line.
    #[test]
    fn the_header_carries_the_mark_and_the_build() {
        let mut c = Canvas::new(BASE_W, BASE_H, BG);
        paint_header(&mut c, "V1.0 3743AE3");
        assert_eq!(c.rgb[(HEADER_H as usize) * BASE_W as usize + 100], BRAND);
        let mark_red = (7..23).any(|y| (30..46).any(|x| c.rgb[y * BASE_W as usize + x] == BRAND));
        assert!(mark_red);
    }

    /// The banner of pipelines being made: its lines fit in it, its bar
    /// grows as they are made, and it goes where it does not cover the
    /// panel (in the upper left corner, 540x456 at 1x).
    #[test]
    fn the_compile_banner_fits_and_keeps_off_the_panel() {
        let width = |text: &str, px: u32| 14 + text.chars().count() as u32 * (GLYPH.0 + 1) * px;
        assert!(width(&format!("COMPILING SHADERS: {} LEFT \u{2014}", 99_999), 2) <= BANNER_W);
        assert!(width(BANNER_HINT, 1) <= BANNER_W);
        // The dash is drawn as a dash, not as a box.
        let (mut dash, mut minus) = (Canvas::new(8, 8, BG), Canvas::new(8, 8, BG));
        dash.text(0, 0, 1, WHITE, "\u{2014}");
        minus.text(0, 0, 1, WHITE, "-");
        assert_eq!(dash.rgb, minus.rgb);
        let filled = |c: &Canvas| (14..BANNER_W as usize - 14).filter(|&x| c.rgb[44 * BANNER_W as usize + x] == YELLOW).count();
        let (early, late) = (paint_compile_banner(300, 400), paint_compile_banner(100, 400));
        assert!(filled(&early) < filled(&late));
        assert_eq!(filled(&paint_compile_banner(400, 400)), 8);
        let pitch = (BANNER_W * 2 * 8).next_multiple_of(256) as usize;
        assert_eq!(early.pack(2, DXGI_FORMAT_R16G16B16A16_FLOAT, pitch).len(), pitch * 2 * BANNER_H as usize);
        // 1080p: at the top in the middle, clear of the panel.
        let panel = Some((0, 0, BASE_W, BASE_H));
        assert_eq!(banner_origin((1920, 1080), (BANNER_W, BANNER_H), 1, panel), (720, 12));
        // 720p: the middle would cover the panel: at the bottom.
        assert_eq!(banner_origin((1280, 720), (BANNER_W, BANNER_H), 1, panel), (400, 720 - BANNER_H - 12));
        assert_eq!(banner_origin((1280, 720), (BANNER_W, BANNER_H), 1, None), (400, 12));
        // 4K at 2x.
        assert_eq!(banner_origin((3840, 2160), (2 * BANNER_W, 2 * BANNER_H), 2, Some((0, 0, 2 * BASE_W, 2 * BASE_H))), (1440, 24));
    }

    #[test]
    fn counters_that_went_back_to_nothing_count_from_there() {
        let (mut a, mut b) = (Counters::default(), Counters::default());
        (a.0[0], b.0[0]) = (10, 30);
        (a.0[1], b.0[1]) = (50, 20);
        let c = b.since(a, 10.0);
        assert_eq!((c[0], c[1]), (2.0, 2.0));
    }
}

#[cfg(test)]
mod busy_tests {
    use super::busy_pct;

    #[test]
    fn busy_is_the_share_of_time_not_idle() {
        assert_eq!(busy_pct((0, 0), (25, 100)), 75.0);
        assert_eq!(busy_pct((0, 0), (100, 100)), 0.0);
    }

    #[test]
    fn counters_that_step_back_do_not_panic() {
        assert_eq!(busy_pct((10, 156_250), (10, 0)), 0.0);
        assert_eq!(busy_pct((500, 1_000), (400, 900)), 0.0);
        assert_eq!(busy_pct((500, 1_000), (400, 1_100)), 100.0);
    }
}
