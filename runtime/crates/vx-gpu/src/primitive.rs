//! Console primitive types the host lacks. A rectangle list gives three
//! corners per rectangle, the second the one between the other two, and
//! the hardware adds the fourth at `v0 + v2 - v1` (the title's
//! full-screen rectangles come as top left, bottom left, bottom right); on
//! the host each rectangle becomes two triangles, with the fourth vertex
//! made from the other three on the CPU.
//!
//! shortcut: the fourth vertex is computed from vertex inputs, not from
//! vertex shader outputs as the hardware does; that is the same for vertex
//! shaders linear in their inputs (blits, 2D quads). Inputs in formats
//! [`components`] does not know keep the first vertex's value, and so do
//! components past the end of the vertex (an element that reaches into the
//! next one, which the layout allows).
//!
//! A pipeline the title makes for rectangles completes them on the GPU
//! instead, in a geometry stage (`vx_shader::emit::rect_list_gs`):
//! from the vertex shader's outputs, whichever vertex the corner is, for
//! direct, indexed and indirect draws alike. This expansion is what is
//! left for a pipeline that could not get that stage.

/// Expands `rects` rectangles of `stride`-byte vertices from `src` into six
/// vertices each in `dst`: `(v0, v1, v2)` and `(v0, v2, v3)`, so both
/// triangles turn the same way. `elements` are (byte offset, format).
pub(crate) fn expand_rects(src: &[u8], dst: &mut [u8], stride: usize, elements: &[(u32, u32)]) {
    for (rect, out) in src
        .chunks_exact(3 * stride)
        .zip(dst.chunks_exact_mut(6 * stride))
    {
        let v = |i: usize| &rect[i * stride..(i + 1) * stride];
        for (slot, i) in [0, 1, 2, 0, 2].into_iter().enumerate() {
            out[slot * stride..(slot + 1) * stride].copy_from_slice(v(i));
        }
        let fourth = &mut out[5 * stride..];
        fourth.copy_from_slice(v(0));
        for &(offset, format) in elements {
            let at = offset as usize;
            let Some((n, kind)) = components(format) else {
                continue;
            };
            // Only the components inside the vertex: the rest belong to the
            // next one.
            let inside = stride.saturating_sub(at) / kind.bytes();
            for c in 0..n.min(inside) {
                let get = |i: usize| kind.read(&v(i)[at..], c);
                let value = get(0) + get(2) - get(1);
                kind.write(&mut fourth[at..], c, value);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    F32,
    F16,
    Unorm8,
    Unorm16,
}

/// Component count and kind of the vertex formats rectangles use.
fn components(format: u32) -> Option<(usize, Kind)> {
    Some(match format {
        2 => (4, Kind::F32),
        6 => (3, Kind::F32),
        16 => (2, Kind::F32),
        41 => (1, Kind::F32),
        10 => (4, Kind::F16),
        34 => (2, Kind::F16),
        54 => (1, Kind::F16),
        11 => (4, Kind::Unorm16),
        35 => (2, Kind::Unorm16),
        28 | 29 | 87 | 91 => (4, Kind::Unorm8),
        _ => return None,
    })
}

impl Kind {
    fn bytes(self) -> usize {
        match self {
            Kind::F32 => 4,
            Kind::F16 | Kind::Unorm16 => 2,
            Kind::Unorm8 => 1,
        }
    }

    fn read(self, at: &[u8], c: usize) -> f32 {
        let b = &at[c * self.bytes()..];
        match self {
            Kind::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Kind::F16 => half_to_f32(u16::from_le_bytes([b[0], b[1]])),
            Kind::Unorm16 => f32::from(u16::from_le_bytes([b[0], b[1]])) / 65535.0,
            Kind::Unorm8 => f32::from(b[0]) / 255.0,
        }
    }

    fn write(self, at: &mut [u8], c: usize, v: f32) {
        let n = self.bytes();
        let b = &mut at[c * n..(c + 1) * n];
        match self {
            Kind::F32 => b.copy_from_slice(&v.to_le_bytes()),
            Kind::F16 => b.copy_from_slice(&f32_to_half(v).to_le_bytes()),
            Kind::Unorm16 => {
                b.copy_from_slice(&((v.clamp(0.0, 1.0) * 65535.0).round() as u16).to_le_bytes())
            }
            Kind::Unorm8 => b[0] = (v.clamp(0.0, 1.0) * 255.0).round() as u8,
        }
    }
}

fn half_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let exp = u32::from((h >> 10) & 0x1f);
    let man = u32::from(h & 0x3ff);
    let bits = match (exp, man) {
        (0, 0) => sign,
        // Subnormal: scale the mantissa.
        (0, m) => {
            let v = m as f32 * 2f32.powi(-24);
            return if sign != 0 { -v } else { v };
        }
        (31, m) => sign | 0x7f80_0000 | m << 13,
        (e, m) => sign | (e + 112) << 23 | m << 13,
    };
    f32::from_bits(bits)
}

fn f32_to_half(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let man = bits & 0x7f_ffff;
    if exp >= 31 {
        return sign | 0x7c00; // too large: infinity
    }
    if exp <= 0 {
        if exp < -10 {
            return sign; // below half the smallest subnormal: zero
        }
        // Half subnormals are `m * 2^-24`. An f32 in this range is still
        // normal (exponent field >= 1), so its significand has the implicit
        // leading 1; shift it into the half mantissa, rounding to even.
        let sig = (1u32 << 23) | man;
        let shift = (14 - exp) as u32;
        let halfway = 1u32 << (shift - 1);
        let q = sig >> shift;
        let r = sig & ((1u32 << shift) - 1);
        let m = q + u32::from(r > halfway || (r == halfway && (q & 1) != 0));
        return sign | m as u16;
    }
    // Rounded to nearest: a carry out of the mantissa is added into the
    // exponent (`2 - 2^-12` is 2.0); at most it reaches infinity, 0x7c00.
    let half = (exp as u32) << 10;
    sign | (half + ((man + 0x1000) >> 13)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_f32x2(v0: (f32, f32), v1: (f32, f32), v2: (f32, f32)) -> Vec<u8> {
        let mut b = Vec::new();
        for (x, y) in [v0, v1, v2] {
            b.extend_from_slice(&x.to_le_bytes());
            b.extend_from_slice(&y.to_le_bytes());
        }
        b
    }

    fn floats(bytes: &[u8]) -> Vec<f32> {
        bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    fn halves(bytes: &[u8]) -> Vec<f32> {
        bytes
            .chunks_exact(2)
            .map(|c| half_to_f32(u16::from_le_bytes([c[0], c[1]])))
            .collect()
    }

    #[test]
    fn components_name_each_known_format_and_reject_unknown() {
        let known = [
            (2, 4, 4),
            (6, 3, 4),
            (16, 2, 4),
            (41, 1, 4),
            (10, 4, 2),
            (34, 2, 2),
            (54, 1, 2),
            (11, 4, 2),
            (35, 2, 2),
            (28, 4, 1),
            (29, 4, 1),
            (87, 4, 1),
            (91, 4, 1),
        ];
        for (format, count, bytes) in known {
            let (n, kind) = components(format).expect("known format");
            assert_eq!((n, kind.bytes()), (count, bytes), "format {format}");
        }
        for format in [0, 1, 3, 5, 9, 42, 99, u32::MAX] {
            assert!(
                components(format).is_none(),
                "format {format} must be unknown"
            );
        }
    }

    #[test]
    fn half_bits_convert_to_and_from_f32() {
        assert_eq!(f32_to_half(0.0), 0x0000);
        assert_eq!(f32_to_half(-0.0), 0x8000);
        assert_eq!(f32_to_half(1.0), 0x3c00);
        assert_eq!(f32_to_half(-1.0), 0xbc00);
        assert_eq!(f32_to_half(0.5), 0x3800);
        assert_eq!(f32_to_half(65504.0), 0x7bff);
        assert_eq!(f32_to_half(65536.0), 0x7c00);
        assert_eq!(f32_to_half(-65536.0), 0xfc00);
        assert_eq!(f32_to_half(f32::INFINITY), 0x7c00);
        assert_eq!(f32_to_half(1e-8), 0x0000);
        // A carry out of the mantissa moves into the exponent: 2 - 2^-12 is 2.0.
        assert_eq!(f32_to_half(f32::from_bits(0x3fff_f800)), 0x4000);

        assert_eq!(half_to_f32(0x0000).to_bits(), 0x0000_0000);
        assert_eq!(half_to_f32(0x8000).to_bits(), 0x8000_0000);
        assert_eq!(half_to_f32(0x3c00), 1.0);
        assert_eq!(half_to_f32(0xbc00), -1.0);
        assert_eq!(half_to_f32(0x0400), 2f32.powi(-14));
        assert_eq!(half_to_f32(0x0001), 2f32.powi(-24));
        assert_eq!(half_to_f32(0x8001), -2f32.powi(-24));
        assert_eq!(half_to_f32(0x7bff), 65504.0);
        assert_eq!(half_to_f32(0x7c00), f32::INFINITY);
        assert_eq!(half_to_f32(0xfc00), f32::NEG_INFINITY);
        assert!(half_to_f32(0x7e00).is_nan());
        assert!(half_to_f32(0xfe01).is_nan());
        for bits in [0x0001, 0x03ff, 0x0400, 0x3c00, 0x4100, 0x7bff] {
            assert_eq!(
                f32_to_half(half_to_f32(bits)),
                bits,
                "round trip of {bits:#06x}"
            );
        }
    }

    #[test]
    fn half_rounds_subnormals_to_even() {
        // 2^-25 is halfway between 0 and 2^-24: ties to even, so zero.
        assert_eq!(f32_to_half(f32::from_bits(0x3300_0000)), 0x0000);
        // 1.25 * 2^-24 is nearer 2^-24 than 0.
        assert_eq!(f32_to_half(f32::from_bits(0x33a0_0000)), 0x0001);
        // 1.75 * 2^-24 is nearer 2 * 2^-24.
        assert_eq!(f32_to_half(f32::from_bits(0x33e0_0000)), 0x0002);
        // 1.5 * 2^-24 is halfway between odd 2^-24 and even 2^-23.
        assert_eq!(f32_to_half(f32::from_bits(0x33c0_0000)), 0x0002);
        // 1023.5 * 2^-24 is halfway between the largest subnormal and 2^-14.
        assert_eq!(f32_to_half(f32::from_bits(0x387f_e000)), 0x0400);
        // 65520 is halfway between 65504 and 65536: ties to even, infinity.
        assert_eq!(f32_to_half(65520.0), 0x7c00);
    }

    #[test]
    fn expand_rects_makes_two_triangles_and_computes_the_fourth_vertex() {
        let stride = 8;
        let elements = [(0, 16)]; // R32G32_FLOAT
        let mut src = rect_f32x2((1.0, 2.0), (0.0, 5.0), (4.0, 3.0));
        src.extend(rect_f32x2((-1.0, 0.5), (2.0, 0.5), (2.0, -3.5)));
        let mut dst = vec![0xaa; 2 * 6 * stride];
        expand_rects(&src, &mut dst, stride, &elements);
        let f = |i: usize| floats(&dst[i * stride..(i + 1) * stride]);
        // First rect: (v0, v1, v2) and (v0, v2, v3), with v3 = v0 + v2 - v1.
        assert_eq!(f(0), vec![1.0, 2.0]);
        assert_eq!(f(1), vec![0.0, 5.0]);
        assert_eq!(f(2), vec![4.0, 3.0]);
        assert_eq!(f(3), vec![1.0, 2.0]);
        assert_eq!(f(4), vec![4.0, 3.0]);
        assert_eq!(f(5), vec![5.0, 0.0]);
        // Second rect.
        assert_eq!(f(6), vec![-1.0, 0.5]);
        assert_eq!(f(7), vec![2.0, 0.5]);
        assert_eq!(f(8), vec![2.0, -3.5]);
        assert_eq!(f(9), vec![-1.0, 0.5]);
        assert_eq!(f(10), vec![2.0, -3.5]);
        assert_eq!(f(11), vec![-1.0, -3.5]);
    }

    #[test]
    fn expand_rects_handles_half_and_unorm_vertices() {
        // R16G16_FLOAT: stride 4, v3 = v0 + v2 - v1 = (2.5, 2.5).
        let half = |v: (f32, f32)| -> [u8; 4] {
            let mut b = [0u8; 4];
            b[..2].copy_from_slice(&f32_to_half(v.0).to_le_bytes());
            b[2..].copy_from_slice(&f32_to_half(v.1).to_le_bytes());
            b
        };
        let mut src = Vec::new();
        for v in [(1.0, 2.0), (0.5, 0.5), (2.0, 1.0)] {
            src.extend_from_slice(&half(v));
        }
        let mut dst = vec![0u8; 6 * 4];
        expand_rects(&src, &mut dst, 4, &[(0, 34)]);
        assert_eq!(halves(&dst[5 * 4..]), vec![2.5, 2.5]);

        // R8G8B8A8_UNORM: stride 4, the fourth component clamps to 1.0.
        let src = [204u8, 51, 0, 0, 51, 51, 0, 0, 204, 204, 0, 0];
        let mut dst = vec![0u8; 6 * 4];
        expand_rects(&src, &mut dst, 4, &[(0, 28)]);
        assert_eq!(&dst[5 * 4..], &[255, 204, 0, 0]);

        // R16G16_UNORM: stride 4, the fourth vertex clamps to 1.0.
        let mut src = Vec::new();
        for v in [[0xffffu16, 0u16], [0, 0], [0xffff, 0x8000]] {
            for c in v {
                src.extend_from_slice(&c.to_le_bytes());
            }
        }
        let mut dst = vec![0u8; 6 * 4];
        expand_rects(&src, &mut dst, 4, &[(0, 35)]);
        let fourth: Vec<u16> = dst[5 * 4..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(fourth, vec![0xffff, 0x8000]);
    }

    #[test]
    fn expand_rects_skips_unknown_and_out_of_vertex_components() {
        let stride = 8;
        let src = rect_f32x2((1.0, 2.0), (0.0, 5.0), (4.0, 3.0));

        // Unknown format: the fourth vertex keeps v0.
        let mut dst = vec![0u8; 6 * stride];
        expand_rects(&src, &mut dst, stride, &[(0, 99)]);
        assert_eq!(floats(&dst[5 * stride..]), vec![1.0, 2.0]);

        // An element that starts past the vertex writes nothing.
        let mut dst = vec![0u8; 6 * stride];
        expand_rects(&src, &mut dst, stride, &[(stride as u32, 41)]);
        assert_eq!(floats(&dst[5 * stride..]), vec![1.0, 2.0]);

        // R32G32B32A32_FLOAT at offset 4 reaches past the 8-byte vertex: only
        // its first component (2 + 3 - 5 = 0) is written; the rest keeps v0.
        let mut dst = vec![0u8; 6 * stride];
        expand_rects(&src, &mut dst, stride, &[(4, 2)]);
        assert_eq!(floats(&dst[5 * stride..]), vec![1.0, 0.0]);
    }

    #[test]
    fn expand_rects_ignores_partial_rects_and_leaves_the_tail_alone() {
        let stride = 8;
        let elements = [(0, 16)];
        let mut src = rect_f32x2((1.0, 2.0), (0.0, 5.0), (4.0, 3.0));
        src.extend_from_slice(&[0x11; 8]); // a fourth vertex that starts no rect
        let mut dst = vec![0xaa; 7 * stride]; // room for one rect and then some
        expand_rects(&src, &mut dst, stride, &elements);
        assert_eq!(floats(&dst[5 * stride..6 * stride]), vec![5.0, 0.0]);
        assert!(dst[6 * stride..].iter().all(|&b| b == 0xaa));

        // A source shorter than one rectangle writes nothing.
        let mut dst = vec![0xaa; 6 * stride];
        expand_rects(&src[..2 * stride], &mut dst, stride, &elements);
        assert!(dst.iter().all(|&b| b == 0xaa));
    }
}
