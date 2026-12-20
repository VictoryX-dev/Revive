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

    fn f32_bytes(values: &[f32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn f32s(bytes: &[u8]) -> Vec<f32> {
        bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect()
    }

    #[test]
    fn expand_rects_writes_two_triangles_and_computes_the_fourth_vertex() {
        // Two rectangles, 3 F32 positions per vertex.
        let mut src = Vec::new();
        src.extend(f32_bytes(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 10.0, 20.0, 30.0]));
        src.extend(f32_bytes(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]));
        let mut dst = vec![0xAAu8; 12 * 12 + 4];
        expand_rects(&src, &mut dst, 12, &[(0, 6)]);
        let out: Vec<f32> = f32s(&dst[..12 * 12]);
        assert_eq!(
            out,
            vec![
                1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 10.0, 20.0, 30.0, 1.0, 2.0, 3.0, 10.0, 20.0, 30.0,
                7.0, 17.0, 27.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0,
                1.0, 0.0, -1.0, 1.0, 0.0,
            ]
        );
        assert_eq!(&dst[12 * 12..], &[0xAA; 4]);
    }

    #[test]
    fn expand_rects_leaves_extra_vertices_and_unknown_components() {
        let stride = 24;
        let mut src = vec![0u8; 3 * stride];
        // F32 x at offset 8, plus an unknown format at 0 and a leading field.
        for (i, v) in src.chunks_exact_mut(stride).enumerate() {
            v[..4].copy_from_slice(&(100 + i as u32).to_le_bytes());
            v[8..12].copy_from_slice(&(i as f32 + 1.0).to_le_bytes());
        }
        let mut dst = vec![0xEEu8; 6 * stride + 8];
        expand_rects(&src, &mut dst, stride, &[(0, 999), (8, 41)]);
        let first = &dst[..stride];
        let fourth = &dst[5 * stride..6 * stride];
        // The unknown format at offset 0 keeps the first vertex's bytes.
        assert_eq!(&fourth[..4], &first[..4]);
        // 1 + 3 - 2 = 2.
        assert_eq!(f32::from_le_bytes(fourth[8..12].try_into().unwrap()), 2.0);
        assert_eq!(&fourth[12..], &first[12..]);
        assert_eq!(&dst[6 * stride..], &[0xEE; 8]);
    }

    #[test]
    fn expand_rects_reads_and_clamps_half_and_unorm_kinds() {
        // F16 x2 at offset 0.
        let mut src = vec![0u8; 3 * 8];
        for (i, v) in src.chunks_exact_mut(8).enumerate() {
            let h = [0x3C00u16, 0x3800, 0x4000][i]; // 1.0, 0.5, 2.0
            v[..2].copy_from_slice(&h.to_le_bytes());
        }
        let mut dst = vec![0u8; 6 * 8];
        expand_rects(&src, &mut dst, 8, &[(0, 34)]);
        let fourth = &dst[5 * 8..];
        assert_eq!(fourth[..2], 0x4100u16.to_le_bytes()); // 2.5
        assert_eq!(&fourth[2..], &dst[..8][2..]);

        // Unorm8 x4 at offset 0: 0 + 255 - 64 = 191.
        let mut src = vec![0u8; 3 * 4];
        src[..4].copy_from_slice(&[0, 0, 0, 0]);
        src[4..8].copy_from_slice(&[64, 0, 0, 0]);
        src[8..12].copy_from_slice(&[255, 255, 255, 255]);
        let mut dst = vec![0u8; 6 * 4];
        expand_rects(&src, &mut dst, 4, &[(0, 28)]);
        assert_eq!(&dst[20..24], &[191, 255, 255, 255]);

        // Unorm16 x2 at offset 0: 0 + 0xFFFF - 0 -> 1.0 (clamped from 1.0), and overflow clamps.
        let mut src = vec![0u8; 3 * 4];
        src[0..2].copy_from_slice(&0x8000u16.to_le_bytes());
        src[2..4].copy_from_slice(&0x8000u16.to_le_bytes());
        src[4..6].copy_from_slice(&0x0000u16.to_le_bytes());
        src[6..8].copy_from_slice(&0x0000u16.to_le_bytes());
        src[8..10].copy_from_slice(&0xFFFFu16.to_le_bytes());
        src[10..12].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let mut dst = vec![0u8; 6 * 4];
        expand_rects(&src, &mut dst, 4, &[(0, 35)]);
        let got: Vec<u16> = dst[20..24]
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect();
        assert_eq!(got, vec![0xFFFF, 0xFFFF]);
    }

    #[test]
    fn expand_rects_stops_components_at_the_vertex_end() {
        // One F32 component of a 4-component format fits before stride 12.
        let mut src = Vec::new();
        src.extend(f32_bytes(&[0.0, 0.0, 9.0]));
        src.extend(f32_bytes(&[0.0, 0.0, 8.0]));
        src.extend(f32_bytes(&[0.0, 0.0, 20.0]));
        let mut dst = vec![0u8; 6 * 12];
        expand_rects(&src, &mut dst, 12, &[(8, 2)]);
        let fourth = &dst[5 * 12..];
        assert_eq!(f32s(&fourth[8..12]), vec![21.0]);
        assert_eq!(&fourth[..8], &dst[..8]);

        // An element at or past stride writes nothing.
        let mut dst = vec![0u8; 6 * 12];
        expand_rects(&src, &mut dst, 12, &[(12, 2), (16, 6)]);
        assert_eq!(&dst[5 * 12..], &dst[..12]);

        // Short input or output leaves room for whole rectangles only.
        let mut dst = vec![0x77u8; 6 * 12];
        expand_rects(&src[..13], &mut dst, 12, &[(0, 6)]);
        assert_eq!(dst, vec![0x77u8; 72]);
        let mut dst = vec![0x77u8; 5 * 12];
        expand_rects(&src, &mut dst, 12, &[(0, 6)]);
        assert_eq!(dst, vec![0x77u8; 60]);
        let mut dst = vec![0x77u8; 6 * 12];
        expand_rects(&src, &mut dst, 12, &[]);
        assert_eq!(&dst[5 * 12..], &dst[..12]);
    }

    #[test]
    fn component_table_and_kind_widths() {
        let table = [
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
        for (format, count, bytes) in table {
            let (n, kind) = components(format).expect("known format");
            assert_eq!((n, kind.bytes()), (count, bytes), "format {format}");
        }
        for format in [
            0, 1, 3, 4, 5, 7, 8, 9, 12, 13, 14, 15, 17, 40, 42, 55, 86, 92, 255,
        ] {
            assert!(components(format).is_none(), "format {format}");
        }
        let f = f32_bytes(&[1.5, -2.0]);
        assert_eq!(Kind::F32.read(&f, 0), 1.5);
        assert_eq!(Kind::F32.read(&f, 1), -2.0);
        let mut out = [0u8; 8];
        Kind::F32.write(&mut out, 1, 0.25);
        assert_eq!(f32::from_le_bytes(out[4..8].try_into().unwrap()), 0.25);
        assert_eq!(Kind::Unorm8.read(&[0, 51, 255], 1), 51.0 / 255.0);
        assert_eq!(Kind::Unorm16.read(&[255, 255], 0), 1.0);
    }

    #[test]
    fn half_conversions_cover_normals_subnormals_and_rounding() {
        assert_eq!(half_to_f32(0x0000).to_bits(), 0.0f32.to_bits());
        assert_eq!(half_to_f32(0x8000).to_bits(), (-0.0f32).to_bits());
        assert_eq!(half_to_f32(0x3C00), 1.0);
        assert_eq!(half_to_f32(0xB800), -0.5);
        assert_eq!(half_to_f32(0x0400), 2f32.powi(-14));
        assert_eq!(half_to_f32(0x7BFF), 65504.0);
        assert_eq!(half_to_f32(0x0001), 2f32.powi(-24));
        assert_eq!(half_to_f32(0x83FF), -1023.0 * 2f32.powi(-24));
        assert_eq!(half_to_f32(0x7C00), f32::INFINITY);
        assert_eq!(half_to_f32(0xFC00), f32::NEG_INFINITY);
        let nan = half_to_f32(0x7E00);
        assert!(nan.is_nan());
        assert_eq!(nan.to_bits(), 0x7FC0_0000);

        assert_eq!(f32_to_half(0.0), 0x0000);
        assert_eq!(f32_to_half(-0.0), 0x8000);
        assert_eq!(f32_to_half(1.0), 0x3C00);
        assert_eq!(f32_to_half(-0.5), 0xB800);
        assert_eq!(f32_to_half(65504.0), 0x7BFF);
        assert_eq!(f32_to_half(65520.0), 0x7C00);
        assert_eq!(f32_to_half(f32::INFINITY), 0x7C00);
        assert_eq!(f32_to_half(f32::NEG_INFINITY), 0xFC00);
        assert_eq!(f32_to_half(2f32.powi(-14)), 0x0400);
        // Normal halfway values round up (man + 0x1000); subnormals round to even.
        assert_eq!(f32_to_half(f32::from_bits(0x3F80_1000)), 0x3C01);
        assert_eq!(f32_to_half(f32::from_bits(0x3F80_3000)), 0x3C02);
        // Subnormals round to even too; below half the smallest subnormal is zero.
        assert_eq!(f32_to_half(2f32.powi(-24)), 0x0001);
        assert_eq!(f32_to_half(1.5 * 2f32.powi(-24)), 0x0002);
        assert_eq!(f32_to_half(2.5 * 2f32.powi(-24)), 0x0002);
        assert_eq!(f32_to_half(1023.0 * 2f32.powi(-24)), 0x03FF);
        assert_eq!(f32_to_half(2f32.powi(-25)), 0x0000);
        assert_eq!(f32_to_half(-2f32.powi(-25)), 0x8000);
        assert_eq!(f32_to_half(-1.5 * 2f32.powi(-24)), 0x8002);
    }
}
