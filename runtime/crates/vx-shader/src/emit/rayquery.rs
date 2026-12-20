//! The synthetic instructions of [`super::super::sites`](crate::emit::sites) as inline DXIL ray queries
//! (`AllocateRayQuery`, `TraceRayInline`, `Proceed`, `CommittedStatus`), and the counting
//! of the sites with a candidate body (diagnostics builds).
//!
//! The query of a site without a candidate body, under the instruction's lane guard:
//!
//! ```text
//! ray valid (no NaN among t min, t max, origin, direction; t min <= t max):
//!     q = AllocateRayQuery(flags); TraceRayInline(q, structure, flags, mask, ray)
//!     while Proceed(q) {}      (triangles only, all opaque: no candidate to look at)
//!     hit = CommittedStatus(q) == triangle
//!     t = CommittedRayT(q)    (when an output gives it)
//! else: a miss
//! ```
//!
//! A site with a candidate body is a loop the program's own control flow makes
//! ([`sites`]' substitution); each synthetic instruction of it does one step, under its
//! lane guard:
//!
//! ```text
//! E (Trace):          q = AllocateRayQuery(flags); traced = guard and ray valid;
//!                     where traced: TraceRayInline(q, ...)
//! P (Proceed):        flag = traced and Proceed(q)        (in every lane)
//! P' (Candidate):     candidate registers and fields from q's candidate getters -> C
//! J (Commit):         where the decision register holds a commit value:
//!                     CommitNonOpaqueTriangleHit(q)        -> P
//! X' (Committed):     outputs and committed fields from q's committed getters, the
//!                     outputs' values at E where it missed -> X
//! ```

use super::super::sites::{self, Kind, Meaning, RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, SAMPLE_DWORDS, SAMPLE_SITES, SAMPLES_AT, SAMPLES_KEPT, SITE_SAMPLES, SPARES, Synthetic, Tmin, USER_RTAS};
use super::{Attr, Bin, Cast, Inst, Lower, Reg, Term, V, Why, pred};
use crate::native::RootType;

/// `RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES` (`0x200`): all BLASes built by
/// `vx-gpu::rt` contain triangle geometry only (no procedural AABBs), so
/// setting this static flag lets the GPU driver/RT cores take the hardware
/// triangle-only traversal fast path.
const RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES: u32 = 0x200;
/// `RAY_FLAG_FORCE_OPAQUE` (`0x01`), `RAY_FLAG_FORCE_NON_OPAQUE` (`0x02`), and
/// `RAY_FLAG_CULL_NON_OPAQUE` (`0x80`): when traversal forces all triangles
/// opaque or culls non-opaque geometry (without `FORCE_NON_OPAQUE`) alongside
/// `SKIP_PROCEDURAL_PRIMITIVES`, `Proceed()` cannot yield any candidate hit and
/// completes BVH traversal in a single straight-line call without a loop
/// back-edge (DXR 1.1 spec).
const RAY_FLAG_FORCE_OPAQUE: u32 = 0x01;
const RAY_FLAG_FORCE_NON_OPAQUE: u32 = 0x02;
const RAY_FLAG_CULL_NON_OPAQUE: u32 = 0x80;

/// What [`Lower::ray_query`] gives.
struct Traced {
    /// Whether it hit (false in lanes it does not run).
    hit: V,
    /// The committed t (0 where it did not hit), when the site gives it.
    t: Option<V>,
}

/// A site's structure and ray ([`Lower::site_ray`]).
struct Ray {
    handle: V,
    tmax: V,
    origin: [V; 3],
    direction: [V; 3],
    tmin: V,
    /// As dwords: origin, direction, t min, t max.
    ray: [V; 8],
}

/// The query of a site with a candidate body, from its trace at E to its committed hit at
/// X' ([`Kind::Trace`]).
pub(super) struct OpenQuery {
    rq: V,
    /// Whether the lane traced (in E's guard, with a valid ray).
    traced: V,
    /// The ray as traced, as dwords: origin, direction, t min, t max.
    ray: [V; 8],
}

impl<'a> Lower<'a> {
    /// A synthetic instruction of [`sites`].
    pub(super) fn synthetic(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic) -> Result<(), Why> {
        let site = sites::site(s.site).ok_or("a ray-query site not in the table")?;
        match s.kind {
            Kind::Init => {
                let zero = self.s.m.i32(0);
                for k in 0..SPARES {
                    self.write_placed(inst, Reg::V(s.spare + k), zero, None);
                }
                Ok(())
            }
            Kind::Query => {
                let guard = self.guard(b, i)?;
                let q = self.ray_query(inst, s, site, guard)?;
                for &(reg, meaning) in site.outputs {
                    let v = self.output(inst, reg, meaning, q.hit, q.t)?;
                    self.write_placed(inst, Reg::V(reg), v, guard);
                }
                Ok(())
            }
            Kind::Trace => self.ray_trace(inst, b, i, s, site),
            Kind::Proceed => self.ray_proceed(inst, s),
            Kind::Candidate => self.ray_candidate(inst, b, i, s, site),
            Kind::Commit => self.ray_commit(inst, b, i, s, site),
            Kind::Committed => self.ray_committed(inst, b, i, s, site),
        }
    }

    /// The value of output `reg` with this meaning after the query: `hit` and the committed
    /// t (when the site gives it), the register's value at E read from `inst`.
    fn output(&mut self, inst: &Inst, reg: u8, meaning: Meaning, hit: V, t: Option<V>) -> Result<V, Why> {
        let (one, zero) = (self.s.m.i32(1), self.s.m.i32(0));
        Ok(match meaning {
            Meaning::Hit => self.s.m.select(self.cur, hit, one, zero),
            Meaning::Zero => zero,
            Meaning::CommittedTOrEntry => {
                let entry = inst.read(Reg::V(reg)).ok_or("an unread committed-t output")?;
                let entry = self.i32_of(entry)?;
                let t = t.ok_or("a committed-t output without the query's t")?;
                let t = self.as_int(t);
                self.s.m.select(self.cur, hit, t, entry)
            }
            _ => return Err("an output a query without a candidate body cannot give"),
        })
    }

    /// The query of site `s` in the lanes `guard` lets through ([`Traced`]). Ends in a block
    /// of its own (`self.cur`).
    fn ray_query(&mut self, inst: &Inst, s: Synthetic, site: &sites::Site, guard: Option<V>) -> Result<Traced, Why> {
        let Ray { handle, tmax, origin, direction, tmin, ray: _ } = self.site_ray(inst, s, site)?;
        let (i1, i32t, f32t, void) = (self.s.t.i1, self.s.t.i32, self.s.t.f32, self.s.t.void);
        let fls = self.s.m.bool(false);
        let no_t = self.s.m.f32(0);
        let gate = self.begin_guarded(guard);
        let c = self.cur;
        let clamp_tmin = !matches!(site.tmin, Tmin::Const(f) if f.to_bits() == 0);
        let (valid, tmin) = emit_ray_valid(&mut self.s, c, tmin, clamp_tmin, tmax, origin, direction);
        let opaque_only = opaque_straight_line(site.flags);
        let (trace, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(valid, trace, join));
        let flags = self.s.m.i32(site.flags | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES);
        let rq = self.s.op(trace, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[flags]);
        let mask = self.s.m.i32(site.mask);
        let mut args = vec![rq, handle, flags, mask];
        args.extend(origin);
        args.push(tmin);
        args.extend(direction);
        args.push(tmax);
        self.s.op(trace, "rayQuery_TraceRayInline", Attr::NoUnwind, void, 179, &args);
        let done = if opaque_only {
            // Triangle-only opaque/cull-non-opaque queries never yield candidates:
            // one straight-line Proceed() finishes traversal without a loop back-edge
            // that would pin VGPRs across the query on RDNA 4 dynamic VGPR hardware.
            let _ = self.s.op(trace, "rayQuery_Proceed.i1", Attr::NoUnwind, i1, 180, &[rq]);
            trace
        } else {
            let (walk, done) = (self.s.m.new_block(), self.s.m.new_block());
            self.s.m.terminate(trace, Term::Br(walk));
            let more = self.s.op(walk, "rayQuery_Proceed.i1", Attr::NoUnwind, i1, 180, &[rq]);
            self.s.m.terminate(walk, Term::CondBr(more, walk, done));
            done
        };
        let status = self.s.op(done, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 184, &[rq]);
        // (COMMITTED_TRIANGLE_HIT)
        let one = self.s.m.i32(1);
        let hit = self.s.m.cmp(done, pred::EQ, status, one);
        // (CommittedRayT)
        let t = site.needs_t().then(|| self.s.op(done, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 200, &[rq]));
        self.s.m.terminate(done, Term::Br(join));
        self.cur = join;
        let phi = self.s.m.phi(join, i1);
        self.s.m.set_phi(phi, vec![(hit, done), (fls, c)]);
        let mut values = vec![(phi, fls)];
        if let Some(t) = t {
            let phi_t = self.s.m.phi(join, f32t);
            self.s.m.set_phi(phi_t, vec![(t, done), (no_t, c)]);
            values.push((phi_t, no_t));
        }
        let out = self.end_guarded(gate, &values);
        Ok(Traced { hit: out[0], t: t.map(|_| out[1]) })
    }

    /// The structure site `s` traces against and its ray, as `inst` (at E) reads them.
    fn site_ray(&mut self, inst: &Inst, s: Synthetic, site: &sites::Site) -> Result<Ray, Why> {
        let k = sites::view_slot(s.site).ok_or("a ray-query site not in the table")?;
        if k >= u32::from(RTAS_VIEWS) {
            return Err("more structure views in a program than structure slots");
        }
        // The structure the site's view names: the host's, bound at `t<SLOT_RTAS + k>`; the
        // user-data dword tells the host which view that is.
        let (slot, dword) = self.rtas_view(site.view)?;
        self.host_word(RootType::Other(USER_RTAS + k), slot, dword);
        let handle = self.s.rtas_handle(SLOT_RTAS + k as u8);
        let mut bits = Vec::with_capacity(8);
        for &r in &site.ray {
            let v = inst.read(Reg::V(r)).ok_or("an unread ray register")?;
            bits.push(self.i32_of(v)?);
        }
        let tmin_bits = match site.tmin {
            Tmin::Const(f) => self.s.m.i32(f.to_bits()),
            Tmin::Reg { reg, .. } => {
                let v = inst.read(Reg::V(reg)).ok_or("an unread t min register")?;
                self.i32_of(v)?
            }
        };
        bits.push(tmin_bits);
        let x: Vec<V> = bits.iter().map(|&b| self.as_float(b)).collect();
        Ok(Ray {
            handle,
            tmax: x[0],
            origin: [x[1], x[2], x[3]],
            direction: [x[4], x[5], x[6]],
            tmin: x[7],
            // (as samples keep it: origin, direction, t min, t max)
            ray: [bits[1], bits[2], bits[3], bits[4], bits[5], bits[6], bits[7], bits[0]],
        })
    }

    /// The root parameter slot and table dword of the structure view the scalar load at
    /// `offset` reads (as `Self::view_address` takes it).
    fn rtas_view(&mut self, offset: usize) -> Result<(u8, u32), Why> {
        let at = self
            .x
            .p
            .blocks
            .iter()
            .enumerate()
            .find_map(|(b, block)| block.insts.iter().position(|i| i.machine.offset == offset).map(|i| (b, i)))
            .ok_or("a ray-query site's structure view load is gone")?;
        let a = self.scalar.get(&at).copied().ok_or("an untracked structure view load")?;
        let rp = *self.x.native.layout.get(a.param).ok_or("a structure view not in a table")?;
        if rp.root != RootType::Table || a.dynamic.is_some() || a.offset % 32 != 0 {
            return Err("a structure view not at a fixed place of a table");
        }
        Ok((rp.slot, a.offset / 4))
    }

    /// A site with a candidate body, at E: allocates its query and traces the ray in the
    /// lanes of the guard whose ray is valid; diagnostics builds count them.
    fn ray_trace(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic, site: &sites::Site) -> Result<(), Why> {
        let guard = self.guard(b, i)?;
        let Ray { handle, tmax, origin, direction, tmin, ray } = self.site_ray(inst, s, site)?;
        let (i32t, void) = (self.s.t.i32, self.s.t.void);
        let c = self.cur;
        let flags = self.s.m.i32(site.flags | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES);
        let rq = self.s.op(c, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[flags]);
        let clamp_tmin = !matches!(site.tmin, Tmin::Const(f) if f.to_bits() == 0);
        let (valid, tmin) = emit_ray_valid(&mut self.s, c, tmin, clamp_tmin, tmax, origin, direction);
        let traced = match guard {
            Some(g) => self.s.m.bin(c, Bin::And, g, valid),
            None => valid,
        };
        let (trace, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(traced, trace, join));
        let mask = self.s.m.i32(site.mask);
        let mut args = vec![rq, handle, flags, mask];
        args.extend(origin);
        args.push(tmin);
        args.extend(direction);
        args.push(tmax);
        self.s.op(trace, "rayQuery_TraceRayInline", Attr::NoUnwind, void, 179, &args);
        if sites::counted() {
            self.body_count(trace, s, 0);
        }
        self.s.m.terminate(trace, Term::Br(join));
        self.cur = join;
        self.ray_queries.insert(s.site, OpenQuery { rq, traced, ray });
        Ok(())
    }

    /// The query of a site with a candidate body (its [`Kind::Trace`] came first: E
    /// dominates the loop).
    fn open_query(&self, s: Synthetic) -> Result<(V, V, [V; 8]), Why> {
        let q = self.ray_queries.get(&s.site).ok_or("a ray query used before its trace")?;
        Ok((q.rq, q.traced, q.ray))
    }

    /// At the loop head: the proceed flag, 1 where the query has a candidate (in the lanes
    /// that traced), else 0, in every lane; diagnostics builds count the candidates.
    fn ray_proceed(&mut self, inst: &Inst, s: Synthetic) -> Result<(), Why> {
        let (rq, traced, _) = self.open_query(s)?;
        let (i1, i32t) = (self.s.t.i1, self.s.t.i32);
        let c = self.cur;
        let (step, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(traced, step, join));
        let more = self.s.op(step, "rayQuery_Proceed.i1", Attr::NoUnwind, i1, 180, &[rq]);
        let fls = self.s.m.bool(false);
        let mut into = vec![(fls, c), (more, step)];
        if sites::counted() {
            let count = self.s.m.new_block();
            self.s.m.terminate(step, Term::CondBr(more, count, join));
            self.body_count(count, s, 1);
            self.s.m.terminate(count, Term::Br(join));
            into.push((more, count));
        } else {
            self.s.m.terminate(step, Term::Br(join));
        }
        self.cur = join;
        let phi = self.s.m.phi(join, i1);
        self.s.m.set_phi(phi, into);
        let flag = self.s.m.cast(join, Cast::ZExt, phi, i32t);
        self.write_placed(inst, s.proceed(), flag, None);
        Ok(())
    }

    /// The hit kind of a triangle hit: 0xFE front face, 0xFF back face.
    fn hit_kind(&mut self, c: usize, front: V) -> V {
        let (f, k) = (self.s.m.i32(0xFE), self.s.m.i32(0xFF));
        self.s.m.select(c, front, f, k)
    }

    /// At P', under the guard: the candidate registers and the candidate's field registers.
    fn ray_candidate(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic, site: &sites::Site) -> Result<(), Why> {
        let body = site.body.as_ref().ok_or("a candidate at a site without a body")?;
        let (rq, _, _) = self.open_query(s)?;
        let (i1, f32t) = (self.s.t.i1, self.s.t.f32);
        let guard = self.guard(b, i)?;
        let gate = self.begin_guarded(guard);
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let t = self.s.op(c, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 199, &[rq]);
        let front = self.s.op(c, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1, 191, &[rq]);
        let bary = body
            .candidates
            .iter()
            .any(|o| matches!(o.1, Meaning::BaryI | Meaning::BaryJ))
            .then(|| self.s.query_barycentrics(c, rq, false));
        let mut regs = Vec::new();
        let mut values = Vec::new();
        for &(reg, meaning) in body.candidates {
            let v = match meaning {
                Meaning::T => self.as_int(t),
                Meaning::HitKind => self.hit_kind(c, front),
                Meaning::Hit | Meaning::Instance => self.s.m.i32(1),
                Meaning::BaryI | Meaning::BaryJ => {
                    let [bi, bj] = bary.ok_or("barycentrics not read")?;
                    self.as_int(if meaning == Meaning::BaryI { bi } else { bj })
                }
                Meaning::Zero => zero,
                Meaning::CommittedTOrEntry => return Err("a candidate register the query cannot give"),
            };
            regs.push(Reg::V(reg));
            values.push((v, zero));
        }
        for (reg, v) in s.candidate_fields().into_iter().zip(self.s.query_fields(c, rq, false)) {
            regs.push(reg);
            values.push((v, zero));
        }
        let out = self.end_guarded(gate, &values);
        for (reg, v) in regs.into_iter().zip(out) {
            self.write_placed(inst, reg, v, guard);
        }
        Ok(())
    }

    /// At J: `CommitNonOpaqueTriangleHit` where the decision register holds the commit
    /// value, under J's guard; diagnostics builds count the commits.
    fn ray_commit(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic, site: &sites::Site) -> Result<(), Why> {
        let body = site.body.as_ref().ok_or("a commit at a site without a body")?;
        let (rq, _, _) = self.open_query(s)?;
        let void = self.s.t.void;
        let guard = self.guard(b, i)?;
        let d = inst.read(Reg::V(body.decision)).ok_or("an unread decision register")?;
        let d = self.i32_of(d)?;
        let c = self.cur;
        let (p, value) = match body.commit {
            sites::Commit::Eq(k) => (pred::EQ, k),
            sites::Commit::Ne(k) => (pred::NE, k),
        };
        let want = self.s.m.i32(value);
        let yes = self.s.m.cmp(c, p, d, want);
        let yes = match guard {
            Some(g) => self.s.m.bin(c, Bin::And, g, yes),
            None => yes,
        };
        let (commit, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(yes, commit, join));
        self.s.op(commit, "rayQuery_CommitNonOpaqueTriangleHit", Attr::NoUnwind, void, 182, &[rq]);
        if sites::counted() {
            self.body_count(commit, s, 2);
        }
        self.s.m.terminate(commit, Term::Br(join));
        self.cur = join;
        Ok(())
    }

    /// At X', under the guard: the outputs and the committed field registers from the
    /// committed hit, in lanes that traced; a miss elsewhere. Diagnostics builds count the
    /// hits and keep samples of them.
    fn ray_committed(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic, site: &sites::Site) -> Result<(), Why> {
        let (rq, traced, ray) = self.open_query(s)?;
        let i32t = self.s.t.i32;
        let guard = self.guard(b, i)?;
        let c = self.cur;
        let run = match guard {
            Some(g) => self.s.m.bin(c, Bin::And, g, traced),
            None => traced,
        };
        let needs_bary = site.outputs.iter().any(|o| matches!(o.1, Meaning::BaryI | Meaning::BaryJ));
        // Only emit the unshifted CommittedGeometryIndex query when diagnostics
        // hit sampling is enabled; otherwise it is dead work alongside `fields`.
        let sample = sites::counted() && s.site < SAMPLE_SITES;
        let out = if rq_guard() {
            let (j, out) = self.s.committed_record(c, run, rq, needs_bary, sample);
            self.cur = j;
            out
        } else {
            self.committed_record_in_every_lane(run, rq, needs_bary, sample)
        };
        let j = self.cur;
        let (one, zero) = (self.s.m.i32(1), self.s.m.i32(0));
        let (hit, t, front) = (out[0], self.as_int(out[1]), out[2]);
        let geometry = if sample { out[3] } else { zero };
        let base = 3 + usize::from(sample);
        let bary: Vec<V> = out[base..base + 2 * usize::from(needs_bary)].iter().map(|&v| self.as_int(v)).collect();
        let fields: Vec<V> = out[base + 2 * usize::from(needs_bary)..].iter().map(|&v| self.s.m.select(j, hit, v, zero)).collect();
        let kind = self.hit_kind(j, front);
        let (mut regs, mut vals) = (Vec::new(), Vec::new());
        for &(reg, meaning) in site.outputs {
            let at_e = |l: &mut Self| -> Result<V, Why> {
                let v = inst.read(Reg::V(reg)).ok_or("an unread output register")?;
                l.i32_of(v)
            };
            let v = match meaning {
                Meaning::Hit | Meaning::Instance => self.s.m.select(j, hit, one, zero),
                Meaning::Zero => zero,
                Meaning::CommittedTOrEntry => {
                    let e = at_e(self)?;
                    self.s.m.select(j, hit, t, e)
                }
                Meaning::HitKind => {
                    let e = at_e(self)?;
                    self.s.m.select(j, hit, kind, e)
                }
                Meaning::BaryI | Meaning::BaryJ => {
                    let e = at_e(self)?;
                    let v = bary[usize::from(meaning == Meaning::BaryJ)];
                    self.s.m.select(j, hit, v, e)
                }
                Meaning::T => return Err("an output the committed hit cannot give"),
            };
            regs.push(Reg::V(reg));
            vals.push(v);
        }
        regs.extend(s.committed_fields());
        vals.extend(fields.iter().copied());
        if sites::counted() {
            let (count, after) = (self.s.m.new_block(), self.s.m.new_block());
            self.s.m.terminate(j, Term::CondBr(hit, count, after));
            self.body_count(count, s, 3);
            self.s.m.terminate(count, Term::Br(after));
            self.cur = after;
            if s.site < SAMPLE_SITES {
                let front = self.s.m.cast(after, Cast::ZExt, front, i32t);
                let [index, id, primitive] = [fields[2], fields[0], fields[4]];
                let geometry = self.s.m.select(after, hit, geometry, zero);
                let none = self.s.m.i32(0);
                let record: Vec<V> =
                    ray.iter().copied().chain([t, index, id, geometry, primitive, front, none, none]).collect();
                self.body_sample(s, hit, &record);
            }
        }
        for (reg, v) in regs.into_iter().zip(vals) {
            self.write_placed(inst, reg, v, guard);
        }
        Ok(())
    }

    /// [`Shader::committed_record`] as it was before `VICTORYX_RQ_GUARD` (`0`): every
    /// getter read in each lane that traced, hit or not, and the misses' values chosen by
    /// the selects after it. The same layout of values; ends in the join (`self.cur`).
    fn committed_record_in_every_lane(&mut self, run: V, rq: V, needs_bary: bool, sample: bool) -> Vec<V> {
        let (i1, i32t, f32t) = (self.s.t.i1, self.s.t.i32, self.s.t.f32);
        let gate = self.begin_guarded(Some(run));
        let d = self.cur;
        let status = self.s.op(d, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 184, &[rq]);
        // (COMMITTED_TRIANGLE_HIT)
        let one = self.s.m.i32(1);
        let hit = self.s.m.cmp(d, pred::EQ, status, one);
        let t = self.s.op(d, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 200, &[rq]);
        let front = self.s.op(d, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1, 192, &[rq]);
        let bary = needs_bary.then(|| self.s.query_barycentrics(d, rq, true));
        let fields = self.s.query_fields(d, rq, true);
        let (fls, zero, no_t) = (self.s.m.bool(false), self.s.m.i32(0), self.s.m.f32(0));
        let mut values = vec![(hit, fls), (t, no_t), (front, fls)];
        if sample {
            let geometry = self.s.op(d, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 209, &[rq]);
            values.push((geometry, zero));
        }
        values.extend(bary.iter().flatten().map(|&v| (v, no_t)));
        values.extend(fields.iter().map(|&v| (v, zero)));
        self.end_guarded(gate, &values)
    }

    /// Adds 1 to cell `cell` of site `s`'s counts, in block `block`.
    fn body_count(&mut self, block: usize, s: Synthetic, cell: u32) {
        let i32t = self.s.t.i32;
        let h = self.s.root_uav_handle(SLOT_RT_COUNTS);
        let (zero, one) = (self.s.m.i32(0), self.s.m.i32(1));
        let byte = self.s.m.i32((s.site * 4 + cell) * 4);
        let iu = self.s.m.undef(i32t);
        self.s.op(block, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[h, zero, byte, iu, iu, one]);
    }

    /// A site with a candidate body, at X': where it hit, the lane's sample ([`SAMPLES_AT`])
    /// if it is among the first: `record` (the ray, the committed hit's t, instance index,
    /// instance ID, geometry, primitive and front face, two dwords 0).
    fn body_sample(&mut self, s: Synthetic, hit: V, record: &[V]) {
        let (i32t, void) = (self.s.t.i32, self.s.t.void);
        let c = self.cur;
        let area = SAMPLES_AT + s.site * SITE_SAMPLES;
        let (take, store, join) = (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(hit, take, join));
        let h = self.s.root_uav_handle(SLOT_RT_COUNTS);
        let (iu, zero, one, four) = (self.s.m.undef(i32t), self.s.m.i32(0), self.s.m.i32(1), self.s.m.i32(4));
        let counter = self.s.m.i32(area * 4);
        let n = self.s.op(take, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[h, zero, counter, iu, iu, one]);
        let limit = self.s.m.i32(SAMPLES_KEPT);
        let room = self.s.m.cmp(take, pred::IULT, n, limit);
        self.s.m.terminate(take, Term::CondBr(room, store, join));
        let stride = self.s.m.i32(SAMPLE_DWORDS);
        let first = self.s.m.i32(area + 1);
        let at = self.s.m.bin(store, Bin::Mul, n, stride);
        let at = self.s.m.bin(store, Bin::Add, first, at);
        let at = self.s.m.bin(store, Bin::Mul, at, four);
        let (mask, align) = (self.s.m.i8(0xF), self.s.m.i32(4));
        for (q, quad) in record.chunks(4).enumerate() {
            let off = self.s.m.i32(16 * q as u32);
            let byte = self.s.m.bin(store, Bin::Add, at, off);
            let mut args = vec![h, byte, iu];
            args.extend(quad);
            args.extend([mask, align]);
            self.s.op(store, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &args);
        }
        self.s.m.terminate(store, Term::Br(join));
        self.cur = join;
    }
}

/// Whether `VICTORYX_RQ_GUARD` leaves the committed hit's triangle and instance getters
/// to the lanes whose query committed a triangle ([`Shader::committed_record`]): on unless
/// set to `0` (also `off`, `false` or `no`), which reads them in every lane that traced, as
/// before, for comparison. Part of the shader cache's key (`crate::SWITCHES`).
pub(crate) fn rq_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var_os("VICTORYX_RQ_GUARD").is_some_and(|v| {
            matches!(v.to_string_lossy().trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
        })
    })
}

/// `CommittedStatus` and `CommittedRayT`: the two committed getters DXR defines on a miss.
const COMMITTED_STATUS: u32 = 184;
const COMMITTED_RAY_T: u32 = 200;
/// `COMMITTED_TRIANGLE_HIT`, what `CommittedStatus` gives for a committed triangle.
const COMMITTED_TRIANGLE_HIT: u32 = 1;

impl super::Shader {
    /// The field registers' values from the query's getters (`committed`: the committed
    /// hit's, else the candidate's), in [`sites::Field::slot`] order, in block `c`.
    fn query_fields(&mut self, c: usize, rq: V, committed: bool) -> Vec<V> {
        let i32t = self.t.i32;
        // (Candidate / Committed InstanceID, InstanceContributionToHitGroupIndex,
        // InstanceIndex, GeometryIndex, PrimitiveIndex)
        let ops: [(u32, u32); 5] = [(202, 208), (214, 215), (201, 207), (203, 209), (204, 210)];
        let mut out = Vec::with_capacity(ops.len());
        for (slot, &(candidate, commit)) in ops.iter().enumerate() {
            let op = if committed { commit } else { candidate };
            let mut v = self.op(c, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, op, &[rq]);
            if slot == 3 {
                // (the geometry's word holds its index from bit 8)
                let eight = self.m.i32(8);
                v = self.m.bin(c, Bin::Shl, v, eight);
            }
            out.push(v);
        }
        out
    }

    /// The triangle's barycentrics (`committed`: the committed hit's), in block `c`.
    fn query_barycentrics(&mut self, c: usize, rq: V, committed: bool) -> [V; 2] {
        let f32t = self.t.f32;
        let op = if committed { 194 } else { 193 };
        let (i, j) = (self.m.i8(0), self.m.i8(1));
        let bi = self.op(c, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, op, &[rq, i]);
        let bj = self.op(c, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, op, &[rq, j]);
        [bi, bj]
    }

    /// The committed hit of query `rq` from block `entry`, in the lanes where `run` holds
    /// (they traced). Gives the join block and, in this order: whether a triangle was
    /// committed, the committed t, the front face, the committed geometry's word (with
    /// `geometry`), the barycentrics (with `needs_bary`) and the committed fields
    /// ([`Self::query_fields`]).
    ///
    /// Why the extra branch: DXR defines only `CommittedStatus` and `CommittedRayT` on a
    /// query that committed nothing; the front face, barycentrics and instance, geometry and
    /// primitive getters are undefined there. Read in every traced lane and selected away
    /// afterwards (as before), a miss's read still goes to the card, and on RDNA 4 such a
    /// read can index past the structure's records and hang the queue (VODKA found it with
    /// AMD's Radeon GPU Detective on an RX 9070 XT). So they are read only behind the
    /// `CommittedStatus == COMMITTED_TRIANGLE_HIT` edge. The values are the same as
    /// before: a traced miss keeps its t (TMax, as `CommittedRayT` gives it) and gets
    /// false or 0 for the rest, an untraced lane false or 0 for all.
    ///
    /// Ported from skuza-oss/vodka 6a18028 (`committed_record`, GPL-3.0-or-later),
    /// written for our emitter.
    fn committed_record(&mut self, entry: usize, run: V, rq: V, needs_bary: bool, geometry: bool) -> (usize, Vec<V>) {
        let (i1, i32t, f32t) = (self.t.i1, self.t.i32, self.t.f32);
        let (test, read, join) = (self.m.new_block(), self.m.new_block(), self.m.new_block());
        self.m.terminate(entry, Term::CondBr(run, test, join));
        let status = self.op(test, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, COMMITTED_STATUS, &[rq]);
        let committed = self.m.i32(COMMITTED_TRIANGLE_HIT);
        let hit = self.m.cmp(test, pred::EQ, status, committed);
        let t = self.op(test, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, COMMITTED_RAY_T, &[rq]);
        self.m.terminate(test, Term::CondBr(hit, read, join));
        let front = self.op(read, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1, 192, &[rq]);
        let (fls, zero, no_t) = (self.m.bool(false), self.m.i32(0), self.m.f32(0));
        // (on a hit, on a traced miss, in a lane that did not trace)
        let mut values = vec![(hit, fls, fls), (t, t, no_t), (front, fls, fls)];
        if geometry {
            let g = self.op(read, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 209, &[rq]);
            values.push((g, zero, zero));
        }
        if needs_bary {
            values.extend(self.query_barycentrics(read, rq, true).map(|v| (v, no_t, no_t)));
        }
        values.extend(self.query_fields(read, rq, true).into_iter().map(|v| (v, zero, zero)));
        self.m.terminate(read, Term::Br(join));
        let out = values
            .into_iter()
            .map(|(on_hit, on_miss, untraced)| {
                let phi = self.m.phi(join, self.m.type_of(on_hit));
                self.m.set_phi(phi, vec![(on_hit, read), (on_miss, test), (untraced, entry)]);
                phi
            })
            .collect();
        (join, out)
    }
}

/// Checks that the ray is ordered and its non-negative lower bound fits inside TMax.
/// Compares the endpoint bits so the guard agrees with the range passed to TraceRayInline
/// even when floating-point comparisons flush subnormals.
/// Ported from `larpcity/larp#4550` (GPL-3.0-or-later).
fn emit_ray_valid(
    s: &mut crate::emit::shader::Shader,
    c: usize,
    tmin: V,
    clamp_tmin: bool,
    tmax: V,
    origin: [V; 3],
    direction: [V; 3],
) -> (V, V) {
    let inf = s.m.i32(f32::INFINITY.to_bits());
    let max_bits = s.m.cast(c, Cast::Bitcast, tmax, s.t.i32);
    let neg_zero = s.m.i32((-0.0_f32).to_bits());
    let max_is_neg_zero = s.m.cmp(c, pred::EQ, max_bits, neg_zero);
    let (mut valid, clamped_tmin) =
        if !clamp_tmin && s.m.float_k(tmin).is_some_and(|v| v.to_bits() == 0) {
            // Most sites start at literal +0. The allowed TMax encodings are +0 through +inf, plus -0.
            let non_negative = s.m.cmp(c, pred::IULE, max_bits, inf);
            (s.m.bin(c, Bin::Or, non_negative, max_is_neg_zero), tmin)
        } else {
            let zero = s.m.i32(0);
            let min_bits = s.m.cast(c, Cast::Bitcast, tmin, s.t.i32);
            let (bits, clamped) = if clamp_tmin {
                let non_negative = s.m.cmp(c, pred::IULE, min_bits, inf);
                let bits = s.m.select(c, non_negative, min_bits, zero);
                (bits, s.m.cast(c, Cast::Bitcast, bits, s.t.f32))
            } else {
                (min_bits, tmin)
            };
            // A signed comparison rejects negative TMax, except that -0 is the same endpoint as +0.
            let max_key = s.m.select(c, max_is_neg_zero, zero, max_bits);
            let in_order = s.m.cmp(c, pred::SLE, bits, max_key);
            let ordered = s.m.cmp(c, pred::ORD, tmin, tmax);
            (s.m.bin(c, Bin::And, ordered, in_order), clamped)
        };
    for &v in origin.iter().chain(&direction) {
        let ordered = s.m.cmp(c, pred::ORD, v, v);
        valid = s.m.bin(c, Bin::And, valid, ordered);
    }
    (valid, clamped_tmin)
}

/// Whether static ray flags guarantee an opaque-only triangle query (never
/// yields candidates when paired with `RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES`),
/// allowing a single straight-line `rayQuery_Proceed` without a loop back-edge.
fn opaque_straight_line(flags: u32) -> bool {
    (flags & (RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_CULL_NON_OPAQUE)) != 0
        && (flags & RAY_FLAG_FORCE_NON_OPAQUE) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::shader::Shader;
    #[cfg(windows)]
    use crate::emit::validator;

    /// Builds a minimal compute shader that reads `[tmin, tmax, ox, oy, oz, dx, dy, dz]`
    /// from root SRV `t0 space1`, calls [`emit_ray_valid`], and stores `[valid, clamped_tmin_bits]`
    /// to root UAV `u0 space1`.
    fn build_ray_valid_shader(clamp_tmin: bool) -> (Vec<u8>, Vec<String>) {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let i32t = s.t.i32;
        let f32t = s.t.f32;
        let (b, zero, one) = (0, s.m.i32(0), s.m.i32(1));
        let (in_h, out_h) = (s.root_srv_handle(0), s.root_uav_handle(0));
        let tid = s.op(b, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero]);
        let stride32 = s.m.i32(32);
        let in_off0 = s.m.bin(b, Bin::Mul, tid, stride32);
        let sixteen = s.m.i32(16);
        let in_off1 = s.m.bin(b, Bin::Add, in_off0, sixteen);
        let res_ty = s.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
        let (undef, four, mask_f) = (s.m.undef(i32t), s.m.i32(4), s.m.i8(0xF));
        let row0 = s.op(
            b,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            res_ty,
            139,
            &[in_h, in_off0, undef, mask_f, four],
        );
        let row1 = s.op(
            b,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            res_ty,
            139,
            &[in_h, in_off1, undef, mask_f, four],
        );
        let mut f = Vec::with_capacity(8);
        for c in 0..4 {
            let v = s.m.extract(b, row0, c);
            f.push(s.m.cast(b, Cast::Bitcast, v, f32t));
        }
        for c in 0..4 {
            let v = s.m.extract(b, row1, c);
            f.push(s.m.cast(b, Cast::Bitcast, v, f32t));
        }
        let tmin = if clamp_tmin { f[0] } else { s.m.f32(0) };
        let (valid, clamped_tmin) = emit_ray_valid(
            &mut s,
            b,
            tmin,
            clamp_tmin,
            f[1],
            [f[2], f[3], f[4]],
            [f[5], f[6], f[7]],
        );
        let valid_i32 = s.m.select(b, valid, one, zero);
        let clamped_i32 = s.m.cast(b, Cast::Bitcast, clamped_tmin, i32t);
        let eight = s.m.i32(8);
        let out_off = s.m.bin(b, Bin::Mul, tid, eight);
        let mask = s.m.i8(0x3);
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[out_h, out_off, undef, valid_i32, clamped_i32, undef, undef, mask, four],
        );
        s.m.terminate(b, Term::Ret);
        let dxil = s.finish();
        let ops: Vec<String> = crate::emit::lower::int_image_load_tests::dxil_names(&dxil)
            .into_iter()
            .filter_map(|n| n.strip_prefix("dx.op.").map(str::to_string))
            .collect();
        (dxil, ops)
    }

    #[test]
    fn ray_valid_emits_bit_compare_and_validates() {
        for clamp_tmin in [true, false] {
            let (mut shader, ops) = build_ray_valid_shader(clamp_tmin);
            assert!(
                !ops.iter().any(|op| op == "binary.f32"),
                "the range check must not use FMax: {ops:?}"
            );
            #[cfg(windows)]
            {
                let explicit = validator::Validator::default_path();
                if let Ok(mut v) = validator::Validator::load(explicit.as_deref()) {
                    v.validate(&mut shader)
                        .unwrap_or_else(|e| panic!("clamp_tmin={clamp_tmin}: {e}"));
                }
            }
            let _ = shader;
        }
    }

    #[test]
    fn opaque_straight_line_requires_opaque_or_cull_non_opaque_without_force_non_opaque() {
        assert!(opaque_straight_line(RAY_FLAG_FORCE_OPAQUE));
        assert!(opaque_straight_line(RAY_FLAG_CULL_NON_OPAQUE));
        assert!(opaque_straight_line(RAY_FLAG_FORCE_OPAQUE | 0x04));
        assert!(!opaque_straight_line(0));
        assert!(!opaque_straight_line(RAY_FLAG_FORCE_NON_OPAQUE));
        assert!(!opaque_straight_line(RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_FORCE_NON_OPAQUE));
        assert!(!opaque_straight_line(RAY_FLAG_CULL_NON_OPAQUE | RAY_FLAG_FORCE_NON_OPAQUE));
    }

    /// The getters DXR leaves undefined on a query that committed nothing: front face,
    /// barycentrics, and the instance, geometry and primitive getters.
    const HIT_ONLY: [u32; 8] = [192, 194, 207, 208, 209, 210, 214, 215];

    /// A compute program that traces in the lanes after the first, walks the query, reads
    /// its committed hit through [`Shader::committed_record`] (or the old way, with
    /// `guarded` false) and stores every value read, so none is dead.
    fn committed_fixture(guarded: bool, bary: bool, geometry: bool) -> Shader {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let (i1, i32t, f32t, void) = (s.t.i1, s.t.i32, s.t.f32, s.t.void);
        let start = s.entry;
        let (trace, walk, after) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
        let (scene, out) = (s.rtas_handle(SLOT_RTAS), s.root_uav_handle(0));
        let (zero, flags, mask) = (s.m.i32(0), s.m.i32(RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES), s.m.i32(0xFF));
        let (z, one) = (s.m.f32(0), s.m.f32(1.0f32.to_bits()));
        let lane = s.op(start, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[zero]);
        let run = s.m.cmp(start, pred::NE, lane, zero);
        let rq = s.op(start, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[flags]);
        s.m.terminate(start, Term::CondBr(run, trace, after));
        s.op(trace, "rayQuery_TraceRayInline", Attr::NoUnwind, void, 179, &[rq, scene, flags, mask, z, z, z, z, z, z, one, one]);
        s.m.terminate(trace, Term::Br(walk));
        let more = s.op(walk, "rayQuery_Proceed.i1", Attr::NoUnwind, i1, 180, &[rq]);
        s.m.terminate(walk, Term::CondBr(more, walk, after));
        let (join, values) = if guarded {
            s.committed_record(after, run, rq, bary, geometry)
        } else {
            // (the old emission's shape: every getter in the one guarded block)
            let (d, join) = (s.m.new_block(), s.m.new_block());
            s.m.terminate(after, Term::CondBr(run, d, join));
            let status = s.op(d, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, COMMITTED_STATUS, &[rq]);
            let k = s.m.i32(COMMITTED_TRIANGLE_HIT);
            let hit = s.m.cmp(d, pred::EQ, status, k);
            let front = s.op(d, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1, 192, &[rq]);
            let mut inside = vec![hit, front];
            inside.extend(s.query_fields(d, rq, true));
            s.m.terminate(d, Term::Br(join));
            let fls = s.m.bool(false);
            let values = inside
                .into_iter()
                .map(|v| {
                    let ty = s.m.type_of(v);
                    let outside = if ty == i1 { fls } else { zero };
                    let phi = s.m.phi(join, ty);
                    s.m.set_phi(phi, vec![(v, d), (outside, after)]);
                    phi
                })
                .collect();
            (join, values)
        };
        let (undef, x, align) = (s.m.undef(i32t), s.m.i8(1), s.m.i32(4));
        for (k, &v) in values.iter().enumerate() {
            let ty = s.m.type_of(v);
            let data = if ty == i1 {
                s.m.cast(join, Cast::ZExt, v, i32t)
            } else if ty == f32t {
                s.m.cast(join, Cast::Bitcast, v, i32t)
            } else {
                v
            };
            let at = s.m.i32(4 * k as u32);
            s.op(join, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[out, at, undef, data, undef, undef, undef, x, align]);
        }
        s.m.terminate(join, Term::Ret);
        s
    }

    /// The hit-only getters' calls in `m`, each with whether only a committed triangle
    /// reaches it.
    fn hit_only_calls(m: &crate::emit::bitcode::Module) -> Vec<(u32, bool)> {
        m.calls_behind_test(&HIT_ONLY, COMMITTED_STATUS, u64::from(COMMITTED_TRIANGLE_HIT))
    }

    #[test]
    fn committed_getters_are_reached_only_through_a_committed_triangle() {
        for bary in [false, true] {
            for geometry in [false, true] {
                let s = committed_fixture(true, bary, geometry);
                let calls = hit_only_calls(&s.m);
                // front, the five fields, and the barycentrics' two and the unshifted geometry
                assert_eq!(calls.len(), 6 + 2 * usize::from(bary) + usize::from(geometry), "{calls:?}");
                assert!(calls.iter().all(|c| c.1), "bary={bary} geometry={geometry}: {calls:?}");
                // and still after the clean-up passes a finished program goes through
                let mut seen = Vec::new();
                let _ = s.finish_with(|f| seen = hit_only_calls(&f.m));
                assert!(!seen.is_empty() && seen.iter().all(|c| c.1), "optimised: {seen:?}");
            }
        }
    }

    #[test]
    fn the_guard_keys_the_shader_cache() {
        assert!(crate::SWITCHES.contains(&"VICTORYX_RQ_GUARD"));
    }

    #[test]
    fn the_old_emission_reads_the_getters_on_a_miss() {
        // The check itself: it must tell the old shape from the guarded one.
        let s = committed_fixture(false, false, false);
        let calls = hit_only_calls(&s.m);
        assert!(!calls.is_empty() && calls.iter().all(|c| !c.1), "{calls:?}");
    }

    #[test]
    fn committed_record_keeps_t_on_a_miss_and_zeroes_the_rest() {
        let mut s = Shader::new(false);
        let (entry, i32t, flags) = (s.entry, s.t.i32, s.m.i32(0));
        let rq = s.op(entry, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[flags]);
        let run = s.m.bool(true);
        let (_, values) = s.committed_record(entry, run, rq, true, true);
        // hit, t, front, geometry, two barycentrics, five fields
        assert_eq!(values.len(), 11);
        let zero = |v: V| s.m.int_k(v).is_some_and(|k| k.1 == 0) || s.m.float_k(v).is_some_and(|f| f.to_bits() == 0);
        for (k, &v) in values.iter().enumerate() {
            let incoming = s.m.phi_incoming(v).expect("a phi at the join");
            assert_eq!(incoming.len(), 3, "value {k}: hit, traced miss, untraced");
            let untraced = incoming.iter().find(|e| e.1 == s.entry).expect("an edge from the entry").0;
            assert!(zero(untraced), "value {k}: an untraced lane gets 0");
            let read: Vec<V> = incoming.iter().filter(|e| e.1 != s.entry).map(|e| e.0).collect();
            if k == 1 {
                // A traced miss keeps CommittedRayT (TMax), as the old emission did.
                assert!(read[0] == read[1] && s.m.dx_opcode(read[0]) == Some(COMMITTED_RAY_T), "{read:?}");
            } else {
                assert_eq!(read.iter().filter(|&&v| zero(v)).count(), 1, "value {k}: a miss gets 0 or false");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn committed_record_validates() {
        let explicit = validator::Validator::default_path();
        let Ok(mut v) = validator::Validator::load(explicit.as_deref()) else { return };
        for (bary, geometry) in [(false, false), (true, true)] {
            let mut dxil = committed_fixture(true, bary, geometry).finish();
            v.validate(&mut dxil).unwrap_or_else(|e| panic!("bary={bary} geometry={geometry}: {e}"));
        }
    }
}
