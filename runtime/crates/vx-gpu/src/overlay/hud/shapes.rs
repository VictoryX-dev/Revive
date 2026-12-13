//! The HUD's shapes on a premultiplied RGBA picture (`super::super::painted::canvas`'s): rounded
//! rectangles (the ground, bars and meters), lines (the graph) and dashes, each pixel covered by
//! how much of it the shape takes, so that edges stay smooth at any scale.

/// A premultiplied RGBA picture's pixels, `w` x `h`; the shapes are placed `o` in from its top
/// left (the room the panel's shadow takes around it).
pub(super) struct Surface<'a> {
    pub px: &'a mut [u8],
    pub w: u32,
    pub h: u32,
    pub o: (f32, f32),
    /// The emblem and banner get a dark halo (as `Canvas::text`'s, where there is no ground).
    pub halo: bool,
}

/// A rectangle in pixels, its corners `radius` round.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub radius: f32,
}

impl Rect {
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) -> Rect {
        Rect {
            x0,
            y0,
            x1,
            y1,
            radius,
        }
    }

    /// How much of the pixel whose middle is (`x`, `y`) is inside, 0 to 1: by the distance to
    /// the edge (signed, negative inside) of a rounded box.
    pub fn cover(&self, x: f32, y: f32) -> f32 {
        (0.5 - self.distance(x, y)).clamp(0.0, 1.0)
    }

    /// The distance from (`x`, `y`) to the edge, negative inside (an empty box is far away).
    pub fn distance(&self, x: f32, y: f32) -> f32 {
        let (hw, hh) = ((self.x1 - self.x0) / 2.0, (self.y1 - self.y0) / 2.0);
        if hw <= 0.0 || hh <= 0.0 {
            return f32::MAX;
        }
        let r = self.radius.clamp(0.0, hw.min(hh));
        let (cx, cy) = (self.x0 + hw, self.y0 + hh);
        let (qx, qy) = ((x - cx).abs() - (hw - r), (y - cy).abs() - (hh - r));
        let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
        outside + qx.max(qy).min(0.0) - r
    }

    /// Moved `by`.
    fn moved(self, (dx, dy): (f32, f32)) -> Rect {
        Rect::new(self.x0 + dx, self.y0 + dy, self.x1 + dx, self.y1 + dy, self.radius)
    }
}

impl Surface<'_> {
    /// `rgb` at `alpha` over the pixel (`x`, `y`).
    pub fn put(&mut self, x: u32, y: u32, rgb: [u8; 3], alpha: f32) {
        if x >= self.w || y >= self.h || alpha <= 0.0 {
            return;
        }
        let a = alpha.min(1.0);
        let i = ((y * self.w + x) * 4) as usize;
        let keep = 1.0 - a;
        let p = &mut self.px[i..i + 4];
        for n in 0..3 {
            p[n] = (f32::from(rgb[n]) * a + f32::from(p[n]) * keep).round() as u8;
        }
        p[3] = (255.0 * a + f32::from(p[3]) * keep).round() as u8;
    }

    /// The pixels a box may touch, kept on the picture.
    fn span(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> (u32, u32, u32, u32) {
        let clamp = |v: f32, most: u32| (v.max(0.0) as u32).min(most);
        (
            clamp(x0.floor(), self.w),
            clamp(y0.floor(), self.h),
            clamp(x1.ceil(), self.w),
            clamp(y1.ceil(), self.h),
        )
    }

    /// `rect` filled: its colour from `top` at its top to `bottom` at its bottom, at `alpha`,
    /// only where `clip` covers too (the ground's shape, for a bar along its edge).
    pub fn fill(
        &mut self,
        rect: Rect,
        top: [u8; 3],
        bottom: [u8; 3],
        alpha: f32,
        clip: Option<Rect>,
    ) {
        let (rect, clip) = (rect.moved(self.o), clip.map(|c| c.moved(self.o)));
        let (x0, y0, x1, y1) = self.span(rect.x0, rect.y0, rect.x1, rect.y1);
        let tall = (rect.y1 - rect.y0).max(1.0);
        for y in y0..y1 {
            let fy = y as f32 + 0.5;
            let t = ((fy - rect.y0) / tall).clamp(0.0, 1.0);
            let rgb: [u8; 3] = std::array::from_fn(|n| {
                (f32::from(top[n]) + (f32::from(bottom[n]) - f32::from(top[n])) * t).round() as u8
            });
            for x in x0..x1 {
                let fx = x as f32 + 0.5;
                let mut c = rect.cover(fx, fy);
                if let Some(clip) = clip {
                    c *= clip.cover(fx, fy);
                }
                if c > 0.0 {
                    self.put(x, y, rgb, alpha * c);
                }
            }
        }
    }

    /// A line `width` pixels wide around `rect`'s edge, inside it.
    pub fn outline(&mut self, rect: Rect, width: f32, rgb: [u8; 3], alpha: f32) {
        let rect = rect.moved(self.o);
        let inner = Rect::new(
            rect.x0 + width,
            rect.y0 + width,
            rect.x1 - width,
            rect.y1 - width,
            (rect.radius - width).max(0.0),
        );
        let (x0, y0, x1, y1) = self.span(rect.x0, rect.y0, rect.x1, rect.y1);
        for y in y0..y1 {
            for x in x0..x1 {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let c = rect.cover(fx, fy) - inner.cover(fx, fy);
                if c > 0.0 {
                    self.put(x, y, rgb, alpha * c);
                }
            }
        }
    }

    /// A straight line from `a` to `b`, `width` across with round ends, its edges smoothed.
    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), width: f32, rgb: [u8; 3], alpha: f32) {
        let (a, b) = ((a.0 + self.o.0, a.1 + self.o.1), (b.0 + self.o.0, b.1 + self.o.1));
        let r = width / 2.0;
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let (x0, y0, x1, y1) =
            self.span(a.0.min(b.0) - r - 1.0, a.1.min(b.1) - r - 1.0, a.0.max(b.0) + r + 1.0, a.1.max(b.1) + r + 1.0);
        for y in y0..y1 {
            let fy = y as f32 + 0.5;
            for x in x0..x1 {
                let fx = x as f32 + 0.5;
                let t = (((fx - a.0) * dx + (fy - a.1) * dy) / len2).clamp(0.0, 1.0);
                let d = ((fx - a.0 - t * dx).powi(2) + (fy - a.1 - t * dy).powi(2)).sqrt();
                let c = (r + 0.5 - d).clamp(0.0, 1.0);
                if c > 0.0 {
                    self.put(x, y, rgb, alpha * c);
                }
            }
        }
    }

    /// The area between a line through `pts` (left to right) and the level `base` under it,
    /// `rgb` fading from `top` opacity at the line to `bottom` at the base.
    pub fn under(&mut self, pts: &[(f32, f32)], base: f32, rgb: [u8; 3], top: f32, bottom: f32) {
        let (Some(first), Some(last)) = (pts.first(), pts.last()) else {
            return;
        };
        let base = base + self.o.1;
        let (x0, _, x1, _) = self.span(first.0 + self.o.0, 0.0, last.0 + self.o.0, 0.0);
        let mut seg = 0;
        for x in x0..x1 {
            let fx = x as f32 + 0.5 - self.o.0;
            while seg + 2 < pts.len() && pts[seg + 1].0 < fx {
                seg += 1;
            }
            let (a, b) = (pts[seg], pts[(seg + 1).min(pts.len() - 1)]);
            let t = if b.0 > a.0 { ((fx - a.0) / (b.0 - a.0)).clamp(0.0, 1.0) } else { 0.0 };
            let line = a.1 + (b.1 - a.1) * t + self.o.1;
            let tall = (base - line).max(1.0);
            let (ya, yb) = (line.floor().max(0.0) as u32, (base.ceil().max(0.0) as u32).min(self.h));
            for y in ya..yb {
                let fy = y as f32 + 0.5;
                let inside = (fy + 0.5 - line).clamp(0.0, 1.0).min((base - fy + 0.5).clamp(0.0, 1.0));
                if inside > 0.0 {
                    let a = top + (bottom - top) * ((fy - line) / tall).clamp(0.0, 1.0);
                    self.put(x, y, rgb, a * inside);
                }
            }
        }
    }

    /// A level dashed line at `y` from `x0` to `x1`: dashes `on` long, `off` apart.
    #[allow(clippy::too_many_arguments)]
    pub fn dashes(
        &mut self,
        x0: f32,
        x1: f32,
        y: f32,
        thick: f32,
        (on, off): (f32, f32),
        rgb: [u8; 3],
        alpha: f32,
    ) {
        let mut x = x0;
        while x < x1 {
            let end = (x + on).min(x1);
            self.fill(
                Rect::new(x, y - thick / 2.0, end, y + thick / 2.0, 0.0),
                rgb,
                rgb,
                alpha,
                None,
            );
            x = end + off;
        }
    }

    /// A convex polygon filled, its edges smoothed: the distance to it is the largest of the
    /// distances to its edges' lines (as the settings menu draws its shapes).
    pub fn polygon(&mut self, pts: &[(f32, f32)], rgb: [u8; 3], alpha: f32) {
        if pts.len() < 3 {
            return;
        }
        let pts: Vec<(f32, f32)> = pts.iter().map(|&(x, y)| (x + self.o.0, y + self.o.1)).collect();
        let pts = &pts[..];
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for &(x, y) in pts {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        let area: f32 = (0..pts.len())
            .map(|i| {
                let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
                a.0 * b.1 - b.0 * a.1
            })
            .sum();
        let turn = if area >= 0.0 { 1.0 } else { -1.0 };
        let edges: Vec<(f32, f32, f32, f32)> = (0..pts.len())
            .map(|i| {
                let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let len = (dx * dx + dy * dy).sqrt().max(1e-6);
                (a.0, a.1, dx / len, dy / len)
            })
            .collect();
        let (sx0, sy0, sx1, sy1) = self.span(x0 - 1.0, y0 - 1.0, x1 + 1.0, y1 + 1.0);
        for y in sy0..sy1 {
            for x in sx0..sx1 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let d = edges
                    .iter()
                    .map(|&(ax, ay, ux, uy)| turn * ((px - ax) * uy - (py - ay) * ux))
                    .fold(f32::MIN, f32::max);
                let c = (0.5 - d).clamp(0.0, 1.0);
                if c > 0.0 {
                    self.put(x, y, rgb, alpha * c);
                }
            }
        }
    }

    /// Project ReVIve's emblem (`super::super::brand`) with its left edge at `x`, its middle at
    /// `y`, `h` high, in its own red and white; where there is no ground, over the dark halo the
    /// texts have then (so that its white reads over a bright picture). Its width.
    pub fn logo(&mut self, x: f32, y: f32, h: f32) -> f32 {
        self.mark(false, x, y, h)
    }

    /// The brand's banner (emblem and wordmark, `super::super::brand::paint_banner`) as
    /// [`Surface::logo`] draws the emblem. Its width.
    pub fn banner(&mut self, x: f32, y: f32, h: f32) -> f32 {
        self.mark(true, x, y, h)
    }

    fn mark(&mut self, banner: bool, x: f32, y: f32, h: f32) -> f32 {
        let mut drawn = Vec::new();
        let (x, y) = (x + self.o.0, y + self.o.1);
        let keep = |px: i32, py: i32, rgb: [u8; 3], alpha: f32| drawn.push((px, py, rgb, alpha));
        let width = if banner {
            super::super::brand::paint_banner(x, y, h, keep)
        } else {
            super::super::brand::paint_logo(x, y, h, keep)
        };
        // (As `Canvas::text`'s halo: below and to the right, lighter on the other sides.)
        let off = (h / 14.0).round().max(1.0) as i32;
        let halo = [
            (off, off, 0.80),
            (off, 0, 0.55),
            (0, off, 0.55),
            (-off, 0, 0.30),
            (0, -off, 0.30),
        ];
        let halo_on = self.halo;
        for (dx, dy, dark) in halo.into_iter().filter(|_| halo_on) {
            for &(px, py, _, alpha) in &drawn {
                let (px, py) = (px + dx, py + dy);
                if px >= 0 && py >= 0 {
                    self.put(px as u32, py as u32, [0, 0, 0], dark * alpha);
                }
            }
        }
        for (px, py, rgb, alpha) in drawn {
            if px >= 0 && py >= 0 {
                self.put(px as u32, py as u32, rgb, alpha);
            }
        }
        width
    }

    /// Premultiplied pixels as straight-alpha ones (what the overlay blends).
    pub fn straight(&self) -> Vec<[u8; 4]> {
        self.px
            .chunks_exact(4)
            .map(|p| {
                let a = p[3];
                if a == 0 {
                    [0, 0, 0, 0]
                } else {
                    let un = |c: u8| {
                        ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8
                    };
                    [un(p[0]), un(p[1]), un(p[2]), a]
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rounded_box_covers_its_inside_and_not_its_cut_corners() {
        let r = Rect::new(0.0, 0.0, 40.0, 20.0, 8.0);
        assert_eq!(r.cover(20.5, 10.5), 1.0);
        // The corner pixel itself is outside the round.
        assert_eq!(r.cover(0.5, 0.5), 0.0);
        // Along an edge, half in.
        assert!((r.cover(20.0, 0.0) - 0.5).abs() < 1e-4);
        // Square corners are covered.
        assert_eq!(Rect::new(0.0, 0.0, 40.0, 20.0, 0.0).cover(0.5, 0.5), 1.0);
        assert_eq!(Rect::new(0.0, 0.0, 0.0, 20.0, 0.0).cover(0.0, 5.0), 0.0);
    }

    #[test]
    fn fills_blend_premultiplied_and_straighten_back() {
        let mut px = vec![0u8; 4 * 4 * 4];
        let mut s = Surface {
            px: &mut px,
            w: 4,
            h: 4,
            o: (0.0, 0.0),
            halo: false,
        };
        s.fill(
            Rect::new(0.0, 0.0, 4.0, 4.0, 0.0),
            [200, 100, 50],
            [200, 100, 50],
            0.5,
            None,
        );
        let out = s.straight();
        assert!(out.iter().all(|p| p[3] == 128
            && (p[0] as i32 - 200).abs() <= 1
            && (p[1] as i32 - 100).abs() <= 1));
        // A triangle covers its inside and leaves what is outside it alone.
        let mut px = vec![0u8; 8 * 8 * 4];
        let mut s = Surface {
            px: &mut px,
            w: 8,
            h: 8,
            o: (0.0, 0.0),
            halo: false,
        };
        s.polygon(&[(0.0, 8.0), (8.0, 8.0), (8.0, 0.0)], [255, 255, 255], 1.0);
        assert_eq!(s.px[(7 * 8 + 7) * 4 + 3], 255);
        assert_eq!(s.px[3], 0);
    }
}
