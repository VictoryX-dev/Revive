//! Typed buffer accesses as the console's buffer unit makes them, after
//! cool_fox 9a6c829d6 (whose `valu_tests` these follow):
//!
//! - Normalized buffer codes load as the float nearest their quotient
//!   (`lower.rs` `norm_quotient`; VIctory da82e444, method after
//!   `Edynu/larp-amd-rdna` `bd1c401b` / PR #833). Checked for every code
//!   of every width `1..=16` on the CPU, with and without FMA fusion.
//! - d16 data through a typed view of an integer format the program picks
//!   from the view heap keeps its 16 bits (`lower.rs` `integer_view`,
//!   `shader.rs` `VIEW_INTEGER`; VIctory 4243a96a).
//!
//! On Windows, synthetic console programs are translated and run on the
//! host GPU and on WARP, their results compared bit for bit.

/// The bits of the float nearest to `a / d`, ties to even, by exact
/// integer comparison of the candidates around the host's quotient.
fn nearest(a: u32, d: u32) -> u32 {
    if a == 0 {
        return 0;
    }
    let f = (f64::from(a) / f64::from(d)) as f32;
    // |m * 2^e * d - a| as an exact rational over 2^-e: compare
    // |m * d - a * 2^-e| at a common scale (the floats here lie in (0, 1)).
    let error = |bits: u32| -> u128 {
        let (exp, frac) = (bits >> 23 & 0xFF, bits & 0x7F_FFFF);
        let m = u128::from(frac | 0x80_0000);
        let k = 150 - exp; // value = m / 2^k
        let lhs = m * u128::from(d);
        let rhs = u128::from(a) << k;
        lhs.abs_diff(rhs)
    };
    let b = f.to_bits();
    let mut best = b;
    for c in [b - 1, b + 1] {
        let (ec, eb) = (error(c), error(best));
        if ec < eb || (ec == eb && c & 1 == 0) {
            best = c;
        }
    }
    best
}

/// Every code of every width from 1 to 16 gives the nearest float by
/// `norm_quotient`'s method, also where the host fuses either product into
/// the add.
#[test]
fn normalized_quotients_are_nearest_for_every_code() {
    for w in 1..=16u32 {
        let d = (1u32 << w) - 1;
        let (hi, lo) = super::lower::norm_scales(w);
        for a in 0..d {
            let want = nearest(a, d);
            let x = a as f32;
            assert_eq!((x * hi + x * lo).to_bits(), want, "{w}-bit code {a}");
            assert_eq!(x.mul_add(lo, x * hi).to_bits(), want, "{w}-bit code {a}, fused low");
            assert_eq!(x.mul_add(hi, x * lo).to_bits(), want, "{w}-bit code {a}, fused high");
        }
    }
}

#[cfg(windows)]
pub(super) mod gpu {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::core::Interface;

    use super::super::host::Host;
    use super::super::{HostShader, lower, validator};
    use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
    use crate::{ShaderError, io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;

    /// SOP1 `s_mov_b32 sdst, src0`.
    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }

    /// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], 0` (soffset = null).
    const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
    }

    /// VOP1 `op vdst, src0` (`src0`: 0..105 = SGPR, 256..511 = VGPR).
    const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    /// MUBUF `buffer_store_dword vdata, off, s[srsrc:srsrc+3], 0 offset:byte_off`.
    const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    /// MTBUF `op vdata, off, s[srsrc:srsrc+3], 0 format:format` (at byte 0).
    const fn mtbuf(op: u8, vdata: u8, srsrc: u8, format: u8) -> [u32; 2] {
        [
            0x3A << 26 | (format as u32 & 0x7F) << 19 | (op as u32 & 7) << 16,
            0x80 << 24 | (op as u32 >> 3 & 1) << 21 | (srsrc as u32 >> 2 & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    const fn sgpr(n: u8) -> u16 {
        n as u16
    }

    const fn vgpr(n: u8) -> u16 {
        256 + n as u16
    }

    /// MUBUF `op vdata, vaddr, s[srsrc:srsrc+3], 0 [idxen] offset:byte_off`
    /// (soffset the inline constant 0).
    const fn mubuf(op: u8, vdata: u8, vaddr: u8, srsrc: u8, idxen: bool, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | (op as u32 >> 7 & 1) << 25 | (op as u32 & 0x7F) << 18 | (idxen as u32) << 13 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
        ]
    }

    /// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], s<soffset>`.
    const fn s_load_dwordx4_at(dst: u8, base: u8, soffset: u8) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), (soffset as u32) << 25]
    }

    /// A one-thread console compute program: 4 dwords of root constants in
    /// `s0..s3` (copied to `v1..v4`), the descriptor of a raw buffer from a
    /// table (user data `s4`) in `s[8:11]`; runs `body`, then stores `v0` to
    /// byte 0 of the buffer. Translated, and validated where `dxil.dll` is.
    fn build_valu_cs(body: &[u32]) -> HostShader {
        build_cs(body, false)
    }

    /// [`build_valu_cs`], with `heap` the view heap's address in `s6` (a
    /// `ResourceHeap` parameter; the body sets `s7`), for descriptors the
    /// body picks from it.
    fn build_cs(body: &[u32], heap: bool) -> HostShader {
        build_cs_full(body, heap, test_cs_io([1, 1, 1]), false, false, None, 0, |_| {})
    }

    /// [`build_cs`] for `threads`, a wave64 program with `wave64`; `emitted`: through
    /// [`super::super::emit`] (its retries included, such as taking per-lane branches
    /// wave-wide), else lowered once.
    fn build_cs_with(body: &[u32], heap: bool, threads: [u32; 3], wave64: bool, emitted: bool) -> HostShader {
        build_cs_full(body, heap, test_cs_io(threads), wave64, emitted, None, 0, |_| {})
    }

    fn build_cs_with_table_entry(
        body: &[u32],
        heap: bool,
        extra_uav: Option<u32>,
        check: impl FnOnce(&lower::Lowered),
    ) -> HostShader {
        build_cs_full(
            body,
            heap,
            test_cs_io([1, 1, 1]),
            false,
            false,
            extra_uav.map(|d| (d, ResourceType::Uav)),
            0,
            check,
        )
    }

    // A barrier can order global memory without using LDS. Only fixtures
    // accessing shared memory should request it in COMPUTE_PGM_RSRC2.
    fn test_cs_io(threads: [u32; 3]) -> ComputeIo {
        ComputeIo { rsrc2: 5 << 1, threads } // user SGPRs s0..s4
    }

    /// The console program [`build_cs_full`] translates: user data in `s0..s4`, `body`, then
    /// every lane stores `v0`. `lds_bytes` of group memory.
    fn cs_native(
        body: &[u32],
        heap: bool,
        compute: ComputeIo,
        wave64: bool,
        extra: Option<(u32, ResourceType)>,
        lds_bytes: u32,
    ) -> NativeProgram {
        let lds = lds_bytes.div_ceil(512) << 15;
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        for i in 0..4u8 {
            words.push(vop1(0x001, i + 1, sgpr(i)));
        }
        words.extend_from_slice(body);
        words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        words.push(S_ENDPGM);
        let mut native = NativeProgram {
            stage: HwStage::Cs,
            wave64,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo { rsrc2: compute.rsrc2 | lds, ..compute }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        if let Some((table_offset_dwords, kind)) = extra {
            native.used.push(UsedResource { table_offset_dwords, kind, ..native.used[0] });
        }
        if heap {
            native.layout.push(RootParam {
                root: RootType::ResourceHeap,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 6,
                slot: 2,
            });
            native.io = StageIo::Cs(ComputeIo {
                rsrc2: (compute.rsrc2 & !(0x1f << 1)) | (8 << 1) | lds, // user SGPRs s0..s7
                ..compute
            });
        }
        native
    }

    /// A container with no parts, for translating a program built here.
    fn no_container() -> crate::dxbc::Container<'static> {
        crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_cs_full(
        body: &[u32],
        heap: bool,
        compute: ComputeIo,
        wave64: bool,
        emitted: bool,
        extra: Option<(u32, ResourceType)>,
        lds_bytes: u32,
        check: impl FnOnce(&lower::Lowered),
    ) -> HostShader {
        let native = cs_native(body, heap, compute, wave64, extra, lds_bytes);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        if emitted {
            let shader = super::super::emit(&no_container(), &native, &p, &st, &io, &res).expect("emit");
            if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                let mut copy = shader.dxil.clone();
                v.validate(&mut copy).expect("DXIL validation failed");
            }
            return shader;
        }
        let l = lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower");
        check(&l);
        let shader = HostShader {
            stage: HwStage::Cs,
            dxil: l.dxil,
            user_data: l.user_data,
            static_samplers: Vec::new(),
            samplers: l.samplers,
            root_cbvs: l.root_cbvs,
            root_srvs: l.root_srvs,
            root_uavs: l.root_uavs,
            root_indexed_views: res.root_indexed_views.clone(),
            half_views: l.half_views,
            half_accesses: l.half_accesses,
            lds_meetings: l.lds_meetings,
            constant_reads: l.constant_reads,
            slot_views: l.slot_views,
            direct_constants: l.direct_constants,
            promoted_cbvs: l.promoted_cbvs,
            promoted_srvs: l.promoted_srvs,
            promoted_table_srvs: l.promoted_table_srvs,
            promoted_bundle: l.promoted_bundle,
            promoted_samplers: l.promoted_samplers,
            promoted_table_uavs: l.promoted_table_uavs,
            raw_uav_shift_base: l.raw_uav_shift_base,
            packed_shifts: l.packed_shifts,
        };
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    /// Stores `v1` to the buffer, then reads it back into `v0` with the
    /// tbuffer load `op` in buffer format `format`.
    fn tbuffer_load_of_v1(op: u8, format: u8) -> HostShader {
        let mut body = buffer_store_dword(1, 8, 0).to_vec();
        body.extend(mtbuf(op, 0, 8, format));
        build_valu_cs(&body)
    }

    #[test]
    fn scalar_uint_table_uav_emits_integer_load_and_full_mask_store() {
        use super::super::by_hash::{Lowering, enter_lowering};

        let _lowering = enter_lowering(Lowering {
            uint_buffer: Some((4, 480)),
            ..Lowering::default()
        });
        for (dword, format, ty) in [(480, 0x105, "i32"), (484, 0x409, "f32")] {
            let mut body = vec![vop1(0x001, 5, 128)]; // element 0
            let mut descriptor = s_load_dwordx4(12, 4);
            descriptor[1] |= dword * 4;
            body.extend(descriptor);
            body.extend(mubuf(0x07, 1, 5, 12, true, 0));
            body.extend(mubuf(0x00, 0, 5, 12, true, 0));
            // Put the next descriptor inside the same declared UAV range; it is not the UINT view.
            build_cs_with_table_entry(&body, false, Some(480), |lowered| {
                assert_eq!(
                    lowered.typed_buffer_accesses,
                    [
                        (format!("dx.op.bufferStore.{ty}"), [0x100a, format], Some(15)),
                        (format!("dx.op.bufferLoad.{ty}"), [0x100a, format], None),
                    ],
                    "table dword {dword}"
                );
            });
        }
    }

    /// The record of what each table entry's list word is taken as
    /// ([`super::super::take_last_heap_kinds`]), which the differential GPU test binds by: a
    /// raw store and a typed store through a descriptor the code picks from table 1 at an
    /// offset it computes (`s3`, so every entry of the table, and no promotion to a root view
    /// of its own), each with its handle's props; nothing for the fixture's own store at
    /// entry 0, which goes through a promoted view, nor for a descriptor picked from the view
    /// heap itself; and nothing left after a take.
    #[test]
    fn heap_kinds_name_the_handles_made_of_each_list_word() {
        use super::super::{EVERY_ENTRY, HEAP_PICKED, take_last_heap_kinds};
        let _ = take_last_heap_kinds();
        // s[12:15] = the descriptor at byte s3 of table 1; v5 = 0 (element 0).
        let picked = |access: [u32; 2]| {
            let mut body = vec![vop1(0x001, 5, 128)];
            body.extend(s_load_dwordx4_at(12, 4, 3));
            body.extend(access);
            build_cs(&body, false)
        };
        // buffer_store_dword v1, off, s[12:15]: a raw store.
        let shader = picked(buffer_store_dword(1, 12, 0));
        assert_eq!(shader.slot_views, [(1, EVERY_ENTRY)]);
        assert_eq!(take_last_heap_kinds(), [(1, EVERY_ENTRY, (0x100b, 0))]);
        assert!(take_last_heap_kinds().is_empty(), "a take empties the record");
        // buffer_store_format_xyzw v[1:4], v5, s[12:15] idxen: a typed store of four floats.
        picked(mubuf(0x07, 1, 5, 12, true, 0));
        assert_eq!(take_last_heap_kinds(), [(1, EVERY_ENTRY, (0x100a, 0x409))]);
        // The same store through a descriptor picked from the view heap (`s6`) at a slot the
        // code computes is no list word's, but a slot computed from data.
        let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 128)];
        body.extend(s_load_dwordx4_at(12, 6, 3));
        body.extend(mubuf(0x07, 1, 5, 12, true, 0));
        build_cs(&body, true);
        assert_eq!(take_last_heap_kinds(), [(HEAP_PICKED, EVERY_ENTRY, (0x100a, 0x409))]);
    }

    /// `Lower::shifted`'s guard: a raw read through a view picked from a table, at an offset
    /// from the program's data (`v1`), is guarded by a compare and a select, and bound by
    /// 2 GiB; with `VICTORYX_EXACT_OPT` `share_view_shift_bounds` turns the two into
    /// `UMin(off, bound - shift) + shift`: no compare, no select, a `sub` of the bound. The
    /// rest of the program is the same (the same `dx.op` calls but the integer ones), and
    /// without the exact range rewrites (`TEST_NO_EXACT_RANGES`) the translations are the same.
    #[test]
    fn a_shifted_raw_read_shares_its_bound_with_exact_opt() {
        use super::super::shader::TEST_NO_EXACT_RANGES;
        // s[12:15] = the descriptor at byte s3 of table 1; buffer_load_dword v0, v1, s[12:15] offen.
        let mut body = s_load_dwordx4_at(12, 4, 3).to_vec();
        let mut load = mubuf(0x0C, 0, 1, 12, false, 0);
        load[0] |= 1 << 12;
        body.extend(load);
        let build = |on: bool, no_ranges: bool| {
            let was = TEST_NO_EXACT_RANGES.replace(no_ranges);
            let (shader, ops) =
                super::super::with_exact_opt(on, || super::super::shader::recording(|| build_cs(&body, false)));
            TEST_NO_EXACT_RANGES.set(was);
            let _ = super::super::take_last_heap_kinds();
            let text = crate::emit::shader::LISTING.with(|l| l.take());
            (shader, ops, text)
        };
        let guards = |text: &str| text.matches("Cmp(36,").count();
        let (off, off_ops, off_text) = build(false, false);
        let (on, on_ops, on_text) = build(true, false);
        assert!(guards(&off_text) >= 1, "without the switch, the select form:\n{off_text}");
        assert_eq!(guards(&on_text), 0, "with it, no compare:\n{on_text}");
        assert!(on_text.contains("Bin(Sub"), "the shared bound:\n{on_text}");
        let floats = |ops: &[String]| ops.iter().filter(|o| *o != "binary.i32").cloned().collect::<Vec<_>>();
        assert_eq!(floats(&on_ops), floats(&off_ops));
        assert_ne!(on.dxil, off.dxil);
        let (plain, _, _) = build(true, true);
        assert_eq!(plain.dxil, off.dxil, "without the range rewrites: as without the switch");
    }

    /// [`super::super::with_pinned_heap_picks`]: a handle whose heap slot the program computes
    /// from its data reads the pinned slot of its kind instead, a constant; outside it, the
    /// computed slot (negative case); and a handle of a table's list word is left as it is.
    #[test]
    fn pinned_heap_picks_read_a_constant_slot_per_kind() {
        use super::super::{pinned_heap_pick_slot, with_pinned_heap_picks};
        let base = 700_000;
        let pinned = pinned_heap_pick_slot(base, (0x100a, 0x409));
        let listing = |pin: bool, heap: bool| {
            let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 128)];
            body.extend(s_load_dwordx4_at(12, if heap { 6 } else { 4 }, 3));
            body.extend(mubuf(0x07, 1, 5, 12, true, 0));
            let build = || {
                build_cs(&body, heap);
                crate::emit::shader::LISTING.with(|l| l.take())
            };
            let text = if pin { with_pinned_heap_picks(base, build) } else { build() };
            let _ = super::super::take_last_heap_kinds();
            text
        };
        let names = |text: &str| text.contains(&format!("{pinned}"));
        assert!(names(&listing(true, true)), "pinned: the slot of its kind");
        assert!(!names(&listing(false, true)), "not pinned: the computed slot");
        assert!(!names(&listing(true, false)), "a table's word: not pinned");
    }

    // Share the device lock with the other shader tests. Two independent
    // locks still let WARP devices run concurrently and crash the process.
    pub(in crate::emit) use super::super::host::GPU_TEST_LOCK as ONE_AT_A_TIME;

    pub(in crate::emit) fn device(warp: bool) -> Result<Host, String> {
        let err = |e: windows::core::Error| e.message().to_string();
        // SAFETY: plain D3D12/DXGI calls with valid out pointers.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
            let mut device: Option<ID3D12Device> = None;
            if warp {
                let adapter: IDXGIAdapter = factory.EnumWarpAdapter().map_err(err)?;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
            } else {
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
                if let Some(made) = &device
                    && let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter1>(made.GetAdapterLuid())
                    && let Ok(desc) = adapter.GetDesc1()
                    && (desc.Flags & 2 != 0 || (desc.VendorId == 0x1414 && desc.DeviceId == 0x8c))
                {
                    return Err("the default device is the software adapter".to_owned());
                }
            }
            let device = device.ok_or("no device")?;
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
            device
                .CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut sm).cast(), size_of_val(&sm) as u32)
                .map_err(err)?;
            if sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                return Err(format!("SM {:#x} only", sm.HighestShaderModel.0));
            }
            Ok(Host { device })
        }
    }

    pub(in crate::emit) fn buffer(device: &ID3D12Device, bytes: u64, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if heap == D3D12_HEAP_TYPE_DEFAULT {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptions and out pointer.
        unsafe { device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }
            .expect("CreateCommittedResource");
        r.expect("a buffer")
    }

    pub(in crate::emit) fn transition(r: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: a borrowed pointer the barrier never releases.
                    pResource: unsafe { std::mem::transmute_copy(r) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: from,
                    StateAfter: to,
                }),
            },
        }
    }

    /// What the view heap holds besides the raw view of the buffer at slot
    /// 0: at `slot`, a typed view of `format` of 4 elements, and the host's
    /// table of strides by slot ([`super::super::SLOT_STRIDES`]) its
    /// `stride` there. An unordered view of the buffer from byte 64 (for
    /// stores; the translation reads a view the program picks from the heap
    /// and does not write as a shader resource), or with `read` a shader
    /// resource view of other memory whose first two dwords are those.
    #[derive(Clone, Copy)]
    struct Typed {
        slot: u32,
        format: DXGI_FORMAT,
        stride: u32,
        read: Option<[u32; 2]>,
    }

    /// Runs `shader` once per case (the case in its root constants) on
    /// `host`; the dword it stores, per case. The table's list (t252), the
    /// shifts (t253) and every other root view the translation declares
    /// read zeros (the table's descriptor is the raw view at heap slot 0),
    /// but the table of strides, which holds `typed`'s.
    fn run(host: &Host, shader: &HostShader, cases: &[[u32; 4]], typed: Option<Typed>) -> Result<Vec<u32>, String> {
        run_words(host, shader, cases, typed, 1)
    }

    fn run_words(
        host: &Host,
        shader: &HostShader,
        cases: &[[u32; 4]],
        typed: Option<Typed>,
        words: usize,
    ) -> Result<Vec<u32>, String> {
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        let n = cases.len() as u64;
        let words_u64 = words as u64;
        // SAFETY: D3D12 calls on live objects with valid descriptions; the
        // list's resources outlive its execution (waited for below).
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .map_err(|e| e.to_string())?;
            let target_words = words_u64.max(64);
            let target = buffer(device, 4 * target_words, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let zeros = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back = buffer(device, 4 * words_u64 * n.max(1), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 16,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: target_words as u32,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            let gpu = heap.GetGPUDescriptorHandleForHeapStart();
            device.CreateUnorderedAccessView(&target, None, Some(&uav), cpu);
            for k in 1..15 {
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + k * step };
                device.CreateUnorderedAccessView(&target, None, Some(&uav), at);
            }
            // Slot 15: raw SRV of `zeros` for tabled `SLOT_TABLES` (`t250`) and promoted table SRVs.
            let zeros_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: (1 << 16) / 4,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            device.CreateShaderResourceView(
                &zeros,
                Some(&zeros_srv),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + 15 * step },
            );
            let zeros_srv_gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + (15 * step) as u64 };
            let strides = buffer(device, 1 << 16, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            strides.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, 1 << 16);
            let mut _source = None;
            if let Some(t) = typed {
                p.cast::<u32>().add(t.slot as usize).write(t.stride);
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + t.slot as usize * step };
                match t.read {
                    None => {
                        let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: t.format,
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV { FirstElement: 8, NumElements: 4, ..Default::default() },
                            },
                        };
                        device.CreateUnorderedAccessView(&target, None, Some(&view), at);
                    }
                    Some(words) => {
                        let b = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                        let mut q = std::ptr::null_mut();
                        b.Map(0, None, Some(&mut q)).map_err(|e| e.to_string())?;
                        std::ptr::write_bytes(q.cast::<u8>(), 0, 256);
                        std::ptr::copy_nonoverlapping(words.as_ptr(), q.cast::<u32>(), 2);
                        b.Unmap(0, None);
                        let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: t.format,
                            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 4, ..Default::default() },
                            },
                        };
                        device.CreateShaderResourceView(&b, Some(&view), at);
                        _source = Some(b);
                    }
                }
            }
            strides.Unmap(0, None);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            // Root views after the user data, by slot then kind, as
            // `Host::root_signature_for` declares them.
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    1 if slot == super::super::SLOT_TABLES => {
                        list.SetComputeRootDescriptorTable(param, zeros_srv_gpu);
                    }
                    1 if slot == super::super::SLOT_STRIDES => {
                        list.SetComputeRootShaderResourceView(param, strides.GetGPUVirtualAddress())
                    }
                    1 if slot == super::super::SLOT_MEMORY => {
                        // Map guest page zero to the target UAV in slot 1, byte zero.
                        let pages = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                        let mut data = std::ptr::null_mut();
                        pages.Map(0, None, Some(&mut data)).map_err(|e| e.to_string())?;
                        data.cast::<[u32; 2]>().write([1, 0]);
                        pages.Unmap(0, None);
                        list.SetComputeRootShaderResourceView(param, pages.GetGPUVirtualAddress());
                        scratch.push(pages);
                    }
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    2 if slot < 64 => {
                        list.SetComputeRootDescriptorTable(param, gpu);
                    }
                    _ => {
                        let b = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                        list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        scratch.push(b);
                    }
                }
            }
            let mut next_param = 1 + views.len() as u32;
            let (own_tables, _) = shader.table_srv_split();
            for _ in own_tables {
                list.SetComputeRootDescriptorTable(next_param, zeros_srv_gpu);
                next_param += 1;
            }
            if shader.bundle_range().is_some() {
                list.SetComputeRootDescriptorTable(next_param, zeros_srv_gpu);
                next_param += 1;
            }
            next_param += shader.promoted_samplers.len() as u32;
            if !shader.promoted_table_uavs.is_empty() {
                list.SetComputeRootDescriptorTable(next_param, gpu);
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            for (i, case) in cases.iter().enumerate() {
                let mut ud = vec![0u32; dwords];
                for u in &shader.user_data {
                    ud[u.index as usize] = match (u.root, u.slot) {
                        (RootType::Constants, 0) => case[u.dword as usize],
                        (RootType::Table, 1) | (RootType::ResourceHeap, 2) => 0,
                        (RootType::Other(crate::emit::USER_MEMORY_BASE), 0) => 0,
                        (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                        (RootType::Other(crate::emit::USER_PROMOTED_SRV_SHIFTS), 0) => 0,
                        other => return Err(format!("unexpected user data {other:?}")),
                    };
                }
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&back, 4 * words_u64 * i as u64, &target, 0, 4 * words_u64);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatches did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            let out = std::slice::from_raw_parts(p.cast::<u32>(), cases.len() * words).to_vec();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    /// [`run`] on the hardware adapter and WARP (those there are), checking
    /// each result with `check(backend, case, result)`.
    fn run_cases(shader: &HostShader, cases: &[[u32; 4]], check: impl FnMut(&str, [u32; 4], u32)) {
        run_cases_with(shader, cases, None, check);
    }

    /// [`run_cases`] with a typed view in the heap ([`Typed`]).
    fn run_cases_with(
        shader: &HostShader,
        cases: &[[u32; 4]],
        typed: Option<Typed>,
        mut check: impl FnMut(&str, [u32; 4], u32),
    ) {
        let _one = super::super::host::GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ran = 0;
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {label} device ({e}); skipped");
                    continue;
                }
            };
            let got = run(&host, shader, cases, typed).unwrap_or_else(|e| panic!("{label}: {e}"));
            for (case, got) in cases.iter().zip(got) {
                check(label, *case, got);
            }
            ran += 1;
        }
        assert!(ran > 0, "no SM 6.6 device");
    }

    /// Codes of the normalized formats sampled below: every code of up to
    /// 10 bits; for 16 bits a stride, the RX 6700 XT's division misses
    /// (257, 261, ...) and the ends.
    fn normalized_codes(bits: u32) -> Vec<u32> {
        if bits <= 10 {
            return (0..1 << bits).collect();
        }
        let edges = [1, 2, 3, 255, 256, 257, 261, 265, 269, 511, 512, 1000, 0x7FFF, 0x8000, 0x8001, 0xFFFE, 0xFFFF];
        (0..=0xFFFF).step_by(257).chain(edges).collect()
    }

    /// A normalized format's ends load as exactly 1.0 and -1.0, the signed
    /// formats' two lowest codes both -1.0.
    #[test]
    fn normalized_buffer_formats_load_their_ends_exactly() {
        // tbuffer_load_format_x; (format, dword stored, value loaded).
        let cases: &[(u8, u32, f32)] = &[
            (1, 0xFF, 1.0),   // 8_UNORM
            (7, 0xFFFF, 1.0), // 16_UNORM
            (2, 0x7F, 1.0),   // 8_SNORM: the top, the one above the lowest, the lowest
            (2, 0x81, -1.0),
            (2, 0x80, -1.0),
            (8, 0x7FFF, 1.0), // 16_SNORM
            (8, 0x8001, -1.0),
            (8, 0x8000, -1.0),
        ];
        for &(format, stored, want) in cases {
            let shader = tbuffer_load_of_v1(0, format);
            run_cases(&shader, &[[stored, 0, 0, 0]], |backend, _, got| {
                assert_eq!(got, want.to_bits(), "{backend}: format {format} of {stored:#x} = {got:#010x}, want {want}");
            });
        }
    }

    /// Every normalized code loads as the float nearest its exact quotient,
    /// as the console's buffer unit converts it, not as the host divides:
    /// unsigned and signed, 8, 10 (the x channel of 2_10_10_10) and 16
    /// bits, the signed formats' two lowest codes -1.0.
    #[test]
    fn normalized_buffer_formats_load_correctly_rounded_quotients() {
        // (format, bits, signed): 8_UNORM, 16_UNORM, 8_SNORM, 16_SNORM,
        // 2_10_10_10_UNORM and _SNORM.
        for (format, bits, signed) in [(1u8, 8u32, false), (7, 16, false), (2, 8, true), (8, 16, true), (50, 10, false), (51, 10, true)] {
            let shader = tbuffer_load_of_v1(0, format);
            let cases: Vec<[u32; 4]> = normalized_codes(bits).iter().map(|&a| [a, 0, 0, 0]).collect();
            run_cases(&shader, &cases, |backend, [a, ..], got| {
                // The magnitude's nearest quotient, its sign; the ends 1.0
                // and -1.0 (and the lowest code -1.0 too).
                let (m, d, negative) = if signed {
                    let top = (1i32 << (bits - 1)) - 1;
                    let s = (((a << (32 - bits)) as i32) >> (32 - bits)).max(-top);
                    (s.unsigned_abs(), top as u32, s < 0)
                } else {
                    (a, (1u32 << bits) - 1, false)
                };
                let q = if m == d { 1.0f32.to_bits() } else { super::nearest(m, d) };
                let want = if negative { q | 0x8000_0000 } else { q };
                let sign = if signed { "signed" } else { "unsigned" };
                assert_eq!(got, want, "{backend}: {bits}-bit {sign} normalized {a:#x} loads as {got:#010x}, want {want:#010x}");
            });
        }
    }

    /// A title truncates `x * (2^n - 1)` back to the code it stored (a
    /// material index read from a vertex colour's alpha, as
    /// `v_mul_legacy_f32` by 255.0 then `v_cvt_u32_f32`): every code comes
    /// back as itself, which a quotient one ulp low breaks.
    #[test]
    fn normalized_codes_truncate_back_to_themselves() {
        for (format, bits) in [(1u8, 8u32), (7, 16)] {
            let scale = (((1u32 << bits) - 1) as f32).to_bits();
            let mut body = buffer_store_dword(1, 8, 0).to_vec();
            body.extend(mtbuf(0, 0, 8, format));
            // v_mul_legacy_f32 v0, literal, v0; v_cvt_u32_f32 v0, v0.
            body.extend([0x07 << 25 | 0xFF, scale]);
            body.push(vop1(0x07, 0, vgpr(0)));
            let shader = build_valu_cs(&body);
            let cases: Vec<[u32; 4]> = normalized_codes(bits).iter().map(|&a| [a, 0, 0, 0]).collect();
            run_cases(&shader, &cases, |backend, [a, ..], got| {
                assert_eq!(got, a, "{backend}: {bits}-bit code {a} comes back as {got}");
            });
        }
    }

    /// d16 data through a typed view the program picks from the view heap,
    /// as the face network keeps its tensors (`R16G16B16A16_UINT`): stored
    /// (`buffer_store_format_d16_xyzw` at element 0 of the unordered view at
    /// slot 1, then the memory read back raw) and loaded
    /// (`buffer_load_format_d16_xyzw` of the view at slot 2), each channel's
    /// 16 bits through a view of an integer format, unsigned or signed, as
    /// they are; through a float view (`R16G16B16A16_FLOAT`) halves, as
    /// before.
    #[test]
    fn d16_data_of_integer_views_picked_from_the_heap_keeps_its_bits() {
        use super::super::{VIEW_INTEGER, VIEW_SIGNED};
        // s7 = 0, the heap address's high half; v_mov_b32 v5, 0: element 0;
        // s[12:15] the descriptor at byte s3 of the view heap.
        let program = |access: [u32; 2], out: [u32; 2]| {
            let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 128)];
            body.extend(s_load_dwordx4_at(12, 6, 3));
            body.extend(access);
            body.extend(out);
            build_cs(&body, true)
        };
        // buffer_store_format_d16_xyzw v[1:2], v5, s[12:15] idxen, then
        // buffer_load_dword v0, off, s[8:11] offset:64 / 68.
        let store = mubuf(0x87, 1, 5, 12, true, 0);
        let stores = [mubuf(0x0C, 0, 0, 8, false, 64), mubuf(0x0C, 0, 0, 8, false, 68)];
        // buffer_load_format_d16_xyzw v[6:7], v5, s[12:15] idxen, then
        // v_mov_b32 v0, v6 / v7 (and once more, for two words).
        let load = mubuf(0x83, 6, 5, 12, true, 0);
        let loads = [6, 7].map(|r| [vop1(0x001, 0, vgpr(r)), vop1(0x001, 0, vgpr(r))]);
        // (format, the table's dword, two dwords of data)
        let views = [
            (DXGI_FORMAT_R16G16B16A16_UINT, 8 | VIEW_INTEGER, [0xBEEF_1234u32, 0x8001_7FFF]),
            (DXGI_FORMAT_R16G16B16A16_SINT, 8 | VIEW_INTEGER | VIEW_SIGNED, [0xBEEF_1234, 0x8001_7FFF]),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, 8, [0x4000_3C00, 0x3555_C200]),
        ];
        let mut wrong = Vec::new();
        for (format, stride, data) in views {
            for k in 0..2 {
                for (what, slot, access, out, read) in [
                    ("stored", 1u32, store, stores[k], None),
                    ("loaded", 2, load, loads[k], Some(data)),
                ] {
                    let typed = Typed { slot, format, stride, read };
                    let case = [data[0], data[1], 0, 32 * slot];
                    run_cases_with(&program(access, out), &[case], Some(typed), |backend, _, got| {
                        let want = data[k];
                        if got != want {
                            wrong.push(format!(
                                "{backend}: {format:?} ({stride:#x}), dword {k} {what}: {got:#010x}, want {want:#010x}"
                            ));
                        }
                    });
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    const VCC_LO: u32 = 106;
    const EXEC_LO: u32 = 126;
    /// VOPC `v_cmp_eq_u32 vcc_lo, k, v0` (`k` an inline constant 0..=64; v0: the thread's id).
    const fn v_cmp_eq_v0(k: u32) -> u32 {
        0x7C00_0000 | 0xC2 << 17 | (128 + k)
    }
    /// SOP1 `s_and_saveexec_b32 s<sdst>, vcc_lo`.
    const fn s_and_saveexec_vcc(sdst: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x3C << 8 | VCC_LO
    }
    /// SOP2 `s_or_b32 exec_lo, exec_lo, s<s>`.
    const fn s_or_exec(s: u32) -> u32 {
        0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
    }
    /// SOPP `s_cbranch_execz` `skip` dwords ahead of the next instruction.
    const fn s_cbranch_execz(skip: u32) -> u32 {
        0xBF80_0000 | 8 << 16 | skip
    }

    /// SOPP `s_barrier`.
    const S_BARRIER: u32 = 0xBF8A_0000;
    /// SOP1 `s_and_saveexec_b64 s[sdst:sdst+1], vcc`.
    const fn s_and_saveexec_vcc64(sdst: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x24 << 8 | VCC_LO
    }
    /// SOP2 `s_or_b64 exec, exec, s[s:s+1]`.
    const fn s_or_exec64(s: u32) -> u32 {
        0x8000_0000 | 0x11 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
    }

    /// Available D3D12 hosts (hardware and WARP) whose wave ops support `width` lanes.
    fn wave_hosts(width: u32) -> Vec<(&'static str, Host)> {
        let mut out = Vec::new();
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let Ok(host) = device(warp) else { continue };
            let mut opts1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
            // SAFETY: plain feature query with a valid out pointer.
            let ok = unsafe {
                host.device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS1,
                    (&raw mut opts1).cast(),
                    size_of_val(&opts1) as u32,
                )
            }
            .is_ok();
            if ok && opts1.WaveOps.as_bool() && opts1.WaveLaneCountMin <= width && opts1.WaveLaneCountMax >= width {
                out.push((label, host));
            }
        }
        out
    }

    /// The heap handles (`(sampler, nonuniform)`) that translating `body` (a wave64 program
    /// with `wave64`) in a group of `threads` as `emit` does makes, and how many branches it
    /// took wave-wide. `host_wave32`: on a host whose widest wave is 32 lanes.
    fn translated(body: &[u32], threads: u32, wave64: bool, host_wave32: bool) -> (Vec<(bool, bool)>, usize) {
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        super::super::WIDENED.set(0);
        let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
        build_cs_with(body, false, [threads, 1, 1], wave64, true);
        lower::TEST_HOST_WAVE32.set(was);
        let handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
        assert!(!handles.is_empty(), "no heap handle made");
        (handles, super::super::WIDENED.get())
    }

    /// [`translated`] for a wave32 program in a group of 32 threads.
    fn handles_of(body: &[u32]) -> (Vec<(bool, bool)>, usize) {
        translated(body, 32, false, false)
    }

    fn all_uniform(handles: &[(bool, bool)]) -> bool {
        handles.iter().all(|&(_, nonuniform)| !nonuniform)
    }

    fn all_non_uniform(handles: &[(bool, bool)]) -> bool {
        handles.iter().all(|&(_, nonuniform)| nonuniform)
    }

    /// A descriptor loaded again in a region that lanes skip on their own (`s_and_saveexec`
    /// of a per-lane compare, `s_cbranch_execz`), used after the join: a phi of two edges,
    /// the skip's and the region's.
    fn per_lane_skip() -> Vec<u32> {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec(20));
        body
    }

    /// [`per_lane_skip`] in wave64 form (`s_and_saveexec_b64`, `s_or_b64 exec`).
    fn per_lane_skip64() -> Vec<u32> {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec64(20));
        body
    }

    /// [`per_lane_skip`]: the descriptor phi joins the skip's edge and the region's. On the
    /// console the region's scalar load runs once for the wave; the lowering asks for the skip
    /// to be the wave's, the retry takes that one branch wave-wide, and the joined descriptor
    /// is the wave's one, a uniform handle.
    #[test]
    fn a_descriptor_joined_from_two_edges_after_a_per_lane_skip_takes_the_skip_wave_wide() {
        let (handles, widened) = handles_of(&per_lane_skip());
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// Per-lane skips one inside the other, each loading the descriptor: both taken
    /// wave-wide, uniform.
    #[test]
    fn a_descriptor_joined_after_nested_per_lane_skips_takes_both_wave_wide() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(8)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([v_cmp_eq_v0(1), s_and_saveexec_vcc(21), s_cbranch_execz(2)]);
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([s_or_exec(21), s_or_exec(20)]);
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 2, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave32 program on a wave32 host in a group of one wave: the console wave is the
    /// host's, the skip is taken wave-wide.
    #[test]
    fn a_wave32_join_on_a_wave32_host_takes_the_skip_wave_wide() {
        let (handles, widened) = translated(&per_lane_skip(), 32, false, true);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave64 program on a host of 64-lane waves in a group of one wave: the console wave is
    /// the host's, the skip is taken wave-wide.
    #[test]
    fn a_wave64_join_on_a_wave64_host_takes_the_skip_wave_wide() {
        let (handles, widened) = translated(&per_lane_skip64(), 64, true, false);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// The same joins in groups of several console waves (four of 32 lanes, on either host;
    /// two of 64 on a wave64 host): each wave would take the skip on its own, so it is not
    /// taken wave-wide. Each lane keeps its own descriptor (non-uniform), nothing is asked of
    /// the retry, and the program is still translated.
    #[test]
    fn a_join_in_a_group_of_several_waves_falls_back_to_non_uniform() {
        for (body, threads, wave64, host_wave32) in [
            (per_lane_skip(), 128, false, true),
            (per_lane_skip(), 128, false, false),
            (per_lane_skip64(), 128, true, false),
        ] {
            let (handles, widened) = baseline(|| translated(&body, threads, wave64, host_wave32));
            let case = format!("{threads} threads, wave64 {wave64}, wave32 host {host_wave32}");
            assert_eq!(widened, 0, "{case}: {handles:?}");
            assert!(all_non_uniform(&handles), "{case}: {handles:?}");
        }
    }

    /// [`per_lane_skip`] with a group barrier (`s_barrier`) in the skipped region, in a group of
    /// four waves: taking the skip wave-wide would leave the barrier to the waves with a lane
    /// in the region, and the group would wait for the others forever. Not widened: each
    /// lane's own descriptor, non-uniform, and still a translation.
    #[test]
    fn a_join_after_a_skip_holding_a_group_barrier_in_several_waves_falls_back_to_non_uniform() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(3)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([S_BARRIER, s_or_exec(20)]);
        for host_wave32 in [true, false] {
            let (handles, widened) = baseline(|| translated(&body, 128, false, host_wave32));
            assert_eq!(widened, 0, "wave32 host {host_wave32}: {handles:?}");
            assert!(all_non_uniform(&handles), "wave32 host {host_wave32}: {handles:?}");
        }
    }

    /// A panic inside [`lower::with_split_joins`] (caught, as a compile worker does) leaves the
    /// setting it found: the next program on the thread is widened again, and inside an outer
    /// `with_split_joins` it stays per-lane.
    #[test]
    fn a_panic_inside_with_split_joins_restores_the_setting_before() {
        let caught = std::panic::catch_unwind(|| lower::with_split_joins(|| panic!("a lowering that panics")));
        assert!(caught.is_err());
        let (handles, widened) = handles_of(&per_lane_skip());
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
        lower::with_split_joins(|| {
            let caught = std::panic::catch_unwind(|| lower::with_split_joins(|| panic!("a lowering that panics")));
            assert!(caught.is_err());
            let (handles, widened) = baseline(|| handles_of(&per_lane_skip()));
            assert_eq!(widened, 0, "{handles:?}");
            assert!(all_non_uniform(&handles), "{handles:?}");
        });
    }

    /// A console mesh program of one wave of 32 lanes with a raw buffer view in its table (user
    /// data 0, so `s8` after the 8 system SGPRs: [`HwStage::user_sgpr`]): `s[12:15]` holds the
    /// view's descriptor, the lane's number is in `v0`, then `body` runs and every lane stores
    /// `v0` through `s[12:15]`. It exports nothing. Translated as `emit` does, and validated
    /// where `dxil.dll` is. The heap handles it made.
    fn mesh_handles_of(body: &[u32]) -> Vec<(bool, bool)> {
        let handles = mesh_translated(body).1;
        assert!(!handles.is_empty(), "no heap handle made");
        handles
    }

    /// [`mesh_handles_of`]'s program, translated, and the heap handles it made.
    fn mesh_translated(body: &[u32]) -> (HostShader, Vec<(bool, bool)>) {
        let mut words = vec![s_mov_b32(9, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(12, 8));
        // v_mbcnt_lo_u32_b32 v0, -1, 0
        words.extend([0xD765_0000, 193 | 128 << 9]);
        words.extend_from_slice(body);
        words.extend_from_slice(&buffer_store_dword(0, 12, 0));
        words.push(S_ENDPGM);
        let native = NativeProgram {
            stage: HwStage::Ms,
            wave64: false,
            vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            }],
            io: StageIo::Ms(crate::native::MeshIo {
                outputs: Vec::new(),
                clip_cntl: 0,
                threads: 32,
                max_vertices: 3,
                max_primitives: 1,
                topology: 2,
                lds_bytes: 0,
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        super::super::WIDENED.set(0);
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        assert_eq!(shader.stage, HwStage::Ms);
        assert_eq!(super::super::WIDENED.get(), 0, "a mesh program is not widened");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        let handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
        (shader, handles)
    }

    /// [`per_lane_skip`] in a mesh program (the descriptor `s[12:15]`, loaded again in the
    /// region from the table at `s[8:9]`): only compute programs take a skip wave-wide, so each
    /// lane keeps its own descriptor (non-uniform) and the mesh program still translates.
    #[test]
    fn a_descriptor_joined_after_a_per_lane_skip_in_a_mesh_program_is_non_uniform() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(12, 8));
        body.push(s_or_exec(20));
        let handles = baseline(|| mesh_handles_of(&body));
        assert!(all_non_uniform(&handles), "{handles:?}");
    }

    /// The control for [`a_descriptor_joined_after_a_per_lane_skip_in_a_mesh_program_is_non_uniform`]:
    /// the same mesh program without the skip makes a uniform handle.
    #[test]
    fn a_descriptor_loaded_once_in_a_mesh_program_is_uniform() {
        let handles = mesh_handles_of(&[]);
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave64 program on a wave32 host, in a group of one console wave and of two: each
    /// console wave is two host waves, and such programs go through the forms of their own
    /// (`emit_forms`), so the skip is not taken wave-wide. Each lane keeps its own descriptor
    /// (non-uniform), nothing is asked of the retry, and the program is still translated.
    #[test]
    fn a_wave64_join_split_across_wave32_halves_falls_back_to_non_uniform() {
        for threads in [64, 128] {
            let (handles, widened) = baseline(|| translated(&per_lane_skip64(), threads, true, true));
            assert_eq!(widened, 0, "{threads} threads: {handles:?}");
            assert!(all_non_uniform(&handles), "{threads} threads: {handles:?}");
        }
    }

    /// [`per_lane_skip`] where the skip is not taken wave-wide (the form after the retry
    /// failed): each lane's own descriptor, a non-uniform handle, and still a translation.
    #[test]
    fn a_descriptor_joined_after_a_skip_left_per_lane_falls_back_to_non_uniform() {
        let (handles, widened) = baseline(|| lower::with_split_joins(|| handles_of(&per_lane_skip())));
        assert_eq!(widened, 0, "{handles:?}");
        assert!(all_non_uniform(&handles), "{handles:?}");
    }

    /// The same join after a branch on SCC of a scalar compare: the whole wave goes one way;
    /// uniform, nothing asked.
    #[test]
    fn a_descriptor_joined_after_a_scalar_branch_stays_uniform() {
        let mut body = vec![
            // s_cmp_eq_u32 s0, 0
            0xBF00_0000 | 0x06 << 16 | 128 << 8,
            // s_cbranch_scc0 over the load
            0xBF80_0000 | 4 << 16 | 2,
        ];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 0, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// [`per_lane_skip`] with another scalar the region writes (`s12`) read past the join: with
    /// the skip the wave's, every lane holds the wave's `s12` as on the console; uniform.
    #[test]
    fn a_descriptor_joined_beside_another_escaping_scalar_is_uniform_once_the_skip_is_the_waves() {
        let mut body = vec![s_mov_b32(12, 128), v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(3)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([s_mov_b32(12, 133), s_or_exec(20), vop1(0x001, 0, sgpr(12))]);
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// [`per_lane_skip`] taken by `s_cbranch_execnz` (the region runs only when no lane is left
    /// in the mask): wave-wide too, uniform.
    #[test]
    fn a_descriptor_joined_after_an_execnz_skip_is_uniform_once_the_skip_is_the_waves() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), 0xBF80_0000 | 9 << 16 | 2];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec(20));
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// `f` (translations) with `VICTORYX_EXACT_OPT` off: the fallback tests above load the same
    /// table entry again in the skipped region, which the exact rewrite of such joins
    /// (`Lower::one_entry_index`) makes uniform. Off, they show the fallback itself, as before it.
    fn baseline<T>(f: impl FnOnce() -> T) -> T {
        super::super::with_exact_opt(false, f)
    }

    /// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], byte_off` (soffset = null).
    const fn s_load_dwordx4_off(dst: u8, base: u8, byte_off: u32) -> [u32; 2] {
        let [w0, w1] = s_load_dwordx4(dst, base);
        [w0, w1 | (byte_off & 0x1F_FFFF)]
    }

    /// [`translated`] of a wave32 program with a second raw buffer view in its table, at table
    /// byte 32, for a region that loads that entry.
    fn translated_two_entries(body: &[u32], threads: u32) -> (Vec<(bool, bool)>, usize) {
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        super::super::WIDENED.set(0);
        let was = lower::TEST_HOST_WAVE32.replace(Some(false));
        build_cs_full(body, false, test_cs_io([threads, 1, 1]), false, true, Some((8, ResourceType::Uav)), 0, |_| {});
        lower::TEST_HOST_WAVE32.set(was);
        let handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
        assert!(!handles.is_empty(), "no heap handle made");
        (handles, super::super::WIDENED.get())
    }

    /// With `VICTORYX_EXACT_OPT` on, each join the fallback tests above leave per lane (a
    /// region that loads the same table entry again: in a group of several waves, around a
    /// group barrier, a wave64 program split into wave32 halves, a mesh program, a retry that
    /// failed) gives a uniform handle and asks nothing of the retry: every lane's index is
    /// the host list's word for that one entry, whatever path it came by.
    #[test]
    fn a_join_of_one_table_entry_left_per_lane_is_uniform_with_exact_opt() {
        super::super::with_exact_opt(true, || {
            for (body, threads, wave64, host_wave32) in [
                (per_lane_skip(), 128, false, true),
                (per_lane_skip(), 128, false, false),
                (per_lane_skip64(), 128, true, false),
                (per_lane_skip64(), 64, true, true),
                (per_lane_skip64(), 128, true, true),
            ] {
                let (handles, widened) = translated(&body, threads, wave64, host_wave32);
                let case = format!("{threads} threads, wave64 {wave64}, wave32 host {host_wave32}");
                assert_eq!(widened, 0, "{case}: {handles:?}");
                assert!(all_uniform(&handles), "{case}: {handles:?}");
            }
            let mut barrier = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(3)];
            barrier.extend_from_slice(&s_load_dwordx4(8, 4));
            barrier.extend([S_BARRIER, s_or_exec(20)]);
            let (handles, widened) = translated(&barrier, 128, false, true);
            assert_eq!(widened, 0, "barrier: {handles:?}");
            assert!(all_uniform(&handles), "barrier: {handles:?}");
            let (handles, widened) = lower::with_split_joins(|| handles_of(&per_lane_skip()));
            assert_eq!(widened, 0, "split joins: {handles:?}");
            assert!(all_uniform(&handles), "split joins: {handles:?}");
            let mut mesh = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
            mesh.extend_from_slice(&s_load_dwordx4(12, 8));
            mesh.push(s_or_exec(20));
            assert!(all_uniform(&mesh_handles_of(&mesh)), "mesh");
        });
    }

    /// Where the rewrite applies and the retry can take the skip wave-wide (one wave, not an
    /// AMD host), the retry is still asked for and taken as without it: the rewrite only
    /// replaces the index of the join it is left with.
    #[test]
    fn a_join_of_one_table_entry_still_takes_the_skip_wave_wide() {
        for on in [false, true] {
            let (handles, widened) = super::super::with_exact_opt(on, || handles_of(&per_lane_skip()));
            assert_eq!(widened, 1, "exact opt {on}: {handles:?}");
            assert!(all_uniform(&handles), "exact opt {on}: {handles:?}");
        }
    }

    /// Negative: the region loads the table's other entry (byte 32), so the join picks between
    /// two views and each lane keeps its own: non-uniform with the switch on too.
    #[test]
    fn a_join_of_two_table_entries_stays_non_uniform_with_exact_opt() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4_off(8, 4, 32));
        body.push(s_or_exec(20));
        for threads in [32, 128] {
            let (handles, widened) = super::super::with_exact_opt(true, || {
                lower::with_split_joins(|| translated_two_entries(&body, threads))
            });
            assert_eq!(widened, 0, "{threads} threads: {handles:?}");
            assert!(all_non_uniform(&handles), "{threads} threads: {handles:?}");
        }
    }

    /// Negative: the region loads the entry at an offset the code computes (`s13`, the first
    /// lane's id, `v_readfirstlane_b32`), which may be another entry, so the join stays
    /// non-uniform with the switch on.
    #[test]
    fn a_join_with_a_computed_table_offset_stays_non_uniform_with_exact_opt() {
        // v_readfirstlane_b32 s13, v0
        let mut body = vec![vop1(0x002, 13, vgpr(0)), v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4_at(8, 4, 13));
        body.push(s_or_exec(20));
        let (handles, widened) = super::super::with_exact_opt(true, || {
            lower::with_split_joins(|| translated_two_entries(&body, 128))
        });
        assert_eq!(widened, 0, "{handles:?}");
        assert!(all_non_uniform(&handles), "{handles:?}");
    }

    /// A one-group console compute program of 32 threads (wave32) with two raw buffer views in
    /// its table, at table bytes 0 and 32 (`s4` the table, `s0..s3` root constants): `s[8:11]`
    /// holds the first view's descriptor, then `body` runs. Translated as `emit` does, and
    /// validated where `dxil.dll` is.
    fn build_two_view_cs(body: &[u32]) -> HostShader {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.extend_from_slice(body);
        words.push(S_ENDPGM);
        let used = |at: u32| UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: at,
            lower_bound: at / 8,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        };
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
            ],
            used: vec![used(0), used(8)],
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [32, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        // (as `emit` translates it, its retries included)
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    /// A device as [`device`] makes it, with the debug layer and GPU-based validation on when
    /// `VICTORYX_TEST_GBV` is set: then an error if either cannot be turned on or the device has no
    /// info queue (no debug layer on it), rather than a device without them.
    fn checked_device(warp: bool) -> Result<Host, String> {
        let gbv = std::env::var_os("VICTORYX_TEST_GBV").is_some();
        if gbv {
            // SAFETY: a plain D3D12 call with a valid out pointer, before any device is made.
            unsafe {
                let mut debug: Option<ID3D12Debug1> = None;
                D3D12GetDebugInterface(&mut debug)
                    .map_err(|e| format!("VICTORYX_TEST_GBV: no debug interface: {}", e.message()))?;
                let d = debug.ok_or("VICTORYX_TEST_GBV: no ID3D12Debug1 for GPU-based validation")?;
                d.EnableDebugLayer();
                d.SetEnableGPUBasedValidation(true);
            }
        }
        let host = device(warp)?;
        if gbv {
            host.device
                .cast::<ID3D12InfoQueue>()
                .map_err(|e| format!("VICTORYX_TEST_GBV: the device has no info queue: {}", e.message()))?;
        }
        Ok(host)
    }

    /// Forgets the debug layer's stored messages on `host`'s device.
    fn clear_debug_messages(host: &Host) {
        if let Ok(queue) = host.device.cast::<ID3D12InfoQueue>() {
            // SAFETY: a plain call on a live info queue.
            unsafe { queue.ClearStoredMessages() };
        }
    }

    /// The debug layer's stored messages on `host`'s device (none without it), each with its
    /// severity (`D3D12_MESSAGE_SEVERITY`: 0 corruption, 1 error, 2 warning, 3 info, 4 message).
    /// An error if the device has no info queue (no debug layer).
    fn debug_messages(host: &Host) -> Result<Vec<(i32, String)>, String> {
        let queue = host.device.cast::<ID3D12InfoQueue>().map_err(|e| format!("no info queue: {}", e.message()))?;
        let mut out = Vec::new();
        // SAFETY: the message is read into a buffer of the length the queue reports.
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut len = 0usize;
                let _ = queue.GetMessage(i, None, &mut len);
                let mut buffer = vec![0u64; len.div_ceil(8)];
                let m = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(m), &mut len).is_ok() {
                    let m = &*m;
                    let b = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength.saturating_sub(1));
                    out.push((m.Severity.0, String::from_utf8_lossy(b).into_owned()));
                }
            }
        }
        Ok(out)
    }

    /// Runs `shader` (from [`build_two_view_cs`]) as one group of 32 threads on `host`, the
    /// table's first view the raw buffer view of bytes 0..256 of a buffer (heap slot 0), the
    /// second that of bytes 256..512 (slot 1); the table's list (t252) names them. The buffer's
    /// 128 dwords after the run.
    fn run_two_views(host: &Host, shader: &HostShader) -> Result<Vec<u32>, String> {
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        // SAFETY: D3D12 calls on live objects with valid descriptions; the list's resources
        // outlive its execution (waited for below).
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(|e| e.to_string())?;
            let target = buffer(device, 512, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let zeros = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back = buffer(device, 512, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 3,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            // (the root signature indexes the sampler heap too: one must be bound)
            let samplers: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            let gpu = heap.GetGPUDescriptorHandleForHeapStart();
            for k in 0..2u64 {
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 64 * k,
                            NumElements: 64,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + k as usize * step };
                device.CreateUnorderedAccessView(&target, None, Some(&uav), at);
            }
            // the table's list: the descriptor at table byte b is the view at the slot in dword b / 32
            let lists = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            lists.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
            p.cast::<u32>().add(1).write(1);
            lists.Unmap(0, None);
            let lists_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: 64,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            device.CreateShaderResourceView(
                &lists,
                Some(&lists_srv),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + 2 * step },
            );
            let lists_srv_gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + (2 * step) as u64 };
            list.SetDescriptorHeaps(&[Some(heap.clone()), Some(samplers.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    1 if slot == super::super::SLOT_TABLES => {
                        list.SetComputeRootDescriptorTable(param, lists_srv_gpu);
                    }
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    2 if slot < 64 => {
                        list.SetComputeRootDescriptorTable(param, gpu);
                    }
                    _ => {
                        let b = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                        list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        scratch.push(b);
                    }
                }
            }
            let mut next_param = 1 + views.len() as u32;
            let (own_tables, _) = shader.table_srv_split();
            for _ in own_tables {
                list.SetComputeRootDescriptorTable(next_param, lists_srv_gpu);
                next_param += 1;
            }
            if shader.bundle_range().is_some() {
                list.SetComputeRootDescriptorTable(next_param, lists_srv_gpu);
                next_param += 1;
            }
            next_param += shader.promoted_samplers.len() as u32;
            if !shader.promoted_table_uavs.is_empty() {
                list.SetComputeRootDescriptorTable(next_param, gpu);
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            let mut ud = vec![0u32; dwords];
            for u in &shader.user_data {
                ud[u.index as usize] = match (u.root, u.slot) {
                    (RootType::Constants, 0) | (RootType::Table, 1) => 0,
                    (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                    (RootType::Other(crate::emit::USER_PROMOTED_SRV_SHIFTS), 0) => 0,
                    other => return Err(format!("unexpected user data {other:?}")),
                };
            }
            list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[transition(&target, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(&back, 0, &target, 0, 512);
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatch did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            let out = std::slice::from_raw_parts(p.cast::<u32>(), 128).to_vec();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    /// Lanes 0..7 of a wave of 32 load the table's second descriptor in a region the others
    /// skip (`s_and_saveexec` of `v_cmp_gt_u32 8, v0`, `s_cbranch_execz`), and after the join
    /// every lane stores 1 at byte `4 * (lane + 1)` through `s[8:11]`. On the console the
    /// region's scalar load runs once for the wave, so every lane stores through the second
    /// view. Per backend (hardware, WARP): the view each lane stored through. With
    /// `VICTORYX_TEST_GBV` (the debug layer and GPU-based validation) the hardware backend must run
    /// and the debug layer must report no corruption, error or warning; WARP may refuse the
    /// console's wave size.
    #[test]
    fn lanes_that_skipped_a_region_store_through_the_descriptor_it_loaded() {
        let gbv = std::env::var_os("VICTORYX_TEST_GBV").is_some();
        const VCC_LO: u32 = 106;
        const EXEC_LO: u32 = 126;
        let body = [
            // v_cmp_gt_u32 vcc_lo, 8, v0
            0x7C00_0000 | 0xC4 << 17 | (128 + 8),
            // s_mov_b32 s13, 32
            s_mov_b32(13, 128 + 32),
            // s_and_saveexec_b32 s20, vcc_lo
            0xBE80_0000 | 20 << 16 | 0x3C << 8 | VCC_LO,
            // s_cbranch_execz over the load
            0xBF80_0000 | 8 << 16 | 2,
            // s_load_dwordx4 s[8:11], s[4:5], s13 (the table's second descriptor)
            s_load_dwordx4_at(8, 4, 13)[0],
            s_load_dwordx4_at(8, 4, 13)[1],
            // s_or_b32 exec_lo, exec_lo, s20
            0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | 20 << 8 | EXEC_LO,
            // v_lshlrev_b32 v1, 2, v0; v_add_nc_u32 v1, 4, v1; v_mov_b32 v2, 1
            0x1A << 25 | 1 << 17 | (128 + 2), // (vsrc1 v0: 0 in bits 9..17)
            0x25 << 25 | 1 << 17 | 1 << 9 | (128 + 4),
            vop1(0x001, 2, 128 + 1),
            // buffer_store_dword v2, v1, s[8:11], 0 offen
            0x38 << 26 | 0x1C << 18 | 1 << 12,
            0x80 << 24 | (8 >> 2) << 16 | 2 << 8 | 1,
        ];
        let shader = build_two_view_cs(&body);
        let mut wrong = Vec::new();
        let mut ran = Vec::new();
        let mut skipped = Vec::new();
        for (backend, warp) in [("hardware", false), ("WARP", true)] {
            let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
            let host = match checked_device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("{backend}: no device: {e}");
                    skipped.push(format!("{backend}: no device: {e}"));
                    continue;
                }
            };
            // (what the debug layer said of making the device, such as CheckFeatureSupport being
            // superseded under the Agility SDK, is not this program's)
            clear_debug_messages(&host);
            // (WARP's waves are not of 32 lanes: a pipeline that keeps the console's wave of 32
            // is refused there)
            if let Err(e) = host.compute_pipeline(&shader) {
                eprintln!("{backend}: no pipeline: {e}");
                skipped.push(format!("{backend}: no pipeline: {e}"));
                continue;
            }
            let got = run_two_views(&host, &shader);
            let messages = match debug_messages(&host) {
                Ok(messages) => messages,
                Err(e) if gbv => panic!("{backend}: VICTORYX_TEST_GBV: {e}"),
                Err(_) => Vec::new(),
            };
            for (severity, m) in messages {
                eprintln!("{backend} debug layer ({severity}): {m}");
                if gbv && severity <= 2 {
                    wrong.push(format!("{backend}: debug layer message of severity {severity}: {m}"));
                }
            }
            ran.push(backend);
            let words = match got {
                Ok(words) => words,
                Err(e) => panic!("{backend}: {e}"),
            };
            let by: Vec<char> = (0..32)
                .map(|lane| match (words[lane + 1], words[64 + lane + 1]) {
                    (0, 1) => 'B',
                    (1, 0) => 'A',
                    (0, 0) => '-',
                    _ => '?',
                })
                .collect();
            let by: String = by.into_iter().collect();
            eprintln!("{backend}: lanes 0..31 stored through {by}");
            if by != "B".repeat(32) {
                wrong.push(format!("{backend}: a lane that skipped the region stored through another view: {by}"));
            }
        }
        if gbv {
            assert!(ran.contains(&"hardware"), "VICTORYX_TEST_GBV: the hardware backend did not run ({})", skipped.join("; "));
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// On WARP only (a made-up program on the card is what the differential test avoids):
    /// lanes 0..7 load the table's first entry again in a region the others skip, the skip
    /// left per lane as on an AMD host ([`lower::with_split_joins`]), then every lane stores 1
    /// at byte `4 * (lane + 1)` through `s[8:11]`. The translation with `VICTORYX_EXACT_OPT`
    /// (a uniform handle, `Lower::one_entry_index`) writes the same 128 dwords as the one
    /// without it (each lane's own index, non-uniform): every lane through the first view.
    #[test]
    fn a_join_of_one_table_entry_stores_the_same_with_exact_opt_on_warp() {
        const VCC_LO: u32 = 106;
        const EXEC_LO: u32 = 126;
        let mut body = vec![
            // v_cmp_gt_u32 vcc_lo, 8, v0
            0x7C00_0000 | 0xC4 << 17 | (128 + 8),
            // s_and_saveexec_b32 s20, vcc_lo
            0xBE80_0000 | 20 << 16 | 0x3C << 8 | VCC_LO,
            // s_cbranch_execz over the load
            0xBF80_0000 | 8 << 16 | 2,
        ];
        // s_load_dwordx4 s[8:11], s[4:5], 0 (the table's first descriptor, again)
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([
            // s_or_b32 exec_lo, exec_lo, s20
            0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | 20 << 8 | EXEC_LO,
            // v_lshlrev_b32 v1, 2, v0; v_add_nc_u32 v1, 4, v1; v_mov_b32 v2, 1
            0x1A << 25 | 1 << 17 | (128 + 2),
            0x25 << 25 | 1 << 17 | 1 << 9 | (128 + 4),
            vop1(0x001, 2, 128 + 1),
            // buffer_store_dword v2, v1, s[8:11], 0 offen
            0x38 << 26 | 0x1C << 18 | 1 << 12,
            0x80 << 24 | (8 >> 2) << 16 | 2 << 8 | 1,
        ]);
        let build = |on: bool| {
            super::super::with_exact_opt(on, || {
                super::super::with_undeclared_wave_size(|| lower::with_split_joins(|| build_two_view_cs(&body)))
            })
        };
        let (off, on) = (build(false), build(true));
        assert_ne!(off.dxil, on.dxil, "the rewrite did not apply");
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let host = match device(true) {
            Ok(host) => host,
            Err(e) => {
                eprintln!("WARP: no device: {e}");
                return;
            }
        };
        let a = run_two_views(&host, &off).expect("WARP run without the switch");
        let b = run_two_views(&host, &on).expect("WARP run with the switch");
        assert_eq!(a, b);
        let mut want = vec![0u32; 128];
        want[1..33].fill(1);
        assert_eq!(a, want, "every lane stores through the first view");
    }

    // ---- Clamps to literal bounds (`Lower::literal_clamp`, `VICTORYX_EXACT_OPT`) ----

    /// VOP3 `v_med3_f32 v0, src0, src1, src2`, with the literal a source 255 reads.
    fn med3_body(src: [u16; 3], literal: Option<u32>) -> Vec<u32> {
        let [a, b, c] = src.map(|s| u32::from(s) & 0x1FF);
        let mut body = vec![0x35 << 26 | 0x157 << 16, a | b << 9 | c << 18];
        body.extend(literal);
        body
    }

    /// `s_cmp_eq_u32 s1, 0` then `s_cselect_b32 s12, k1, k2`: `s12` is one of two inline
    /// constants by root constant 1, as a console program picks one of two literals.
    fn choice_then(k1: u8, k2: u8, mut med3: Vec<u32>) -> Vec<u32> {
        let mut body = vec![
            0xBF00_0000 | 6 << 16 | 128 << 8 | 1,
            0x8000_0000 | 10 << 23 | 12 << 16 | u32::from(k2) << 8 | u32::from(k1),
        ];
        body.append(&mut med3);
        body
    }

    const V1: u16 = 257;
    const V2: u16 = 258;
    const S12: u16 = 12;
    // Inline constants (0, 0.5, 1.0, -1.0, 2.0, -4.0) and the literal.
    const K0: u16 = 128;
    const KHALF: u16 = 240;
    const K1: u16 = 242;
    const KM1: u16 = 243;
    const K2: u16 = 244;
    const KM4: u16 = 247;
    const LIT: u16 = 255;

    /// Clamps the rewrite takes: bounds whose every value is a normal or infinite constant
    /// (literals, inline constants, a choice of two), in a fixed order, in every operand
    /// position.
    fn clamps_taken() -> Vec<(&'static str, Vec<u32>)> {
        vec![
            ("x, 1e-4 (literal), 1.0", med3_body([V1, LIT, K1], Some(1e-4f32.to_bits()))),
            ("x, -1.0, 1.0", med3_body([V1, KM1, K1], None)),
            ("1.0, x, -1.0", med3_body([K1, V1, KM1], None)),
            ("0.5, 7.5 (literal), x", med3_body([KHALF, LIT, V1], Some(7.5f32.to_bits()))),
            ("-Inf (literal), x, 2.0", med3_body([LIT, V1, K2], Some(f32::NEG_INFINITY.to_bits()))),
            ("x, 2.0, +Inf (literal)", med3_body([V1, K2, LIT], Some(f32::INFINITY.to_bits()))),
            ("s12 in {-1, -2}, x, 2.0", choice_then(243, 245, med3_body([S12, V1, K2], None))),
        ]
    }

    /// Clamps left to the general form: a bound that may be ±0, a denormal or NaN, bounds in
    /// no fixed order, and one constant only.
    fn clamps_left() -> Vec<(&'static str, Vec<u32>)> {
        vec![
            ("x, 0, 65408", med3_body([V1, K0, LIT], Some(65408f32.to_bits()))),
            ("x, -0.0, 1.0", med3_body([V1, LIT, K1], Some(0x8000_0000))),
            ("x, denormal, 1.0", med3_body([V1, LIT, K1], Some(1))),
            ("x, NaN, 1.0", med3_body([V1, LIT, K1], Some(0x7FC0_0000))),
            ("x, sNaN, 1.0", med3_body([V1, LIT, K1], Some(0x7F80_0001))),
            ("s12 in {-1, 4}, x, 2.0", choice_then(243, 246, med3_body([S12, V1, K2], None))),
            ("s12 in {-1, 0}, x, 2.0", choice_then(243, 128, med3_body([S12, V1, K2], None))),
            ("x, y, 1.0", med3_body([V1, V2, K1], None)),
            ("x, y, -4.0", med3_body([V1, V2, KM4], None)),
        ]
    }

    /// `body` translated with `VICTORYX_EXACT_OPT` `on`, for an AMD host or not, and the
    /// `dx.op` calls the lowering made.
    /// Without the exact integer range rewrites on both sides (`TEST_NO_EXACT_RANGES`): the
    /// whole DXIL then differs by the float rewrites alone.
    fn clamp_translated(body: &[u32], on: bool, amd: bool) -> (HostShader, Vec<String>) {
        use super::super::shader::TEST_NO_EXACT_RANGES;
        let was = lower::TEST_HOST_AMD.replace(Some(amd));
        let ranges = TEST_NO_EXACT_RANGES.replace(true);
        let r = super::super::with_exact_opt(on, || super::super::shader::recording(|| build_valu_cs(body)));
        TEST_NO_EXACT_RANGES.set(ranges);
        lower::TEST_HOST_AMD.set(was);
        r
    }

    fn fmin_fmax(ops: &[String]) -> usize {
        ops.iter().filter(|o| *o == "binary.f32").count()
    }

    /// With `VICTORYX_EXACT_OPT`, a console clamp to literal bounds is `FMin(hi, FMax(lo, x))`,
    /// 2 operations on any host (no bound is ±0, so `max_min` adds no zero fixup); without
    /// it, the general form's 5 FMin/FMax.
    #[test]
    fn clamps_to_literal_bounds_take_two_operations_with_exact_opt() {
        for amd in [true, false] {
            for (name, body) in clamps_taken() {
                let (off, off_ops) = clamp_translated(&body, false, amd);
                let (on, on_ops) = clamp_translated(&body, true, amd);
                assert_eq!(fmin_fmax(&off_ops), 5, "{name} (amd {amd}), off: {off_ops:?}");
                assert_eq!(fmin_fmax(&on_ops), 2, "{name} (amd {amd}), on: {on_ops:?}");
                assert!(on.dxil.len() < off.dxil.len(), "{name} (amd {amd}): no smaller");
            }
        }
    }

    /// Negative cases: what the rewrite must not take keeps the general form, the same DXIL
    /// with the switch on as off; and a fast-FP translation is left as it was.
    #[test]
    fn clamps_the_rewrite_cannot_prove_keep_the_general_form() {
        for amd in [true, false] {
            for (name, body) in clamps_left() {
                let (off, off_ops) = clamp_translated(&body, false, amd);
                let (on, on_ops) = clamp_translated(&body, true, amd);
                assert_eq!(fmin_fmax(&on_ops), 5, "{name} (amd {amd}): {on_ops:?}");
                assert_eq!(fmin_fmax(&off_ops), 5, "{name} (amd {amd}): {off_ops:?}");
                assert_eq!(on.dxil, off.dxil, "{name} (amd {amd}): the DXIL changed");
            }
        }
        let fast = lower::TEST_AMD_FAST_FP.replace(Some(true));
        for (name, body) in clamps_taken() {
            let (off, _) = clamp_translated(&body, false, true);
            let (on, ops) = clamp_translated(&body, true, true);
            assert_eq!(fmin_fmax(&ops), 5, "{name}, fast-FP: {ops:?}");
            assert_eq!(on.dxil, off.dxil, "{name}, fast-FP: the DXIL changed");
        }
        lower::TEST_AMD_FAST_FP.set(fast);
    }

    /// VOP2 `v_max_f32` (0x10) or `v_min_f32` (0x0F) `v0, literal, v1`.
    fn max_min_body(op: u32, literal: u32) -> Vec<u32> {
        vec![op << 25 | 1 << 9 | 255, literal]
    }

    /// `max_min` on a host other than AMD's: a literal that is never ±0 drops the zero fixup
    /// with the switch; a zero literal keeps it. On an AMD host there is no fixup either way.
    #[test]
    fn max_min_with_a_nonzero_literal_drops_the_zero_fixup_with_exact_opt() {
        for op in [0x10, 0x0F] {
            for (literal, drops) in [(0.5f32.to_bits(), true), (1, true), (0x7FC0_0000, true), (0, false), (0x8000_0000, false)] {
                let body = max_min_body(op, literal);
                let (off, _) = clamp_translated(&body, false, false);
                let (on, _) = clamp_translated(&body, true, false);
                assert_eq!(on.dxil.len() < off.dxil.len(), drops, "op {op:#x}, literal {literal:#x}");
                if !drops {
                    assert_eq!(on.dxil, off.dxil, "op {op:#x}, literal {literal:#x}");
                }
                let (off, _) = clamp_translated(&body, false, true);
                let (on, _) = clamp_translated(&body, true, true);
                assert_eq!(on.dxil, off.dxil, "AMD, op {op:#x}, literal {literal:#x}");
            }
        }
    }

    /// The `x` the clamp tests run: zeros, denormals, the bounds and their neighbours,
    /// infinities, quiet and signalling NaNs of both signs and several payloads.
    fn clamp_inputs() -> Vec<u32> {
        let mut xs = vec![
            0x0000_0000, 0x8000_0000, 0x0000_0001, 0x8000_0001, 0x007F_FFFF, 0x807F_FFFF,
            0x0080_0000, 0x8080_0000, 0x7F7F_FFFF, 0xFF7F_FFFF, 0x7F80_0000, 0xFF80_0000,
            0x7FC0_0000, 0xFFC0_0000, 0x7F80_0001, 0xFF80_0001, 0x7FBF_FFFF, 0x7FC1_2345,
            0xFFFF_FFFF,
        ];
        for k in [1e-5f32, 1e-4, 0.5, 1.0, 2.0, 4.0, 7.5, 65408.0, 3.0e38] {
            for v in [k, -k] {
                xs.extend([v.to_bits(), v.next_up().to_bits(), v.next_down().to_bits()]);
            }
        }
        xs
    }

    /// The clamps' and `max_min`'s rewrites store the same bits as the general forms, run on
    /// WARP (a made-up program on the card is what the differential test avoids), for every
    /// input of [`clamp_inputs`], both choices of a picked bound, and translations for an
    /// AMD host and for another.
    #[test]
    fn clamps_and_max_min_store_the_same_with_exact_opt_on_warp() {
        let mut cases = Vec::new();
        for x in clamp_inputs() {
            for pick in [0, 1] {
                cases.push([x, pick, 0, 0]);
            }
        }
        let mut programs: Vec<(String, Vec<u32>)> =
            clamps_taken().into_iter().map(|(n, b)| (n.to_owned(), b)).collect();
        for op in [0x10, 0x0F] {
            for literal in [0.5f32.to_bits(), (-2.0f32).to_bits(), 1, 0x7FC0_0000] {
                programs.push((format!("max/min {op:#x} literal {literal:#x}"), max_min_body(op, literal)));
            }
        }
        let built: Vec<_> = programs
            .iter()
            .flat_map(|(name, body)| {
                [true, false].map(|amd| {
                    let (off, _) = clamp_translated(body, false, amd);
                    let (on, _) = clamp_translated(body, true, amd);
                    (format!("{name} (amd {amd})"), off, on)
                })
            })
            .collect();
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let host = match device(true) {
            Ok(host) => host,
            Err(e) => {
                eprintln!("WARP: no device: {e}");
                return;
            }
        };
        for (name, off, on) in &built {
            let a = run(&host, off, &cases, None).unwrap_or_else(|e| panic!("{name}, off: {e}"));
            let b = run(&host, on, &cases, None).unwrap_or_else(|e| panic!("{name}, on: {e}"));
            for ((case, a), b) in cases.iter().zip(&a).zip(&b) {
                assert_eq!(a, b, "{name}: x = {:#010x}, pick {}: {a:#010x} off, {b:#010x} on", case[0], case[1]);
            }
        }
        // And the clamp is the clamp (a NaN gives the lower bound): `x, -1.0, 1.0`.
        let (_, _, on) = built.iter().find(|b| b.0 == "x, -1.0, 1.0 (amd true)").expect("built");
        let got = run(&host, on, &cases, None).expect("run");
        for (case, got) in cases.iter().zip(got) {
            let x = f32::from_bits(case[0]);
            if x.is_subnormal() {
                continue;
            }
            let want = if x.is_nan() || x < -1.0 { (-1.0f32).to_bits() } else if x > 1.0 { 1.0f32.to_bits() } else { case[0] };
            assert_eq!(got, want, "med3({x:e}, -1, 1) = {got:#010x}");
        }
    }

    /// MUBUF `buffer_atomic_add` (0x32) or `buffer_atomic_cmpswap` (0x31)
    /// `vdata, vaddr, s[srsrc:srsrc+3], 0 [idxen]`, returning the memory's
    /// value with `glc`.
    const fn buffer_atomic(op: u8, vdata: u8, vaddr: u8, srsrc: u8, idxen: bool, glc: bool) -> [u32; 2] {
        let [w0, w1] = mubuf(op, vdata, vaddr, srsrc, idxen, 0);
        [w0 | (glc as u32) << 14, w1]
    }

    /// A buffer atomic (`op`) through a view picked from the heap, at
    /// element 1 of the slot in root constant 3, or at byte 0 of the
    /// table's raw view (`heap` false): the `dx.op` calls and handles it
    /// emits.
    fn atomic_ops(op: u8, heap: bool) -> Vec<String> {
        // s7 = 0 (the heap's high dword), v5 = 1 (the element), v0 = 7, v1 = 3.
        let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 129), vop1(0x001, 0, 135), vop1(0x001, 1, 131)];
        let srsrc = if heap {
            body.extend(s_load_dwordx4_at(12, 6, 3));
            12
        } else {
            8
        };
        body.extend(buffer_atomic(op, 0, 5, srsrc, heap, true));
        let (_, ops) = super::super::shader::recording(|| build_cs(&body, heap));
        ops
    }

    fn after<'a>(ops: &'a [String], handle: &str) -> Vec<&'a str> {
        let at = ops.iter().position(|o| o == handle).unwrap_or_else(|| panic!("no {handle} in {ops:?}"));
        ops[at + 1..].iter().map(String::as_str).collect()
    }

    /// An atomic through a view the program picks from the heap is a typed
    /// one at the element where the host's table marks the slot's view as
    /// one of a 32-bit integer format (a typed view on the host, unsigned
    /// or signed as the table says), raw
    /// elsewhere; one through the table's view stays raw alone.
    #[test]
    fn heap_atomics_go_typed_through_integer_views_and_raw_elsewhere() {
        for (op, name) in [(0x32, "atomicBinOp.i32"), (0x31, "atomicCompareExchange.i32")] {
            let ops = atomic_ops(op, true);
            for handle in ["handle 0x100a 0x105", "handle 0x100a 0x104"] {
                let typed = after(&ops, handle);
                assert_eq!(typed.iter().find(|o| o.starts_with("atomic")), Some(&name), "{handle}: {ops:?}");
            }
            assert_eq!(ops.iter().filter(|o| *o == name).count(), 3, "two typed and a raw {name}: {ops:?}");
            assert!(ops.iter().any(|o| o == "handle 0x100b 0x0"), "the raw handle: {ops:?}");

            let ops = atomic_ops(op, false);
            assert!(!ops.iter().any(|o| o.starts_with("handle 0x100a")), "no typed handle: {ops:?}");
            assert_eq!(ops.iter().filter(|o| *o == name).count(), 1, "{ops:?}");
        }
    }

    #[test]
    fn dynamic_heap_vector_reads_translate_with_stride_guard() {
        for op in [0x08, 0x0a, 0x0c, 0x0d, 0x0e] {
            let mut body = vec![s_mov_b32(7, 0x80)];
            body.extend(s_load_dwordx4_at(12, 6, 3));
            body.extend(mubuf(op, 0, 0, 12, false, 0));
            let (_shader, ops) = super::super::shader::recording(|| build_cs(&body, true));
            assert!(ops.iter().any(|o| o == "rawBufferLoad.f32"), "op {op:x}: {ops:?}");
        }
    }

    /// SMEM `s_buffer_load_dwordx4 s[dst:dst+3], s[srsrc:srsrc+3], 0` (soffset = null).
    const fn s_buffer_load_dwordx4(dst: u8, srsrc: u8) -> [u32; 2] {
        [0x3D << 26 | 0x0A << 18 | (dst as u32) << 6 | (srsrc as u32 >> 1), 125 << 25]
    }

    /// Programs that pick buffers from the view heap by computed index
    /// (`BatchCullMeshlets` pattern: `s_load_dwordx4` from `ResourceHeap` then
    /// `s_buffer_load_dwordx4`) must:
    /// - emit 4 scalar `rawBufferLoad.f32` calls when `view_shift` is active
    ///   (no multi-dword wrap past 2^32 missing `shift`),
    /// - return 0 without faulting when `SLOT_STRIDES[slot] == 0` and the slot
    ///   holds a live 2D Texture `T#` (on AMD RDNA, reading a `T#` as a `V#`
    ///   interprets `T#.WORD0 = texture_va >> 8` as a base address and faults),
    /// - read the CBV when `SLOT_STRIDES[slot] == VIEW_CONSTANT`,
    /// - read the raw buffer SRV when `SLOT_STRIDES[slot] & VIEW_STRIDE_BITS != 0`.
    #[test]
    fn smem_heap_load_skips_live_texture_and_reads_cbv_and_raw_buffer() {
        use super::super::{SLOT_STRIDES, VIEW_CONSTANT};

        // s7 = 0 (heap high dword), s[12:15] = heap[s3], s[16:19] = s_buffer_load_dwordx4(s[12:15], 0),
        // v0 = s16 (stored by build_cs epilogue into output slot 0).
        let mut body = vec![s_mov_b32(7, 0x80)];
        body.extend(s_load_dwordx4_at(12, 6, 3));
        body.extend(s_buffer_load_dwordx4(16, 12));
        body.push(vop1(0x001, 0, sgpr(16)));

        let (shader, ops) = super::super::shader::recording(|| build_cs(&body, true));
        // ResourceHeap always reads SLOT_SHIFTS (`shift.is_some()`), so s_buffer_load_dwordx4
        // must emit 4 scalar rawBufferLoad.f32 calls (plus 2 for SLOT_STRIDES/SLOT_SHIFTS).
        let raw_loads = ops.iter().filter(|o| o.as_str() == "rawBufferLoad.f32").count();
        assert!(raw_loads >= 6, "expected scalarized rawBufferLoad.f32 on shifted ResourceHeap: {ops:?}");

        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(host) = Host::new() else {
            return;
        };
        let (root, pso) = host.compute_pipeline(&shader).expect("compute_pipeline");
        let device = &host.device;
        // SAFETY: valid D3D12 objects, all kept alive until GPU fence completes.
        let results = unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("CreateCommandQueue");
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("CreateCommandAllocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).expect("CreateCommandList");

            let target = buffer(device, 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let back = buffer(device, 256, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let zeros = buffer(device, 1 << 16, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            zeros.Map(0, None, Some(&mut p)).expect("map zeros");
            std::ptr::write_bytes(p.cast::<u8>(), 0, 1 << 16);
            zeros.Unmap(0, None);

            // Live 2D Texture (`T#`) for slot 1.
            let tex_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let tex_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 256,
                Height: 256,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                ..Default::default()
            };
            let mut tex: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &tex_props,
                    D3D12_HEAP_FLAG_NONE,
                    &tex_desc,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    None,
                    &mut tex,
                )
                .expect("CreateCommittedResource tex");
            let tex = tex.expect("tex");

            // CBV buffer for slot 2 (0xCAFE_BABE) and Raw SRV buffer for slot 3 (0xDEAD_BEEF).
            let cbv_buf = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            cbv_buf.Map(0, None, Some(&mut p)).expect("map cbv");
            std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
            p.cast::<u32>().write(0xCAFE_BABE);
            cbv_buf.Unmap(0, None);

            let raw_buf = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            raw_buf.Map(0, None, Some(&mut p)).expect("map raw");
            std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
            p.cast::<u32>().write(0xDEAD_BEEF);
            raw_buf.Unmap(0, None);

            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 16,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .expect("CreateDescriptorHeap");
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            let out_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: 64,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            device.CreateUnorderedAccessView(&target, None, Some(&out_uav), cpu);

            // Slot 1: live Texture2D SRV (T#), SLOT_STRIDES[1] = 0.
            let tex_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                },
            };
            device.CreateShaderResourceView(
                &tex,
                Some(&tex_srv),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + step },
            );

            // Slot 2: CBV, SLOT_STRIDES[2] = VIEW_CONSTANT.
            let cbv_desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
                BufferLocation: cbv_buf.GetGPUVirtualAddress(),
                SizeInBytes: 256,
            };
            device.CreateConstantBufferView(Some(&cbv_desc), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + 2 * step });

            // Slot 3: Raw Buffer SRV, SLOT_STRIDES[3] = 16.
            let raw_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: 64,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            device.CreateShaderResourceView(
                &raw_buf,
                Some(&raw_srv),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + 3 * step },
            );

            let strides = buffer(device, 1 << 16, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            strides.Map(0, None, Some(&mut p)).expect("map strides");
            std::ptr::write_bytes(p.cast::<u8>(), 0, 1 << 16);
            p.cast::<u32>().add(1).write(0); // live texture T#
            p.cast::<u32>().add(2).write(VIEW_CONSTANT); // CBV
            p.cast::<u32>().add(3).write(16); // raw buffer SRV
            strides.Unmap(0, None);

            let gpu = heap.GetGPUDescriptorHandleForHeapStart();
            let zeros_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: (1 << 16) / 4,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            device.CreateShaderResourceView(
                &zeros,
                Some(&zeros_srv),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + 15 * step },
            );
            let zeros_srv_gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + (15 * step) as u64 };
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    1 if slot == super::super::SLOT_TABLES => {
                        list.SetComputeRootDescriptorTable(param, zeros_srv_gpu);
                    }
                    1 if slot == SLOT_STRIDES => {
                        list.SetComputeRootShaderResourceView(param, strides.GetGPUVirtualAddress())
                    }
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    2 if slot < 64 => {
                        list.SetComputeRootDescriptorTable(param, gpu);
                    }
                    _ => list.SetComputeRootUnorderedAccessView(param, zero_va),
                }
            }
            let mut next_param = 1 + views.len() as u32;
            let (own_tables, _) = shader.table_srv_split();
            for _ in own_tables {
                list.SetComputeRootDescriptorTable(next_param, zeros_srv_gpu);
                next_param += 1;
            }
            if shader.bundle_range().is_some() {
                list.SetComputeRootDescriptorTable(next_param, zeros_srv_gpu);
                next_param += 1;
            }
            next_param += shader.promoted_samplers.len() as u32;
            if !shader.promoted_table_uavs.is_empty() {
                list.SetComputeRootDescriptorTable(next_param, gpu);
            }

            let dwords = shader.user_data_dwords().max(1) as usize;
            let cases = [[0u32, 0, 0, 32 * 1], [0, 0, 0, 32 * 2], [0, 0, 0, 32 * 3]];
            for (i, case) in cases.iter().enumerate() {
                let mut ud = vec![0u32; dwords];
                for u in &shader.user_data {
                    ud[u.index as usize] = match (u.root, u.slot) {
                        (RootType::Constants, 0) => case[u.dword as usize],
                        (RootType::Table, 1) | (RootType::ResourceHeap, 2) => 0,
                        (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                        (RootType::Other(crate::emit::USER_PROMOTED_SRV_SHIFTS), 0) => 0,
                        other => panic!("unexpected user data {other:?}"),
                    };
                }
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&back, 4 * i as u64, &target, 0, 4);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            list.Close().expect("Close");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("cast"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("CreateFence");
            queue.Signal(&fence, 1).expect("Signal");
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    panic!("device removed (T#-as-V# page fault regression!): {e}");
                }
                std::thread::yield_now();
            }
            back.Map(0, None, Some(&mut p)).expect("map back");
            let out = std::slice::from_raw_parts(p.cast::<u32>(), 3).to_vec();
            back.Unmap(0, None);
            out
        };

        assert_eq!(results[0], 0, "live Texture2D T# slot (stride == 0) must return 0 without faulting");
        assert_eq!(results[1], 0xCAFE_BABE, "CBV slot (VIEW_CONSTANT) must return CBV payload");
        assert_eq!(results[2], 0xDEAD_BEEF, "Raw buffer SRV slot (stride == 16) must return buffer payload");
    }

    #[test]
    fn global_float_atomic_batch_preserves_bits_and_shrinks_cfg() {
        // v[1:2] = page zero, v3 = initial bits, v4 = operand. Alternate
        // min/max with one repeated address to exercise source ordering (LarpCity #6235).
        let build = |separate: bool, wave64: bool| {
            let mut body = Vec::new();
            for off in [4, 8, 12, 16] {
                body.extend(buffer_store_dword(3, 8, off));
            }
            body.push((0x17Fu32 << 23) | (10 << 16)); // s_barrier
            for (op, off, src) in [(63, 4, 4), (64, 8, 4), (63, 12, 4), (64, 16, 4), (64, 12, 3)] {
                if separate {
                    body.push(vop1(0x001, 4, sgpr(3))); // reload v4 between operations
                }
                body.extend([(0x37 << 26) | (op << 18) | (2 << 14) | off, (125 << 16) | (src << 8) | 1]);
            }
            let mut counts = (0, 0);
            let (shader, ops) = super::super::shader::recording(|| {
                build_cs_full(&body, false, test_cs_io([1, 1, 1]), wave64, false, None, 0, |l| counts = l.blocks_and_phis)
            });
            let sites = ops.iter().filter(|op| *op == "atomicCompareExchange.i32").count();
            assert_eq!(sites, if separate { 5 } else { 1 });
            (shader, counts)
        };
        let values = [
            0, 0x80000000, 0x40400000, 0xc0000000, 0x7f800000,
            0xff800000, 1, 0x80000001, 0x7fc01234, 0xff801234,
        ];
        let cases: Vec<_> = values
            .into_iter()
            .flat_map(|a| values.into_iter().map(move |b| [0, 0, a, b]))
            .collect();
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for wave64 in [false, true] {
            let (single, before) = build(true, wave64);
            let (batch, after) = build(false, wave64);
            assert!(after.0 < before.0 && after.1 < before.1, "{before:?} -> {after:?}");

            let mut ran = 0;
            for (label, warp) in [("hardware", false), ("warp", true)] {
                let Ok(host) = device(warp) else { continue };
                let expected = run_words(&host, &single, &cases, None, 5).expect(label);
                let actual = run_words(&host, &batch, &cases, None, 5).expect(label);
                for ((case, a), b) in cases.iter().zip(expected.chunks_exact(5)).zip(actual.chunks_exact(5)) {
                    assert_eq!(&a[1..], &b[1..], "{label} wave64={wave64} {case:x?}");
                    if case[2..] == [0x40400000, 0xc0000000] {
                        assert_eq!(&b[1..], &[case[3], case[2], case[2], case[2]]);
                    }
                }
                ran += 1;
            }
            assert!(ran > 0, "neither hardware D3D12 nor WARP ran");
        }
    }

    // --- larp#5590: v_dot4_i32_i8 & v_dot4c_i32_i8 ---

    /// The console's integer dot product of four signed bytes: `acc` plus the
    /// products of the bytes of `a` and `b`, wrapping at 32 bits.
    fn dot4_i8_reference(a: u32, b: u32, acc: u32) -> u32 {
        let byte = |x: u32, i: u32| i32::from((x >> (8 * i)) as u8 as i8);
        (0..4).fold(acc as i32, |s, i| s.wrapping_add(byte(a, i) * byte(b, i))) as u32
    }

    #[test]
    fn integer_dot4_adds_signed_byte_products_with_wraparound() {
        let dot4c = build_valu_cs(&[vop1(0x001, 0, vgpr(3)), 0x1A00_0501]);
        let dot4 = build_valu_cs(&[0xCC16_4000, 0x1C0E_0501]);
        let swapped = build_valu_cs(&[0xCC16_5000, 0x0C0E_0501]);
        let low_twice = build_valu_cs(&[0xCC16_4000, 0x0C0E_0501]);
        let cases: &[[u32; 4]] = &[
            [0x0102_0304, 0x0506_0708, 10, 0],
            [0x80FF_7F01, 0x80FF_7F01, 0, 0],
            [0x7F7F_7F7F, 0x7F7F_7F7F, 0x7FFF_FFFF, 0],
            [0x8080_8080, 0x7F7F_7F7F, 5, 0],
            [0x12F3_C47A, 0xE5D6_0B91, 0xFFFF_FF00, 0],
            [0x8080_8080, 0x8080_8080, 0, 0],
            [0x8080_8080, 0x8080_8080, 0x7FFF_FFFF, 0],
            [0x8000_0080, 0x80FF_8001, 0xFFFF_0000, 0],
        ];
        let shaders: [(&str, &HostShader, fn(u32) -> u32); 4] = [
            ("v_dot4c_i32_i8", &dot4c, |b| b),
            ("v_dot4_i32_i8", &dot4, |b| b),
            ("v_dot4_i32_i8 swapped", &swapped, |b| b.rotate_left(16)),
            ("v_dot4_i32_i8 low twice", &low_twice, |b| b & 0xFFFF | b << 16),
        ];
        for (label, shader, src1) in shaders {
            run_cases(shader, cases, |backend, [a, b, acc, _], got| {
                let want = dot4_i8_reference(a, src1(b), acc);
                assert_eq!(
                    got, want,
                    "{backend}: {label}({a:#010x}, {b:#010x}, {acc:#010x}) = {got:#010x}, want {want:#010x}",
                );
            });
        }
    }

    // --- larp#4114: EXECZ scalar joins & entry barrier participation ---

    #[test]
    fn entry_barrier_then_scalar_join_is_not_a_loop() {
        let words = [
            v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(1),
            S_BARRIER, s_or_exec64(20), s_mov_b32(16, 129), v_cmp_eq_v0(32),
            s_and_saveexec_vcc64(20), s_cbranch_execz(1), s_mov_b32(16, 130),
            s_or_exec64(20), vop1(1, 0, 16),
        ];
        let code = words.iter().copied().chain([S_ENDPGM]).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
        let p = ir::build(&code, true, 8).unwrap();
        let mut rewritten = ir::reconverge_entry_barrier(&p).unwrap();
        let st = structure::structure(&rewritten).unwrap();
        let wide = lower::escaping_execz_branches(&rewritten, &st);
        assert_eq!(wide.len(), 1);
        assert!(!lower::unsafe_scalar_widening(&rewritten, &wide));
        let end = rewritten.blocks.iter_mut().find(|b| b.exit == ir::Exit::End).unwrap();
        end.exit = ir::Exit::Jump(0);
        assert!(lower::unsafe_scalar_widening(&rewritten, &wide));
        for wave32 in [true, false] {
            let was = lower::TEST_HOST_WAVE32.replace(Some(wave32));
            build_cs_with(&words, false, [128, 1, 1], true, true);
            lower::TEST_HOST_WAVE32.set(was);
        }
    }

    #[test]
    fn non_entry_scalar_join_cannot_widen_over_a_group_barrier() {
        let words = [
            s_mov_b32(16, 129), 0xbf06_8000, 0xbf84_0001, vop1(1, 2, 128),
            v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(2),
            s_mov_b32(16, 130), S_BARRIER, s_or_exec64(20), vop1(1, 5, 16), S_ENDPGM,
        ];
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 8,
            layout: vec![],
            used: vec![],
            io: StageIo::Cs(ComputeIo { threads: [128, 1, 1], rsrc2: 1 << 15 }),
            code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
        };
        let p = ir::build(&native.code, true, 8).unwrap();
        assert!(ir::reconverge_entry_barrier(&p).is_none());
        let st = structure::structure(&p).unwrap();
        let wide = lower::escaping_execz_branches(&p, &st);
        assert_eq!(wide.len(), 1);
        assert!(!wide.contains(&0));
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        for host_wave32 in [true, false] {
            let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
            let result = super::super::emit(&c, &native, &p, &st, &io, &res);
            lower::TEST_HOST_WAVE32.set(was);
            assert!(
                matches!(result, Err(crate::ShaderError::Unsupported { what: "a wave-wide EXECZ branch can bypass a group barrier", .. })),
                "host_wave32={host_wave32}: {:?}",
                result.err()
            );
        }
    }

    #[test]
    fn single_guard_scalar_and_barrier_preserve_both_wave_decisions() {
        let body = [
            s_mov_b32(16, 129), v_cmp_eq_v0(32), s_and_saveexec_vcc64(20), s_cbranch_execz(2),
            s_mov_b32(16, 130), S_BARRIER, s_or_exec64(20), vop1(1, 0, 16),
        ];
        for host_wave32 in [true, false] {
            super::super::WIDENED.set(0);
            let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
            let shader = build_cs_with(&body, false, [128, 1, 1], true, true);
            lower::TEST_HOST_WAVE32.set(was);
            assert_eq!(shader.promoted_table_uavs.len(), 1);
            assert_eq!(super::super::WIDENED.get(), 2, "host_wave32={host_wave32}");
        }
    }

    #[test]
    fn execz_scalar_and_group_barrier_readback() {
        let _lock = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for width in [32, 64] {
            let hosts = wave_hosts(width);
            if hosts.is_empty() {
                eprintln!("EXECZ readback skipped: no D3D12 adapter supporting wave{width}");
                continue;
            }
            let previous = lower::TEST_HOST_WAVE32.replace(Some(width == 32));
            for (adapter, host) in hosts {
                for (selected, barrier) in [0, 32, 64, 255].into_iter().flat_map(|lane| [(lane, false), (lane, true)]) {
                    let compare = if selected == 255 { 0x7d84_00c1 } else { v_cmp_eq_v0(selected) };
                    let mut words = vec![
                        s_mov_b32(16, 129), compare, s_and_saveexec_vcc64(20),
                        s_cbranch_execz(1 + u32::from(barrier)), s_mov_b32(16, 130),
                    ];
                    if barrier {
                        words.push(S_BARRIER);
                    }
                    words.extend([s_or_exec64(20), vop1(1, 5, 16), 0x340c_0082]);
                    let mut store = mubuf(0x1c, 5, 6, 8, false, 4);
                    store[0] |= 1 << 12;
                    words.extend(store);
                    let shader = build_cs_with(&words, false, [128, 1, 1], true, true);
                    let result = run_words(&host, &shader, &[[0; 4]], None, 129).unwrap();
                    for lane in 0..128 {
                        assert_eq!(
                            result[lane + 1],
                            if lane as u32 / 64 == selected / 64 { 2 } else { 1 },
                            "{adapter} {width} selected {selected} barrier {barrier} lane {lane}"
                        );
                    }
                }
                let mut body = vec![
                    0x340c_0082, 0x3a0e_00c0, 0x340e_0e82, 0xd834_0000, 0x0000_0006, 0x360a_0081, 0x7d84_0a80,
                    s_and_saveexec_vcc64(20), s_cbranch_execz(1), S_BARRIER, s_or_exec64(20), 0xd8d8_0000, 0x0500_0007, 0xbf8c_c07f,
                ];
                let mut store = mubuf(0x1c, 5, 6, 8, false, 4);
                store[0] |= 1 << 12;
                body.extend(store);
                let mut compute = test_cs_io([128, 1, 1]);
                compute.rsrc2 |= 1 << 15; // 128 LDS dwords for the cross-wave exchange
                let shader = build_cs_full(&body, false, compute, true, true, None, 0, |_| {});
                let result = run_words(&host, &shader, &[[0; 4]], None, 129).unwrap();
                for lane in 0..128 {
                    assert_eq!(result[lane + 1], (lane ^ 64) as u32, "{adapter} {width} lane {lane}");
                }
                eprintln!("EXECZ scalar and group barrier readbacks passed: {adapter}, wave{width} target");
            }
            lower::TEST_HOST_WAVE32.set(previous);
        }
    }

    // --- larp#3458: DirectConstant promotion ---

    const fn smem(op: u8, dst: u8, base: u8, offset: u32, soffset: u8) -> [u32; 2] {
        [0x3D << 26 | (op as u32) << 18 | (dst as u32) << 6 | (base as u32 >> 1), (soffset as u32) << 25 | (offset & 0x1F_FFFF)]
    }
    const S_LOAD_DWORDX4: u8 = 0x02;
    const S_BUFFER_LOAD_DWORD: u8 = 0x08;
    const S_BUFFER_LOAD_DWORDX4: u8 = 0x0A;
    const NO_SOFFSET: u8 = 125;

    fn constants_cs(body: &[u32]) -> (HostShader, usize) {
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        let shader = build_cs_full(body, false, test_cs_io([1, 1, 1]), false, true, Some((8, ResourceType::Cbv)), 0, |_| {});
        (shader, super::super::shader::HEAP_HANDLES.with(|h| h.take()).len())
    }

    fn root_dwords(s: &HostShader) -> u32 {
        let srvs: u32 = s.root_srvs.iter().map(|&r| if r == super::super::SLOT_TABLES { 1 } else { 2 }).sum();
        s.user_data_dwords() + srvs + 2 * (s.root_cbvs.len() + s.root_uavs.len()) as u32
    }

    #[test]
    fn a_constant_view_read_at_fixed_offsets_is_a_root_srv_of_its_own() {
        use super::super::{DirectConstant, PROMOTED_CBV_BASE, SLOT_DIRECT_BASE};
        let mut body = smem(S_LOAD_DWORDX4, 12, 4, 32, NO_SOFFSET).to_vec();
        body.extend(smem(S_BUFFER_LOAD_DWORDX4, 16, 12, 16, NO_SOFFSET));
        body.push(vop1(0x001, 0, sgpr(17)));
        // With promoted bindings enabled (default), static table CBVs promote to native root CBVs
        // (`b128+` in `ROOT_CBV_SPACE`) and the output UAV promotes to a table UAV (`u0`, space2).
        let (promoted, promoted_handles) = constants_cs(&body);
        assert!(promoted.direct_constants.is_empty());
        assert_eq!(promoted.promoted_cbvs, [(PROMOTED_CBV_BASE, 1, 1)]);
        assert!(promoted.root_cbvs.contains(&PROMOTED_CBV_BASE), "{:?}", promoted.root_cbvs);
        assert_eq!(promoted.promoted_table_uavs.len(), 1);
        assert_eq!(promoted_handles, 0, "both CBV and output UAV promoted out of heap");
        // With promoted bindings disabled (`VICTORYX_PROMOTE_BINDINGS=0`), legacy `direct_constants` apply.
        lower::with_promote_cbvs_disabled(|| {
            let (shader, handles) = constants_cs(&body);
            assert_eq!(
                shader.direct_constants,
                [DirectConstant { root_slot: SLOT_DIRECT_BASE, table_param: 1, entry: 1, end: 32 }]
            );
            assert!(shader.root_srvs.contains(&SLOT_DIRECT_BASE), "{:?}", shader.root_srvs);
            assert_eq!(handles, 1, "the stored-to view's heap handle alone");
            let (lists, handles) = lower::with_lists(|| constants_cs(&body));
            assert!(lists.direct_constants.is_empty() && !lists.root_srvs.contains(&SLOT_DIRECT_BASE));
            assert_eq!(handles, 2);
            let (quad, handles) = lower::with_quad_mask(|| constants_cs(&body));
            assert!(quad.direct_constants.is_empty() && !quad.root_srvs.contains(&SLOT_DIRECT_BASE));
            assert_eq!(handles, 2);
        });
    }

    #[test]
    fn a_constant_view_read_otherwise_stays_in_the_lists() {
        lower::with_promote_cbvs_disabled(|| {
            let load = smem(S_LOAD_DWORDX4, 12, 4, 32, NO_SOFFSET);
            let computed = [&load[..], &smem(S_BUFFER_LOAD_DWORDX4, 16, 12, 0, 0), &[vop1(0x001, 0, sgpr(17))]].concat();
            let as_buffer = [&load[..], &smem(S_BUFFER_LOAD_DWORDX4, 16, 12, 16, NO_SOFFSET), &mubuf(0x0C, 0, 0, 12, false, 0)].concat();
            let picked = [
                &load[..],
                &smem(S_BUFFER_LOAD_DWORDX4, 16, 12, 16, NO_SOFFSET),
                &[0x8000_0000 | 0x1E << 23 | 7 << 16 | 133 << 8],
                &smem(S_LOAD_DWORDX4, 20, 4, 0, 7),
                &smem(S_BUFFER_LOAD_DWORD, 24, 20, 0, NO_SOFFSET),
                &[vop1(0x001, 0, sgpr(24))],
            ]
            .concat();
            for (what, body) in [("computed", computed), ("as a buffer", as_buffer), ("picked", picked)] {
                let (shader, handles) = constants_cs(&body);
                assert!(shader.direct_constants.is_empty(), "{what}: {:?}", shader.direct_constants);
                assert!(!shader.root_srvs.iter().any(|&s| super::super::is_direct_constant_slot(s)), "{what}");
                assert!(handles >= 2, "{what}: the view's heap handle too");
            }
        });
    }

    #[test]
    fn a_root_srv_view_found_read_otherwise_goes_back_to_the_lists() {
        lower::with_promote_cbvs_disabled(|| {
            let mut body = smem(S_LOAD_DWORDX4, 12, 4, 32, NO_SOFFSET).to_vec();
            body.extend(smem(S_BUFFER_LOAD_DWORDX4, 16, 12, 16, NO_SOFFSET));
            body.extend(mubuf(0x0C, 0, 0, 12, false, 0));
            lower::direct::FORCED_DIRECT.set(Some(((1, 1), 32, 1)));
            let (shader, handles) = constants_cs(&body);
            assert_eq!(lower::direct::FORCED_DIRECT.take(), None, "taken");
            assert!(shader.direct_constants.is_empty(), "{:?}", shader.direct_constants);
            assert!(!shader.root_srvs.iter().any(|&s| super::super::is_direct_constant_slot(s)));
            assert!(handles >= 2);
        });
    }

    #[test]
    fn root_srvs_of_constant_views_keep_within_the_stages_budget() {
        lower::with_promote_cbvs_disabled(|| {
            let views = |table: u8| {
                let mut body = Vec::new();
                for entry in 1..=16u32 {
                    body.extend(smem(S_LOAD_DWORDX4, 16, table, 32 * entry, NO_SOFFSET));
                    for k in 0..entry.saturating_sub(13).max(1) {
                        body.extend(smem(S_BUFFER_LOAD_DWORD, 20 + k as u8, 16, 4 * k, NO_SOFFSET));
                    }
                }
                body
            };
            let order = |s: &HostShader| s.direct_constants.iter().map(|d| (d.root_slot, d.entry)).collect::<Vec<_>>();
            let (mesh, _) = mesh_translated(&views(8));
            let kept = mesh.direct_constants.len();
            assert!((3..16).contains(&kept), "{:?}", order(&mesh));
            assert!(root_dwords(&mesh) <= 30, "{} dwords: {:?}", root_dwords(&mesh), order(&mesh));
            let want: Vec<(u8, u32)> =
                [16, 15].into_iter().chain(1..).take(kept).enumerate().map(|(k, e)| (128 + k as u8, e)).collect();
            assert_eq!(order(&mesh), want);
            let compute = build_cs_full(&views(4), false, test_cs_io([1, 1, 1]), false, true, None, 0, |_| {});
            assert_eq!(compute.direct_constants.len(), 16, "{:?}", order(&compute));
            assert!(root_dwords(&compute) <= 56, "{} dwords", root_dwords(&compute));
        });
    }

    // --- larp#6131: one-wave lane pairs for group barriers in per-lane-exit loops ---

    /// A loop each lane leaves on its own. It reads a dword of group memory and adds to another
    /// one, like the slot ring of CS_Emit_Dynamic_Model_Skinned (ae0deeafe219c15c) at
    /// 0x1c00-0x1c5c. The first round skips the loop's head, and a lane leaves when the dword it
    /// read is below the one its add found.
    fn slot_ring_loop() -> Vec<u32> {
        let mut body = vec![
            vop1(0x001, 5, 128), // v_mov_b32 v5, 0
            0xBE8E_047E,         // s_mov_b64 s[14:15], exec
            0xBE8C_047E,         // s_mov_b64 s[12:13], exec
            0xBF82_0001,         // s_branch past the head
            0x87FE_0C00,         // head: s_and_b64 exec, s[0:1], s[12:13]
        ];
        body.extend([0xD8D8_0014, 0x0600_0005]); // ds_read_b32 v6, v5 offset:20
        body.extend([0xD880_0040, 0x0700_0005]); // ds_add_rtn_u32 v7, v5, v0 offset:64
        let below = 0x7C00_0000 | 0xC1 << 17 | 7 << 9 | vgpr(6) as u32;
        body.extend([
            0xBF8C_C07F,             // s_waitcnt lgkmcnt(0)
            below,                   // v_cmp_lt_u32 vcc, v6, v7
            s_and_saveexec_vcc64(0), // s_and_saveexec_b64 s[0:1], vcc
            0x8A8C_7E0C,             // s_andn2_b64 s[12:13], s[12:13], exec
            0xBF85_FFF6,             // s_cbranch_scc1 head
            0xBEFE_040E,             // s_mov_b64 exec, s[14:15]
        ]);
        body
    }

    /// [`slot_ring_loop`] in a group of 64 lanes with 68 bytes of group memory. With `emitted`,
    /// `emit` builds it and tries its forms. Without, it is lowered once.
    fn slot_ring(emitted: bool) -> HostShader {
        let body = slot_ring_loop();
        build_cs_full(&body, false, test_cs_io([64, 1, 1]), true, emitted, None, 68, |_| {})
    }

    /// [`slot_ring_loop`] in a group of one console wave on a host of 32-lane waves. Lowered once
    /// as two host waves, the loop keeps a barrier for each access inside it. `emit` takes the
    /// program as lane pairs instead, so the group is one host wave and makes no LDS meeting.
    #[test]
    fn group_memory_in_a_loop_each_lane_leaves_on_its_own_takes_lane_pairs() {
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        lower::take_loop_barriers();
        let split = slot_ring(false);
        let kept = lower::take_loop_barriers();
        let paired = slot_ring(true);
        lower::TEST_HOST_WAVE32.set(was);
        let meetings = split.lds_meetings;
        assert!(kept, "split meetings {meetings:?}");
        assert!(meetings[0] > 0, "split meetings {meetings:?}");
        assert_eq!(paired.lds_meetings, [0, 0]);
    }

    /// Through `emit` on a host of 32-lane waves, lane pairs are taken only for the shape above:
    /// a group of one console wave whose group memory accesses are in no loop each lane leaves
    /// on its own keeps the form of two host waves, which meet at its group memory accesses.
    #[test]
    fn group_memory_outside_such_a_loop_keeps_two_host_waves() {
        let straight = [
            0xD765_0005,
            126 | 128 << 9, // v_mbcnt_lo_u32_b32 v5, exec_lo, 0
            0xD766_0005,
            127 | 261 << 9, // v_mbcnt_hi_u32_b32 v5, exec_hi, v5
            0x340C_0A82,    // v_lshlrev_b32 v6, 2, v5
            0xD834_0000,
            0x0000_0506, // ds_write_b32 v6, v5
            0xD8D8_0000,
            0x0900_0006, // ds_read_b32 v9, v6
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        ];
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        let shader = build_cs_full(&straight, false, test_cs_io([64, 1, 1]), true, true, None, 256, |_| {});
        lower::TEST_HOST_WAVE32.set(was);
        assert!(shader.lds_meetings[0] > 0, "meetings {:?}", shader.lds_meetings);
    }

    /// A loop each lane leaves on its own whose test counts the lanes still going around below
    /// each lane (`v_mbcnt` of `exec`). The lowest of them leaves each round, so console lanes
    /// 0..31 are gone after 32 rounds and lanes 32..63 go around 32 more.
    fn rank_loop() -> Vec<u32> {
        let mut body = vec![
            0xBE8E_047E, // s_mov_b64 s[14:15], exec
            0xBE8C_047E, // s_mov_b64 s[12:13], exec
            0xBF82_0001, // s_branch past the head
            0x87FE_0C00, // head: s_and_b64 exec, s[0:1], s[12:13]
        ];
        body.extend([0xD765_0008, 126 | 128 << 9]); // v_mbcnt_lo_u32_b32 v8, exec_lo, 0
        body.extend([0xD766_0008, 127 | 264 << 9]); // v_mbcnt_hi_u32_b32 v8, exec_hi, v8
        let first = 0x7C00_0000 | 0xC2 << 17 | 8 << 9 | 128;
        body.extend([
            first,                   // v_cmp_eq_u32 vcc, 0, v8
            s_and_saveexec_vcc64(0), // s_and_saveexec_b64 s[0:1], vcc
            0x8A8C_7E0C,             // s_andn2_b64 s[12:13], s[12:13], exec
            0xBF85_FFF7,             // s_cbranch_scc1 head
            0xBEFE_040E,             // s_mov_b64 exec, s[14:15]
        ]);
        body
    }

    /// [`rank_loop`] in a group of one console wave on a host of 32-lane waves. Lowered once as
    /// two host waves, the halves exchange their lane masks in the loop's test behind a group
    /// barrier. `emit` takes the program as lane pairs instead.
    #[test]
    fn a_lane_count_in_a_loop_each_lane_leaves_on_its_own_takes_lane_pairs() {
        let body = rank_loop();
        let threads = [64, 1, 1];
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        lower::take_loop_barriers();
        build_cs_full(&body, false, test_cs_io(threads), true, false, None, 0, |l| {
            assert_eq!(l.wave_size, Some(32))
        });
        let kept = lower::take_loop_barriers();
        let emitted = build_cs_full(&body, false, test_cs_io(threads), true, true, None, 0, |_| {});
        lower::TEST_HOST_WAVE32.set(was);
        let native = cs_native(&body, false, test_cs_io(threads), true, None, 0);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let (paired, wave) = super::super::lane_pairs(&no_container(), &native, &p).expect("lane pairs");
        assert!(kept);
        assert_eq!(wave, Some(32));
        assert_eq!(emitted.dxil, paired.dxil);
    }

    /// [`rank_loop`] as above, with its lane pairs refused.
    #[test]
    fn a_loop_barrier_form_whose_lane_pairs_are_refused_is_refused() {
        const OTHER_MEMORY: &str = "lane pairs: a write to memory other than the thread group's";
        const PER_LANE_DESCRIPTOR: &str = "a per-lane descriptor written where some lanes may keep the old one";
        let body = rank_loop();
        let threads = [64, 1, 1];
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        lower::take_loop_barriers();
        let split = build_cs_full(&body, false, test_cs_io(threads), true, false, None, 0, |_| {});
        let kept = lower::take_loop_barriers();
        lower::TEST_HOST_WAVE32.set(was);
        assert!(kept, "the split form keeps a group barrier in the loop");
        let native = cs_native(&body, false, test_cs_io(threads), true, None, 0);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let paired = super::super::lane_pairs(&no_container(), &native, &p);
        let hash = 0x0123_4567_89ab_cdef;
        let refusal = ShaderError::Unsupported { offset: 0, what: OTHER_MEMORY };
        let descriptor = ShaderError::Unsupported { offset: 0, what: PER_LANE_DESCRIPTOR };
        for (refusal, reason) in [(refusal, OTHER_MEMORY), (descriptor, PER_LANE_DESCRIPTOR)] {
            let got = super::super::paired_or_refused(Ok(split.clone()), Some(Err(refusal)), hash, true);
            let Err(ShaderError::Unsupported { what, .. }) = &got else {
                panic!("{reason}: expected a refusal, got {:?}", got.map(|s| (s.dxil.len(), s.lds_meetings)));
            };
            for cause in ["0123456789abcdef", "a loop each lane leaves on its own", "32-lane", reason] {
                assert!(what.contains(cause), "{cause:?} not in {what:?}");
            }
        }

        let (pairs, wave) = paired.expect("lane pairs");
        assert_eq!(wave, Some(32));
        let paired = Some(Ok((pairs.clone(), wave)));
        let got = super::super::paired_or_refused(Ok(split.clone()), paired, hash, true);
        assert_eq!(got.map(|s| s.dxil), Ok(pairs.dxil.clone()));
        let wide = Some(Ok((pairs.clone(), Some(64))));
        let got = super::super::paired_or_refused(Ok(split.clone()), wide, hash, true);
        assert!(
            matches!(&got, Err(ShaderError::Unsupported { what, .. }) if what.contains("64-lane waves")),
            "a paired form of 64-lane waves: {:?}",
            got.map(|s| s.dxil.len())
        );
        let kept_form = super::super::paired_or_refused(Ok(split.clone()), None, hash, true);
        assert_eq!(kept_form, Ok(split.clone()));

        let retry = |paired| super::super::paired_or_refused(Ok(split.clone()), Some(paired), hash, false);
        let refused = ShaderError::Unsupported { offset: 0, what: OTHER_MEMORY };
        assert_eq!(
            retry(Ok((pairs.clone(), Some(32)))).map(|s| s.dxil),
            Ok(pairs.dxil.clone()),
            "a successful pairing gives the paired form"
        );
        assert_eq!(retry(Err(refused)), Ok(split.clone()), "a refused pairing");
        let wide = (split.clone(), Some(64));
        assert_eq!(retry(Ok(wide)), Ok(split.clone()), "a pairing of 64-lane waves");
    }

    /// [`rank_loop`] with the program's own `s_barrier` at the top of the loop's head.
    #[test]
    fn a_barrier_in_a_loop_each_lane_leaves_on_its_own_takes_lane_pairs() {
        let mut body = vec![
            0xBE8E_047E, // s_mov_b64 s[14:15], exec
            0xBE8C_047E, // s_mov_b64 s[12:13], exec
            0xBF82_0001, // s_branch past the head
            0x87FE_0C00, // head: s_and_b64 exec, s[0:1], s[12:13]
            0xBF8A_0000, // s_barrier
            0xBF82_0000, // s_branch to the next instruction (the barrier keeps a block of its own)
        ];
        body.extend([0xD765_0008, 126 | 128 << 9]); // v_mbcnt_lo_u32_b32 v8, exec_lo, 0
        body.extend([0xD766_0008, 127 | 264 << 9]); // v_mbcnt_hi_u32_b32 v8, exec_hi, v8
        let first = 0x7C00_0000 | 0xC2 << 17 | 8 << 9 | 128;
        body.extend([
            first,                   // v_cmp_eq_u32 vcc, 0, v8
            s_and_saveexec_vcc64(0), // s_and_saveexec_b64 s[0:1], vcc
            0x8A8C_7E0C,             // s_andn2_b64 s[12:13], s[12:13], exec
            0xBF85_FFF5,             // s_cbranch_scc1 head
            0xBEFE_040E,             // s_mov_b64 exec, s[14:15]
        ]);
        let threads = [64, 1, 1];
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        let emitted = build_cs_full(&body, false, test_cs_io(threads), true, true, None, 0, |_| {});
        lower::TEST_HOST_WAVE32.set(was);
        let native = cs_native(&body, false, test_cs_io(threads), true, None, 0);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let (paired, wave) = super::super::lane_pairs(&no_container(), &native, &p).expect("lane pairs");
        assert_eq!(wave, Some(32));
        assert_eq!(emitted.dxil, paired.dxil);
    }

    fn peer_exchange(peer: &[u32]) -> Vec<u32> {
        let mut body = Vec::new();
        body.extend([0xD765_0005, 126 | 128 << 9]); // v_mbcnt_lo_u32_b32 v5, exec_lo, 0
        body.extend([0xD766_0005, 127 | 261 << 9]); // v_mbcnt_hi_u32_b32 v5, exec_hi, v5
        let in_mask = 0x7C00_0000 | 0xC1 << 17 | 1 << 9 | vgpr(5) as u32;
        let wrong = 0x7C00_0000 | 0xC5 << 17 | 10 << 9 | vgpr(9) as u32;
        body.extend([
            0x340C_0A82, // v_lshlrev_b32 v6, 2, v5
            0x4A0E_0B02, // v_add_nc_u32 v7, v2, v5
        ]);
        body.extend_from_slice(peer);
        body.extend([
            0x4A14_1102,              // v_add_nc_u32 v10, v2, v8
            0x3410_1082,              // v_lshlrev_b32 v8, 2, v8
            in_mask,                  // v_cmp_lt_u32 vcc, v5, v1
            s_and_saveexec_vcc64(12), // s_and_saveexec_b64 s[12:13], vcc
        ]);
        body.extend([0xD834_0000, 0x0000_0706]); // ds_write_b32 v6, v7
        body.extend([0xD8D8_0000, 0x0900_0008]); // ds_read_b32 v9, v8
        body.extend([
            0xBF8C_C07F,              // s_waitcnt lgkmcnt(0)
            0xBEFE_040C,              // s_mov_b64 exec, s[12:13]
            wrong,                    // v_cmp_ne_u32 vcc, v9, v10
            0xBE90_106A,              // s_bcnt1_i32_b64 s16, vcc
            vop1(0x001, 0, sgpr(16)), // v_mov_b32 v0, s16
        ]);
        body
    }

    fn takes_waves_of(host: &Host, lanes: u32) -> bool {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        // SAFETY: a plain feature query with a valid out pointer.
        let asked = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS1,
                (&raw mut o).cast(),
                size_of_val(&o) as u32,
            )
        };
        asked.is_ok() && (o.WaveLaneCountMin..=o.WaveLaneCountMax).contains(&lanes)
    }

    fn exchange_on_waves_of_32(peer: &[u32]) {
        let body = peer_exchange(peer);
        let native = cs_native(&body, false, test_cs_io([64, 1, 1]), true, None, 256);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let (paired, wave) = super::super::lane_pairs(&no_container(), &native, &p).expect("lane pairs");
        assert_eq!(wave, Some(32));
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = paired.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let mut ran = 0usize;
        for (label, warp) in [("GPU", false), ("WARP", true)] {
            let Ok(host) = device(warp) else { continue };
            if !takes_waves_of(&host, 32) {
                continue;
            }
            let got = run(&host, &paired, &[[64, 1000, 0, 0], [64, 2000, 0, 0]], None)
                .unwrap_or_else(|e| panic!("{label}: {e}"));
            assert_eq!(got, [0, 0], "{label}: lanes that did not read their peer's write");
            ran += 1;
        }
        if ran == 0 {
            // WARP-only CI runners report WaveLaneCountMax < 32 and cannot run WaveSize(32).
            eprintln!("skipped: no backend ran waves of 32");
        }
    }

    #[test]
    fn a_masked_group_memory_write_reaches_the_other_half_before_the_next_read() {
        exchange_on_waves_of_32(&[0x3A10_0AA0]); // v_xor_b32 v8, 32, v5
    }

    #[test]
    fn a_masked_group_memory_write_reaches_a_lane_on_another_host_thread_before_the_next_read() {
        exchange_on_waves_of_32(&[
            0x4A10_0A81, // v_add_nc_u32 v8, 1, v5
            0x3610_10BF, // v_and_b32 v8, 63, v8
        ]);
    }

    #[test]
    fn wave32_compute_readfirstlane_declares_wave32_and_runs_exact_on_gpu() {
        // Console Wave32 compute shader with 64 threads (two 32-lane console waves)
        // using only `v_readfirstlane_b32 s16, v0` (no other cross-lane ops).
        // On a Wave64-capable host (AMD RX 9070 XT), it must declare WaveSize(32)
        // so lanes 0..31 receive 0 and lanes 32..63 receive 32 instead of all 64
        // lanes widening to Wave64 and receiving 0.
        let mut words = vec![
            vop1(0x002, 16, vgpr(0)), // v_readfirstlane_b32 s16, v0
            vop1(0x001, 5, sgpr(16)), // v_mov_b32 v5, s16
            0x340C_0082,              // v_lshlrev_b32 v6, 2, v0
        ];
        let mut store = mubuf(0x1C, 5, 6, 8, false, 4);
        store[0] |= 1 << 12; // offen
        words.extend(store);

        let was = lower::TEST_HOST_WAVE32.replace(Some(false));
        let shader = build_cs_full(&words, false, test_cs_io([64, 1, 1]), false, true, None, 0, |l| {
            assert_eq!(l.wave_size, Some(32), "Wave32 CS with v_readfirstlane_b32 must declare WaveSize(32)");
        });
        lower::TEST_HOST_WAVE32.set(was);

        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let mut ran = 0usize;
        for (label, warp) in [("GPU", false), ("WARP", true)] {
            let Ok(host) = device(warp) else { continue };
            if !takes_waves_of(&host, 32) {
                continue;
            }
            let result = run_words(&host, &shader, &[[0; 4]], None, 65)
                .unwrap_or_else(|e| panic!("{label}: {e}"));
            for lane in 0..64usize {
                let expected = if lane < 32 { 0 } else { 32 };
                assert_eq!(result[lane + 1], expected, "{label}: lane {lane} got {}", result[lane + 1]);
            }
            ran += 1;
        }
        if ran == 0 {
            eprintln!("skipped: no backend ran waves of 32");
        }
    }
}
