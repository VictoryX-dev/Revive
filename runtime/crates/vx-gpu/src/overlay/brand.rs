//! Project ReVIve's emblem and wordmark, for every picture that carries the brand (the F9 HUD's
//! header, the F10 menu's, the pipelines' progress panel): the emblem (the cherry V with the
//! light R and the palm cut out of it, the Nordic Slate & Cherry mark, `assets/raw/revive-emblem-128.rgba`)
//! from its raw bitmap, scaled to any height, and the "REVIVE" wordmark with its middle V and I in
//! the brand's cherry (the classic panels' text).

/// The brand's accent, Alizarin Cherry #F42A42 (the emblem's triangle).
pub const RED: [u8; 3] = [0xF4, 0x2A, 0x42];

/// The wordmark's pieces from the left: the text, and whether it is in [`RED`] (the V and I in the
/// middle) or white. Drawn one after another they read "REVIVE".
pub const WORDMARK: [(&str, bool); 3] = [("RE", false), ("VI", true), ("VE", false)];

/// The wordmark's letters in one piece.
pub const WORD: &str = "REVIVE";

/// The light the wordmark's other letters are in on a dark ground: the brand's primary text,
/// #F0F4FA.
pub const WHITE: [u8; 3] = [0xF0, 0xF4, 0xFA];

/// The wordmark as a panel's spans from `column` on, each piece in its colour (a panel drawn
/// in text has no emblem; the settings menu's look puts it before them).
pub fn spans(column: u16) -> Vec<super::Span> {
    let mut at = column;
    WORDMARK
        .iter()
        .map(|&(text, red)| {
            let span = super::Span {
                column: at,
                text: text.into(),
                tone: super::Tone::Rgb(if red { RED } else { WHITE }),
            };
            at += text.len() as u16;
            span
        })
        .collect()
}

/// Whether `spans` begin with the wordmark's ([`spans`]).
pub fn starts_with_wordmark(spans: &[super::Span]) -> bool {
    spans.len() >= WORDMARK.len()
        && spans
            .iter()
            .zip(WORDMARK)
            .all(|(s, (text, _))| s.text == text)
}

/// The emblem's raw bitmap (`assets/raw/`, from the brand's `emblem-nordic.png`, trimmed and
/// brought to 128 lines): u32 LE width and height, then straight RGBA8 rows, top to bottom.
static EMBLEM: &[u8] = include_bytes!("../../../../../assets/raw/revive-emblem-128.rgba");

/// One of the emblem's bitmaps: its size and straight RGBA8 pixels.
#[derive(Clone, Copy)]
struct Bitmap {
    w: u32,
    h: u32,
    px: &'static [u8],
}

impl Bitmap {
    fn of(raw: &'static [u8]) -> Bitmap {
        let word = |at: usize| u32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]);
        let (w, h) = (word(0), word(4));
        let px = &raw[8..];
        assert_eq!(
            px.len(),
            (w * h * 4) as usize,
            "the emblem's raw bitmap is {w} x {h}"
        );
        Bitmap { w, h, px }
    }

    /// The pixel (`x`, `y`) premultiplied, 0 to 1; transparent outside the bitmap (so that the
    /// emblem's edges fade out where it is cut by the bitmap's edge).
    fn premultiplied(&self, x: i32, y: i32) -> [f32; 4] {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return [0.0; 4];
        }
        let i = ((y as u32 * self.w + x as u32) * 4) as usize;
        let p = &self.px[i..i + 4];
        let a = f32::from(p[3]) / 255.0;
        [
            f32::from(p[0]) / 255.0 * a,
            f32::from(p[1]) / 255.0 * a,
            f32::from(p[2]) / 255.0 * a,
            a,
        ]
    }

    /// Bilinear between the four pixels around (`u`, `v`) (in pixels, a pixel's middle at
    /// its index + 0.5), in premultiplied colour so that transparent pixels add no colour.
    fn bilinear(&self, u: f32, v: f32) -> [f32; 4] {
        let (u, v) = (u - 0.5, v - 0.5);
        let (x0, y0) = (u.floor(), v.floor());
        let (fx, fy) = (u - x0, v - y0);
        let (x0, y0) = (x0 as i32, y0 as i32);
        let (a, b) = (self.premultiplied(x0, y0), self.premultiplied(x0 + 1, y0));
        let (c, d) = (
            self.premultiplied(x0, y0 + 1),
            self.premultiplied(x0 + 1, y0 + 1),
        );
        std::array::from_fn(|n| {
            let top = a[n] + (b[n] - a[n]) * fx;
            let bottom = c[n] + (d[n] - c[n]) * fx;
            top + (bottom - top) * fy
        })
    }
}

/// The emblem's bitmap, read once.
fn emblem() -> Bitmap {
    static B: std::sync::OnceLock<Bitmap> = std::sync::OnceLock::new();
    *B.get_or_init(|| Bitmap::of(EMBLEM))
}

/// The emblem's width over its height.
pub fn aspect() -> f32 {
    let e = emblem();
    e.w as f32 / e.h as f32
}

/// The emblem's width when it is `h` high.
pub fn logo_width(h: f32) -> f32 {
    h * aspect()
}

/// Paints the emblem with its left edge at `x`, its middle at `y`, `h` high (its left and top
/// edges on whole pixels, so that it stays sharp): `put(x, y, colour, alpha)` for every pixel it
/// covers, with its straight colour and coverage, to be blended over what is there. Each pixel
/// is the mean of bilinear samples spread over it (as many as the bitmap's pixels it spans), so
/// that the emblem is neither blocky nor ragged at any size. Its width.
pub fn paint_logo(x: f32, y: f32, h: f32, put: impl FnMut(i32, i32, [u8; 3], f32)) -> f32 {
    let width = logo_width(h);
    if !(h >= 1.0) {
        return width.max(0.0);
    }
    paint_bitmap(emblem(), x, y, h, width, put);
    width
}

/// A bitmap brought to a size: each pixel it covers from its top left, with its straight colour
/// and coverage.
type Scaled = Vec<(i32, i32, [u8; 3], f32)>;

/// `bitmap` painted `width` x `h` with its left edge at `x`, its middle at `y`. The pixels of a
/// size are kept (the HUD paints its header a few times a second, at one size): the last few
/// sizes asked.
fn paint_bitmap(bitmap: Bitmap, x: f32, y: f32, h: f32, width: f32, mut put: impl FnMut(i32, i32, [u8; 3], f32)) {
    type Key = (usize, u32, u32);
    static KEPT: std::sync::Mutex<Vec<(Key, std::sync::Arc<Scaled>)>> = std::sync::Mutex::new(Vec::new());
    let key = (bitmap.px.as_ptr() as usize, h.to_bits(), width.to_bits());
    let found = {
        let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        kept.iter().find(|k| k.0 == key).map(|k| k.1.clone())
    };
    let scaled = found.unwrap_or_else(|| {
        let made = std::sync::Arc::new(scale(bitmap, h, width));
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        if kept.len() >= 8 {
            kept.remove(0);
        }
        kept.push((key, made.clone()));
        made
    });
    let (left, top) = (x.round() as i32, (y - h / 2.0).round() as i32);
    for &(px, py, rgb, a) in scaled.iter() {
        put(left + px, top + py, rgb, a);
    }
}

/// [`paint_bitmap`]'s pixels of `bitmap` at `width` x `h`, from (0, 0).
fn scale(bitmap: Bitmap, h: f32, width: f32) -> Scaled {
    let mut out = Vec::new();
    let mut put = |x: i32, y: i32, rgb: [u8; 3], a: f32| out.push((x, y, rgb, a));
    let (left, top) = (0.0f32, 0.0f32);
    let (sx, sy) = (bitmap.w as f32 / width, bitmap.h as f32 / h);
    // Samples a pixel each way: one per bitmap pixel it spans, at least two.
    let n = (sx.max(sy).ceil() as u32).clamp(2, 8);
    let step = 1.0 / n as f32;
    let share = 1.0 / (n * n) as f32;
    let (cols, rows) = (width.ceil() as i32, h.ceil() as i32);
    for py in 0..rows {
        for px in 0..cols {
            let mut sum = [0.0f32; 4];
            for j in 0..n {
                let v = (py as f32 + (j as f32 + 0.5) * step) * sy;
                for i in 0..n {
                    let u = (px as f32 + (i as f32 + 0.5) * step) * sx;
                    let s = bitmap.bilinear(u, v);
                    for c in 0..4 {
                        sum[c] += s[c];
                    }
                }
            }
            let a = sum[3] * share;
            if a <= 0.002 {
                continue;
            }
            let rgb: [u8; 3] = std::array::from_fn(|c| {
                ((sum[c] * share / a) * 255.0).round().clamp(0.0, 255.0) as u8
            });
            put(left as i32 + px, top as i32 + py, rgb, a.min(1.0));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hud_theme_red_is_the_brand_red() {
        // `hud/config.rs` keeps its own literal (the launcher compiles that file alone).
        assert_eq!(super::super::hud::config::BRAND, RED);
    }

    #[test]
    fn the_bitmaps_are_whole_and_alike() {
        let e = emblem();
        assert_eq!((e.w, e.h), (184, 128));
        assert!((aspect() - 184.0 / 128.0).abs() < 1e-6);
        assert_eq!(WORDMARK.iter().map(|w| w.0).collect::<String>(), WORD);
        let spans = spans(0);
        assert!(starts_with_wordmark(&spans));
        assert_eq!(
            spans.iter().map(|s| s.column).collect::<Vec<_>>(),
            [0, 2, 4]
        );
        assert!(!starts_with_wordmark(&spans[1..]));
    }

    #[test]
    fn the_emblem_covers_its_box_with_red_and_white_and_nothing_outside() {
        let (w, h) = (64i32, 40i32);
        let mut px = vec![[0.0f32; 4]; (w * h) as usize];
        let width = paint_logo(4.0, 20.0, 30.0, |x, y, rgb, a| {
            assert!(
                (0..w).contains(&x) && (0..h).contains(&y),
                "({x}, {y}) is outside"
            );
            assert!(
                x >= 4 && y >= 5 && y < 35,
                "({x}, {y}) is outside the emblem's box"
            );
            px[(y * w + x) as usize] = [f32::from(rgb[0]), f32::from(rgb[1]), f32::from(rgb[2]), a];
        });
        assert!((width - 30.0 * aspect()).abs() < 1e-3);
        let solid: Vec<_> = px.iter().filter(|p| p[3] > 0.9).collect();
        assert!(solid.len() > 150, "{} solid pixels", solid.len());
        // Cherry (#F42A42-ish) and the light R (#F0F4FA-ish) both appear.
        assert!(
            solid
                .iter()
                .any(|p| p[0] > 220.0 && p[1] < 80.0 && p[2] < 100.0)
        );
        assert!(
            solid
                .iter()
                .any(|p| p[0] > 220.0 && p[1] > 225.0 && p[2] > 230.0)
        );
        // Asked again at a size, the same (kept).
        let mut first = Vec::new();
        paint_logo(10.0, 20.0, 24.0, |x, y, rgb, a| first.push((x, y, rgb, a)));
        let mut again = Vec::new();
        paint_logo(10.0, 20.0, 24.0, |x, y, rgb, a| again.push((x, y, rgb, a)));
        assert_eq!(first, again);
        // Nothing is drawn for a size too small.
        assert_eq!(
            paint_logo(0.0, 0.0, 0.5, |_, _, _, _| panic!("drawn")),
            0.5 * aspect()
        );
    }
}

#[cfg(test)]
mod brand_more_tests {
    use super::*;

    static RAW: [u8; 24] = [
        2, 0, 0, 0, 2, 0, 0, 0, // 2 x 2
        200, 100, 50, 128, // (0, 0) translucent
        10, 20, 30, 255, // (1, 0) opaque
        255, 255, 255, 0, // (0, 1) transparent white
        0, 0, 0, 64, // (1, 1) translucent black
    ];

    fn close(left: [f32; 4], right: [f32; 4]) {
        for c in 0..4 {
            assert!(
                (left[c] - right[c]).abs() < 1e-6,
                "channel {c}: {left:?} != {right:?}"
            );
        }
    }

    #[test]
    fn brand_more_bitmap_of_and_premultiplied_pixels() {
        let b = Bitmap::of(&RAW);
        assert_eq!((b.w, b.h), (2, 2));
        assert_eq!(b.px, &RAW[8..]);

        let a = 128.0 / 255.0;
        close(
            b.premultiplied(0, 0),
            [200.0 / 255.0 * a, 100.0 / 255.0 * a, 50.0 / 255.0 * a, a],
        );
        close(
            b.premultiplied(1, 0),
            [10.0 / 255.0, 20.0 / 255.0, 30.0 / 255.0, 1.0],
        );
        close(b.premultiplied(0, 1), [0.0; 4]);
        close(b.premultiplied(1, 1), [0.0, 0.0, 0.0, 64.0 / 255.0]);

        for (x, y) in [
            (-1, 0),
            (0, -1),
            (2, 0),
            (0, 2),
            (i32::MIN, i32::MAX),
            (i32::MAX, i32::MIN),
        ] {
            close(b.premultiplied(x, y), [0.0; 4]);
        }
    }

    #[test]
    fn brand_more_bilinear_samples_centers_edges_and_outside() {
        let b = Bitmap::of(&RAW);
        let p00 = b.premultiplied(0, 0);
        let p10 = b.premultiplied(1, 0);
        let p01 = b.premultiplied(0, 1);
        let p11 = b.premultiplied(1, 1);

        close(b.bilinear(0.5, 0.5), p00);
        close(b.bilinear(1.5, 0.5), p10);
        close(b.bilinear(0.5, 1.5), p01);
        close(b.bilinear(1.5, 1.5), p11);

        close(
            b.bilinear(1.0, 0.5),
            std::array::from_fn(|c| (p00[c] + p10[c]) / 2.0),
        );
        close(
            b.bilinear(0.5, 1.0),
            std::array::from_fn(|c| (p00[c] + p01[c]) / 2.0),
        );
        close(
            b.bilinear(1.0, 1.0),
            std::array::from_fn(|c| (p00[c] + p10[c] + p01[c] + p11[c]) / 4.0),
        );

        close(b.bilinear(0.0, 0.5), std::array::from_fn(|c| p00[c] / 2.0));
        close(b.bilinear(2.0, 0.5), std::array::from_fn(|c| p10[c] / 2.0));
        close(b.bilinear(-1.0, 0.5), [0.0; 4]);
        close(b.bilinear(3.0, 0.5), [0.0; 4]);
        close(b.bilinear(0.5, -1.0), [0.0; 4]);
        close(b.bilinear(0.5, 3.0), [0.0; 4]);
    }

    #[test]
    fn brand_more_spans_colors_and_wordmark_prefix() {
        let spans = spans(7);
        assert_eq!(
            spans
                .iter()
                .map(|s| (s.column, s.text.as_str(), s.tone))
                .collect::<Vec<_>>(),
            vec![
                (7, "RE", super::super::Tone::Rgb(WHITE)),
                (9, "VI", super::super::Tone::Rgb(RED)),
                (11, "VE", super::super::Tone::Rgb(WHITE)),
            ]
        );
        assert_eq!(
            spans.iter().map(|s| s.text.as_str()).collect::<String>(),
            WORD
        );
        assert!(starts_with_wordmark(&spans));

        let mut extra = spans.clone();
        extra.push(super::super::Span {
            column: 13,
            text: "!".into(),
            tone: super::super::Tone::Text,
        });
        assert!(starts_with_wordmark(&extra));

        let mut shifted = spans.clone();
        shifted[0].tone = super::super::Tone::Text;
        shifted[1].column = 99;
        assert!(starts_with_wordmark(&shifted), "only the text is compared");
        assert!(starts_with_wordmark(&spans[0..3]));
        assert!(!starts_with_wordmark(&spans[0..2]));
        assert!(!starts_with_wordmark(&[]));

        let mut wrong = spans.clone();
        wrong[2].text = "VX".into();
        assert!(!starts_with_wordmark(&wrong));
        wrong = spans.clone();
        wrong[0].text = "re".into();
        assert!(!starts_with_wordmark(&wrong));
    }

    #[test]
    fn brand_more_logo_width_and_negative_height() {
        assert!((logo_width(30.0) - 30.0 * aspect()).abs() < 1e-6);
        assert_eq!(logo_width(0.0), 0.0);
        assert!((logo_width(-10.0) + 10.0 * aspect()).abs() < 1e-6);
        assert_eq!(
            paint_logo(5.0, 5.0, -3.0, |_, _, _, _| panic!("drawn")),
            0.0
        );
    }
}
