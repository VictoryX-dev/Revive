//! Project ReVIve's emblem and wordmark, for every picture that carries the brand (the F9 HUD's
//! header, the F10 menu's, the pipelines' progress panel): the emblem (the red and white V with
//! the white palm in it, `assets/revive-logo.png`) from its raw bitmaps, scaled to any height, and
//! the "REVIVE" wordmark with its middle V and I in the brand red.

/// The brand red, #FF1A27 (taken from the emblem).
pub const RED: [u8; 3] = [255, 26, 39];

/// The wordmark's pieces from the left: the text, and whether it is in [`RED`] (the V and I in the
/// middle) or white. Drawn one after another they read "REVIVE".
pub const WORDMARK: [(&str, bool); 3] = [("RE", false), ("VI", true), ("VE", false)];

/// The wordmark's letters in one piece.
pub const WORD: &str = "REVIVE";

/// White, as the wordmark's other letters are on a dark ground.
pub const WHITE: [u8; 3] = [246, 246, 246];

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

/// The emblem's raw bitmaps (`assets/raw/`): u32 LE width and height, then straight RGBA8 rows,
/// top to bottom. The small one for small sizes, the large one for the rest.
static SMALL: &[u8] = include_bytes!("../../../../../assets/raw/revive-logo-96.rgba");
static LARGE: &[u8] = include_bytes!("../../../../../assets/raw/revive-logo-256.rgba");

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

/// The emblem's bitmaps, read once.
fn bitmaps() -> &'static (Bitmap, Bitmap) {
    static BITMAPS: std::sync::OnceLock<(Bitmap, Bitmap)> = std::sync::OnceLock::new();
    BITMAPS.get_or_init(|| (Bitmap::of(SMALL), Bitmap::of(LARGE)))
}

/// The emblem's width over its height.
pub fn aspect() -> f32 {
    let large = bitmaps().1;
    large.w as f32 / large.h as f32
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
pub fn paint_logo(x: f32, y: f32, h: f32, mut put: impl FnMut(i32, i32, [u8; 3], f32)) -> f32 {
    let width = logo_width(h);
    if !(h >= 1.0) {
        return width.max(0.0);
    }
    let (small, large) = *bitmaps();
    // The smallest bitmap at least as tall as the emblem is drawn (no bitmap is enlarged).
    let bitmap = if h <= small.h as f32 { small } else { large };
    let (left, top) = (x.round(), (y - h / 2.0).round());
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
    width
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
        let (small, large) = *bitmaps();
        assert_eq!((small.w, small.h), (141, 96));
        assert_eq!((large.w, large.h), (375, 256));
        assert!((small.w as f32 / small.h as f32 - aspect()).abs() < 0.02);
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
        // Red (#FF1A27-ish) and white both appear.
        assert!(
            solid
                .iter()
                .any(|p| p[0] > 230.0 && p[1] < 70.0 && p[2] < 80.0)
        );
        assert!(
            solid
                .iter()
                .any(|p| p[0] > 230.0 && p[1] > 230.0 && p[2] > 230.0)
        );
        // Nothing is drawn for a size too small.
        assert_eq!(
            paint_logo(0.0, 0.0, 0.5, |_, _, _, _| panic!("drawn")),
            0.5 * aspect()
        );
    }
}
