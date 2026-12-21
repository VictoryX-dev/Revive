// Ported from the author's own panel (crates/darner-gpu/src/host/blend.rs, their Darner branch).
//! Our F3 panel as the user drew it: two translucent bars over the picture, Windows'
//! own fonts (Segoe UI, and a narrow Bahnschrift where asked for, smoothed), drawn into a premultiplied RGBA picture on the processor and
//! blended over the swap chain's buffer by a small pixel program (the panel of `hud.rs` used to
//! be copied over the picture, which cannot be translucent).

use std::cell::RefCell;

/// How much larger the figures (Bahnschrift) are drawn than the size asked.
pub(crate) const FIGURES: f32 = 1.18;

/// The halo's colour (the text-only theme's): the brand's slate, #0B0F14, not black.
const SLATE: [u8; 3] = [0x0B, 0x0F, 0x14];

/// A premultiplied RGBA picture (bytes R, G, B, A).
pub(crate) struct Canvas {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
    /// The face of the texts from here on.
    pub face: Face,
    /// The layout's scale (pixels a reference unit): figures up to 21 units are drawn larger.
    pub k: f32,
    /// Texts get a dark halo (only where there is no ground behind them: the text-only theme;
    /// on a ground they are drawn flat).
    pub halo: bool,
}

/// A text's face: Segoe UI, or Windows' own Bahnschrift, semibold and a little narrow (Segoe UI
/// where Windows has not got it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Face {
    #[default]
    Plain,
    Names,
    /// Impact: the performance HUD's figures and headings (the settings menu's title face).
    Impact,
    /// Segoe UI: the performance HUD's labels and values (the settings menu's body face).
    Segoe,
    /// Segoe UI Semibold: the HUD's figures, values and small headings, as the launcher's (Segoe
    /// UI where Windows has not got it).
    SegoeSemibold,
}

impl Face {
    /// The name Windows knows it by, and gives back.
    fn name(self) -> &'static str {
        match self {
            Face::Plain => "Verdana",
            Face::Names => "Bahnschrift SemiBold Condensed",
            Face::Impact => "Impact",
            Face::Segoe => "Segoe UI",
            Face::SegoeSemibold => "Segoe UI Semibold",
        }
    }
}

/// Horizontal placement of a text.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Align {
    Left,
}

impl Canvas {
    pub fn new(w: u32, h: u32) -> Canvas {
        Canvas {
            w,
            h,
            px: vec![0; (w * h * 4) as usize],
            face: Face::Plain,
            k: 1.0,
            halo: false,
        }
    }

    /// `color` at `alpha` over what is there, at one pixel.
    fn put(&mut self, x: i32, y: i32, [r, g, b]: [u8; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || alpha <= 0.0 {
            return;
        }
        let a = alpha.min(1.0);
        let i = ((y as u32 * self.w + x as u32) * 4) as usize;
        let keep = 1.0 - a;
        let p = &mut self.px[i..i + 4];
        p[0] = (f32::from(r) * a + f32::from(p[0]) * keep).round() as u8;
        p[1] = (f32::from(g) * a + f32::from(p[1]) * keep).round() as u8;
        p[2] = (f32::from(b) * a + f32::from(p[2]) * keep).round() as u8;
        p[3] = (255.0 * a + f32::from(p[3]) * keep).round() as u8;
    }

    /// The width [`Canvas::text`] gives `text` of `size` and `weight`, nothing drawn (the
    /// HUD lays its rows out before it paints them).
    pub fn measure(&mut self, size: f32, weight: i32, text: &str) -> f32 {
        let size = if weight >= 600 && size <= 18.0 * self.k {
            size * FIGURES
        } else {
            size
        };
        GDI.with(|g| {
            let mut g = g.borrow_mut();
            let g = g.get_or_insert_with(Gdi::new);
            g.choose(if weight >= 600 {
                Face::Names
            } else {
                self.face
            });
            g.cached(size, weight, text).map_or(0.0, |found| found.0 as f32)
        })
    }

    /// `text` in Segoe UI of `size` pixels and `weight` (400 normal, 600 semibold, 700 bold),
    /// its cell's top at `y`; returns its width.
    #[allow(clippy::too_many_arguments)]
    pub fn text(
        &mut self,
        x: f32,
        y: f32,
        size: f32,
        weight: i32,
        color: [u8; 3],
        alpha: f32,
        align: Align,
        text: &str,
    ) -> f32 {
        // (Bahnschrift's condensed figures look smaller than Verdana's labels at one size.)
        let size = if weight >= 600 && size <= 18.0 * self.k {
            size * FIGURES
        } else {
            size
        };
        let Some(found) = GDI.with(|g| {
            let mut g = g.borrow_mut();
            let g = g.get_or_insert_with(Gdi::new);
            // (As the settings menu: figures and headings in Bahnschrift, the rest in Verdana.)
            g.choose(if weight >= 600 {
                Face::Names
            } else {
                self.face
            });
            g.cached(size, weight, text)
        }) else {
            return 0.0;
        };
        let (w, h, mask) = (found.0, found.1, &found.2);
        let x0 = match align {
            Align::Left => x,
        }
        .round() as i32;
        // (Bahnschrift's letters sit higher in their cell: the same middle as Segoe UI's.)
        let lower = if narrow_here(if weight >= 600 {
            Face::Names
        } else {
            self.face
        }) {
            size * 0.08
        } else {
            0.0
        };
        let y0 = (y + lower).round() as i32;
        // With no ground behind it, a dark halo first (below and to the right, and a lighter one on
        // the other sides), so that small text reads over a bright picture and over a grey one.
        let off = (size / 14.0).round().max(1.0) as i32;
        let shade = if self.halo { 1.0 } else { 0.0 };
        for (dx, dy, c, a) in [
            (off, off, SLATE, 0.80 * alpha * shade),
            (off, 0, SLATE, 0.55 * alpha * shade),
            (0, off, SLATE, 0.55 * alpha * shade),
            (-off, 0, SLATE, 0.30 * alpha * shade),
            (0, -off, SLATE, 0.30 * alpha * shade),
            (0, 0, color, alpha),
        ] {
            if a <= 0.0 {
                continue;
            }
            for yy in 0..h {
                for xx in 0..w {
                    let m = mask[(yy * w + xx) as usize];
                    if m > 0 {
                        self.put(
                            x0 + xx as i32 + dx,
                            y0 + yy as i32 + dy,
                            c,
                            a * f32::from(m) / 255.0,
                        );
                    }
                }
            }
        }
        w as f32
    }
}

/// Whether this thread's GDI draws `face` in one of Bahnschrift's.
fn narrow_here(face: Face) -> bool {
    face != Face::Plain
        && GDI.with(|g| {
            g.borrow()
                .as_ref()
                .is_some_and(|g| g.found.get(&face) == Some(&true))
        })
}

fn is_digit(unit: u16) -> bool {
    (u16::from(b'0')..=u16::from(b'9')).contains(&unit)
}

/// Whether `face` lays its figures out digit by digit at `weight`: Verdana's semibold (the old
/// panels'), and the HUD's faces always, so that a live figure keeps its width.
fn tabular_in(face: Face, weight: i32) -> bool {
    match face {
        Face::Plain => weight == 600,
        Face::Names => false,
        Face::Impact | Face::Segoe | Face::SegoeSemibold => true,
    }
}

/// Whether a text has figures to lay out digit by digit (not with a surrogate pair, which must
/// not be split).
fn tabular(wide: &[u16]) -> bool {
    wide.iter().any(|&u| is_digit(u))
        && !wide.iter().any(|u| (0xD800..0xE000).contains(u))
}

thread_local! {
    static GDI: RefCell<Option<Gdi>> = const { RefCell::new(None) };
}

/// A memory device context with a 32-bit picture to draw text into, and the fonts made so far.
struct Gdi {
    dc: windows_sys::Win32::Graphics::Gdi::HDC,
    bits: *mut u8,
    bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
    bw: u32,
    bh: u32,
    fonts: Vec<((Face, u32, i32), windows_sys::Win32::Graphics::Gdi::HFONT)>,
    /// The face of the texts now, and which of the narrow ones Windows has (each asked once).
    face: Face,
    found: std::collections::HashMap<Face, bool>,
    /// Texts drawn before (labels repeat every picture; numbers often do).
    cache: std::collections::HashMap<(Face, u32, i32, String), std::rc::Rc<(u32, u32, Vec<u8>)>>,
}

impl Drop for Gdi {
    /// The painting thread ends with its panel: what it made is given back.
    fn drop(&mut self) {
        use windows_sys::Win32::Graphics::Gdi::{DeleteDC, DeleteObject};
        // SAFETY: our DC, deleted first so that nothing of ours is selected into a live one,
        // then the bitmap and the fonts we made; none is used after.
        unsafe {
            DeleteDC(self.dc);
            DeleteObject(self.bitmap);
            for &(_, font) in &self.fonts {
                DeleteObject(font);
            }
        }
    }
}

impl Gdi {
    fn new() -> Gdi {
        use windows_sys::Win32::Graphics::Gdi::*;
        let (bw, bh) = (4096u32, 512u32);
        // SAFETY: a memory DC and a DIB section of our own, selected into it for the run.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = bw as i32;
            bi.bmiHeader.biHeight = -(bh as i32);
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB;
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            SelectObject(dc, bmp);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00FF_FFFF);
            Gdi {
                dc,
                bits: bits.cast(),
                bitmap: bmp,
                bw,
                bh,
                fonts: Vec::new(),
                face: Face::Plain,
                found: std::collections::HashMap::new(),
                cache: std::collections::HashMap::new(),
            }
        }
    }

    /// The face for the texts from here on: `face` if Windows gives it (it gives another for a
    /// name it has not got, which is asked back), else Segoe UI.
    fn choose(&mut self, face: Face) {
        use windows_sys::Win32::Graphics::Gdi::GetTextFaceW;
        if face != Face::Plain && !self.found.contains_key(&face) {
            self.face = face;
            self.font(20.0, 400);
            let mut name = [0u16; 64];
            // SAFETY: our DC, with the font just selected; the buffer and its length.
            let n = unsafe { GetTextFaceW(self.dc, name.len() as i32, name.as_mut_ptr()) };
            let got = String::from_utf16_lossy(&name[..(n.max(0) as usize).min(name.len())]);
            self.found
                .insert(face, got.trim_end_matches('\0') == face.name());
        }
        let here = self.found.get(&face) == Some(&true);
        self.face = if here {
            face
        } else if face == Face::SegoeSemibold && self.found.get(&Face::Segoe) != Some(&false) {
            // (Its regular weight, asked as the plain face is.)
            self.choose(Face::Segoe);
            return;
        } else {
            Face::Plain
        };
    }

    fn font(&mut self, size: f32, weight: i32) {
        use windows_sys::Win32::Graphics::Gdi::*;
        let key = (self.face, size.round() as u32, weight);
        let font = match self.fonts.iter().find(|f| f.0 == key) {
            Some(f) => f.1,
            None => {
                let face: Vec<u16> = self.face.name().encode_utf16().chain([0]).collect();
                // SAFETY: a plain font creation; kept for the run.
                let f = unsafe {
                    CreateFontW(
                        -(key.1 as i32),
                        0,
                        0,
                        0,
                        weight,
                        0,
                        0,
                        0,
                        u32::from(DEFAULT_CHARSET),
                        u32::from(OUT_TT_PRECIS),
                        u32::from(CLIP_DEFAULT_PRECIS),
                        u32::from(ANTIALIASED_QUALITY),
                        u32::from(VARIABLE_PITCH | FF_SWISS),
                        face.as_ptr(),
                    )
                };
                self.fonts.push((key, f));
                f
            }
        };
        // SAFETY: our DC and a font of ours.
        unsafe { SelectObject(self.dc, font) };
    }

    /// How many times as large a text of `size` is drawn before it is brought down: GDI fits
    /// small letters to the pixels, which opened holes in words ("Tem p"); drawn large and
    /// averaged down they keep their shapes. Less for a text too tall for the picture.
    fn times(&self, size: f32) -> u32 {
        (self.bh / (size.round().max(1.0) as u32 * 2)).clamp(1, 4)
    }

    /// Where each character of `wide` goes in the font selected when every digit takes the same
    /// room (a narrower one in its middle), and the whole width: a live figure
    /// keeps its size and place as it changes.
    fn places(&self, wide: &[u16]) -> (Vec<i32>, u32) {
        use windows_sys::Win32::Graphics::Gdi::GetTextExtentPoint32W;
        let width = |unit: u16| {
            let mut sz = windows_sys::Win32::Foundation::SIZE::default();
            // SAFETY: our DC; one character.
            unsafe { GetTextExtentPoint32W(self.dc, &unit, 1, &mut sz) };
            sz.cx.max(0)
        };
        let cell = (u16::from(b'0')..=u16::from(b'9'))
            .map(width)
            .max()
            .unwrap_or(0);
        let mut x = 0;
        let places = wide
            .iter()
            .map(|&unit| {
                let own = width(unit);
                let room = if is_digit(unit) { cell } else { own };
                let at = x + (room - own) / 2;
                x += room;
                at
            })
            .collect();
        (places, x.max(0) as u32)
    }

    /// [`Gdi::draw`], kept: a text drawn before is not drawn again.
    fn cached(
        &mut self,
        size: f32,
        weight: i32,
        text: &str,
    ) -> Option<std::rc::Rc<(u32, u32, Vec<u8>)>> {
        let key = (
            self.face,
            (size * 4.0).round() as u32,
            weight,
            text.to_owned(),
        );
        if let Some(found) = self.cache.get(&key) {
            return Some(found.clone());
        }
        if self.cache.len() > 2000 {
            self.cache.clear();
        }
        let made = std::rc::Rc::new(self.draw(size, weight, text)?);
        self.cache.insert(key, made.clone());
        Some(made)
    }

    /// The text's coverage, one byte a pixel: (width, height, mask).
    fn draw(&mut self, size: f32, weight: i32, text: &str) -> Option<(u32, u32, Vec<u8>)> {
        use windows_sys::Win32::Graphics::Gdi::*;
        if self.dc.is_null() || self.bits.is_null() || text.is_empty() {
            return None;
        }
        let times = self.times(size);
        self.font(size.round() * times as f32, weight);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut sz = windows_sys::Win32::Foundation::SIZE::default();
        // SAFETY: our DC, its DIB's memory (bw x bh x 4 bytes), the string and its length.
        unsafe {
            GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut sz);
            let places =
                (tabular_in(self.face, weight) && tabular(&wide)).then(|| self.places(&wide));
            if let Some((_, total)) = &places {
                sz.cx = *total as i32;
            }
            // The picture's size once brought down (a little room right and under for what
            // reaches past the text's own), and the large one that gives it.
            let (w, h) = (
                ((sz.cx.max(1) as u32).div_ceil(times) + 4).min(self.bw / times),
                ((sz.cy.max(1) as u32).div_ceil(times) + 2).min(self.bh / times),
            );
            let (lw, lh) = (w * times, h * times);
            for row in 0..lh {
                std::ptr::write_bytes(
                    self.bits.add((row * self.bw * 4) as usize),
                    0,
                    (lw * 4) as usize,
                );
            }
            if let Some((places, _)) = &places {
                for (unit, &at) in wide.iter().zip(places) {
                    TextOutW(self.dc, at, 0, unit, 1);
                }
            } else {
                TextOutW(self.dc, 0, 0, wide.as_ptr(), wide.len() as i32);
            }
            GdiFlush();
            let mut sum = vec![0u32; (w * h) as usize];
            for row in 0..lh {
                for col in 0..lw {
                    let p = self.bits.add(((row * self.bw + col) * 4) as usize);
                    let cover = (*p).max(*p.add(1)).max(*p.add(2));
                    sum[((row / times) * w + col / times) as usize] += u32::from(cover);
                }
            }
            // (Thin strokes averaged down look faint: lifted a little.)
            let whole = (times * times * 255) as f32;
            let mask = sum
                .iter()
                .map(|&v| ((v as f32 / whole).powf(0.8) * 255.0).round() as u8)
                .collect();
            Some((w, h, mask))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn face_names_and_tabular_in() {
        assert_eq!(Face::Plain.name(), "Verdana");
        assert_eq!(Face::Names.name(), "Bahnschrift SemiBold Condensed");
        assert_eq!(Face::Impact.name(), "Impact");
        assert_eq!(Face::Segoe.name(), "Segoe UI");
        assert_eq!(Face::SegoeSemibold.name(), "Segoe UI Semibold");

        // Only Verdana at semibold (600) and nothing else on the plain face.
        assert!(tabular_in(Face::Plain, 600));
        for w in [0, 399, 400, 599, 601, 700, 900] {
            assert!(!tabular_in(Face::Plain, w), "Plain at {w}");
        }
        // Bahnschrift's condensed face never, at any weight.
        for w in [400, 600, 700] {
            assert!(!tabular_in(Face::Names, w), "Names at {w}");
        }
        // The HUD faces always.
        for face in [Face::Impact, Face::Segoe, Face::SegoeSemibold] {
            for w in [400, 600, 700] {
                assert!(tabular_in(face, w), "{face:?} at {w}");
            }
        }
    }

    #[test]
    fn is_digit_only_ascii_digits() {
        for c in '0'..='9' {
            assert!(is_digit(c as u16), "{c}");
        }
        for c in ['/', ':', 'a', ' ', '-', '\0'] {
            assert!(!is_digit(c as u16), "{c:?}");
        }
        // Other digit blocks are not ASCII digits.
        assert!(!is_digit(0x0660)); // ARABIC-INDIC DIGIT ZERO
        assert!(!is_digit(0xFF10)); // FULLWIDTH DIGIT ZERO
    }

    #[test]
    fn tabular_needs_a_digit_and_no_surrogates() {
        assert!(!tabular(&[]));
        assert!(!tabular(&[b'a' as u16, b'b' as u16]));
        assert!(tabular(&[b'0' as u16]));
        assert!(tabular(&[b'a' as u16, b'1' as u16, b'x' as u16]));
        // A surrogate pair, even beside a digit, is not laid out digit by digit.
        assert!(!tabular(&[0xD800, b'1' as u16]));
        assert!(!tabular(&[b'1' as u16, 0xDFFF]));
        assert!(!tabular(&[0xD83D, 0xDE00]));
        // Just outside the surrogate range counts as an ordinary unit.
        assert!(tabular(&[0xE000, b'2' as u16]));
        // A non-ASCII digit alone is not a digit here.
        assert!(!tabular(&[0xFF10]));
    }

    #[test]
    fn narrow_here_is_false_without_a_font_chosen() {
        // Plain is never narrow; the others depend on the thread's GDI having
        // found Bahnschrift, which this fresh test thread has not asked for.
        for face in [
            Face::Plain,
            Face::Names,
            Face::Impact,
            Face::Segoe,
            Face::SegoeSemibold,
        ] {
            assert!(!narrow_here(face), "{face:?}");
        }
    }

    #[test]
    fn canvas_new_starts_blank_and_put_blends_premultiplied() {
        let mut c = Canvas::new(2, 1);
        assert_eq!((c.w, c.h), (2, 1));
        assert_eq!(c.px.len(), 8);
        assert_eq!(c.face, Face::Plain);
        assert_eq!(c.k, 1.0);
        assert!(!c.halo);
        assert!(c.px.iter().all(|&b| b == 0));
        assert_eq!(FIGURES, 1.18);
        assert_eq!(SLATE, [0x0B, 0x0F, 0x14]);

        // Full alpha replaces the pixel and leaves the neighbour alone.
        c.put(0, 0, [255, 0, 0], 1.0);
        assert_eq!(&c.px[0..4], &[255, 0, 0, 255]);
        assert_eq!(&c.px[4..8], &[0, 0, 0, 0]);

        // Half alpha over red: red keeps 127.5 -> 128, blue adds 127.5 -> 128.
        c.put(0, 0, [0, 0, 255], 0.5);
        assert_eq!(&c.px[0..4], &[128, 0, 128, 255]);

        // Alpha above 1 is clamped to 1.
        c.put(0, 0, [1, 2, 3], 2.0);
        assert_eq!(&c.px[0..4], &[1, 2, 3, 255]);

        // Zero and negative alpha leave the pixel as it is.
        c.put(0, 0, [200, 200, 200], 0.0);
        c.put(0, 0, [200, 200, 200], -0.5);
        assert_eq!(&c.px[0..4], &[1, 2, 3, 255]);

        // Out of bounds (either side) is ignored.
        for (x, y) in [
            (-1, 0),
            (2, 0),
            (0, -1),
            (0, 1),
            (i32::MIN, i32::MIN),
            (i32::MAX, i32::MAX),
        ] {
            c.put(x, y, [9, 9, 9], 1.0);
        }
        assert_eq!(&c.px[0..4], &[1, 2, 3, 255]);
        assert_eq!(&c.px[4..8], &[0, 0, 0, 0]);

        // A quarter of white over a blank pixel: 63.75 -> 64 in colour and alpha.
        c.put(1, 0, [255, 255, 255], 0.25);
        assert_eq!(&c.px[4..8], &[64, 64, 64, 64]);
    }
}
