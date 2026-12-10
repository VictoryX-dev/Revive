//! The ReVIve emblem (the red and white V with the palm in it), from `assets/raw`: straight RGBA,
//! u32 LE width, u32 LE height, then the rows top to bottom. No dependencies: the launcher draws
//! it (theme.rs), and build.rs renders it into the executables' icon.

/// The emblem at 375 x 256, transparent around it.
const LOGO_RAW: &[u8] = include_bytes!("../../assets/raw/revive-logo-256.rgba");

/// The emblem's proportions (width over height).
pub const LOGO_ASPECT: f32 = 375.0 / 256.0;

/// The brand red, #FF1A27.
pub const RED: [u8; 3] = [255, 26, 39];
/// The icon's tile.
pub const GROUND: [u8; 3] = [14, 12, 14];

/// A straight-RGBA picture.
pub struct Bitmap<'a> {
    pub w: usize,
    pub h: usize,
    pub px: &'a [u8],
}

/// The emblem's master bitmap.
pub fn logo() -> Bitmap<'static> {
    let le = |i: usize| u32::from_le_bytes([LOGO_RAW[i], LOGO_RAW[i + 1], LOGO_RAW[i + 2], LOGO_RAW[i + 3]]) as usize;
    let (w, h) = (le(0), le(4));
    assert_eq!(LOGO_RAW.len(), 8 + w * h * 4, "assets/raw/revive-logo-256.rgba");
    Bitmap {
        w,
        h,
        px: &LOGO_RAW[8..],
    }
}

impl Bitmap<'_> {
    /// The picture's average over the rectangle `[x0, x1) x [y0, y1)` of its own pixels
    /// (transparent outside it), premultiplied, 0..1. Each pixel counts by how much of it the
    /// rectangle covers: a box filter. A rectangle narrower than a pixel is widened to one, which
    /// makes it bilinear when the picture is enlarged.
    pub fn area(&self, mut x0: f32, mut y0: f32, mut x1: f32, mut y1: f32) -> [f32; 4] {
        for (a, b) in [(&mut x0, &mut x1), (&mut y0, &mut y1)] {
            if *b - *a < 1.0 {
                let c = (*a + *b) / 2.0;
                (*a, *b) = (c - 0.5, c + 0.5);
            }
        }
        let total = (x1 - x0) * (y1 - y0);
        let mut acc = [0.0f32; 4];
        let (sx, ex) = (x0.floor().max(0.0) as usize, (x1.ceil().max(0.0) as usize).min(self.w));
        let (sy, ey) = (y0.floor().max(0.0) as usize, (y1.ceil().max(0.0) as usize).min(self.h));
        for y in sy..ey {
            let wy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).max(0.0);
            if wy == 0.0 {
                continue;
            }
            for x in sx..ex {
                let wx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).max(0.0);
                let p = &self.px[(y * self.w + x) * 4..][..4];
                let a = f32::from(p[3]) / 255.0 * wx * wy;
                for c in 0..3 {
                    acc[c] += f32::from(p[c]) / 255.0 * a;
                }
                acc[3] += a;
            }
        }
        acc.map(|v| v / total)
    }

    /// The picture at `w` x `h` pixels (stretched to them: keep its proportions in the size
    /// asked), straight RGBA.
    pub fn scaled(&self, w: usize, h: usize) -> Vec<u8> {
        let (kx, ky) = (self.w as f32 / w as f32, self.h as f32 / h as f32);
        let mut out = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f32 * kx, y as f32 * ky);
                out.extend(straight(self.area(fx, fy, fx + kx, fy + ky)));
            }
        }
        out
    }
}

/// Premultiplied 0..1 to straight RGBA8.
fn straight(p: [f32; 4]) -> [u8; 4] {
    if p[3] <= 0.0 {
        return [0; 4];
    }
    let to = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    [to(p[0] / p[3]), to(p[1] / p[3]), to(p[2] / p[3]), to(p[3])]
}

/// The app icon at `size` x `size` pixels, straight RGBA: a near-black rounded tile edged in
/// the red, the emblem centred on it (the tile 4x4 supersampled, the emblem box-filtered from its
/// master; transparent outside the tile).
pub fn icon_rgba(size: u32) -> Vec<u8> {
    let logo = logo();
    let n = size as f32;
    let radius = n * 0.2;
    let border = (n / 30.0).max(1.0);
    // Small icons give the emblem more of the tile: at 16 pixels every one counts.
    let pad = if size <= 32 { n * 0.09 } else { n * 0.12 };
    let ew = n - 2.0 * pad;
    let eh = ew / LOGO_ASPECT;
    // A touch above the middle: the emblem's point leaves the bottom emptier than the top.
    let origin = [pad, (n - eh) / 2.0 - eh * 0.03];
    let k = logo.w as f32 / ew;
    let f = |v: u8| f32::from(v) / 255.0;
    let (ground, red) = (GROUND.map(f), RED.map(f));
    // Signed distance to the rounded tile's edge (negative inside).
    let tile = |x: f32, y: f32| {
        let h = n / 2.0 - radius;
        let (dx, dy) = (((x - n / 2.0).abs() - h).max(0.0), ((y - n / 2.0).abs() - h).max(0.0));
        let outside = (dx * dx + dy * dy).sqrt();
        let inner = ((x - n / 2.0).abs().max((y - n / 2.0).abs()) - h).min(0.0);
        outside + inner - radius
    };
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut edge, mut inside) = (0.0f32, 0.0f32);
            for sy in 0..4 {
                for sx in 0..4 {
                    let (x, y) = (px as f32 + (sx as f32 + 0.5) / 4.0, py as f32 + (sy as f32 + 0.5) / 4.0);
                    let d = tile(x, y);
                    if d > 0.0 {
                        continue;
                    }
                    if d > -border {
                        edge += 1.0 / 16.0;
                    } else {
                        inside += 1.0 / 16.0;
                    }
                }
            }
            let (x0, y0) = ((px as f32 - origin[0]) * k, (py as f32 - origin[1]) * k);
            let e = logo.area(x0, y0, x0 + k, y0 + k);
            let mut p = [0.0f32; 4];
            for c in 0..3 {
                p[c] = red[c] * edge + (e[c] + ground[c] * (1.0 - e[3])) * inside;
            }
            p[3] = edge + inside;
            out.extend(straight(p));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_is_a_tile_with_the_emblem_on_it() {
        let size = 64;
        let px = icon_rgba(size);
        assert_eq!(px.len(), (size * size * 4) as usize);
        let at = |x: u32, y: u32| &px[((y * size + x) * 4) as usize..][..4];
        // The corner is outside the rounded tile; the middle of the tile is opaque.
        assert_eq!(at(0, 0)[3], 0);
        assert_eq!(at(32, 32)[3], 255);
        // Some of it is red and some white (the emblem's two colours).
        let red = px
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] > 200 && p[1] < 60 && p[3] == 255)
            .count();
        let white = px
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] > 230 && p[1] > 230 && p[3] == 255)
            .count();
        assert!(red > 100 && white > 100, "red {red}, white {white}");
    }

    #[test]
    fn the_emblem_scales_with_its_colours() {
        let logo = logo();
        assert_eq!((logo.w, logo.h), (375, 256));
        let small = logo.scaled(44, 30);
        assert_eq!(small.len(), 44 * 30 * 4);
        let opaque = small.as_chunks::<4>().0.iter().filter(|p| p[3] > 200).count();
        assert!(opaque > 100, "opaque {opaque}");
        // At its own size an opaque pixel is the master's.
        let same = logo.scaled(375, 256);
        let i = logo.px.as_chunks::<4>().0.iter().position(|p| p[3] == 255).unwrap() * 4;
        assert_eq!(same[i..i + 4], logo.px[i..i + 4]);
    }
}
