//! Project ReVIve's emblem and wordmark, for every picture that carries the brand (the F9 HUD's
//! header, the F10 menu's, the pipelines' progress panel): the emblem (the cherry V with the
//! light R and the palm cut out of it, the Nordic Slate & Cherry mark, `assets/raw/revive-emblem-128.rgba`)
//! from its raw bitmap, scaled to any height, and the "REVIVE" wordmark with its middle V and I in
//! the brand's cherry (the classic panels' text).

/// The brand's accent, Alizarin Cherry #F42A42 (the emblem's triangle).
pub const RED: [u8; 3] = [0xF4, 0x2A, 0x42];

/// The wordmark's pieces from the left: the text, and whether it is in the accent (the V and I in
/// the middle) or light. Drawn one after another they read "REVIVE".
pub const WORDMARK: [(&str, bool); 3] = [("RE", false), ("VI", true), ("VE", false)];

/// The wordmark's letters in one piece.
pub const WORD: &str = "REVIVE";

/// The light the wordmark's other letters are in on a dark ground: the brand's primary text,
/// #F0F4FA.
pub const WHITE: [u8; 3] = [0xF0, 0xF4, 0xFA];

/// The colours of one of the launcher's themes (`launcher-web/frontend/css/themes.css`, and the
/// emblem's in `js/themes.js`), for the F9 HUD, the F10 menu and the pipelines' progress panel.
/// What says good, near the limit or wrong is the same in every theme and is not here.
#[derive(Debug, PartialEq)]
pub struct Skin {
    pub id: &'static str,
    pub accent: [u8; 3],
    /// The emblem's coloured part, from its top to its bottom, and its light part.
    pub logo: [[u8; 3]; 2],
    pub ink: [u8; 3],
    /// The menu's ground, top and bottom, and the light in its corners.
    pub ground: [[u8; 3]; 2],
    pub glow: [u8; 3],
    /// The row picked.
    pub pill: [u8; 3],
    /// The HUD's ground at its top (its bottom is the menu's), its edge, and its tracks.
    pub panel: [u8; 3],
    pub edge: [u8; 3],
    pub track: [u8; 3],
    /// Text: primary, secondary, muted.
    pub text: [u8; 3],
    pub soft: [u8; 3],
    pub dim: [u8; 3],
}

const fn hex(v: u32) -> [u8; 3] {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

/// The launcher's themes, ReVIve Red first.
pub static SKINS: [Skin; 7] = [
    Skin {
        id: "red", accent: RED, logo: [RED, RED], ink: WHITE,
        ground: [hex(0x10151D), hex(0x0B0F14)], glow: hex(0x5E1220), pill: hex(0x1A222D),
        panel: hex(0x131921), edge: hex(0x2E3642), track: hex(0x242C38),
        text: WHITE, soft: hex(0xB6C2D4), dim: hex(0x7E8DA3),
    },
    Skin {
        id: "green", accent: hex(0x76B900), logo: [hex(0x76B900), hex(0x76B900)], ink: WHITE,
        ground: [hex(0x12160F), hex(0x0C0F0B)], glow: hex(0x2D4700), pill: hex(0x20271B),
        panel: hex(0x181D15), edge: hex(0x31342F), track: hex(0x2B3325),
        text: hex(0xF1F6EC), soft: hex(0xBCC7B1), dim: hex(0x86937A),
    },
    Skin {
        id: "blue", accent: hex(0x1F9BF5), logo: [hex(0x1F9BF5), hex(0x1F9BF5)], ink: WHITE,
        ground: [hex(0x0D1522), hex(0x080E18)], glow: hex(0x093962), pill: hex(0x18263C),
        panel: hex(0x111C2D), edge: hex(0x2D333D), track: hex(0x20304A),
        text: hex(0xEEF5FD), soft: hex(0xAFC2DA), dim: hex(0x768BA8),
    },
    Skin {
        id: "neon", accent: hex(0xFF2E9A), logo: [hex(0xFF2E9A), hex(0x22DDF5)], ink: hex(0xF6EEFF),
        ground: [hex(0x150D24), hex(0x0D0818)], glow: hex(0x650E3D), pill: hex(0x291A45),
        panel: hex(0x1D1232), edge: hex(0x322D3D), track: hex(0x342257),
        text: hex(0xF6EEFF), soft: hex(0xC7B4E3), dim: hex(0x9180B0),
    },
    Skin {
        id: "obsidian", accent: hex(0x8A93A3), logo: [hex(0x8A93A3), hex(0x8A93A3)], ink: hex(0xF2F3F5),
        ground: [hex(0x0E0E10), hex(0x070708)], glow: hex(0x2C3037), pill: hex(0x1D1D21),
        panel: hex(0x131316), edge: hex(0x2D2D2E), track: hex(0x29292E),
        text: hex(0xF2F3F5), soft: hex(0xB4B7BE), dim: hex(0x82858E),
    },
    Skin {
        id: "sunset", accent: hex(0xFF7A45), logo: [hex(0xFFB03A), hex(0xFF4F7B)], ink: hex(0xFFF4EC),
        ground: [hex(0x1C1118), hex(0x130B10)], glow: hex(0x652811), pill: hex(0x36202E),
        panel: hex(0x271721), edge: hex(0x393033), track: hex(0x442A3A),
        text: hex(0xFFF4EC), soft: hex(0xDCBFB8), dim: hex(0xA68A8A),
    },
    Skin {
        id: "violet", accent: hex(0x9B6BFF), logo: [hex(0x9B6BFF), hex(0x9B6BFF)], ink: hex(0xF2EFFC),
        ground: [hex(0x131022), hex(0x0C0A16)], glow: hex(0x39226E), pill: hex(0x25203F),
        panel: hex(0x1A162E), edge: hex(0x312F3B), track: hex(0x302A50),
        text: hex(0xF2EFFC), soft: hex(0xBDB5DA), dim: hex(0x8A82AA),
    },
];

fn skin_named(name: &str) -> Option<&'static Skin> {
    let name = name.trim();
    SKINS.iter().find(|skin| skin.id.eq_ignore_ascii_case(name))
}

/// The theme of this run (`REVIVE_THEME`, the launcher's theme): ReVIve Red unasked, or for a
/// name that is none.
pub fn skin() -> &'static Skin {
    static NOW: std::sync::OnceLock<&'static Skin> = std::sync::OnceLock::new();
    NOW.get_or_init(|| {
        let Some(asked) = std::env::var("REVIVE_THEME").ok().filter(|v| !v.trim().is_empty()) else {
            return &SKINS[0];
        };
        skin_named(&asked).unwrap_or_else(|| {
            tracing::warn!(asked, "REVIVE_THEME names no theme; ReVIve Red is used");
            &SKINS[0]
        })
    })
}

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
                tone: super::Tone::Rgb(if red { skin().accent } else { skin().ink }),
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

/// The emblem's bitmap in this run's theme, made once.
fn emblem() -> Bitmap {
    static B: std::sync::OnceLock<Bitmap> = std::sync::OnceLock::new();
    *B.get_or_init(|| emblem_in(skin()))
}

/// The emblem in the colours of `skin`: every pixel of the file is a mix of [`RED`] and [`WHITE`],
/// and keeps its share of each (as `launcher-web/frontend/js/themes.js` does).
fn emblem_in(skin: &Skin) -> Bitmap {
    let own = Bitmap::of(EMBLEM);
    if skin.logo == [RED, RED] && skin.ink == WHITE {
        return own;
    }
    let mut px = own.px.to_vec();
    let (last, row) = ((own.h - 1) as f32, own.w as usize);
    for (i, p) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let down = (i / row) as f32 / last;
        let share = ((f32::from(WHITE[1]) - f32::from(p[1])) / f32::from(WHITE[1] - RED[1])).clamp(0.0, 1.0);
        for c in 0..3 {
            let [top, bottom, ink] = [skin.logo[0][c], skin.logo[1][c], skin.ink[c]].map(f32::from);
            p[c] = (ink + (top + (bottom - top) * down - ink) * share).round() as u8;
        }
    }
    Bitmap { px: px.leak(), ..own }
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

    /// The launcher's own files are where a theme is made: the game's colours are those.
    #[test]
    fn the_skins_are_the_launchers_themes() {
        const JS: &str = include_str!("../../../../../launcher-web/frontend/js/themes.js");
        const CSS: &str = include_str!("../../../../../launcher-web/frontend/css/themes.css");
        let code = |c: [u8; 3]| format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2]);
        assert_eq!(JS.matches("{ id: '").count(), SKINS.len());
        for skin in &SKINS {
            let line = JS.lines().find(|l| l.contains(&format!("{{ id: '{}'", skin.id))).expect(skin.id);
            for c in [skin.logo[0], skin.logo[1], skin.ink] {
                assert!(line.contains(&code(c)), "{} {}", skin.id, code(c));
            }
            assert_eq!(skin_named(&skin.id.to_uppercase()), Some(skin));
            if skin.id == "red" {
                continue;
            }
            let block = CSS.split(&format!("[data-theme=\"{}\"] {{", skin.id)).nth(1).expect(skin.id);
            let block = &block[..block.find('}').unwrap()];
            for (token, c) in [
                ("--accent", skin.accent), ("--bg-canvas-elevated", skin.ground[0]), ("--bg-canvas", skin.ground[1]),
                ("--text-primary", skin.text), ("--text-secondary", skin.soft), ("--text-muted", skin.dim),
            ] {
                assert!(block.contains(&format!("{token}: {};", code(c))), "{} {token}", skin.id);
            }
        }
        assert_eq!(skin_named("no such theme"), None);
    }

    #[test]
    fn the_emblem_takes_a_themes_colours_and_keeps_its_shape() {
        let own = Bitmap::of(EMBLEM);
        assert_eq!(emblem_in(&SKINS[0]).px, own.px);
        for skin in &SKINS[1..] {
            let made = emblem_in(skin);
            assert_eq!((made.w, made.h), (own.w, own.h));
            let near = |p: &[u8], c: [u8; 3]| (0..3).all(|i| p[i].abs_diff(c[i]) < 12);
            let (mut accent, mut light) = (0, 0);
            for (i, (a, b)) in own.px.chunks_exact(4).zip(made.px.chunks_exact(4)).enumerate() {
                assert_eq!(a[3], b[3]);
                if a[3] < 255 {
                    continue;
                }
                let down = (i as u32 / own.w) as f32 / (own.h - 1) as f32;
                let colour = std::array::from_fn(|c| {
                    let [top, bottom] = [skin.logo[0][c], skin.logo[1][c]].map(f32::from);
                    (top + (bottom - top) * down) as u8
                });
                accent += u32::from(near(a, RED) && near(b, colour));
                light += u32::from(near(a, WHITE) && near(b, skin.ink));
                assert!(!near(a, RED) || near(b, colour), "{} {a:?} {b:?}", skin.id);
            }
            assert!(accent > 500 && light > 500, "{} {accent} {light}", skin.id);
        }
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
