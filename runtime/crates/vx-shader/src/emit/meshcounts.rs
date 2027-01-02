//! A mesh program's own counts in place of the declared maxima
//! (`REVIVE_MESH_EXACT`, `super::super::meshexact`): the lowering's side.
//!
//! Adapted from `iceboerg00/larp-amd` (GPL-3.0-or-later).
//!
//! - [`Lower::mesh_counts_at`] runs at the exit of the plan's block D, which
//!   every lane runs once before any export: with `1` it makes the count
//!   call and the culls there.
//! - The exports read the counts there ([`Lower::mesh_check_primitive`] and
//!   the guards in `export` / `emit_indices`).
//! - [`settled`] tallies each program by class and, in verify, lowers the
//!   exact form as well and compares the two.

use super::super::bitcode::{Attr, Bin, Term, V, pred};
use super::super::meshexact::{self, MeshExact, Shape};
use super::{Lower, Lowered, Parts, Why};

impl Lower<'_> {
    /// Whether the count call and the culls wait for the plan's block
    /// (`REVIVE_MESH_EXACT=1` and a plan that holds). First drops a plan whose
    /// block lies behind a branch a stripped form left out, or not every
    /// lane runs.
    pub(super) fn mesh_exact_live(&mut self) -> bool {
        if let Some(plan) = self.mesh_plan {
            let why = if self.inner.get(plan.block).copied().flatten().is_some() {
                Some("gone region")
            } else if !self
                .whole_blocks()
                .is_some_and(|all| all.get(plan.block).copied().unwrap_or(false))
            {
                Some("not every lane")
            } else {
                None
            };
            if let Some(why) = why {
                self.mesh_plan = None;
                self.mesh_class = Some(why);
            }
        }
        self.mesh_mode == MeshExact::Live && self.mesh_plan.is_some()
    }

    /// The count call was made in DXIL block `block`.
    pub(super) fn mesh_counted(&mut self, block: usize) {
        self.mesh_call = Some(block);
        self.mesh_shape.count_calls += 1;
    }

    /// An output write was made in the current block: 0 a vertex output, 1 a
    /// primitive output, 2 indices.
    pub(super) fn mesh_wrote(&mut self, kind: u8) {
        self.mesh_writes.push(self.cur);
        match kind {
            0 => self.mesh_shape.vertex_stores += 1,
            1 => self.mesh_shape.primitive_stores += 1,
            _ => self.mesh_shape.index_writes += 1,
        }
    }

    /// At the exit of the plan's block (the current block): the program's
    /// own counts, clamped to the declared maxima, and what the mode does
    /// with them.
    pub(super) fn mesh_counts_at(&mut self) -> Result<(), Why> {
        let Some(plan) = self.mesh_plan else { return Ok(()) };
        let mesh = self.s.mesh.ok_or("mesh counts outside a mesh program")?;
        let counts = match (self.i32_of(plan.vertices), self.i32_of(plan.primitives)) {
            (Ok(v), Ok(p)) => Some((v, p)),
            _ => None,
        };
        let Some((vr, pr)) = counts else {
            // No value to take: the maxima, as without the switch (the call here
            // with mode 1, where the entry block has none).
            self.mesh_plan = None;
            self.mesh_class = Some("count value missing");
            if self.mesh_mode == MeshExact::Live {
                let void = self.s.t.void;
                let (v, p) = (self.s.m.i32(mesh.max_vertices), self.s.m.i32(mesh.max_primitives));
                let c = self.cur;
                self.s.op(c, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[v, p]);
                self.mesh_counted(c);
                self.mesh_pre_cull(mesh, p, false);
            }
            return Ok(());
        };
        let c = self.cur;
        let (mv, mp) = (self.s.m.i32(mesh.max_vertices), self.s.m.i32(mesh.max_primitives));
        let v_in = self.s.m.cmp(c, pred::IULT, vr, mv);
        let v = self.s.m.select(c, v_in, vr, mv);
        let p_in = self.s.m.cmp(c, pred::IULT, pr, mp);
        let p = self.s.m.select(c, p_in, pr, mp);
        // DXIL MeshShader spec forbids emitting indices when numVertices == 0:
        // clamp numPrimitives to 0 whenever numVertices == 0 so mesh_pre_cull
        // never calls emitIndices(_, 0, 0, 0) out of bounds.
        let zero = self.s.m.i32(0);
        let v_zero = self.s.m.cmp(c, pred::EQ, v, zero);
        let p = self.s.m.select(c, v_zero, zero, p);
        // Multi-wave threadgroup uniformity guard (DirectX-Specs/d3d/MeshShader.md):
        // when counts are not provably group-uniform and threads > host_wave_size,
        // broadcast thread 0's counts through 2 reserved LDS dwords + group sync.
        let (v, p) = if let Some(slot) = self.mesh_count_lds {
            let flat = self.mesh_thread();
            let is_t0 = self.s.m.cmp(self.cur, pred::EQ, flat, zero);
            let at = self.begin_guarded(Some(is_t0));
            let lds = self.s.lds();
            let k0 = self.s.m.i32(slot);
            let p0 = self.s.m.element(self.cur, lds, k0);
            self.s.m.store(self.cur, p0, v);
            let k1 = self.s.m.i32(slot + 1);
            let p1 = self.s.m.element(self.cur, lds, k1);
            self.s.m.store(self.cur, p1, p);
            self.end_guarded(at, &[]);
            let c2 = self.cur;
            let mode = self.s.m.i32(super::MEETING_MODE);
            let void = self.s.t.void;
            self.s.op(c2, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
            let p0 = self.s.m.element(c2, lds, k0);
            let bv = self.s.m.load(c2, p0);
            let p1 = self.s.m.element(c2, lds, k1);
            let bp = self.s.m.load(c2, p1);
            (bv, bp)
        } else {
            (v, p)
        };
        let c = self.cur;
        self.mesh_counts_set = Some((v, p));
        if self.mesh_mode == MeshExact::Live {
            let void = self.s.t.void;
            self.s.op(c, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[v, p]);
            self.mesh_counted(c);
            // the culls of the primitives below the count, before any lane exports its own
            self.mesh_pre_cull(mesh, p, true);
        }
        Ok(())
    }

    /// At a lane's primitive export (inside its guard), `culled` today's cull
    /// and `indices` the corners: with `1`, also culls any primitive naming a
    /// vertex at or past the program's own vertex count.
    pub(super) fn mesh_check_primitive(&mut self, culled: V, indices: [V; 3]) -> V {
        let Some((v, _)) = self.mesh_counts_set else { return culled };
        if self.mesh_mode != MeshExact::Live {
            return culled;
        }
        let c = self.cur;
        let mut past = self.s.m.cmp(c, pred::IUGE, indices[0], v);
        for &i in &indices[1..] {
            let k = self.s.m.cmp(c, pred::IUGE, i, v);
            past = self.s.m.bin(c, Bin::Or, past, k);
        }
        self.s.m.bin(c, Bin::Or, culled, past)
    }

    /// Verify (the switch, whatever mode this lowering runs in): what
    /// [`settled`] compares. `None` for every other program or mode.
    pub(super) fn mesh_shape_now(&self) -> Option<Shape> {
        let mesh = self.s.mesh?;
        if self.mesh_class.is_none() || meshexact::mesh_exact_setting().0 != MeshExact::Verify {
            return None;
        }
        let mut shape = self.mesh_shape.clone();
        shape.outputs = self.s.outputs.clone();
        shape.prims = self.s.prims.clone();
        shape.max = (mesh.max_vertices, mesh.max_primitives);
        shape.wave = self.s.wave_size;
        shape.dominated = self.mesh_call.is_some_and(|call| {
            let succ: Vec<Vec<usize>> = (0..self.s.m.block_count())
                .map(|b| match self.s.m.term(b) {
                    Some(Term::Br(t)) => vec![t],
                    Some(Term::CondBr(_, t, f)) => vec![t, f],
                    _ => Vec::new(),
                })
                .collect();
            meshexact::dominates_all(&succ, self.s.entry, call, &self.mesh_writes)
        });
        Some(shape)
    }
}

/// A mesh program lowered with the switch set (not verify's second
/// lowering): counted by class; in verify, with a plan, its exact form
/// lowered too and compared (`shape_mismatch` when they differ: other
/// outputs, maxima, wave size, a count call other than one, other numbers
/// of output writes, or an exact call that does not dominate every write;
/// or the exact form not lowered at all).
pub(super) fn settled(parts: &Parts, l: &Lowered) {
    let Some(class) = l.mesh_class else { return };
    meshexact::tally(class);
    if meshexact::mesh_exact() != MeshExact::Verify || (class != "exact" && class != "exact (broadcast)") {
        return;
    }
    let Some(mine) = &l.mesh_shape else { return };
    let other = meshexact::with_mode(MeshExact::Live, || super::lower(parts));
    let same = match other {
        Ok(o) => {
            matches!(o.mesh_class, Some("exact" | "exact (broadcast)"))
                && o.mesh_shape.as_ref().is_some_and(|s| alike(mine, s))
        }
        Err(_) => false,
    };
    meshexact::tally_shape(same, crate::emit::by_hash::current_hash());
}

/// The maxima form `a` and the exact form `b` of one program agree.
fn alike(a: &Shape, b: &Shape) -> bool {
    a.count_calls == 1
        && b.count_calls == 1
        && a.vertex_stores == b.vertex_stores
        && a.primitive_stores == b.primitive_stores
        && a.index_writes == b.index_writes
        && a.outputs == b.outputs
        && a.prims == b.prims
        && a.max == b.max
        && a.wave == b.wave
        && b.dominated
}

// Regression coverage for hodenbaer #1505 (`bbc49597`) via `skuza-oss/vodka` (GPL-3.0-or-later).
#[cfg(all(test, panic = "unwind"))]
mod worker_unwind {
    use super::{MeshExact, meshexact};
    use std::panic::{catch_unwind, panic_any};

    #[test]
    fn failed_exact_lowering_restores_verify_then_releases_the_override() {
        assert!(!meshexact::forced());
        meshexact::with_mode(MeshExact::Verify, || {
            let failed = catch_unwind(|| {
                meshexact::with_mode(MeshExact::Live, || panic_any(meshexact::mesh_exact()))
            })
            .unwrap_err();
            assert_eq!(failed.downcast_ref(), Some(&MeshExact::Live));
            assert!(meshexact::forced());
            assert_eq!(meshexact::mesh_exact(), MeshExact::Verify);
        });
        assert!(!meshexact::forced());

        let failed = catch_unwind(|| {
            meshexact::with_mode(MeshExact::Verify, || panic_any(meshexact::forced()))
        })
        .unwrap_err();
        assert_eq!(failed.downcast_ref(), Some(&true));
        assert!(!meshexact::forced());
    }
}

#[cfg(test)]
mod wave32_multi_wave_tests {
    use super::{MeshExact, Parts, meshexact};
    use crate::native::{HwStage, MeshIo, NativeProgram, RootParam, RootType, StageIo};

    fn lower_multi_wave_mesh(threads: u32, prologue: &[u32]) -> (Option<&'static str>, Vec<String>, Vec<u8>) {
        let lowered = crate::with_translation_setting(&super::super::TEST_HOST_WAVE32, Some(true), || {
            meshexact::with_mode(MeshExact::Live, || lower_mesh(threads, true, prologue))
        });
        let ops: Vec<String> = crate::emit::lower::int_image_load_tests::dxil_names(&lowered.dxil)
            .into_iter()
            .filter_map(|n| n.strip_prefix("dx.op.").map(str::to_string))
            .collect();
        (lowered.mesh_class, ops, lowered.dxil)
    }

    /// Lowers a mesh program of `threads` lanes, run in waves of 64 on the console if
    /// `wave64`: `prologue`, then the request of the counts and the end.
    pub(super) fn lower_mesh(threads: u32, wave64: bool, prologue: &[u32]) -> super::Lowered {
        const fn sop2(op: u32, sdst: u32, ssrc0: u32, ssrc1: u32) -> u32 {
            0x8000_0000 | (op << 23) | (sdst << 16) | (ssrc1 << 8) | ssrc0
        }
        let mut w = prologue.to_vec();
        // s12 = s11 << 12 (s_lshl_b32 = 0x1E; inline const 12 = 140)
        w.push(sop2(0x1E, 12, 11, 140));
        // m0 (124) = s10 | s12 (s_or_b32 = 0x10)
        w.push(sop2(0x10, 124, 10, 12));
        // s_cmp_eq_u32 (SOPC 0x06) s8, 0 -> s_cbranch_scc0 +1 -> s_sendmsg(9) -> s_endpgm
        w.push(0xBF00_0000 | (0x06 << 16) | (128 << 8) | 8);
        w.push(0xBF84_0001);
        w.push(0xBF90_0009);
        w.push(0xBF81_0000);
        let code: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
        let native = NativeProgram {
            stage: HwStage::Ms,
            wave64,
            vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 2,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: Vec::new(),
            io: StageIo::Ms(MeshIo {
                outputs: Vec::new(),
                clip_cntl: 0,
                threads,
                max_vertices: 64,
                max_primitives: 64,
                topology: 2,
                lds_bytes: 0,
            }),
            code,
        };
        let p = crate::ir::build(&native.code, wave64, 8).expect("ir::build");
        let st = crate::structure::structure(&p).expect("structure");
        let io = crate::io::raise(&p, &native).expect("io::raise");
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let parts = Parts {
            native: &native,
            p: &p,
            st: &st,
            res: &res,
            io: &io,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: threads,
        };
        super::super::lower(&parts).expect("lower")
    }

    /// Regression coverage for multi-wave Wave32 mesh shaders (DirectX-Specs `SetMeshOutputCounts`
    /// threadgroup-uniformity requirement):
    /// - When vertex/primitive counts depend on wave-local/per-thread values (`v_readfirstlane_b32(v0)`
    ///   or `s3`), a 64-thread (`2 x Wave32`) mesh shader MUST broadcast thread 0's counts through
    ///   LDS + `dx.op.barrier` before `dx.op.setMeshOutputCounts` (`exact (broadcast)`).
    /// - When counts are provably threadgroup-uniform (user SGPR root constants `s8`/`s9`),
    ///   no extra LDS broadcast barrier is emitted (`exact`).
    #[test]
    fn wave32_multi_wave_meshexact_broadcasts_non_uniform_counts_and_skips_barrier_when_uniform() {
        const fn v_readfirstlane_b32(sdst: u32, vsrc: u32) -> u32 {
            0x7E00_0000 | (sdst << 17) | (0x002 << 9) | (256 + vsrc)
        }

        // Non-uniform: s10 = v_readfirstlane_b32(v0 = tid), s11 = s9 (root constant).
        let (class_div, ops_div, mut dxil_div) = lower_multi_wave_mesh(
            64,
            &[v_readfirstlane_b32(10, 0), 0xBE80_0300 | (11 << 16) | 9],
        );
        assert_eq!(class_div, Some("exact (broadcast)"));
        assert!(
            ops_div.iter().any(|op| op == "setMeshOutputCounts"),
            "missing setMeshOutputCounts: {ops_div:?}"
        );
        assert!(
            ops_div.iter().any(|op| op == "barrier"),
            "non-uniform multi-wave Wave32 mesh shader must emit LDS broadcast barrier: {ops_div:?}"
        );

        // Uniform: s10 = s8 (root constant), s11 = s9 (root constant).
        let (class_uni, ops_uni, mut dxil_uni) = lower_multi_wave_mesh(
            64,
            &[0xBE80_0300 | (10 << 16) | 8, 0xBE80_0300 | (11 << 16) | 9],
        );
        assert_eq!(class_uni, Some("exact"));
        assert!(
            ops_uni.iter().any(|op| op == "setMeshOutputCounts"),
            "missing setMeshOutputCounts: {ops_uni:?}"
        );
        assert!(
            !ops_uni.iter().any(|op| op == "barrier"),
            "uniform multi-wave Wave32 mesh shader should not emit a broadcast barrier: {ops_uni:?}"
        );

        // Single-wave 32-thread non-uniform counts also broadcast lane 0's counts via LDS (#373).
        let (class_div32, ops_div32, mut dxil_div32) = lower_multi_wave_mesh(
            32,
            &[v_readfirstlane_b32(10, 0), 0xBE80_0300 | (11 << 16) | 9],
        );
        assert_eq!(class_div32, Some("exact (broadcast)"));
        assert!(
            ops_div32.iter().any(|op| op == "barrier"),
            "non-uniform 32-thread Wave32 mesh shader must broadcast thread 0 counts: {ops_div32:?}"
        );

        #[cfg(windows)]
        {
            let explicit = crate::emit::validator::Validator::default_path();
            if let Ok(mut v) = crate::emit::validator::Validator::load(explicit.as_deref()) {
                v.validate(&mut dxil_div).expect("validate non-uniform broadcast mesh shader");
                v.validate(&mut dxil_div32).expect("validate 32-thread broadcast mesh shader");
                v.validate(&mut dxil_uni).expect("validate uniform direct mesh shader");
            }
        }
        let _ = (&dxil_div, &dxil_div32, &dxil_uni);
    }
}

/// Unset, `REVIVE_MESH_EXACT` adds no barrier to a mesh program on an NVIDIA card.
#[cfg(test)]
mod nvidia_broadcast_tests {
    use super::super::{TEST_HOST_NVIDIA, TEST_HOST_WAVE32};
    use super::wave32_multi_wave_tests::lower_mesh;
    use crate::with_translation_setting as with;

    #[test]
    fn an_nvidia_card_gets_the_maxima_in_place_of_a_broadcast_and_others_keep_it() {
        if std::env::var_os("REVIVE_MESH_EXACT").is_some() {
            return;
        }
        // s10 = v_readfirstlane_b32(v0), s11 = s9: counts that need the broadcast
        let own = [0x7E00_0000 | (10 << 17) | (0x002 << 9) | 256, 0xBE80_0300 | (11 << 16) | 9];
        // s10 = s8, s11 = s9: the group's own
        let shared = [0xBE80_0300 | (10 << 16) | 8, 0xBE80_0300 | (11 << 16) | 9];
        let lowered = |nvidia: bool, threads: u32, prologue: &[u32]| {
            let l = with(&TEST_HOST_NVIDIA, Some(nvidia), || {
                with(&TEST_HOST_WAVE32, Some(true), || lower_mesh(threads, true, prologue))
            });
            let ops = crate::emit::lower::int_image_load_tests::dxil_names(&l.dxil);
            let has = |op: &str| ops.iter().any(|n| n == op);
            assert!(has("dx.op.setMeshOutputCounts"), "{ops:?}");
            (l.mesh_class, has("dx.op.barrier"))
        };
        for threads in [32, 64, 128] {
            assert_eq!(lowered(true, threads, &own), (Some("no broadcast on NVIDIA"), false));
            assert_eq!(lowered(false, threads, &own), (Some("exact (broadcast)"), true));
            for nvidia in [false, true] {
                assert_eq!(lowered(nvidia, threads, &shared), (Some("exact"), false));
            }
        }
    }
}

/// `REVIVE_MESH_WAVE32` (`super::mesh_wave_size`). Ported from MrEikka/jaxe 22318a8
/// (GPL-3.0-or-later).
#[cfg(test)]
mod mesh_wave32_tests {
    use super::super::{
        TEST_HOST_AMD_RDNA4, TEST_HOST_WAVE32, TEST_MESH_WAVE32, mesh_wave_size_for,
        mesh_wave32_resolved,
    };
    use super::wave32_multi_wave_tests::lower_mesh;
    use crate::with_translation_setting as with;

    // s10 = s8, s11 = s9 (root constants): counts the whole group shares
    const PROLOGUE: [u32; 2] = [0xBE80_0300 | (10 << 16) | 8, 0xBE80_0300 | (11 << 16) | 9];

    /// The wave size the mesh program of `threads` lanes declares, the switch `asked`, on an
    /// RDNA 4 card or not, the program run in waves of 64 on the console or not.
    fn declared(asked: bool, rdna4: bool, wave64: bool, threads: u32) -> Option<u32> {
        with(&TEST_MESH_WAVE32, Some(asked), || {
            with(&TEST_HOST_AMD_RDNA4, Some(rdna4), || {
                with(&TEST_HOST_WAVE32, Some(false), || {
                    lower_mesh(threads, wave64, &PROLOGUE).wave_size
                })
            })
        })
    }

    #[test]
    fn only_console_wave32_mesh_programs_on_rdna4_with_the_switch_declare_wave32() {
        for threads in [32, 64, 128] {
            assert_eq!(declared(true, true, false, threads), Some(32), "{threads}");
            assert_eq!(declared(true, true, true, threads), None, "{threads}");
            assert_eq!(declared(false, true, false, threads), None, "{threads}");
            assert_eq!(declared(true, false, false, threads), None, "{threads}");
        }
        // (not run through the validator: it allows WaveSize only on compute and node
        // shaders, see `super::super::mesh_wave_size`)
    }

    /// `REVIVE_MESH_OUTPUTS_ONCE` (`bitcode/mesh_once.rs`) reads no wave size and moves
    /// neither the counts nor their way through the group's memory: these programs, which
    /// write no output twice, come out the same byte for byte with it, the wave size declared
    /// or not, the counts broadcast (lane 0's own) or the whole group's.
    #[test]
    fn writing_outputs_once_leaves_the_counts_and_the_wave_size_alone() {
        use super::{MeshExact, meshexact};
        const fn v_readfirstlane_b32(sdst: u32, vsrc: u32) -> u32 {
            0x7E00_0000 | (sdst << 17) | (0x002 << 9) | (256 + vsrc)
        }
        let own = [v_readfirstlane_b32(10, 0), 0xBE80_0300 | (11 << 16) | 9];
        let (mut declared, mut broadcast) = (0, 0);
        for (threads, asked, prologue) in
            [32, 64, 128].into_iter().flat_map(|t| [(t, false, &PROLOGUE), (t, true, &PROLOGUE), (t, true, &own)])
        {
            let lowered = |once: bool| {
                with(&TEST_MESH_WAVE32, Some(asked), || {
                    with(&TEST_HOST_AMD_RDNA4, Some(true), || {
                        with(&TEST_HOST_WAVE32, Some(true), || {
                            meshexact::with_mode(MeshExact::Live, || {
                                crate::emit::with_mesh_outputs_once(once, || lower_mesh(threads, false, prologue))
                            })
                        })
                    })
                })
            };
            let (off, on) = (lowered(false), lowered(true));
            assert_eq!(off.wave_size, asked.then_some(32), "{threads}");
            assert_eq!((on.wave_size, on.mesh_class), (off.wave_size, off.mesh_class), "{threads}");
            assert!(on.dxil == off.dxil, "{threads} lanes, wave size {:?}, {:?}", off.wave_size, off.mesh_class);
            declared += usize::from(off.wave_size.is_some());
            broadcast += usize::from(off.mesh_class == Some("exact (broadcast)"));
        }
        assert!(declared == 6 && broadcast >= 2, "{declared} declared, {broadcast} broadcast");
    }

    #[test]
    fn the_rule_alone() {
        assert!(mesh_wave32_resolved(None, true, false));
        assert!(!mesh_wave32_resolved(None, true, true));
        assert!(mesh_wave32_resolved(Some(true), true, true));
        assert!(!mesh_wave32_resolved(Some(false), true, false));
        assert!(!mesh_wave32_resolved(Some(true), false, false));
        assert_eq!(mesh_wave_size_for(true, true, false), Some(32));
        for (asked, rdna4, wave64) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, true),
            (false, true, true),
        ] {
            assert_eq!(mesh_wave_size_for(asked, rdna4, wave64), None);
        }
    }
}
