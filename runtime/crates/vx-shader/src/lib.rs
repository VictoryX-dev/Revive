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
/// independently reversible via `VICTORYX_PAIRED_SHADOWS=0` (adapted from
/// `skuza-oss/vodka` `60e4ffd`, GPL-3.0-or-later).
pub(crate) fn paired_shadows() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        !std::env::var("VICTORYX_PAIRED_SHADOWS")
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
        include_str!("emit/bitcode/opt.rs"),
        include_str!("emit/bitcode/opt/amd_branches.rs"),
        include_str!("emit/bitcode/opt/guarded.rs"),
        include_str!("emit/bitcode/opt/pressure.rs"),
        include_str!("emit/bitcode/opt/simplify.rs"),
        include_str!("emit/bitcode/opt/wide.rs"),
        include_str!("emit/bitcode/pairs.rs"),
        include_str!("emit/buffer_tests.rs"),
        include_str!("emit/by_hash.rs"),
        include_str!("emit/container.rs"),
        include_str!("emit/counted.rs"),
        include_str!("emit/dxc_opt.rs"),
        include_str!("emit/f16native.rs"),
        include_str!("emit/halves.rs"),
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
        include_str!("emit/rect.rs"),
        include_str!("emit/rayquery.rs"),
        include_str!("emit/sampler.rs"),
        include_str!("emit/shader.rs"),
        include_str!("emit/shader/nonuniform.rs"),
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

/// The switches the translation of a shader reads (`VICTORYX_...`): part of
/// what a kept translation was made with.
pub const SWITCHES: &[&str] = &[
    "VICTORYX_ABI_WIDE_LOADS",
    "VICTORYX_AMD_FAST_FP",
    "VICTORYX_BOUNDED_ROOT_BYTES",
    "VICTORYX_BUNDLE_TABLE_SRVS",
    "VICTORYX_BVH_FENCES",
    "VICTORYX_CLASSIFIER_UINT",
    "VICTORYX_COHERENT_VIEWS",
    "VICTORYX_DEFER_DISCARDS",
    "VICTORYX_DXC_OPT",
    "VICTORYX_EARLY_DEPTH_RECOVER",
    "VICTORYX_EXACT_VIEW_ID",
    "VICTORYX_F16_CARRY_FREE",
    "VICTORYX_F16_NATIVE",
    "VICTORYX_GFX_REG_OPT",
    "VICTORYX_HEAP_FIRST_LANE",
    "VICTORYX_HEAP_NONUNIFORM",
    "VICTORYX_HOST_NATIVE_F16",
    "VICTORYX_HOST_WAVE",
    "VICTORYX_INTERP_HIGH_HALF",
    "VICTORYX_JOINED_TABLES",
    "VICTORYX_JOIN_EDGES",
    "VICTORYX_LIGHTING_GATES",
    "VICTORYX_LIMIT_EXIT",
    "VICTORYX_LOOP_EXIT",
    "VICTORYX_LOOP_LIGHTING_GATES",
    "VICTORYX_LOOP_REPORT",
    "VICTORYX_MATERIAL_READS",
    "VICTORYX_MESH_EDGE_FLAGS",
    "VICTORYX_MESH_EXACT",
    "VICTORYX_NATIVE_AMD",
    "VICTORYX_NEXTGEN_CODEGEN",
    "VICTORYX_PACKED_SHIFTS",
    "VICTORYX_PAIRED_SHADOWS",
    "VICTORYX_PIXEL_WAVE_SKIP",
    "VICTORYX_PROMOTE_BINDINGS",
    "VICTORYX_PROMOTE_CBVS",
    "VICTORYX_PROMOTE_SAMPLERS",
    "VICTORYX_PROMOTE_SRVS",
    "VICTORYX_PROMOTE_TABLE_SRVS",
    "VICTORYX_PROMOTE_TABLE_UAVS",
    "VICTORYX_REMATERIALIZE",
    "VICTORYX_REPEATED_TESTS",
    "VICTORYX_ROOT_BUDGET_GUARD",
    "VICTORYX_SCHED_LOADS",
    "VICTORYX_SHADER_LOOP_LIMIT",
    "VICTORYX_SHADER_OPT",
    "VICTORYX_SHADER_PROFILES",
    "VICTORYX_SKIPPED_SCALARS",
    "VICTORYX_STAGE_WEIGHTS",
    "VICTORYX_SUN_TILE_PACK",
    "VICTORYX_UNIFIED_ABI_PLANNER",
    "VICTORYX_WATER_TAPS",
    "VICTORYX_WAVE_FAST_SKIP",
    "VICTORYX_WAVE_UNIFORM_OPT",
];

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    thread_local! {
        static SETTING: Cell<u32> = const { Cell::new(7) };
    }

    fn setting() -> u32 {
        SETTING.with(Cell::get)
    }

    #[test]
    fn translation_setting_applies_and_restores_outer_value() {
        let result = crate::with_translation_setting(&SETTING, 42, || {
            assert_eq!(setting(), 42);
            "inner"
        });
        assert_eq!(result, "inner");
        assert_eq!(setting(), 7);
    }

    #[test]
    fn translation_setting_restores_nested_scopes_in_order() {
        crate::with_translation_setting(&SETTING, 1, || {
            assert_eq!(setting(), 1);
            crate::with_translation_setting(&SETTING, 2, || assert_eq!(setting(), 2));
            assert_eq!(setting(), 1);
        });
        assert_eq!(setting(), 7);
    }

    #[test]
    fn translation_setting_is_restored_when_closure_panics() {
        let result = catch_unwind(AssertUnwindSafe(|| {
            crate::with_translation_setting(&SETTING, 9, || {
                assert_eq!(setting(), 9);
                panic!("translation panic");
            })
        }));
        assert!(result.is_err());
        assert_eq!(setting(), 7);
    }
}
