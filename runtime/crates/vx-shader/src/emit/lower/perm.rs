//! `v_perm_b32` and `v_movrels_b32` for the DXIL emitter.
//!
//! For `v_perm_b32`, each result byte is a byte of `{src0, src1}` (`src1` the low dword) picked by
//! the matching selector byte of `src2`; 8-11 repeat the sign of bytes 1 and 3 of `src1`, then of
//! `src0`; 12 is `0x00`, higher `0xFF`.
//!
//! For `v_movrels_b32`, `regs[m0]` (or `0` when `M0` names no register in `regs`) lowers as a
//! `log2(regs.len())`-deep binary select tree instead of a linear chain of compares and selects.

use super::{Attr, Bin, Lower, V, pred};

/// What one result byte of `v_perm_b32` is, for a constant selector byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Byte {
    /// Byte `j` of `src0` (`true`) or `src1` (`false`).
    Data(bool, u32),
    /// Sign of bit 15 (`false`) or bit 31 (`true`) of `src0` (`true`) or `src1` (`false`).
    Sign(bool, bool),
    Zero,
    Ones,
}

fn byte(pick: u32) -> Byte {
    match pick {
        0..=3 => Byte::Data(false, pick),
        4..=7 => Byte::Data(true, pick - 4),
        8..=11 => Byte::Sign(pick >= 10, pick % 2 == 1),
        12 => Byte::Zero,
        _ => Byte::Ones,
    }
}

impl Lower<'_> {
    /// `v_perm_b32` with selector `sel` known at translation time: result bytes coming from the
    /// same source moved by the same distance become one shift and one mask (omitted when the shift
    /// already clears every other bit), sign bytes of one source become one arithmetic shift and
    /// a mask (omitted for `0xFFFF_FFFF`), and `0xFF` bytes fold into one constant.
    pub(super) fn perm_constant(&mut self, a: V, b: V, sel: u32) -> V {
        let c = self.cur;
        // (source, left shift in bits, negative right) -> result bit mask
        let mut moves: Vec<(bool, i32, u32)> = Vec::new();
        let mut signs: Vec<(bool, bool, u32)> = Vec::new();
        let mut ones = 0u32;
        for i in 0..4u32 {
            let at = 0xFFu32 << (8 * i);
            match byte(sel >> (8 * i) & 0xFF) {
                Byte::Data(src, j) => {
                    let shift = 8 * (i as i32 - j as i32);
                    match moves.iter_mut().find(|m| m.0 == src && m.1 == shift) {
                        Some(m) => m.2 |= at,
                        None => moves.push((src, shift, at)),
                    }
                }
                Byte::Sign(src, high) => match signs.iter_mut().find(|s| s.0 == src && s.1 == high)
                {
                    Some(s) => s.2 |= at,
                    None => signs.push((src, high, at)),
                },
                Byte::Zero => {}
                Byte::Ones => ones |= at,
            }
        }
        let mut parts = Vec::new();
        for (src, shift, mask) in moves {
            let x = if src { a } else { b };
            let (x, live) = match shift {
                0 => (x, u32::MAX),
                s if s > 0 => {
                    let k = self.s.m.i32(s as u32);
                    (self.s.m.bin(c, Bin::Shl, x, k), u32::MAX << s)
                }
                s => {
                    let k = self.s.m.i32((-s) as u32);
                    (self.s.m.bin(c, Bin::LShr, x, k), u32::MAX >> -s)
                }
            };
            parts.push(if live & !mask == 0 {
                x
            } else {
                let m = self.s.m.i32(mask);
                self.s.m.bin(c, Bin::And, x, m)
            });
        }
        for (src, high, mask) in signs {
            let mut x = if src { a } else { b };
            if !high {
                let k16 = self.s.m.i32(16);
                x = self.s.m.bin(c, Bin::Shl, x, k16);
            }
            let k31 = self.s.m.i32(31);
            let x = self.s.m.bin(c, Bin::AShr, x, k31);
            parts.push(if mask == u32::MAX {
                x
            } else {
                let m = self.s.m.i32(mask);
                self.s.m.bin(c, Bin::And, x, m)
            });
        }
        if ones != 0 || parts.is_empty() {
            parts.push(self.s.m.i32(ones));
        }
        let mut r = parts[0];
        for &p in &parts[1..] {
            r = self.s.m.bin(c, Bin::Or, r, p);
        }
        r
    }

    /// `v_perm_b32` with a selector known only at run time. Selector bytes 0-15 index the 16 bytes
    /// of four dwords: `src1`, `src0`, the sign bytes (8-11) and `0xFFFF_FF00` (12 is `0x00`,
    /// 13-15 `0xFF`); a byte above 15 counts as 15. Per result byte: the selector byte, an
    /// unsigned minimum (`UMin`), a choice of dword among the four, a shift and a mask.
    pub(super) fn perm_dynamic(&mut self, a: V, b: V, sv: V) -> V {
        let c = self.cur;
        let k = |l: &mut Self, x: u32| l.s.m.i32(x);
        // The sign bytes: bit 15 then 31 of src1, then of src0.
        let mut sx = None;
        for (i, (src, high)) in [(b, false), (b, true), (a, false), (a, true)]
            .into_iter()
            .enumerate()
        {
            let mut x = src;
            if !high {
                let k16 = k(self, 16);
                x = self.s.m.bin(c, Bin::Shl, x, k16);
            }
            let k31 = k(self, 31);
            let x = self.s.m.bin(c, Bin::AShr, x, k31);
            let m = k(self, 0xFF << (8 * i));
            let x = self.s.m.bin(c, Bin::And, x, m);
            sx = Some(match sx {
                None => x,
                Some(s) => self.s.m.bin(c, Bin::Or, s, x),
            });
        }
        let sx = sx.expect("four sign bytes");
        let fixed = k(self, 0xFFFF_FF00);
        let (ff, fifteen, seven, four, three, zero) = (
            k(self, 0xFF),
            k(self, 15),
            k(self, 7),
            k(self, 4),
            k(self, 3),
            k(self, 0),
        );
        let mut r = None;
        for i in 0..4u32 {
            let mut s = sv;
            if i > 0 {
                let at = k(self, 8 * i);
                s = self.s.m.bin(c, Bin::LShr, s, at);
            }
            if i < 3 {
                s = self.s.m.bin(c, Bin::And, s, ff);
            }
            let i32t = self.s.t.i32;
            let s = self
                .s
                .op(c, "binary.i32", Attr::ReadNone, i32t, 40, &[s, fifteen]);
            let high = self.s.m.cmp(c, pred::IUGT, s, seven);
            let odd = self.s.m.bin(c, Bin::And, s, four);
            let odd = self.s.m.cmp(c, pred::NE, odd, zero);
            let low_word = self.s.m.select(c, odd, a, b);
            let high_word = self.s.m.select(c, odd, fixed, sx);
            let word = self.s.m.select(c, high, high_word, low_word);
            let n = self.s.m.bin(c, Bin::And, s, three);
            let n = self.s.m.bin(c, Bin::Shl, n, three);
            let x = self.s.m.bin(c, Bin::LShr, word, n);
            let mut x = self.s.m.bin(c, Bin::And, x, ff);
            if i > 0 {
                let at = k(self, 8 * i);
                x = self.s.m.bin(c, Bin::Shl, x, at);
            }
            r = Some(match r {
                None => x,
                Some(r) => self.s.m.bin(c, Bin::Or, r, x),
            });
        }
        r.expect("four bytes")
    }

    /// `regs[m0]`, or 0 when `M0` names no register of `regs` (`v_movrels_b32`): a tree of selects
    /// on `M0`'s bits, `log2(regs.len())` deep, rather than a linear compare-and-select chain.
    pub(super) fn indexed_read(&mut self, c: usize, m0: V, regs: Vec<V>) -> V {
        let zero = self.s.m.i32(0);
        if regs.is_empty() {
            return zero;
        }
        let levels = regs.len().next_power_of_two().trailing_zeros();
        let (mut level, one) = (regs, self.s.m.i32(1));
        for bit in 0..levels {
            let at = self.s.m.i32(bit);
            let shifted = self.s.m.bin(c, Bin::LShr, m0, at);
            let low = self.s.m.bin(c, Bin::And, shifted, one);
            let set = self.s.m.cmp(c, pred::NE, low, zero);
            level = level
                .chunks(2)
                .map(|pair| {
                    let hi = pair.get(1).copied().unwrap_or(zero);
                    self.s.m.select(c, set, hi, pair[0])
                })
                .collect();
        }
        // Past the last power of two the tree covers: no register.
        let span = self.s.m.i32(1 << levels);
        let within = self.s.m.cmp(c, pred::IULT, m0, span);
        self.s.m.select(c, within, level[0], zero)
    }
}

#[cfg(test)]
mod tests {
    use super::{Byte, byte};

    #[test]
    fn byte_classification_covers_all_selector_codes() {
        for j in 0..4u32 {
            assert_eq!(byte(j), Byte::Data(false, j));
            assert_eq!(byte(4 + j), Byte::Data(true, j));
        }
        assert_eq!(byte(8), Byte::Sign(false, false));
        assert_eq!(byte(9), Byte::Sign(false, true));
        assert_eq!(byte(10), Byte::Sign(true, false));
        assert_eq!(byte(11), Byte::Sign(true, true));
        assert_eq!(byte(12), Byte::Zero);
        for p in 13..=255u32 {
            assert_eq!(byte(p), Byte::Ones);
        }
    }

    #[cfg(windows)]
    mod gpu {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::Win32::Graphics::Dxgi::*;
        use windows::core::Interface;

        use super::super::super::super::host::Host;
        use super::super::super::super::{HostShader, validator};
        use crate::dxbc::{Container, FourCC};
        use crate::native::{
            ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo,
            UsedResource,
        };
        use crate::{io, ir, resource, structure};

        const S_ENDPGM: u32 = 0xBF81_0000;

        const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
            0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
        }

        const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
            [
                0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
                125 << 25,
            ]
        }

        const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
            0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
        }

        const fn vop2(op: u8, vdst: u8, src0: u16, vsrc1: u8) -> u32 {
            (op as u32 & 0x3F) << 25
                | (vdst as u32) << 17
                | (vsrc1 as u32) << 9
                | (src0 as u32 & 0x1FF)
        }

        const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
            [
                0x35 << 26 | (op as u32 & 0x3FF) << 16 | vdst as u32,
                (src0 as u32 & 0x1FF)
                    | (src1 as u32 & 0x1FF) << 9
                    | (src2 as u32 & 0x1FF) << 18,
            ]
        }

        const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
            [
                0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
                0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
            ]
        }

        const fn sgpr(n: u8) -> u16 {
            n as u16
        }

        const fn vgpr(n: u8) -> u16 {
            256 + n as u16
        }

        fn lower_validated(native: NativeProgram) -> HostShader {
            let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            lower_ir_validated(native, p)
        }

        fn lower_ir_validated(native: NativeProgram, p: ir::Program) -> HostShader {
            let st = structure::structure(&p).expect("structure");
            let res =
                resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
            let io = io::raise(&p, &native).expect("io::raise");
            let l = super::super::super::lower(&super::super::super::Parts {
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
            let mut dxil = l.dxil;
            if let Ok(mut v) =
                validator::Validator::load(validator::Validator::default_path().as_deref())
            {
                v.validate(&mut dxil).expect("DXIL validation failed");
            }
            HostShader {
                stage: HwStage::Cs,
                dxil,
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
            }
        }

        fn build_cs(body: &[u32]) -> HostShader {
            let mut words = vec![s_mov_b32(5, 0x80)];
            words.extend_from_slice(&s_load_dwordx4(8, 4));
            for i in 0..4u8 {
                words.push(vop1(0x001, i + 1, sgpr(i)));
            }
            words.extend_from_slice(body);
            words.extend_from_slice(&buffer_store_dword(0, 8, 0));
            words.push(S_ENDPGM);
            lower_validated(NativeProgram {
                stage: HwStage::Cs,
                wave64: false,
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
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 5 << 1,
                    threads: [1, 1, 1],
                }),
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            })
        }

        fn sfi0_flags(dxil: &[u8]) -> u64 {
            let parsed = Container::parse(dxil).expect("parse DXBC");
            let sfi0 = parsed.part(FourCC::SFI0).expect("SFI0 part");
            u64::from_le_bytes(sfi0.data.try_into().expect("SFI0 len"))
        }

        fn device(warp: bool) -> Result<Host, String> {
            let err = |e: windows::core::Error| e.message().to_string();
            // SAFETY: plain D3D12/DXGI calls with valid out pointers.
            unsafe {
                let factory: IDXGIFactory4 =
                    CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
                let mut device: Option<ID3D12Device> = None;
                if warp {
                    let adapter: IDXGIAdapter = factory.EnumWarpAdapter().map_err(err)?;
                    D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
                } else {
                    D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
                    if let Some(made) = &device
                        && let Ok(adapter) =
                            factory.EnumAdapterByLuid::<IDXGIAdapter1>(made.GetAdapterLuid())
                        && let Ok(desc) = adapter.GetDesc1()
                        && (desc.Flags & 2 != 0
                            || (desc.VendorId == 0x1414 && desc.DeviceId == 0x8c))
                    {
                        return Err("the default device is the software adapter".to_owned());
                    }
                }
                let device = device.ok_or("no device")?;
                let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL {
                    HighestShaderModel: D3D_SHADER_MODEL_6_6,
                };
                device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_SHADER_MODEL,
                        (&raw mut sm).cast(),
                        size_of_val(&sm) as u32,
                    )
                    .map_err(err)?;
                if sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                    return Err(format!("SM {:#x} only", sm.HighestShaderModel.0));
                }
                Ok(Host { device })
            }
        }

        fn buffer(
            device: &ID3D12Device,
            bytes: u64,
            heap: D3D12_HEAP_TYPE,
            state: D3D12_RESOURCE_STATES,
        ) -> ID3D12Resource {
            let props = D3D12_HEAP_PROPERTIES {
                Type: heap,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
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
            unsafe {
                device.CreateCommittedResource(
                    &props,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    state,
                    None,
                    &mut r,
                )
            }
            .expect("CreateCommittedResource");
            r.expect("a buffer")
        }

        fn transition(
            r: &ID3D12Resource,
            from: D3D12_RESOURCE_STATES,
            to: D3D12_RESOURCE_STATES,
        ) -> D3D12_RESOURCE_BARRIER {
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

        /// Binds all root views and promoted descriptor tables matching
        /// `Host::root_signature_for` for a single-stage compute test shader.
        /// Heap slot 0 must hold the target raw UAV; `srv_slot` (default 15) holds
        /// the SRV used for promoted table SRVs, and slot 15 holds a raw SRV for
        /// `SLOT_TABLES` (backed by `tables_buf` or `zeros`).
        #[allow(clippy::too_many_arguments)]
        unsafe fn bind_test_compute_roots(
            device: &ID3D12Device,
            list: &ID3D12GraphicsCommandList,
            shader: &HostShader,
            heap: &ID3D12DescriptorHeap,
            zeros: &ID3D12Resource,
            tables_buf: Option<&ID3D12Resource>,
            srv_slot: Option<usize>,
            scratch: &mut Vec<ID3D12Resource>,
        ) {
            // SAFETY: caller provides a live shader-visible CBV/SRV/UAV heap with >= 16 descriptors.
            unsafe {
                let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
                let cpu = heap.GetCPUDescriptorHandleForHeapStart();
                let gpu = heap.GetGPUDescriptorHandleForHeapStart();
                let tbl_res = tables_buf.unwrap_or(zeros);
                let tbl_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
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
                    tbl_res,
                    Some(&tbl_srv),
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + 15 * step },
                );
                let tbl_gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + (15 * step) as u64 };
                let srv_gpu = match srv_slot {
                    Some(s) => D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + (s * step) as u64 },
                    None => tbl_gpu,
                };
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
                let tbl_va = tbl_res.GetGPUVirtualAddress();
                for (k, &(slot, kind)) in views.iter().enumerate() {
                    let param = 1 + k as u32;
                    match kind {
                        0 => list.SetComputeRootConstantBufferView(param, zero_va),
                        1 if slot == crate::emit::SLOT_TABLES => {
                            list.SetComputeRootDescriptorTable(param, tbl_gpu);
                        }
                        1 if slot == crate::emit::SLOT_STRIDES => {
                            list.SetComputeRootShaderResourceView(param, tbl_va);
                        }
                        1 => list.SetComputeRootShaderResourceView(param, zero_va),
                        2 if slot < 64 => {
                            list.SetComputeRootDescriptorTable(param, gpu);
                        }
                        _ => {
                            let b = buffer(
                                device,
                                1 << 16,
                                D3D12_HEAP_TYPE_DEFAULT,
                                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            );
                            list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                            scratch.push(b);
                        }
                    }
                }
                let mut next_param = 1 + views.len() as u32;
                let (own_tables, _) = shader.table_srv_split();
                for _ in own_tables {
                    list.SetComputeRootDescriptorTable(next_param, srv_gpu);
                    next_param += 1;
                }
                if shader.bundle_range().is_some() {
                    list.SetComputeRootDescriptorTable(next_param, srv_gpu);
                    next_param += 1;
                }
                next_param += shader.promoted_samplers.len() as u32;
                if !shader.promoted_table_uavs.is_empty() {
                    list.SetComputeRootDescriptorTable(next_param, gpu);
                }
            }
        }

        fn run_dwords(
            host: &Host,
            shader: &HostShader,
            cases: &[[u32; 4]],
            dwords_per_case: usize,
        ) -> Result<Vec<Vec<u32>>, String> {
            let (root, pso) = host.compute_pipeline(shader)?;
            let device = &host.device;
            let case_bytes = (4 * dwords_per_case) as u64;
            let out_bytes = case_bytes * cases.len() as u64;
            let target_bytes = case_bytes.max(256);
            // SAFETY: valid D3D12 calls; buffers live until the fence completes.
            unsafe {
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        ..Default::default()
                    })
                    .map_err(|e| e.to_string())?;
                let alloc: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .map_err(|e| e.to_string())?;
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                    .map_err(|e| e.to_string())?;
                let target = buffer(
                    device,
                    target_bytes,
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                );
                let back = buffer(
                    device,
                    out_bytes.max(256),
                    D3D12_HEAP_TYPE_READBACK,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
                let zeros = buffer(
                    device,
                    256,
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_COMMON,
                );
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
                            NumElements: (target_bytes / 4) as u32,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                device.CreateUnorderedAccessView(
                    &target,
                    None,
                    Some(&uav),
                    heap.GetCPUDescriptorHandleForHeapStart(),
                );
                let tables = buffer(
                    device,
                    256,
                    D3D12_HEAP_TYPE_UPLOAD,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
                let mut p = std::ptr::null_mut();
                tables.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
                std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
                tables.Unmap(0, None);
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetComputeRootSignature(&root);
                list.SetPipelineState(&pso);
                let mut _scratch = Vec::new();
                bind_test_compute_roots(
                    device,
                    &list,
                    shader,
                    &heap,
                    &zeros,
                    Some(&tables),
                    None,
                    &mut _scratch,
                );
                let dwords = shader.user_data_dwords().max(1) as usize;
                for (i, case) in cases.iter().enumerate() {
                    let mut ud = vec![0u32; dwords];
                    for u in &shader.user_data {
                        ud[u.index as usize] = match (u.root, u.slot) {
                            (RootType::Constants, 0) => case[u.dword as usize],
                            (RootType::Table, _) => 0,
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
                    list.CopyBufferRegion(&back, case_bytes * i as u64, &target, 0, case_bytes);
                    list.ResourceBarrier(&[transition(
                        &target,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    )]);
                }
                list.Close().map_err(|e| e.to_string())?;
                queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
                let fence: ID3D12Fence = device
                    .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                    .map_err(|e| e.to_string())?;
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
                let mut out_ptr = std::ptr::null_mut();
                back.Map(0, None, Some(&mut out_ptr))
                    .map_err(|e| e.to_string())?;
                let flat = std::slice::from_raw_parts(
                    out_ptr.cast::<u32>(),
                    cases.len() * dwords_per_case,
                );
                let out = flat.chunks(dwords_per_case).map(|c| c.to_vec()).collect();
                back.Unmap(0, None);
                Ok(out)
            }
        }

        fn run_cases(
            shader: &HostShader,
            cases: &[[u32; 4]],
            dwords_per_case: usize,
            mut check: impl FnMut(&str, usize, &[u32]),
        ) {
            let _one = crate::emit::host::GPU_TEST_LOCK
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
                let got = run_dwords(&host, shader, cases, dwords_per_case)
                    .unwrap_or_else(|e| panic!("{label}: {e}"));
                for (idx, val) in got.iter().enumerate() {
                    check(label, idx, val);
                }
                ran += 1;
            }
            assert!(ran > 0, "no SM 6.6 device");
        }

        #[test]
        fn perm_b32_constant_and_dynamic_selectors_match_rdna2() {
            fn perm_model(a: u32, b: u32, sel: u32) -> u32 {
                let mut out = 0;
                for i in 0..4 {
                    let s = sel >> (8 * i) & 0xFF;
                    let byte = match s {
                        0..=3 => b >> (8 * s) & 0xFF,
                        4..=7 => a >> (8 * (s - 4)) & 0xFF,
                        8..=11 => {
                            let src = if s < 10 { b } else { a };
                            let bit = if s.is_multiple_of(2) { 15 } else { 31 };
                            if src >> bit & 1 != 0 { 0xFF } else { 0 }
                        }
                        12 => 0,
                        _ => 0xFF,
                    };
                    out |= byte << (8 * i);
                }
                out
            }

            let dyn_shader = build_cs(&vop3(0x344, 0, vgpr(1), vgpr(2), vgpr(3)));
            assert_eq!(
                sfi0_flags(&dyn_shader.dxil) & 0x8000,
                0,
                "dynamic v_perm_b32 must not require INT64"
            );

            let a = 0x81_42_F3_04u32;
            let b = 0x11_99_22_FFu32;
            let sels = [
                0x0405_0607u32,
                0x0504_0100,
                0x0302_0100,
                0x0A0A_0504,
                0x0A0A_0A0A,
                0x0B09_080C,
                0x0C0C_0C0C,
                0x0C0D_0E0F,
                0x80FF_0C03,
            ];
            let inputs: Vec<[u32; 4]> = sels.iter().map(|&s| [a, b, s, 0]).collect();
            run_cases(&dyn_shader, &inputs, 1, |backend, i, got| {
                assert_eq!(
                    got[0],
                    perm_model(a, b, sels[i]),
                    "{backend} dyn {:#010x}",
                    sels[i]
                );
            });

            for &sel in &sels {
                let mut lit_words = vop3(0x344, 0, vgpr(1), vgpr(2), 0xFF).to_vec();
                lit_words.push(sel);
                let lit_shader = build_cs(&lit_words);
                assert_eq!(
                    sfi0_flags(&lit_shader.dxil) & 0x8000,
                    0,
                    "constant v_perm_b32 must not require INT64"
                );
                run_cases(&lit_shader, &[[a, b, 0, 0]], 1, |backend, _, got| {
                    assert_eq!(got[0], perm_model(a, b, sel), "{backend} lit {sel:#010x}");
                });

                // Constant selector moved into an SGPR so `s.m.int_k(sv)` triggers `perm_constant`.
                let mut sgpr_words = vec![0xBE8C_03FF, sel]; // s_mov_b32 s12, sel
                sgpr_words.extend_from_slice(&vop3(0x344, 0, vgpr(1), vgpr(2), sgpr(12)));
                let sgpr_shader = build_cs(&sgpr_words);
                assert_eq!(sfi0_flags(&sgpr_shader.dxil) & 0x8000, 0);
                run_cases(&sgpr_shader, &[[a, b, 0, 0]], 1, |backend, _, got| {
                    assert_eq!(got[0], perm_model(a, b, sel), "{backend} sgpr {sel:#010x}");
                });
            }
        }

        #[test]
        fn indexed_read_handles_non_power_of_two_ranges_and_oob() {
            for vgprs in [10u32, 20, 130] {
                let last = vgprs - 1;
                let mut words = vec![s_mov_b32(5, 0x80)];
                words.extend_from_slice(&s_load_dwordx4(8, 4));
                for r in 1..last {
                    if r <= 64 {
                        words.push(vop2(0x25, r as u8, 128 + r as u16, 0));
                    } else {
                        words.extend([vop2(0x25, r as u8, 255, 0), r]);
                    }
                }
                words.extend([
                    vop1(0x01, last as u8, 255),
                    7777,
                    0xBE80_0300 | (124u32 << 16) | 1, // s_mov_b32 m0, s1
                    vop1(0x43, last as u8, vgpr(1)),
                    vop2(0x1A, 1, 130, 0),
                    0xE070_1000,
                    0x8002_0000 | last << 8 | 1,
                    S_ENDPGM,
                ]);
                let shader = lower_validated(NativeProgram {
                    stage: HwStage::Cs,
                    wave64: false,
                    vgprs: vgprs as u16,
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
                            slot: 0,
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
                        slot: 0,
                    }],
                    io: StageIo::Cs(ComputeIo {
                        rsrc2: 5 << 1,
                        threads: [64, 1, 1],
                    }),
                    code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
                });
                let pow2 = (vgprs - 1).next_power_of_two();
                let m0_vals = [0u32, 1, vgprs - 3, vgprs - 2, vgprs - 1, pow2, u32::MAX];
                let cases: Vec<[u32; 4]> = m0_vals.iter().map(|&m| [0, m, 0, 0]).collect();
                run_cases(&shader, &cases, 64, |backend, i, got| {
                    let m0 = m0_vals[i];
                    let want: Vec<u32> = (0..64)
                        .map(|t| match m0 {
                            m if m < vgprs - 2 => t + 1 + m,
                            m if m == vgprs - 2 => 7777,
                            _ => 0,
                        })
                        .collect();
                    assert_eq!(got, want.as_slice(), "{backend} {vgprs} vgprs, m0={m0:#x}");
                });
            }
        }

        #[test]
        fn indexed_read_empty_range_for_unavailable_base_vgpr_returns_zero() {
            let cs_program = |src_vgpr: u8, vgprs: u16| {
                let mut words = vec![s_mov_b32(5, 0x80)];
                words.extend_from_slice(&s_load_dwordx4(8, 4));
                words.extend([
                    vop1(0x01, 2, 255),
                    7777,
                    0xBE80_0300 | (124u32 << 16) | 1, // s_mov_b32 m0, s1
                    vop1(0x43, 3, vgpr(src_vgpr)),   // v_movrels_b32 v3, v[src_vgpr]
                    vop2(0x1A, 1, 130, 0),
                    0xE070_1000,
                    0x8002_0000 | (3 << 8) | 1,
                    S_ENDPGM,
                ]);
                NativeProgram {
                    stage: HwStage::Cs,
                    wave64: false,
                    vgprs,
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
                            slot: 0,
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
                        slot: 0,
                    }],
                    io: StageIo::Cs(ComputeIo {
                        rsrc2: 5 << 1,
                        threads: [64, 1, 1],
                    }),
                    code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
                }
            };

            // Out-of-range starting VGPR is rejected by IR build before lowering.
            let oob = cs_program(4, 4);
            let err = ir::build(&oob.code, oob.wave64, oob.vgprs)
                .expect_err("v_movrels_b32 base >= vgprs must fail ir::build");
            assert!(
                matches!(err, crate::ShaderError::Isa { .. }),
                "unexpected error for out-of-range base VGPR: {err:?}"
            );

            // Simulate an unavailable starting VGPR in IR (`inst.read(Reg::V(2)) == None`)
            // so `lower` passes an empty source list to `indexed_read` and falls back to 0.
            let native = cs_program(2, 4);
            let mut p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            for block in &mut p.blocks {
                for inst in &mut block.insts {
                    if inst.name() == "v_movrels_b32" {
                        inst.reads.retain(|(reg, _)| !matches!(reg, ir::Reg::V(_)));
                        assert!(inst.read(ir::Reg::V(2)).is_none());
                    }
                }
            }
            let shader = lower_ir_validated(native, p);
            let m0_vals = [0u32, 1, 2, 3, 4, u32::MAX];
            let cases: Vec<[u32; 4]> = m0_vals.iter().map(|&m| [0, m, 0, 0]).collect();
            let want = [0u32; 64];
            run_cases(&shader, &cases, 64, |backend, i, got| {
                assert_eq!(
                    got, &want,
                    "{backend} empty indexed_read range, m0={:#x}",
                    m0_vals[i]
                );
            });
        }

        /// SOP2 `op sdst, ssrc0, ssrc1`.
        const fn sop2(op: u8, sdst: u8, ssrc0: u8, ssrc1: u8) -> u32 {
            0x8000_0000 | (op as u32) << 23 | (sdst as u32) << 16 | (ssrc1 as u32) << 8 | ssrc0 as u32
        }

        #[test]
        fn bfe_u24_mad_med3_rcp_and_max_min_match_rdna2() {
            // 1. v_bfe_u32 / v_bfe_i32 (dx.op.Ubfe / Ibfe)
            let ubfe_model = |val: u32, off: u32, width: u32| -> u32 {
                let off = off & 31;
                let width = width & 31;
                if width == 0 {
                    0
                } else if off + width < 32 {
                    (val << (32 - width - off)) >> (32 - width)
                } else {
                    val >> off
                }
            };
            let ibfe_model = |val: u32, off: u32, width: u32| -> u32 {
                let off = off & 31;
                let width = width & 31;
                if width == 0 {
                    0
                } else if off + width < 32 {
                    (((val << (32 - width - off)) as i32) >> (32 - width)) as u32
                } else {
                    ((val as i32) >> off) as u32
                }
            };
            let ubfe_sh = build_cs(&vop3(0x148, 0, vgpr(1), vgpr(2), vgpr(3)));
            let ibfe_sh = build_cs(&vop3(0x149, 0, vgpr(1), vgpr(2), vgpr(3)));
            let bfe_cases: Vec<[u32; 4]> = [
                (0x8142_F304u32, 0, 0),
                (0x8142_F304, 0, 1),
                (0x8142_F304, 7, 5),
                (0x8142_F304, 16, 16),
                (0x8142_F304, 24, 12), // off + width > 32
                (0x8142_F304, 31, 31),
                (0x7FFF_FFFF, 28, 8),
                (0xFFFF_FFFF, 3, 7),
                (0x8000_0000, 31, 1),
                (0xDEAD_BEEF, 35, 37), // >31 masked to 5 bits
            ]
            .into_iter()
            .map(|(a, o, w)| [a, o, w, 0])
            .collect();
            run_cases(&ubfe_sh, &bfe_cases, 1, |backend, i, got| {
                let [a, o, w, _] = bfe_cases[i];
                assert_eq!(got[0], ubfe_model(a, o, w), "{backend} v_bfe_u32({a:#x}, {o}, {w})");
            });
            run_cases(&ibfe_sh, &bfe_cases, 1, |backend, i, got| {
                let [a, o, w, _] = bfe_cases[i];
                assert_eq!(got[0], ibfe_model(a, o, w), "{backend} v_bfe_i32({a:#x}, {o}, {w})");
            });

            // 2. s_bfe_u32 / s_bfe_i32 with dynamic 7-bit width (including width >= 32!)
            let sbfe_u_sh = build_cs(&[sop2(0x27, 12, 0, 1), vop1(0x001, 0, sgpr(12))]);
            let sbfe_i_sh = build_cs(&[sop2(0x28, 12, 0, 1), vop1(0x001, 0, sgpr(12))]);
            let sbfe_cases: Vec<[u32; 4]> = [
                (0x8142_F304u32, (0 << 16) | 4),
                (0x8142_F304, (8 << 16) | 4),
                (0x8142_F304, (32 << 16) | 4),
                (0x8142_F304, (40 << 16) | 28),
                (0x7FFF_FFFF, (32 << 16) | 1),
            ]
            .into_iter()
            .map(|(a, b)| [a, b, 0, 0])
            .collect();
            run_cases(&sbfe_u_sh, &sbfe_cases, 1, |backend, i, got| {
                let [a, b, _, _] = sbfe_cases[i];
                let (o, w) = (b & 31, (b >> 16) & 0x7F);
                let want = if w >= 32 { a >> o } else { ubfe_model(a, o, w) };
                assert_eq!(got[0], want, "{backend} s_bfe_u32({a:#x}, off={o}, w={w})");
            });
            run_cases(&sbfe_i_sh, &sbfe_cases, 1, |backend, i, got| {
                let [a, b, _, _] = sbfe_cases[i];
                let (o, w) = (b & 31, (b >> 16) & 0x7F);
                let want = if w >= 32 { ((a as i32) >> o) as u32 } else { ibfe_model(a, o, w) };
                assert_eq!(got[0], want, "{backend} s_bfe_i32({a:#x}, off={o}, w={w})");
            });

            // 3. v_mul_u32_u24 and v_mad_u32_u24
            let mul24_sh = build_cs(&[vop2(0x0b, 0, vgpr(1), 2)]);
            let mad24_sh = build_cs(&vop3(0x143, 0, vgpr(1), vgpr(2), vgpr(3)));
            let u24_cases = [
                [0xFF00_0003, 0xAA00_0005, 0x10, 0],
                [0xFFFF_FFFF, 0xFFFF_FFFF, 0x1234_5678, 0],
                [0x8000_1234, 0x7F00_4321, 0, 0],
            ];
            run_cases(&mul24_sh, &u24_cases, 1, |backend, i, got| {
                let [a, b, _, _] = u24_cases[i];
                let want = (a & 0x00FF_FFFF).wrapping_mul(b & 0x00FF_FFFF);
                assert_eq!(got[0], want, "{backend} v_mul_u32_u24");
            });
            run_cases(&mad24_sh, &u24_cases, 1, |backend, i, got| {
                let [a, b, c, _] = u24_cases[i];
                let want = (a & 0x00FF_FFFF).wrapping_mul(b & 0x00FF_FFFF).wrapping_add(c);
                assert_eq!(got[0], want, "{backend} v_mad_u32_u24");
            });

            // 4. v_rcp_f32 with fmf::ARCP (must pass DXIL validation + keep NaN/Inf/±0 semantics)
            let rcp_sh = build_cs(&[vop1(0x02a, 0, vgpr(1))]);
            let rcp_inputs = [
                1.0f32.to_bits(),
                2.0f32.to_bits(),
                (-4.0f32).to_bits(),
                3.0f32.to_bits(),
                0.0f32.to_bits(),
                (-0.0f32).to_bits(),
                f32::INFINITY.to_bits(),
                f32::NEG_INFINITY.to_bits(),
                0x7FC0_0001u32, // NaN
            ];
            let rcp_cases: Vec<[u32; 4]> = rcp_inputs.iter().map(|&x| [x, 0, 0, 0]).collect();
            run_cases(&rcp_sh, &rcp_cases, 1, |backend, i, got| {
                let x = f32::from_bits(rcp_inputs[i]);
                let y = f32::from_bits(got[0]);
                if x.is_nan() {
                    assert!(y.is_nan(), "{backend} rcp(NaN)={y:?}");
                } else if x == 0.0 {
                    assert!(y.is_infinite() && y.is_sign_negative() == x.is_sign_negative(), "{backend} rcp({x})={y}");
                } else if x.is_infinite() {
                    assert!(y == 0.0 && y.is_sign_negative() == x.is_sign_negative(), "{backend} rcp({x})={y}");
                } else {
                    let want = 1.0f32 / x;
                    let ulps = got[0].abs_diff(want.to_bits());
                    assert!(ulps <= 1, "{backend} rcp({x})={y} (want {want}, ulps={ulps})");
                }
            });

            // 5. v_med3_f32 with constant bounds [0.0, 1.0] (Saturate) and [-2.0, 2.0] (FMin/FMax)
            // Inline constants: 128 = 0.0, 242 = 1.0, 245 = -2.0, 244 = 2.0.
            let sat_sh = build_cs(&vop3(0x157, 0, vgpr(1), 128, 242));
            let clamp_sh = build_cs(&vop3(0x157, 0, vgpr(1), 245, 244));
            let med_inputs = [
                (-5.0f32).to_bits(),
                (-0.0f32).to_bits(),
                0.0f32.to_bits(),
                0.5f32.to_bits(),
                1.0f32.to_bits(),
                5.0f32.to_bits(),
                0x7FC0_0001u32, // NaN -> lo!
            ];
            let med_cases: Vec<[u32; 4]> = med_inputs.iter().map(|&x| [x, 0, 0, 0]).collect();
            run_cases(&sat_sh, &med_cases, 1, |backend, i, got| {
                let x = f32::from_bits(med_inputs[i]);
                let want = if x.is_nan() || x <= 0.0 { 0.0f32 } else if x >= 1.0 { 1.0 } else { x };
                assert_eq!(got[0], want.to_bits(), "{backend} med3({x}, 0.0, 1.0)");
            });
            run_cases(&clamp_sh, &med_cases, 1, |backend, i, got| {
                let x = f32::from_bits(med_inputs[i]);
                let want = if x.is_nan() || x < -2.0 { -2.0f32 } else if x > 2.0 { 2.0 } else { x };
                assert_eq!(got[0], want.to_bits(), "{backend} med3({x}, -2.0, 2.0)");
            });

            // 6. v_max_f32 / v_min_f32 on AMD fast path (verify hardware -0.0 < +0.0 & NaN).
            let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
            let max_sh = build_cs(&[vop2(0x10, 0, vgpr(1), 2)]);
            let min_sh = build_cs(&[vop2(0x0f, 0, vgpr(1), 2)]);
            crate::emit::lower::TEST_HOST_AMD.set(prev_amd);
            let mm_cases = [
                [(-0.0f32).to_bits(), 0.0f32.to_bits(), 0, 0],
                [0.0f32.to_bits(), (-0.0f32).to_bits(), 0, 0],
                [(-0.0f32).to_bits(), (-0.0f32).to_bits(), 0, 0],
                [0.0f32.to_bits(), 0.0f32.to_bits(), 0, 0],
                [0x7FC0_0001u32, 3.0f32.to_bits(), 0, 0],
                [3.0f32.to_bits(), 0x7FC0_0001u32, 0, 0],
            ];
            let max_want = [0x0000_0000, 0x0000_0000, 0x8000_0000, 0x0000_0000, 3.0f32.to_bits(), 3.0f32.to_bits()];
            let min_want = [0x8000_0000, 0x8000_0000, 0x8000_0000, 0x0000_0000, 3.0f32.to_bits(), 3.0f32.to_bits()];
            // Only assert exact -0/+0 ordering on an actual AMD hardware adapter.
            let _one = crate::emit::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(host) = device(false) {
                let is_amd_adapter = unsafe {
                    CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                        .ok()
                        .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid()).ok())
                        .and_then(|a| a.GetDesc1().ok())
                        .is_some_and(|d| d.VendorId == 0x1002)
                };
                if is_amd_adapter {
                    let got_max = run_dwords(&host, &max_sh, &mm_cases, 1).expect("hw v_max_f32");
                    let got_min = run_dwords(&host, &min_sh, &mm_cases, 1).expect("hw v_min_f32");
                    for i in 0..mm_cases.len() {
                        assert_eq!(got_max[i][0], max_want[i], "hw AMD v_max_f32 case {i}");
                        assert_eq!(got_min[i][0], min_want[i], "hw AMD v_min_f32 case {i}");
                    }

                    // 7. v_cvt_pkrtz_f16_f32: finite-clamped `dx.op.legacyF32ToF16` must match
                    // RDNA2's RTZ half-float saturation (finite > 65504.0 -> ±0x7BFF, ±Inf -> ±0x7C00,
                    // NaN -> quiet NaN) bit-for-bit on hardware.
                    let pkrtz_hw = build_cs(&[vop2(0x2f, 0, vgpr(1), 2)]);
                    let f16_cases_expected: [(u32, Option<u16>); 20] = [
                        (0.0f32.to_bits(), Some(0x0000)),
                        ((-0.0f32).to_bits(), Some(0x8000)),
                        (1.0f32.to_bits(), Some(0x3C00)),
                        ((-1.0f32).to_bits(), Some(0xBC00)),
                        (1.5f32.to_bits(), Some(0x3E00)),
                        (0.33333334f32.to_bits(), Some(0x3555)),
                        (65504.0f32.to_bits(), Some(0x7BFF)),
                        (65519.0f32.to_bits(), Some(0x7BFF)),
                        (65520.0f32.to_bits(), Some(0x7BFF)),
                        (1e10f32.to_bits(), Some(0x7BFF)),
                        ((-1e10f32).to_bits(), Some(0xFBFF)),
                        (6.1035156e-5f32.to_bits(), Some(0x0400)),
                        (3.0517578e-5f32.to_bits(), Some(0x0200)),
                        (5.9604645e-8f32.to_bits(), Some(0x0001)),
                        (1e-9f32.to_bits(), Some(0x0000)),
                        (0x0000_0001u32, Some(0x0000)),
                        (f32::INFINITY.to_bits(), Some(0x7C00)),
                        (f32::NEG_INFINITY.to_bits(), Some(0xFC00)),
                        (0x7FC0_0001u32, None),
                        (0x7FC1_2345u32, None),
                    ];
                    let f16_cases: Vec<[u32; 4]> =
                        f16_cases_expected.iter().map(|&(b, _)| [b, b, 0, 0]).collect();
                    let hw = run_dwords(&host, &pkrtz_hw, &f16_cases, 1).expect("hw pkrtz");
                    for (i, &(inp, want)) in f16_cases_expected.iter().enumerate() {
                        let lo = (hw[i][0] & 0xFFFF) as u16;
                        let hi = (hw[i][0] >> 16) as u16;
                        assert_eq!(lo, hi, "pkrtz lo/hi mismatch on {inp:#010x}");
                        match want {
                            Some(exp) => assert_eq!(
                                lo, exp,
                                "v_cvt_pkrtz_f16_f32 mismatch on input {inp:#010x}: got {lo:#06x}, want {exp:#06x}"
                            ),
                            None => assert!(
                                (lo & 0x7C00) == 0x7C00 && (lo & 0x03FF) != 0,
                                "v_cvt_pkrtz_f16_f32 NaN input {inp:#010x} must produce f16 NaN, got {lo:#06x}"
                            ),
                        }
                    }
                }
            }
        }

        #[test]
        fn f16_carry_free_rne_matches_bitwise_on_gpu() {
            // Translate `v_cvt_f16_f32 v0, v1` (RNE mode, VOP1 0x00a) both with
            // AMD carry-free RNE (`set_host_amd(true)`) and reference bitwise RNE
            // (`set_host_amd(false)`), and verify bit-for-bit equality on hardware + WARP.
            let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
            let carry_free = build_cs(&[vop1(0x00a, 0, vgpr(1))]);
            crate::emit::lower::TEST_HOST_AMD.set(Some(false));
            let bitwise = build_cs(&[vop1(0x00a, 0, vgpr(1))]);
            crate::emit::lower::TEST_HOST_AMD.set(prev_amd);

            // Amortizing the one-time `dx.op.legacyF32ToF16` declaration across 4 conversions,
            // carry-free RNE is strictly smaller than the bitwise sequence.
            let prev_amd2 = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
            let carry_free_4 = build_cs(&[
                vop1(0x00a, 0, vgpr(1)),
                vop1(0x00a, 2, vgpr(0)),
                vop1(0x00a, 3, vgpr(2)),
                vop1(0x00a, 0, vgpr(3)),
            ]);
            crate::emit::lower::TEST_HOST_AMD.set(Some(false));
            let bitwise_4 = build_cs(&[
                vop1(0x00a, 0, vgpr(1)),
                vop1(0x00a, 2, vgpr(0)),
                vop1(0x00a, 3, vgpr(2)),
                vop1(0x00a, 0, vgpr(3)),
            ]);
            crate::emit::lower::TEST_HOST_AMD.set(prev_amd2);

            assert_ne!(carry_free.dxil, bitwise.dxil);
            assert!(
                carry_free_4.dxil.len() < bitwise_4.dxil.len(),
                "4x carry-free RNE DXIL ({} B) should be smaller than 4x bitwise ({} B)",
                carry_free_4.dxil.len(),
                bitwise_4.dxil.len()
            );

            let inputs: [u32; 28] = [
                0.0f32.to_bits(),
                (-0.0f32).to_bits(),
                0x0000_0001,                // smallest f32 subnormal -> +0.0
                0x8000_0001,                // -f32 subnormal -> -0.0
                0x3300_0000,                // 0.5 * 2^-24 (tie -> 0, even)
                0x3300_0001,                // > 0.5 * 2^-24 -> 0x0001
                0x3380_0000,                // 2^-24 -> 0x0001
                0x33C0_0000,                // 1.5 * 2^-24 (tie -> 0x0002, even)
                0x3420_0000,                // 2.5 * 2^-24 (tie -> 0x0002, even)
                0x3460_0000,                // 3.5 * 2^-24 (tie -> 0x0004, even)
                0x387F_EFFF,                // just below f16 min normal
                0x387F_F000,                // rounds up to f16 min normal 0x0400
                0x3880_0000,                // exact f16 min normal 2^-14 -> 0x0400
                0x3F80_0000,                // 1.0 -> 0x3C00
                0x3F80_1000,                // 1.0 + 0.5 ulp (tie -> even 0x3C00)
                0x3F80_1001,                // > 1.0 + 0.5 ulp -> 0x3C01
                0x3F80_3000,                // 1.0 + 1.5 ulp (tie -> even 0x3C02)
                (-1.5f32).to_bits(),        // -1.5 -> 0xBE00
                0.33333334f32.to_bits(),    // 1/3 -> 0x3555
                65504.0f32.to_bits(),       // max finite f16 -> 0x7BFF
                0x477F_EFFF,                // < 65520.0 -> 0x7BFF
                0x477F_F000,                // 65520.0 (RNE overflow -> +Inf 0x7C00)
                0xC77F_F000,                // -65520.0 (RNE overflow -> -Inf 0xFC00)
                1e10f32.to_bits(),          // +Inf 0x7C00
                f32::INFINITY.to_bits(),    // +Inf 0x7C00
                f32::NEG_INFINITY.to_bits(),// -Inf 0xFC00
                0x7FC0_0001,                // qNaN
                0x7F80_1234,                // sNaN
            ];
            let cases: Vec<[u32; 4]> = inputs.iter().map(|&x| [x, 0, 0, 0]).collect();
            let _one = crate::emit::host::GPU_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut ran = 0;
            for (label, warp) in [("hardware", false), ("warp", true)] {
                let host = match device(warp) {
                    Ok(h) => h,
                    Err(e) => {
                        eprintln!("no SM 6.6 {label} device ({e}); skipped");
                        continue;
                    }
                };
                let got_cf = run_dwords(&host, &carry_free, &cases, 1)
                    .unwrap_or_else(|e| panic!("{label} carry-free: {e}"));
                let got_bw = run_dwords(&host, &bitwise, &cases, 1)
                    .unwrap_or_else(|e| panic!("{label} bitwise: {e}"));
                for (i, &inp) in inputs.iter().enumerate() {
                    let cf = (got_cf[i][0] & 0xFFFF) as u16;
                    let bw = (got_bw[i][0] & 0xFFFF) as u16;
                    if f32::from_bits(inp).is_nan() {
                        assert!(
                            (cf & 0x7C00) == 0x7C00 && (cf & 0x03FF) != 0,
                            "{label} carry-free NaN {inp:#010x} -> {cf:#06x}"
                        );
                    } else {
                        assert_eq!(
                            cf, bw,
                            "{label} f16 RNE mismatch on {inp:#010x}: carry_free={cf:#06x}, bitwise={bw:#06x}"
                        );
                    }
                }
                ran += 1;
            }
            assert!(ran > 0, "no SM 6.6 device");
        }

        #[test]
        fn limit_exit_sequential_and_nested_loops_on_gpu() {
            if !crate::emit::limit_exit() {
                return;
            }
            const THREADS: u32 = 64;
            const GROUPS: u32 = 4;
            const EXEC_LO: u32 = 126;
            const VCC_LO: u32 = 106;
            const fn s_and_b32(sdst: u32, src0: u32, src1: u32) -> u32 {
                0x8000_0000 | 0x0E << 23 | sdst << 16 | src1 << 8 | src0
            }
            const fn sopp(op: u32, offset: i16) -> u32 {
                0xBF80_0000 | op << 16 | offset as u16 as u32
            }
            const fn vopc(op: u32, src0: u32, vsrc1: u32) -> u32 {
                0x7C00_0000 | op << 17 | (vsrc1 & 0xFF) << 9 | src0
            }
            const fn inline(n: u32) -> u32 {
                128 + n
            }
            const V: u32 = 256;
            const V_LSHLREV_B32: u8 = 0x1A;
            const V_AND_B32: u8 = 0x1B;
            const V_OR_B32: u8 = 0x1C;
            const V_ADD_NC_U32: u8 = 0x25;
            const V_CMP_EQ_U32: u32 = 0xC2;
            const V_CMP_GT_U32: u32 = 0xC4;
            const S_BRANCH: u32 = 0x02;
            const S_CBRANCH_EXECZ: u32 = 0x08;

            let build_loop_cs = |loops: &[u32]| -> HostShader {
                let mut w = vec![
                    s_mov_b32(21, 5),
                    s_mov_b32(5, inline(0) as u8),
                ];
                w.extend_from_slice(&s_load_dwordx4(8, 4));
                w.extend([
                    vop1(0x001, 1, inline(0) as u16),
                    vop1(0x001, 3, inline(0) as u16),
                    vop2(V_AND_B32, 2, inline(3) as u16, 0),
                    vop2(V_OR_B32, 2, sgpr(21), 2),
                    0xBE80_0300 | (20 << 16) | EXEC_LO, // s_mov_b32 s20, exec_lo
                ]);
                w.extend_from_slice(loops);
                w.extend([
                    vop2(V_LSHLREV_B32, 4, inline(16) as u16, 1),
                    vop2(V_OR_B32, 4, vgpr(4), 3),
                    vop1(0x001, 5, sgpr(21)),
                    vop2(V_LSHLREV_B32, 5, inline(6) as u16, 5),
                    vop2(V_ADD_NC_U32, 5, vgpr(5), 0),
                    vop2(V_LSHLREV_B32, 5, inline(2) as u16, 5),
                    0xE000_0000 | 0x1C << 18 | 1 << 12,
                    0x80 << 24 | (8 >> 2) << 16 | 4 << 8 | 5,
                    S_ENDPGM,
                ]);
                lower_validated(NativeProgram {
                    stage: HwStage::Cs,
                    wave64: false,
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
                    io: StageIo::Cs(ComputeIo {
                        rsrc2: 5 << 1 | 1 << 7,
                        threads: [THREADS, 1, 1],
                    }),
                    code: w.iter().flat_map(|x| x.to_le_bytes()).collect(),
                })
            };

            let seq_shader = build_loop_cs(&[
                vop2(V_ADD_NC_U32, 1, inline(1) as u16, 1),
                vopc(V_CMP_EQ_U32, inline(0), V + 2),
                s_and_b32(EXEC_LO, EXEC_LO, VCC_LO),
                sopp(S_CBRANCH_EXECZ, 1),
                sopp(S_BRANCH, -5),
                0xBE80_0300 | (EXEC_LO << 16) | 20,
                vop2(V_ADD_NC_U32, 3, inline(1) as u16, 3),
                vopc(V_CMP_GT_U32, inline(8), V + 3),
                s_and_b32(EXEC_LO, EXEC_LO, VCC_LO),
                sopp(S_CBRANCH_EXECZ, 1),
                sopp(S_BRANCH, -5),
                0xBE80_0300 | (EXEC_LO << 16) | 20,
            ]);

            let nested_shader = build_loop_cs(&[
                vop2(V_ADD_NC_U32, 1, inline(1) as u16, 1),
                0xBE80_0300 | (22 << 16) | EXEC_LO,
                vop2(V_ADD_NC_U32, 3, inline(1) as u16, 3),
                vopc(V_CMP_EQ_U32, inline(0), V + 2),
                s_and_b32(EXEC_LO, EXEC_LO, VCC_LO),
                sopp(S_CBRANCH_EXECZ, 1),
                sopp(S_BRANCH, -5),
                0xBE80_0300 | (EXEC_LO << 16) | 22,
                vopc(V_CMP_GT_U32, inline(4), V + 1),
                s_and_b32(EXEC_LO, EXEC_LO, VCC_LO),
                sopp(S_CBRANCH_EXECZ, 1),
                sopp(S_BRANCH, -12),
                0xBE80_0300 | (EXEC_LO << 16) | 20,
            ]);

            let dispatch_groups = |host: &Host, shader: &HostShader| -> Result<Vec<u32>, String> {
                let (root, pso) = host.compute_pipeline(shader)?;
                let device = &host.device;
                let words = (THREADS * GROUPS) as u64;
                let e = |err: windows::core::Error| err.to_string();
                unsafe {
                    let queue: ID3D12CommandQueue = device
                        .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                            ..Default::default()
                        })
                        .map_err(e)?;
                    let alloc: ID3D12CommandAllocator = device
                        .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                        .map_err(e)?;
                    let list: ID3D12GraphicsCommandList = device
                        .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                        .map_err(e)?;
                    let target = buffer(
                        device,
                        4 * words,
                        D3D12_HEAP_TYPE_DEFAULT,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    );
                    let zeros = buffer(
                        device,
                        1 << 16,
                        D3D12_HEAP_TYPE_DEFAULT,
                        D3D12_RESOURCE_STATE_COMMON,
                    );
                    let back = buffer(
                        device,
                        4 * words,
                        D3D12_HEAP_TYPE_READBACK,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    );
                    let heap: ID3D12DescriptorHeap = device
                        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                            NumDescriptors: 1,
                            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                            NodeMask: 0,
                        })
                        .map_err(e)?;
                    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: DXGI_FORMAT_R32_TYPELESS,
                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_UAV {
                                FirstElement: 0,
                                NumElements: words as u32,
                                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                                ..Default::default()
                            },
                        },
                    };
                    device.CreateUnorderedAccessView(
                        &target,
                        None,
                        Some(&uav),
                        heap.GetCPUDescriptorHandleForHeapStart(),
                    );
                    list.SetDescriptorHeaps(&[Some(heap.clone())]);
                    list.SetComputeRootSignature(&root);
                    list.SetPipelineState(&pso);
                    let mut scratch = Vec::new();
                    bind_test_compute_roots(
                        device,
                        &list,
                        shader,
                        &heap,
                        &zeros,
                        None,
                        None,
                        &mut scratch,
                    );
                    let ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
                    list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                    list.Dispatch(GROUPS, 1, 1);
                    list.ResourceBarrier(&[transition(
                        &target,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    list.CopyBufferRegion(&back, 0, &target, 0, 4 * words);
                    list.Close().map_err(e)?;
                    queue.ExecuteCommandLists(&[Some(list.cast().map_err(e)?)]);
                    let fence: ID3D12Fence =
                        device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(e)?;
                    queue.Signal(&fence, 1).map_err(e)?;
                    let start = std::time::Instant::now();
                    while fence.GetCompletedValue() < 1 {
                        if let Err(err) = device.GetDeviceRemovedReason() {
                            return Err(format!("device removed: {err}"));
                        }
                        if start.elapsed().as_secs() > 60 {
                            return Err("dispatch timed out".to_owned());
                        }
                        std::thread::yield_now();
                    }
                    let mut p = std::ptr::null_mut();
                    back.Map(0, None, Some(&mut p)).map_err(e)?;
                    let out = std::slice::from_raw_parts(p.cast::<u32>(), words as usize).to_vec();
                    back.Unmap(0, None);
                    Ok(out)
                }
            };

            let _one = crate::emit::host::GPU_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut ran = 0;
            for (label, warp) in [("hardware", false), ("warp", true)] {
                let host = match device(warp) {
                    Ok(h) => h,
                    Err(e) => {
                        eprintln!("no SM 6.6 {label} device ({e}); skipped");
                        continue;
                    }
                };
                let got = dispatch_groups(&host, &seq_shader)
                    .unwrap_or_else(|e| panic!("{label} seq: {e}"));
                for (i, &w) in got.iter().enumerate() {
                    let (tid, group) = (i as u32 % THREADS, i as u32 / THREADS);
                    let (a, b) = (w >> 16, w & 0xFFFF);
                    if tid & 3 == 0 && group == 0 {
                        assert!(
                            (4095..=4096).contains(&a) && b == 8,
                            "{label} seq group {group} lane {tid}: A={a} B={b}"
                        );
                    } else {
                        assert_eq!(
                            (a, b),
                            (1, 8),
                            "{label} seq group {group} lane {tid}: A={a} B={b}"
                        );
                    }
                }
                let got = dispatch_groups(&host, &nested_shader)
                    .unwrap_or_else(|e| panic!("{label} nested: {e}"));
                for (i, &w) in got.iter().enumerate() {
                    let (tid, group) = (i as u32 % THREADS, i as u32 / THREADS);
                    let (outer, inner) = (w >> 16, w & 0xFFFF);
                    if tid & 3 == 0 && group == 0 {
                        assert!(
                            outer == 1 && (4095..=4096).contains(&inner),
                            "{label} nested group {group} lane {tid}: outer={outer} inner={inner}"
                        );
                    } else {
                        assert_eq!(
                            (outer, inner),
                            (4, 4),
                            "{label} nested group {group} lane {tid}: outer={outer} inner={inner}"
                        );
                    }
                }
                ran += 1;
            }
            assert!(ran > 0, "no SM 6.6 device");
        }

        #[test]
        #[ignore = "RX 9070 XT GPU throughput benchmark"]
        fn benchmark_tier1_f16_carry_free_on_gpu() {
            // 256-iteration loop of `v_cvt_f16_f32` (RNE) + `v_cvt_f32_f16` across
            // 16,384 × 64 = 1M threads on the host GPU: compares carry-free vs bitwise RNE.
            const THREADS: u32 = 64;
            const GROUPS: u32 = 16_384;
            const ITERS: u32 = 256;
            const EXEC_LO: u32 = 126;
            const VCC_LO: u32 = 106;
            const fn s_and_b32(sdst: u32, src0: u32, src1: u32) -> u32 {
                0x8000_0000 | 0x0E << 23 | sdst << 16 | src1 << 8 | src0
            }
            const fn sopp(op: u32, offset: i16) -> u32 {
                0xBF80_0000 | op << 16 | offset as u16 as u32
            }
            const fn vopc(op: u32, src0: u32, vsrc1: u32) -> u32 {
                0x7C00_0000 | op << 17 | (vsrc1 & 0xFF) << 9 | src0
            }

            let build_bench = |carry_free: bool| -> HostShader {
                let prev = crate::emit::lower::TEST_HOST_AMD.replace(Some(carry_free));
                let mut w = vec![s_mov_b32(21, 5), s_mov_b32(5, 128)];
                w.extend_from_slice(&s_load_dwordx4(8, 4));
                w.extend([
                    vop1(0x006, 5, vgpr(0)),        // v5 = f32(tid) (per-lane varying)
                    vop2(0x03, 1, sgpr(0), 5),      // v1 = input + f32(tid)
                    vop1(0x001, 2, 128),            // v2 = counter = 0
                    0xBE80_0300 | (20 << 16) | EXEC_LO,
                ]);
                // Loop body: 8× (`v_add_f32` + `v_cvt_f16_f32` RNE + `v_cvt_f32_f16`) per iteration
                let loop_start = w.len();
                for _ in 0..8 {
                    w.push(vop2(0x03, 1, sgpr(1), 1)); // v1 += step (per-lane varying!)
                    w.push(vop1(0x00a, 3, vgpr(1)));   // v_cvt_f16_f32 v3, v1 (RNE)
                    w.push(vop1(0x00b, 1, vgpr(3)));   // v_cvt_f32_f16 v1, v3
                }
                w.push(vop2(0x25, 2, 129, 2)); // v2 += 1
                w.push(vopc(0xC4, 255, 256 + 2)); // v_cmp_gt_u32 ITERS, v2 (v2 < ITERS)
                w.push(ITERS);
                w.push(s_and_b32(EXEC_LO, EXEC_LO, VCC_LO));
                w.push(sopp(0x08, 1)); // s_cbranch_execz -> exit
                let back = -((w.len() - loop_start + 1) as i16);
                w.push(sopp(0x02, back));
                w.push(0xBE80_0300 | (EXEC_LO << 16) | 20);
                // Store v1 at tid*4 (keep live)
                w.push(vop2(0x1A, 4, 130, 0));
                w.extend([
                    0xE000_0000 | 0x1C << 18 | 1 << 12,
                    0x80 << 24 | (8 >> 2) << 16 | 1 << 8 | 4,
                    S_ENDPGM,
                ]);
                let sh = lower_validated(NativeProgram {
                    stage: HwStage::Cs,
                    wave64: false,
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
                    io: StageIo::Cs(ComputeIo {
                        rsrc2: 5 << 1 | 1 << 7,
                        threads: [THREADS, 1, 1],
                    }),
                    code: w.iter().flat_map(|x| x.to_le_bytes()).collect(),
                });
                crate::emit::lower::TEST_HOST_AMD.set(prev);
                sh
            };

            let sh_old = build_bench(false);
            let sh_new = build_bench(true);
            let _one = crate::emit::host::GPU_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let host = device(false).expect("hardware SM 6.6 device");

            let measure = |shader: &HostShader| -> (f64, usize) {
                let (root, pso) = host.compute_pipeline(shader).expect("pso");
                let dev = &host.device;
                unsafe {
                    let queue: ID3D12CommandQueue = dev
                        .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                            ..Default::default()
                        })
                        .unwrap();
                    let alloc: ID3D12CommandAllocator =
                        dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                    let list: ID3D12GraphicsCommandList = dev
                        .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                        .unwrap();
                    let target = buffer(
                        dev,
                        4096,
                        D3D12_HEAP_TYPE_DEFAULT,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    );
                    let zeros =
                        buffer(dev, 65536, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                    let heap: ID3D12DescriptorHeap = dev
                        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                            NumDescriptors: 1,
                            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                            NodeMask: 0,
                        })
                        .unwrap();
                    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: DXGI_FORMAT_R32_TYPELESS,
                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_UAV {
                                FirstElement: 0,
                                NumElements: 1024,
                                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                                ..Default::default()
                            },
                        },
                    };
                    dev.CreateUnorderedAccessView(
                        &target,
                        None,
                        Some(&uav),
                        heap.GetCPUDescriptorHandleForHeapStart(),
                    );
                    let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                    let mut val = 0u64;
                    let mut run_once = |reps: u32| -> f64 {
                        if val > 0 {
                            alloc.Reset().unwrap();
                            list.Reset(&alloc, None).unwrap();
                        }
                        list.SetDescriptorHeaps(&[Some(heap.clone())]);
                        list.SetComputeRootSignature(&root);
                        list.SetPipelineState(&pso);
                        let mut _scratch = Vec::new();
                        bind_test_compute_roots(dev, &list, shader, &heap, &zeros, None, None, &mut _scratch);
                        let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
                        for u in &shader.user_data {
                            if u.root == RootType::Constants {
                                ud[u.index as usize] = match u.dword {
                                    0 => 1.337f32.to_bits(),
                                    1 => 0.125f32.to_bits(),
                                    _ => 0,
                                };
                            }
                        }
                        list.SetComputeRoot32BitConstants(
                            0,
                            ud.len() as u32,
                            ud.as_ptr().cast(),
                            0,
                        );
                        for _ in 0..reps {
                            list.Dispatch(GROUPS, 1, 1);
                        }
                        list.Close().unwrap();
                        let t0 = std::time::Instant::now();
                        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                        val += 1;
                        queue.Signal(&fence, val).unwrap();
                        while fence.GetCompletedValue() < val {
                            std::thread::yield_now();
                        }
                        t0.elapsed().as_secs_f64() * 1000.0
                    };
                    let _ = run_once(2); // warmup
                    let mut samples = [0.0; 7];
                    for s in &mut samples {
                        *s = run_once(8);
                    }
                    samples.sort_by(f64::total_cmp);
                    (samples[3], shader.dxil.len())
                }
            };

            let (old_ms, old_bytes) = measure(&sh_old);
            let (new_ms, new_bytes) = measure(&sh_new);
            println!(
                "f16 RNE (8x256x1M lanes, 8 dispatches): short_rne={old_ms:.2} ms ({old_bytes} B DXIL) -> carry_free={new_ms:.2} ms ({new_bytes} B DXIL), speedup={:.2}x",
                old_ms / new_ms
            );
        }

        /// Benchmarks `larpcity/larp` #5519 (`cmp_class_const_with`): compares a 256-iter × 8
        /// `v_cmp_class_f32` loop with dynamic mask (`sgpr(2) = 0x207`, 25-op software classifier)
        /// vs inline constant mask (`0x207`, 2-op integer compare) on RX 9070 XT using D3D12
        /// GPU timestamp queries, verifying bit-exact GPU readback parity.
        #[test]
        #[ignore = "RX 9070 XT GPU throughput benchmark"]
        fn benchmark_cmp_class_const_fast_path_on_gpu() {
            const THREADS: u32 = 64;
            const GROUPS: u32 = 16_384;
            const ITERS: u32 = 256;
            const MASK: u32 = 0x207; // sNaN | qNaN | -Inf | +Inf
            const EXEC_LO: u32 = 126;
            const VCC_LO: u32 = 106;
            const fn s_and_b32(sdst: u32, src0: u32, src1: u32) -> u32 {
                0x8000_0000 | 0x0E << 23 | sdst << 16 | src1 << 8 | src0
            }
            const fn sopp(op: u32, offset: i16) -> u32 {
                0xBF80_0000 | op << 16 | offset as u16 as u32
            }
            const fn vopc(op: u32, src0: u32, vsrc1: u32) -> u32 {
                0x7C00_0000 | op << 17 | (vsrc1 & 0xFF) << 9 | src0
            }

            let build_bench = |const_mask: bool| -> HostShader {
                let mut w = vec![s_mov_b32(21, 5), s_mov_b32(5, 128)];
                w.extend_from_slice(&s_load_dwordx4(8, 4));
                w.extend([
                    vop1(0x006, 5, vgpr(0)),        // v5 = f32(tid)
                    vop2(0x03, 1, sgpr(0), 5),      // v1 = input + f32(tid)
                    vop1(0x001, 2, 128),            // v2 = counter = 0
                    vop1(0x001, 6, 128),            // v6 = hit accumulator = 0
                    vop1(0x001, 7, 129),            // v7 = 1
                    0xBE80_0300 | (20 << 16) | EXEC_LO,
                ]);
                let loop_start = w.len();
                for _ in 0..8 {
                    w.push(vop2(0x03, 1, sgpr(1), 1)); // v1 += step
                    if const_mask {
                        w.extend_from_slice(&vop3(0x088, VCC_LO as u8, vgpr(1), 255, 0));
                        w.push(MASK);
                    } else {
                        w.extend_from_slice(&vop3(0x088, VCC_LO as u8, vgpr(1), sgpr(2), 0));
                    }
                    // v3 = vcc ? 1 : 0; v6 += v3
                    w.push(vop2(0x01, 3, 128, 7)); // v_cndmask_b32 v3, 0, v7, vcc
                    w.push(vop2(0x25, 6, vgpr(3), 6)); // v6 += v3
                }
                w.push(vop2(0x25, 2, 129, 2)); // v2 += 1
                w.push(vopc(0xC4, 255, 256 + 2)); // v_cmp_gt_u32 ITERS, v2 (v2 < ITERS)
                w.push(ITERS);
                w.push(s_and_b32(EXEC_LO, EXEC_LO, VCC_LO));
                w.push(sopp(0x08, 1));
                let back = -((w.len() - loop_start + 1) as i16);
                w.push(sopp(0x02, back));
                w.push(0xBE80_0300 | (EXEC_LO << 16) | 20);
                // Store v6 at tid*4
                w.push(vop2(0x1A, 4, 130, 0));
                w.extend([
                    0xE000_0000 | 0x1C << 18 | 1 << 12,
                    0x80 << 24 | (8 >> 2) << 16 | 6 << 8 | 4,
                    S_ENDPGM,
                ]);
                lower_validated(NativeProgram {
                    stage: HwStage::Cs,
                    wave64: false,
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
                    io: StageIo::Cs(ComputeIo {
                        rsrc2: 5 << 1 | 1 << 7,
                        threads: [THREADS, 1, 1],
                    }),
                    code: w.iter().flat_map(|x| x.to_le_bytes()).collect(),
                })
            };

            let sh_dyn = build_bench(false);
            let sh_fast = build_bench(true);
            let _one = crate::emit::host::GPU_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let host = device(false).expect("hardware SM 6.6 device");

            let measure = |shader: &HostShader| -> (f64, usize, Vec<u32>) {
                let (root, pso) = host.compute_pipeline(shader).expect("pso");
                let dev = &host.device;
                // SAFETY: D3D12 queue, timestamp query heap, descriptor heap, and readback setup on valid hardware device.
                unsafe {
                    let queue: ID3D12CommandQueue = dev
                        .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                            ..Default::default()
                        })
                        .unwrap();
                    let ts_freq = queue.GetTimestampFrequency().unwrap() as f64;
                    let alloc: ID3D12CommandAllocator =
                        dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                    let list: ID3D12GraphicsCommandList = dev
                        .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                        .unwrap();
                    let mut qheap: Option<ID3D12QueryHeap> = None;
                    dev.CreateQueryHeap(
                        &D3D12_QUERY_HEAP_DESC {
                            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                            Count: 2,
                            NodeMask: 0,
                        },
                        &mut qheap,
                    )
                    .unwrap();
                    let qheap = qheap.unwrap();
                    let qrb = buffer(dev, 256, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
                    let target = buffer(
                        dev,
                        4096,
                        D3D12_HEAP_TYPE_DEFAULT,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    );
                    let rb = buffer(dev, 4096, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
                    let zeros =
                        buffer(dev, 65536, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                    let heap: ID3D12DescriptorHeap = dev
                        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                            NumDescriptors: 1,
                            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                            NodeMask: 0,
                        })
                        .unwrap();
                    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: DXGI_FORMAT_R32_TYPELESS,
                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_UAV {
                                FirstElement: 0,
                                NumElements: 1024,
                                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                                ..Default::default()
                            },
                        },
                    };
                    dev.CreateUnorderedAccessView(
                        &target,
                        None,
                        Some(&uav),
                        heap.GetCPUDescriptorHandleForHeapStart(),
                    );
                    let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                    let mut val = 0u64;
                    let mut run_once = |reps: u32, copy_out: bool| -> f64 {
                        if val > 0 {
                            alloc.Reset().unwrap();
                            list.Reset(&alloc, None).unwrap();
                        }
                        list.SetDescriptorHeaps(&[Some(heap.clone())]);
                        list.SetComputeRootSignature(&root);
                        list.SetPipelineState(&pso);
                        let mut _scratch = Vec::new();
                        bind_test_compute_roots(dev, &list, shader, &heap, &zeros, None, None, &mut _scratch);
                        let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
                        for u in &shader.user_data {
                            if u.root == RootType::Constants {
                                ud[u.index as usize] = match u.dword {
                                    0 => 1.5f32.to_bits(),
                                    1 => 0.125f32.to_bits(),
                                    2 => MASK,
                                    _ => 0,
                                };
                            }
                        }
                        list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                        for _ in 0..reps {
                            list.Dispatch(GROUPS, 1, 1);
                        }
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                        list.ResolveQueryData(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &qrb, 0);
                        if copy_out {
                            let to_src = D3D12_RESOURCE_BARRIER {
                                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                                        pResource: std::mem::transmute_copy(&target),
                                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                                    }),
                                },
                            };
                            list.ResourceBarrier(&[to_src]);
                            list.CopyBufferRegion(&rb, 0, &target, 0, 256);
                        }
                        list.Close().unwrap();
                        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                        val += 1;
                        queue.Signal(&fence, val).unwrap();
                        while fence.GetCompletedValue() < val {
                            std::thread::yield_now();
                        }
                        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                        qrb.Map(0, None, Some(&mut ptr)).unwrap();
                        let ts = std::slice::from_raw_parts(ptr.cast::<u64>(), 2);
                        let ms = (ts[1].saturating_sub(ts[0]) as f64) * 1000.0 / ts_freq;
                        qrb.Unmap(0, None);
                        ms
                    };
                    let _ = run_once(2, false);
                    let mut samples = [0.0; 7];
                    for (i, s) in samples.iter_mut().enumerate() {
                        *s = run_once(8, i == 6);
                    }
                    samples.sort_by(f64::total_cmp);
                    let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                    rb.Map(0, None, Some(&mut ptr)).unwrap();
                    let out = std::slice::from_raw_parts(ptr.cast::<u32>(), 64).to_vec();
                    rb.Unmap(0, None);
                    (samples[3], shader.dxil.len(), out)
                }
            };

            let (dyn_ms, dyn_bytes, dyn_out) = measure(&sh_dyn);
            let (fast_ms, fast_bytes, fast_out) = measure(&sh_fast);
            assert_eq!(dyn_out, fast_out, "v_cmp_class_f32 fast path output mismatch");
            println!(
                "v_cmp_class_f32 (mask=0x207, 8x256x1M lanes, 8 dispatches): dynamic={dyn_ms:.2} ms ({dyn_bytes} B DXIL) -> const_fast={fast_ms:.2} ms ({fast_bytes} B DXIL), speedup={:.2}x [BIT-EXACT]",
                dyn_ms / fast_ms
            );
        }

        /// Verifies bit-exact SM 6.2 native `half` (`f16`) execution on RX 9070 XT
        /// (RDNA 4) against AMD carry-free RNE (`native_f16 = false`) across edge-case
        /// `v_cvt_f16_f32`, `v_add_f16`, and `v_mul_f16`, then benchmarks GPU throughput
        /// with D3D12 timestamp queries across 8×256×1M lanes.
        #[test]
        #[ignore = "RX 9070 XT GPU native_f16 verification & benchmark"]
        fn benchmark_rdna4_native_f16_on_gpu() {
            let _one = crate::emit::host::GPU_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let host = device(false).expect("hardware SM 6.6 device");

            // Part 1: Bit-exactness of `v_cvt_f16_f32`, `v_add_f16`, `v_mul_f16`.
            let build_pair = |body: &[u32]| -> (HostShader, HostShader) {
                let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
                let prev_f16 = crate::emit::lower::TEST_HOST_NATIVE_F16.replace(Some(false));
                let emu = build_cs(body);
                crate::emit::lower::TEST_HOST_NATIVE_F16.set(Some(true));
                let nat = build_cs(body);
                crate::emit::lower::TEST_HOST_NATIVE_F16.set(prev_f16);
                crate::emit::lower::TEST_HOST_AMD.set(prev_amd);
                (emu, nat)
            };

            let cvt_inputs: [u32; 28] = [
                0.0f32.to_bits(),
                (-0.0f32).to_bits(),
                0x0000_0001,
                0x8000_0001,
                0x3300_0000,
                0x3300_0001,
                0x3380_0000,
                0x33C0_0000,
                0x3420_0000,
                0x3460_0000,
                0x387F_EFFF,
                0x387F_F000,
                0x3880_0000,
                0x3F80_0000,
                0x3F80_1000,
                0x3F80_1001,
                0x3F80_3000,
                (-1.5f32).to_bits(),
                0.33333334f32.to_bits(),
                65504.0f32.to_bits(),
                0x477F_EFFF,
                0x477F_F000,
                0xC77F_F000,
                1e10f32.to_bits(),
                f32::INFINITY.to_bits(),
                f32::NEG_INFINITY.to_bits(),
                0x7FC0_0001,
                0x7F80_1234,
            ];
            let (cvt_emu, cvt_nat) = build_pair(&[vop1(0x00a, 0, vgpr(1))]);
            let cvt_cases: Vec<[u32; 4]> = cvt_inputs.iter().map(|&x| [x, 0, 0, 0]).collect();
            let got_emu = run_dwords(&host, &cvt_emu, &cvt_cases, 1).expect("cvt emu");
            let got_nat = run_dwords(&host, &cvt_nat, &cvt_cases, 1).expect("cvt nat");
            for (i, &inp) in cvt_inputs.iter().enumerate() {
                let e = (got_emu[i][0] & 0xFFFF) as u16;
                let n = (got_nat[i][0] & 0xFFFF) as u16;
                if f32::from_bits(inp).is_nan() {
                    assert!(
                        (n & 0x7C00) == 0x7C00 && (n & 0x03FF) != 0,
                        "native_f16 NaN {inp:#010x} -> {n:#06x}"
                    );
                } else {
                    assert_eq!(
                        n, e,
                        "native_f16 v_cvt_f16_f32 mismatch on {inp:#010x}: nat={n:#06x}, emu={e:#06x}"
                    );
                }
            }

            let h16_pairs: [(u16, u16); 16] = [
                (0x0000, 0x0000), // +0, +0
                (0x0000, 0x8000), // +0, -0
                (0x8000, 0x8000), // -0, -0
                (0x3C00, 0x3C00), // 1.0, 1.0
                (0x3C00, 0xBC00), // 1.0, -1.0
                (0x3555, 0x3800), // 1/3, 0.5
                (0x0001, 0x0001), // min subnormal
                (0x03FF, 0x0001), // subnormal -> min normal carry
                (0x0400, 0x8400), // min normal - min normal
                (0x7BFF, 0x3C00), // max finite, 1.0
                (0x7BFF, 0x7BFF), // overflow to +Inf
                (0xFBFF, 0x7BFF), // -max, +max
                (0x7C00, 0x3C00), // +Inf, 1.0
                (0x7C00, 0x0000), // +Inf, 0.0 (mul -> NaN)
                (0x7C00, 0xFC00), // +Inf, -Inf (add -> NaN)
                (0x7E00, 0x3C00), // qNaN, 1.0
            ];
            let pair_cases: Vec<[u32; 4]> = h16_pairs
                .iter()
                .map(|&(a, b)| [u32::from(a), u32::from(b), 0, 0])
                .collect();
            for (name, op) in [
                ("v_add_f16", 0x32u8),
                ("v_sub_f16", 0x33u8),
                ("v_subrev_f16", 0x34u8),
                ("v_mul_f16", 0x35u8),
            ] {
                let (emu, nat) = build_pair(&[vop2(op, 0, vgpr(1), 2)]);
                let got_e = run_dwords(&host, &emu, &pair_cases, 1).expect(name);
                let got_n = run_dwords(&host, &nat, &pair_cases, 1).expect(name);
                for (i, &(a, b)) in h16_pairs.iter().enumerate() {
                    let e = (got_e[i][0] & 0xFFFF) as u16;
                    let n = (got_n[i][0] & 0xFFFF) as u16;
                    let e_nan = (e & 0x7C00) == 0x7C00 && (e & 0x03FF) != 0;
                    let n_nan = (n & 0x7C00) == 0x7C00 && (n & 0x03FF) != 0;
                    if e_nan {
                        assert!(
                            n_nan,
                            "{name} NaN mismatch on ({a:#06x}, {b:#06x}): nat={n:#06x}, emu={e:#06x}"
                        );
                    } else {
                        assert_eq!(
                            n, e,
                            "{name} mismatch on ({a:#06x}, {b:#06x}): nat={n:#06x}, emu={e:#06x}"
                        );
                    }
                }
            }

            // Part 2: GPU timestamp throughput benchmark across 8×256×1M lanes.
            const THREADS: u32 = 64;
            const GROUPS: u32 = 16_384;
            const ITERS: u32 = 256;
            const EXEC_LO: u32 = 126;
            const VCC_LO: u32 = 106;
            const fn s_and_b32(sdst: u32, src0: u32, src1: u32) -> u32 {
                0x8000_0000 | 0x0E << 23 | sdst << 16 | src1 << 8 | src0
            }
            const fn sopp(op: u32, offset: i16) -> u32 {
                0xBF80_0000 | op << 16 | offset as u16 as u32
            }
            const fn vopc(op: u32, src0: u32, vsrc1: u32) -> u32 {
                0x7C00_0000 | op << 17 | (vsrc1 & 0xFF) << 9 | src0
            }

            let build_bench = |native_f16: bool| -> HostShader {
                let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
                let prev_f16 = crate::emit::lower::TEST_HOST_NATIVE_F16.replace(Some(native_f16));
                let mut w = vec![s_mov_b32(21, 5), s_mov_b32(5, 128)];
                w.extend_from_slice(&s_load_dwordx4(8, 4));
                w.extend([
                    vop1(0x006, 5, vgpr(0)),        // v5 = f32(tid)
                    vop2(0x08, 5, sgpr(2), 5),      // v5 = f32(tid) * 0.001
                    vop1(0x00a, 1, vgpr(5)),        // v1 = f16(v5)
                    vop1(0x00a, 6, sgpr(0)),        // v6 = f16(scale ~ 0.996)
                    vop1(0x00a, 7, sgpr(1)),        // v7 = f16(bias ~ 0.015625)
                    vop1(0x001, 2, 128),            // v2 = counter = 0
                    0xBE80_0300 | (20 << 16) | EXEC_LO,
                ]);
                let loop_start = w.len();
                for _ in 0..8 {
                    w.push(vop2(0x35, 1, vgpr(6), 1)); // v_mul_f16 v1, v6, v1
                    w.push(vop2(0x32, 1, vgpr(7), 1)); // v_add_f16 v1, v7, v1
                }
                w.push(vop2(0x25, 2, 129, 2));
                w.push(vopc(0xC4, 255, 256 + 2));
                w.push(ITERS);
                w.push(s_and_b32(EXEC_LO, EXEC_LO, VCC_LO));
                w.push(sopp(0x08, 1));
                let back = -((w.len() - loop_start + 1) as i16);
                w.push(sopp(0x02, back));
                w.push(0xBE80_0300 | (EXEC_LO << 16) | 20);
                w.push(vop1(0x00b, 1, vgpr(1))); // v_cvt_f32_f16 v1, v1
                w.push(vop2(0x1A, 4, 130, 0));
                w.extend([
                    0xE000_0000 | 0x1C << 18 | 1 << 12,
                    0x80 << 24 | (8 >> 2) << 16 | 1 << 8 | 4,
                    S_ENDPGM,
                ]);
                let sh = lower_validated(NativeProgram {
                    stage: HwStage::Cs,
                    wave64: false,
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
                    io: StageIo::Cs(ComputeIo {
                        rsrc2: 5 << 1 | 1 << 7,
                        threads: [THREADS, 1, 1],
                    }),
                    code: w.iter().flat_map(|x| x.to_le_bytes()).collect(),
                });
                crate::emit::lower::TEST_HOST_NATIVE_F16.set(prev_f16);
                crate::emit::lower::TEST_HOST_AMD.set(prev_amd);
                sh
            };

            let sh_emu = build_bench(false);
            let sh_nat = build_bench(true);

            let measure = |shader: &HostShader| -> (f64, usize, Vec<u32>) {
                let (root, pso) = host.compute_pipeline(shader).expect("pso");
                let dev = &host.device;
                // SAFETY: D3D12 compute dispatch + timestamp query + readback on live device.
                unsafe {
                    let queue: ID3D12CommandQueue = dev
                        .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                            ..Default::default()
                        })
                        .unwrap();
                    let ts_freq = queue.GetTimestampFrequency().unwrap() as f64;
                    let alloc: ID3D12CommandAllocator =
                        dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                    let list: ID3D12GraphicsCommandList = dev
                        .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                        .unwrap();
                    let mut qheap: Option<ID3D12QueryHeap> = None;
                    dev.CreateQueryHeap(
                        &D3D12_QUERY_HEAP_DESC {
                            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                            Count: 2,
                            NodeMask: 0,
                        },
                        &mut qheap,
                    )
                    .unwrap();
                    let qheap = qheap.unwrap();
                    let qrb = buffer(dev, 256, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
                    let target = buffer(dev, 4096, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                    let rb = buffer(dev, 4096, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
                    let zeros = buffer(dev, 65536, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                    let heap: ID3D12DescriptorHeap = dev
                        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                            NumDescriptors: 1,
                            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                            NodeMask: 0,
                        })
                        .unwrap();
                    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: DXGI_FORMAT_R32_TYPELESS,
                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_UAV {
                                FirstElement: 0,
                                NumElements: 1024,
                                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                                ..Default::default()
                            },
                        },
                    };
                    dev.CreateUnorderedAccessView(&target, None, Some(&uav), heap.GetCPUDescriptorHandleForHeapStart());
                    let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                    let mut val = 0u64;
                    let mut run_once = |reps: u32, copy_out: bool| -> f64 {
                        if val > 0 {
                            alloc.Reset().unwrap();
                            list.Reset(&alloc, None).unwrap();
                        }
                        list.SetDescriptorHeaps(&[Some(heap.clone())]);
                        list.SetComputeRootSignature(&root);
                        list.SetPipelineState(&pso);
                        let mut _scratch = Vec::new();
                        bind_test_compute_roots(dev, &list, shader, &heap, &zeros, None, None, &mut _scratch);
                        let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
                        for u in &shader.user_data {
                            if u.root == RootType::Constants {
                                ud[u.index as usize] = match u.dword {
                                    0 => 0.99609375f32.to_bits(),
                                    1 => 0.015625f32.to_bits(),
                                    2 => 0.0009765625f32.to_bits(),
                                    _ => 0,
                                };
                            }
                        }
                        list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                        for _ in 0..reps {
                            list.Dispatch(GROUPS, 1, 1);
                        }
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                        list.ResolveQueryData(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &qrb, 0);
                        if copy_out {
                            let to_src = D3D12_RESOURCE_BARRIER {
                                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                                        pResource: std::mem::transmute_copy(&target),
                                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                                    }),
                                },
                            };
                            list.ResourceBarrier(&[to_src]);
                            list.CopyBufferRegion(&rb, 0, &target, 0, 256);
                        }
                        list.Close().unwrap();
                        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                        val += 1;
                        queue.Signal(&fence, val).unwrap();
                        while fence.GetCompletedValue() < val {
                            std::thread::yield_now();
                        }
                        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                        qrb.Map(0, None, Some(&mut ptr)).unwrap();
                        let ts = std::slice::from_raw_parts(ptr.cast::<u64>(), 2);
                        let ms = (ts[1].saturating_sub(ts[0]) as f64) * 1000.0 / ts_freq;
                        qrb.Unmap(0, None);
                        ms
                    };
                    let _ = run_once(2, false);
                    let mut samples = [0.0; 7];
                    for (i, s) in samples.iter_mut().enumerate() {
                        *s = run_once(8, i == 6);
                    }
                    samples.sort_by(f64::total_cmp);
                    let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                    rb.Map(0, None, Some(&mut ptr)).unwrap();
                    let out = std::slice::from_raw_parts(ptr.cast::<u32>(), 64).to_vec();
                    rb.Unmap(0, None);
                    (samples[3], shader.dxil.len(), out)
                }
            };

            let (emu_ms, emu_bytes, emu_out) = measure(&sh_emu);
            let (nat_ms, nat_bytes, nat_out) = measure(&sh_nat);
            assert_eq!(emu_out, nat_out, "native_f16 loop output mismatch vs carry-free RNE");
            println!(
                "RDNA4 native_f16 (v_mul_f16+v_add_f16, 8x256x1M lanes, 8 dispatches): carry_free={emu_ms:.2} ms ({emu_bytes} B DXIL) -> native_f16={nat_ms:.2} ms ({nat_bytes} B DXIL), speedup={:.2}x [100% BIT-EXACT]",
                emu_ms / nat_ms
            );
        }

        /// Benchmarks selective RDNA 4 fast-FP (`VICTORYX_AMD_FAST_FP`: LLVM `0x1f` +
        /// non-strict `FMad` contraction) on a heavy `v_mul_f32 + v_add_f32` loop
        /// across 8×256×1M lanes on RX 9070 XT with D3D12 GPU timestamp queries and
        /// numerical readback verification.
        #[test]
        #[ignore = "RX 9070 XT GPU AMD_FAST_FP verification & benchmark"]
        fn benchmark_rdna4_amd_fast_fp_on_gpu() {
            const THREADS: u32 = 64;
            const GROUPS: u32 = 16_384;
            const ITERS: u32 = 256;
            const EXEC_LO: u32 = 126;
            const VCC_LO: u32 = 106;
            const fn s_and_b32(sdst: u32, src0: u32, src1: u32) -> u32 {
                0x8000_0000 | 0x0E << 23 | sdst << 16 | src1 << 8 | src0
            }
            const fn sopp(op: u32, offset: i16) -> u32 {
                0xBF80_0000 | op << 16 | offset as u16 as u32
            }
            const fn vopc(op: u32, src0: u32, vsrc1: u32) -> u32 {
                0x7C00_0000 | op << 17 | (vsrc1 & 0xFF) << 9 | src0
            }

            let build_bench = |fast_fp: bool| -> HostShader {
                let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
                let prev_r4 = crate::emit::lower::TEST_HOST_AMD_RDNA4.replace(Some(fast_fp));
                let prev_fp = crate::emit::lower::TEST_AMD_FAST_FP.replace(Some(fast_fp));
                let mut w = vec![s_mov_b32(21, 5), s_mov_b32(5, 128)];
                w.extend_from_slice(&s_load_dwordx4(8, 4));
                w.extend([
                    vop1(0x006, 5, vgpr(0)),        // v5 = f32(tid)
                    vop2(0x08, 1, sgpr(2), 5),      // v1 = f32(tid) * 0.01
                    vop2(0x03, 6, sgpr(1), 1),      // v6 = v1 + bias
                    vop2(0x03, 7, sgpr(1), 6),      // v7 = v6 + bias
                    vop2(0x03, 8, sgpr(1), 7),      // v8 = v7 + bias
                    vop1(0x001, 2, 128),            // v2 = counter = 0
                    0xBE80_0300 | (20 << 16) | EXEC_LO,
                ]);
                // 4 independent `fmul + fadd` chains × 4 unrolls = 16 fmul+fadd/iter
                // so ALU throughput (FMad contraction + dual-issue) dominates over latency.
                let loop_start = w.len();
                for _ in 0..4 {
                    for acc in [1u8, 6u8, 7u8, 8u8] {
                        w.push(vop2(0x08, 3, sgpr(0), acc)); // v3 = acc * scale
                        w.push(vop2(0x03, acc, sgpr(1), 3)); // acc = v3 + bias
                    }
                }
                w.push(vop2(0x25, 2, 129, 2));
                w.push(vopc(0xC4, 255, 256 + 2));
                w.push(ITERS);
                w.push(s_and_b32(EXEC_LO, EXEC_LO, VCC_LO));
                w.push(sopp(0x08, 1));
                let back = -((w.len() - loop_start + 1) as i16);
                w.push(sopp(0x02, back));
                w.push(0xBE80_0300 | (EXEC_LO << 16) | 20);
                // Combine all 4 accumulators so none are DCE'd.
                w.push(vop2(0x03, 1, vgpr(6), 1));
                w.push(vop2(0x03, 7, vgpr(8), 7));
                w.push(vop2(0x03, 1, vgpr(7), 1));
                w.push(vop2(0x1A, 4, 130, 0));
                w.extend([
                    0xE000_0000 | 0x1C << 18 | 1 << 12,
                    0x80 << 24 | (8 >> 2) << 16 | 1 << 8 | 4,
                    S_ENDPGM,
                ]);
                let sh = lower_validated(NativeProgram {
                    stage: HwStage::Cs,
                    wave64: false,
                    vgprs: 10,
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
                    io: StageIo::Cs(ComputeIo {
                        rsrc2: 5 << 1 | 1 << 7,
                        threads: [THREADS, 1, 1],
                    }),
                    code: w.iter().flat_map(|x| x.to_le_bytes()).collect(),
                });
                crate::emit::lower::TEST_AMD_FAST_FP.set(prev_fp);
                crate::emit::lower::TEST_HOST_AMD_RDNA4.set(prev_r4);
                crate::emit::lower::TEST_HOST_AMD.set(prev_amd);
                sh
            };

            let sh_strict = build_bench(false);
            let sh_fast = build_bench(true);
            let _one = crate::emit::host::GPU_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let host = device(false).expect("hardware SM 6.6 device");

            let measure = |shader: &HostShader| -> (f64, usize, Vec<f32>) {
                let (root, pso) = host.compute_pipeline(shader).expect("pso");
                let dev = &host.device;
                // SAFETY: D3D12 compute dispatch + timestamp query + readback on live device.
                unsafe {
                    let queue: ID3D12CommandQueue = dev
                        .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                            ..Default::default()
                        })
                        .unwrap();
                    let ts_freq = queue.GetTimestampFrequency().unwrap() as f64;
                    let alloc: ID3D12CommandAllocator =
                        dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                    let list: ID3D12GraphicsCommandList = dev
                        .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                        .unwrap();
                    let mut qheap: Option<ID3D12QueryHeap> = None;
                    dev.CreateQueryHeap(
                        &D3D12_QUERY_HEAP_DESC {
                            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                            Count: 2,
                            NodeMask: 0,
                        },
                        &mut qheap,
                    )
                    .unwrap();
                    let qheap = qheap.unwrap();
                    let qrb = buffer(dev, 256, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
                    let target = buffer(dev, 4096, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                    let rb = buffer(dev, 4096, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
                    let zeros = buffer(dev, 65536, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                    let heap: ID3D12DescriptorHeap = dev
                        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                            NumDescriptors: 1,
                            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                            NodeMask: 0,
                        })
                        .unwrap();
                    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: DXGI_FORMAT_R32_TYPELESS,
                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_UAV {
                                FirstElement: 0,
                                NumElements: 1024,
                                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                                ..Default::default()
                            },
                        },
                    };
                    dev.CreateUnorderedAccessView(&target, None, Some(&uav), heap.GetCPUDescriptorHandleForHeapStart());
                    let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                    let mut val = 0u64;
                    let mut run_once = |reps: u32, copy_out: bool| -> f64 {
                        if val > 0 {
                            alloc.Reset().unwrap();
                            list.Reset(&alloc, None).unwrap();
                        }
                        list.SetDescriptorHeaps(&[Some(heap.clone())]);
                        list.SetComputeRootSignature(&root);
                        list.SetPipelineState(&pso);
                        let mut _scratch = Vec::new();
                        bind_test_compute_roots(dev, &list, shader, &heap, &zeros, None, None, &mut _scratch);
                        let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
                        for u in &shader.user_data {
                            if u.root == RootType::Constants {
                                ud[u.index as usize] = match u.dword {
                                    0 => 0.9995f32.to_bits(),
                                    1 => 0.0013f32.to_bits(),
                                    2 => 0.01f32.to_bits(),
                                    _ => 0,
                                };
                            }
                        }
                        list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                        for _ in 0..reps {
                            list.Dispatch(GROUPS, 1, 1);
                        }
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                        list.ResolveQueryData(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &qrb, 0);
                        if copy_out {
                            let to_src = D3D12_RESOURCE_BARRIER {
                                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                                        pResource: std::mem::transmute_copy(&target),
                                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                                    }),
                                },
                            };
                            list.ResourceBarrier(&[to_src]);
                            list.CopyBufferRegion(&rb, 0, &target, 0, 256);
                        }
                        list.Close().unwrap();
                        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                        val += 1;
                        queue.Signal(&fence, val).unwrap();
                        while fence.GetCompletedValue() < val {
                            std::thread::yield_now();
                        }
                        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                        qrb.Map(0, None, Some(&mut ptr)).unwrap();
                        let ts = std::slice::from_raw_parts(ptr.cast::<u64>(), 2);
                        let ms = (ts[1].saturating_sub(ts[0]) as f64) * 1000.0 / ts_freq;
                        qrb.Unmap(0, None);
                        ms
                    };
                    let _ = run_once(2, false);
                    let mut samples = [0.0; 7];
                    for (i, s) in samples.iter_mut().enumerate() {
                        *s = run_once(8, i == 6);
                    }
                    samples.sort_by(f64::total_cmp);
                    let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                    rb.Map(0, None, Some(&mut ptr)).unwrap();
                    let out = std::slice::from_raw_parts(ptr.cast::<f32>(), 64).to_vec();
                    rb.Unmap(0, None);
                    (samples[3], shader.dxil.len(), out)
                }
            };

            let (strict_ms, strict_bytes, strict_out) = measure(&sh_strict);
            let (fast_ms, fast_bytes, fast_out) = measure(&sh_fast);
            let mut max_rel_err = 0.0f32;
            for (i, (&s, &f)) in strict_out.iter().zip(&fast_out).enumerate() {
                assert!(f.is_finite(), "fast_fp lane {i} produced non-finite {f}");
                let rel = (s - f).abs() / s.abs().max(1e-6);
                max_rel_err = max_rel_err.max(rel);
                assert!(rel < 1e-4, "fast_fp lane {i} diverged: strict={s} fast={f} rel={rel}");
            }
            println!(
                "RDNA4 AMD_FAST_FP (8x256x1M fmul+fadd, 8 dispatches): strict={strict_ms:.2} ms ({strict_bytes} B DXIL) -> fast_fp={fast_ms:.2} ms ({fast_bytes} B DXIL), speedup={:.2}x, max_rel_err={max_rel_err:.2e} [VERIFIED]",
                strict_ms / fast_ms
            );
        }

        /// Benchmarks `Arkenoz #1088` (`raw_buffer_load_dwords` + `add_cannot_wrap`):
        /// compares a 256-iter `s_buffer_load_dwordx16` loop on a shifted raw SRV when
        /// `soffset` is provably non-wrapping (`(iter & 15) << 6`, 4× `RawBufferLoad(mask=15)`
        /// and folded wrap guards) vs unprovable (`(iter << 6) + s0`, 16× scalar
        /// `RawBufferLoad(mask=1)` and 16 wrap guards) on RX 9070 XT using GPU timestamps.
        #[test]
        #[ignore = "RX 9070 XT GPU throughput benchmark"]
        fn benchmark_raw_buffer_load_vec4_shifted_on_gpu() {
            const THREADS: u32 = 64;
            const GROUPS: u32 = 16_384;
            const ITERS: u32 = 256;
            const fn sop2(op: u32, sdst: u32, ssrc0: u32, ssrc1: u32) -> u32 {
                0x8000_0000 | (op << 23) | (sdst << 16) | (ssrc1 << 8) | ssrc0
            }
            const fn sopc(op: u32, ssrc0: u32, ssrc1: u32) -> u32 {
                0xBF00_0000 | (op << 16) | (ssrc1 << 8) | ssrc0
            }
            const fn sopp(op: u32, offset: i16) -> u32 {
                0xBF80_0000 | op << 16 | offset as u16 as u32
            }
            // SMEM s_buffer_load_dwordx16 (op = 0x0C): sbase = srsrc >> 1, sdata = sdst, soffset = sgpr
            const fn s_buffer_load_dwordx16(sdst: u8, srsrc: u8, soff: u8) -> [u32; 2] {
                [
                    0x3D << 26 | 0x0C << 18 | (sdst as u32) << 6 | ((srsrc as u32) >> 1),
                    (soff as u32) << 25,
                ]
            }

            let build_bench = |aligned_vec4: bool| -> HostShader {
                let mut w = vec![s_mov_b32(21, 5), s_mov_b32(5, 128)];
                // s8..s11 = UAV out (slot 0), s12..s15 = SRV in (slot 1 at +32 bytes in table)
                w.extend_from_slice(&s_load_dwordx4(8, 4));
                w.extend_from_slice(&[
                    0x3D << 26 | 0x02 << 18 | (12u32) << 6 | (4u32 >> 1),
                    (125 << 25) | 32,
                ]);
                w.extend([
                    s_mov_b32(22, 128), // s22 = iter = 0
                    s_mov_b32(23, 128), // s23 = acc = 0
                ]);
                let loop_start = w.len();
                if aligned_vec4 {
                    // s24 = (s22 & 15) << 6  (64-byte aligned, bounded <= 960 -> 4x mask=15, 0 wrap guards!)
                    w.push(sop2(0x0E, 24, 22, 128 + 15)); // s_and_b32 s24, s22, 15
                    w.push(sop2(0x1E, 24, 24, 128 + 6));  // s_lshl_b32 s24, s24, 6
                } else {
                    // s24 = (s22 << 6) + s0  (dynamic s0 -> unprovable wrap -> 16x mask=1 + 16 wrap guards!)
                    w.push(sop2(0x1E, 24, 22, 128 + 6));  // s_lshl_b32 s24, s22, 6
                    w.push(sop2(0x00, 24, 24, 0));        // s_add_u32 s24, s24, s0
                }
                w.extend_from_slice(&s_buffer_load_dwordx16(32, 12, 24));
                for k in 0..16u32 {
                    w.push(sop2(0x00, 23, 23, 32 + k)); // s23 += s[32+k]
                }
                w.push(sop2(0x00, 22, 22, 129)); // s22 += 1
                w.push(sopc(0x0A, 22, 255)); // s_cmp_lt_u32 s22, ITERS
                w.push(ITERS);
                let back = -((w.len() - loop_start + 1) as i16);
                w.push(sopp(0x05, back)); // s_cbranch_scc1 loop_start
                // Store s23 + tid at tid*4
                w.push(vop2(0x25, 3, sgpr(23), 0));
                w.push(vop2(0x1A, 4, 130, 0));
                w.extend([
                    0xE000_0000 | 0x1C << 18 | 1 << 12,
                    0x80 << 24 | (8 >> 2) << 16 | 3 << 8 | 4,
                    S_ENDPGM,
                ]);
                lower_validated(NativeProgram {
                    stage: HwStage::Cs,
                    wave64: false,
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
                    used: vec![
                        UsedResource {
                            kind: ResourceType::Uav,
                            root: RootType::Table,
                            table_offset_dwords: 0,
                            lower_bound: 0,
                            stride: 0,
                            dwords: 4,
                            user_data: 4,
                            slot: 1,
                        },
                        UsedResource {
                            kind: ResourceType::Srv,
                            root: RootType::Table,
                            table_offset_dwords: 8,
                            lower_bound: 0,
                            stride: 0,
                            dwords: 4,
                            user_data: 4,
                            slot: 1,
                        },
                    ],
                    io: StageIo::Cs(ComputeIo {
                        rsrc2: 5 << 1 | 1 << 7,
                        threads: [THREADS, 1, 1],
                    }),
                    code: w.iter().flat_map(|x| x.to_le_bytes()).collect(),
                })
            };

            let sh_scalar = build_bench(false);
            let sh_vec4 = build_bench(true);
            let _one = crate::emit::host::GPU_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let host = device(false).expect("hardware SM 6.6 device");

            let measure = |shader: &HostShader| -> (f64, usize) {
                let (root, pso) = host.compute_pipeline(shader).expect("pso");
                let dev = &host.device;
                // SAFETY: valid D3D12 command queue, timestamp query heap, and raw SRV/UAV setup.
                unsafe {
                    let queue: ID3D12CommandQueue = dev
                        .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                            ..Default::default()
                        })
                        .unwrap();
                    let ts_freq = queue.GetTimestampFrequency().unwrap() as f64;
                    let alloc: ID3D12CommandAllocator =
                        dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                    let list: ID3D12GraphicsCommandList = dev
                        .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                        .unwrap();
                    let mut qheap: Option<ID3D12QueryHeap> = None;
                    dev.CreateQueryHeap(
                        &D3D12_QUERY_HEAP_DESC {
                            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                            Count: 2,
                            NodeMask: 0,
                        },
                        &mut qheap,
                    )
                    .unwrap();
                    let qheap = qheap.unwrap();
                    let qrb = buffer(dev, 256, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
                    let target = buffer(dev, 4096, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                    let src = buffer(dev, 65536, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                    let zeros = buffer(dev, 65536, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                    let heap: ID3D12DescriptorHeap = dev
                        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                            NumDescriptors: 2,
                            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                            NodeMask: 0,
                        })
                        .unwrap();
                    let inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
                    let base = heap.GetCPUDescriptorHandleForHeapStart().ptr;
                    dev.CreateUnorderedAccessView(
                        &target,
                        None,
                        Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: DXGI_FORMAT_R32_TYPELESS,
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV {
                                    FirstElement: 0,
                                    NumElements: 1024,
                                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                                    ..Default::default()
                                },
                            },
                        }),
                        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base },
                    );
                    dev.CreateShaderResourceView(
                        &src,
                        Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: DXGI_FORMAT_R32_TYPELESS,
                            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_SRV {
                                    FirstElement: 0,
                                    NumElements: 16384,
                                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                                    ..Default::default()
                                },
                            },
                        }),
                        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + inc },
                    );
                    let table_up = buffer(dev, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                    let mut p: *mut std::ffi::c_void = std::ptr::null_mut();
                    table_up.Map(0, None, Some(&mut p)).unwrap();
                    let tw = std::slice::from_raw_parts_mut(p.cast::<u32>(), 4);
                    tw[0] = 0;
                    tw[1] = 1;
                    table_up.Unmap(0, None);

                    let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                    let mut val = 0u64;
                    let mut run_once = |reps: u32| -> f64 {
                        if val > 0 {
                            alloc.Reset().unwrap();
                            list.Reset(&alloc, None).unwrap();
                        }
                        list.SetDescriptorHeaps(&[Some(heap.clone())]);
                        list.SetComputeRootSignature(&root);
                        list.SetPipelineState(&pso);
                        let mut _scratch = Vec::new();
                        bind_test_compute_roots(
                            dev,
                            &list,
                            shader,
                            &heap,
                            &zeros,
                            Some(&table_up),
                            Some(1),
                            &mut _scratch,
                        );
                        let ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
                        list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                        for _ in 0..reps {
                            list.Dispatch(GROUPS, 1, 1);
                        }
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                        list.ResolveQueryData(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &qrb, 0);
                        list.Close().unwrap();
                        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                        val += 1;
                        queue.Signal(&fence, val).unwrap();
                        while fence.GetCompletedValue() < val {
                            std::thread::yield_now();
                        }
                        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                        qrb.Map(0, None, Some(&mut ptr)).unwrap();
                        let ts = std::slice::from_raw_parts(ptr.cast::<u64>(), 2);
                        let ms = (ts[1].saturating_sub(ts[0]) as f64) * 1000.0 / ts_freq;
                        qrb.Unmap(0, None);
                        ms
                    };
                    let _ = run_once(2);
                    let mut samples = [0.0; 7];
                    for s in &mut samples {
                        *s = run_once(8);
                    }
                    samples.sort_by(f64::total_cmp);
                    (samples[3], shader.dxil.len())
                }
            };

            let (sc_ms, sc_bytes) = measure(&sh_scalar);
            let (v4_ms, v4_bytes) = measure(&sh_vec4);
            println!(
                "s_buffer_load_dwordx16 shifted (256x1M lanes, 8 dispatches): scalar16={sc_ms:.2} ms ({sc_bytes} B DXIL) -> vec4x4={v4_ms:.2} ms ({v4_bytes} B DXIL), speedup={:.2}x",
                sc_ms / v4_ms
            );
        }
    }
}
