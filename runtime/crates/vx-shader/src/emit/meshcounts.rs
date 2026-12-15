//! A mesh program's own counts in place of the declared maxima
//! (`VICTORYX_MESH_EXACT`, `super::super::meshexact`): the lowering's side.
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
    /// (`VICTORYX_MESH_EXACT=1` and a plan that holds). First drops a plan whose
    /// block lies behind a branch a stripped form left out, or not every
    /// lane runs.
    pub(super) fn mesh_exact_live(&mut self) -> bool {
        if let Some(plan) = self.mesh_plan {
            let why = if self.inner.get(plan.block).copied().flatten().is_some() {
                Some("gone region")
            } else if !self.all_lanes(plan.block) {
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
