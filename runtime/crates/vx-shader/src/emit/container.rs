//! The PC container around emitted DXIL: feature flags (`SFI0`), the
//! signatures (`ISG1`, `OSG1`), pipeline state validation (`PSV0`) and the
//! program (`DXIL`), laid out as validator version 1.6 lays them out, plus
//! the container hash that D3D12 checks.

/// One signature element: one row (D3D12 links stages by semantic).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SigElement {
    pub name: String,
    pub index: u32,
    /// DXIL semantic kind (0 arbitrary, 1 vertex id, 3 position, 16 target...).
    pub kind: u8,
    /// DXIL component type (4 i32, 5 u32, 9 f32, 1 i1).
    pub comp: u8,
    /// DXIL interpolation mode (0 for none).
    pub interp: u8,
    /// Start row, if the element has a register.
    pub row: Option<u32>,
    pub col: u8,
    pub cols: u8,
    /// Components read (inputs) or written (outputs), relative to `col`.
    pub usage: u8,
    /// 16-bit on the console (declared 32-bit here).
    pub half: bool,
}

impl SigElement {
    fn system_value(&self) -> u32 {
        match self.kind {
            1 => 6,  // vertex id
            2 => 8,  // instance id
            3 => 1,  // position
            4 => 4,  // render target array index
            5 => 5,  // viewport array index
            6 => 2,  // clip distance
            7 => 3,  // cull distance
            10 => 7, // primitive id
            12 => 10,
            13 => 9, // front face
            14 => 66,
            15 => 70,
            16 => 64, // target
            17 => 65, // depth
            18 => 68,
            19 => 67,
            20 => 69,
            28 => 23, // barycentrics
            30 => 25, // cull primitive
            _ => 0,
        }
    }

    fn sig_comp(&self) -> u32 {
        match self.comp {
            1 | 5 => 1, // bool and u32
            4 => 2,
            9 => 3,
            _ => 0,
        }
    }

    fn mask(&self) -> u8 {
        ((1u8 << self.cols) - 1) << self.col
    }
}

/// `ISG1`/`OSG1`: 32-byte rows, then the names.
pub(crate) fn signature(elements: &[SigElement], input: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend((elements.len() as u32).to_le_bytes());
    out.extend(8u32.to_le_bytes());
    // Validator 1.6 writes one name per element in element order, repeats
    // included, except that system values share theirs (it keys names by
    // the semantic's string, which is one static string per system value);
    // the rows sorted by register (unallocated last).
    let mut offsets: Vec<u32> = Vec::new();
    let mut next = 8 + 32 * elements.len() as u32;
    let mut names = Vec::new();
    for (i, e) in elements.iter().enumerate() {
        let shared = (e.kind != 0)
            .then(|| (0..i).find(|&j| elements[j].kind == e.kind))
            .flatten();
        match shared {
            Some(j) => offsets.push(offsets[j]),
            None => {
                offsets.push(next);
                next += e.name.len() as u32 + 1;
                names.push(&e.name);
            }
        }
    }
    let mut order: Vec<usize> = (0..elements.len()).collect();
    order.sort_by_key(|&i| (elements[i].row.unwrap_or(u32::MAX), elements[i].col));
    for i in order {
        let (e, offset) = (&elements[i], offsets[i]);
        let used = e.usage << e.col;
        let rw = if input { used } else { !used & 0xf };
        for v in [
            0,
            offset,
            e.index,
            e.system_value(),
            e.sig_comp(),
            e.row.unwrap_or(u32::MAX),
        ] {
            out.extend(v.to_le_bytes());
        }
        out.extend([e.mask(), rw, 0, 0]);
        out.extend(0u32.to_le_bytes());
    }
    for name in names {
        out.extend(name.as_bytes());
        out.push(0);
    }
    out
}

/// The most a mesh shader's outputs may take, in bytes (D3D12).
#[allow(dead_code)]
pub(crate) const MESH_OUTPUT_LIMIT: u64 = 32 * 1024;

/// A mesh shader's output size as the DXIL validator measures it against
/// [`MESH_OUTPUT_LIMIT`]: 4 bytes per component of every vertex element
/// and primitive element, times the maxima rounded up to multiples of 32.
#[allow(dead_code)]
pub(crate) fn mesh_output_bytes(
    vertex: &[SigElement],
    primitive: &[SigElement],
    max_vertices: u32,
    max_primitives: u32,
) -> u64 {
    let scalars = |els: &[SigElement]| els.iter().map(|e| u64::from(e.cols)).sum::<u64>();
    let align = |n: u32| u64::from(n).next_multiple_of(32);
    4 * (scalars(vertex) * align(max_vertices) + scalars(primitive) * align(max_primitives))
}

/// A resource bound by register, as `PSV0` lists it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Binding {
    /// PSV resource type: 1 sampler, 2 CBV, 4 raw SRV, 7 raw UAV.
    pub kind: u32,
    pub space: u32,
    pub register: u32,
    /// DXIL resource kind (13 cbuffer, 14 sampler).
    pub dxil_kind: u32,
}

pub(crate) struct Psv<'a> {
    /// PSV shader kind: 0 pixel, 1 vertex, 2 geometry, 5 compute.
    pub stage: u8,
    /// Vertex: writes `SV_Position`. Pixel: writes depth.
    pub flag: bool,
    pub inputs: &'a [SigElement],
    pub outputs: &'a [SigElement],
    /// Mesh: per-primitive outputs.
    pub prims: &'a [SigElement],
    /// Mesh: its state and the group-shared bytes it declares.
    pub mesh: Option<(super::shader::Mesh, u32)>,
    /// Geometry (triangles in, triangle strips out on stream 0): its
    /// maximum vertex count. `flag`: writes `SV_Position`.
    pub geometry: Option<u32>,
    pub bindings: &'a [Binding],
    /// Compute: thread-group size and required wave size.
    pub threads: [u32; 3],
    pub wave_size: Option<u32>,
    /// Optional exact input-to-output scalar dependency bitmasks (`deps[in_scalar]`
    /// has bit `out_scalar` set iff `out_scalar` depends on `in_scalar`). When
    /// `None`, falls back to the conservative all-ones dependency matrix.
    pub deps: Option<&'a [u128]>,
}

/// `PSV0` with runtime info version 2 (validator 1.6).
pub(crate) fn psv(p: &Psv) -> Vec<u8> {
    let vectors = |els: &[SigElement]| {
        els.iter()
            .filter_map(|e| e.row)
            .map(|r| r + 1)
            .max()
            .unwrap_or(0)
    };
    let (in_vectors, out_vectors) = (vectors(p.inputs), vectors(p.outputs));
    let mut out = Vec::new();
    let u32s = |out: &mut Vec<u8>, vs: &[u32]| {
        for v in vs {
            out.extend(v.to_le_bytes());
        }
    };
    u32s(&mut out, &[48]);
    let mut info = [0u8; 48];
    info[0] = u8::from(p.flag);
    if p.stage == 0 {
        // PSInfo.SampleFrequency: an input interpolated per sample, or the
        // sample index.
        info[1] = u8::from(
            p.inputs
                .iter()
                .any(|e| matches!(e.interp, 6 | 7) || e.kind == 12),
        );
    }
    let (min, max) = p.wave_size.map_or((0, u32::MAX), |n| (n, n));
    info[16..20].copy_from_slice(&min.to_le_bytes());
    info[20..24].copy_from_slice(&max.to_le_bytes());
    info[24] = p.stage;
    for (k, n) in p.threads.into_iter().enumerate() {
        info[36 + 4 * k..40 + 4 * k].copy_from_slice(&n.to_le_bytes());
    }
    info[28] = p.inputs.len() as u8;
    info[29] = p.outputs.len() as u8;
    info[31] = in_vectors as u8;
    info[32] = out_vectors as u8;
    if let Some((mesh, shared)) = p.mesh {
        info[0..4].copy_from_slice(&shared.to_le_bytes());
        info[12..14].copy_from_slice(&(mesh.max_vertices as u16).to_le_bytes());
        info[14..16].copy_from_slice(&(mesh.max_primitives as u16).to_le_bytes());
        info[26] = vectors(p.prims) as u8;
        info[27] = mesh.topology;
        info[30] = p.prims.len() as u8;
    }
    if let Some(max_vertices) = p.geometry {
        // Input primitive (3: triangles), output topology (5: triangle
        // strips), stream mask, position written; the vertex maximum.
        info[0..4].copy_from_slice(&3u32.to_le_bytes());
        info[4..8].copy_from_slice(&5u32.to_le_bytes());
        info[8..12].copy_from_slice(&1u32.to_le_bytes());
        info[12] = u8::from(p.flag);
        info[26..28].copy_from_slice(&(max_vertices as u16).to_le_bytes());
    }
    out.extend(info);
    u32s(&mut out, &[p.bindings.len() as u32]);
    if !p.bindings.is_empty() {
        u32s(&mut out, &[24]);
        for b in p.bindings {
            u32s(
                &mut out,
                &[b.kind, b.space, b.register, b.register, b.dxil_kind, 0],
            );
        }
    }
    // Names of arbitrary semantics (system values use ""), then indices.
    let mut strings = vec![0u8];
    let mut indices: Vec<u32> = Vec::new();
    let mut elements = Vec::new();
    for e in p.inputs.iter().chain(p.outputs).chain(p.prims) {
        let name = if e.kind == 0 {
            let needle: Vec<u8> = e.name.bytes().chain([0]).collect();
            match find(&strings, &needle) {
                Some(at) => at,
                None => {
                    strings.extend(&needle);
                    strings.len() - needle.len()
                }
            }
        } else {
            0
        };
        let index = match indices.iter().position(|&i| i == e.index) {
            Some(at) => at,
            None => {
                indices.push(e.index);
                indices.len() - 1
            }
        };
        let (start, alloc) = match e.row {
            Some(r) => (r as u8, 0x40 | (e.col << 4)),
            None => (0, 0),
        };
        elements.push((name as u32, index as u32, start, e.cols | alloc, e));
    }
    strings.resize(strings.len().next_multiple_of(4), 0);
    u32s(&mut out, &[strings.len() as u32]);
    out.extend(&strings);
    u32s(&mut out, &[indices.len() as u32]);
    u32s(&mut out, &indices);
    if !elements.is_empty() {
        u32s(&mut out, &[16]);
        for (name, index, start, cols, e) in elements {
            u32s(&mut out, &[name, index]);
            out.extend([1, start, cols, e.kind, e.sig_comp() as u8, e.interp, 0, 0]);
        }
    }
    // Input-to-output dependencies, as the view-id state declares them:
    // exact dependency bitmatrix when supplied, else every output scalar on
    // every input scalar.
    if in_vectors > 0 && out_vectors > 0 {
        let scalars = |els: &[SigElement]| {
            els.iter()
                .filter_map(|e| e.row.map(|r| r * 4 + u32::from(e.col + e.cols)))
                .max()
                .unwrap_or(0)
        };
        let (ni, no) = (scalars(p.inputs), scalars(p.outputs));
        let per = (out_vectors * 4).div_ceil(32);
        for i in 0..in_vectors * 4 {
            for k in 0..per {
                let mask = match p.deps {
                    Some(deps) if (i as usize) < deps.len() => {
                        ((deps[i as usize] >> (32 * k)) & u128::from(u32::MAX)) as u32
                    }
                    Some(_) => 0,
                    None => {
                        let bits = if i < ni {
                            no.saturating_sub(32 * k).min(32)
                        } else {
                            0
                        };
                        if bits == 32 {
                            u32::MAX
                        } else {
                            (1u32 << bits) - 1
                        }
                    }
                };
                u32s(&mut out, &[mask]);
            }
        }
    }
    out
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The container: parts in order, hashed.
pub(crate) fn build(parts: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let table = 0x20 + 4 * parts.len();
    let total = table + parts.iter().map(|(_, d)| 8 + d.len()).sum::<usize>();
    let mut out = Vec::with_capacity(total);
    out.extend(b"DXBC");
    out.extend([0; 16]);
    out.extend(1u16.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend((total as u32).to_le_bytes());
    out.extend((parts.len() as u32).to_le_bytes());
    let mut offset = table;
    for (_, d) in parts {
        out.extend((offset as u32).to_le_bytes());
        offset += 8 + d.len();
    }
    for (fourcc, d) in parts {
        out.extend(*fourcc);
        out.extend((d.len() as u32).to_le_bytes());
        out.extend(*d);
    }
    let digest = hash(&out[20..]);
    out[4..20].copy_from_slice(&digest);
    out
}

/// Standard RFC 1321 MD5 sine constants: `floor(|sin(i + 1)| * 2^32)`.
const MD5_K: [u32; 64] = [
    0xd76a_a478, 0xe8c7_b756, 0x2420_70db, 0xc1bd_ceee,
    0xf57c_0faf, 0x4787_c62a, 0xa830_4613, 0xfd46_9501,
    0x6980_98d8, 0x8b44_f7af, 0xffff_5bb1, 0x895c_d7be,
    0x6b90_1122, 0xfd98_7193, 0xa679_438e, 0x49b4_0821,
    0xf61e_2562, 0xc040_b340, 0x265e_5a51, 0xe9b6_c7aa,
    0xd62f_105d, 0x0244_1453, 0xd8a1_e681, 0xe7d3_fbc8,
    0x21e1_cde6, 0xc337_07d6, 0xf4d5_0d87, 0x455a_14ed,
    0xa9e3_e905, 0xfcef_a3f8, 0x676f_02d9, 0x8d2a_4c8a,
    0xfffa_3942, 0x8771_f681, 0x6d9d_6122, 0xfde5_380c,
    0xa4be_ea44, 0x4bde_cfa9, 0xf6bb_4b60, 0xbebf_bc70,
    0x289b_7ec6, 0xeaa1_27fa, 0xd4ef_3085, 0x0488_1d05,
    0xd9d4_d039, 0xe6db_99e5, 0x1fa2_7cf8, 0xc4ac_5665,
    0xf429_2244, 0x432a_ff97, 0xab94_23a7, 0xfc93_a039,
    0x655b_59c3, 0x8f0c_cc92, 0xffef_f47d, 0x8584_5dd1,
    0x6fa8_7e4f, 0xfe2c_e6e0, 0xa301_4314, 0x4e08_11a1,
    0xf753_7e82, 0xbd3a_f235, 0x2ad7_d2bb, 0xeb86_d391,
];

/// The container hash D3D12 checks: MD5 whose last block carries the bit
/// count first and `2 × bytes + 1` last instead of standard padding.
pub(crate) fn hash(data: &[u8]) -> [u8; 16] {
    let len = data.len();
    let left = len % 64;
    let mut tail = [0u8; 128];
    let tail_len = if left < 56 {
        tail[..4].copy_from_slice(&((len as u32) << 3).to_le_bytes());
        tail[4..4 + left].copy_from_slice(&data[len - left..]);
        tail[4 + left] = 0x80;
        tail[60..64].copy_from_slice(&(((len as u32) << 1) | 1).to_le_bytes());
        64
    } else {
        tail[..left].copy_from_slice(&data[len - left..]);
        tail[left] = 0x80;
        tail[64..68].copy_from_slice(&((len as u32) << 3).to_le_bytes());
        tail[124..128].copy_from_slice(&(((len as u32) << 1) | 1).to_le_bytes());
        128
    };
    let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    for block in data[..len - left]
        .as_chunks::<64>()
        .0
        .iter()
        .chain(tail[..tail_len].as_chunks::<64>().0)
    {
        md5_block(&mut state, block);
    }
    let mut out = [0; 16];
    for (o, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        o.copy_from_slice(&s.to_le_bytes());
    }
    out
}

#[inline]
fn md5_block(state: &mut [u32; 4], block: &[u8; 64]) {
    const S0: [u32; 4] = [7, 12, 17, 22];
    const S1: [u32; 4] = [5, 9, 14, 20];
    const S2: [u32; 4] = [4, 11, 16, 23];
    const S3: [u32; 4] = [6, 10, 15, 21];

    let mut x = [0u32; 16];
    for (dst, chunk) in x.iter_mut().zip(block.as_chunks::<4>().0) {
        *dst = u32::from_le_bytes(*chunk);
    }
    let [mut a, mut b, mut c, mut d] = *state;

    for i in 0..16 {
        let f = (b & c) | (!b & d);
        let r = a
            .wrapping_add(f)
            .wrapping_add(MD5_K[i])
            .wrapping_add(x[i])
            .rotate_left(S0[i & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }
    for i in 16..32 {
        let f = (d & b) | (!d & c);
        let g = (5 * i + 1) & 15;
        let r = a
            .wrapping_add(f)
            .wrapping_add(MD5_K[i])
            .wrapping_add(x[g])
            .rotate_left(S1[i & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }
    for i in 32..48 {
        let f = b ^ c ^ d;
        let g = (3 * i + 5) & 15;
        let r = a
            .wrapping_add(f)
            .wrapping_add(MD5_K[i])
            .wrapping_add(x[g])
            .rotate_left(S2[i & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }
    for i in 48..64 {
        let f = c ^ (b | !d);
        let g = (7 * i) & 15;
        let r = a
            .wrapping_add(f)
            .wrapping_add(MD5_K[i])
            .wrapping_add(x[g])
            .rotate_left(S3[i & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Original reference implementation (dynamic `sin()` + `Vec` allocations).
    fn hash_reference(data: &[u8]) -> [u8; 16] {
        const S: [u32; 16] = [7, 12, 17, 22, 5, 9, 14, 20, 4, 11, 16, 23, 6, 10, 15, 21];
        let len = data.len();
        let left = len % 64;
        let mut tail = Vec::with_capacity(128);
        if left < 56 {
            tail.extend(((len as u32) << 3).to_le_bytes());
            tail.extend(&data[len - left..]);
            tail.push(0x80);
            tail.resize(60, 0);
        } else {
            tail.extend(&data[len - left..]);
            tail.push(0x80);
            tail.resize(64, 0);
            tail.extend(((len as u32) << 3).to_le_bytes());
            tail.resize(124, 0);
        }
        tail.extend(((len as u32) << 1 | 1).to_le_bytes());
        let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
        for block in data[..len - left]
            .as_chunks::<64>()
            .0
            .iter()
            .chain(tail.as_chunks::<64>().0)
        {
            let x: Vec<u32> = block.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
            let [mut a, mut b, mut c, mut d] = state;
            for i in 0..64 {
                let (f, g) = match i / 16 {
                    0 => ((b & c) | (!b & d), i),
                    1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                    2 => (b ^ c ^ d, (3 * i + 5) % 16),
                    _ => (c ^ (b | !d), (7 * i) % 16),
                };
                let k = ((i as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32;
                let rotated = a
                    .wrapping_add(f)
                    .wrapping_add(k)
                    .wrapping_add(x[g])
                    .rotate_left(S[(i / 16) * 4 + i % 4]);
                (a, b, c, d) = (d, b.wrapping_add(rotated), b, c);
            }
            for (s, v) in state.iter_mut().zip([a, b, c, d]) {
                *s = s.wrapping_add(v);
            }
        }
        let mut out = [0; 16];
        for (o, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
            o.copy_from_slice(&s.to_le_bytes());
        }
        out
    }

    #[test]
    fn md5_constants_and_container_hash_are_bit_exact() {
        for (i, &k) in MD5_K.iter().enumerate() {
            let expected = ((i as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32;
            assert_eq!(k, expected, "MD5_K[{i}] mismatch");
        }
        // Exhaustively verify every tail-padding boundary (0..=200) plus a large blob.
        let buf: Vec<u8> = (0..4096usize).map(|i| ((i * 131 + 17) & 0xff) as u8).collect();
        for len in (0..=200).chain([511, 512, 1023, 1024, 4096]) {
            assert_eq!(hash(&buf[..len]), hash_reference(&buf[..len]), "mismatch at len={len}");
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_container_md5_hash() {
        use std::time::Instant;
        let payload: Vec<u8> = (0..(512 << 10)).map(|i| ((i * 73 + 11) & 0xff) as u8).collect();
        let iters = 100usize;

        let t0 = Instant::now();
        let mut ref_digest = [0u8; 16];
        for _ in 0..iters {
            ref_digest = hash_reference(&payload);
        }
        let old_dt = t0.elapsed();

        let t1 = Instant::now();
        let mut new_digest = [0u8; 16];
        for _ in 0..iters {
            new_digest = hash(&payload);
        }
        let new_dt = t1.elapsed();
        assert_eq!(ref_digest, new_digest);
        eprintln!(
            "container::hash ({iters} x 512 KiB): old={:.2} ms -> new={:.2} ms, speedup={:.2}x",
            old_dt.as_secs_f64() * 1e3,
            new_dt.as_secs_f64() * 1e3,
            old_dt.as_secs_f64() / new_dt.as_secs_f64(),
        );
    }
    fn el(
        name: &str,
        index: u32,
        kind: u8,
        comp: u8,
        interp: u8,
        row: Option<u32>,
        col: u8,
        cols: u8,
        usage: u8,
    ) -> SigElement {
        SigElement {
            name: name.to_owned(),
            index,
            kind,
            comp,
            interp,
            row,
            col,
            cols,
            usage,
            half: false,
        }
    }

    fn rd32(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    struct Cur<'a> {
        b: &'a [u8],
        at: usize,
    }

    impl<'a> Cur<'a> {
        fn u32(&mut self) -> u32 {
            let v = rd32(self.b, self.at);
            self.at += 4;
            v
        }

        fn bytes(&mut self, n: usize) -> &'a [u8] {
            let s = &self.b[self.at..self.at + n];
            self.at += n;
            s
        }
    }

    #[test]
    fn signature_elements_map_system_values_components_and_masks() {
        let sv = |kind: u8| el("", 0, kind, 9, 0, Some(0), 0, 1, 1).system_value();
        for (kind, expected) in [
            (1, 6),
            (2, 8),
            (3, 1),
            (4, 4),
            (5, 5),
            (6, 2),
            (7, 3),
            (10, 7),
            (12, 10),
            (13, 9),
            (14, 66),
            (15, 70),
            (16, 64),
            (17, 65),
            (18, 68),
            (19, 67),
            (20, 69),
            (28, 23),
            (30, 25),
        ] {
            assert_eq!(sv(kind), expected, "system value of kind {kind}");
        }
        for kind in [0u8, 8, 9, 11, 21, 27, 29, 31, 255] {
            assert_eq!(sv(kind), 0, "kind {kind} is not a system value");
        }

        let comp = |c: u8| el("", 0, 0, c, 0, Some(0), 0, 1, 1).sig_comp();
        for (c, expected) in [
            (1, 1),
            (5, 1),
            (4, 2),
            (9, 3),
            (0, 0),
            (2, 0),
            (3, 0),
            (6, 0),
            (8, 0),
            (255, 0),
        ] {
            assert_eq!(comp(c), expected, "component type {c}");
        }

        let mask = |col: u8, cols: u8| el("", 0, 0, 9, 0, Some(0), col, cols, 0).mask();
        for ((col, cols), expected) in [
            ((0, 0), 0x00),
            ((0, 1), 0x01),
            ((0, 4), 0x0f),
            ((2, 2), 0x0c),
            ((4, 3), 0x70),
            ((7, 1), 0x80),
            ((1, 3), 0x0e),
        ] {
            assert_eq!(mask(col, cols), expected, "mask col {col} cols {cols}");
        }
    }

    #[test]
    fn signature_lays_out_sorted_rows_shared_names_and_read_write_masks() {
        let pos = el("SV_Position", 3, 3, 9, 0, Some(0), 0, 4, 0xf);
        let uv = el("TEXCOORD", 0, 0, 9, 0, Some(1), 0, 2, 0x3);
        let pos2 = el("SV_Position", 3, 3, 9, 0, Some(0), 2, 1, 0x4);
        let vid = el("SV_VertexID", 0, 1, 5, 0, None, 0, 1, 0x1);
        let els = [pos.clone(), uv.clone(), pos2.clone(), vid.clone()];

        for input in [true, false] {
            let out = signature(&els, input);
            let names_len = 12 + 9 + 12;
            assert_eq!(out.len(), 8 + 32 * 4 + names_len);
            assert_eq!(rd32(&out, 0), 4);
            assert_eq!(rd32(&out, 4), 8);
            // Rows sorted by register then column, unallocated last.
            let order = [0usize, 2, 1, 3];
            let offsets = [136u32, 148, 136, 157];
            let expected_rw = if input {
                [0x0f, 0x10, 0x03, 0x01]
            } else {
                [0x00, 0x0f, 0x0c, 0x0e]
            };
            let masks = [0x0fu32, 0x04, 0x03, 0x01];
            let rows = [0u32, 0, 1, u32::MAX];
            let svs = [1u32, 1, 0, 6];
            let comps = [3u32, 3, 3, 1];
            for (row, &i) in order.iter().enumerate() {
                let e = &els[i];
                let at = 8 + 32 * row;
                assert_eq!(rd32(&out, at), 0, "row {row} first word");
                assert_eq!(rd32(&out, at + 4), offsets[i], "row {row} name offset");
                assert_eq!(rd32(&out, at + 8), e.index, "row {row} index");
                assert_eq!(rd32(&out, at + 12), svs[row], "row {row} system value");
                assert_eq!(rd32(&out, at + 16), comps[row], "row {row} component");
                assert_eq!(rd32(&out, at + 20), rows[row], "row {row} register");
                assert_eq!(out[at + 24], masks[row] as u8, "row {row} mask");
                assert_eq!(out[at + 25], expected_rw[row], "row {row} read/write");
                assert_eq!(
                    &out[at + 26..at + 32],
                    &[0, 0, 0, 0, 0, 0],
                    "row {row} tail"
                );
            }
            // Names: the shared system value once, each arbitrary name once, in element order.
            assert_eq!(&out[8 + 32 * 4..], b"SV_Position\0TEXCOORD\0SV_VertexID\0");
        }
    }

    #[test]
    fn mesh_output_bytes_align_maxima_to_multiples_of_32() {
        assert_eq!(MESH_OUTPUT_LIMIT, 32 * 1024);
        let v = [
            el("A", 0, 0, 9, 0, Some(0), 0, 4, 0xf),
            el("B", 0, 0, 9, 0, Some(1), 0, 2, 0x3),
        ];
        let p = [el("C", 0, 0, 9, 0, Some(0), 0, 1, 0x1)];
        // 6 vertex scalars, 1 primitive scalar; 17 -> 32, 0 -> 0.
        assert_eq!(mesh_output_bytes(&v, &p, 17, 0), 4 * 6 * 32);
        // 32 stays 32; 33 rounds to 64.
        assert_eq!(mesh_output_bytes(&v, &p, 32, 32), 4 * (6 * 32 + 1 * 32));
        assert_eq!(mesh_output_bytes(&v, &p, 33, 33), 4 * (6 * 64 + 1 * 64));
        assert_eq!(mesh_output_bytes(&[], &[], 1024, 1024), 0);
        // Exactly at the D3D12 limit, then one vertex past it.
        let eight = [
            el("A", 0, 0, 9, 0, Some(0), 0, 4, 0xf),
            el("B", 0, 0, 9, 0, Some(1), 0, 4, 0xf),
        ];
        assert_eq!(mesh_output_bytes(&eight, &[], 1024, 0), MESH_OUTPUT_LIMIT);
        assert_eq!(mesh_output_bytes(&eight, &[], 1025, 0), 4 * 8 * 1056);
        assert!(mesh_output_bytes(&eight, &[], 1025, 0) > MESH_OUTPUT_LIMIT);
    }

    #[test]
    fn psv_lays_out_a_pixel_shader_info_bindings_strings_elements_and_dependencies() {
        let inputs = [
            el("SV_Position", 0, 3, 9, 0, Some(0), 0, 4, 0xf),
            el("TEXCOORD", 0, 0, 9, 6, Some(1), 0, 2, 0x3),
        ];
        let outputs = [el("SV_Target", 0, 16, 9, 0, Some(0), 0, 4, 0xf)];
        let bindings = [
            Binding {
                kind: 2,
                space: 0,
                register: 0,
                dxil_kind: 13,
            },
            Binding {
                kind: 1,
                space: 1,
                register: 2,
                dxil_kind: 14,
            },
        ];
        let out = psv(&Psv {
            stage: 0,
            flag: true,
            inputs: &inputs,
            outputs: &outputs,
            prims: &[],
            mesh: None,
            geometry: None,
            bindings: &bindings,
            threads: [0; 3],
            wave_size: None,
            deps: None,
        });
        let mut c = Cur { b: &out, at: 0 };
        assert_eq!(c.u32(), 48);
        let info = c.bytes(48);
        assert_eq!(info[0], 1, "flag");
        assert_eq!(info[1], 1, "a per-sample input (interp 6)");
        assert_eq!(&info[16..20], &0u32.to_le_bytes(), "no wave size: min 0");
        assert_eq!(&info[20..24], &u32::MAX.to_le_bytes(), "no wave size: max");
        assert_eq!(info[24], 0, "stage pixel");
        assert_eq!(info[28], 2, "inputs");
        assert_eq!(info[29], 1, "outputs");
        assert_eq!(info[31], 2, "input vectors (rows 0 and 1)");
        assert_eq!(info[32], 1, "output vectors");
        assert_eq!(&info[36..48], &[0u8; 12], "threads");

        assert_eq!(c.u32(), 2, "bindings");
        assert_eq!(c.u32(), 24, "binding stride");
        let mut entries = Vec::new();
        for _ in 0..2 {
            entries.push((0..6).map(|_| c.u32()).collect::<Vec<_>>());
        }
        assert_eq!(entries[0], [2, 0, 0, 0, 13, 0]);
        assert_eq!(entries[1], [1, 1, 2, 2, 14, 0]);

        assert_eq!(c.u32(), 12, "strings size (SV_Target is a system value)");
        assert_eq!(c.bytes(12), b"\0TEXCOORD\0\0\0");
        assert_eq!(c.u32(), 1, "indices");
        assert_eq!(c.u32(), 0);
        assert_eq!(c.u32(), 16, "element stride");
        let mut elements = Vec::new();
        for _ in 0..3 {
            let name = c.u32();
            let index = c.u32();
            let rest = c.bytes(8);
            elements.push((name, index, rest.to_vec()));
        }
        assert_eq!(elements[0], (0, 0, vec![1, 0, 0x44, 3, 3, 0, 0, 0]));
        assert_eq!(elements[1], (1, 0, vec![1, 1, 0x42, 0, 3, 6, 0, 0]));
        assert_eq!(elements[2], (0, 0, vec![1, 0, 0x44, 16, 3, 0, 0, 0]));

        assert_eq!(c.at, 184, "end of the elements");
        // 6 input scalars -> rows 0..6 all-ones low 4 bits, rows 6 and 7 zero).
        let mut words = Vec::new();
        while c.at < out.len() {
            words.push(c.u32());
        }
        assert_eq!(words, [0xf, 0xf, 0xf, 0xf, 0xf, 0xf, 0, 0]);

        // With exact deps: one u128 per input scalar, low 32 bits per word, missing rows zero.
        let deps = [0b1010u128, u128::MAX, 0];
        let out = psv(&Psv {
            stage: 0,
            flag: true,
            inputs: &inputs,
            outputs: &outputs,
            prims: &[],
            mesh: None,
            geometry: None,
            bindings: &bindings,
            threads: [0; 3],
            wave_size: None,
            deps: Some(&deps),
        });
        let tail = &out[184..];
        let words: Vec<u32> = tail
            .chunks(4)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
            .collect();
        assert_eq!(words, [0xa, u32::MAX, 0, 0, 0, 0, 0, 0]);
        assert_eq!(out.len(), 184 + 32);
    }

    #[test]
    fn psv_mesh_and_geometry_fields_and_missing_dependency_sections() {
        let pos = [el("SV_Position", 0, 3, 9, 0, Some(0), 0, 4, 0xf)];
        let prims = [el("SV_Target", 0, 16, 9, 0, Some(0), 0, 1, 0x1)];
        let out = psv(&Psv {
            stage: 3,
            flag: false,
            inputs: &pos,
            outputs: &pos,
            prims: &prims,
            mesh: Some((
                super::super::shader::Mesh {
                    max_vertices: 32,
                    max_primitives: 16,
                    topology: 2,
                },
                128,
            )),
            geometry: None,
            bindings: &[],
            threads: [32, 1, 1],
            wave_size: Some(32),
            deps: None,
        });
        let mut c = Cur { b: &out, at: 0 };
        assert_eq!(c.u32(), 48);
        let info = c.bytes(48);
        assert_eq!(&info[0..4], &128u32.to_le_bytes(), "group-shared bytes");
        assert_eq!(info[1], 0, "no sample frequency outside pixel shaders");
        assert_eq!(&info[12..14], &32u16.to_le_bytes(), "max vertices");
        assert_eq!(&info[14..16], &16u16.to_le_bytes(), "max primitives");
        assert_eq!(&info[16..20], &32u32.to_le_bytes(), "wave min");
        assert_eq!(&info[20..24], &32u32.to_le_bytes(), "wave max");
        assert_eq!(info[24], 3, "stage");
        assert_eq!(info[26], 1, "primitive vectors");
        assert_eq!(info[27], 2, "topology triangles");
        assert_eq!(info[28], 1, "inputs");
        assert_eq!(info[29], 1, "outputs");
        assert_eq!(info[30], 1, "prims");
        assert_eq!(info[31], 1, "input vectors");
        assert_eq!(info[32], 1, "output vectors");
        assert_eq!(&info[36..40], &32u32.to_le_bytes(), "threads x");
        assert_eq!(&info[40..44], &1u32.to_le_bytes(), "threads y");
        assert_eq!(&info[44..48], &1u32.to_le_bytes(), "threads z");
        assert_eq!(c.u32(), 0, "no bindings");
        assert_eq!(c.u32(), 4, "strings size (the empty string only, padded)");
        assert_eq!(c.bytes(4), &[0, 0, 0, 0]);
        assert_eq!(c.u32(), 1, "indices");
        assert_eq!(c.u32(), 0);
        assert_eq!(c.u32(), 16, "element stride");
        assert_eq!(
            c.bytes(16),
            &[0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0x44, 3, 3, 0, 0, 0]
        );
        assert_eq!(
            c.bytes(16),
            &[0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0x44, 3, 3, 0, 0, 0]
        );
        assert_eq!(
            c.bytes(16),
            &[0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0x41, 16, 3, 0, 0, 0]
        );
        let mut words = Vec::new();
        while c.at < out.len() {
            words.push(c.u32());
        }
        assert_eq!(words, [0xf, 0xf, 0xf, 0xf]);
        assert_eq!(c.at, out.len());

        // Geometry: triangles in, triangle strips on stream 0, position written, max vertices.
        let out = psv(&Psv {
            stage: 2,
            flag: true,
            inputs: &pos,
            outputs: &pos,
            prims: &[],
            mesh: None,
            geometry: Some(64),
            bindings: &[],
            threads: [0; 3],
            wave_size: None,
            deps: None,
        });
        let mut c = Cur { b: &out, at: 0 };
        assert_eq!(c.u32(), 48);
        let info = c.bytes(48);
        assert_eq!(
            &info[0..4],
            &3u32.to_le_bytes(),
            "input primitive triangles"
        );
        assert_eq!(
            &info[4..8],
            &5u32.to_le_bytes(),
            "output topology triangle strips"
        );
        assert_eq!(&info[8..12], &1u32.to_le_bytes(), "stream mask");
        assert_eq!(info[12], 1, "position written");
        assert_eq!(&info[16..20], &0u32.to_le_bytes());
        assert_eq!(&info[20..24], &u32::MAX.to_le_bytes());
        assert_eq!(info[24], 2, "stage geometry");
        assert_eq!(&info[26..28], &64u16.to_le_bytes(), "max vertices");
        assert_eq!((info[28], info[29], info[30]), (1, 1, 0));
        assert_eq!((info[31], info[32]), (1, 1));
        assert_eq!(&info[36..48], &[0u8; 12]);
        assert_eq!(c.u32(), 0, "no bindings");
        assert_eq!(c.u32(), 4, "strings");
        assert_eq!(c.bytes(4), &[0, 0, 0, 0]);
        assert_eq!(c.u32(), 1, "indices");
        assert_eq!(c.u32(), 0);
        assert_eq!(c.u32(), 16, "element stride");
        assert_eq!(
            c.bytes(32),
            &[
                0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0x44, 3, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0,
                0x44, 3, 3, 0, 0, 0
            ]
        );
        let words: Vec<u32> = out[c.at..]
            .chunks(4)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
            .collect();
        assert_eq!(words, [0xf, 0xf, 0xf, 0xf]);

        // Vertex: no inputs -> no dependency section at all.
        let out = psv(&Psv {
            stage: 1,
            flag: true,
            inputs: &[],
            outputs: &pos,
            prims: &[],
            mesh: None,
            geometry: None,
            bindings: &[],
            threads: [0; 3],
            wave_size: None,
            deps: None,
        });
        assert_eq!(out.len(), 52 + 4 + 4 + 4 + 4 + 4 + 4 + 16);
        assert_eq!(out[52], 0, "no bindings");
        let info = &out[4..52];
        assert_eq!(
            (info[0], info[24], info[28], info[29], info[31], info[32]),
            (1, 1, 0, 1, 0, 1)
        );
    }

    #[test]
    fn build_lays_out_a_dxbc_container_with_its_hash() {
        let empty = build(&[]);
        assert_eq!(empty.len(), 32);
        assert_eq!(&empty[0..4], b"DXBC");
        assert_eq!(&empty[4..20], &hash(&empty[20..]));
        assert_eq!(&empty[4..20], &hash_reference(&empty[20..]));
        assert_eq!(&empty[20..32], &[1, 0, 0, 0, 32, 0, 0, 0, 0, 0, 0, 0]);

        let a = [0x11u8, 0x22, 0x33, 0x44];
        let b = [1u8, 2, 3];
        let out = build(&[(b"SFI0", &a), (b"DXIL", &b)]);
        // 32-byte header + 2 offsets + 8+4 + 8+3.
        assert_eq!(out.len(), 32 + 8 + 12 + 11);
        assert_eq!(&out[0..4], b"DXBC");
        assert_eq!(&out[4..20], &hash(&out[20..]));
        assert_eq!(&out[4..20], &hash_reference(&out[20..]));
        assert_eq!(rd32(&out, 20), 1, "version");
        assert_eq!(rd32(&out, 24), out.len() as u32, "total size");
        assert_eq!(rd32(&out, 28), 2, "part count");
        assert_eq!(rd32(&out, 32), 40, "first part offset");
        assert_eq!(rd32(&out, 36), 52, "second part offset");
        assert_eq!(&out[40..44], b"SFI0");
        assert_eq!(rd32(&out, 44), 4);
        assert_eq!(&out[48..52], &a);
        assert_eq!(&out[52..56], b"DXIL");
        assert_eq!(rd32(&out, 56), 3);
        assert_eq!(&out[60..63], &b);
    }
}
