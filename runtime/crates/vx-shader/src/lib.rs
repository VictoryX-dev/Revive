//! Xbox Series shaders to host shaders.
//!
//! An Xbox Series shader is a standard DXBC container ([`dxbc`]). Its `DXIL`
//! part ([`dxil`]) may carry Xbox additions around the LLVM bitcode: an
//! `XDAT` table before it indexing blobs after it, among them `xbop`
//! (compiler options) and the zlib-compressed GFX10 code. The bitcode may use
//! console-only intrinsics, so the GFX10 code is translated in general.

pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs,
};

/// Pipeline workers catch translation panics and reuse the thread. Restore
/// each temporary mode on unwind too, before another shader can inherit it.
/// Adapted from hodenbaer #1505 (`bbc49597`) via `skuza-oss/vodka` (GPL-3.0-or-later).
pub(crate) fn with_translation_setting<T: Copy + 'static, R>(
    key: &'static std::thread::LocalKey<std::cell::Cell<T>>,
    value: T,
    f: impl FnOnce() -> R,
) -> R {
    struct Restore<'a, T: Copy>(&'a std::cell::Cell<T>, T);
    impl<T: Copy> Drop for Restore<'_, T> {
        fn drop(&mut self) {
            self.0.set(self.1);
        }
    }

    key.with(|cell| {
        let _restore = Restore(cell, cell.replace(value));
        f()
    })
}

/// Keep the paired-code allocator fallback and the paired shadow routes
/// independently reversible via `REVIVE_PAIRED_SHADOWS=0` (adapted from
/// `skuza-oss/vodka` `60e4ffd`, GPL-3.0-or-later).
pub(crate) fn paired_shadows() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        !std::env::var("REVIVE_PAIRED_SHADOWS")
            .is_ok_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off"))
    })
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    /// Valid code the translator cannot handle yet: an opcode name or a construct.
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}

/// The translator's own sources, by which translations kept on disk tell
/// whether this translator made them (`vx-gpu` `shader_cache`): a
/// rebuild that changed no file here keeps them (the fork vx-amd,
/// 4436f8f1). Every source file of the crate but the data files of the
/// rules by hash (`emit/by_hash/*.rs` and `emit/sites/table.rs`, the
/// tables read by the code of `emit::by_hash` and `emit::sites`): each
/// translation is kept by what of them applies to its program instead
/// ([`emit::rules_for`]).
pub fn sources() -> &'static [&'static str] {
    &[
        include_str!("bvh.rs"),
        include_str!("dxbc.rs"),
        include_str!("dxil.rs"),
        include_str!("emit/abi.rs"),
        include_str!("emit/alike.rs"),
        include_str!("emit/bitcode.rs"),
        include_str!("emit/bitcode/mesh_once.rs"),
        include_str!("emit/bitcode/opt.rs"),
        include_str!("emit/bitcode/opt/amd_branches.rs"),
        include_str!("emit/bitcode/opt/guarded.rs"),
        include_str!("emit/bitcode/opt/input_sink.rs"),
        include_str!("emit/bitcode/opt/lds_stage.rs"),
        include_str!("emit/bitcode/opt/nests.rs"),
        include_str!("emit/bitcode/opt/pressure.rs"),
        include_str!("emit/bitcode/opt/ranges.rs"),
        include_str!("emit/bitcode/opt/simplify.rs"),
        include_str!("emit/bitcode/opt/wide.rs"),
        include_str!("emit/bitcode/pairs.rs"),
        include_str!("emit/bounced_light.rs"),
        include_str!("emit/bounced_light_cards.rs"),
        include_str!("emit/buffer_tests.rs"),
        include_str!("emit/by_hash.rs"),
        include_str!("emit/container.rs"),
        include_str!("emit/counted.rs"),
        include_str!("emit/dxc_opt.rs"),
        include_str!("emit/f16native.rs"),
        include_str!("emit/halves.rs"),
        include_str!("emit/hlsl_aot.rs"),
        include_str!("emit/host.rs"),
        include_str!("emit/interphigh.rs"),
        include_str!("emit/intersect.rs"),
        include_str!("emit/lower.rs"),
        include_str!("emit/lower/direct.rs"),
        include_str!("emit/lower/dot.rs"),
        include_str!("emit/lower/perm.rs"),
        include_str!("emit/loop_exit_tests.rs"),
        include_str!("emit/made.rs"),
        include_str!("emit/meshcounts.rs"),
        include_str!("emit/meshexact.rs"),
        include_str!("emit/mod.rs"),
        include_str!("emit/origins.rs"),
        include_str!("emit/own_bits.rs"),
        include_str!("emit/quad_derivs_tests.rs"),
        include_str!("emit/split_mad_tests.rs"),
        include_str!("emit/rect.rs"),
        include_str!("emit/rayquery.rs"),
        include_str!("emit/sampler.rs"),
        include_str!("emit/shader.rs"),
        include_str!("emit/shader/nonuniform.rs"),
        include_str!("emit/shader/census.rs"),
        include_str!("emit/sites.rs"),
        include_str!("emit/threading.rs"),
        include_str!("emit/validator.rs"),
        include_str!("emit/wave.rs"),
        include_str!("gfx10/fields.rs"),
        include_str!("gfx10/mod.rs"),
        include_str!("gfx10/opcodes.rs"),
        include_str!("gfx10/sp3.rs"),
        include_str!("io.rs"),
        include_str!("ir.rs"),
        include_str!("lib.rs"),
        include_str!("native.rs"),
        include_str!("resource.rs"),
        include_str!("spill.rs"),
        include_str!("structure.rs"),
    ]
}

/// The switches the translation of a shader reads (`REVIVE_...`): part of
/// what a kept translation was made with.
pub const SWITCHES: &[&str] = &[
    "REVIVE_ABI_WIDE_LOADS",
    "REVIVE_AMD_FAST_FP",
    "REVIVE_AMD_NESTS",
    "REVIVE_BOUNDED_LOOPS",
    "REVIVE_BOUNDED_ROOT_BYTES",
    "REVIVE_BUNDLE_TABLE_SRVS",
    "REVIVE_BVH_FENCES",
    "REVIVE_CLASSIFIER_UINT",
    "REVIVE_COHERENT_VIEWS",
    "REVIVE_CROSS_BLOCK_REMAT",
    "REVIVE_CUBE_ARRAYS",
    "REVIVE_DEFER_DISCARDS",
    "REVIVE_DXCOMPILER",
    "REVIVE_DXC_OPT",
    "REVIVE_EARLY_DEPTH_RECOVER",
    "REVIVE_EXACT_OPT",
    "REVIVE_EXACT_VIEW_ID",
    "REVIVE_F16_CARRY_FREE",
    "REVIVE_F16_NATIVE",
    "REVIVE_GFX_REG_OPT",
    "REVIVE_HEAP_FIRST_LANE",
    "REVIVE_HEAP_NONUNIFORM",
    "REVIVE_HOIST_BRANCH_READS",
    "REVIVE_HOST_NATIVE_F16",
    "REVIVE_HOST_WAVE",
    "REVIVE_INTERP_HIGH_HALF",
    "REVIVE_JOINED_TABLES",
    "REVIVE_JOIN_EDGES",
    "REVIVE_LDS_HOIST",
    "REVIVE_LIGHTING_GATES",
    "REVIVE_LIMIT_EXIT",
    "REVIVE_LOOP_EXIT",
    "REVIVE_LOOP_LIGHTING_GATES",
    "REVIVE_LOOP_REPORT",
    "REVIVE_MATERIAL_READS",
    "REVIVE_MESH_EDGE_FLAGS",
    "REVIVE_MESH_EXACT",
    "REVIVE_MESH_OUTPUTS_ONCE",
    "REVIVE_MESH_WAVE32",
    "REVIVE_NATIVE_AMD",
    "REVIVE_NEXTGEN_CODEGEN",
    "REVIVE_ONE_LANE_ATOMICS",
    "REVIVE_PACKED_SHIFTS",
    "REVIVE_PAIRED_SHADOWS",
    "REVIVE_PIXEL_WAVE_SKIP",
    "REVIVE_PROMOTE_BINDINGS",
    "REVIVE_PROMOTE_CBVS",
    "REVIVE_PROMOTE_SAMPLERS",
    "REVIVE_PROMOTE_SRVS",
    "REVIVE_PROMOTE_TABLE_SRVS",
    "REVIVE_PROMOTE_TABLE_UAVS",
    "REVIVE_QUAD_DERIVS",
    "REVIVE_REMATERIALIZE",
    "REVIVE_REPEATED_TESTS",
    "REVIVE_ROOT_BUDGET_GUARD",
    "REVIVE_SCHED_LOADS",
    "REVIVE_SHADER_LOOP_LIMIT",
    "REVIVE_SHADER_OPT",
    "REVIVE_SHADER_PROFILES",
    "REVIVE_SINK_INPUTS",
    "REVIVE_SKIPPED_SCALARS",
    "REVIVE_SPLIT_MAD",
    "REVIVE_STAGE_WEIGHTS",
    "REVIVE_SUN_TILE_PACK",
    "REVIVE_UNIFIED_ABI_PLANNER",
    "REVIVE_WATER_TAPS",
    "REVIVE_WAVE_FAST_SKIP",
    "REVIVE_WAVE_UNIFORM_OPT",
    "REVIVE_WIRE_SHADOWS",
    // batch B2
    "REVIVE_RQ_GUARD",
    "REVIVE_AMD_PLAIN_BRANCHES",
    "REVIVE_EXEC_CLEANUP",
    "REVIVE_CS_WAVE32",
];
