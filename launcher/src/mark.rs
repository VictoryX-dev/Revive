//! The VictoryX mark, as polygons in the logo's own 0..800 x 0..394 space. No dependencies: the
//! launcher draws it (theme.rs), and build.rs renders it into the executables' icon.

/// Each piece: its corners and whether it is the red half.
pub const MARK: [(&[[f32; 2]], bool); 6] = [
    // V, left arm.
    (&[[0.0, 0.0], [120.0, 0.0], [283.0, 394.0], [213.0, 394.0]], false),
    // V, right arm.
    (&[[378.0, 0.0], [476.0, 0.0], [283.0, 394.0], [213.0, 394.0]], false),
    // X, top-left to bottom-right: white above the crossing, red below.
    (&[[358.0, 0.0], [476.0, 0.0], [634.0, 197.0], [516.0, 197.0]], false),
    (&[[516.0, 197.0], [634.0, 197.0], [793.0, 394.0], [675.0, 394.0]], true),
    // X, top-right to bottom-left: red above the crossing, white below.
    (&[[678.0, 0.0], [798.0, 0.0], [637.0, 197.0], [517.0, 197.0]], true),
    (&[[517.0, 197.0], [637.0, 197.0], [473.0, 394.0], [353.0, 394.0]], false),
];
pub const MARK_W: f32 = 800.0;
pub const MARK_H: f32 = 394.0;

/// Whether `p` is inside the convex polygon `poly` (either winding).
pub fn inside(p: [f32; 2], poly: &[[f32; 2]]) -> bool {
    let mut sign = 0.0f32;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
        let cross = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
        if cross != 0.0 {
            if sign == 0.0 {
                sign = cross.signum();
            } else if cross.signum() != sign {
                return false;
            }
        }
    }
    true
}

/// The app icon at `size` x `size` pixels, straight RGBA: a near-black rounded tile edged in
/// the red, the mark on it in white and red (4x4 supersampled, transparent outside the tile).
pub fn icon_rgba(size: u32) -> Vec<u8> {
    const GROUND: [f32; 3] = [14.0, 12.0, 14.0];
    const RED: [f32; 3] = [226.0, 18.0, 36.0];
    const WHITE: [f32; 3] = [246.0, 246.0, 246.0];
    let n = size as f32;
    let radius = n * 0.2;
    let border = (n / 28.0).max(1.0);
    // The mark fitted into the tile with a margin, centred.
    let pad = n * 0.17;
    let s = ((n - 2.0 * pad) / MARK_W).min((n - 2.0 * pad) / MARK_H);
    let origin = [(n - MARK_W * s) / 2.0, (n - MARK_H * s) / 2.0];
    let pieces: Vec<(Vec<[f32; 2]>, bool)> = MARK
        .iter()
        .map(|(pts, red)| {
            (pts.iter().map(|[x, y]| [origin[0] + x * s, origin[1] + y * s]).collect(), *red)
        })
        .collect();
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
            let (mut acc, mut cover) = ([0.0f32; 3], 0.0f32);
            for sy in 0..4 {
                for sx in 0..4 {
                    let (x, y) = (px as f32 + (sx as f32 + 0.5) / 4.0, py as f32 + (sy as f32 + 0.5) / 4.0);
                    let d = tile(x, y);
                    if d > 0.0 {
                        continue;
                    }
                    let col = if d > -border {
                        RED
                    } else {
                        pieces
                            .iter()
                            .rev()
                            .find(|(poly, _)| inside([x, y], poly))
                            .map_or(GROUND, |(_, red)| if *red { RED } else { WHITE })
                    };
                    for c in 0..3 {
                        acc[c] += col[c];
                    }
                    cover += 1.0;
                }
            }
            if cover == 0.0 {
                out.extend([0, 0, 0, 0]);
            } else {
                out.extend(acc.map(|v| (v / cover).round() as u8));
                out.push((cover / 16.0 * 255.0).round() as u8);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_is_a_tile_with_the_mark_on_it() {
        let size = 64;
        let px = icon_rgba(size);
        assert_eq!(px.len(), (size * size * 4) as usize);
        let at = |x: u32, y: u32| &px[((y * size + x) * 4) as usize..][..4];
        // The corner is outside the rounded tile; the middle of the tile is opaque.
        assert_eq!(at(0, 0)[3], 0);
        assert_eq!(at(32, 32)[3], 255);
        // Some of it is red and some white (the two halves of the mark).
        let red = px.as_chunks::<4>().0.iter().filter(|p| p[0] > 200 && p[1] < 60 && p[3] == 255).count();
        let white = px.as_chunks::<4>().0.iter().filter(|p| p[0] > 230 && p[1] > 230 && p[3] == 255).count();
        assert!(red > 100 && white > 100, "red {red}, white {white}");
    }
}
