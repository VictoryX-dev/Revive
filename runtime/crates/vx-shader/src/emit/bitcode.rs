//! A DXIL module and its LLVM 3.7 bitcode, written with unabbreviated
//! records only (the format DXIL fixes; codes from LLVM's `LLVMBitCodes.h`).
//!
//! Values are symbolic while the module is built ([`V`]) and numbered when
//! it is written: functions, then constants (all at module level), then the
//! instructions of `main` in block order.

mod mesh_once;
pub mod opt;
mod pairs;

pub(super) use rustc_hash::{FxHashMap, FxHasher};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Ty(u32);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TypeDef {
    Void,
    Int(u32),
    Half,
    Float,
    Double,
    /// Pointee and address space.
    Ptr(Ty, u32),
    Struct(Option<String>, Vec<Ty>),
    Array(u32, Ty),
    Vector(u32, Ty),
    Func(Ty, Vec<Ty>),
}

/// A value: a global variable, a function, a module constant, or an
/// instruction result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum V {
    Global(u32),
    Func(u32),
    Const(u32),
    Inst(u32),
}

/// A global variable declaration (thread-group shared memory).
struct Global {
    name: String,
    ty: Ty,
    /// Its pointer type.
    ptr: Ty,
    space: u32,
    /// An internal constant with this initialiser (a constant table).
    init: Option<u32>,
    /// With `init`: an internal variable the program writes (each thread's own, as HLSL's
    /// `static`), not a constant.
    mutable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Const {
    Int(i64),
    Half(u16),
    Float(u32),
    Undef,
    Aggregate(Vec<u32>),
}

/// LLVM binary opcodes (the same codes serve the float forms).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bin {
    Add = 0,
    Sub = 1,
    Mul = 2,
    UDiv = 3,
    SDiv = 4,
    URem = 5,
    Shl = 7,
    LShr = 8,
    AShr = 9,
    And = 10,
    Or = 11,
    Xor = 12,
}

/// `atomicrmw` operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rmw {
    Xchg = 0,
    Add = 1,
    Sub = 2,
    And = 3,
    Or = 5,
    Xor = 6,
    Max = 7,
    Min = 8,
    UMax = 9,
    UMin = 10,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cast {
    Trunc = 0,
    ZExt = 1,
    SExt = 2,
    FpToUi = 3,
    FpToSi = 4,
    UiToFp = 5,
    SiToFp = 6,
    FpTrunc = 7,
    Bitcast = 11,
}

/// Compare predicates: floats 0-15, integers 32-41.
pub(crate) mod pred {
    // FALSE and TRUE are not emitted: WARP removes its device on them (and
    // DXC folds them away), so constant compares lower as constants.
    #[allow(dead_code)]
    pub const FALSE: u8 = 0;
    pub const OEQ: u8 = 1;
    pub const OGT: u8 = 2;
    pub const OGE: u8 = 3;
    pub const OLT: u8 = 4;
    pub const OLE: u8 = 5;
    // Not emitted: the AMD D3D12 driver treats it as UNE, so `v_cmp_lg`
    // lowers as OLT | OGT instead.
    #[allow(dead_code)]
    pub const ONE: u8 = 6;
    pub const ORD: u8 = 7;
    pub const UNO: u8 = 8;
    pub const UEQ: u8 = 9;
    pub const UGT: u8 = 10;
    pub const UGE: u8 = 11;
    pub const ULT: u8 = 12;
    pub const ULE: u8 = 13;
    pub const UNE: u8 = 14;
    #[allow(dead_code)]
    pub const TRUE: u8 = 15;
    pub const EQ: u8 = 32;
    pub const NE: u8 = 33;
    pub const IUGT: u8 = 34;
    pub const IUGE: u8 = 35;
    pub const IULT: u8 = 36;
    pub const IULE: u8 = 37;
    pub const SGT: u8 = 38;
    pub const SGE: u8 = 39;
    pub const SLT: u8 = 40;
    pub const SLE: u8 = 41;
}

/// LLVM 3.7 `FastMathMap` flags for floating-point `Op::Bin` (`FUNC_CODE_INST_BINOP`).
pub(crate) mod fmf {
    /// `AllowReciprocal` (`arcp`): permits lowering `1.0 / x` to hardware `rcp(x)`
    /// without assuming inputs are non-NaN/non-Inf or ignoring signed zeros.
    pub const ARCP: u8 = 1 << 4;
    /// NaN/Inf-safe fast-math flags (`UnsafeAlgebra | nsz | arcp` = `0x19`):
    /// strips `nnan` (`0x02`) and `ninf` (`0x04`) on AMD hosts (`amd_strict_fp()`)
    /// so `amdxc64.dll` keeps NaN/Inf guards intact and never propagates black
    /// shadow blocks through indirect lighting (`VGLALALA/vodka-rdna` `72a4ee1e`,
    /// GPL-3.0-or-later).
    pub const SAFE_FAST: u8 = 0x19;
    /// Full LLVM 3.7 `fast` (`UnsafeAlgebra | nnan | ninf | nsz | arcp` = `0x1f`):
    /// emitted on non-strict `f32` `Add`/`Sub`/`Mul` when full fast-FP is
    /// explicitly enabled (`REVIVE_AMD_FAST_FP=1`).
    pub const FAST: u8 = 0x1f;
}

#[derive(Debug, Clone)]
enum Op {
    Bin(Bin, V, V, u8),
    Cast(Cast, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Extract(V, u32),
    Call(u32, Vec<V>),
    /// Filled in later: (value, block).
    Phi(Vec<(V, usize)>),
    /// `getelementptr` over the pointee type, from a pointer.
    Gep(Ty, V, Vec<V>),
    Load(V),
    /// Pointer, value.
    Store(V, V),
    AtomicRmw(Rmw, V, V),
    /// Pointer, expected, new; returns `{i32, i1}`.
    CmpXchg(V, V, V),
}

#[derive(Debug, Clone)]
struct Inst {
    ty: Ty,
    op: Op,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Term {
    Br(usize),
    CondBr(V, usize, usize),
    Ret,
}

#[derive(Debug, Clone, Default)]
struct Block {
    phis: Vec<u32>,
    body: Vec<u32>,
    term: Option<Term>,
}

/// Function attributes of a `dx.op` declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attr {
    ReadNone = 1,
    NoUnwind = 2,
    ReadOnly = 3,
    /// Barriers.
    NoDuplicate = 4,
}

struct Func {
    name: String,
    ty: Ty,
    attr: Option<Attr>,
    body: bool,
}

/// A metadata node operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Md(u32);

enum MdDef {
    Str(String),
    Value(Ty, V),
    Node(Vec<Option<Md>>),
}

#[derive(Default)]
pub(crate) struct Module {
    types: Vec<TypeDef>,
    type_ids: FxHashMap<TypeDef, u32>,
    /// Cached primitive type ids, populated on first insertion so `types` order
    /// is unchanged while hot queries (`i32`, `bool`, `void`, `f32`) avoid hashing.
    ty_void: Option<Ty>,
    ty_i1: Option<Ty>,
    ty_i8: Option<Ty>,
    ty_i16: Option<Ty>,
    ty_i32: Option<Ty>,
    ty_f16: Option<Ty>,
    ty_f32: Option<Ty>,
    /// Whether the module declares SM 6.2 native 16-bit types (`i8:8-i16:16-f16:16`
    /// data layout instead of `i8:32-i16:32-f16:32`; ported from `larpcity/larp` #3656,
    /// GPL-3.0-or-later).
    pub(crate) native_low_precision: bool,
    /// `waveReadLaneFirst` instruction ids emitted for AMD `heap_first_lane` that
    /// `fold_uniform_wave_reads` must preserve for the driver (guard from `Androtim/MiniXS` #660).
    pub(crate) pinned_wave_reads: std::collections::HashSet<u32>,
    /// `REVIVE_EXACT_OPT`: the integer upper bounds may use the exact range facts
    /// ([`Module::with_exact_ranges`]: `or`/`xor` as a sum, lane reads, loop counters bounded by
    /// their exit tests, `firstbitlo` of a value never 0), where a caller asks for them; and
    /// the rewrites of a raw view's shift guard (`share_view_shift_bounds` of its select form,
    /// [`Module::drop_proven_view_bounds`]).
    pub(crate) exact_ranges: bool,
    /// Inside [`Module::with_exact_ranges`].
    range_scope: std::cell::Cell<bool>,
    /// The predecessors of each block, made on the first need inside
    /// [`Module::with_exact_ranges`] (no pass changes the blocks' edges inside it).
    range_preds: std::cell::RefCell<Option<Vec<Vec<usize>>>>,
    /// [`Module::unsigned_max`] by `(value, bits, depth)` inside [`Module::with_exact_ranges`]
    /// (cleared when the scope ends).
    range_memo: std::cell::RefCell<FxHashMap<(V, u32, u32), u64>>,
    /// Keep `dx.op.waveReadLaneFirst` calls intact on AMD pixel shaders even when
    /// `wave_uniform` proves every lane holds the same value (ported from
    /// `iceboerg00/larp-amd` `9fc9808c`, GPL-3.0-or-later).
    pub(crate) keep_first_lane: bool,
    /// Keep the non-uniform flag on `dx.op.createHandleFromHeap` intact on AMD hosts
    /// (`iceboerg00/larp-amd` `9fc9808c`, GPL-3.0-or-later).
    pub(crate) keep_non_uniform: bool,
    /// Keep the first-lane read of an integer division's float estimate
    /// ([`super::bounced_light`]).
    pub(crate) keep_divide_estimates: bool,
    /// Selective fast-FP mode (`REVIVE_AMD_FAST_FP=1`; off unless asked for):
    /// emits LLVM `fast` (`0x1f`) on non-strict `f32` `Add`/`Sub`/`Mul` and enables
    /// non-strict `fmul + fadd -> FMad` contraction (`VGLALALA/vodka-rdna` `c9d5ed1f`,
    /// GPL-3.0-or-later).
    pub(crate) fast_fp: bool,
    /// The f32 facts also see a bitcast of an `i32` select or phi of constants
    /// ([`Module::bitcast_k_choices`]). Set for `REVIVE_EXACT_OPT`, and never with
    /// fast-FP: there a guard the facts newly fold away could let the `FMad` contraction (or
    /// the driver, on `fast` operations) fuse a multiply it could not fuse before, which
    /// changes bits.
    pub(crate) exact_facts: bool,
    /// Output signature IDs whose backward dataflow cone must stay strictly
    /// IEEE-exact (`SV_Position`, `SV_Depth*`, `SV_ClipDistance`, `SV_CullDistance`).
    strict_outputs: Vec<u32>,
    /// Allows contracting single-use same-block non-strict `fmul + fadd` into
    /// `dx.op.tertiary.f32(FMad)` during optimisation.
    pub(crate) allow_fmad_contract: bool,
    /// A pixel program ([`Self::set_pixel_stage`]): guards against helper-lane
    /// dynamic wave skips and enables pixel-specific heuristics.
    pub(crate) pixel_stage: bool,
    /// Native GFX10 VGPR count declared by the console binary (`x.native.vgprs`),
    /// used by `opt::pressure` to avoid misclassifying low-VGPR SGPR-heavy programs
    /// as high-VGPR-pressure `Balanced` candidates.
    pub(crate) native_vgprs: Option<u32>,
    /// Set by `emit::bitcode::opt` when this module has high console VGPR demand
    /// (`native_vgprs >= 80`) or uses pressure-restricted LICM/CSE or active
    /// sinking/rematerialization, telling `emit::dxc_opt` to run
    /// `PRESSURE_SAFE_PASSES` without re-hoisting loop invariants (`-licm`) or
    /// widening cross-block live ranges (`-gvn`, `-early-cse`, `-reassociate`).
    pub(crate) preserve_vgpr_pressure: bool,
    /// `REVIVE_WAVE_UNIFORM_OPT` as this module takes it, and whether the
    /// host is NVIDIA's for it (`None`: as the process says).
    wave_uniform: Option<(bool, bool)>,
    consts: Vec<(Ty, Const)>,
    const_ids: FxHashMap<(Ty, Const), u32>,
    globals: Vec<Global>,
    funcs: Vec<Func>,
    func_ids: FxHashMap<String, u32>,
    insts: Vec<Inst>,
    blocks: Vec<Block>,
    mds: Vec<MdDef>,
    named: Vec<(String, Vec<Md>)>,
}

/// The most constants a phi may join for [`Module::bitcast_k_choices`]; a phi of more is left
/// unknown (a short list keeps each fact over it cheap).
const MAX_K_CHOICES: usize = 8;
/// How many instructions deep the f32 value-range analyses look
/// ([`Module::is_provably_finite_f32`] and its kin).
const RANGE_DEPTH: u32 = 6;
/// The least lower bound that makes a value non-zero: far above the least normal (~1.2e-38),
/// so the value never flushes.
const NONZERO_LO: f64 = 1e-30;
/// Arithmetic bounds give up above this, far below `f32::MAX` (~3.4e38), so a sum or a
/// product of two bounded values cannot round to infinity.
const MAX_ARITH_BOUND: f64 = 1e35;
/// Relative slack per step: `fadd` and `fmul` round correctly (2^-24), and D3D holds `fdiv`
/// (2.5 ulp), `sqrt`, `rsqrt`, `exp` and `log` to about 2^-21; 1e-6 is above all of them.
const ROUND_UP: f64 = 1.0 + 1e-6;
const ROUND_DOWN: f64 = 1.0 - 1e-6;
/// D3D bounds `sin` and `cos` to an absolute error of 0.0008 for inputs within ±100π only.
const TRIG_DOMAIN: f64 = 100.0 * std::f64::consts::PI;
const TRIG_BOUND: f64 = 1.001;
/// An absolute slack on `log2` (D3D bounds its absolute error near 1).
const LOG_PAD: f64 = 1e-3;
/// D3D bounds a division's error only for divisors of magnitude up to 2^126.
const DIV_MAX_DIVISOR: f64 = 8.507_059_173_023_462e37;

/// The least `f32` at least `m` (a bound on a finite `f32`'s size), and at most `f32::MAX`,
/// which bounds every finite `f32` anyway: never +Inf.
#[cfg_attr(not(test), allow(dead_code))]
fn f32_bound(m: f64) -> f32 {
    if m >= f64::from(f32::MAX) {
        return f32::MAX;
    }
    let r = m as f32;
    if f64::from(r) < m { r.next_up() } else { r }
}

impl Module {
    /// Preserves `dx.op.waveReadLaneFirst` calls during optimisation on AMD pixel
    /// shaders (`iceboerg00/larp-amd` `9fc9808c`, GPL-3.0-or-later).
    pub(crate) fn set_keep_first_lane(&mut self, on: bool) {
        self.keep_first_lane = on;
    }

    /// Preserves the non-uniform mark on `dx.op.createHandleFromHeap` during
    /// optimisation on AMD hosts (`iceboerg00/larp-amd` `9fc9808c`, GPL-3.0-or-later).
    pub(crate) fn set_keep_non_uniform(&mut self, on: bool) {
        self.keep_non_uniform = on;
    }

    /// Enables selective LLVM `fast` math flags on non-strict `f32` `Add`/`Sub`/`Mul`
    /// instructions (ported from `VGLALALA/vodka-rdna` `c9d5ed1f`, GPL-3.0-or-later).
    pub(crate) fn set_fast_fp(&mut self, on: bool) {
        self.fast_fp = on;
    }

    /// See [`Self::exact_facts`].
    pub(crate) fn set_exact_facts(&mut self, on: bool) {
        self.exact_facts = on;
    }

    /// See [`Self::exact_ranges`].
    pub(crate) fn set_exact_ranges(&mut self, on: bool) {
        self.exact_ranges = on;
    }

    /// Marks output signature IDs whose backward dataflow cone must stay strictly
    /// IEEE-exact (no LLVM `fast` flags and no `FMad` contraction).
    pub(crate) fn set_strict_outputs(&mut self, ids: Vec<u32>) {
        self.strict_outputs = ids;
    }

    /// Enables safe non-strict `fmul + fadd -> FMad` contraction in [`Module::optimise`]
    /// (always skipping [`Self::strict_fp_insts`]).
    pub(crate) fn set_allow_fmad_contract(&mut self, on: bool) {
        self.allow_fmad_contract = on;
    }

    pub(crate) fn set_pixel_stage(&mut self) {
        self.pixel_stage = true;
    }

    pub(crate) fn set_native_vgprs(&mut self, vgprs: u32) {
        self.native_vgprs = Some(vgprs);
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn set_wave_uniform(&mut self, on: bool, nvidia: bool) {
        self.wave_uniform = Some((on, nvidia));
    }

    /// Rewrite pixel signature IDs before metadata and PSV0 are emitted.
    /// Keep the original row, column and vertex operands of each read.
    pub(super) fn remap_pixel_inputs(&mut self, map: &[(u32, u8)]) -> Option<()> {
        for i in 0..self.insts.len() {
            let Op::Call(f, args) = &self.insts[i].op else {
                continue;
            };
            let name = &self.funcs[*f as usize].name;
            if !name.starts_with("dx.op.loadInput.") && !name.starts_with("dx.op.attributeAtVertex.")
            {
                continue;
            }
            let old = usize::try_from(self.int_value(*args.get(1)?)?).ok()?;
            let col = u8::try_from(self.int_value(*args.get(3)?)?).ok()?;
            let &(id, width) = map.get(old)?;
            if col >= width {
                return None;
            }
            let value = self.i32(id);
            if let Op::Call(_, args) = &mut self.insts[i].op {
                args[1] = value;
            }
        }
        Some(())
    }

    /// Whether `v` may hold a non-finite float (`±Inf` or `NaN`) from a direct
    /// non-finite-producing op (`fdiv`/`v_rcp_f32`, `log2`, `rsqrt`, `exp2`, or
    /// a non-finite constant), traced up to `depth` hops through selects, phis,
    /// bitcasts, negations, and `fabs`.
    pub(crate) fn may_be_non_finite(&self, v: V, depth: u32) -> bool {
        match v {
            V::Const(_) => self.float_k(v).is_some_and(|x| !x.is_finite()),
            V::Inst(idx) => {
                let inst = &self.insts[idx as usize];
                match &inst.op {
                    Op::Bin(Bin::SDiv, _, _, _) => {
                        matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                    }
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        if name == "dx.op.unary.f32" {
                            match args.first().and_then(|&op| self.int_value(op)) {
                                // 21 = Exp, 23 = Log, 25 = Rsqrt
                                Some(21 | 23 | 25) => true,
                                // 6 = FAbs
                                Some(6) if depth > 0 => args
                                    .get(1)
                                    .is_some_and(|&a| self.may_be_non_finite(a, depth - 1)),
                                _ => false,
                            }
                        } else {
                            false
                        }
                    }
                    Op::Bin(Bin::Sub, a, b, _)
                        if depth > 0
                            && matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                            && self.float_k(*a) == Some(0.0) =>
                    {
                        self.may_be_non_finite(*b, depth - 1)
                    }
                    Op::Select(_, t, f) if depth > 0 => {
                        self.may_be_non_finite(*t, depth - 1)
                            || self.may_be_non_finite(*f, depth - 1)
                    }
                    Op::Phi(arms) if depth > 0 => {
                        arms.iter().any(|&(a, _)| self.may_be_non_finite(a, depth - 1))
                    }
                    Op::Cast(Cast::Bitcast, x) if depth > 0 => {
                        self.may_be_non_finite(*x, depth - 1)
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Instructions whose `f32` binary ops must stay strictly IEEE-exact (no
    /// LLVM `fast` flags and no `FMad` contraction):
    /// - The full backward dataflow cone of every `storeOutput` /
    ///   `storeVertexOutput` targeting `self.strict_outputs` (`SV_Position`,
    ///   `SV_Depth*`, `SV_ClipDistance`, `SV_CullDistance`), including through
    ///   LDS loads/stores.
    /// - The full backward dataflow cone of `dx.op.isSpecialFloat.*` and
    ///   `fcmp ord` / `uno` so `nnan`/`ninf` never eliminates NaN/Inf checks.
    /// - The full backward dataflow cone of `dx.op.rayQuery_TraceRayInline` so
    ///   ray origin, direction, tmin, and tmax stay bit-exact.
    /// - Float `fdiv` (`Bin::SDiv`, preserving its own explicit `fmf` such as
    ///   `fmf::ARCP` on non-quantized reciprocals) and float `Add`/`Sub`/`Mul`
    ///   directly consuming a potentially non-finite operand (`may_be_non_finite`).
    pub(super) fn strict_fp_insts(&self) -> Vec<bool> {
        let mut strict = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |v: V, strict: &mut [bool], work: &mut Vec<u32>| {
            if let V::Inst(idx) = v
                && !strict[idx as usize]
            {
                strict[idx as usize] = true;
                work.push(idx);
            }
        };
        let mut has_stores = false;
        for blk in &self.blocks {
            for &i in &blk.body {
                let inst = &self.insts[i as usize];
                match &inst.op {
                    Op::Store(..) => has_stores = true,
                    Op::Bin(Bin::SDiv, _, _, _)
                        if matches!(self.types[inst.ty.0 as usize], TypeDef::Float) =>
                    {
                        strict[i as usize] = true;
                    }
                    Op::Bin(Bin::Add | Bin::Sub | Bin::Mul, a, b, _)
                        if matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                            && (self.may_be_non_finite(*a, 2)
                                || self.may_be_non_finite(*b, 2)) =>
                    {
                        strict[i as usize] = true;
                    }
                    Op::Cmp(p, a, b) if matches!(*p, pred::ORD | pred::UNO) => {
                        mark(*a, &mut strict, &mut work);
                        mark(*b, &mut strict, &mut work);
                    }
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        if !self.strict_outputs.is_empty()
                            && (name.starts_with("dx.op.storeOutput.")
                                || name.starts_with("dx.op.storeVertexOutput."))
                            && let Some(&sig_v) = args.get(1)
                            && let Some(sig_id) = self.int_value(sig_v)
                            && u32::try_from(sig_id)
                                .ok()
                                .is_some_and(|id| self.strict_outputs.contains(&id))
                            && let Some(&val) = args.get(4)
                        {
                            mark(val, &mut strict, &mut work);
                        } else if name.starts_with("dx.op.isSpecialFloat.")
                            && let Some(&val) = args.get(1)
                        {
                            mark(val, &mut strict, &mut work);
                        } else if name == "dx.op.rayQuery_TraceRayInline" {
                            for &arg in args.iter().skip(1) {
                                mark(arg, &mut strict, &mut work);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut seeded_lds = false;
        while let Some(i) = work.pop() {
            if matches!(self.insts[i as usize].op, Op::Load(..)) && has_stores && !seeded_lds {
                seeded_lds = true;
                for blk in &self.blocks {
                    for &s in &blk.body {
                        if let Op::Store(_, val) = self.insts[s as usize].op {
                            mark(val, &mut strict, &mut work);
                        }
                    }
                }
            }
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(v, &mut strict, &mut work);
            });
        }
        strict
    }

    fn ty(&mut self, def: TypeDef) -> Ty {
        if let Some(&t) = self.type_ids.get(&def) {
            return Ty(t);
        }
        let t = Ty(self.types.len() as u32);
        match def {
            TypeDef::Void => self.ty_void = Some(t),
            TypeDef::Int(1) => self.ty_i1 = Some(t),
            TypeDef::Int(8) => self.ty_i8 = Some(t),
            TypeDef::Int(16) => self.ty_i16 = Some(t),
            TypeDef::Int(32) => self.ty_i32 = Some(t),
            TypeDef::Half => self.ty_f16 = Some(t),
            TypeDef::Float => self.ty_f32 = Some(t),
            _ => {}
        }
        self.types.push(def.clone());
        self.type_ids.insert(def, t.0);
        t
    }

    pub fn void(&mut self) -> Ty {
        if let Some(t) = self.ty_void {
            return t;
        }
        self.ty(TypeDef::Void)
    }
    pub fn int(&mut self, bits: u32) -> Ty {
        match bits {
            1 => {
                if let Some(t) = self.ty_i1 {
                    return t;
                }
            }
            8 => {
                if let Some(t) = self.ty_i8 {
                    return t;
                }
            }
            16 => {
                if let Some(t) = self.ty_i16 {
                    return t;
                }
            }
            32 => {
                if let Some(t) = self.ty_i32 {
                    return t;
                }
            }
            _ => {}
        }
        self.ty(TypeDef::Int(bits))
    }
    pub fn half(&mut self) -> Ty {
        if let Some(t) = self.ty_f16 {
            return t;
        }
        self.ty(TypeDef::Half)
    }
    pub fn float(&mut self) -> Ty {
        if let Some(t) = self.ty_f32 {
            return t;
        }
        self.ty(TypeDef::Float)
    }
    pub fn double(&mut self) -> Ty {
        self.ty(TypeDef::Double)
    }
    pub fn ptr(&mut self, to: Ty) -> Ty {
        self.ty(TypeDef::Ptr(to, 0))
    }
    pub fn ptr_in(&mut self, to: Ty, space: u32) -> Ty {
        self.ty(TypeDef::Ptr(to, space))
    }
    pub fn array(&mut self, n: u32, of: Ty) -> Ty {
        self.ty(TypeDef::Array(n, of))
    }
    pub fn vector(&mut self, n: u32, of: Ty) -> Ty {
        self.ty(TypeDef::Vector(n, of))
    }
    pub fn named_struct(&mut self, name: &str, fields: Vec<Ty>) -> Ty {
        self.ty(TypeDef::Struct(Some(name.into()), fields))
    }
    pub fn func_ty(&mut self, ret: Ty, params: Vec<Ty>) -> Ty {
        self.ty(TypeDef::Func(ret, params))
    }

    fn is_void(&self, t: Ty) -> bool {
        self.types[t.0 as usize] == TypeDef::Void
    }

    fn constant(&mut self, ty: Ty, c: Const) -> V {
        let key = (ty, c);
        if let Some(&i) = self.const_ids.get(&key) {
            return V::Const(i);
        }
        let i = self.consts.len() as u32;
        self.consts.push(key.clone());
        self.const_ids.insert(key, i);
        V::Const(i)
    }

    pub fn int_const(&mut self, ty: Ty, v: i64) -> V {
        self.constant(ty, Const::Int(v))
    }
    pub fn i32(&mut self, v: u32) -> V {
        let t = self.int(32);
        self.int_const(t, i64::from(v as i32))
    }
    pub fn i8(&mut self, v: u8) -> V {
        let t = self.int(8);
        self.int_const(t, i64::from(v as i8))
    }
    pub fn bool(&mut self, v: bool) -> V {
        let t = self.int(1);
        self.int_const(t, -i64::from(v))
    }
    pub fn f16(&mut self, bits: u16) -> V {
        let t = self.half();
        self.constant(t, Const::Half(bits))
    }
    pub fn f32(&mut self, bits: u32) -> V {
        let t = self.float();
        self.constant(t, Const::Float(bits))
    }
    pub fn undef(&mut self, ty: Ty) -> V {
        self.constant(ty, Const::Undef)
    }
    /// A constant struct or array of constants.
    pub fn aggregate(&mut self, ty: Ty, fields: &[V]) -> V {
        let ids = fields
            .iter()
            .map(|f| match f {
                V::Const(i) => *i,
                _ => panic!("aggregate of a non-constant"),
            })
            .collect();
        self.constant(ty, Const::Aggregate(ids))
    }

    /// The value of an integer constant; `None` for anything else.
    pub fn int_value(&self, v: V) -> Option<i64> {
        match v {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Int(x) => Some(x),
                _ => None,
            },
            _ => None,
        }
    }

    /// The IEEE 754 bit pattern of an f32 constant; `None` for anything else.
    pub fn float_bits(&self, v: V) -> Option<u32> {
        match v {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Float(bits) => Some(bits),
                _ => None,
            },
            _ => None,
        }
    }

    /// The value of an f32 constant, through bitcasts (an `i32` constant bitcast to `float`
    /// included); `None` for anything else.
    ///
    /// Ported from neon-agi/tequila `3b383a4`.
    pub fn float_k(&self, mut v: V) -> Option<f32> {
        loop {
            match v {
                V::Const(i) => {
                    let (ty, c) = &self.consts[i as usize];
                    return match *c {
                        Const::Float(bits) => Some(f32::from_bits(bits)),
                        Const::Int(bits) if self.types[ty.0 as usize] == TypeDef::Int(32) => {
                            Some(f32::from_bits(bits as u32))
                        }
                        _ => None,
                    };
                }
                V::Inst(i) => match self.insts[i as usize].op {
                    Op::Cast(Cast::Bitcast, inner) => v = inner,
                    _ => return None,
                },
                _ => return None,
            }
        }
    }

    /// The f32 values `v` can hold where it is a constant ([`Module::float_k`]) or a bitcast
    /// of an `i32` select or phi whose every choice is a constant
    /// ([`Module::bitcast_k_choices`]); `None` for anything else.
    ///
    /// Why: a console program keeps its float literals in integer registers, so a choice of
    /// two literals (`s_cselect_b32 s0, 1.0, 0`, a `v_cndmask_b32` of two, a loop's constant
    /// start) reaches a float operation as `bitcast(select(c, i32 K1, i32 K2))`, which no
    /// constant test sees.
    pub fn f32_choices(&self, v: V) -> Option<Vec<f32>> {
        if let Some(k) = self.float_k(v) {
            return Some(vec![k]);
        }
        let V::Inst(i) = v else { return None };
        if self.types[self.insts[i as usize].ty.0 as usize] != TypeDef::Float {
            return None;
        }
        match self.insts[i as usize].op {
            Op::Cast(Cast::Bitcast, inner) => self.bitcast_k_choices(inner),
            _ => None,
        }
    }

    /// The f32 values `inner`, the `i32` operand of a bitcast to `f32`, can hold where it is
    /// a select or a phi of `i32` constants (a phi of at most [`MAX_K_CHOICES`]; `undef` is
    /// none). Every value: a select or phi moves one of its constants' 32 bits unchanged, in
    /// every lane, and the bitcast reads them as the float they are.
    pub fn bitcast_k_choices(&self, inner: V) -> Option<Vec<f32>> {
        let V::Inst(j) = inner else { return None };
        if self.types[self.insts[j as usize].ty.0 as usize] != TypeDef::Int(32) {
            return None;
        }
        let int_k = |x: V| match x {
            V::Const(c) => match self.consts[c as usize] {
                (ty, Const::Int(bits)) if self.types[ty.0 as usize] == TypeDef::Int(32) => {
                    Some(f32::from_bits(bits as u32))
                }
                _ => None,
            },
            _ => None,
        };
        match &self.insts[j as usize].op {
            Op::Select(_, x, y) => Some(vec![int_k(*x)?, int_k(*y)?]),
            Op::Phi(inc) if !inc.is_empty() && inc.len() <= MAX_K_CHOICES => {
                inc.iter().map(|&(x, _)| int_k(x)).collect()
            }
            _ => None,
        }
    }

    /// [`Self::bitcast_k_choices`] where the f32 facts may use it ([`Self::exact_facts`]).
    fn fact_choices(&self, inner: V) -> Option<Vec<f32>> {
        if self.exact_facts {
            self.bitcast_k_choices(inner)
        } else {
            None
        }
    }

    // ---- f32 value ranges ----
    //
    // Sound facts about an `f32` value for every input, used by the bit-exact folds in
    // `opt.rs`. DXIL's default `fp32` denormal mode (ReVIve declares none) lets the
    // implementation flush denormals or keep them, so nothing here leans on either: a value
    // proven non-zero is never a denormal, and a positive lower bound below the least normal
    // counts as 0. Bounds on approximate operations (`fdiv`, `sqrt`, `rsqrt`, `exp`, `log`,
    // `sin`, `cos`) use the D3D precision rules, padded.

    /// Whether `v`, an `f32`, is never ±0, a denormal, ±Inf or NaN: a test `v == 0` is false
    /// whether denormals flush or not.
    ///
    /// Ported from neon-agi/tequila `3b383a4`.
    pub fn is_provably_nonzero_finite_f32(&self, v: V) -> bool {
        self.nonzero_f32(v, 4, &mut Vec::new())
    }

    /// Whether `v`, an `f32`, is never ±Inf or NaN.
    ///
    /// Ported from neon-agi/tequila `3b383a4`.
    pub fn is_provably_finite_f32(&self, v: V) -> bool {
        self.f32_abs(v, RANGE_DEPTH, &mut Vec::new()).is_some()
    }

    /// Whether `v`, an `f32`, is never negative, -0, NaN or a denormal: +0, a positive
    /// normal, or +Inf. A test `v == 0` is then true exactly for +0, whether denormals flush
    /// or not.
    ///
    /// Ported from neon-agi/tequila `3b383a4`, without denormals (TEQUILA allows them: a
    /// denormal is +0 to a flushing compare and not to a multiply that keeps it).
    pub fn is_provably_nonneg_f32(&self, v: V) -> bool {
        self.nonneg_f32(v, RANGE_DEPTH, &mut Vec::new())
    }

    /// Whether `v`, an `f32`, is never strictly negative: `v` lies in
    /// `{-0.0} ∪ [+0.0, +Inf] ∪ {NaN}` (never negative normal, `-denormal`, or `-Inf`).
    /// Adding any value in `[f32::MIN_POSITIVE, +Inf] ∪ {NaN}` yields a value that is
    /// never `±0.0` or `±denormal` under both FTZ and keep-denormal modes.
    #[allow(dead_code)]
    pub(crate) fn is_nonneg_or_nan_f32(&self, v: V) -> bool {
        self.nonneg_or_nan_f32(v, 4, &mut Vec::new())
    }

    /// Whether `v`, an `f32`, lies in `[f32::MIN_POSITIVE, +Inf] ∪ {NaN}`: never `±0.0`,
    /// never `±denormal`, never negative, and never `-Inf`.
    pub(crate) fn is_pos_normal_or_inf_or_nan_f32(&self, v: V) -> bool {
        self.pos_normal_or_inf_or_nan_f32(v, 4, &mut Vec::new())
    }

    /// Whether `v`, an `f32`, is never `-0.0` and never `±denormal`, so `fcmp oeq v, ±0.0`
    /// holds if and only if `v` is exact `+0.0` (`0x0000_0000`) under both FTZ and
    /// keep-denormal modes.
    pub(crate) fn is_no_negzero_or_denorm_f32(&self, v: V) -> bool {
        self.no_negzero_or_denorm_f32(v, 4, &mut Vec::new())
    }

    /// An upper bound on `|v|` (rounded up to an `f32`, and at most `f32::MAX`, which bounds
    /// every finite `f32`) where `v`, an `f32`, is provably finite; `None` otherwise.
    ///
    /// Ported from neon-agi/tequila `3b383a4`.
    // No fold needs the bound itself yet (they ask only whether there is one).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn max_abs_f32(&self, v: V) -> Option<f32> {
        Some(f32_bound(self.f32_abs(v, RANGE_DEPTH, &mut Vec::new())?))
    }

    /// A `dx.op` call's name, opcode and operands after the opcode.
    fn dx_call(&self, i: u32) -> Option<(&str, i64, &[V])> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        let (code, rest) = args.split_first()?;
        Some((
            self.funcs[*f as usize].name.as_str(),
            self.int_value(*code)?,
            rest,
        ))
    }

    /// The `f32` behind `inner`, the operand of a bitcast to `f32`: itself if it is one, or
    /// the `f32` an `i32` was bitcast from.
    fn float_source(&self, inner: V) -> Option<V> {
        if self.types[self.type_of(inner).0 as usize] == TypeDef::Float {
            return Some(inner);
        }
        if let V::Inst(j) = inner
            && let Op::Cast(Cast::Bitcast, f) = self.insts[j as usize].op
            && self.types[self.type_of(f).0 as usize] == TypeDef::Float
        {
            return Some(f);
        }
        None
    }

    /// The instruction behind `v` if it is an `f32` one, with the depth left below it.
    fn f32_inst(&self, v: V, depth: u32) -> Option<(u32, u32)> {
        let V::Inst(i) = v else { return None };
        let next = depth.checked_sub(1)?;
        (self.types[self.insts[i as usize].ty.0 as usize] == TypeDef::Float).then_some((i, next))
    }

    /// The float values behind an `i32` select or phi bitcast to `f32` when
    /// [`Self::exact_facts`] is enabled and every arm is either a bitcast `f32` or an `i32`
    /// literal. Returns `(phi_id_if_phi, arms)` so callers can guard cycles via `visiting`.
    fn fact_f32_arms(&self, inner: V, visiting: &[u32]) -> Option<(Option<u32>, Vec<V>)> {
        if !self.exact_facts {
            return None;
        }
        let V::Inst(j) = inner else { return None };
        if self.types[self.insts[j as usize].ty.0 as usize] != TypeDef::Int(32) {
            return None;
        }
        let arm_f32 = |x: V| -> Option<V> {
            if let Some(f) = self.float_source(x) {
                Some(f)
            } else if self.float_k(x).is_some() {
                Some(x)
            } else {
                None
            }
        };
        match &self.insts[j as usize].op {
            Op::Select(_, x, y) => Some((None, vec![arm_f32(*x)?, arm_f32(*y)?])),
            Op::Phi(inc)
                if !inc.is_empty() && inc.len() <= MAX_K_CHOICES && !visiting.contains(&j) =>
            {
                let arms = inc
                    .iter()
                    .map(|&(x, _)| arm_f32(x))
                    .collect::<Option<Vec<_>>>()?;
                Some((Some(j), arms))
            }
            _ => None,
        }
    }

    /// [`Module::is_provably_nonzero_finite_f32`]: a normal constant, a select or acyclic
    /// phi of them, a negation (`±0 - x`, exact), scaling by `|k| >= 1` (when finite), or
    /// `fabs` of one, or else a finite value bounded away from zero (`>= NONZERO_LO` or
    /// `<= -NONZERO_LO`).
    fn nonzero_f32(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> bool {
        if self.float_k(v).is_some_and(f32::is_normal) {
            return true;
        }
        if let Some((i, next)) = self.f32_inst(v, depth) {
            match &self.insts[i as usize].op {
                Op::Cast(Cast::Bitcast, inner) => {
                    if let Some(f) = self.float_source(*inner) {
                        return self.nonzero_f32(f, next, visiting);
                    }
                    // Each constant by the constant rule above.
                    if let Some(ks) = self.fact_choices(*inner) {
                        return ks.iter().all(|k| k.is_normal());
                    }
                    if let Some((phi_id, arms)) = self.fact_f32_arms(*inner, visiting) {
                        if let Some(pid) = phi_id {
                            visiting.push(pid);
                        }
                        let all = arms.into_iter().all(|a| self.nonzero_f32(a, next, visiting));
                        if phi_id.is_some() {
                            visiting.pop();
                        }
                        return all;
                    }
                }
                Op::Select(_, x, y) => {
                    return self.nonzero_f32(*x, next, visiting)
                        && self.nonzero_f32(*y, next, visiting);
                }
                Op::Phi(inc) => {
                    if inc.is_empty() || visiting.contains(&i) {
                        return false;
                    }
                    visiting.push(i);
                    let all = inc
                        .iter()
                        .all(|&(val, _)| self.nonzero_f32(val, next, visiting));
                    visiting.pop();
                    return all;
                }
                Op::Bin(Bin::Sub, a, b, _) if self.float_k(*a).is_some_and(|k| k == 0.0) => {
                    return self.nonzero_f32(*b, next, visiting);
                }
                Op::Bin(Bin::Mul, a, b, _) => {
                    let scaled = (self
                        .float_k(*a)
                        .is_some_and(|k| k.is_finite() && k.abs() >= 1.0)
                        && self.nonzero_f32(*b, next, visiting))
                        || (self
                            .float_k(*b)
                            .is_some_and(|k| k.is_finite() && k.abs() >= 1.0)
                            && self.nonzero_f32(*a, next, visiting));
                    if scaled && self.f32_abs(v, RANGE_DEPTH, &mut Vec::new()).is_some() {
                        return true;
                    }
                }
                Op::Call(..) => {
                    if let Some(("dx.op.unary.f32", 6, &[x])) = self.dx_call(i) {
                        return self.nonzero_f32(x, next, visiting);
                    }
                }
                _ => {}
            }
        }
        let bounded_away = self
            .f32_lo(v, RANGE_DEPTH, &mut Vec::new())
            .is_some_and(|lo| lo >= NONZERO_LO)
            || self
                .f32_hi(v, RANGE_DEPTH, &mut Vec::new())
                .is_some_and(|hi| hi <= -NONZERO_LO);
        bounded_away && self.f32_abs(v, RANGE_DEPTH, &mut Vec::new()).is_some()
    }

    fn nonneg_f32(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> bool {
        if let Some(k) = self.float_k(v) {
            return !k.is_nan() && k.is_sign_positive() && !k.is_subnormal();
        }
        let Some((i, next)) = self.f32_inst(v, depth) else {
            return false;
        };
        let integer = |x: V| {
            matches!(x, V::Inst(j)
                if matches!(self.insts[j as usize].op, Op::Cast(Cast::UiToFp | Cast::SiToFp, _)))
        };
        match &self.insts[i as usize].op {
            // An integer: +0 or at least 1.
            Op::Cast(Cast::UiToFp, _) => true,
            Op::Cast(Cast::Bitcast, inner) => match self.float_source(*inner) {
                Some(f) => self.nonneg_f32(f, next, visiting),
                // Each constant by the constant rule above, or mixed float/literal arms.
                None => {
                    if let Some(ks) = self.fact_choices(*inner) {
                        ks.iter()
                            .all(|k| !k.is_nan() && k.is_sign_positive() && !k.is_subnormal())
                    } else if let Some((phi_id, arms)) = self.fact_f32_arms(*inner, visiting) {
                        if let Some(pid) = phi_id {
                            visiting.push(pid);
                        }
                        let all = arms.into_iter().all(|a| self.nonneg_f32(a, next, visiting));
                        if phi_id.is_some() {
                            visiting.pop();
                        }
                        all
                    } else {
                        false
                    }
                }
            },
            Op::Select(_, x, y) => {
                self.nonneg_f32(*x, next, visiting) && self.nonneg_f32(*y, next, visiting)
            }
            Op::Phi(inc) => {
                if inc.is_empty() || visiting.contains(&i) {
                    return false;
                }
                visiting.push(i);
                let all = inc
                    .iter()
                    .all(|&(val, _)| self.nonneg_f32(val, next, visiting));
                visiting.pop();
                all
            }
            // Sum of two non-negative non-denormals (+0, normal >= MIN_POSITIVE, or +Inf)
            // stays in the same set; otherwise fall back to `f32_lo >= MIN_POSITIVE`.
            Op::Bin(Bin::Add, a, b, _) => {
                (self.nonneg_f32(*a, next, visiting) && self.nonneg_f32(*b, next, visiting))
                    || self
                        .f32_lo(v, RANGE_DEPTH, &mut Vec::new())
                        .is_some_and(|lo| lo >= f64::from(f32::MIN_POSITIVE))
            }
            Op::Call(..) => {
                let exact = match self.dx_call(i) {
                    // `fabs` clears the sign; of a value that is never a denormal.
                    Some(("dx.op.unary.f32", 6, &[x])) => {
                        integer(x)
                            || self.nonneg_f32(x, next, visiting)
                            || self.nonzero_f32(x, next.min(4), visiting)
                    }
                    // `round_*` of a non-negative non-denormal yields +0, an integer >= 1, or +Inf.
                    Some(("dx.op.unary.f32", 26..=29, &[x])) => self.nonneg_f32(x, next, visiting),
                    // `fmax`/`fmin` of two non-negative non-denormals picks one of them.
                    Some(("dx.op.binary.f32", 35 | 36, &[a, b])) => {
                        self.nonneg_f32(a, next, visiting) && self.nonneg_f32(b, next, visiting)
                    }
                    // `legacyF16ToF32` on `[0x0000, 0x7c00]` yields +0, >= 2^-24 (normal f32), or +Inf.
                    Some(("dx.op.legacyF16ToF32", 131, &[h])) => self.max_u32(h, 4) <= 0x7c00,
                    _ => false,
                };
                exact
                    || self
                        .f32_lo(v, RANGE_DEPTH, &mut Vec::new())
                        .is_some_and(|lo| lo >= f64::from(f32::MIN_POSITIVE))
            }
            _ => self
                .f32_lo(v, RANGE_DEPTH, &mut Vec::new())
                .is_some_and(|lo| lo >= f64::from(f32::MIN_POSITIVE)),
        }
    }

    fn nonneg_or_nan_f32(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> bool {
        if let Some(k) = self.float_k(v) {
            return k.is_nan() || k >= 0.0;
        }
        if let Some((i, next)) = self.f32_inst(v, depth) {
            match &self.insts[i as usize].op {
                Op::Cast(Cast::UiToFp, _) => return true,
                Op::Cast(Cast::Bitcast, inner) => {
                    if let Some(f) = self.float_source(*inner) {
                        return self.nonneg_or_nan_f32(f, next, visiting);
                    }
                    if let Some(ks) = self.fact_choices(*inner) {
                        return ks.iter().all(|k| k.is_nan() || *k >= 0.0);
                    }
                    if let Some((phi_id, arms)) = self.fact_f32_arms(*inner, visiting) {
                        if let Some(pid) = phi_id {
                            visiting.push(pid);
                        }
                        let all = arms
                            .into_iter()
                            .all(|a| self.nonneg_or_nan_f32(a, next, visiting));
                        if phi_id.is_some() {
                            visiting.pop();
                        }
                        return all;
                    }
                }
                Op::Select(_, x, y) => {
                    return self.nonneg_or_nan_f32(*x, next, visiting)
                        && self.nonneg_or_nan_f32(*y, next, visiting);
                }
                Op::Phi(inc) => {
                    if inc.is_empty() || visiting.contains(&i) {
                        return false;
                    }
                    visiting.push(i);
                    let all = inc
                        .iter()
                        .all(|&(val, _)| self.nonneg_or_nan_f32(val, next, visiting));
                    visiting.pop();
                    return all;
                }
                Op::Bin(Bin::Add, a, b, _) => {
                    if self.nonneg_or_nan_f32(*a, next, visiting)
                        && self.nonneg_or_nan_f32(*b, next, visiting)
                    {
                        return true;
                    }
                }
                Op::Bin(Bin::Mul, a, b, _) => {
                    if a == b
                        || (self.nonneg_or_nan_f32(*a, next, visiting)
                            && self.nonneg_or_nan_f32(*b, next, visiting))
                    {
                        return true;
                    }
                }
                Op::Call(..) => match self.dx_call(i) {
                    // fabs, saturate, exp (2^x), frc, sqrt: never strictly negative
                    // (`sqrt(-0)` is `-0`, `sqrt(<0)` is `NaN`).
                    Some(("dx.op.unary.f32", 6 | 7 | 21 | 22 | 24, _)) => return true,
                    Some(("dx.op.binary.f32", 35 | 36, &[a, b]))
                        if self.nonneg_or_nan_f32(a, next, visiting)
                            && self.nonneg_or_nan_f32(b, next, visiting) =>
                    {
                        return true;
                    }
                    Some(("dx.op.tertiary.f32", 46, &[a, b, c]))
                        if (a == b
                            || (self.nonneg_or_nan_f32(a, next, visiting)
                                && self.nonneg_or_nan_f32(b, next, visiting)))
                            && self.nonneg_or_nan_f32(c, next, visiting) =>
                    {
                        return true;
                    }
                    Some((
                        "dx.op.dot2.f32" | "dx.op.dot3.f32" | "dx.op.dot4.f32",
                        code @ (54..=56),
                        args,
                    )) => {
                        let n = (code - 52) as usize;
                        if args.len() == 2 * n
                            && (0..n).all(|k| {
                                args[k] == args[n + k]
                                    || (self.nonneg_or_nan_f32(args[k], next, visiting)
                                        && self.nonneg_or_nan_f32(args[n + k], next, visiting))
                            })
                        {
                            return true;
                        }
                    }
                    Some(("dx.op.legacyF16ToF32", 131, &[h])) if self.max_u32(h, 4) < 0x8000 => {
                        return true;
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        self.f32_lo(v, RANGE_DEPTH, &mut Vec::new())
            .is_some_and(|lo| lo >= 0.0)
    }

    fn pos_normal_or_inf_or_nan_f32(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> bool {
        if let Some(k) = self.float_k(v) {
            return k.is_nan() || k >= f32::MIN_POSITIVE;
        }
        if let Some((i, next)) = self.f32_inst(v, depth) {
            match &self.insts[i as usize].op {
                Op::Cast(Cast::Bitcast, inner) => {
                    if let Some(f) = self.float_source(*inner) {
                        return self.pos_normal_or_inf_or_nan_f32(f, next, visiting);
                    }
                    if let Some(ks) = self.fact_choices(*inner) {
                        return ks.iter().all(|k| k.is_nan() || *k >= f32::MIN_POSITIVE);
                    }
                    if let Some((phi_id, arms)) = self.fact_f32_arms(*inner, visiting) {
                        if let Some(pid) = phi_id {
                            visiting.push(pid);
                        }
                        let all = arms
                            .into_iter()
                            .all(|a| self.pos_normal_or_inf_or_nan_f32(a, next, visiting));
                        if phi_id.is_some() {
                            visiting.pop();
                        }
                        return all;
                    }
                }
                Op::Select(_, x, y) => {
                    return self.pos_normal_or_inf_or_nan_f32(*x, next, visiting)
                        && self.pos_normal_or_inf_or_nan_f32(*y, next, visiting);
                }
                Op::Phi(inc) => {
                    if inc.is_empty() || visiting.contains(&i) {
                        return false;
                    }
                    visiting.push(i);
                    let all = inc
                        .iter()
                        .all(|&(val, _)| self.pos_normal_or_inf_or_nan_f32(val, next, visiting));
                    visiting.pop();
                    return all;
                }
                Op::Bin(Bin::Add, a, b, _) => {
                    if (self.pos_normal_or_inf_or_nan_f32(*a, next, visiting)
                        && self.nonneg_or_nan_f32(*b, next, visiting))
                        || (self.pos_normal_or_inf_or_nan_f32(*b, next, visiting)
                            && self.nonneg_or_nan_f32(*a, next, visiting))
                    {
                        return true;
                    }
                }
                Op::Bin(Bin::Mul, a, b, _) => {
                    if (self.float_k(*a).is_some_and(|k| k >= 1.0)
                        && self.pos_normal_or_inf_or_nan_f32(*b, next, visiting))
                        || (self.float_k(*b).is_some_and(|k| k >= 1.0)
                            && self.pos_normal_or_inf_or_nan_f32(*a, next, visiting))
                    {
                        return true;
                    }
                }
                Op::Call(..) => match self.dx_call(i) {
                    Some(("dx.op.unary.f32", 21, &[x]))
                        if self.nonneg_or_nan_f32(x, next, visiting) =>
                    {
                        return true;
                    }
                    Some(("dx.op.unary.f32", 24, &[x]))
                        if self.pos_normal_or_inf_or_nan_f32(x, next, visiting) =>
                    {
                        return true;
                    }
                    Some(("dx.op.binary.f32", 35 | 36, &[a, b]))
                        if self.pos_normal_or_inf_or_nan_f32(a, next, visiting)
                            && self.pos_normal_or_inf_or_nan_f32(b, next, visiting) =>
                    {
                        return true;
                    }
                    Some(("dx.op.tertiary.f32", 46, &[a, b, c]))
                        if (a == b
                            || (self.nonneg_or_nan_f32(a, next, visiting)
                                && self.nonneg_or_nan_f32(b, next, visiting)))
                            && self.pos_normal_or_inf_or_nan_f32(c, next, visiting) =>
                    {
                        return true;
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        self.f32_lo(v, RANGE_DEPTH, &mut Vec::new())
            .is_some_and(|lo| lo >= f64::from(f32::MIN_POSITIVE))
    }

    fn no_negzero_or_denorm_f32(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> bool {
        if let Some(k) = self.float_k(v) {
            return k.to_bits() == 0 || (k != 0.0 && !k.is_subnormal());
        }
        if let Some((i, next)) = self.f32_inst(v, depth) {
            match &self.insts[i as usize].op {
                Op::Cast(Cast::UiToFp | Cast::SiToFp, _) => return true,
                Op::Cast(Cast::Bitcast, inner) => {
                    if let Some(f) = self.float_source(*inner) {
                        return self.no_negzero_or_denorm_f32(f, next, visiting);
                    }
                    if let Some(ks) = self.fact_choices(*inner) {
                        return ks
                            .iter()
                            .all(|k| k.to_bits() == 0 || (*k != 0.0 && !k.is_subnormal()));
                    }
                    if let Some((phi_id, arms)) = self.fact_f32_arms(*inner, visiting) {
                        if let Some(pid) = phi_id {
                            visiting.push(pid);
                        }
                        let all = arms
                            .into_iter()
                            .all(|a| self.no_negzero_or_denorm_f32(a, next, visiting));
                        if phi_id.is_some() {
                            visiting.pop();
                        }
                        return all;
                    }
                }
                Op::Select(_, x, y) => {
                    return self.no_negzero_or_denorm_f32(*x, next, visiting)
                        && self.no_negzero_or_denorm_f32(*y, next, visiting);
                }
                Op::Phi(inc) => {
                    if inc.is_empty() || visiting.contains(&i) {
                        return false;
                    }
                    visiting.push(i);
                    let all = inc
                        .iter()
                        .all(|&(val, _)| self.no_negzero_or_denorm_f32(val, next, visiting));
                    visiting.pop();
                    return all;
                }
                Op::Call(..) => match self.dx_call(i) {
                    Some(("dx.op.unary.f32", 6, &[x]))
                        if self.no_negzero_or_denorm_f32(x, next, visiting) =>
                    {
                        return true;
                    }
                    Some(("dx.op.legacyF16ToF32", 131, &[h])) if self.max_u32(h, 4) < 0x8000 => {
                        return true;
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        self.nonneg_f32(v, RANGE_DEPTH, &mut Vec::new())
            || self.nonzero_f32(v, 4, &mut Vec::new())
    }

    /// A sound upper bound on `|v|` where `v`, an `f32`, is provably never ±Inf or NaN; at
    /// most [`MAX_ARITH_BOUND`] for arithmetic, so a sum or product of two bounded values
    /// cannot round to infinity. A loop's phi (met again in `visiting`) is not bounded.
    ///
    /// Ported from neon-agi/tequila `3b383a4` (`max_abs_f32`), without its `sampleCmp`
    /// rule (only lane 0 of a `sampleCmp` is the comparison), with `sin`/`cos` held to the
    /// domain where D3D bounds their error, and `fdiv` to divisors at most 2^126 (likewise).
    fn f32_abs(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> Option<f64> {
        if let Some(k) = self.float_k(v) {
            return k.is_finite().then(|| f64::from(k).abs());
        }
        let (idx, next) = self.f32_inst(v, depth)?;
        let bounded = |b: f64| (b.is_finite() && b <= MAX_ARITH_BOUND).then_some(b);
        match &self.insts[idx as usize].op {
            Op::Cast(Cast::UiToFp, x) => match self.types[self.type_of(*x).0 as usize] {
                // Rounding to f32 keeps the order, so the rounded bound bounds the rounded value.
                TypeDef::Int(32) => Some(f64::from(self.max_u32(*x, 4) as f32)),
                TypeDef::Int(b) if b < 32 => Some(f64::from(((1u64 << b) - 1) as f32)),
                TypeDef::Int(b) if b <= 64 => Some(u64::MAX as f64),
                _ => None,
            },
            Op::Cast(Cast::SiToFp, x) => match self.types[self.type_of(*x).0 as usize] {
                TypeDef::Int(b) if b <= 32 => Some(2f64.powi(31)),
                TypeDef::Int(b) if b <= 64 => Some(2f64.powi(63)),
                _ => None,
            },
            Op::Cast(Cast::Bitcast, inner) => match self.float_source(*inner) {
                Some(f) => self.f32_abs(f, next, visiting),
                // Each constant by the constant rule above: finite, and the largest size.
                None => {
                    if let Some(ks) = self.fact_choices(*inner) {
                        ks.iter().try_fold(0.0f64, |m, k| {
                            k.is_finite().then(|| m.max(f64::from(*k).abs()))
                        })
                    } else if let Some((phi_id, arms)) = self.fact_f32_arms(*inner, visiting) {
                        if let Some(pid) = phi_id {
                            visiting.push(pid);
                        }
                        let best = arms.into_iter().try_fold(0.0f64, |m, a| {
                            self.f32_abs(a, next, visiting).map(|ma| m.max(ma))
                        });
                        if phi_id.is_some() {
                            visiting.pop();
                        }
                        best
                    } else {
                        None
                    }
                }
            },
            Op::Select(_, x, y) => {
                let mx = self.f32_abs(*x, next, visiting)?;
                Some(mx.max(self.f32_abs(*y, next, visiting)?))
            }
            Op::Bin(op @ (Bin::Add | Bin::Sub), a, b, _) => {
                if *op == Bin::Sub && self.float_k(*a).is_some_and(|k| k == 0.0) {
                    return self.f32_abs(*b, next, visiting);
                }
                let ma = self.f32_abs(*a, next, visiting)?;
                let mb = self.f32_abs(*b, next, visiting)?;
                bounded((ma + mb) * ROUND_UP)
            }
            Op::Bin(Bin::Mul, a, b, _) => {
                let ma = self.f32_abs(*a, next, visiting)?;
                let mb = self.f32_abs(*b, next, visiting)?;
                bounded(ma * mb * ROUND_UP)
            }
            // `fdiv` (the float form of SDiv's code).
            Op::Bin(Bin::SDiv, num, den, _) => {
                let mn = self.f32_abs(*num, next, visiting)?;
                let (lo, hi) = match self.float_k(*den) {
                    Some(k) => (f64::from(k).abs(), f64::from(k).abs()),
                    None => (
                        self.f32_lo(*den, next, &mut Vec::new())?,
                        self.f32_abs(*den, next, visiting)?,
                    ),
                };
                if lo < NONZERO_LO || hi > DIV_MAX_DIVISOR {
                    return None;
                }
                bounded(mn / lo * ROUND_UP)
            }
            Op::Phi(inc) => {
                if inc.is_empty() || visiting.contains(&idx) {
                    return None;
                }
                visiting.push(idx);
                let mut best = Some(0.0f64);
                for &(val, _) in inc {
                    best = best
                        .zip(self.f32_abs(val, next, visiting))
                        .map(|(b, m)| b.max(m));
                    if best.is_none() {
                        break;
                    }
                }
                visiting.pop();
                best
            }
            Op::Call(..) => {
                let (name, code, args) = self.dx_call(idx)?;
                match (name, code, args) {
                    // saturate: [0, 1], NaN gives 0.
                    ("dx.op.unary.f32", 7, _) => Some(1.0),
                    // fabs.
                    ("dx.op.unary.f32", 6, &[x]) => self.f32_abs(x, next, visiting),
                    // cos, sin.
                    ("dx.op.unary.f32", 12 | 13, &[x]) => {
                        (self.f32_abs(x, next, visiting)? <= TRIG_DOMAIN).then_some(TRIG_BOUND)
                    }
                    // frc: [0, 1) for a finite value.
                    ("dx.op.unary.f32", 22, &[x]) => self.f32_abs(x, next, visiting).map(|_| 1.0),
                    // exp (2^x): finite below 2^117 (and 2^-Inf is 0).
                    ("dx.op.unary.f32", 21, &[x]) => {
                        let hi = self.f32_hi(x, next, &mut Vec::new())?;
                        if hi > 116.0 {
                            return None;
                        }
                        bounded(2f64.powf(hi.max(-150.0)) * ROUND_UP)
                    }
                    // log (log2): finite for 0 < lo <= x <= ma.
                    ("dx.op.unary.f32", 23, &[x]) => {
                        let ma = self.f32_abs(x, next, visiting)?;
                        let lo = self.f32_lo(x, next, &mut Vec::new())?;
                        if lo < NONZERO_LO || ma < lo {
                            return None;
                        }
                        bounded((lo.log2().abs().max(ma.log2().abs()) + LOG_PAD) * ROUND_UP)
                    }
                    // sqrt: finite for 0 <= x <= ma (sqrt(-0) is -0).
                    ("dx.op.unary.f32", 24, &[x]) => {
                        let ma = self.f32_abs(x, next, visiting)?;
                        if self.f32_lo(x, next, &mut Vec::new())? < 0.0 {
                            return None;
                        }
                        bounded(ma.sqrt() * ROUND_UP)
                    }
                    // rsqrt: finite for x >= lo > 0 (rsqrt(+Inf) is +0).
                    ("dx.op.unary.f32", 25, &[x]) => {
                        let lo = self.f32_lo(x, next, &mut Vec::new())?;
                        if lo < NONZERO_LO {
                            return None;
                        }
                        bounded(ROUND_UP / lo.sqrt())
                    }
                    // round_ne, round_ni, round_pi, round_z: at most 1 further from 0.
                    ("dx.op.unary.f32", 26..=29, &[x]) => {
                        self.f32_abs(x, next, visiting).map(|m| m + 1.0)
                    }
                    // max, min: finite where both are, or where one is and the other is
                    // bounded on the side the finite one does not cap (NaN gives the other).
                    ("dx.op.binary.f32", 35 | 36, &[a, b]) => {
                        let fa = self.f32_abs(a, next, visiting);
                        let fb = self.f32_abs(b, next, visiting);
                        match (fa, fb) {
                            (Some(ma), Some(mb)) => Some(ma.max(mb)),
                            (None, Some(m)) => {
                                self.minmax_reach(code, a, next, visiting).map(|u| m.max(u))
                            }
                            (Some(m), None) => {
                                self.minmax_reach(code, b, next, visiting).map(|u| m.max(u))
                            }
                            (None, None) => None,
                        }
                    }
                    // mad: a * b + c.
                    ("dx.op.tertiary.f32", 46, &[a, b, c]) => {
                        let ma = self.f32_abs(a, next, visiting)?;
                        let mb = self.f32_abs(b, next, visiting)?;
                        let mc = self.f32_abs(c, next, visiting)?;
                        bounded((ma * mb + mc) * ROUND_UP)
                    }
                    // dot2, dot3, dot4.
                    ("dx.op.dot2.f32", 54, _)
                    | ("dx.op.dot3.f32", 55, _)
                    | ("dx.op.dot4.f32", 56, _) => {
                        let n = (code - 52) as usize;
                        if args.len() != 2 * n {
                            return None;
                        }
                        let mut sum = 0.0f64;
                        for k in 0..n {
                            let ma = self.f32_abs(args[k], next, visiting)?;
                            let mb = self.f32_abs(args[n + k], next, visiting)?;
                            sum += ma * mb;
                        }
                        bounded(sum * ROUND_UP)
                    }
                    // legacyF16ToF32 on finite non-negative binary16 `[0x0000, 0x7bff]`:
                    // at most `65504.0` (never ±Inf or NaN).
                    ("dx.op.legacyF16ToF32", 131, &[h]) if self.max_u32(h, 4) < 0x7c00 => {
                        Some(65504.0)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// For `max(x, y)` (`code` 35) or `min(x, y)` (36) with `y` finite: how far `x` reaches
    /// on the side `y` does not cap (up for max, down for min), as a magnitude, if finite.
    /// `x` that is itself a `min` (for max) or `max` (for min) of a finite value is capped
    /// by it.
    ///
    /// Ported from neon-agi/tequila `3b383a4` (`fmin_operand_max_abs_f32`,
    /// `fmax_operand_max_abs_f32`).
    fn minmax_reach(&self, code: i64, x: V, depth: u32, visiting: &mut Vec<u32>) -> Option<f64> {
        let other = if code == 35 { 36 } else { 35 };
        if let V::Inst(j) = x
            && let Some(next) = depth.checked_sub(1)
            && let Some(("dx.op.binary.f32", c, &[p, q])) = self.dx_call(j)
            && c == other
            && let Some(m) = self
                .f32_abs(p, next, visiting)
                .or_else(|| self.f32_abs(q, next, visiting))
        {
            return Some(m);
        }
        if code == 35 {
            self.f32_hi(x, depth, &mut Vec::new()).map(f64::abs)
        } else {
            self.f32_lo(x, depth, &mut Vec::new()).map(f64::abs)
        }
    }

    /// A sound lower bound on `v`, an `f32` that is provably never NaN or -Inf (+Inf is
    /// allowed). A positive bound below the least normal is 0: such a value can flush.
    ///
    /// Ported from neon-agi/tequila `3b383a4` (`min_val_f32`), with that flush rule and
    /// without its `sampleCmp` rule.
    fn f32_lo(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> Option<f64> {
        let lo = self.f32_lo_form(v, depth, visiting)?;
        Some(if lo > 0.0 && lo < f64::from(f32::MIN_POSITIVE) {
            0.0
        } else {
            lo
        })
    }

    fn f32_lo_form(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> Option<f64> {
        if let Some(k) = self.float_k(v) {
            return k.is_finite().then(|| f64::from(k));
        }
        let (idx, next) = self.f32_inst(v, depth)?;
        let finite = |v: V| self.f32_abs(v, next, &mut Vec::new()).is_some();
        match &self.insts[idx as usize].op {
            Op::Cast(Cast::UiToFp, _) => Some(0.0),
            Op::Cast(Cast::Bitcast, inner) => match self.float_source(*inner) {
                Some(f) => self.f32_lo(f, next, visiting),
                // Each constant by the constant rule above (finite), the least of them;
                // `f32_lo` applies the flush rule to it as to a lone constant.
                None => {
                    if let Some(ks) = self.fact_choices(*inner) {
                        ks.iter().try_fold(f64::INFINITY, |m, k| {
                            k.is_finite().then(|| m.min(f64::from(*k)))
                        })
                    } else if let Some((phi_id, arms)) = self.fact_f32_arms(*inner, visiting) {
                        if let Some(pid) = phi_id {
                            visiting.push(pid);
                        }
                        let best = arms.into_iter().try_fold(f64::INFINITY, |m, a| {
                            self.f32_lo(a, next, visiting).map(|la| m.min(la))
                        });
                        if phi_id.is_some() {
                            visiting.pop();
                        }
                        best.filter(|b| b.is_finite())
                    } else {
                        None
                    }
                }
            },
            Op::Select(_, x, y) => {
                let lx = self.f32_lo(*x, next, visiting)?;
                Some(lx.min(self.f32_lo(*y, next, visiting)?))
            }
            Op::Phi(inc) => {
                if inc.is_empty() || visiting.contains(&idx) {
                    return None;
                }
                visiting.push(idx);
                let mut best = Some(f64::INFINITY);
                for &(val, _) in inc {
                    best = best
                        .zip(self.f32_lo(val, next, visiting))
                        .map(|(b, l)| b.min(l));
                    if best.is_none() {
                        break;
                    }
                }
                visiting.pop();
                best.filter(|b| b.is_finite())
            }
            Op::Bin(Bin::Add, a, b, _) => {
                let la = self.f32_lo(*a, next, visiting)?;
                let lb = self.f32_lo(*b, next, visiting)?;
                let raw = la + lb;
                let lo = if la >= 0.0 && lb >= 0.0 {
                    // a + b >= a and >= b, rounding keeping the order.
                    (raw * ROUND_DOWN).max(la.max(lb))
                } else if raw >= 0.0 {
                    raw * ROUND_DOWN
                } else {
                    raw * ROUND_UP
                };
                (lo.is_finite() && lo >= -MAX_ARITH_BOUND).then_some(lo)
            }
            Op::Bin(Bin::Sub, a, b, _) => {
                let la = self.f32_lo(*a, next, visiting)?;
                let hb = self.f32_hi(*b, next, &mut Vec::new())?;
                let raw = la - hb;
                let lo = if la >= 0.0 && hb <= 0.0 {
                    (raw * ROUND_DOWN).max(la.max(-hb))
                } else if raw >= 0.0 {
                    raw * ROUND_DOWN
                } else {
                    raw * ROUND_UP
                };
                (lo.is_finite() && lo >= -MAX_ARITH_BOUND).then_some(lo)
            }
            Op::Bin(Bin::Mul, a, b, _) => {
                if a == b && finite(*a) {
                    return Some(0.0);
                }
                if let (Some(la), Some(lb)) = (
                    self.f32_lo(*a, next, visiting),
                    self.f32_lo(*b, next, visiting),
                ) && la >= 0.0
                    && lb >= 0.0
                    && ((la >= NONZERO_LO && lb >= NONZERO_LO) || (finite(*a) && finite(*b)))
                {
                    let prod = la * lb;
                    return Some(if prod < 1e-35 { 0.0 } else { prod * ROUND_DOWN });
                }
                if let (Some(ha), Some(hb)) = (
                    self.f32_hi(*a, next, &mut Vec::new()),
                    self.f32_hi(*b, next, &mut Vec::new()),
                ) && ha <= 0.0
                    && hb <= 0.0
                    && ((ha <= -NONZERO_LO && hb <= -NONZERO_LO) || (finite(*a) && finite(*b)))
                {
                    let prod = ha * hb;
                    return Some(if prod < 1e-35 { 0.0 } else { prod * ROUND_DOWN });
                }
                self.f32_abs(v, depth, &mut Vec::new()).map(|m| -m)
            }
            Op::Call(..) => {
                let (name, code, args) = self.dx_call(idx)?;
                match (name, code, args) {
                    // saturate; frc and fabs of a finite value.
                    ("dx.op.unary.f32", 7, _) => Some(0.0),
                    ("dx.op.unary.f32", 6 | 22, &[x]) => finite(x).then_some(0.0),
                    // cos, sin.
                    ("dx.op.unary.f32", 12 | 13, &[x]) => {
                        (self.f32_abs(x, next, &mut Vec::new())? <= TRIG_DOMAIN)
                            .then_some(-TRIG_BOUND)
                    }
                    // sqrt of x >= 0.
                    ("dx.op.unary.f32", 24, &[x]) => {
                        let lo = self.f32_lo(x, next, visiting)?;
                        if lo >= NONZERO_LO {
                            Some(lo.sqrt() * ROUND_DOWN)
                        } else {
                            (lo >= 0.0).then_some(0.0)
                        }
                    }
                    // rsqrt of x >= lo > 0: at least 1 / sqrt(max), or +0 (of +Inf).
                    ("dx.op.unary.f32", 25, &[x]) => {
                        let lo = self.f32_lo(x, next, visiting)?;
                        if lo < NONZERO_LO {
                            return None;
                        }
                        Some(match self.f32_abs(x, next, &mut Vec::new()) {
                            Some(ma) => {
                                let lb = ROUND_DOWN / ma.max(lo).sqrt();
                                if lb < 1e-35 { 0.0 } else { lb }
                            }
                            None => 0.0,
                        })
                    }
                    // exp (2^x): at least 2^lo. For x >= -125, 2^-125 = 2 * MIN_POSITIVE
                    // stays strictly normal even with D3D's 3-ULP `exp2` slack.
                    ("dx.op.unary.f32", 21, &[x]) => {
                        if let Some(lo) = self.f32_lo(x, next, visiting) {
                            Some(if lo >= -125.0 {
                                2f64.powf(lo.min(100.0)) * ROUND_DOWN
                            } else {
                                0.0
                            })
                        } else {
                            let ma = self.f32_abs(x, next, &mut Vec::new())?;
                            Some(if ma <= 125.0 {
                                2f64.powf(-ma) * ROUND_DOWN
                            } else {
                                0.0
                            })
                        }
                    }
                    // max: at least either bound (NaN gives the other).
                    ("dx.op.binary.f32", 35, &[a, b]) => {
                        match (
                            self.f32_lo(a, next, visiting),
                            self.f32_lo(b, next, visiting),
                        ) {
                            (Some(x), Some(y)) => Some(x.max(y)),
                            (x, y) => x.or(y),
                        }
                    }
                    // min: at least the lower of both bounds.
                    ("dx.op.binary.f32", 36, &[a, b]) => {
                        let la = self.f32_lo(a, next, visiting)?;
                        Some(la.min(self.f32_lo(b, next, visiting)?))
                    }
                    // mad: a * b + c (sound for both fused FMA and unfused mul+add).
                    ("dx.op.tertiary.f32", 46, &[a, b, c]) => {
                        let lc = self.f32_lo(c, next, visiting)?;
                        if a == b && finite(a) {
                            let lo = if lc >= 0.0 { lc } else { lc * ROUND_UP };
                            return (lo.is_finite() && lo >= -MAX_ARITH_BOUND).then_some(lo);
                        }
                        let nonneg_prod = if let (Some(la), Some(lb)) = (
                            self.f32_lo(a, next, visiting),
                            self.f32_lo(b, next, visiting),
                        ) && la >= 0.0
                            && lb >= 0.0
                            && ((la >= NONZERO_LO && lb >= NONZERO_LO) || (finite(a) && finite(b)))
                        {
                            let p = la * lb;
                            Some(if p < 1e-35 { 0.0 } else { p * ROUND_DOWN })
                        } else if let (Some(ha), Some(hb)) = (
                            self.f32_hi(a, next, &mut Vec::new()),
                            self.f32_hi(b, next, &mut Vec::new()),
                        ) && ha <= 0.0
                            && hb <= 0.0
                            && ((ha <= -NONZERO_LO && hb <= -NONZERO_LO)
                                || (finite(a) && finite(b)))
                        {
                            let p = ha * hb;
                            Some(if p < 1e-35 { 0.0 } else { p * ROUND_DOWN })
                        } else {
                            None
                        };
                        if let Some(prod_lo) = nonneg_prod {
                            let raw = prod_lo + lc;
                            let lo = if lc >= 0.0 {
                                (raw * ROUND_DOWN).max(prod_lo.max(lc))
                            } else if raw >= 0.0 {
                                raw * ROUND_DOWN
                            } else {
                                raw * ROUND_UP
                            };
                            return (lo.is_finite() && lo >= -MAX_ARITH_BOUND).then_some(lo);
                        }
                        let ma = self.f32_abs(a, next, &mut Vec::new())?;
                        let mb = self.f32_abs(b, next, &mut Vec::new())?;
                        let prod_abs = ma * mb * ROUND_UP;
                        if !prod_abs.is_finite() || prod_abs > MAX_ARITH_BOUND {
                            return None;
                        }
                        let raw = lc - prod_abs;
                        let lo = if raw >= 0.0 {
                            raw * ROUND_DOWN
                        } else {
                            raw * ROUND_UP
                        };
                        (lo.is_finite() && lo >= -MAX_ARITH_BOUND).then_some(lo)
                    }
                    // Self-dot of a finite vector is >= 0.
                    ("dx.op.dot2.f32", 54, _)
                    | ("dx.op.dot3.f32", 55, _)
                    | ("dx.op.dot4.f32", 56, _) => {
                        let n = (code - 52) as usize;
                        if args.len() == 2 * n
                            && (0..n).all(|k| args[k] == args[n + k] && finite(args[k]))
                        {
                            Some(0.0)
                        } else {
                            self.f32_abs(v, depth, &mut Vec::new()).map(|m| -m)
                        }
                    }
                    // legacyF16ToF32 on `[0x0000, 0x7c00]` is >= +0.0 (never NaN or negative).
                    ("dx.op.legacyF16ToF32", 131, &[h]) if self.max_u32(h, 4) <= 0x7c00 => Some(0.0),
                    _ => self.f32_abs(v, depth, &mut Vec::new()).map(|m| -m),
                }
            }
            _ => self.f32_abs(v, depth, &mut Vec::new()).map(|m| -m),
        }
    }

    /// A sound upper bound on `v`, an `f32` that is provably never NaN or +Inf (-Inf is
    /// allowed). A negative bound above minus the least normal is 0: such a value can flush.
    ///
    /// Ported from neon-agi/tequila `3b383a4` (`max_val_f32`), with that flush rule and
    /// without its `sampleCmp` rule.
    fn f32_hi(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> Option<f64> {
        let hi = self.f32_hi_form(v, depth, visiting)?;
        Some(if hi < 0.0 && hi > -f64::from(f32::MIN_POSITIVE) {
            0.0
        } else {
            hi
        })
    }

    fn f32_hi_form(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> Option<f64> {
        if let Some(k) = self.float_k(v) {
            return k.is_finite().then(|| f64::from(k));
        }
        let (idx, next) = self.f32_inst(v, depth)?;
        let abs = |v: V| self.f32_abs(v, depth, &mut Vec::new());
        match &self.insts[idx as usize].op {
            Op::Cast(Cast::Bitcast, inner) => match self.float_source(*inner) {
                Some(f) => self.f32_hi(f, next, visiting),
                // As in `f32_lo_form`: the greatest of the constants, all finite.
                None => {
                    if let Some(ks) = self.fact_choices(*inner) {
                        ks.iter().try_fold(f64::NEG_INFINITY, |m, k| {
                            k.is_finite().then(|| m.max(f64::from(*k)))
                        })
                    } else if let Some((phi_id, arms)) = self.fact_f32_arms(*inner, visiting) {
                        if let Some(pid) = phi_id {
                            visiting.push(pid);
                        }
                        let best = arms.into_iter().try_fold(f64::NEG_INFINITY, |m, a| {
                            self.f32_hi(a, next, visiting).map(|ha| m.max(ha))
                        });
                        if phi_id.is_some() {
                            visiting.pop();
                        }
                        best.filter(|b| b.is_finite())
                    } else {
                        None
                    }
                }
            },
            Op::Select(_, x, y) => {
                let hx = self.f32_hi(*x, next, visiting)?;
                Some(hx.max(self.f32_hi(*y, next, visiting)?))
            }
            Op::Phi(inc) => {
                if inc.is_empty() || visiting.contains(&idx) {
                    return None;
                }
                visiting.push(idx);
                let mut best = Some(f64::NEG_INFINITY);
                for &(val, _) in inc {
                    best = best
                        .zip(self.f32_hi(val, next, visiting))
                        .map(|(b, h)| b.max(h));
                    if best.is_none() {
                        break;
                    }
                }
                visiting.pop();
                best.filter(|b| b.is_finite())
            }
            Op::Bin(Bin::Add, a, b, _) => {
                let ha = self.f32_hi(*a, next, visiting)?;
                let hb = self.f32_hi(*b, next, visiting)?;
                let raw = ha + hb;
                let hi = if raw >= 0.0 {
                    raw * ROUND_UP
                } else {
                    raw * ROUND_DOWN
                };
                (hi.is_finite() && hi <= MAX_ARITH_BOUND).then_some(hi)
            }
            // Negation (`±0 - x`, exact) or general subtraction `a - b <= hi(a) - lo(b)`.
            Op::Bin(Bin::Sub, a, b, _) => {
                if self.float_k(*a).is_some_and(|k| k == 0.0) {
                    return self.f32_lo(*b, next, &mut Vec::new()).map(|lo| -lo);
                }
                let ha = self.f32_hi(*a, next, visiting)?;
                let lb = self.f32_lo(*b, next, &mut Vec::new())?;
                let raw = ha - lb;
                let hi = if raw >= 0.0 {
                    raw * ROUND_UP
                } else {
                    raw * ROUND_DOWN
                };
                (hi.is_finite() && hi <= MAX_ARITH_BOUND).then_some(hi)
            }
            Op::Bin(Bin::Mul, a, b, _) => {
                let finite = |u: V| self.f32_abs(u, next, &mut Vec::new()).is_some();
                let opp = |pos: V, neg: V| -> Option<f64> {
                    let lp = self.f32_lo(pos, next, &mut Vec::new())?;
                    let hn = self.f32_hi(neg, next, &mut Vec::new())?;
                    if lp < 0.0 || hn > 0.0 {
                        return None;
                    }
                    if !(lp >= NONZERO_LO && hn <= -NONZERO_LO) && !(finite(pos) && finite(neg)) {
                        return None;
                    }
                    let prod = lp * hn;
                    Some(if prod > -1e-35 { 0.0 } else { prod * ROUND_DOWN })
                };
                opp(*a, *b).or_else(|| opp(*b, *a)).or_else(|| abs(v))
            }
            Op::Call(..) => match self.dx_call(idx) {
                // saturate.
                Some(("dx.op.unary.f32", 7, _)) => Some(1.0),
                // min: at most either bound (NaN gives the other).
                Some(("dx.op.binary.f32", 36, &[a, b])) => {
                    match (
                        self.f32_hi(a, next, visiting),
                        self.f32_hi(b, next, visiting),
                    ) {
                        (Some(x), Some(y)) => Some(x.min(y)),
                        (x, y) => x.or(y),
                    }
                }
                // max: at most the higher of both bounds.
                Some(("dx.op.binary.f32", 35, &[a, b])) => {
                    let ha = self.f32_hi(a, next, visiting)?;
                    Some(ha.max(self.f32_hi(b, next, visiting)?))
                }
                // mad: a * b + c.
                Some(("dx.op.tertiary.f32", 46, &[a, b, c])) => {
                    let finite = |u: V| self.f32_abs(u, next, &mut Vec::new()).is_some();
                    if let Some(hc) = self.f32_hi(c, next, visiting) {
                        let opp = |pos: V, neg: V| -> Option<f64> {
                            let lp = self.f32_lo(pos, next, &mut Vec::new())?;
                            let hn = self.f32_hi(neg, next, &mut Vec::new())?;
                            if lp < 0.0 || hn > 0.0 {
                                return None;
                            }
                            if !(lp >= NONZERO_LO && hn <= -NONZERO_LO)
                                && !(finite(pos) && finite(neg))
                            {
                                return None;
                            }
                            let prod = lp * hn;
                            Some(if prod > -1e-35 { 0.0 } else { prod * ROUND_DOWN })
                        };
                        if let Some(prod_hi) = opp(a, b).or_else(|| opp(b, a)) {
                            let raw = prod_hi + hc;
                            let hi = if hc <= 0.0 {
                                (raw * ROUND_DOWN).min(prod_hi.min(hc))
                            } else if raw >= 0.0 {
                                raw * ROUND_UP
                            } else {
                                raw * ROUND_DOWN
                            };
                            if hi.is_finite() && hi <= MAX_ARITH_BOUND {
                                return Some(hi);
                            }
                        }
                        if let (Some(ma), Some(mb)) = (
                            self.f32_abs(a, next, &mut Vec::new()),
                            self.f32_abs(b, next, &mut Vec::new()),
                        ) {
                            let prod_abs = ma * mb * ROUND_UP;
                            if prod_abs.is_finite() && prod_abs <= MAX_ARITH_BOUND {
                                let raw = hc + prod_abs;
                                let hi = if raw >= 0.0 {
                                    raw * ROUND_UP
                                } else {
                                    raw * ROUND_DOWN
                                };
                                if hi.is_finite() && hi <= MAX_ARITH_BOUND {
                                    return Some(hi);
                                }
                            }
                        }
                    }
                    abs(v)
                }
                _ => abs(v),
            },
            _ => abs(v),
        }
    }

    #[cfg(all(test, windows))]
    pub(super) fn typed_buffer_accesses(&self) -> impl Iterator<Item = (&str, [i64; 2], Option<i64>)> {
        self.insts.iter().filter_map(move |inst| {
            let Op::Call(func, args) = &inst.op else { return None };
            let name = self.funcs[*func as usize].name.as_str();
            let store = name.starts_with("dx.op.bufferStore.");
            if !store && !name.starts_with("dx.op.bufferLoad.") {
                return None;
            }
            let V::Inst(handle) = *args.get(1)? else { return None };
            let Op::Call(annotate, props) = &self.insts[handle as usize].op else { return None };
            if self.funcs[*annotate as usize].name != "dx.op.annotateHandle" {
                return None;
            }
            let V::Const(props) = *props.get(2)? else { return None };
            let Const::Aggregate(values) = &self.consts[props as usize].1 else { return None };
            let [kind, format] = values.as_slice() else { return None };
            let props = [self.int_value(V::Const(*kind))?, self.int_value(V::Const(*format))?];
            let mask = if store { self.int_value(*args.last()?) } else { None };
            Some((name, props, mask))
        })
    }

    /// Each `cbufferLoadLegacy` on `handle`, before any clean-up: its constant row, and the
    /// value added to that row if the row is `row + value` (`None` for a constant row).
    #[cfg(test)]
    pub(super) fn cbuffer_rows(&self, handle: V) -> Vec<(i64, Option<V>)> {
        self.insts
            .iter()
            .filter_map(|inst| {
                let Op::Call(func, args) = &inst.op else {
                    return None;
                };
                if !self.funcs[*func as usize].name.starts_with("dx.op.cbufferLoadLegacy.")
                    || args.get(1) != Some(&handle)
                {
                    return None;
                }
                let row = *args.get(2)?;
                if let Some(r) = self.int_value(row) {
                    return Some((r, None));
                }
                let V::Inst(i) = row else { return None };
                let Op::Bin(Bin::Add, a, b, _) = self.insts[i as usize].op else {
                    return None;
                };
                Some((self.int_value(a)?, Some(b)))
            })
            .collect()
    }

    /// Gives constant `old` the content of `new` (both stay valid).
    pub fn replace_const(&mut self, old: V, new: V) {
        if let (V::Const(o), V::Const(n)) = (old, new) {
            self.consts[o as usize] = self.consts[n as usize].clone();
        }
    }

    /// Looks up an already-declared `dx.op.<name>` function without allocating
    /// a `String` or parameter `Vec<Ty>` on hit, verifying its stored signature
    /// matches `(ret, [opcode_ty, args...])` so no type-table side effect is
    /// ever bypassed on a mismatch.
    pub(crate) fn existing_dx_op(
        &self,
        name: &str,
        ret: Ty,
        opcode_ty: Ty,
        args: &[V],
    ) -> Option<V> {
        let mut buf = [0u8; 64];
        let id = if 6 + name.len() <= buf.len() {
            buf[..6].copy_from_slice(b"dx.op.");
            buf[6..6 + name.len()].copy_from_slice(name.as_bytes());
            let key = std::str::from_utf8(&buf[..6 + name.len()]).ok()?;
            *self.func_ids.get(key)?
        } else {
            let full = format!("dx.op.{name}");
            *self.func_ids.get(&full)?
        };
        let fty = self.funcs[id as usize].ty;
        let TypeDef::Func(f_ret, ref f_params) = self.types[fty.0 as usize] else {
            return None;
        };
        if f_ret != ret || f_params.len() != 1 + args.len() || f_params[0] != opcode_ty {
            return None;
        }
        for (&p, &a) in f_params[1..].iter().zip(args) {
            if p != self.type_of(a) {
                return None;
            }
        }
        Some(V::Func(id))
    }

    /// A function declaration (or `main` with `body`), found by name.
    pub fn function(&mut self, name: &str, ty: Ty, attr: Option<Attr>, body: bool) -> V {
        if let Some(&i) = self.func_ids.get(name) {
            return V::Func(i);
        }
        let i = self.funcs.len() as u32;
        self.funcs.push(Func {
            name: name.into(),
            ty,
            attr,
            body,
        });
        self.func_ids.insert(name.into(), i);
        V::Func(i)
    }

    /// An external global of type `ty` in address space `space` (DXIL
    /// declares thread-group shared memory this way).
    pub fn global(&mut self, name: &str, ty: Ty, space: u32) -> V {
        let ptr = self.ptr_in(ty, space);
        self.globals.push(Global {
            name: name.into(),
            ty,
            ptr,
            space,
            init: None,
            mutable: false,
        });
        V::Global(self.globals.len() as u32 - 1)
    }

    /// An internal constant global initialised with the constant `init`.
    pub fn constant_global(&mut self, name: &str, init: V) -> V {
        let V::Const(i) = init else {
            panic!("a global initialised with a non-constant")
        };
        let ty = self.consts[i as usize].0;
        let g = self.global(name, ty, 0);
        if let V::Global(n) = g {
            self.globals[n as usize].init = Some(i);
        }
        g
    }

    /// An internal variable initialised with the constant `init`, each thread's own (HLSL's
    /// `static`): the program loads and stores it; the driver keeps it in a register.
    pub fn private_global(&mut self, name: &str, init: V) -> V {
        let g = self.constant_global(name, init);
        if let V::Global(n) = g {
            self.globals[n as usize].mutable = true;
        }
        g
    }

    pub fn new_block(&mut self) -> usize {
        self.blocks.push(Block::default());
        self.blocks.len() - 1
    }

    pub fn type_of(&self, v: V) -> Ty {
        match v {
            V::Global(i) => self.globals[i as usize].ptr,
            V::Const(i) => self.consts[i as usize].0,
            V::Inst(i) => self.insts[i as usize].ty,
            V::Func(i) => {
                let t = self.funcs[i as usize].ty;
                *self
                    .type_ids
                    .get(&TypeDef::Ptr(t, 0))
                    .map(|t| Ty(*t))
                    .as_ref()
                    .expect("function pointer type")
            }
        }
    }

    fn push(&mut self, block: usize, ty: Ty, op: Op) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst { ty, op });
        // Terminators are kept apart, so a block can still grow at its end.
        self.blocks[block].body.push(i);
        V::Inst(i)
    }

    pub fn bin(&mut self, block: usize, op: Bin, a: V, b: V) -> V {
        let ty = self.type_of(a);
        self.push(block, ty, Op::Bin(op, a, b, 0))
    }
    pub fn bin_fmf(&mut self, block: usize, op: Bin, a: V, b: V, fmf: u8) -> V {
        let ty = self.type_of(a);
        self.push(block, ty, Op::Bin(op, a, b, fmf))
    }
    pub fn cast(&mut self, block: usize, op: Cast, v: V, to: Ty) -> V {
        self.push(block, to, Op::Cast(op, v))
    }
    pub fn cmp(&mut self, block: usize, pred: u8, a: V, b: V) -> V {
        let t = self.int(1);
        self.push(block, t, Op::Cmp(pred, a, b))
    }
    pub fn select(&mut self, block: usize, c: V, t: V, f: V) -> V {
        let ty = self.type_of(t);
        self.push(block, ty, Op::Select(c, t, f))
    }
    pub fn extract(&mut self, block: usize, agg: V, index: u32) -> V {
        let ty = match &self.types[self.type_of(agg).0 as usize] {
            TypeDef::Struct(_, f) => f[index as usize],
            TypeDef::Array(_, t) => *t,
            t => panic!("extractvalue from {t:?}"),
        };
        self.push(block, ty, Op::Extract(agg, index))
    }
    pub fn call(&mut self, block: usize, f: V, args: Vec<V>) -> V {
        let V::Func(i) = f else {
            panic!("call of a non-function")
        };
        let TypeDef::Func(ret, _) = self.types[self.funcs[i as usize].ty.0 as usize] else {
            unreachable!()
        };
        self.push(block, ret, Op::Call(i, args))
    }
    /// A phi at the top of `block`; incoming values come with [`Module::set_phi`].
    pub fn phi(&mut self, block: usize, ty: Ty) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst {
            ty,
            op: Op::Phi(Vec::new()),
        });
        self.blocks[block].phis.push(i);
        V::Inst(i)
    }
    /// The address of element `index` of the array `ptr` points to.
    pub fn element(&mut self, block: usize, ptr: V, index: V) -> V {
        let TypeDef::Ptr(arr, space) = self.types[self.type_of(ptr).0 as usize] else {
            panic!("element of a non-pointer")
        };
        let TypeDef::Array(_, elem) = self.types[arr.0 as usize] else {
            panic!("element of a non-array")
        };
        let ty = self.ptr_in(elem, space);
        let zero = self.i32(0);
        self.push(block, ty, Op::Gep(arr, ptr, vec![zero, index]))
    }
    pub fn load(&mut self, block: usize, ptr: V) -> V {
        let TypeDef::Ptr(ty, _) = self.types[self.type_of(ptr).0 as usize] else {
            panic!("load from a non-pointer")
        };
        self.push(block, ty, Op::Load(ptr))
    }
    pub fn store(&mut self, block: usize, ptr: V, value: V) {
        let void = self.void();
        self.push(block, void, Op::Store(ptr, value));
    }
    pub fn atomic(&mut self, block: usize, op: Rmw, ptr: V, value: V) -> V {
        let ty = self.type_of(value);
        self.push(block, ty, Op::AtomicRmw(op, ptr, value))
    }
    /// The old value of a compare-exchange.
    pub fn cmpxchg(&mut self, block: usize, ptr: V, expected: V, new: V) -> V {
        let (i32t, i1) = (self.type_of(new), self.int(1));
        let pair = self.ty(TypeDef::Struct(None, vec![i32t, i1]));
        let r = self.push(block, pair, Op::CmpXchg(ptr, expected, new));
        self.extract(block, r, 0)
    }

    pub fn set_phi(&mut self, phi: V, incoming: Vec<(V, usize)>) {
        let V::Inst(i) = phi else { panic!() };
        self.insts[i as usize].op = Op::Phi(incoming);
    }
    pub fn terminate(&mut self, block: usize, t: Term) {
        self.blocks[block].term = Some(t);
    }

    /// How `block` ends, once it does.
    pub fn term(&self, block: usize) -> Option<Term> {
        self.blocks[block].term
    }

    /// Number of basic blocks currently in the module.
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// Number of instructions emitted into the module so far.
    pub fn inst_count(&self) -> usize {
        self.insts.len()
    }

    pub fn md_str(&mut self, s: &str) -> Md {
        self.mds.push(MdDef::Str(s.into()));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_value(&mut self, v: V) -> Md {
        let ty = self.type_of(v);
        self.mds.push(MdDef::Value(ty, v));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_node(&mut self, ops: Vec<Option<Md>>) -> Md {
        self.mds.push(MdDef::Node(ops));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn named_md(&mut self, name: &str, nodes: Vec<Md>) {
        self.named.push((name.into(), nodes));
    }

    /// The module as bitcode.
    /// Which instructions are written: every body instruction, the branch
    /// conditions, and whatever they read, transitively (a phi nothing reads
    /// is dropped). A worklist visits each instruction once, so a long chain
    /// of merges costs one pass, not one pass per merge.
    fn live(&self) -> Vec<bool> {
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for b in &self.blocks {
            for &i in &b.body {
                mark(&mut live, &mut work, V::Inst(i));
            }
            if let Some(Term::CondBr(c, ..)) = b.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        live
    }

    /// The blocks block `b` branches to.
    fn successors(&self, b: usize) -> Succs {
        successors(self.blocks[b].term)
    }

    /// `REVIVE_JOIN_EDGES` (on by default on Windows, `super::join_edges`): a block with no phi
    /// and no instruction that only jumps on (the lowering gives every forward edge into a
    /// join a block of its own, for what it computes on that edge, and most stay empty) is
    /// left out: the block before it goes straight on and the target's phis name that block.
    /// A loop whose exits all lead to one join then has one exit block, as DXC's code has, not
    /// one empty block per exit, which the AMD compiler joined behind per-lane flags. Not
    /// where the block before already reaches the target (its two sides would be one block
    /// with two values), nor for the entry. Exact: no instruction moves. A block left out
    /// keeps no way in, so [`Self::write`] (blocks reached from the entry) leaves it out.
    /// Ported from cool_fox 1e316adbe.
    pub fn skip_empty_edges(&mut self) {
        let n = self.blocks.len();
        let reached = {
            let mut seen = vec![false; n];
            let mut stack = Vec::new();
            if n > 0 {
                seen[0] = true;
                stack.push(0usize);
            }
            while let Some(b) = stack.pop() {
                for &s in self.successors(b).iter() {
                    if !seen[s] {
                        seen[s] = true;
                        stack.push(s);
                    }
                }
            }
            seen
        };
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        for b in (0..n).filter(|&b| reached[b]) {
            for &s in self.successors(b).iter() {
                preds[s].push(b);
            }
        }
        for t in 1..n {
            if !reached[t] || !self.blocks[t].phis.is_empty() || !self.blocks[t].body.is_empty() {
                continue;
            }
            let Some(Term::Br(target)) = self.blocks[t].term else {
                continue;
            };
            let [p] = preds[t][..] else { continue };
            if target == t || p == t || self.successors(p).contains(&target) {
                continue;
            }
            let to = |x: usize| if x == t { target } else { x };
            self.blocks[p].term = match self.blocks[p].term {
                Some(Term::Br(x)) => Some(Term::Br(to(x))),
                Some(Term::CondBr(c, x, y)) => Some(Term::CondBr(c, to(x), to(y))),
                other => other,
            };
            for &id in &self.blocks[target].phis {
                if let Op::Phi(incoming) = &mut self.insts[id as usize].op {
                    for (_, from) in incoming.iter_mut() {
                        if *from == t {
                            *from = p;
                        }
                    }
                }
            }
            // (no way in: not written)
            preds[t].clear();
            if let Some(k) = preds[target].iter().position(|&q| q == t) {
                preds[target][k] = p;
            }
            self.blocks[t].term = Some(Term::Ret);
        }
    }

    /// Gives every loop one latch ([`Self::split_shared_latches`], and
    /// [`Self::unify_latches`] when `unify` is set) and changes nothing else:
    /// no value is rerouted or left undefined. dxil-spirv's structurizer
    /// (vkd3d-proton v3.1-83 and later) converts programs with several returns
    /// and loops of several exits as they are, but never finishes on a header
    /// with two back edges. When `unify` is false (native Windows AMD D3D12,
    /// `Edynu/larp-amd-rdna` `171fe5e0`), AMD's compiler handles multiple
    /// latches directly without the extra empty latch block that costs VGPRs.
    pub fn single_latches(&mut self, unify: bool) {
        let analysis = self.analyze();
        let split = self.split_shared_latches(&analysis.0, &analysis.2);
        if unify {
            if split {
                let analysis = self.analyze();
                self.unify_latches(&analysis.0, &analysis.1, &analysis.2);
            } else {
                self.unify_latches(&analysis.0, &analysis.1, &analysis.2);
            }
        }
    }

    /// A pixel program in which nothing makes the lanes run in whole quads
    /// (no sample with implicit derivatives, no derivative or level of
    /// detail, no quad operation) runs no helper lane on AMD's D3D12
    /// compiler: without whole-quad mode EXEC is the covered lanes, so
    /// `isHelperLane` is false in every lane that runs. Each such call
    /// becomes `false` (`and false, false`, which FOLD folds and DEAD cleans
    /// up): helper-lane waterfall reads go, and vector loads behind them
    /// become scalar again. Returns how many calls were folded.
    ///
    /// Only for AMD under Windows' own D3D12 (`lower::host_native_amd`):
    /// ported from `Edynu/larp-amd-rdna` (`171fe5e0`).
    pub fn helpers_never_run(&mut self) -> usize {
        // Sample, SampleBias, SampleCmp, CalculateLOD, derivatives, quad ops,
        // WriteSamplerFeedback(Bias), QuadVote, SampleCmpBias.
        const QUADS: [i64; 14] = [60, 61, 64, 81, 83, 84, 85, 86, 122, 123, 174, 175, 222, 255];
        const IS_HELPER_LANE: i64 = 221;
        let mut calls = Vec::new();
        for (i, inst) in self.insts.iter().enumerate() {
            let Op::Call(f, args) = &inst.op else { continue };
            if !self.funcs[*f as usize].name.starts_with("dx.op.") {
                continue;
            }
            match args.first().and_then(|&a| self.int_value(a)) {
                Some(IS_HELPER_LANE) => calls.push(i),
                Some(k) if QUADS.contains(&k) => return 0,
                _ => {}
            }
        }
        let no = self.bool(false);
        for &i in &calls {
            self.insts[i].op = Op::Bin(Bin::And, no, no, 0);
        }
        calls.len()
    }

    /// `REVIVE_LIMIT_EXIT` (`lower::limit_exit`): a loop whose one back edge
    /// leaves for `abort` at the iteration limit (`br (count + 1 < limit),
    /// header, abort`, `count` a join of the header) tests the count at its
    /// first exit every pass goes through (a branch in the loop, above the
    /// latch, with one way out of the loop): that branch also leaves once the
    /// count is `limit - 1`, and the latch jumps back. An exit out of the
    /// program is taken for it only where the loop has no other. A loop with
    /// no such exit keeps the abort.
    ///
    /// Inside another loop, a lane that reached a limit also sets a per-lane
    /// `stopped` flag (an i1 phi through the outermost enclosing loop, false on
    /// entry): every enclosing exit (and every back edge of any other kind of
    /// enclosing loop) leaves once it is set so inner limits never multiply
    /// across outer loops.
    ///
    /// Ported from `Edynu/larp-amd-rdna` (`5ab0e8cb`, `3651f5de`, `fc2c608e`).
    /// Returns how many loops were changed.
    pub fn limit_exits(&mut self, abort: usize) -> usize {
        let (rpo, preds, idom) = self.analyze();
        let n = self.blocks.len();
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        let ends = |b: usize| {
            let k = &self.blocks[b];
            k.phis.is_empty() && k.body.is_empty() && matches!(k.term, Some(Term::Ret))
        };
        // (latch, header, branch, count, limit, whether the branch leaves when its condition holds)
        let mut plan = Vec::new();
        for &t in &rpo {
            let Some(Term::CondBr(ok, h, a)) = self.blocks[t].term else { continue };
            if a != abort || h == abort {
                continue;
            }
            let Some((count, limit)) = self.counted(ok, h) else { continue };
            let mut back: Vec<usize> = preds[h].iter().copied().filter(|&u| dominates(h, u)).collect();
            back.sort_unstable();
            back.dedup();
            if back != [t] {
                continue;
            }
            let mut body = vec![false; n];
            body[h] = true;
            let mut stack = vec![t];
            while let Some(x) = stack.pop() {
                if !body[x] {
                    body[x] = true;
                    stack.extend(preds[x].iter().copied());
                }
            }
            let out = |u: usize| match self.blocks[u].term {
                Some(Term::CondBr(_, x, y)) if x != y && x != abort && y != abort && body[x] != body[y] => {
                    Some(if body[x] { y } else { x })
                }
                _ => None,
            };
            let first = |to_end: bool| {
                rpo.iter().copied().find(|&u| {
                    body[u] && u != t && dominates(h, u) && dominates(u, t) && out(u).is_some_and(|o| ends(o) == to_end)
                })
            };
            if let Some(u) = first(false).or_else(|| first(true)) {
                let Some(Term::CondBr(_, x, _)) = self.blocks[u].term else { continue };
                plan.push((t, h, u, count, limit, !body[x]));
            }
        }
        // The natural loops (header, body), and per planned loop the outermost
        // loop around its header (its own if none).
        let mut loops: Vec<(usize, Vec<bool>)> = Vec::new();
        for &h in &rpo {
            let back: Vec<usize> = preds[h].iter().copied().filter(|&q| dominates(h, q)).collect();
            if back.is_empty() {
                continue;
            }
            let mut body = vec![false; n];
            body[h] = true;
            let mut stack = back;
            while let Some(x) = stack.pop() {
                if !body[x] {
                    body[x] = true;
                    stack.extend(preds[x].iter().copied());
                }
            }
            loops.push((h, body));
        }
        let outermost = |h: usize| {
            loops
                .iter()
                .enumerate()
                .filter(|(_, (_, body))| body[h])
                .max_by_key(|(_, (_, body))| body.iter().filter(|&&b| b).count())
                .map(|(k, _)| k)
        };
        // Loops with a planned loop inside another: propagate the stopped flag through them.
        let mut flagged: Vec<(usize, Vec<usize>)> = Vec::new();
        let mut plain = Vec::new();
        for (e, &(_, h, ..)) in plan.iter().enumerate() {
            match outermost(h) {
                Some(k) => match flagged.iter_mut().find(|(l, _)| *l == k) {
                    Some((_, members)) => members.push(e),
                    None => flagged.push((k, vec![e])),
                },
                None => plain.push(e),
            }
        }
        let mut kept = vec![true; plan.len()];
        flagged.retain(|(k, members)| {
            let (hn, body) = &loops[*k];
            if members.iter().all(|&e| plan[e].1 == *hn) {
                plain.extend(members);
                return false;
            }
            // One entry (the header): otherwise no flag and leave untouched.
            let reducible = (0..n).filter(|&b| body[b] && b != *hn).all(|b| preds[b].iter().all(|&q| body[q]));
            if !reducible {
                for &e in members {
                    kept[e] = false;
                }
            }
            reducible
        });
        for &e in &plain {
            let (_, _, u, count, limit, taken_leaves) = plan[e];
            let Some(Term::CondBr(c, x, y)) = self.blocks[u].term else { continue };
            let last = self.i32(limit - 1);
            // (No `xor`: a loop exit testing one hung the AMD driver.)
            let c = if taken_leaves {
                let over = self.cmp(u, pred::IUGE, count, last);
                self.bin(u, Bin::Or, c, over)
            } else {
                let under = self.cmp(u, pred::IULT, count, last);
                self.bin(u, Bin::And, c, under)
            };
            self.blocks[u].term = Some(Term::CondBr(c, x, y));
        }
        if !flagged.is_empty() {
            let mut frontier = vec![Vec::new(); n];
            for &b in &rpo {
                let mut from = preds[b].clone();
                from.sort_unstable();
                from.dedup();
                if from.len() < 2 {
                    continue;
                }
                for &q in &from {
                    let mut r = q;
                    while r != idom[b] {
                        if !frontier[r].contains(&b) {
                            frontier[r].push(b);
                        }
                        if r == idom[r] {
                            break;
                        }
                        r = idom[r];
                    }
                }
            }
            let mut children = vec![Vec::new(); n];
            for &b in &rpo[1..] {
                children[idom[b]].push(b);
            }
            let i1 = self.int(1);
            let no = self.bool(false);
            for (k, members) in &flagged {
                let (hn, body) = (loops[*k].0, &loops[*k].1);
                let mut sets: Vec<Vec<usize>> = vec![Vec::new(); n];
                for &e in members {
                    sets[plan[e].2].push(e);
                }
                let body_of = |e: usize| loops.iter().find(|(h, _)| *h == plan[e].1).map(|(_, b)| b);
                let inside = |e: usize, f: usize| e != f && body_of(f).is_some_and(|b| b[plan[e].1]);
                let size = |b: &Vec<bool>| b.iter().filter(|&&x| x).count();
                let tests: Vec<bool> = (0..plan.len())
                    .map(|e| {
                        let around = members.iter().any(|&f| inside(f, e));
                        let parent = loops
                            .iter()
                            .filter(|(h, b)| *h != plan[e].1 && b[plan[e].1])
                            .min_by_key(|(_, b)| size(b))
                            .map(|(h, _)| *h);
                        let within = parent.is_some_and(|p| members.iter().any(|&f| plan[f].1 == p));
                        around || !within
                    })
                    .collect();
                let mut join = vec![false; n];
                join[hn] = true;
                let mut work: Vec<usize> = (0..n).filter(|&b| !sets[b].is_empty()).collect();
                work.push(hn);
                while let Some(x) = work.pop() {
                    for &y in &frontier[x] {
                        if body[y] && !join[y] {
                            join[y] = true;
                            work.push(y);
                        }
                    }
                }
                let mut phis: Vec<Option<(V, Vec<(V, usize)>)>> = vec![None; n];
                for b in (0..n).filter(|&b| join[b]) {
                    phis[b] = Some((self.phi(b, i1), Vec::new()));
                }
                for &q in preds[hn].iter().filter(|&&q| !body[q]) {
                    if let Some((_, inc)) = &mut phis[hn] {
                        inc.push((no, q));
                    }
                }
                // Back edges of other loops in the nest (not planned: own back-edge test or kept abort):
                // once the stopped flag is set they also stop looping.
                let mut other: Vec<Option<usize>> = vec![None; n];
                for (h2, _) in loops
                    .iter()
                    .filter(|(h2, _)| body[*h2] && !members.iter().any(|&e| plan[e].1 == *h2))
                {
                    for &q in preds[*h2].iter().filter(|&&q| body[q] && dominates(*h2, q)) {
                        other[q] = match other[q] {
                            None => Some(*h2),
                            Some(h) if h == *h2 => Some(h),
                            Some(_) => Some(usize::MAX),
                        };
                    }
                }
                let mut walk = vec![(hn, no)];
                while let Some((b, before)) = walk.pop() {
                    let mut flag = phis[b].as_ref().map_or(before, |(p, _)| *p);
                    for &e in &sets[b] {
                        let (_, _, u, count, limit, taken_leaves) = plan[e];
                        let Some(Term::CondBr(c, x, y)) = self.blocks[u].term else { continue };
                        let last = self.i32(limit - 1);
                        let over = self.cmp(u, pred::IUGE, count, last);
                        let stopped = self.bin(u, Bin::Or, flag, over);
                        // (No `xor`: a loop exit testing one hung the AMD driver.)
                        let c = match (taken_leaves, tests[e]) {
                            (true, true) => self.bin(u, Bin::Or, c, stopped),
                            (true, false) => self.bin(u, Bin::Or, c, over),
                            (false, test) => {
                                let under = self.cmp(u, pred::IULT, count, last);
                                let stay = if test { self.select(u, flag, no, under) } else { under };
                                self.bin(u, Bin::And, c, stay)
                            }
                        };
                        self.blocks[u].term = Some(Term::CondBr(c, x, y));
                        flag = stopped;
                    }
                    if let Some(h2) = other[b].filter(|&h2| h2 != usize::MAX)
                        && let Some(Term::CondBr(c, x, y)) = self.blocks[b].term
                    {
                        let c = if x == h2 && y != h2 {
                            Some(self.select(b, flag, no, c))
                        } else if y == h2 && x != h2 {
                            Some(self.bin(b, Bin::Or, c, flag))
                        } else {
                            None
                        };
                        if let Some(c) = c {
                            self.blocks[b].term = Some(Term::CondBr(c, x, y));
                        }
                    }
                    for &s in successors(self.blocks[b].term).iter() {
                        if body[s]
                            && let Some((_, inc)) = &mut phis[s]
                        {
                            inc.push((flag, b));
                        }
                    }
                    walk.extend(children[b].iter().filter(|&&c| body[c]).map(|&c| (c, flag)));
                }
                for (p, inc) in phis.into_iter().flatten() {
                    self.set_phi(p, inc);
                }
            }
        }
        let mut changed = 0;
        for (e, &(t, h, ..)) in plan.iter().enumerate() {
            if kept[e] {
                self.blocks[t].term = Some(Term::Br(h));
                changed += 1;
            }
        }
        changed
    }

    /// For a latch's condition `ok`: `(count, limit)` if it is
    /// `count + 1 < limit`, `count` a join of `header` and `limit` a
    /// constant of at least 1.
    fn counted(&self, ok: V, header: usize) -> Option<(V, u32)> {
        let V::Inst(i) = ok else { return None };
        let Op::Cmp(pred::IULT, next, limit) = self.insts[i as usize].op else { return None };
        let limit = u32::try_from(self.int_value(limit)?).ok().filter(|&l| l >= 1)?;
        let V::Inst(j) = next else { return None };
        let Op::Bin(Bin::Add, count, one, _) = self.insts[j as usize].op else { return None };
        let V::Inst(k) = count else { return None };
        (self.int_value(one) == Some(1) && self.blocks[header].phis.contains(&k)).then_some((count, limit))
    }

    /// Moves active pixel-shader discard calls from eligible return blocks
    /// into one exit block. This keeps killed lanes participating in
    /// derivative/quad work until the shader has finished, avoiding an AMD
    /// RDNA 2 driver miscompile triggered by early discard-and-return exits.
    ///
    /// Blocks with observable side effects after a discard are left unchanged.
    /// Returns the number of discard calls moved.
    pub fn unify_pixel_discards(&mut self) -> usize {
        let Some(&discard_fn) = self.func_ids.get("dx.op.discard") else {
            return 0;
        };
        let (rpo, _, _) = self.analyze();
        let returns: Vec<usize> = rpo
            .into_iter()
            .filter(|&block| matches!(self.blocks[block].term, Some(Term::Ret)))
            .collect();
        if returns.len() < 2 {
            return 0;
        }

        struct Deferred {
            block: usize,
            always_true: bool,
            conditions: Vec<V>,
            discards: usize,
        }

        let mut plan = Vec::with_capacity(returns.len());
        let mut moved = 0usize;
        let mut active_moved = 0usize;

        for block in returns {
            let mut saw_active_discard = false;
            let mut blocked = false;
            let mut always_true = false;
            let mut conditions = Vec::new();
            let mut discards = 0usize;
            let mut active_discards = 0usize;

            for &id in &self.blocks[block].body {
                match &self.insts[id as usize].op {
                    Op::Call(function, args) if *function == discard_fn && args.len() >= 2 => {
                        discards += 1;
                        match self.int_value(args[1]) {
                            Some(0) => {}
                            Some(_) => {
                                saw_active_discard = true;
                                active_discards += 1;
                                always_true = true;
                            }
                            None => {
                                saw_active_discard = true;
                                active_discards += 1;
                                if !always_true && !conditions.contains(&args[1]) {
                                    conditions.push(args[1]);
                                }
                            }
                        }
                    }
                    op if saw_active_discard => {
                        let has_effect = match op {
                            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                            Op::Call(function, _) => {
                                let function = &self.funcs[*function as usize];
                                let name = function
                                    .name
                                    .strip_prefix("dx.op.")
                                    .unwrap_or(&function.name);
                                let lane_sensitive = name.starts_with("wave")
                                    || name.starts_with("quad")
                                    || name.starts_with("isHelperLane");
                                // Pixel outputs are suppressed by the unified discard at exit.
                                // Wave/quad operations remain blocked even when marked ReadNone:
                                // their result depends on which lanes are live.
                                !name.starts_with("storeOutput")
                                    && (lane_sensitive
                                        || matches!(
                                            opt::effect(function),
                                            opt::Effect::Lanes | opt::Effect::Writes
                                        ))
                            }
                            _ => false,
                        };
                        if has_effect {
                            blocked = true;
                            break;
                        }
                    }
                    _ => {}
                }
            }

            if blocked {
                continue;
            }
            moved += discards;
            active_moved += active_discards;
            plan.push(Deferred {
                block,
                always_true,
                conditions,
                discards,
            });
        }

        if active_moved == 0 || plan.len() < 2 {
            return 0;
        }

        let exit = self.new_block();
        let i1 = self.int(1);
        let killed = self.phi(exit, i1);
        let mut incoming = Vec::with_capacity(plan.len());

        for deferred in plan {
            if deferred.discards > 0 {
                self.blocks[deferred.block].body.retain(|&id| {
                    !matches!(
                        &self.insts[id as usize].op,
                        Op::Call(function, _) if *function == discard_fn
                    )
                });
            }

            let condition = if deferred.always_true {
                self.bool(true)
            } else if deferred.conditions.is_empty() {
                self.bool(false)
            } else {
                let mut combined = deferred.conditions[0];
                for &condition in &deferred.conditions[1..] {
                    combined = self.bin(deferred.block, Bin::Or, combined, condition);
                }
                combined
            };
            incoming.push((condition, deferred.block));
            self.terminate(deferred.block, Term::Br(exit));
        }

        self.set_phi(killed, incoming);
        let opcode = self.i32(82);
        self.call(exit, V::Func(discard_fn), vec![opcode, killed]);
        self.terminate(exit, Term::Ret);
        moved
    }

    /// A block that branches back to two loop headers (the inner loop's,
    /// and the outer's: "continue the outer loop" from inside the inner one)
    /// gets a latch block of its own for the outer loop, so each loop has
    /// one. dxil-spirv's structurizer never finished on a compute program
    /// with such a block. Returns whether any latch was split.
    fn split_shared_latches(&mut self, rpo: &[usize], idom: &[usize]) -> bool {
        let mut changed = false;
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        for &u in rpo {
            let Some(Term::CondBr(c, t, f)) = self.blocks[u].term else { continue };
            if t == f || !dominates(t, u) || !dominates(f, u) {
                continue;
            }
            // The outer header dominates the inner one.
            let outer_is_t = dominates(t, f);
            let outer = if outer_is_t { t } else { f };
            let latch = self.new_block();
            self.terminate(latch, Term::Br(outer));
            for p in self.blocks[outer].phis.clone() {
                if let Op::Phi(inc) = &mut self.insts[p as usize].op {
                    for x in inc.iter_mut().filter(|x| x.1 == u) {
                        x.1 = latch;
                    }
                }
            }
            self.blocks[u].term = Some(if outer_is_t {
                Term::CondBr(c, latch, f)
            } else {
                Term::CondBr(c, t, latch)
            });
            changed = true;
        }
        changed
    }

    /// A loop header reached by two or more back edges ("continue" from
    /// two places) gets one latch block they all go through, as DXC's loops
    /// have (LLVM's loop-simplify). dxil-spirv's structurizer never finished
    /// on compute programs with such a header (the title's
    /// irradiance cache shading).
    fn unify_latches(&mut self, rpo: &[usize], preds: &[Vec<usize>], idom: &[usize]) {
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        for &h in rpo {
            let mut back: Vec<usize> = preds[h].iter().copied().filter(|&u| dominates(h, u)).collect();
            back.sort_unstable();
            back.dedup();
            if back.len() < 2 {
                continue;
            }
            let latch = self.new_block();
            self.terminate(latch, Term::Br(h));
            for p in self.blocks[h].phis.clone() {
                let ty = self.insts[p as usize].ty;
                let Op::Phi(incoming) = self.insts[p as usize].op.clone() else { continue };
                let (round, mut kept): (Vec<_>, Vec<_>) = incoming.into_iter().partition(|x| back.contains(&x.1));
                let Some(&(first, _)) = round.first() else { continue };
                let v = if round.iter().all(|x| x.0 == first) {
                    first
                } else {
                    let q = self.phi(latch, ty);
                    self.set_phi(q, round);
                    q
                };
                kept.push((v, latch));
                self.set_phi(V::Inst(p), kept);
            }
            let to = |b: usize| if b == h { latch } else { b };
            for &u in &back {
                self.blocks[u].term = match self.blocks[u].term {
                    Some(Term::Br(t)) => Some(Term::Br(to(t))),
                    Some(Term::CondBr(c, t, f)) => Some(Term::CondBr(c, to(t), to(f))),
                    other => other,
                };
            }
        }
    }

    /// Reverse postorder from the entry, predecessors, immediate dominators
    /// (Cooper, Harvey and Kennedy; `usize::MAX` for unreachable blocks).
    fn analyze(&self) -> (Vec<usize>, Vec<Vec<usize>>, Vec<usize>) {
        let n = self.blocks.len();
        let succs = |b: usize| successors(self.blocks[b].term);
        let mut seen = vec![false; n];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let rpo = post;
        let mut order = vec![usize::MAX; n];
        for (i, &b) in rpo.iter().enumerate() {
            order[b] = i;
        }
        let mut preds = vec![Vec::new(); n];
        for &b in &rpo {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in rpo.iter().skip(1) {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    new = if new == usize::MAX {
                        p
                    } else {
                        let (mut x, mut y) = (p, new);
                        while x != y {
                            while order[x] > order[y] {
                                x = idom[x];
                            }
                            while order[y] > order[x] {
                                y = idom[y];
                            }
                        }
                        x
                    };
                }
                if new != idom[b] {
                    idom[b] = new;
                    changed = true;
                }
            }
        }
        (rpo, preds, idom)
    }

    pub fn write(&self) -> Vec<u8> {
        let est_words = self
            .insts
            .len()
            .saturating_mul(4)
            .saturating_add(self.consts.len().saturating_mul(2))
            .saturating_add(self.mds.len().saturating_mul(4))
            .saturating_add(256);
        let mut w = Writer::with_capacity(est_words);
        // Reusable scratch buffer for variable-length records across all blocks.
        let mut r: Vec<u64> = Vec::with_capacity(16);
        w.bytes(b"BC\xC0\xDE");
        w.enter(MODULE_BLOCK, 3);
        w.record(1, &[1]); // VERSION: relative value ids

        // Attribute groups 1-4 and one list per group.
        w.enter(PARAMATTR_GROUP_BLOCK, 3);
        for (id, kinds) in [
            (1, &[18u64, 20][..]),
            (2, &[18]),
            (3, &[18, 21]),
            (4, &[12, 18]),
        ] {
            r.clear();
            r.extend([id, 0xFFFF_FFFF]);
            for &k in kinds {
                r.extend([0, k]);
            }
            w.record(3, &r);
        }
        w.exit();
        w.enter(PARAMATTR_BLOCK, 3);
        for id in 1..=4 {
            w.record(2, &[id]);
        }
        w.exit();

        w.enter(TYPE_BLOCK, 4);
        w.record(1, &[self.types.len() as u64]);
        for t in &self.types {
            match t {
                TypeDef::Void => w.record(2, &[]),
                TypeDef::Float => w.record(3, &[]),
                TypeDef::Double => w.record(4, &[]),
                TypeDef::Half => w.record(10, &[]),
                TypeDef::Int(b) => w.record(7, &[u64::from(*b)]),
                TypeDef::Ptr(p, space) => w.record(8, &[u64::from(p.0), u64::from(*space)]),
                TypeDef::Array(n, e) => w.record(11, &[u64::from(*n), u64::from(e.0)]),
                TypeDef::Vector(n, e) => w.record(12, &[u64::from(*n), u64::from(e.0)]),
                TypeDef::Struct(name, fields) => {
                    r.clear();
                    r.push(0);
                    r.extend(fields.iter().map(|f| u64::from(f.0)));
                    match name {
                        Some(n) => {
                            w.record_bytes(19, &[], n.as_bytes());
                            w.record(20, &r);
                        }
                        None => w.record(18, &r),
                    }
                }
                TypeDef::Func(ret, params) => {
                    r.clear();
                    r.extend([0, u64::from(ret.0)]);
                    r.extend(params.iter().map(|p| u64::from(p.0)));
                    w.record(21, &r);
                }
            }
        }
        w.exit();

        w.record_bytes(2, &[], b"dxil-ms-dx");
        w.record_bytes(
            3,
            &[],
            if self.native_low_precision {
                b"e-m:e-p:32:32-i1:32-i8:8-i16:16-i32:32-i64:64-f16:16-f32:32-f64:64-n8:16:32:64"
            } else {
                b"e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64"
            },
        );
        let first_const = (self.globals.len() + self.funcs.len()) as u64;
        for g in &self.globals {
            // [type, address space << 2 | explicit type | constant, init id
            // + 1, linkage (external 0, internal 3), log2 alignment + 1,
            // section]
            let (constant, init, linkage) = match g.init {
                Some(i) => (u64::from(!g.mutable), first_const + u64::from(i) + 1, 3),
                None => (0, 0, 0),
            };
            w.record(
                7,
                &[
                    u64::from(g.ty.0),
                    u64::from(g.space) << 2 | 2 | constant,
                    init,
                    linkage,
                    3,
                    0,
                ],
            );
        }
        for f in &self.funcs {
            // [type, cc, isproto, linkage, paramattr, align, section,
            // visibility, gc, unnamed_addr, prologue, dllstorage, comdat, prefix]
            let attr = f.attr.map_or(0, |a| a as u64);
            w.record(
                8,
                &[
                    u64::from(f.ty.0),
                    0,
                    u64::from(!f.body),
                    0,
                    attr,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
            );
        }

        // Value ids: globals, functions, constants, instructions.
        let globals = self.globals.len() as u32;
        let funcs = globals + self.funcs.len() as u32;
        let const_id = |i: u32| u64::from(funcs + i);
        w.enter(CONSTANTS_BLOCK, 4);
        let mut current = None;
        for (ty, c) in &self.consts {
            if current != Some(*ty) {
                w.record(1, &[u64::from(ty.0)]);
                current = Some(*ty);
            }
            match c {
                Const::Undef => w.record(3, &[]),
                Const::Int(v) => w.record(4, &[signed(*v)]),
                Const::Half(bits) => w.record(6, &[u64::from(*bits)]),
                Const::Float(bits) => w.record(6, &[u64::from(*bits)]),
                Const::Aggregate(ids) => {
                    r.clear();
                    r.extend(ids.iter().map(|&i| const_id(i)));
                    w.record(7, &r);
                }
            }
        }
        w.exit();

        // Phis nothing reads are left out (one register per phi makes many).
        let live = self.live();

        // Blocks are laid out in reverse postorder, so every block follows
        // its forward predecessors (drivers take a branch to an earlier
        // block for a loop's back edge).
        let succs = |b: usize| successors(self.blocks[b].term);
        let mut seen = vec![false; self.blocks.len()];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let mut pos = vec![u64::MAX; self.blocks.len()];
        for (n, &b) in post.iter().enumerate() {
            pos[b] = n as u64;
        }
        // An empty latch (only a branch back to its loop header) is folded
        // into its one predecessor, so the exiting block is the latch as in
        // DXC's loops; the AMD driver hangs on divergent loops otherwise.
        let mut preds = vec![Vec::new(); self.blocks.len()];
        for &b in &post {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        let mut fold = vec![None; self.blocks.len()];
        for &b in &post {
            let blk = &self.blocks[b];
            if let (Some(Term::Br(h)), true, [p]) = (
                blk.term,
                blk.phis.is_empty() && blk.body.is_empty(),
                &preds[b][..],
            ) && pos[h] < pos[b]
                && !succs(*p).contains(&h)
                // Not into the latch of another loop: one block would close
                // two loops (see `split_shared_latches`).
                && !succs(*p).iter().any(|&s| s != b && pos[s] <= pos[*p])
            {
                fold[b] = Some((*p, h));
            }
        }
        let layout: Vec<usize> = post.into_iter().filter(|&b| fold[b].is_none()).collect();
        let mut pos = vec![u64::MAX; self.blocks.len()];
        for (n, &b) in layout.iter().enumerate() {
            pos[b] = n as u64;
        }
        // Branch targets and phi blocks through folded latches.
        let target = |t: usize| fold[t].map_or(pos[t], |(_, h)| pos[h]);
        let from = |b: usize| fold[b].map_or(pos[b], |(p, _)| pos[p]);

        // Instruction value ids, in layout order.
        let base = funcs + self.consts.len() as u32;
        let mut ids = vec![u32::MAX; self.insts.len()];
        let mut next = base;
        for b in layout.iter().map(|&b| &self.blocks[b]) {
            for &i in b.phis.iter().filter(|&&i| live[i as usize]).chain(&b.body) {
                if !self.is_void(self.insts[i as usize].ty) {
                    ids[i as usize] = next;
                    next += 1;
                }
            }
        }
        let abs = |v: V| -> u32 {
            match v {
                V::Global(i) => i,
                V::Func(i) => globals + i,
                V::Const(i) => funcs + i,
                V::Inst(i) => {
                    let id = ids[i as usize];
                    assert_ne!(id, u32::MAX, "use of a void value");
                    id
                }
            }
        };

        w.enter(METADATA_BLOCK, 3);
        for m in &self.mds {
            match m {
                MdDef::Str(s) => w.record_bytes(1, &[], s.as_bytes()),
                MdDef::Value(ty, v) => w.record(2, &[u64::from(ty.0), u64::from(abs(*v))]),
                MdDef::Node(ops) => {
                    r.clear();
                    r.extend(ops.iter().map(|o| o.map_or(0, |m| u64::from(m.0) + 1)));
                    w.record(3, &r);
                }
            }
        }
        for (name, nodes) in &self.named {
            w.record_bytes(4, &[], name.as_bytes());
            r.clear();
            r.extend(nodes.iter().map(|m| u64::from(m.0)));
            w.record(10, &r);
        }
        w.exit();
        // The metadata kinds an LLVM 3.7 module declares, as DXC writes them.
        w.enter(METADATA_BLOCK, 3);
        for (id, kind) in [
            "dbg",
            "tbaa",
            "prof",
            "fpmath",
            "range",
            "tbaa.struct",
            "invariant.load",
            "alias.scope",
            "noalias",
            "nontemporal",
            "llvm.mem.parallel_loop_access",
            "nonnull",
            "dereferenceable",
            "dereferenceable_or_null",
        ]
        .into_iter()
        .enumerate()
        {
            w.record_bytes(6, &[id as u64], kind.as_bytes());
        }
        w.exit();

        w.enter(VALUE_SYMTAB_BLOCK, 4);
        let names = self.globals.iter().map(|g| &g.name);
        for (i, name) in names.chain(self.funcs.iter().map(|f| &f.name)).enumerate() {
            w.record_bytes(1, &[i as u64], name.as_bytes());
        }
        w.exit();

        let strict_fp = if self.fast_fp {
            self.strict_fp_insts()
        } else {
            Vec::new()
        };

        w.enter(FUNCTION_BLOCK, 4);
        w.record(1, &[layout.len() as u64]);
        let mut inst_id = base;
        for b in layout.iter().map(|&b| &self.blocks[b]) {
            for &i in b.phis.iter().filter(|&&i| live[i as usize]).chain(&b.body) {
                let inst = &self.insts[i as usize];
                let rel = |v: V| {
                    let a = abs(v);
                    assert!(a < inst_id, "forward reference outside a phi");
                    u64::from(inst_id - a)
                };
                match &inst.op {
                    Op::Bin(op, a, b, fmf) => {
                        let is_fneg = *op == Bin::Sub && self.float_k(*a) == Some(0.0);
                        let flags = if self.fast_fp
                            && !strict_fp[i as usize]
                            && !is_fneg
                            && matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                            && matches!(op, Bin::Add | Bin::Sub | Bin::Mul)
                        {
                            let base = if super::amd_strict_fp() {
                                fmf::SAFE_FAST
                            } else {
                                fmf::FAST
                            };
                            u64::from(*fmf | base)
                        } else {
                            u64::from(*fmf)
                        };
                        if flags != 0 {
                            w.record(2, &[rel(*a), rel(*b), *op as u64, flags]);
                        } else {
                            w.record(2, &[rel(*a), rel(*b), *op as u64]);
                        }
                    }
                    Op::Cast(op, v) => w.record(3, &[rel(*v), u64::from(inst.ty.0), *op as u64]),
                    Op::Cmp(p, a, b) => w.record(28, &[rel(*a), rel(*b), u64::from(*p)]),
                    Op::Select(c, t, f) => w.record(29, &[rel(*t), rel(*f), rel(*c)]),
                    Op::Extract(a, idx) => w.record(26, &[rel(*a), u64::from(*idx)]),
                    Op::Call(f, args) => {
                        r.clear();
                        r.extend([0, 1 << 15, u64::from(self.funcs[*f as usize].ty.0)]);
                        r.push(rel(V::Func(*f)));
                        r.extend(args.iter().map(|&a| rel(a)));
                        w.record(34, &r);
                    }
                    Op::Phi(incoming) => {
                        r.clear();
                        r.push(u64::from(inst.ty.0));
                        for &(v, b) in incoming {
                            r.push(signed(i64::from(inst_id) - i64::from(abs(v))));
                            r.push(from(b));
                        }
                        w.record(16, &r);
                    }
                    Op::Gep(ty, p, idx) => {
                        r.clear();
                        r.extend([0, u64::from(ty.0), rel(*p)]);
                        r.extend(idx.iter().map(|&i| rel(i)));
                        w.record(43, &r);
                    }
                    // Alignment 4 (log2 + 1), not volatile.
                    Op::Load(p) => w.record(20, &[rel(*p), u64::from(inst.ty.0), 3, 0]),
                    Op::Store(p, v) => w.record(44, &[rel(*p), rel(*v), 3, 0]),
                    // Sequentially consistent, across threads.
                    Op::AtomicRmw(op, p, v) => {
                        w.record(38, &[rel(*p), rel(*v), *op as u64, 0, 6, 1])
                    }
                    Op::CmpXchg(p, c, n) => {
                        w.record(46, &[rel(*p), rel(*c), rel(*n), 0, 6, 1, 6, 0]);
                    }
                }
                if !self.is_void(inst.ty) {
                    inst_id += 1;
                }
            }
            match b.term.expect("unterminated block") {
                Term::Ret => w.record(10, &[]),
                Term::Br(t) => w.record(11, &[target(t)]),
                Term::CondBr(c, t, f) => {
                    let a = abs(c);
                    assert!(a < inst_id);
                    w.record(11, &[target(t), target(f), u64::from(inst_id - a)]);
                }
            }
        }
        w.exit();
        w.exit();
        w.finish()
    }
}

const MODULE_BLOCK: u64 = 8;
const PARAMATTR_BLOCK: u64 = 9;
const PARAMATTR_GROUP_BLOCK: u64 = 10;
const CONSTANTS_BLOCK: u64 = 11;
const FUNCTION_BLOCK: u64 = 12;
const VALUE_SYMTAB_BLOCK: u64 = 14;
const METADATA_BLOCK: u64 = 15;
const TYPE_BLOCK: u64 = 17;

/// Calls `f` with every value `op` reads, in operand order.
fn for_each_operand(op: &Op, mut f: impl FnMut(V)) {
    match op {
        Op::Bin(_, a, b, _) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            f(*a);
            f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            f(*a);
            f(*b);
            f(*c);
        }
        Op::Call(_, args) => args.iter().copied().for_each(f),
        Op::Phi(inc) => inc.iter().for_each(|x| f(x.0)),
        Op::Gep(_, p, idx) => {
            f(*p);
            idx.iter().copied().for_each(f);
        }
    }
}

fn map_operands(op: &mut Op, mut f: impl FnMut(&mut V)) {
    match op {
        Op::Bin(_, a, b, _) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            f(a);
            f(b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => f(v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            f(a);
            f(b);
            f(c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(f),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| f(&mut x.0)),
        Op::Gep(_, p, idx) => {
            f(p);
            idx.iter_mut().for_each(f);
        }
    }
}

/// A block's successors (at most two), without allocating.
struct Succs {
    to: [usize; 2],
    len: usize,
}

impl std::ops::Deref for Succs {
    type Target = [usize];
    fn deref(&self) -> &[usize] {
        &self.to[..self.len]
    }
}

fn successors(term: Option<Term>) -> Succs {
    match term {
        Some(Term::Br(t)) => Succs { to: [t, 0], len: 1 },
        Some(Term::CondBr(_, t, f)) => Succs { to: [t, f], len: 2 },
        _ => Succs { to: [0, 0], len: 0 },
    }
}

/// LLVM's signed VBR operand: magnitude shifted left, sign in bit 0.
fn signed(v: i64) -> u64 {
    if v >= 0 {
        (v as u64) << 1
    } else {
        (v.unsigned_abs() << 1) | 1
    }
}

/// The bitstream: little-endian 32-bit words filled from bit 0.
#[derive(Default)]
struct Writer {
    words: Vec<u32>,
    cur: u64,
    bits: u32,
    /// Per open block: abbreviation width, index of its length word.
    stack: Vec<(u32, usize)>,
}

impl Writer {
    fn with_capacity(words: usize) -> Self {
        Self {
            words: Vec::with_capacity(words),
            cur: 0,
            bits: 0,
            stack: Vec::with_capacity(4),
        }
    }

    #[inline]
    fn width(&self) -> u32 {
        self.stack.last().map_or(2, |b| b.0)
    }

    #[inline]
    fn emit(&mut self, v: u64, width: u32) {
        debug_assert!(width <= 32 && (width == 64 || v >> width == 0));
        self.cur |= v << self.bits;
        self.bits += width;
        if self.bits >= 32 {
            self.words.push(self.cur as u32);
            self.cur >>= 32;
            self.bits -= 32;
        }
    }

    #[inline]
    fn vbr(&mut self, mut v: u64, width: u32) {
        let hi = 1u64 << (width - 1);
        if v < hi {
            self.emit(v, width);
            return;
        }
        while v >= hi {
            self.emit((v & (hi - 1)) | hi, width);
            v >>= width - 1;
        }
        self.emit(v, width);
    }

    fn align(&mut self) {
        if self.bits > 0 {
            self.words.push(self.cur as u32);
            self.cur = 0;
            self.bits = 0;
        }
    }

    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.emit(u64::from(x), 8);
        }
    }

    fn enter(&mut self, id: u64, width: u32) {
        self.emit(1, self.width()); // ENTER_SUBBLOCK
        self.vbr(id, 8);
        self.vbr(u64::from(width), 4);
        self.align();
        self.words.push(0);
        self.stack.push((width, self.words.len()));
    }

    fn exit(&mut self) {
        self.emit(0, self.width()); // END_BLOCK
        self.align();
        let (_, start) = self.stack.pop().expect("open block");
        self.words[start - 1] = (self.words.len() - start) as u32;
    }

    /// An unabbreviated record.
    fn record(&mut self, code: u64, ops: &[u64]) {
        self.emit(3, self.width());
        self.vbr(code, 6);
        self.vbr(ops.len() as u64, 6);
        for &o in ops {
            self.vbr(o, 6);
        }
    }

    /// An unabbreviated record with `prefix` operands followed by raw bytes
    /// encoded as VBR6 operands (bit-exact with `chars()` without allocating).
    fn record_bytes(&mut self, code: u64, prefix: &[u64], bytes: &[u8]) {
        self.emit(3, self.width());
        self.vbr(code, 6);
        self.vbr((prefix.len() + bytes.len()) as u64, 6);
        for &o in prefix {
            self.vbr(o, 6);
        }
        for &b in bytes {
            self.vbr(u64::from(b), 6);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.align();
        let mut out = Vec::with_capacity(self.words.len() * 4);
        for &w in &self.words {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_record_bytes_and_finish_match_reference() {
        let payloads: &[(&[u64], &[u8])] = &[
            (&[], b""),
            (&[], b"dxil-ms-dx"),
            (&[0], b"dbg"),
            (&[42, 999], b"dx.op.rawBufferLoad.i32"),
            (
                &[],
                b"e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64",
            ),
        ];
        for &(prefix, bytes) in payloads {
            let mut w_new = Writer::with_capacity(16);
            w_new.enter(MODULE_BLOCK, 3);
            w_new.record_bytes(6, prefix, bytes);
            w_new.exit();
            let got = w_new.finish();

            let mut w_ref = Writer::default();
            w_ref.enter(MODULE_BLOCK, 3);
            let mut ops = prefix.to_vec();
            ops.extend(bytes.iter().map(|&b| u64::from(b)));
            w_ref.record(6, &ops);
            w_ref.exit();
            w_ref.align();
            let expected: Vec<u8> = w_ref.words.iter().flat_map(|w| w.to_le_bytes()).collect();
            assert_eq!(got, expected);
        }
    }

    #[test]
    fn primitive_type_cache_preserves_insertion_order_and_single_latches() {
        let mut m = Module::default();
        let f = m.float();
        let i32t = m.int(32);
        let i1t = m.int(1);
        let i8t = m.int(8);
        let void = m.void();
        assert_eq!(m.types, vec![TypeDef::Float, TypeDef::Int(32), TypeDef::Int(1), TypeDef::Int(8), TypeDef::Void]);
        assert_eq!(m.float(), f);
        assert_eq!(m.int(32), i32t);
        assert_eq!(m.int(1), i1t);
        assert_eq!(m.int(8), i8t);
        assert_eq!(m.void(), void);

        // Nested loop with shared latch (triggers split_shared_latches + unify_latches).
        let fty = m.func_ty(void, vec![]);
        m.ptr(fty);
        let _main = m.function("main", fty, None, true);
        let entry = m.new_block();
        let outer = m.new_block();
        let inner = m.new_block();
        let latch = m.new_block();
        let exit = m.new_block();
        let zero = m.i32(0);
        let one = m.i32(1);
        let p_outer = m.phi(outer, i32t);
        let p_inner = m.phi(inner, i32t);
        let next = m.bin(latch, Bin::Add, p_inner, one);
        let c1 = m.cmp(latch, pred::IULT, next, one);
        let c2 = m.cmp(outer, pred::EQ, p_outer, zero);
        m.terminate(entry, Term::Br(outer));
        m.terminate(outer, Term::CondBr(c2, inner, exit));
        m.terminate(inner, Term::Br(latch));
        m.terminate(latch, Term::CondBr(c1, inner, outer));
        m.terminate(exit, Term::Ret);
        m.set_phi(p_outer, vec![(zero, entry), (next, latch)]);
        m.set_phi(p_inner, vec![(p_outer, outer), (next, latch)]);

        m.single_latches(true);
        let bytes = m.write();
        assert!(bytes.starts_with(b"BC\xC0\xDE"));
    }
}

#[cfg(test)]
mod edge_block_tests {
    use super::*;

    #[test]
    fn empty_edge_blocks_are_left_out() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        let f = m.function("dx.op.synthetic", fty, Some(Attr::ReadNone), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let (b0, e1, b2, e2, j, e3, k) = (
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
        );
        let (zero, one) = (m.i32(0), m.i32(1));
        let c = m.cmp(b0, pred::EQ, zero, one);
        m.terminate(b0, Term::CondBr(c, e1, b2));
        m.terminate(e1, Term::Br(j));
        let x = m.call(b2, f, vec![zero, one]);
        m.terminate(b2, Term::Br(e2));
        m.terminate(e2, Term::Br(j));
        let p = m.phi(j, i32t);
        m.set_phi(p, vec![(zero, e1), (x, e2)]);
        // j also reaches k directly: its edge block on the other side stays
        m.terminate(j, Term::CondBr(c, e3, k));
        m.terminate(e3, Term::Br(k));
        let q = m.phi(k, i32t);
        m.set_phi(q, vec![(p, e3), (one, j)]);
        let _ = m.call(k, f, vec![q, p]);
        m.terminate(k, Term::Ret);
        m.skip_empty_edges();
        assert!(matches!(m.blocks[b0].term, Some(Term::CondBr(_, t, f)) if t == j && f == b2));
        assert!(matches!(m.blocks[b2].term, Some(Term::Br(t)) if t == j));
        let V::Inst(pi) = p else { unreachable!() };
        let Op::Phi(inc) = &m.insts[pi as usize].op else { panic!() };
        assert_eq!(inc.iter().map(|&(_, b)| b).collect::<Vec<_>>(), [b0, b2]);
        assert!(matches!(m.blocks[j].term, Some(Term::CondBr(_, t, f)) if t == e3 && f == k));
        assert!(matches!(m.blocks[e3].term, Some(Term::Br(t)) if t == k));
        let _ = m.write();
    }
}

#[cfg(test)]
impl Module {
    #[cfg(windows)]
    pub(crate) fn blocks_and_phis(&self) -> (usize, usize) {
        (self.blocks.len(), self.blocks.iter().map(|b| b.phis.len()).sum())
    }
}

#[cfg(test)]
mod pixel_discard_tests {
    use super::*;

    fn module_with_discard() -> (Module, V) {
        let mut module = Module::default();
        let void = module.void();
        let main_ty = module.func_ty(void, vec![]);
        let _ = module.ptr(main_ty);
        module.function("main", main_ty, None, true);

        let i32_ty = module.int(32);
        let i1_ty = module.int(1);
        let discard_ty = module.func_ty(void, vec![i32_ty, i1_ty]);
        let _ = module.ptr(discard_ty);
        let discard = module.function("dx.op.discard", discard_ty, Some(Attr::NoUnwind), false);
        (module, discard)
    }

    fn declare_void_fn(module: &mut Module, name: &str) -> V {
        let void = module.void();
        let ty = module.func_ty(void, vec![]);
        let _ = module.ptr(ty);
        module.function(name, ty, Some(Attr::NoUnwind), false)
    }

    fn reachable_returns(module: &Module) -> Vec<usize> {
        let (rpo, _, _) = module.analyze();
        rpo.into_iter()
            .filter(|&block| matches!(module.blocks[block].term, Some(Term::Ret)))
            .collect()
    }

    #[test]
    fn merges_multiple_returns_and_or_combines_discard_conditions() {
        let (mut module, discard) = module_with_discard();
        let store_output = declare_void_fn(&mut module, "dx.op.storeOutput.f32");
        let entry = module.new_block();
        let early = module.new_block();
        let middle = module.new_block();
        let normal = module.new_block();
        let opcode = module.i32(82);
        let zero = module.i32(0);
        let one = module.i32(1);
        let first = module.cmp(entry, pred::EQ, zero, one);
        let second = module.cmp(entry, pred::NE, zero, one);
        module.terminate(entry, Term::CondBr(first, early, middle));

        let always = module.bool(true);
        module.call(early, discard, vec![opcode, first]);
        module.call(early, discard, vec![opcode, always]);
        module.terminate(early, Term::Ret);

        let conditional = module.new_block();
        module.terminate(middle, Term::CondBr(second, conditional, normal));
        module.call(conditional, discard, vec![opcode, first]);
        module.call(conditional, discard, vec![opcode, first]);
        module.call(conditional, discard, vec![opcode, second]);
        module.call(conditional, store_output, vec![]);
        module.terminate(conditional, Term::Ret);
        let never = module.bool(false);
        module.call(normal, discard, vec![opcode, never]);
        module.call(normal, store_output, vec![]);
        module.terminate(normal, Term::Ret);

        assert_eq!(module.unify_pixel_discards(), 6);
        assert_eq!(module.blocks[normal].body.len(), 1);
        let returns = reachable_returns(&module);
        assert_eq!(returns.len(), 1);
        let exit = returns[0];
        assert_eq!(module.blocks[exit].phis.len(), 1);
        let phi = module.blocks[exit].phis[0];
        let Op::Phi(incoming) = &module.insts[phi as usize].op else {
            panic!("expected unified discard phi");
        };
        assert_eq!(incoming.len(), 3);
        let early_condition = incoming
            .iter()
            .find(|&&(_, block)| block == early)
            .unwrap()
            .0;
        assert_eq!(module.int_value(early_condition), Some(-1));
        let normal_condition = incoming
            .iter()
            .find(|&&(_, block)| block == normal)
            .unwrap()
            .0;
        assert_eq!(module.int_value(normal_condition), Some(0));
        let combined = incoming
            .iter()
            .find(|&&(_, block)| block == conditional)
            .unwrap()
            .0;
        let V::Inst(or_id) = combined else {
            panic!("expected combined OR condition");
        };
        assert!(matches!(
            module.insts[or_id as usize].op,
            Op::Bin(Bin::Or, left, right, 0) if left == first && right == second
        ));
        assert_eq!(module.blocks[exit].body.len(), 1);
        assert!(!module.write().is_empty());
    }

    #[test]
    fn one_return_is_left_unchanged() {
        let (mut module, discard) = module_with_discard();
        let block = module.new_block();
        let opcode = module.i32(82);
        let always = module.bool(true);
        module.call(block, discard, vec![opcode, always]);
        module.terminate(block, Term::Ret);

        assert_eq!(module.unify_pixel_discards(), 0);
        assert_eq!(module.blocks.len(), 1);
        assert_eq!(module.blocks[block].body.len(), 1);
    }

    #[test]
    fn entry_only_discard_is_left_unchanged() {
        let (mut module, discard) = module_with_discard();
        let entry = module.new_block();
        let first_return = module.new_block();
        let second_return = module.new_block();
        let opcode = module.i32(82);
        let zero = module.i32(0);
        let condition = module.cmp(entry, pred::EQ, zero, zero);
        module.call(entry, discard, vec![opcode, condition]);
        module.terminate(entry, Term::CondBr(condition, first_return, second_return));
        module.terminate(first_return, Term::Ret);
        module.terminate(second_return, Term::Ret);

        assert_eq!(module.unify_pixel_discards(), 0);
        assert_eq!(module.blocks.len(), 3);
        assert_eq!(reachable_returns(&module).len(), 2);
    }

    #[test]
    fn blocks_with_memory_or_wave_effects_after_discard_are_not_rewritten() {
        let (mut module, discard) = module_with_discard();
        let buffer_store = declare_void_fn(&mut module, "dx.op.rawBufferStore.i32");
        let void = module.void();
        let wave_ty = module.func_ty(void, vec![]);
        let _ = module.ptr(wave_ty);
        let wave_op = module.function(
            "dx.op.waveActiveBallot",
            wave_ty,
            Some(Attr::ReadNone),
            false,
        );
        let entry = module.new_block();
        let buffer = module.new_block();
        let middle = module.new_block();
        let wave = module.new_block();
        let middle2 = module.new_block();
        let clean = module.new_block();
        let normal = module.new_block();
        let opcode = module.i32(82);
        let always = module.bool(true);
        let zero = module.i32(0);
        let condition = module.cmp(entry, pred::EQ, zero, zero);

        module.terminate(entry, Term::CondBr(condition, buffer, middle));
        module.call(buffer, discard, vec![opcode, always]);
        module.call(buffer, buffer_store, vec![]);
        module.terminate(buffer, Term::Ret);

        module.terminate(middle, Term::CondBr(condition, wave, middle2));
        module.call(wave, discard, vec![opcode, always]);
        module.call(wave, wave_op, vec![]);
        module.terminate(wave, Term::Ret);

        module.terminate(middle2, Term::CondBr(condition, clean, normal));
        module.call(clean, discard, vec![opcode, always]);
        module.terminate(clean, Term::Ret);
        module.terminate(normal, Term::Ret);

        assert_eq!(module.unify_pixel_discards(), 1);
        assert!(matches!(module.blocks[buffer].term, Some(Term::Ret)));
        assert_eq!(module.blocks[buffer].body.len(), 2);
        assert!(matches!(module.blocks[wave].term, Some(Term::Ret)));
        assert_eq!(module.blocks[wave].body.len(), 2);
        assert!(matches!(module.blocks[clean].term, Some(Term::Br(_))));
        assert!(matches!(module.blocks[normal].term, Some(Term::Br(_))));
        assert_eq!(reachable_returns(&module).len(), 3);
        assert!(!module.write().is_empty());
    }

    /// A counted loop: `entry -> h`, `h` joins the count, the latch `t` counts
    /// and goes back below 4096 or to the abort block.
    fn counted_loop(m: &mut Module) -> (usize, usize, usize, usize, V) {
        let entry = m.new_block();
        let h = m.new_block();
        let t = m.new_block();
        let abort = m.new_block();
        let i32t = m.int(32);
        let zero = m.i32(0);
        let one = m.i32(1);
        let limit = m.i32(4096);
        m.terminate(entry, Term::Br(h));
        let count = m.phi(h, i32t);
        let next = m.bin(t, Bin::Add, count, one);
        let ok = m.cmp(t, pred::IULT, next, limit);
        m.set_phi(count, vec![(zero, entry), (next, t)]);
        m.terminate(t, Term::CondBr(ok, h, abort));
        m.terminate(abort, Term::Ret);
        (entry, h, t, abort, count)
    }

    fn widened(m: &Module, b: usize) -> (Bin, V, u8, V, i64) {
        let Some(Term::CondBr(V::Inst(c), _, _)) = m.blocks[b].term else { panic!("no branch") };
        let Op::Bin(op, old, V::Inst(k), _) = m.insts[c as usize].op else { panic!("not widened") };
        let Op::Cmp(p, count, last) = m.insts[k as usize].op else { panic!("no compare") };
        (op, old, p, count, m.int_value(last).unwrap())
    }

    #[test]
    fn limit_exits_moves_the_limit_to_the_loop_exit() {
        let (mut m, _) = module_with_discard();
        let work = declare_void_fn(&mut m, "dx.op.rawBufferStore.i32");
        let (_, h, t, abort, count) = counted_loop(&mut m);
        let out = m.new_block();
        let x = m.i32(7);
        let c = m.cmp(h, pred::EQ, count, x);
        m.terminate(h, Term::CondBr(c, out, t));
        m.call(out, work, vec![]);
        m.terminate(out, Term::Ret);

        assert_eq!(m.limit_exits(abort), 1);
        assert!(matches!(m.blocks[t].term, Some(Term::Br(b)) if b == h));
        assert!(matches!(m.blocks[h].term, Some(Term::CondBr(_, a, b)) if a == out && b == t));
        assert_eq!(widened(&m, h), (Bin::Or, c, pred::IUGE, count, 4095));
        assert!(!m.write().is_empty());
    }

    #[test]
    fn limit_exits_prefers_an_exit_that_goes_on() {
        let (mut m, _) = module_with_discard();
        let work = declare_void_fn(&mut m, "dx.op.rawBufferStore.i32");
        let (_, h, t, abort, count) = counted_loop(&mut m);
        let end = m.new_block();
        let b = m.new_block();
        let out = m.new_block();
        let x = m.i32(7);
        let c1 = m.cmp(h, pred::EQ, count, x);
        m.terminate(h, Term::CondBr(c1, end, b));
        m.terminate(end, Term::Ret);
        let c2 = m.cmp(b, pred::NE, count, x);
        m.terminate(b, Term::CondBr(c2, t, out));
        m.call(out, work, vec![]);
        m.terminate(out, Term::Ret);

        assert_eq!(m.limit_exits(abort), 1);
        assert!(matches!(m.blocks[h].term, Some(Term::CondBr(c, ..)) if c == c1));
        assert_eq!(widened(&m, b), (Bin::And, c2, pred::IULT, count, 4095));
        assert!(matches!(m.blocks[t].term, Some(Term::Br(x)) if x == h));
    }

    #[test]
    fn limit_exits_keeps_the_abort_of_a_loop_without_an_exit() {
        let (mut m, _) = module_with_discard();
        let (_, h, t, abort, _) = counted_loop(&mut m);
        m.terminate(h, Term::Br(t));
        assert_eq!(m.limit_exits(abort), 0);
        assert!(matches!(m.blocks[t].term, Some(Term::CondBr(_, x, a)) if x == h && a == abort));
    }

    #[test]
    fn limit_exits_leaves_other_branches_to_the_abort_alone() {
        let (mut m, _) = module_with_discard();
        let (_, h, t, abort, count) = counted_loop(&mut m);
        let out = m.new_block();
        let x = m.i32(7);
        let c = m.cmp(h, pred::EQ, count, x);
        m.terminate(h, Term::CondBr(c, out, t));
        m.terminate(out, Term::Ret);
        let other = m.cmp(t, pred::NE, count, x);
        m.terminate(t, Term::CondBr(other, h, abort));
        assert_eq!(m.limit_exits(abort), 0);
        assert!(matches!(m.blocks[h].term, Some(Term::CondBr(k, ..)) if k == c));
    }

    #[test]
    fn limit_exits_stops_the_loops_around_one_at_its_limit() {
        let (mut m, _) = module_with_discard();
        let work = declare_void_fn(&mut m, "dx.op.rawBufferStore.i32");
        let entry = m.new_block();
        let ho = m.new_block();
        let hi = m.new_block();
        let ti = m.new_block();
        let to = m.new_block();
        let out = m.new_block();
        let abort = m.new_block();
        let i32t = m.int(32);
        let i1t = m.int(1);
        let (zero, one, limit, x) = (m.i32(0), m.i32(1), m.i32(4096), m.i32(7));
        m.terminate(entry, Term::Br(ho));
        let co = m.phi(ho, i32t);
        let c1 = m.cmp(ho, pred::EQ, co, x);
        m.terminate(ho, Term::CondBr(c1, out, hi));
        let ci = m.phi(hi, i32t);
        let c2 = m.cmp(hi, pred::EQ, ci, x);
        m.terminate(hi, Term::CondBr(c2, to, ti));
        let ni = m.bin(ti, Bin::Add, ci, one);
        let oki = m.cmp(ti, pred::IULT, ni, limit);
        m.terminate(ti, Term::CondBr(oki, hi, abort));
        m.set_phi(ci, vec![(zero, ho), (ni, ti)]);
        let no = m.bin(to, Bin::Add, co, one);
        let oko = m.cmp(to, pred::IULT, no, limit);
        m.terminate(to, Term::CondBr(oko, ho, abort));
        m.set_phi(co, vec![(zero, entry), (no, to)]);
        m.call(out, work, vec![]);
        m.terminate(out, Term::Ret);
        m.terminate(abort, Term::Ret);

        assert_eq!(m.limit_exits(abort), 2);
        assert!(matches!(m.blocks[ti].term, Some(Term::Br(b)) if b == hi));
        assert!(matches!(m.blocks[to].term, Some(Term::Br(b)) if b == ho));
        let flag = |m: &Module, b: usize| {
            m.blocks[b].phis.iter().copied().find(|&p| m.insts[p as usize].ty == i1t).expect("a flag join")
        };
        let (fo, fi) = (flag(&m, ho), flag(&m, hi));
        let Op::Phi(inc) = &m.insts[fo as usize].op else { panic!("not a join") };
        let from_entry = inc.iter().find(|&&(_, b)| b == entry).expect("from the entry").0;
        assert_eq!(m.int_value(from_entry), Some(0));
        assert!(inc.iter().any(|&(_, b)| b == to));
        let Op::Phi(inc) = &m.insts[fi as usize].op else { panic!("not a join") };
        assert!(inc.iter().any(|&(v, b)| b == ho && v != V::Inst(fi)));
        assert!(inc.iter().any(|&(_, b)| b == ti));
        let Some(Term::CondBr(V::Inst(k), ..)) = m.blocks[ho].term else { panic!("no branch") };
        let Op::Bin(Bin::Or, old, V::Inst(s), _) = m.insts[k as usize].op else { panic!("not widened") };
        assert_eq!(old, c1);
        let Op::Bin(Bin::Or, joined, V::Inst(_), _) = m.insts[s as usize].op else { panic!("no flag") };
        assert_eq!(joined, V::Inst(fo));
        let Some(Term::CondBr(V::Inst(k), ..)) = m.blocks[hi].term else { panic!("no branch") };
        let Op::Bin(Bin::Or, old, V::Inst(o), _) = m.insts[k as usize].op else { panic!("not widened") };
        assert_eq!(old, c2);
        assert!(matches!(m.insts[o as usize].op, Op::Cmp(pred::IUGE, x, _) if x == ci));
        let sets = m.blocks[hi].body.iter().any(|&i| {
            matches!(m.insts[i as usize].op, Op::Bin(Bin::Or, f, v, _) if f == V::Inst(fi) && v == V::Inst(o))
        });
        assert!(sets, "the inner exit sets the flag");
        assert!(!m.write().is_empty());
    }

    #[test]
    fn limit_exits_stops_a_loop_of_another_kind_around_one_at_its_limit() {
        let (mut m, _) = module_with_discard();
        let entry = m.new_block();
        let ho = m.new_block();
        let hi = m.new_block();
        let ti = m.new_block();
        let to = m.new_block();
        let out = m.new_block();
        let abort = m.new_block();
        let i32t = m.int(32);
        let (zero, one, limit, x) = (m.i32(0), m.i32(1), m.i32(4096), m.i32(7));
        m.terminate(entry, Term::Br(ho));
        m.terminate(ho, Term::Br(hi));
        let ci = m.phi(hi, i32t);
        let c2 = m.cmp(hi, pred::EQ, ci, x);
        m.terminate(hi, Term::CondBr(c2, to, ti));
        let ni = m.bin(ti, Bin::Add, ci, one);
        let oki = m.cmp(ti, pred::IULT, ni, limit);
        m.terminate(ti, Term::CondBr(oki, hi, abort));
        m.set_phi(ci, vec![(zero, ho), (ni, ti)]);
        let co = m.cmp(to, pred::NE, ci, x);
        m.terminate(to, Term::CondBr(co, ho, out));
        m.terminate(out, Term::Ret);
        m.terminate(abort, Term::Ret);

        assert_eq!(m.limit_exits(abort), 1);
        let Some(Term::CondBr(V::Inst(k), a, b)) = m.blocks[to].term else { panic!("no branch") };
        assert_eq!((a, b), (ho, out));
        let no = m.bool(false);
        assert!(matches!(m.insts[k as usize].op, Op::Select(_, f, t) if f == no && t == co));
        assert!(!m.write().is_empty());
    }

    fn helper_select(extra: Option<(&str, u32)>) -> (Module, u32) {
        let (mut m, _) = module_with_discard();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let helper_ty = m.func_ty(i1t, vec![i32t]);
        let _ = m.ptr(helper_ty);
        let helper = m.function("dx.op.isHelperLane.i1", helper_ty, Some(Attr::ReadOnly), false);
        let entry = m.new_block();
        if let Some((name, opcode)) = extra {
            let f = declare_void_fn(&mut m, name);
            let k = m.i32(opcode);
            m.call(entry, f, vec![k]);
        }
        let k = m.i32(221);
        let h = m.call(entry, helper, vec![k]);
        let (own, first) = (m.i32(1), m.i32(2));
        let _ = m.select(entry, h, own, first);
        m.terminate(entry, Term::Ret);
        let V::Inst(i) = h else { panic!("not an instruction") };
        (m, i)
    }

    #[test]
    fn helpers_never_run_where_nothing_runs_whole_quads() {
        let (mut m, h) = helper_select(None);
        assert_eq!(m.helpers_never_run(), 1);
        let no = m.bool(false);
        assert!(matches!(m.insts[h as usize].op, Op::Bin(Bin::And, a, b, _) if a == no && b == no));
        let (mut m, _) = helper_select(Some(("dx.op.sampleLevel.f32", 62)));
        assert_eq!(m.helpers_never_run(), 1);
        assert!(!m.write().is_empty());
    }

    #[test]
    fn helpers_run_where_a_sample_takes_derivatives() {
        for (name, opcode) in [
            ("dx.op.sample.f32", 60),
            ("dx.op.derivCoarseX.f32", 83),
            ("dx.op.quadReadLaneAt.i32", 122),
        ] {
            let (mut m, h) = helper_select(Some((name, opcode)));
            assert_eq!(m.helpers_never_run(), 0, "{name}");
            assert!(matches!(m.insts[h as usize].op, Op::Call(..)), "{name}");
        }
    }
}

#[cfg(test)]
impl Module {
    /// The instructions of the blocks reached from the entry, one per line,
    /// with results numbered in order and constants and functions written
    /// out: two modules that compute the same thing the same way list the
    /// same, whatever constants or dead code each made on the way.
    /// Ported from `larpcity/larp#1837` (GPL-3.0-or-later).
    pub(crate) fn listing(&self) -> String {
        use std::fmt::Write;
        let reached = self.reached();
        let mut num = FxHashMap::default();
        let mut out = String::new();
        for (b, block) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            let _ = writeln!(out, "block {b}:");
            for &i in block.phis.iter().chain(&block.body) {
                let n = num.len();
                num.insert(i, n);
                let op = self.rename(&format!("{:?}", self.insts[i as usize].op), &num);
                let _ = writeln!(out, "  %{n} = {op}");
            }
            let _ = writeln!(out, "  {}", self.rename(&format!("{:?}", block.term), &num));
        }
        out
    }

    /// Constant `id` written out, an aggregate's elements included.
    fn const_text(&self, id: u32) -> String {
        match &self.consts[id as usize].1 {
            Const::Aggregate(all) => {
                let all: Vec<String> = all.iter().map(|&e| self.const_text(e)).collect();
                format!("{{{}}}", all.join(", "))
            }
            k => format!("{k:?}"),
        }
    }

    /// `text` (an operation's `Debug`) with its values named as [`Self::listing`] names them.
    fn rename(&self, text: &str, num: &FxHashMap<u32, usize>) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some((at, key)) = ["Inst(", "Const(", "Func(", "Global("]
            .iter()
            .filter_map(|&k| rest.find(k).map(|at| (at, k)))
            .min()
        {
            let end =
                at + key.len() + rest[at + key.len()..].find(')').expect("a closing parenthesis");
            out.push_str(&rest[..at]);
            let id: u32 = rest[at + key.len()..end].parse().expect("an index");
            match key {
                "Inst(" => match num.get(&id) {
                    Some(n) => write_into(&mut out, format_args!("%{n}")),
                    None => write_into(&mut out, format_args!("%later{id}")),
                },
                "Const(" => out.push_str(&self.const_text(id)),
                "Func(" => out.push_str(&self.funcs[id as usize].name),
                _ => out.push_str(&self.globals[id as usize].name),
            }
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        out
    }
}

#[cfg(test)]
fn write_into(out: &mut String, args: std::fmt::Arguments) {
    use std::fmt::Write;
    let _ = out.write_fmt(args);
}
