//! DXIL emission (decision 0003, step 3): a console vertex, pixel, compute
//! or mesh shader as a PC DXIL container (SM 6.6) that host D3D12 accepts.
//! Compute shaders keep the console's thread-group size; one that depends
//! on the lane layout (cross-lane operations) declares the console's wave
//! size (`WaveSize`), so the host device must support it.
//!
//! What the host binds for a translated shader ([`HostShader`]):
//!
//! * **User data** at `b0, space 0` (32-bit root constants or a constant
//!   buffer, per stage): dword `index` holds a root parameter's value, as
//!   [`UserData`] lists. A root-constant dword is the constant. A view
//!   table (CBV/SRV/UAV) is the byte offset of its list in
//!   `t<`[`SLOT_TABLES`]`>` times 8 (below); a sampler table is the byte
//!   offset of its first descriptor in its heap, the descriptor index times
//!   16 (the console's descriptor size). The code adds offsets in the
//!   console's units (32 bytes a view descriptor, 16 a sampler). The heap
//!   bases of dynamic resources are 0 and not listed.
//! * **Descriptors** through SM 6.6 `ResourceDescriptorHeap[]` and
//!   `SamplerDescriptorHeap[]`. The root signature needs
//!   `CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED` and `SAMPLER_HEAP_DIRECTLY_INDEXED`.
//!   - A view descriptor loaded through a root parameter of type `Table` is
//!     the view at the heap slot the host wrote in dword (address / 32) of
//!     the raw buffer `t<`[`SLOT_TABLES`]`>` in [`ROOT_CBV_SPACE`] (listed
//!     in [`HostShader::root_srvs`]): the stage's lists of host view slots,
//!     one per view table.
//!   - A table's constant view is no descriptor of its own: the dword of
//!     its list says where its constants lie, in the raw view of the title
//!     memory the card reads in place ([`heap_view_slot`], by offset:
//!     [`CONSTANTS_IN_HEAP`]) or at the start of a raw view the host made
//!     for them, and the scalar loads of the console code read raw bytes
//!     there.
//!   - A sampler descriptor through a table, and any descriptor through the
//!     heap itself (root types `ResourceHeap`, `SamplerHeap`: an index the
//!     program computes), is at the index the console address gives: the
//!     host heaps keep the title's order for the title's own slots. A
//!     computed view index is clamped to [`view_title_limit`], the null
//!     slot that ends the title's slots in the host heap.
//! * **Immediate samplers** as static samplers `s<n>, space 0`, `n` the
//!   position in [`HostShader::samplers`] (the console sampler words) and
//!   [`HostShader::static_samplers`] (the same decoded into a D3D12 static
//!   sampler description). Comparison sampling: an
//!   immediate sampler it uses has a comparison filter there (bit 0x80);
//!   a heap sampler it uses must be a comparison sampler on the host.
//! * **Root CBVs and root SRVs** (raw buffers) as root descriptors
//!   `b<i>` / `t<i>` in [`ROOT_CBV_SPACE`], `i` the title's root parameter
//!   index ([`HostShader::root_cbvs`], [`HostShader::root_srvs`]); the
//!   address the title sets is the buffer's.
//! * **Vertex fetch**. The title's mesh and
//!   vertex programs fetch vertices themselves with typed-format loads
//!   (`tbuffer_load_format_*`): the format (8_8_8_8 unorm, 16_16 snorm,
//!   2_10_10_10 unorm, 8_8_8_8 and 16_16_16_16 uint...) is in the
//!   instruction, so the translation reads raw bytes and converts them
//!   itself. Their descriptors are built around a root SRV (stride 1, no
//!   record limit): the host binds the root SRV `t<slot>` above with the
//!   address the title sets, nothing more. The vertex index, the stride
//!   and the attribute offset are the shader's own arithmetic on data in
//!   that buffer (per-stream headers), not descriptor fields.
//! * **Buffer views in the heap** are declared by how the shader reads
//!   them: raw (ByteAddressBuffer) for dword loads and stores, atomics and
//!   typed-format loads without an index; structured with the used-resource
//!   entry's stride when indexed; typed with four 32-bit float channels for
//!   `buffer_load_format_*` and `buffer_store_format_*`. The host's view at
//!   that index must be of that kind and start at the console descriptor's
//!   base address (raw: `R32_TYPELESS` with the raw flag), whatever kind the
//!   title's view description says. Typed-format loads from heap
//!   descriptors (1,024 world compute programs, ray-tracing material
//!   resolves) read raw views this way.
//!
//! * **Texture atomics** use a scalar integer UAV. The host binds R32_UINT
//!   for 32-bit operations and R32G32_UINT for 64-bit operations. The latter
//!   require SM 6.6 atomic support on typed and descriptor-heap resources.
//!
//! Entry points: [`translate`] (container bytes as the title passes them
//! at pipeline creation → [`HostShader`]), [`emit`] (the same with the
//! earlier stages already run). The root constants of each stage must
//! cover [`HostShader::user_data_dwords`]. Stability: these types and the
//! binding scheme are what pipeline creation builds on; changes are
//! announced.
//! * **Signatures** as the console container has them (same semantics,
//!   registers and masks), so the input layout and stage linking are the
//!   title's; pixel outputs are plain 32-bit values.
//! * **Mesh shaders** ([`HwStage::Ms`], `ms_6_6`): user data and
//!   descriptors as above (the root constants visible to the mesh stage);
//!   the pipeline is a mesh pipeline (pipeline-state stream, no input
//!   layout) with the title's pixel shader. The thread group is the
//!   console's in lanes (`[numthreads]` in the DXIL), the vertex and
//!   primitive maxima its own, triangles only, no wave size required. The
//!   console numbers groups in x only: the draw path passes the title's
//!   count as `DispatchMesh(x, 1, 1)`. Per-primitive outputs (`PSG1`) are
//!   the console's, without `SV_PrimitiveID` and `SV_CullPrimitive` (the
//!   console never exports them).
//! * **Rectangle lists** ([`rect_list_gs`], `gs_6_6`): the console draws a
//!   rectangle from three vertices; the host has no such topology. A
//!   pipeline the title makes for rectangles (topology type 19) gets a
//!   geometry shader of ours between the translated vertex and pixel
//!   shaders and draws triangle lists with the title's own vertex counts.
//!   It binds nothing.

mod abi;
mod alike;
mod bitcode;
mod bounced_light;
mod bounced_light_cards;
pub use bounced_light::{bounced_light_fix, set_bounced_light_fix};
pub use bounced_light_cards::needs_bounced_light_fix;
pub use bitcode::opt::pixel_wave_skip_enabled;
/// Typed buffer accesses run on the host GPU (normalized codes, d16 data).
#[cfg(test)]
mod buffer_tests;
pub(crate) mod by_hash;
pub use by_hash::{
    classifier_uint, code_key, code_rules_digest, profile_overrides_digest, rules_for,
    static_rules_for, with_profile_override,
};
pub mod sites;
mod container;
mod counted;
mod f16native;
#[cfg(any(feature = "host", all(test, windows)))]
pub mod host;
pub mod hlsl_aot;
pub use hlsl_aot::{
    AotHlslProgram, align_aot_signatures, translate_aot_hlsl, translate_aot_hlsl_container,
};
mod interphigh;
mod lower;
/// `REVIVE_LOOP_EXIT`'s stuck flag is each invocation's own, run on the host GPU.
#[cfg(all(test, windows))]
mod loop_exit_tests;
/// `REVIVE_QUAD_DERIVS`'s derivatives: counted, and compared bit for bit on the host GPU.
#[cfg(test)]
mod quad_derivs_tests;
/// `REVIVE_SPLIT_MAD`: which multiply-adds stay one `FMad`.
#[cfg(test)]
mod split_mad_tests;
mod made;
mod meshexact;
mod origins;
mod own_bits;
mod rect;
mod sampler;
mod shader;
mod threading;
pub mod dxc_opt;
pub use dxc_opt::{
    DxcOptCacheIdentity, DxcOptMode, dxc_opt_available, dxc_opt_cache_identity, dxc_opt_cache_key,
    dxc_opt_effective_mode, dxc_opt_enabled, dxc_opt_mode,
};
pub mod validator;
mod wave;

use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, NativeProgram, RootType};
use crate::{ShaderError, io, ir, resource, structure};

pub use f16native::{
    F16Native, f16_native, f16_native_live, f16_native_setting,
    program_lines as f16_native_programs, summary as f16_native_summary,
};
pub use interphigh::{
    InterpHigh, interp_high_half, interp_high_half_setting, summary as interp_high_half_summary,
};
pub use meshexact::{MeshExact, mesh_exact, mesh_exact_setting, summary as mesh_exact_summary};
pub use sampler::StaticSampler;
pub use lower::{
    POINT_LOADS_SWITCH, POINT_LOADS_WORDS, amd_fast_fp_override, bvh_fences_enabled,
    coherent_views_enabled, f16_carry_free, heap_first_lane_enabled, host_amd_fast_fp,
    host_amd_rdna4, host_is_amd, host_is_rdna2, host_native_amd, host_native_f16_override,
    host_nvidia, host_point_loads, host_uses_native_f16, host_uses_wave32, limit_exit,
    limit_exit_pixel, mesh_wave32_asked, mesh_wave32_override, nvidia_turing_device,
    parse_amd_fast_fp_env,
    parse_host_native_f16_env, point_loads_from, promote_bindings_enabled, rdna2_device,
    rdna4_device, repeated_tests_enabled, resolve_amd_fast_fp, resolve_host_native_f16,
    resolve_host_native_f16_device,
    resolve_host_native_f16_for, root_budget_guard, set_host_amd, set_host_amd_rdna4,
    set_host_max_wave, set_host_nvidia, set_host_point_loads, set_host_rdna2,
    set_host_uses_native_f16, skipped_scalars_enabled, with_promote_cbvs_disabled,
};
pub use rect::rect_list_gs;
pub use shader::{
    BYTES_IN_HEAP, CONSTANTS_IN_HEAP, CONSTANTS_REACH, MAX_DIRECT_SLOTS, MEMORY_FAULTS,
    MEMORY_PAGES, PROMOTED_CBV_BASE, PROMOTED_SRV_BASE, PROMOTED_TABLE_SRV_SPACE, ROOT_CBV_SPACE,
    SAMPLER_SPACE, SHIFT_PACK_SHIFT, SHIFT_STRUCTURE, SLOT_DIRECT_BASE, SLOT_FAULTS, SLOT_MEMORY,
    SLOT_SHIFTS, SLOT_STRIDES, SLOT_STRIDES_COUNT, SLOT_TABLES, TABLE_SLOT_MASK, USER_DATA_SPACE,
    USER_GROUP_BASE, USER_MEMORY_BASE, USER_PROMOTED_SRV_SHIFTS, USER_QUAD_MASK, USER_VIEW_ADDRESS,
    USER_VIEW_BIAS, USER_ZERO, VIEW_CONSTANT, VIEW_INTEGER, VIEW_SIGNED, VIEW_STRIDE_BITS,
    heap_view_slot, is_direct_constant_slot, set_view_heap_limit, set_view_title_limit,
    view_heap_limit, view_title_limit,
};
pub use shader::{LOOP_REPORT_ENTRIES, loop_report_read, loop_report_slot};

/// The loop limit without an override: 2^20.
pub const DEFAULT_LOOP_LIMIT: u32 = lower::LOOP_LIMIT;

/// The iteration count after which a translated loop is left, per lane and
/// per entry into the loop: [`DEFAULT_LOOP_LIMIT`].
///
/// With the `diagnostics` feature, `REVIVE_SHADER_LOOP_LIMIT` (decimal or
/// `0x` hex, at least 1) sets it instead. A loop that hits the limit in
/// every lane of a full-screen pass still runs for seconds (2^20 times a
/// 4K screen is about 10^13 iterations); a much lower limit shows whether
/// such loops are what makes a frame slow. The value is part of the
/// translation, so the shader cache must key on it (`vx-gpu`'s does).
pub fn loop_limit() -> u32 {
    static LIMIT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        if cfg!(feature = "diagnostics") {
            parse_loop_limit(std::env::var("REVIVE_SHADER_LOOP_LIMIT").ok().as_deref())
        } else {
            lower::LOOP_LIMIT
        }
    })
}

/// Whether a lane stopped by the iteration limit ([`loop_limit`]) says so:
/// with the `diagnostics` feature and `REVIVE_LOOP_REPORT` set (not `0`),
/// the back edge that stops it stores the program's hash and the loop
/// header's console offset into the host's report buffer
/// ([`loop_report_slot`], `shader::Shader::report_loop`), and the host says
/// each loop once (`vx-gpu`'s `loopreport`). So one run names every
/// program whose loop ends at the limit and not by its own test: a
/// translation that does not end (a value two host waves do not share), or
/// a count read from data the host has not got. The store changes the
/// translation, so the switch is part of the shader cache's key
/// ([`crate::SWITCHES`]); a pixel program with it writes a view, which the
/// card may run without early depth tests.
pub fn loop_report() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(feature = "diagnostics") && std::env::var_os("REVIVE_LOOP_REPORT").is_some_and(|v| v != "0")
    })
}

/// Whether this process runs under Wine (ntdll exports `wine_get_version`), as `vx-gpu`'s
/// `host::on_wine` tells: the default of the translator switches measured on Windows only.
pub fn on_wine() -> bool {
    static WINE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WINE.get_or_init(|| {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
            // SAFETY: plain lookups in ntdll, always loaded.
            unsafe {
                let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
                !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
            }
        }
        #[cfg(not(windows))]
        {
            false
        }
    })
}

/// A translator switch that is on by default on Windows and off under Wine (vkd3d-proton):
/// `1` turns it on, `0` off, anything else (or unset) leaves the default.
fn windows_switch(name: &str) -> bool {
    match std::env::var(name).ok().as_deref().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => !on_wine(),
    }
}

/// `REVIVE_LOOP_EXIT`: a loop whose back edge is a block of its own (a latch reached from one
/// branch whose other side leaves the loop) meets its iteration limit ([`loop_limit`]) in that
/// branch and leaves through the loop's own exit, as a loop whose branch goes straight back
/// already does, instead of returning from the program at the latch. That return inside each
/// loop made AMD's compiler keep the values of the whole program live through its loops
/// (CS_Gather_Classified_19: 256 VGPRs and spills, 144 without). A lane stopped by the limit
/// then goes on after the loop (a pixel lane is no longer discarded there), and from then on
/// every such loop it runs leaves at its next latch: otherwise a stuck inner loop starts over
/// on each pass of the loop around it and runs to its limit again (the limits multiply, a
/// likely cause of a GPU hang seen with the switch on). On by default on
/// Windows (measured on an RX 7900 XT), off under Wine (never measured under vkd3d-proton);
/// `0` / `1` say otherwise. Part of the translation: the shader cache keys on it
/// ([`crate::SWITCHES`], and its value as this host takes it). Ported from cool_fox 6becc5fc2.
pub fn loop_exit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| windows_switch("REVIVE_LOOP_EXIT"))
}

/// `REVIVE_JOIN_EDGES`: empty edge blocks are left out of the module
/// ([`bitcode::Module::skip_empty_edges`]), so that a loop whose exits all lead to one join
/// has one exit block, as DXC's code has, not one empty block per exit, which the AMD
/// compiler joined behind per-lane flags (CS 8cb27ccf 144 -> 72 VGPRs, 57724872 96 -> 45).
/// Exact: no instruction moves. On by default on Windows (measured on an RX 7900 XT), off
/// under Wine (never measured under vkd3d-proton); `0` / `1` say otherwise. Part of the
/// translation: the shader cache keys on it ([`crate::SWITCHES`], and its value as this host
/// takes it). Ported from cool_fox 1e316adbe.
pub fn join_edges() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| windows_switch("REVIVE_JOIN_EDGES"))
}

/// Use the host's float multiply for `v_mul_legacy_f32` when operands are finite
/// and the program has no float class check (stripped by default on AMD hosts).
pub(crate) const FAST_MUL_LEGACY: u32 = bitcode::opt::FAST_MUL_LEGACY;

/// Whether an AMD host uses NaN/Inf-safe fast float math (`FAST_FP` with `0x19`
/// = `UnsafeAlgebra | nsz | arcp` instead of `0x1f`, and `FAST_MUL_LEGACY` off;
/// `REVIVE_AMD_FAST_FP=1` restores full `0x1f` + `FAST_MUL_LEGACY`). With
/// `nnan`/`ninf` (`0x02 | 0x04`) and `FAST_MUL_LEGACY`, `amdxc64.dll` optimized
/// away NaN/Inf guards and turned `0 * Inf` into NaN, producing solid black
/// shadow patches in shaded areas on RX 6000/7000/9000 cards.
/// Ported from `VGLALALA/vodka-rdna` `72a4ee1e` (GPL-3.0-or-later).
pub fn amd_strict_fp() -> bool {
    #[cfg(test)]
    if let Some(on) = lower::TEST_AMD_FAST_FP.get() {
        return lower::host_is_amd() && !on;
    }
    static KEEP_FAST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    lower::host_is_amd()
        && !*KEEP_FAST.get_or_init(|| lower::amd_fast_fp_override() == Some(true))
}

/// The clean-up passes that run over a translated program before it is
/// written (`bitcode::opt`): a set of that module's pass bits. Every pass
/// is exact, so the switch is for telling a translator fault from a
/// clean-up fault, and for measuring what the clean-up is worth.
/// `REVIVE_SHADER_OPT`:
/// - unset: every pass. On AMD hosts `FAST_FP` and `FAST_MUL_LEGACY` are left
///   out (exact float math) unless `REVIVE_AMD_FAST_FP=1`, which restores full
///   `0x1f` + `FAST_MUL_LEGACY`.
/// - `0`: none (the module as the lowering made it).
/// - a number (decimal or `0x` hex): those passes; 1 dead code, 2 constants
///   and identities, 4 one instruction for one value, 8 what a branch taken
///   says about its condition, 16 one read for one place within a block,
///   32 a first-lane read of two host waves without the round that asks
///   which half has a lane (where every lane has one).
///   64 one read for one place of a buffer the program cannot change,
///   over the blocks above it, 128 a block with nothing in it but a jump
///   left out, in compute programs, 256 that in programs of every stage
///   too (not part of the default), 512 a join inside a loop that a
///   branch's region is entered by from the side copied into each block
///   that branches to it (`1279`: the default without it; `1151`: without
///   it and 128), 1024 loop-invariant work moved to the loop's preheader
///   (until this bit it ran with 64; `767`: the default without it), 2048
///   selective fast-FP (`FAST_FP`), 4096 structured fast-skip guards (`GUARDS`),
///   8192 `FAST_MUL_LEGACY` (host plain multiply for `v_mul_legacy_f32`).
///
/// Part of the translation: the shader cache keys on it (`vx-gpu`'s
/// does).
pub fn shader_opt() -> u32 {
    static EXPLICIT: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    let explicit = *EXPLICIT.get_or_init(|| {
        parse_explicit_shader_opt(std::env::var("REVIVE_SHADER_OPT").ok().as_deref())
    });
    match explicit {
        Some(n) => n & bitcode::opt::KNOWN,
        None => {
            static AMD_ENV: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
            let env_override = {
                #[cfg(test)]
                {
                    lower::TEST_AMD_FAST_FP
                        .get()
                        .or_else(|| *AMD_ENV.get_or_init(lower::amd_fast_fp_override))
                }
                #[cfg(not(test))]
                {
                    *AMD_ENV.get_or_init(lower::amd_fast_fp_override)
                }
            };
            let mut passes = bitcode::opt::ALL;
            match env_override {
                Some(true) => passes |= bitcode::opt::FAST_FP | FAST_MUL_LEGACY,
                Some(false) => {}
                // Unasked, no fast-math on any card ([`bitcode::opt::ALL`] has
                // neither bit): exact float rules, as the console computes.
                // (Before: safe fast-FP `0x19` on AMD.)
                None => {}
            }
            passes
        }
    }
}

/// Whether pixel-shader discard calls are deferred to a unified exit block.
/// This is an opt-in workaround for an AMD RDNA 2 DXIL compiler miscompile;
/// it leaves translations unchanged unless REVIVE_DEFER_DISCARDS=1.
pub fn defer_pixel_discards() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("REVIVE_DEFER_DISCARDS").is_ok_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "on"
            )
        })
    })
}

thread_local! {
    /// See [`with_exact_opt`]: this thread's choice over `REVIVE_EXACT_OPT`, if any.
    static EXACT_OPT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `REVIVE_EXACT_OPT`: the translator's exact rewrites of the `perf/translator-exact` work
/// (each one gives the same bits as the translation without it for every input). On unless
/// the switch is `0` (or `off` / `false`), which leaves every one of them out and gives the
/// DXIL of the translator before them, byte for byte: the way to tell whether one of them is
/// at fault, and the baseline the differential GPU test (`tests/gpu_diff.rs`) runs each
/// rewrite against. Part of the translation: the shader cache keys on it
/// ([`crate::SWITCHES`], and its value as this host takes it). A thread inside
/// [`with_exact_opt`] takes that choice instead.
pub fn exact_opt() -> bool {
    if let Some(on) = EXACT_OPT.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_exact_opt(std::env::var("REVIVE_EXACT_OPT").ok().as_deref()))
}

/// Runs `f` with [`exact_opt`] as `on` on this thread, whatever `REVIVE_EXACT_OPT` says:
/// so one process translates a program both ways (the differential GPU test), without the
/// environment, which a process reads once.
pub fn with_exact_opt<R>(on: bool, f: impl FnOnce() -> R) -> R {
    crate::with_translation_setting(&EXACT_OPT, Some(on), f)
}

thread_local! {
    /// See [`with_mesh_outputs_once`]: this thread's choice over `REVIVE_MESH_OUTPUTS_ONCE`,
    /// if any.
    static MESH_OUTPUTS_ONCE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `REVIVE_MESH_OUTPUTS_ONCE`: a mesh program writes each of its outputs in one place
/// (`bitcode/mesh_once.rs`, which says why and when a program is left as it is). AMD's
/// compiler keeps an output written in several places in the group's memory and one written
/// once in the lane's registers, which lets an RDNA card run more waves of the program at a
/// time; the outputs are the same bit for bit. On unless the switch is off ([`on_unless_off`]),
/// on an AMD card only ([`host_is_amd`]): `0` leaves every mesh program as the lowering made it,
/// and `here` turns the pass on for any card, to look at the picture. Part of the
/// translation: the shader cache keys on the switch ([`crate::SWITCHES`]) and on the card
/// being AMD's. A thread inside [`with_mesh_outputs_once`] takes that choice instead.
/// Ported from Xiaohu (GPL-3.0-or-later): cokko22's find, gamingwithhomie's pass.
pub fn mesh_outputs_once() -> bool {
    if let Some(on) = MESH_OUTPUTS_ONCE.get() {
        return on;
    }
    static ASKED: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();
    let asked = *ASKED
        .get_or_init(|| parse_mesh_outputs_once(std::env::var("REVIVE_MESH_OUTPUTS_ONCE").ok().as_deref()));
    mesh_outputs_once_on(asked, host_is_amd())
}

/// [`mesh_outputs_once`] for what the switch says ([`parse_mesh_outputs_once`]) on a card that
/// is AMD's or not.
fn mesh_outputs_once_on((on, here): (bool, bool), amd: bool) -> bool {
    on && (here || amd)
}

/// Runs `f` with [`mesh_outputs_once`] as `on` on this thread, whatever
/// `REVIVE_MESH_OUTPUTS_ONCE` and the card say: so one process translates a mesh program
/// both ways (to compare them), without the environment, which a process reads once.
pub fn with_mesh_outputs_once<R>(on: bool, f: impl FnOnce() -> R) -> R {
    crate::with_translation_setting(&MESH_OUTPUTS_ONCE, Some(on), f)
}

/// The mesh programs of this process's translations that [`mesh_outputs_once`] changed, and
/// the output writes it took out of them.
pub fn mesh_outputs_once_summary() -> (u64, u64) {
    shader::mesh_once_counts()
}

/// The handles the last translation finished on this thread made of the tables' list words
/// ([`SLOT_TABLES`]), taken (the next call gives those of the next one): the table's root
/// parameter, the entry ([`EVERY_ENTRY`]: one the code computes) and the handle's DXIL
/// resource properties (`(11, 0)`: a raw view, which may also take the word as bytes in the
/// heap view, [`BYTES_IN_HEAP`]). [`HostShader`] says which entries are taken as a slot alone
/// ([`HostShader::slot_views`]) but not as what: a host that binds a translation without the
/// title's descriptors (the differential GPU test) must put a view of that kind at each such
/// slot, since a view of another kind there is undefined (an RDNA card may fault on it). Not
/// part of the translation.
pub fn take_last_heap_kinds() -> Vec<(u8, u32, (u32, u32))> {
    lower::HEAP_KINDS.take()
}

/// Runs `f` (translations) with every handle whose view heap slot the program computes from
/// its data ([`HEAP_PICKED`]) reading slot [`pinned_heap_pick_slot`]`(base, props)` instead:
/// one slot per kind of view. For a test that runs a translation on made-up inputs only
/// (the differential GPU test): a slot computed from made-up data may be any of the title's,
/// and a host can put only one view in each, while the program may take views of several
/// kinds that way. What the program computes of the slot is then left out; everything else
/// is translated as without it. Never set by the runtime, so no part of the shader cache's key.
pub fn with_pinned_heap_picks<R>(base: u32, f: impl FnOnce() -> R) -> R {
    crate::with_translation_setting(&lower::PINNED_PICKS, Some(base), f)
}

/// Runs `f` (translations) with no `WaveSize` declared in what it makes, the code itself
/// unchanged. For a test on a device whose waves are of another size only (WARP: 4 lanes),
/// which refuses a pipeline that declares one: the program then runs, its cross-lane
/// results those of the device's waves, not the console's. Two translations compared there
/// differ only where their own code does. Never set by the runtime, so no part of the
/// shader cache's key.
pub fn with_undeclared_wave_size<R>(f: impl FnOnce() -> R) -> R {
    crate::with_translation_setting(&shader::UNDECLARED_WAVE, true, f)
}

/// Slots [`with_pinned_heap_picks`] may pin past its base.
pub const PINNED_PICK_SPAN: u32 = 64 << 12;

/// The slot a handle with DXIL resource properties `props` reads inside
/// [`with_pinned_heap_picks`]`(base, ..)`: one for each resource kind (`props.0`'s low byte),
/// shader view or UAV (bit 12) and channel type and count or structure stride (`props.1`'s
/// low 12 bits), below `base +` [`PINNED_PICK_SPAN`]. Other bits of `props.0` (coherence)
/// share the slot: one view serves both.
pub fn pinned_heap_pick_slot(base: u32, props: (u32, u32)) -> u32 {
    let kind = (props.0 & 0xff).min(31) | ((props.0 >> 12) & 1) << 5;
    base + (kind << 12) + (props.1 & 0xfff)
}

/// `REVIVE_EXACT_OPT`'s value: on unless it says `0`, `off`, `false` or `no` (any case).
/// An unreadable value keeps the default rather than turning rewrites off by accident.
fn parse_exact_opt(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// A switch whose default is on, as `vx-core`'s `switch::on_unless_off` reads one: on when
/// unset, off for `0`, `off`, `false`, `no` and an empty value, on for anything else (any case,
/// whitespace around it ignored, which cmd keeps: `set X=0 && ...` stores `"0 "`).
fn on_unless_off(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "" | "0" | "off" | "false" | "no"))
}

/// `REVIVE_MESH_OUTPUTS_ONCE`'s value: whether it is on ([`on_unless_off`]), and whether it
/// says `here` (on for every card, not AMD's alone).
fn parse_mesh_outputs_once(value: Option<&str>) -> (bool, bool) {
    (on_unless_off(value), value.is_some_and(|v| v.trim().eq_ignore_ascii_case("here")))
}

/// `REVIVE_SHADER_OPT`'s explicit bitmask, if set and parseable.
fn parse_explicit_shader_opt(value: Option<&str>) -> Option<u32> {
    value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        })
}

/// `REVIVE_SHADER_LOOP_LIMIT`'s value; the default when it is unset,
/// unreadable or 0.
fn parse_loop_limit(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    match parsed {
        Some(n) if n > 0 => n,
        _ => lower::LOOP_LIMIT,
    }
}

/// The digest D3D12 checks in a DXBC container's header (bytes 4..20): the
/// hash of the container's bytes from 20 on, as translations carry it
/// (`container::hash`). For containers made elsewhere (shader replacement).
pub fn container_digest(container: &[u8]) -> [u8; 16] {
    container::hash(container.get(20..).unwrap_or_default())
}

/// A translated shader and what the host binds for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostShader {
    pub stage: HwStage,
    /// The DXIL container, hashed as D3D12 expects.
    pub dxil: Vec<u8>,
    /// The user-data dwords the shader reads.
    pub user_data: Vec<UserData>,
    /// Immediate samplers: the four sampler words of `s<n>`.
    pub samplers: Vec<[u32; 4]>,
    /// The same samplers decoded, `s<n>` at position n: the static sampler
    /// descriptions the host's root signature declares.
    pub static_samplers: Vec<StaticSampler>,
    /// Root CBVs the shader reads: root parameter indices, each bound as
    /// `b<index>` in [`ROOT_CBV_SPACE`].
    pub root_cbvs: Vec<u8>,
    /// Root SRVs (raw buffers) the shader reads: `t<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_srvs: Vec<u8>,
    /// Root UAVs (raw buffers) the shader reads or writes: `u<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_uavs: Vec<u8>,
    /// Heap descriptors that can be selected from root state at bind time.
    pub root_indexed_views: Vec<crate::resource::RootIndexedView>,
    /// Table descriptors (root parameter, dword in the table), in order,
    /// whose buffer the shader moves sixteen bits a channel through as
    /// unsigned integers, through an unsigned handle: every access through
    /// the place is a d16
    /// typed access (`buffer_load_format_d16_*`, `buffer_store_format_d16_*`)
    /// or a format load whose result the code reads only as halves, and the
    /// program picks nothing from that table at run time. On the console
    /// those 16 bits move as they are through a 16-bit integer view (the
    /// title's `R16G16B16A16_UINT` and `R16_UINT` buffers) and a 16-bit
    /// float one alike; an unsigned view carries them unchanged, and the
    /// host shows a 16-bit float or signed buffer view at these places as
    /// the unsigned format of the same layout.
    pub half_views: Vec<(u8, u32)>,
    /// The accesses lowered so, for the log.
    pub half_accesses: u32,
    /// A console wave64 compute program run as two host waves of 32 that meet at a group
    /// barrier around its LDS accesses (`lower::Lower::split_lds`): the meetings made, and
    /// those left out where no LDS write can lie since the halves last met
    /// (`lower::lds_left_out`). Zero for every other program.
    pub lds_meetings: [u32; 2],
    /// The tables' constant views the program reads, each one it loads from
    /// a fixed place in a table ([`SLOT_TABLES`]): root parameter, dword of
    /// the view in its table, the end of the bytes it reads there at
    /// offsets fixed in its code, and the number of its reads at offsets
    /// the code computes. For the host's diagnostics: the reads past a
    /// view's size.
    pub constant_reads: Vec<(u8, u32, u32, u32)>,
    /// The table entries (root parameter, entry) whose dword the program
    /// takes as a view's heap slot alone: it reads the view's descriptor as
    /// numbers (its size), or reads or writes the view through a handle that
    /// is no raw shader view's. With
    /// [`EVERY_ENTRY`] for the entry: any entry of the table (it reaches
    /// the table for such a use at a place its code does not fix). At
    /// every other entry the host may name a buffer view's bytes where they
    /// lie in place of a view ([`BYTES_IN_HEAP`]): the program makes only
    /// raw handles of it, which take the dword either way, or none.
    pub slot_views: Vec<(u8, u32)>,
    /// The tables' constant views the program reads through a root SRV of
    /// their own ([`SLOT_DIRECT_BASE`]), not through the lists.
    /// Ported from `larpcity/larp#3458` (GPL-3.0-or-later).
    pub direct_constants: Vec<DirectConstant>,
    /// Static table-bound constant buffers promoted to native root CBVs
    /// (`b<b_reg>` in [`ROOT_CBV_SPACE`]): `(b_reg, table_root_slot, table_entry_index)`.
    pub promoted_cbvs: Vec<(u8, u8, u32)>,
    /// Static read-only constant-offset table buffer SRVs promoted to native root
    /// SRVs (`t<t_reg>` in [`ROOT_CBV_SPACE`]):
    /// `(t_reg, table_root_slot, table_entry_index, max_bytes)`.
    pub promoted_srvs: Vec<(u8, u8, u32, u32)>,
    /// Static read-only table SRVs (dynamic-offset raw buffers and textures/typed buffers)
    /// promoted to 1-DWORD native root descriptor tables (`t<t_reg>` in
    /// [`PROMOTED_TABLE_SRV_SPACE`]):
    /// `(t_reg, table_root_slot, table_entry_index, dxil_shape)` where `dxil_shape` is
    /// `1,2,4,5,6,7,10,11` with bit `0x80` set for unsigned-integer typed views.
    pub promoted_table_srvs: Vec<(u8, u8, u32, u8)>,
    /// How many of [`Self::promoted_table_srvs`], counted from its end, share
    /// one root descriptor table (a *bundle*, `REVIVE_BUNDLE_TABLE_SRVS`).
    pub promoted_bundle: u8,
    /// Sampler tables bound as root descriptor tables (`s<s_reg>..` in
    /// [`PROMOTED_TABLE_SRV_SPACE`], `REVIVE_PROMOTE_SAMPLERS`):
    /// `(first_s_reg, table_root_slot, first_entry, count)`.
    pub promoted_samplers: Vec<(u8, u8, u32, u8)>,
    /// Static table UAVs promoted to a 1-DWORD root descriptor table
    /// (`u<u_reg>` in [`PROMOTED_TABLE_SRV_SPACE`], `REVIVE_PROMOTE_TABLE_UAVS`):
    /// `(u_reg, table_root_slot, table_entry_index, dxil_shape)`.
    pub promoted_table_uavs: Vec<(u8, u8, u32, u8)>,
    /// Number of planned raw table SRVs (`t0..t(base-1)`) ahead of any promoted
    /// raw table UAVs in `USER_PROMOTED_SRV_SHIFTS`.
    pub raw_uav_shift_base: u8,
    /// True when non-heap [`SLOT_TABLES`] words pack `(shift >> 2)` in bits
    /// `28..29` (`SHIFT_PACK_SHIFT`).
    pub packed_shifts: bool,
}

/// A table's constant view the shader reads only at offsets fixed in its
/// code, from one fixed place in its table: as root SRV `t<root_slot>` in
/// [`ROOT_CBV_SPACE`] (no bounds), which the host binds at the view's
/// constants with at least `end` bytes readable there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectConstant {
    /// [`SLOT_DIRECT_BASE`] + k.
    pub root_slot: u8,
    /// The table's root parameter.
    pub table_param: u8,
    /// The view's entry in the table (its byte offset over 32).
    pub entry: u32,
    /// The end of the bytes the shader reads (1..=65536).
    pub end: u32,
}

/// The entry of [`HostShader::slot_views`] that stands for every entry of
/// its table.
pub const EVERY_ENTRY: u32 = u32::MAX;

/// The root parameter [`take_last_heap_kinds`] names for a handle whose view heap slot the
/// program computes from its data (root type `ResourceHeap`), with [`EVERY_ENTRY`]: it may be
/// any slot of the title's, up to the null slot at their end. No root parameter has this
/// index (a root signature holds at most 64 parameters).
pub const HEAP_PICKED: u8 = u8::MAX;

/// The most DWORDs a D3D12 root signature holds.
pub const ROOT_SIGNATURE_DWORDS: u32 = 64;

/// The most root-signature DWORDs one stage's parameters may take while it
/// carries promoted bindings (`REVIVE_ROOT_BUDGET_GUARD`).
pub fn stage_root_cap(stage: HwStage) -> u32 {
    match stage {
        HwStage::Cs => ROOT_SIGNATURE_DWORDS,
        HwStage::Ps => 36,
        _ => 28,
    }
}

/// The root-signature DWORDs of one stage's parameters as `vx-gpu`
/// declares them (`pipeline/host.rs`).
pub fn root_dwords_of(
    user_dwords: u32,
    root_cbvs: &[u8],
    root_srvs: &[u8],
    root_uavs: &[u8],
    tables: u32,
) -> u32 {
    let srvs: u32 = root_srvs
        .iter()
        .map(|&s| if s == SLOT_TABLES { 1 } else { 2 })
        .sum();
    let uavs: u32 = root_uavs.iter().map(|&s| if s < 64 { 1 } else { 2 }).sum();
    user_dwords + 2 * root_cbvs.len() as u32 + srvs + uavs + tables
}

/// How many of `n` promoted table SRVs a bundle of `bundle` holds.
pub fn bundle_len(n: usize, bundle: u8) -> usize {
    let b = usize::from(bundle).min(n);
    if b >= 2 { b } else { 0 }
}

/// The root descriptor tables the promoted bindings take, a DWORD each.
pub fn promoted_tables_of(table_srvs: usize, bundle: u8, samplers: usize, table_uavs: usize) -> u32 {
    let bundled = bundle_len(table_srvs, bundle);
    (table_srvs - bundled + usize::from(bundled != 0) + samplers + usize::from(table_uavs != 0))
        as u32
}

impl HostShader {
    /// Size of the user-data buffer the shader declares, in dwords (a
    /// multiple of 4; 0 when it reads none). Root constants must cover it.
    pub fn user_data_dwords(&self) -> u32 {
        let n = self
            .user_data
            .iter()
            .map(|u| u.index + 1)
            .max()
            .unwrap_or(0);
        n.next_multiple_of(4)
    }

    /// The root-signature DWORDs this stage's parameters take ([`root_dwords_of`]).
    pub fn root_dwords(&self) -> u32 {
        root_dwords_of(
            self.user_data_dwords(),
            &self.root_cbvs,
            &self.root_srvs,
            &self.root_uavs,
            promoted_tables_of(
                self.promoted_table_srvs.len(),
                self.promoted_bundle,
                self.promoted_samplers.len(),
                self.promoted_table_uavs.len(),
            ),
        )
    }

    /// The entries of [`Self::promoted_table_srvs`] that have a root
    /// descriptor table each, and those of the bundle ([`Self::promoted_bundle`]).
    pub fn table_srv_split(&self) -> (&[(u8, u8, u32, u8)], &[(u8, u8, u32, u8)]) {
        let n = self.promoted_table_srvs.len();
        let bundled = bundle_len(n, self.promoted_bundle);
        self.promoted_table_srvs.split_at(n - bundled)
    }

    /// The bundle's range: its first register and its descriptor count.
    pub fn bundle_range(&self) -> Option<(u8, u8)> {
        let (_, bundled) = self.table_srv_split();
        let (first, last) = (bundled.first()?.0, bundled.last()?.0);
        Some((first, last.checked_sub(first)?.checked_add(1)?))
    }

    /// Whether any binding of the stage was promoted out of its tables.
    pub fn has_promotions(&self) -> bool {
        !(self.promoted_cbvs.is_empty()
            && self.promoted_srvs.is_empty()
            && self.promoted_table_srvs.is_empty()
            && self.promoted_samplers.is_empty()
            && self.promoted_table_uavs.is_empty())
    }
}

/// One dword of user data and the root parameter that fills it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserData {
    /// Dword in the user-data buffer (the console's user-data index).
    pub index: u32,
    /// Root parameter index in the title's root signature.
    pub slot: u8,
    /// `Constants` or `Table` (see the module notes for the value).
    pub root: RootType,
    /// Dword within the parameter.
    pub dword: u32,
}

/// Translates the vertex, pixel, compute or mesh program of a console
/// shader container.
pub fn translate(container: &[u8]) -> Result<HostShader, ShaderError> {
    let first = translate_for_host(container);
    // A host whose widest waves are 64 lanes (AMD RDNA) runs waves of 32 too: a program
    // that does not translate for 64 lanes is translated once more with the forms for 32
    // lanes, the ones tested on NVIDIA. Every program that translates stays as it was.
    if matches!(first, Err(ShaderError::Unsupported { .. })) && lower::host_runs_wave64() && !host_uses_wave32() {
        if let Ok(shader) = lower::with_forced_wave32(|| translate_for_host(container)) {
            return Ok(shader);
        }
    }
    first
}

/// [`translate`] with the forms of the host's wave size (or those [`lower::with_forced_wave32`]
/// asks for).
fn translate_for_host(container: &[u8]) -> Result<HostShader, ShaderError> {
    let _zone = vx_tracy::zone!("shader: translate");
    let c = Container::parse(container)?;
    let native = translated_program(&c)?;
    let p = crate::spill::build(&native)?;
    // Host ray queries in place of listed structure walks ([`sites`]); as before if that
    // form does not translate.
    if let Some(q) = sites::substituted(&c, &native, &p) {
        match translate_built(&c, &native, &q) {
            Ok(shader) => return Ok(shader),
            Err(e) => sites::note(by_hash::hash(&c), &format!("translated with its walks: {e}")),
        }
    }
    translate_built(&c, &native, &p)
}

/// [`translate`] of a pixel program's container, as the variant that takes the
/// quad sample mask: the program begins by killing every pixel whose bit of the
/// [`USER_QUAD_MASK`] dword is clear, and is depth-tested after it runs
/// (`lower::with_quad_mask`). Programs of other stages translate as by [`translate`].
pub fn translate_quad_masked(container: &[u8]) -> Result<HostShader, ShaderError> {
    lower::with_quad_mask(|| translate(container))
}

/// [`translate`] with every table's constant view read through the lists
/// ([`SLOT_TABLES`]), none through a root SRV of its own: no
/// [`HostShader::direct_constants`]. The interface a replacement written for
/// the translation's (`vx-gpu`'s `shader_replace`) reads its views by.
pub fn translate_with_lists(container: &[u8]) -> Result<HostShader, ShaderError> {
    with_list_bindings(|| translate(container))
}

/// Use the same binding layout when emitting a linked variant as in
/// [`translate_with_lists`]. Both settings are scoped to this translation.
pub fn with_list_bindings<R>(emit: impl FnOnce() -> R) -> R {
    lower::with_lists(|| lower::with_promote_cbvs_disabled(emit))
}

/// A pixel variant paired only with a reduced mesh output signature.
/// Preserve the normal and quad variants' original interpolation and ABI.
pub fn link_pixel(original: &[u8], quad: bool, lean: bool) -> Result<HostShader, ShaderError> {
    lower::with_linked_pixel(|| {
        let emit = || {
            if quad {
                translate_quad_masked(original)
            } else {
                translate(original)
            }
        };
        if lean {
            with_promote_cbvs_disabled(emit)
        } else {
            emit()
        }
    })
}

/// Oversized mesh stages cache a depth-only form. A color pipeline must
/// link these against its actual pixel signature before PSO creation. Keep
/// the same root ABI and never infer reachability from a shader hash.
pub fn link_mesh(
    original: &[u8],
    cached: &[u8],
    pixel: &[u8],
    lean: bool,
) -> Result<Option<HostShader>, ShaderError> {
    mesh_link(original, cached, pixel)?.map(|link| link.emit(lean, true)).transpose()
}

/// The only inputs consumed by the linker. The pixel program body and
/// unrelated container metadata must never influence the linked mesh.
pub struct MeshLink<'a> {
    original: &'a [u8],
    pixel_inputs: Option<&'a [u8]>,
}

/// Skip full signatures before examining the pixel stage, including on
/// cache hits. Borrow the exact ISG1 part, preserving component usage masks.
pub fn mesh_link<'a>(
    original: &'a [u8],
    cached: &[u8],
    pixel: &'a [u8],
) -> Result<Option<MeshLink<'a>>, ShaderError> {
    let element_count = |bytes: &[u8]| -> Result<u32, ShaderError> {
        let c = Container::parse(bytes)?;
        c.part(FourCC::OSG1)
            .map_or(Ok(0), |part| crate::dxbc::u32_at(part.data, 0))
    };
    if element_count(original)? <= element_count(cached)? {
        return Ok(None);
    }
    let ps = Container::parse(pixel)?;
    Ok(Some(MeshLink {
        original,
        pixel_inputs: ps.part(FourCC::ISG1).map(|p| p.data),
    }))
}

impl MeshLink<'_> {
    /// Distinguish an absent part from a malformed, empty one.
    pub fn pixel_inputs(&self) -> Option<&[u8]> {
        self.pixel_inputs
    }

    fn inputs(&self, relink_pixel: bool) -> Result<Vec<container::SigElement>, ShaderError> {
        // Only link_pixel narrows the consumer to what it reads. Unmodified
        // DXC replacements and generated pixel shaders retain every declared
        // component, even for semantics the optimizer left entirely unused.
        let mask_offset = if relink_pixel { 25 } else { 24 };
        let mut inputs = Vec::new();
        if let Some(data) = self.pixel_inputs {
            inputs = signature(data)?;
            let base = crate::dxbc::u32_at(data, 4)? as usize;
            for (i, input) in inputs.iter_mut().enumerate() {
                input.usage = data
                    .get(base + 32 * i + mask_offset)
                    .ok_or(ShaderError::Malformed("missing pixel component mask"))?
                    >> input.col;
            }
        }
        Ok(inputs)
    }

    /// Translate with the original binding layout. Only pass true when the
    /// paired pixel stage is also re-emitted by [`link_pixel`].
    pub fn emit(&self, lean: bool, relink_pixel: bool) -> Result<HostShader, ShaderError> {
        let inputs = self.inputs(relink_pixel)?;
        lower::with_mesh_inputs(inputs, || {
            let emit = || translate(self.original);
            if lean {
                with_promote_cbvs_disabled(emit)
            } else {
                emit()
            }
        })
    }
}

#[test]
fn unchanged_pixel_stages_keep_their_declared_components() {
    let element = |index, col, cols, usage| container::SigElement {
        name: "COLOR".into(), index, kind: 0, comp: 9, interp: 0,
        row: Some(index), col, cols, usage, half: false,
    };
    let data = container::signature(&[element(0, 0, 4, 1), element(1, 2, 2, 0)], true);
    let link = MeshLink { original: &[], pixel_inputs: Some(&data) };
    let masks = |relink| link.inputs(relink).unwrap().iter().map(|e| e.usage).collect::<Vec<_>>();
    assert_eq!(masks(true), [1, 0]);
    assert_eq!(masks(false), [15, 3]);
}

/// The pixel stage of the quad mask variant of a pipeline that has none (depth or
/// stencil only): it reads the position the first stage writes (`first`, its
/// translation's container, at the same row of its signature), kills the pixels
/// whose bit of the [`USER_QUAD_MASK`] dword is clear and writes no target.
pub fn quad_mask_ps(first: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(first)?;
    let outputs = match c.part(FourCC::OSG1) {
        Some(part) => signature(part.data)?,
        None => Vec::new(),
    };
    let mut position = outputs
        .into_iter()
        .find(|e| e.kind == 3)
        .ok_or(ShaderError::Malformed("a first stage that writes no position"))?;
    position.interp = 4;
    position.usage = 0;
    let mut s = shader::Shader::new(true);
    s.inputs = vec![position];
    let b = s.entry;
    let h = s.user_data_handle();
    s.user_data = 1;
    let row = s.m.i32(0);
    let r = s.op(b, "cbufferLoadLegacy.i32", bitcode::Attr::ReadOnly, s.t.cbuf_ret, 59, &[h, row]);
    let mask = s.m.extract(b, r, 0);
    s.kill_by_quad_mask(b, 0, mask);
    s.m.terminate(b, bitcode::Term::Ret);
    Ok(HostShader {
        stage: HwStage::Ps,
        dxil: s.finish(),
        user_data: vec![UserData { index: 0, slot: 0, root: RootType::Other(USER_QUAD_MASK), dword: 0 }],
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        direct_constants: Vec::new(),
        promoted_cbvs: Vec::new(),
        promoted_srvs: Vec::new(),
        promoted_table_srvs: Vec::new(),
        promoted_bundle: 0,
        promoted_samplers: Vec::new(),
        promoted_table_uavs: Vec::new(),
        raw_uav_shift_base: 0,
        packed_shifts: false,
        lds_meetings: [0; 2],
    })
}

/// The program of `c` that [`translate`] translates: its vertex, pixel, compute or mesh
/// program.
fn translated_program(c: &Container) -> Result<NativeProgram, ShaderError> {
    let dxil = c
        .part(FourCC::DXIL)
        .ok_or(ShaderError::Malformed("no DXIL part"))?;
    crate::native_programs(dxil.data)?
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms
            )
        })
        .ok_or(ShaderError::Unsupported {
            offset: 0,
            what: "a container without a vertex, pixel, compute or mesh program",
        })
}

/// Whether [`translate`] of `container` can differ between builds with and without the
/// `diagnostics` feature: in a diagnostics build, for a program with a site with a candidate body
/// in [`sites`]' table, which such a build counts ([`sites::counted`], for no other program).
/// The translation reads the feature nowhere else but in [`loop_limit`], whose value is a setting
/// of its own. The shader cache keys on it.
pub fn differs_by_diagnostics(container: &[u8]) -> bool {
    sites::counted() && Container::parse(container).is_ok_and(|c| sites::has_bodies(by_hash::hash(&c)))
}

/// What `REVIVE_NO_LIVE_QUADS` says of the pixel programs whose killed lanes go on with their
/// quad ([`structure::live_quad_sources`]): which of them are translated with those lanes
/// leaving at the kill instead ([`structure::without_live_quads`]).
///
/// On AMD cards under Windows (RX 6800 XT, RX 6950 XT, RX 6600 and RX 9070 XT in the reports;
/// driver 32.0.21045.29003) a pixel program in the first form removed the device seconds
/// into the world (0x887A0006, a page fault at an address inside no allocation): its kill
/// reads the live bit of the four lanes of the quad (`isHelperLane`, four `QuadReadLaneAt`),
/// and the lanes of a quad without a live lane leave there (`discard`, `ret`). Several
/// programs of that form each did it alone, and with every one in the other form the world
/// ran on (#353: Dyll-Dot found the form and wrote the switch; #430: 88 minutes on the
/// RX 6950 XT). Why the driver faults on it is not known.
///
/// Early exit is also the fallback when the first form does not translate. It loses
/// texture derivatives at alpha-tested edges. On native AMD RDNA 4, keep the helpers
/// until export without reading a live mask, except for five known unsafe programs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NoLiveQuads {
    /// Not set, or not readable: use the host's default discard policy.
    ByHost,
    /// `0`, `off`, `none`, `false`, `no`.
    None,
    /// `1`, `on`, `all`, `true`, `yes`, also as one entry of a list (`all,<hash>`).
    All,
    /// A list of program hashes (16 hex digits each, `0x` before them allowed, by commas), in order.
    Named(Vec<u64>),
}

/// The words for every program and for none, as `REVIVE_NO_LIVE_QUADS` takes them (case aside).
const NO_LIVE_QUADS_ALL: [&str; 5] = ["1", "on", "all", "true", "yes"];
const NO_LIVE_QUADS_NONE: [&str; 5] = ["0", "off", "none", "false", "no"];

#[cfg(test)]
fn parse_no_live_quads(value: Option<&str>) -> NoLiveQuads {
    read_no_live_quads(value).0
}

/// [`NoLiveQuads`] of a `REVIVE_NO_LIVE_QUADS` value, and the entries of a list that are no
/// program hash and no word for every program, as written (for the log, [`no_live_quads_unread`]).
fn read_no_live_quads(value: Option<&str>) -> (NoLiveQuads, Vec<String>) {
    let v = value.map(str::trim).unwrap_or_default();
    let word = v.to_ascii_lowercase();
    if word.is_empty() {
        return (NoLiveQuads::ByHost, Vec::new());
    }
    if NO_LIVE_QUADS_NONE.contains(&word.as_str()) {
        return (NoLiveQuads::None, Vec::new());
    }
    if NO_LIVE_QUADS_ALL.contains(&word.as_str()) {
        return (NoLiveQuads::All, Vec::new());
    }
    let hash = |h: &str| {
        let digits = h.strip_prefix("0x").or_else(|| h.strip_prefix("0X")).unwrap_or(h);
        (digits.len() == 16).then(|| u64::from_str_radix(digits, 16).ok()).flatten()
    };
    let (mut named, mut unread, mut all) = (Vec::new(), Vec::new(), false);
    for entry in v.split(',').map(str::trim).filter(|h| !h.is_empty()) {
        if NO_LIVE_QUADS_ALL.contains(&entry.to_ascii_lowercase().as_str()) {
            all = true;
        } else if let Some(h) = hash(entry) {
            named.push(h);
        } else {
            unread.push(entry.to_owned());
        }
    }
    let asked = if all {
        // Every program: the hashes beside it name some of them.
        NoLiveQuads::All
    } else if named.is_empty() || !unread.is_empty() {
        // An entry that is no hash: as not set, so an AMD host keeps its default.
        NoLiveQuads::ByHost
    } else {
        named.sort_unstable();
        named.dedup();
        NoLiveQuads::Named(named)
    };
    (asked, unread)
}

impl NoLiveQuads {
    /// Whether to avoid reading the live mask for pixel program `hash`.
    fn takes(&self, host_amd: bool, hash: u64) -> bool {
        match self {
            NoLiveQuads::ByHost => host_amd,
            NoLiveQuads::None => false,
            NoLiveQuads::All => true,
            NoLiveQuads::Named(named) => named.binary_search(&hash).is_ok(),
        }
    }

    /// The automatic RDNA 4 path keeps neighbours for implicit texture gradients
    /// on tree silhouettes. Explicit choices retain their existing semantics:
    /// `all` restores immediate exit on every program.
    fn keep_helpers(&self, native_amd: bool, rdna4: bool) -> bool {
        matches!(self, Self::ByHost) && native_amd && rdna4
    }

    fn keep_helpers_for(&self, native_amd: bool, rdna4: bool, hash: u64) -> bool {
        self.keep_helpers(native_amd, rdna4) && !amd_unsafe_kills_go_on(hash)
    }

    /// Whether pixel program `hash` is translated without reads of its quads' live lanes: this
    /// choice takes it, or an AMD driver loses the device over the reads.
    fn avoids_quad_reads(&self, native_amd: bool, amd: bool, hash: u64) -> bool {
        self.takes(native_amd, hash) || (matches!(self, Self::ByHost) && amd && amd_unsafe_kills_go_on(hash))
    }

    /// Whether the killed lanes of pixel program `hash` leave at the kill, rather than go on with
    /// their quad or to the export.
    fn leaves_at_kill(&self, native_amd: bool, amd: bool, rdna4: bool, hash: u64) -> bool {
        self.avoids_quad_reads(native_amd, amd, hash) && !self.keep_helpers_for(native_amd, rdna4, hash)
    }

    /// Both the pipeline manifest and the shader cache use this effective policy.
    /// An explicit list containing just the five exclusions still reads the
    /// live mask on the other programs, so it needs a different key.
    fn key(&self, host_amd: bool, rdna4: bool) -> Option<String> {
        if self.keep_helpers(host_amd, rdna4) {
            let early = AMD_UNSAFE_KILLS_GO_ON.iter().map(|h| format!("{h:016x}")).collect::<Vec<_>>();
            return Some(format!("rdna4-export-except:{}", early.join(",")));
        }
        match self {
            NoLiveQuads::ByHost => host_amd.then(|| "all".to_owned()),
            NoLiveQuads::None => None,
            NoLiveQuads::All => Some("all".to_owned()),
            NoLiveQuads::Named(named) => {
                Some(named.iter().map(|h| format!("{h:016x}")).collect::<Vec<_>>().join(","))
            }
        }
    }
}

fn no_live_quads_read() -> &'static (NoLiveQuads, Vec<String>) {
    static ASKED: std::sync::OnceLock<(NoLiveQuads, Vec<String>)> = std::sync::OnceLock::new();
    ASKED.get_or_init(|| read_no_live_quads(std::env::var("REVIVE_NO_LIVE_QUADS").ok().as_deref()))
}

fn no_live_quads() -> &'static NoLiveQuads {
    &no_live_quads_read().0
}

/// The entries of `REVIVE_NO_LIVE_QUADS` that were not read (no program hash, no word for every
/// program), as written: for the log, which this crate does not write.
pub fn no_live_quads_unread() -> &'static [String] {
    &no_live_quads_read().1
}

/// Pixel programs known to cause `0x887A0006` device removals on AMD drivers
/// unless killed lanes exit immediately (`without_live_quads`): ported from
/// `VGLALALA/vodka-rdna` (`e48536b`, GPL-3.0-or-later).
const AMD_UNSAFE_KILLS_GO_ON: [u64; 5] = [
    0x35df_f737_5942_8365,
    0x43fc_2af1_f709_20f1,
    0x59b1_ba49_4f18_c894,
    0xb375_6505_5f2f_7d3b,
    0xc10e_7d95_d826_6d2a,
];

/// Whether `hash` is explicitly pinned to a `NoHoist` / `NoHoistWide` profile
/// in `vx-shader` to keep loop-invariant hoisting from inflating hot-loop VGPRs.
pub fn is_no_hoist_pinned(hash: u64) -> bool {
    by_hash::is_no_hoist_pinned(hash)
}

/// Whether pixel program `hash` is on the AMD device-removal exclusion list
/// ([`AMD_UNSAFE_KILLS_GO_ON`]) and must exit immediately at discard on AMD hosts.
pub fn amd_unsafe_kills_go_on(hash: u64) -> bool {
    AMD_UNSAFE_KILLS_GO_ON.binary_search(&hash).is_ok()
}

/// Whether [`translate`] has the killed lanes of pixel program `hash` leave at the kill on this
/// host. A replacement has to end them the same way: where they leave, letting them go on can lose
/// the device ([`AMD_UNSAFE_KILLS_GO_ON`]), and where they go on, a live lane's gradients and quad
/// reads need them. Read at each call, as [`no_live_quads_key`].
pub fn kills_leave_at_kill(hash: u64) -> bool {
    no_live_quads().leaves_at_kill(live_quads_host(), lower::host_is_amd(), lower::host_amd_rdna4(), hash)
}

/// `REVIVE_NO_LIVE_QUADS` as it comes out on this host ([`NoLiveQuads`]), for the translation
/// cache's key and the log. The host's vendor is read
/// at each call (`set_host_amd`, when the host device is made), not kept.
pub fn no_live_quads_key() -> Option<String> {
    let asked = no_live_quads();
    asked.key(live_quads_host(), lower::host_amd_rdna4()).or_else(|| {
        (matches!(asked, NoLiveQuads::ByHost) && lower::host_is_amd())
            .then(|| "amd-unsafe".to_owned())
    })
}

/// The host [`NoLiveQuads::ByHost`] takes programs on: an AMD card under Windows only. The
/// device losses it avoids were AMD's Windows driver's (`amdxc64`); under Wine the programs go
/// to vkd3d-proton and RADV/ACO, which run the first form, and the other form there gives the
/// quad partners of killed lanes undefined derivatives (rainbow glass and lamps on an RX 9070 XT
/// under Proton). As `REVIVE_LOOP_EXIT` and `REVIVE_JOIN_EDGES`, measured on Windows only.
fn live_quads_host() -> bool {
    lower::host_is_amd() && !on_wine()
}

/// [`translate`] with every pixel program's killed lanes leaving at the kill, whatever
/// `REVIVE_NO_LIVE_QUADS` says: the form [`NoLiveQuads`] picks, for tools and tests.
pub fn translate_leaving_at_kills(container: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(container)?;
    let native = translated_program(&c)?;
    let p = crate::spill::build(&native)?;
    FELL_BACK.with(|f| f.set(None));
    structure::without_live_quads(|| translate_structured(&c, &native, &p))
}

/// [`translate`] of the program built. A pixel program whose killed lanes go on with their
/// quad ([`structure::live_quad_sources`]) and does not translate so is translated with them
/// leaving at the kill ([`structure::without_live_quads`]), as before they went on; so is
/// one `REVIVE_NO_LIVE_QUADS` explicitly takes ([`NoLiveQuads`]), without the first form being tried.
fn translate_built(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    FELL_BACK.with(|f| f.set(None));
    if native.stage != HwStage::Ps {
        // Whole-quad mode is a pixel program's: no other stage has a kill that goes on.
        return structure::without_live_quads(|| translate_structured(c, native, p));
    }
    let hash = by_hash::hash(c);
    let asked = no_live_quads();
    let native_amd = live_quads_host();
    let avoid_quad_reads = asked.avoids_quad_reads(native_amd, lower::host_is_amd(), hash);
    let result = if avoid_quad_reads && !structure::live_quad_sources(p).is_empty() {
        if !asked.keep_helpers_for(native_amd, lower::host_amd_rdna4(), hash) {
            return structure::without_live_quads(|| translate_structured(c, native, p));
        }
        lower::with_kills_going_on(|| translate_structured(c, native, p))
    } else {
        translate_structured(c, native, p)
    };
    match result {
        Err(e) if !structure::live_quad_sources(p).is_empty() => {
            FELL_BACK.with(|f| f.set(Some(e)));
            structure::without_live_quads(|| translate_structured(c, native, p))
        }
        r => r,
    }
}

thread_local! {
    /// Why the last [`translate_built`] on this thread left its killed lanes leaving at the
    /// kill, if it did ([`live_quads_fell_back`]).
    static FELL_BACK: std::cell::Cell<Option<ShaderError>> = const { std::cell::Cell::new(None) };
}

/// Whether the last translation on this thread fell back to killed lanes leaving at the kill,
/// with the error of the attempt that had them go on; taken once.
pub fn live_quads_fell_back() -> Option<ShaderError> {
    FELL_BACK.take()
}

/// The kills of the last emission on this thread ([`emit`]) whose branch a lane takes by its
/// quad ([`structure::live_quad_sources`]): those where a quad with no live lane leaves, and
/// those where every lane goes on (the kill sits where a quad's lanes may be apart).
pub fn live_quads_lowered() -> [u32; 2] {
    lower::take_live_quads()
}

pub use shader::census::Census;

/// Turns the translate tool's census on for every translation from now on ([`Census`]);
/// what is emitted does not change.
pub fn set_census(on: bool) {
    shader::census::set_wanted(on);
}

/// The census of the last emission on this thread ([`emit`]) since the last call.
pub fn take_census() -> Census {
    shader::census::take()
}

/// The kills of `container`'s pixel program whose killed lanes go on with their quad
/// ([`structure::live_quad_sources`]): mask operations whose result an `s_wqm` reads and whose
/// SCC a branch reads. Zero for any other program, and for one that does not build.
pub fn live_quad_kills(container: &[u8]) -> usize {
    let Ok(c) = Container::parse(container) else { return 0 };
    let Ok(native) = translated_program(&c) else { return 0 };
    if native.stage != HwStage::Ps {
        return 0;
    }
    let Ok(p) = crate::spill::build(&native) else { return 0 };
    let sources = structure::live_quad_sources(&p);
    let read: rustc_hash::FxHashSet<_> = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.name().starts_with("s_cbranch_scc"))
        .filter_map(|i| i.read(ir::Reg::Scc))
        .collect();
    p.blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.write(ir::Reg::Scc).is_some_and(|s| read.contains(&s)))
        .filter(|i| i.writes.iter().any(|&(r, v)| matches!(r, ir::Reg::S(_)) && sources.contains(&v)))
        .count()
}

/// The instructions of `container`'s program that read other lanes as the console's lanes:
/// [pixel reads within a quad, compute samples with implicit derivatives, `ds_bpermute_b32` in a
/// compute wave of 64] ([`lower::lane_reads`]). Zeros for a program that does not build.
pub fn lane_reads(container: &[u8]) -> [usize; 3] {
    let Ok(c) = Container::parse(container) else { return [0; 3] };
    let Ok(native) = translated_program(&c) else { return [0; 3] };
    let Ok(p) = crate::spill::build(&native) else { return [0; 3] };
    lower::lane_reads(&p, native.stage, native.wave64)
}

/// [`translate_built`] of one structurisation.
fn translate_structured(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    // Structurisation first: tracing per-lane descriptors needs it (its
    // failure is reported after the earlier stages').
    let st = structure::structure(p);
    let res = resource::track(p, &native.layout, native.stage, st.as_ref().ok())?;
    let io = io::raise(p, native)?;
    let st = st?;
    emit(c, native, p, &st, &io, &res)
}

/// Emits a program whose earlier stages already ran.
pub fn emit(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let _zone = vx_tracy::zone!("shader: emit");
    f16native::begin();
    let r = ir::with_gone(by_hash::stripped_gone(c), || {
        // Ported from `larpcity/larp#4114` (GPL-3.0-or-later): route both sides
        // of a forward entry EXECZ through a single group barrier so inactive
        // waves still participate in the barrier.
        let rewritten = (native.stage == HwStage::Cs)
            .then(|| ir::reconverge_entry_barrier(p))
            .flatten()
            .and_then(|program| {
                // Splitting a scalar assignment and its use at the barrier hides
                // the original join. Test the same EXEC wave-wide on both sides
                // of the meeting, which every thread reaches unconditionally.
                let structured = if lower::escaping_execz_branches(p, st).contains(&0) {
                    let ir::Exit::Branch { taken: meeting, .. } = program.blocks[0].exit else {
                        return None;
                    };
                    structure::structure_wide(&program, &[0, meeting].into_iter().collect()).ok()?
                } else {
                    structure::structure(&program).ok()?
                };
                let tracked = resource::track(&program, &native.layout, native.stage, Some(&structured)).ok()?;
                let raised = io::raise(&program, native).ok()?;
                Some((program, structured, raised, tracked))
            });
        let (p, st, io, res) = match rewritten.as_ref() {
            Some((program, structured, raised, tracked)) => (program, structured, raised, tracked),
            None => (p, st, io, res),
        };
        match emit_forms(c, native, p, st, io, res) {
            // A descriptor only measured: once more with eight-dword loads taken for 2D
            // images ([`lower::with_measured_descriptors`]).
            Err(ShaderError::Unsupported { what, .. }) if what == lower::ONLY_DATA => {
                lower::with_measured_descriptors(|| emit_forms(c, native, p, st, io, res))
            }
            r => r,
        }
    });
    if f16native::f16_native() != f16native::F16Native::Off
        && let Ok(shader) = &r
    {
        f16native::settle(by_hash::hash(c), native.stage, &shader.dxil);
    }
    r
}

/// [`emit`]: the forms tried.
fn emit_forms(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    // (what an earlier program's lowering on this thread left behind)
    lower::take_needs();
    lower::take_live_quads();
    lower::take_loop_barriers();
    let hash = by_hash::hash(c);
    // the rules of this one program, for every form of it tried below
    let _rules = by_hash::enter(by_hash::rules(c));
    let _hash = by_hash::enter_hash(hash);
    // and its lowering details by its own hash ([`by_hash::Lowering`])
    let _lowering = by_hash::enter_lowering(by_hash::lowering(c));
    let mark = LOOP_BARRIER_FORMS.with_borrow(Vec::len);
    let chosen = forms(c, native, p, st, io, res);
    // Ported from `larpcity/larp#6131` (GPL-3.0-or-later):
    // A group of one console wave runs as the console runs it, with two console lanes to a host
    // thread ([`lane_pairs`]), when the form chosen kept group barriers in a loop each lane
    // leaves on its own ([`LOOP_BARRIER_FORMS`]). The group is then one host wave, and no
    // barrier waits for another wave; on a host of 32-lane waves, a program whose lane pairs
    // are refused is refused ([`paired_or_refused`]). A form that was tried and dropped does
    // not count.
    // CS_Tiling_Generate_Opaque (2cc4c197ee29e291) has such a form, and the form it keeps has
    // no such loop.
    let kept = matches!(&chosen, Ok(shader)
        if LOOP_BARRIER_FORMS.with_borrow(|forms| forms[mark..].contains(&shader.dxil)));
    let paired = (kept && one_console_wave(native)).then(|| lane_pairs(c, native, p));
    LOOP_BARRIER_FORMS.with_borrow_mut(|forms| forms.truncate(mark));
    paired_or_refused(chosen, paired, hash, lower::host_max_wave_is_32())
}

/// What [`emit_forms`] returns for the form it chose (`chosen`), given `paired`: the program as lane
/// pairs ([`lane_pairs`]), tried only when the chosen form runs a group of one console wave as
/// two host waves of 32 lanes with group barriers in a loop each lane leaves on its own. Without
/// it, the chosen form. With it, the paired form, or, where the pairing is refused, an
/// [`ShaderError::Unsupported`] naming the program (`hash`, [`by_hash::hash`]) and both
/// causes: the chosen form's two host waves pass those barriers a different number of times,
/// and can wait for each other for good. A paired form that asks for 64-lane waves counts as a
/// refusal: it is no single 32-lane host wave. Where the host itself runs waves of 32
/// (`host_wave32`, [`lower::host_max_wave_is_32`]) that is the whole rule. On a host of 64-lane
/// waves, which retries a program that fails at 64 lanes with the forms for 32, a pairing that
/// succeeds still gives the paired form, and a refusal falls back to the chosen form rather
/// than failing the retry.
fn paired_or_refused(
    chosen: Result<HostShader, ShaderError>,
    paired: Option<Result<(HostShader, Option<u32>), ShaderError>>,
    hash: u64,
    host_wave32: bool,
) -> Result<HostShader, ShaderError> {
    let why = match paired {
        None => return chosen,
        Some(Ok((shader, wave))) if wave != Some(64) => return Ok(shader),
        // (a 64-lane host's retry with the forms for 32 lanes: a refusal is main's fallback)
        Some(_) if !host_wave32 => return chosen,
        Some(Ok(_)) => "the paired form asks for 64-lane waves".to_owned(),
        Some(Err(ShaderError::Unsupported { what, .. })) => what.to_owned(),
        Some(Err(e)) => e.to_string(),
    };
    Err(ShaderError::Unsupported {
        offset: 0,
        what: kept_text(format!(
            "program {hash:016x}: a group barrier in a loop each lane leaves on its own, in a group of one \
             console wave run as two 32-lane host waves; lane pairs refused: {why}"
        )),
    })
}

/// `text` as the `&'static str` a [`ShaderError`] holds: each distinct text is allocated once
/// and kept for the life of the process (one per program [`paired_or_refused`] refuses).
fn kept_text(text: String) -> &'static str {
    static KEPT: std::sync::Mutex<std::collections::BTreeSet<&'static str>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&known) = kept.get(text.as_str()) {
        return known;
    }
    let new: &'static str = Box::leak(text.into_boxed_str());
    kept.insert(new);
    new
}

/// Whether `native` is a compute program whose thread group is one console wave of 64 lanes:
/// what [`emit_forms`] may take as lane pairs once it has lowered the program.
pub(super) fn one_console_wave(native: &NativeProgram) -> bool {
    native.wave64
        && matches!(native.io,
            crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64)
}

thread_local! {
    /// The DXIL of each form that [`emit_program`] lowered on this thread with group barriers
    /// kept in a loop each lane leaves on its own ([`lower::take_loop_barriers`]). [`emit_forms`]
    /// looks for the form it chose here.
    static LOOP_BARRIER_FORMS: std::cell::RefCell<Vec<Vec<u8>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// [`emit_forms`] under the program's rules: each form in its turn.
fn forms(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    // Ported from `larpcity/larp#4114` (GPL-3.0-or-later): preserve compute
    // EXECZ scalar joins as whole-wave branches while refusing any widened
    // branch that could bypass a group barrier.
    if let crate::native::StageIo::Cs(compute) = native.io {
        let mut wide = lower::escaping_execz_branches(p, st);
        wide.extend(st.wide.iter().copied());
        if !wide.is_empty() {
            // A branch inherited from st.wide need not have the single-block
            // arm of a scalar join. Check its entire region as in widen_with.
            if compute.threads.iter().product::<u32>() > (if native.wave64 { 64 } else { 32 })
                && (barrier_in_wide(p, st, &wide) || lower::unsafe_scalar_widening(p, &wide))
            {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "a wave-wide EXECZ branch can bypass a group barrier",
                });
            }
            if native.wave64
                && host_uses_wave32()
                && compute.threads.iter().product::<u32>() > 64
                && wide.iter().any(|&block| block != 0)
                && lower::branch_regions(st, true)
                    .is_none_or(|regions| regions.iter().any(|(_, region)| wide.iter().any(|&block| region[block])))
            {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "a split-wave scalar vote without group convergence",
                });
            }
            let exact = structure::structure_wide(p, &wide)?;
            let tracked = resource::track(p, &native.layout, native.stage, Some(&exact))?;
            #[cfg(test)]
            WIDENED.set(wide.len());
            return emit_program(c, native, p, &exact, io, &tracked).map(|(shader, _)| shader);
        }
    }
    // A program named in [`by_hash`]: each host wave as a wave of its own, where its wave-wide
    // values are the allocation idiom's ([`lower::wave_local`]), before the form that has the
    // two host waves exchange them.
    if by_hash::rule(c) == Some(by_hash::Rule::LocalWaves)
        && native.stage == HwStage::Cs
        && native.wave64
        && host_uses_wave32()
        && lower::wave_local(p, st).is_ok()
    {
        let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
        if matches!(&local, Ok((_, wave)) if *wave != Some(64)) {
            return local.map(|(shader, _)| shader);
        }
    }
    let original = emit_program(c, native, p, st, io, res);
    // A console wave64 compute program on a host that runs the console's waves (64 lanes,
    // AMD) refused where not every lane runs: once more without its early-outs, then
    // without its skips, as the 32-lane forms below do. Only for programs that do not
    // translate otherwise; every other program's translation stays as it was.
    if !host_uses_wave32()
        && native.stage == HwStage::Cs
        && native.wave64
        && matches!(&original, Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what))
    {
        for form in [ir::without_early_outs(p), ir::without_skips(p, false), ir::without_skips(p, true)] {
            let Some(p) = form else { continue };
            let Ok(st) = structure::structure(&p) else { continue };
            let Ok(io) = io::raise(&p, native) else { continue };
            let Ok(res) = resource::track(&p, &native.layout, native.stage, Some(&st)) else { continue };
            let again = emit_program(c, native, &p, &st, &io, &res);
            if again.is_ok() {
                return again.map(|(shader, _)| shader);
            }
        }
    }
    // A console wave64 compute program on a host of 32-lane waves that
    // still needs 64 lanes, or whose cross-lane code sits where not every
    // lane runs: once more with its early-outs left out
    // ([`ir::without_early_outs`]), which is what usually keeps the whole
    // body from being a block every lane runs.
    let stuck = match &original {
        Ok((_, wave)) => *wave == Some(64),
        Err(ShaderError::Unsupported { what, .. }) => lower::needs_every_lane(what),
        Err(_) => false,
    };
    // (a mask with lanes elsewhere is only helped by the exact forms: not by each half-wave
    // on its own)
    let exact_only = matches!(&original, Err(ShaderError::Unsupported { what, .. }) if *what == lower::MASK_ELSEWHERE);
    if stuck && native.stage == HwStage::Cs && native.wave64 && host_uses_wave32() {
        let done = |r: &Result<(HostShader, Option<u32>), ShaderError>| matches!(r, Ok((_, wave)) if *wave != Some(64));
        // A program named in [`by_hash`]: as the console runs it, two console lanes to a
        // host thread ([`lane_pairs`]).
        if by_hash::rule(c) == Some(by_hash::Rule::LanePairs) {
            let paired = lane_pairs(c, native, p);
            if done(&paired) {
                return paired.map(|(shader, _)| shader);
            }
        }
        // Each host wave as a wave of its own (`lower::with_local_waves`),
        // for programs still stopped where not every lane runs. Where the
        // wave operations are the allocation idiom ([`lower::wave_local`])
        // that is exact. Other programs are taken the same way last of all,
        // each half-wave giving its own results (approximate: a tile-wide
        // result becomes two half-tile ones).
        let idiom = |p: &ir::Program, st: &structure::Structured| match lower::wave_local(p, st) {
            Ok(()) => true,
            Err(_) => false,
        };
        // The program in two other forms: without its early-outs, and
        // without any branch that only skips code no lane is left for.
        let form = |p: Option<ir::Program>| {
            p.and_then(|p| {
                let st = structure::structure(&p).ok()?;
                let io = io::raise(&p, native).ok()?;
                let res = resource::track(&p, &native.layout, native.stage, Some(&st)).ok()?;
                Some((p, st, io, res))
            })
        };
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), and the two host
        // waves exchange there.
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWide) {
            let again = widen(c, native, p, false, Some((st, io, res)));
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), the two host waves
        // exchange there, and first-lane reads of values made of scalars need no exchange
        // ([`lower::with_made`]).
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWideMade) {
            let again = lower::with_made(|| widen(c, native, p, false, Some((st, io, res))));
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        let forms = [form(ir::without_early_outs(p)), form(ir::without_skips(p, false))];
        for f in &forms {
            if let Some((p, st, io, res)) = f {
                let again = emit_program(c, native, p, st, io, res);
                if done(&again) {
                    return again.map(|(shader, _)| shader);
                }
            }
        }
        // The form with every skip left out that the code after it cannot see
        // ([`ir::without_skips`]): made where it is first tried (below), taken again last.
        let mut deep = None;
        // exact first: each host wave on its own where that is exact (the idiom, every
        // form; no barriers), then the other exact forms; then approximate
        for exact in [true, false] {
            if !exact {
                // Before anything approximate, the exact forms that cost group barriers.
                // Every skip left out that the code after it cannot see
                // ([`ir::without_skips`], `deep`): most of the body is then code every
                // lane runs, where the two host waves can exchange.
                let deep = deep.get_or_insert_with(|| form(ir::without_skips(p, true)));
                if let Some((p, st, io, res)) = &*deep {
                    let again = emit_program(c, native, p, st, io, res);
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
                // A program named in [`by_hash`]: as the console runs it. The branches around
                // its wave-wide values are taken by the whole console wave ([`widen`], on the
                // program as it is: no skip is left out, so a wave with no lane left for a
                // region stays out of it as on the console), and the two host waves exchange
                // those values there.
                if by_hash::rule(c) == Some(by_hash::Rule::ConsoleBranches) {
                    let again = lower::with_console_branches(|| widen(c, native, p, true, None));
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
            }
            if exact_only {
                continue;
            }
            // The program as it is before its other forms: a host wave on
            // its own may leave at an early-out as the console's wave does,
            // so nothing is gained by leaving the early-outs out, and
            // without them the lanes and groups the console drops after a
            // few loads walk every loop on whatever their records hold
            // (CS_Prop_BatchCull and CS_Tree_BatchCull: counts and offsets
            // read from the heap, in loops nested three deep).
            if idiom(p, st) == exact {
                let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                if done(&local) {
                    return local.map(|(shader, _)| shader);
                }
            }
            for f in &forms {
                if let Some((p, st, io, res)) = f
                    && idiom(p, st) == exact
                {
                    let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                    if done(&local) {
                        return local.map(|(shader, _)| shader);
                    }
                }
            }
        }
        if !exact_only {
            // Last: every mask and lane read per host wave.
            for f in &forms {
                if let Some((p, st, io, res)) = f {
                    let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
                    if done(&local) {
                        return local.map(|(shader, _)| shader);
                    }
                }
            }
            let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
            if done(&local) {
                return local.map(|(shader, _)| shader);
            }
        }
        // Last of all: the per-lane branches around the places still stopped taken as the
        // console takes them, by the whole wave at once ([`widen`]), at two group barriers per
        // such branch, for a program every other form left at 64 lanes. It comes after every
        // other form because it puts group barriers inside branches and loops, and four runs
        // lost the card in a submission of two programs that had just moved to it
        // (`ptfx_CS_lightAtlas_Sprite` and `_Trail`); those programs are taken by an earlier
        // form and never get here. A program left at 64 lanes is refused by a host of 32-lane
        // waves (its pipeline fails, E_INVALIDARG on an RTX 5070), so it never runs either
        // way. On an RTX 5070 this brings `CS_Tiling_Generate_Opaque` and `CS_Visibility` to
        // 32 lanes.
        let deep = deep.get_or_insert_with(|| form(ir::without_skips(p, true)));
        let bases = [
            deep.as_ref().map(|f| &f.0),
            forms[1].as_ref().map(|f| &f.0),
            forms[0].as_ref().map(|f| &f.0),
            Some(p),
        ];
        if let Some(base) = bases.into_iter().flatten().next() {
            let first = std::ptr::eq(base, p).then_some((st, io, res));
            let again = widen(c, native, base, false, first);
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        // Still at 64 lanes: the host refuses the pipeline (E_INVALIDARG) and the program
        // never runs. Once more without the cautious half of the stall guard of
        // `ir::without_skips` (a skip kept in front of any region that reads lanes and has a
        // loop; one in front of a loop that provably never ends for an empty wave stays): with
        // it CS_CalcRasterClassificationListCounts (eae3498e6553afa8) and its two variants
        // (67353810417f6c19, 4e9b58cc637d9272) keep the skip in front of the thread-0 prefix sum
        // over the group's waves (0xfb8 in eae3...), whose two loops are bounded by scalar
        // counters and end on any wave, and an RTX 4070 refused all three.
        if matches!(&original, Ok((_, Some(64)))) {
            if ir::stall_guard_off() {
                ir::note_still_wide();
            } else {
                let (again, wide) =
                    ir::without_stall_guard(|| emit_forms(c, native, p, st, io, res));
                if again.is_ok() && !wide {
                    return again;
                }
            }
        }
    }
    // SCC of a mask operation joined with a scalar test behind a per-lane skip (the 32-lane
    // trace programs), or a scalar descriptor joined there (`lower::Lower::split_join`): right
    // once the wave takes that skip together ([`widen`]; the lowering has named the skipped
    // blocks).
    let original = match original {
        Err(ShaderError::Unsupported { what, .. })
            if native.stage == HwStage::Cs && what == lower::LANE_MASK =>
        {
            let initial_needs = lower::take_needs();
            let initial_wide = if initial_needs.is_empty() {
                Vec::new()
            } else {
                lower::branches_around_of(p, st, res, &initial_needs).unwrap_or_default()
            };
            let again = widen_with(c, native, p, false, initial_wide, Some((st, io, res)));
            match again {
                Ok(_) => again,
                // (a descriptor joined after a per-lane skip: each lane's own, non-uniform,
                // rather than no translation)
                Err(_) => lower::with_split_joins(|| emit_program(c, native, p, st, io, res)),
            }
        }
        other => other,
    };
    let original = original.map(|(shader, _)| shader);
    // Retry unsupported programs only. Threading can separate an unknown
    // register value from its apparent use on a mutually exclusive path.
    if !matches!(original, Err(ShaderError::Unsupported { .. })) {
        return original;
    }
    let edges = threading::constant_edges(p, st);
    if edges.is_empty() {
        return original;
    }
    let p = ir::thread_edges(p, &edges)?;
    let st = structure::structure(&p)?;
    let io = io::raise(&p, native)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    match emit_program(c, native, &p, &st, &io, &res) {
        // (a descriptor joined after a per-lane skip, as above: each lane's own rather than
        // no translation)
        Err(ShaderError::Unsupported { what, .. }) if what == lower::LANE_MASK => {
            lower::with_split_joins(|| emit_program(c, native, &p, &st, &io, &res))
        }
        r => r,
    }
    .map(|(shader, _)| shader)
}

#[cfg(test)]
thread_local! {
    /// How many branches the last [`widen`] on this thread took wave-wide, for tests.
    pub(super) static WIDENED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether a group barrier (`s_barrier`) is in a widened branch's region or its loop header
/// reached again from that region. With an indirect exit, any group barrier is considered guarded.
/// Ported from `larpcity/larp#4114` (GPL-3.0-or-later).
fn barrier_in_wide(
    p: &ir::Program,
    st: &structure::Structured,
    wide: &rustc_hash::FxHashSet<usize>,
) -> bool {
    let barrier = |blk: &ir::Block| blk.insts.iter().any(|i| i.name() == "s_barrier");
    if wide.is_empty() || !p.blocks.iter().any(barrier) {
        return false;
    }
    let Some(regions) = lower::branch_regions(st, true) else {
        return true;
    };
    let can_reach = |starts: &[usize], target: usize| -> bool {
        let mut seen = vec![false; st.exits.len()];
        let mut stack = Vec::new();
        for &from in starts {
            match st.exits.get(from) {
                Some(&structure::LaneExit::Jump(t)) => stack.push(t),
                Some(&structure::LaneExit::Branch { taken, not_taken, .. }) => {
                    stack.push(taken);
                    stack.push(not_taken);
                }
                Some(&structure::LaneExit::Indirect) => return true,
                _ => {}
            }
        }
        while let Some(u) = stack.pop() {
            if u == target || u >= seen.len() {
                return true;
            }
            if seen[u] {
                continue;
            }
            seen[u] = true;
            match st.exits[u] {
                structure::LaneExit::Jump(t) => stack.push(t),
                structure::LaneExit::Branch { taken, not_taken, .. } => {
                    stack.push(taken);
                    stack.push(not_taken);
                }
                structure::LaneExit::Indirect => return true,
                _ => {}
            }
        }
        false
    };
    regions.into_iter().filter(|(b, _)| wide.contains(b)).any(|(d, region)| {
        region
            .iter()
            .enumerate()
            .any(|(blk, &inside)| inside && p.blocks.get(blk).is_some_and(barrier))
            || (p.blocks.get(d).is_some_and(barrier)
                && (region.get(d).copied().unwrap_or(true) || {
                    let starts: Vec<usize> = (0..st.exits.len())
                        .filter(|&b| b == d || region.get(b).copied().unwrap_or(true))
                        .collect();
                    can_reach(&starts, d)
                }))
    })
}

/// `p` (a console wave64 compute program on a host of 32-lane waves) with the per-lane
/// branches around its cross-lane code taken wave-wide ([`structure::structure_wide`]): the
/// lowering names the blocks where the two host waves must meet and could not
/// (`lower::take_needs`), the branches whose regions hold them are widened, and so on until
/// it translates or a branch cannot be widened. Only where a thread group is one console
/// wave: with several, the waves of a group would decide differently and a barrier inside
/// such a branch would wait for threads that never come.
///
/// `per_lane_resources`: the resources are tracked on the per-lane form of the program
/// instead of the widened one. A waterfall loop is proven on what a lane knows where it
/// enters the loop ([`resource::track`]); inside a widened branch a lane knows nothing of
/// its own EXEC bit, the proof fails, and the loop's first-lane read would be exchanged
/// between the host waves inside a loop each lane leaves on its own. The loop is the same
/// console code either way: a lane in EXEC is served on the pass that reads its own value,
/// and a lane outside EXEC (which the per-lane form does not bring there) has every
/// instruction of the loop masked off and leaves after one pass.
fn widen(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    per_lane_resources: bool,
    first: Option<(&structure::Structured, &io::Io, &resource::Resources)>,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    widen_with(c, native, p, per_lane_resources, Vec::new(), first)
}

/// [`widen`], with the branches of `initial_wide` wide from the first round on. `first`: the
/// caller's structure, IO and resources of `p` (`structure(p)`, no branch wide), taken for the
/// first round when it has none wide rather than made again.
fn widen_with(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    per_lane_resources: bool,
    initial_wide: Vec<usize>,
    first: Option<(&structure::Structured, &io::Io, &resource::Resources)>,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    const NOT: ShaderError = ShaderError::Unsupported {
        offset: 0,
        what: "wave-wide branches in a thread group of several console waves",
    };
    match native.io {
        // (a program whose waves are the host's meets no one: no barrier, any group)
        crate::native::StageIo::Cs(_) if !(native.wave64 && host_uses_wave32()) => {}
        crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64 => {}
        _ => return Err(NOT),
    }
    let mut wide: rustc_hash::FxHashSet<usize> = initial_wide.into_iter().collect();
    let per_lane = if per_lane_resources {
        let st = structure::structure(p)?;
        Some(resource::track(p, &native.layout, native.stage, Some(&st))?)
    } else {
        None
    };
    // (a first round with no branch wide is `structure(p)`: the caller's, when it has it)
    let mut first = first.filter(|_| !per_lane_resources && wide.is_empty());
    loop {
        let (made_st, made_io, tracked);
        let (st, io, res) = match first.take() {
            Some(f) => f,
            None => {
                made_st = structure::structure_wide(p, &wide)?;
                made_io = io::raise(p, native)?;
                let res = match &per_lane {
                    Some(res) => res,
                    None => {
                        tracked = resource::track(p, &native.layout, native.stage, Some(&made_st))?;
                        &tracked
                    }
                };
                (&made_st, &made_io, res)
            }
        };
        lower::take_needs();
        let r = emit_program(c, native, p, st, io, res);
        let needs = lower::take_needs();
        // (or translated for 64-lane waves still: shared memory read and written where not
        // every lane runs, whose blocks the lowering names too)
        let stuck = matches!(&r, Err(ShaderError::Unsupported { what, .. })
                if lower::needs_every_lane(what) || *what == lower::LANE_MASK && !needs.is_empty())
            || matches!(&r, Ok((_, Some(64)))) && !needs.is_empty();
        if !stuck {
            // The console-wave form ([`lower::with_made`]) gives every thread the console
            // wave's scalars only if none written where some lanes run is read where the
            // others run too (a thread that skipped the writer would hold another value):
            // refused otherwise.
            if lower::made_on() && r.is_ok() {
                let escapes = lower::scalar_escapes(p, st);
                if escapes.is_none_or(|e| !e.is_empty()) {
                    return Err(ShaderError::Unsupported {
                        offset: 0,
                        what: "a scalar written where some lanes run, read where the others run",
                    });
                }
            }
            #[cfg(test)]
            WIDENED.set(wide.len());
            return r;
        }
        let more: Vec<usize> = lower::branches_around_of(p, st, res, &needs)
            .unwrap_or_default()
            .into_iter()
            .filter(|b| !wide.contains(b))
            .collect();
        if more.is_empty() {
            #[cfg(test)]
            WIDENED.set(wide.len());
            return r;
        }
        wide.extend(more);
    }
}

/// The bits of a corner's vertex index in a mesh primitive export. The hardware's export
/// gives each corner ten bits: a 9-bit index and above it the corner's edge flag (bits 9,
/// 19 and 29), which is no part of the index. `REVIVE_MESH_EDGE_FLAGS=1` reads it so;
/// without it all ten bits are taken as the index, and a primitive with an edge flag set
/// names a vertex past the declared count and is culled.
fn corner_index_mask() -> u32 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("REVIVE_MESH_EDGE_FLAGS").is_some_and(|v| v == "1")) {
        0x1FF
    } else {
        0x3FF
    }
}

/// A console wave64 compute program for a host of 32-lane waves, exact and without a group
/// barrier in its body: the program as the console runs it, each host thread running two
/// console lanes.
///
/// Every branch on a lane mask is taken by the whole wave ([`structure::structure_wide`]
/// with all of them), so the lanes of a wave stay together from the first instruction to the
/// last as on the console, EXEC is a guard on each vector instruction, and a scalar register
/// holds the wave's one value. Lowered as for a host of 64-lane waves, that is the console's
/// program lane for lane. [`lower::with_lane_pairs`] then gives each host thread lanes `n` and
/// `n + 32` of a console wave: a host wave of 32 holds all 64, and a ballot, a reduction, a
/// first-lane read is the console wave's without anything crossing between host waves.
///
/// For a thread group of whole console waves that uses no group memory (the console waves of
/// a group then share nothing; each is a host wave of the group's `threads / 2` host
/// threads), or a group of one console wave that does: it is the one host wave, so each
/// lane of a pair reads and writes its own addresses of the group memory in the console's
/// order, and a group barrier, which all its threads reach together, is kept.
fn lane_pairs(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<(HostShader, Option<u32>), ShaderError> {
    let per_lane = structure::structure(p)?;
    let wide: rustc_hash::FxHashSet<usize> =
        (0..p.blocks.len()).filter(|&b| per_lane.wave_any.get(b).copied().flatten().is_some()).collect();
    let st = structure::structure_wide(p, &wide)?;
    let io = io::raise(p, native)?;
    let res = resource::track(p, &native.layout, native.stage, Some(&st))?;
    lower::take_needs();
    let r = lower::with_lane_pairs(|| emit_program(c, native, p, &st, &io, &res));
    lower::take_needs();
    r
}

/// The translated program, and the wave size it requires of the host.
fn emit_program(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    let sig = |fourcc| -> Result<Vec<container::SigElement>, ShaderError> {
        match c.part(fourcc) {
            Some(part) => signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let pixel = native.stage == HwStage::Ps;
    // `REVIVE_INTERP_HIGH_HALF` (report or 1): count f16 interpolations once per program.
    if interphigh::interp_high_half() != interphigh::InterpHigh::Off {
        interphigh::scan(by_hash::hash(c), native.stage, p);
    }
    let mut inputs = sig(FourCC::ISG1)?;
    let mut outputs = sig(FourCC::OSG1)?;
    // Interpolation as the console container's PSV0 declares it, falling back
    // to DXC's defaults when no PSV0 is present; pixel inputs that are read
    // also get the mode their barycentrics say.
    let psv_modes = c
        .part(FourCC::PSV0)
        .and_then(|p| psv_interps(p.data, pixel));
    let interpolated = if pixel { &mut inputs } else { &mut outputs };
    for e in interpolated {
        let from_psv = psv_modes.as_ref().and_then(|m| {
            let key = match e.row {
                Some(r) => (true, r, e.col, 0),
                None => (false, 0, 0, e.kind),
            };
            m.get(&key).copied().filter(|&mode| mode != 0)
        });
        e.interp = from_psv.unwrap_or(match (e.kind, e.comp) {
            (3, _) => 4,
            // Constant, as DXC declares it (the AMD compiler crashed on a
            // front face without a mode).
            (13, _) => 1,
            // Until a read says which mode (`lower`).
            (28, _) => 2,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        });
    }
    // With a conservative depth output (SV_DepthLessEqual, GreaterEqual) DXIL
    // wants the position centroid (or per sample), as DXC declares it then.
    if pixel && outputs.iter().any(|e| matches!(e.kind, 18 | 19)) {
        for e in inputs.iter_mut().filter(|e| e.kind == 3) {
            if !matches!(e.interp, 5 | 7) {
                e.interp = 5;
            }
        }
    }
    // Per-primitive outputs are constant. The console never exports a
    // primitive id or cull flag a mesh shader writes (it culls with the
    // primitive export), so those rows are left out.
    let mut prims = sig(FourCC::PSG1)?;
    prims.retain(|e| !matches!(e.kind, 10 | 30));
    for e in &mut prims {
        e.interp = 1;
    }
    // A mesh group's id arrives multiplied by max(threads, vertices,
    // primitives) (the code divides by that); the thread count is in PSV0
    // from runtime info version 2 on.
    // shortcut: older containers fall back to the group's lane count, right
    // when the HLSL group fills its waves (the title's do).
    let mesh_stride = match &native.io {
        crate::native::StageIo::Ms(ms) => {
            let psv = c.part(FourCC::PSV0).map(|p| p.data);
            let threads = psv
                .filter(|d| crate::dxbc::u32_at(d, 0).is_ok_and(|n| n >= 48))
                .and_then(|d| crate::dxbc::u32_at(d, 4 + 36).ok());
            threads.map_or(ms.threads, |t| {
                t.max(ms.max_vertices).max(ms.max_primitives)
            })
        }
        _ => 0,
    };
    let parts = lower::Parts {
        native,
        p,
        st,
        io,
        res,
        inputs,
        outputs,
        prims,
        mesh_stride,
    };
    let lowered = lower::with_idle_lds_reads(by_hash::idle_lds_reads(c), || lower::lower(&parts));
    // Taken before the `?`, so a lowering that fails does not leave it set for the next one.
    let loop_barriers = lower::take_loop_barriers();
    let l = lowered?;
    if loop_barriers {
        LOOP_BARRIER_FORMS.with_borrow_mut(|forms| forms.push(l.dxil.clone()));
    }
    let wave_size = l.wave_size;
    let shader = HostShader {
        stage: native.stage,
        dxil: l.dxil,
        user_data: l.user_data,
        static_samplers: l
            .samplers
            .iter()
            .enumerate()
            .map(|(n, &w)| StaticSampler::from_words_for(w, l.cmp_samplers >> n & 1 != 0))
            .collect(),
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
    Ok((shader, wave_size))
}

/// Per-element interpolation modes from a console container's `PSV0` part,
/// keyed by `(allocated, row, col, unallocated_kind)`.
fn psv_interps(
    d: &[u8],
    inputs: bool,
) -> Option<rustc_hash::FxHashMap<(bool, u32, u8, u8), u8>> {
    use crate::dxbc::u32_at;
    let info_sz = u32_at(d, 0).ok()? as usize;
    if info_sz < 36 || 4 + info_sz > d.len() {
        return None;
    }
    let in_el = usize::from(*d.get(4 + 28)?);
    let out_el = usize::from(*d.get(4 + 29)?);
    let mut pos = 4 + info_sz;
    let res_cnt = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if res_cnt > 0 {
        let res_sz = u32_at(d, pos).ok()? as usize;
        pos = pos.checked_add(4)?.checked_add(res_cnt.checked_mul(res_sz)?)?;
    }
    let str_len = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(str_len)?;
    let idx_cnt = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(idx_cnt.checked_mul(4)?)?;
    if pos >= d.len() {
        return Some(rustc_hash::FxHashMap::default());
    }
    let el_sz = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if el_sz < 14 {
        return None;
    }
    let (start, count) = if inputs { (0, in_el) } else { (in_el, out_el) };
    let end = start.checked_add(count)?;
    if pos.checked_add(end.checked_mul(el_sz)?)? > d.len() {
        return None;
    }
    let mut out = rustc_hash::FxHashMap::with_capacity_and_hasher(count, Default::default());
    for k in start..end {
        let e = &d[pos + k * el_sz..pos + (k + 1) * el_sz];
        let alloc = e[10] >> 6 & 1 != 0;
        let key = if alloc {
            (true, u32::from(e[9]), (e[10] >> 4) & 3, 0)
        } else {
            (false, 0, 0, e[11])
        };
        out.insert(key, e[13]);
    }
    Some(out)
}

/// The rows of an `ISG1`/`OSG1` part.
fn signature(part: &[u8]) -> Result<Vec<container::SigElement>, ShaderError> {
    use crate::dxbc::u32_at;
    let count = u32_at(part, 0)? as usize;
    let base = u32_at(part, 4)? as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = base + 32 * i;
        let name_at = u32_at(part, at + 4)? as usize;
        let name = part
            .get(name_at..)
            .and_then(|s| s.split(|&b| b == 0).next())
            .ok_or(ShaderError::Malformed("signature name out of bounds"))?;
        let mask = *part
            .get(at + 24)
            .ok_or(ShaderError::Malformed("truncated"))?;
        if u32_at(part, at + 28)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a minimum-precision signature element",
            });
        }
        if u32_at(part, at)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a signature element of another stream",
            });
        }
        let kind = match u32_at(part, at + 12)? {
            0 => 0,
            1 => 3,
            2 => 6,
            3 => 7,
            4 => 4,
            5 => 5,
            6 => 1,
            7 => 10,
            8 => 2,
            9 => 13,
            10 => 12,
            64 => 16,
            65 => 17,
            66 => 14,
            67 => 19,
            68 => 18,
            69 => 20,
            70 => 15,
            23 => 28, // barycentrics
            25 => 30, // cull primitive
            _ => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "a system value in the signature",
                });
            }
        };
        // 16-bit elements are declared 32-bit; reading or writing one
        // converts (16-bit values travel packed on the console).
        let raw = u32_at(part, at + 16)?;
        let comp = match (kind, raw) {
            // DXIL declares the front face a uint (the validator insists).
            (13, _) => 5,
            (_, 1 | 4) => 5,
            (_, 2 | 5) => 4,
            (_, 3 | 6) => 9,
            (_, c) => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: match c {
                        0 => "a signature element of unknown type",
                        _ => "a 64-bit signature element",
                    },
                });
            }
        };
        let register = u32_at(part, at + 20)?;
        out.push(container::SigElement {
            name: String::from_utf8_lossy(name).into_owned(),
            index: u32_at(part, at + 8)?,
            kind,
            comp,
            interp: 0,
            row: (register != u32::MAX).then_some(register),
            col: mask.trailing_zeros().min(3) as u8,
            cols: mask.count_ones().max(1) as u8,
            usage: 0,
            half: (4..=6).contains(&raw),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod no_live_quads_tests {
    use super::{NoLiveQuads, parse_no_live_quads, read_no_live_quads};

    const A: u64 = 0xc10e_7d95_d826_6d2a;
    const B: u64 = 0x43fc_2af1_f709_20f1;

    #[test]
    fn unset_takes_every_program_on_an_amd_host_and_none_on_another() {
        for unset in [None, Some(""), Some("  ")] {
            let asked = parse_no_live_quads(unset);
            assert_eq!(asked, NoLiveQuads::ByHost);
            assert!(asked.takes(true, A));
            assert!(!asked.takes(false, A));
        }
    }

    #[test]
    fn off_takes_none_and_all_takes_every_program_whatever_the_host() {
        for off in ["0", "off", "none", " OFF ", "false", "No"] {
            let asked = parse_no_live_quads(Some(off));
            assert_eq!(asked, NoLiveQuads::None, "{off:?}");
            assert!(!asked.takes(true, A) && !asked.takes(false, A));
        }
        for all in ["1", "on", "all", "All", "true", " YES "] {
            let asked = parse_no_live_quads(Some(all));
            assert_eq!(asked, NoLiveQuads::All, "{all:?}");
            assert!(asked.takes(true, A) && asked.takes(false, A));
        }
    }

    #[test]
    fn a_list_takes_the_programs_it_names_only_on_any_host() {
        let asked = parse_no_live_quads(Some(" C10E7D95D8266D2A , 43fc2af1f70920f1,c10e7d95d8266d2a,"));
        assert_eq!(asked, NoLiveQuads::Named(vec![B, A]));
        for amd in [false, true] {
            assert!(asked.takes(amd, A) && asked.takes(amd, B));
            assert!(!asked.takes(amd, A + 1));
        }
    }

    #[test]
    fn a_value_that_is_no_list_of_hashes_is_as_unset() {
        for bad in ["maybe", "c10e7d95", "c10e7d95d8266d2a,xyz", "c10e7d95d8266d2a;43fc2af1f70920f1", ",", "0,c10e7d95d8266d2a"] {
            assert_eq!(parse_no_live_quads(Some(bad)), NoLiveQuads::ByHost, "{bad:?}");
        }
    }

    #[test]
    fn hashes_may_be_written_with_0x() {
        let asked = parse_no_live_quads(Some("0xc10e7d95d8266d2a, 0X43FC2AF1F70920F1"));
        assert_eq!(asked, NoLiveQuads::Named(vec![B, A]));
        assert_eq!(parse_no_live_quads(Some("0XC10E7D95D8266D2A")), NoLiveQuads::Named(vec![A]));
        // Still 16 digits after the prefix.
        assert_eq!(parse_no_live_quads(Some("0xc10e7d95")), NoLiveQuads::ByHost);
        assert_eq!(parse_no_live_quads(Some("0x0c10e7d95d8266d2a")), NoLiveQuads::ByHost);
    }

    #[test]
    fn all_in_a_list_takes_every_program() {
        for all in ["all,c10e7d95d8266d2a", "c10e7d95d8266d2a, ALL", "yes,0x43fc2af1f70920f1", "all,xyz"] {
            let asked = parse_no_live_quads(Some(all));
            assert_eq!(asked, NoLiveQuads::All, "{all:?}");
            assert!(asked.takes(false, A) && asked.takes(true, B));
        }
    }

    #[test]
    fn the_entries_not_read_are_named_as_written() {
        let read = |value: &str| read_no_live_quads(Some(value)).1;
        assert_eq!(read("c10e7d95d8266d2a, XYZ ,c10e7d95"), ["XYZ", "c10e7d95"]);
        assert_eq!(read("all,Junk"), ["Junk"]);
        assert_eq!(read("0,c10e7d95d8266d2a"), ["0"]);
        // A word, a list of hashes or nothing leaves nothing unread.
        for read_all in ["", "0", "true", "all,c10e7d95d8266d2a", "0xc10e7d95d8266d2a,", ","] {
            assert!(read(read_all).is_empty(), "{read_all:?}");
        }
        assert!(read_no_live_quads(None).1.is_empty());
    }

    /// The cache's key holds the switch only where it takes a program, and one spelling of
    /// each choice: a host or run it changes nothing for keeps the translations it has, and
    /// one it changes something for is never served the other form's.
    #[test]
    fn the_cache_key_differs_exactly_where_the_translations_do() {
        let key = |value: Option<&str>, amd: bool| parse_no_live_quads(value).key(amd, false);
        // As before the switch: another vendor's host with it unset or off, an AMD host with it off.
        assert_eq!(key(None, false), None);
        assert_eq!(key(Some("0"), false), None);
        assert_eq!(key(Some("0"), true), None);
        // An older native AMD host's default is `all`, keyed as an explicit `all`.
        assert_eq!(key(None, true).as_deref(), Some("all"));
        assert_eq!(key(Some("ALL"), false), key(None, true));
        assert_eq!(key(Some("1"), true), key(None, true));
        assert_eq!(key(Some("yes"), false), key(None, true));
        assert_eq!(key(Some("all,c10e7d95d8266d2a"), false), key(None, true));
        // A list is keyed by its programs, however it is written.
        let list = key(Some("c10e7d95d8266d2a,43fc2af1f70920f1"), true);
        assert_eq!(list.as_deref(), Some("43fc2af1f70920f1,c10e7d95d8266d2a"));
        assert_eq!(key(Some(" 43FC2AF1F70920F1 ,c10e7d95d8266d2a, 43fc2af1f70920f1"), false), list);
        assert_eq!(key(Some("0x43fc2af1f70920f1,0XC10E7D95D8266D2A"), false), list);
        assert_ne!(list, key(Some("all"), true));
        assert_ne!(key(Some("c10e7d95d8266d2a"), true), list);
        // What is keyed takes programs, and what is not keyed takes none.
        for value in [None, Some("0"), Some("all"), Some("c10e7d95d8266d2a"), Some("junk")] {
            for amd in [false, true] {
                let asked = parse_no_live_quads(value);
                let takes_some = asked.takes(amd, A) || asked.takes(amd, B);
                assert_eq!(asked.key(amd, false).is_some(), takes_some, "{value:?} amd={amd}");
            }
        }
    }

    #[test]
    fn rdna4_keeps_helpers_only_by_default_on_native_amd_and_excludes_unsafe_programs() {
        let ordinary = 0x1111_2222_3333_4444;
        let auto = parse_no_live_quads(None);
        assert!(auto.keep_helpers_for(true, true, ordinary));
        assert!(!auto.keep_helpers_for(true, false, ordinary));
        assert!(!auto.keep_helpers_for(false, true, ordinary));
        for hash in super::AMD_UNSAFE_KILLS_GO_ON {
            assert!(auto.takes(true, hash));
            assert!(!auto.keep_helpers_for(true, true, hash));
        }
        for word in ["all", "1", "0", "1111222233334444", "43fc2af1f70920f1"] {
            let explicit = parse_no_live_quads(Some(word));
            assert!(!explicit.keep_helpers_for(true, true, ordinary), "{word}");
            assert_eq!(explicit.key(true, true), explicit.key(true, false));
        }
    }

    /// What a replacement is told ([`super::kills_leave_at_kill`]), for an ordinary program and an
    /// unsafe one on each kind of host: (native AMD, AMD, RDNA 4).
    #[test]
    fn kills_leave_at_the_kill_where_the_translation_has_them_leave() {
        let (ordinary, unsafe_one) = (0x1111_2222_3333_4444, 0x59b1_ba49_4f18_c894);
        let leaves = |value: Option<&str>, (native, amd, rdna4): (bool, bool, bool), hash| {
            parse_no_live_quads(value).leaves_at_kill(native, amd, rdna4, hash)
        };
        let (rdna4, older, wine, other) =
            ((true, true, true), (true, true, false), (false, true, true), (false, false, false));
        for (host, plain, listed) in
            [(rdna4, false, true), (older, true, true), (wine, false, true), (other, false, false)]
        {
            assert_eq!(leaves(None, host, ordinary), plain, "{host:?}");
            assert_eq!(leaves(None, host, unsafe_one), listed, "{host:?}");
            // An explicit choice holds on every host.
            for hash in [ordinary, unsafe_one] {
                assert!(leaves(Some("all"), host, hash), "{host:?}");
                assert!(!leaves(Some("0"), host, hash), "{host:?}");
            }
            assert!(leaves(Some("1111222233334444"), host, ordinary), "{host:?}");
            assert!(!leaves(Some("1111222233334444"), host, unsafe_one), "{host:?}");
        }
    }

    #[test]
    fn rdna4_cache_separates_export_from_early_exit_and_quad_reads() {
        let auto = parse_no_live_quads(None);
        let key = auto.key(true, true).unwrap();
        let exclusions = NoLiveQuads::Named(super::AMD_UNSAFE_KILLS_GO_ON.to_vec());
        assert_ne!(key, exclusions.key(true, true).unwrap());
        assert_ne!(key, NoLiveQuads::All.key(true, true).unwrap());
        assert_ne!(key, auto.key(true, false).unwrap());
        assert_eq!(auto.key(false, true), None);
        for hash in super::AMD_UNSAFE_KILLS_GO_ON {
            assert!(key.contains(&format!("{hash:016x}")));
        }
    }

    #[test]
    fn amd_unsafe_kills_go_on_list_is_sorted_and_matches_all_five_hashes() {
        assert!(super::AMD_UNSAFE_KILLS_GO_ON.windows(2).all(|w| w[0] < w[1]));
        for h in [
            0x35df_f737_5942_8365,
            0x43fc_2af1_f709_20f1,
            0x59b1_ba49_4f18_c894,
            0xb375_6505_5f2f_7d3b,
            0xc10e_7d95_d826_6d2a,
        ] {
            assert!(super::amd_unsafe_kills_go_on(h), "{h:016x}");
        }
        assert!(!super::amd_unsafe_kills_go_on(0x1111_2222_3333_4444));
    }

    #[test]
    fn amd_shader_opt_is_exact_unless_fast_fp_is_asked_for() {
        let prev_amd = super::lower::TEST_HOST_AMD.replace(Some(true));
        let prev_fp = super::lower::TEST_AMD_FAST_FP.replace(None);

        // AMD default: exact, neither FAST_FP nor FAST_MUL_LEGACY.
        assert!(super::amd_strict_fp());
        let opts = super::shader_opt();
        assert_eq!(opts & super::bitcode::opt::FAST_FP, 0);
        assert_eq!(opts & super::FAST_MUL_LEGACY, 0);

        // AMD with explicit REVIVE_AMD_FAST_FP=1: full 0x1f + FAST_MUL_LEGACY.
        super::lower::TEST_AMD_FAST_FP.set(Some(true));
        assert!(!super::amd_strict_fp());
        let opts = super::shader_opt();
        assert_ne!(opts & super::bitcode::opt::FAST_FP, 0);
        assert_ne!(opts & super::FAST_MUL_LEGACY, 0);

        // AMD with explicit REVIVE_AMD_FAST_FP=0: strict IEEE rollback.
        super::lower::TEST_AMD_FAST_FP.set(Some(false));
        assert!(super::amd_strict_fp());
        let opts = super::shader_opt();
        assert_eq!(opts & super::bitcode::opt::FAST_FP, 0);
        assert_eq!(opts & super::FAST_MUL_LEGACY, 0);

        // Non-AMD default: strict IEEE.
        super::lower::TEST_HOST_AMD.set(Some(false));
        super::lower::TEST_AMD_FAST_FP.set(None);
        assert!(!super::amd_strict_fp());
        let opts = super::shader_opt();
        assert_eq!(opts & super::bitcode::opt::FAST_FP, 0);
        assert_eq!(opts & super::FAST_MUL_LEGACY, 0);

        super::lower::TEST_HOST_AMD.set(prev_amd);
        super::lower::TEST_AMD_FAST_FP.set(prev_fp);
    }
}

#[cfg(test)]
mod exact_opt_tests {
    use super::{exact_opt, parse_exact_opt, with_exact_opt};

    #[test]
    fn exact_opt_is_on_unless_the_switch_says_off() {
        for on in [None, Some(""), Some("1"), Some(" 1 "), Some("on"), Some("yes"), Some("2")] {
            assert!(parse_exact_opt(on), "{on:?}");
        }
        for off in [Some("0"), Some(" 0\n"), Some("off"), Some("OFF"), Some("false"), Some("No")] {
            assert!(!parse_exact_opt(off), "{off:?}");
        }
    }

    #[test]
    fn with_exact_opt_overrides_this_thread_and_restores_it() {
        let before = exact_opt();
        assert!(!with_exact_opt(false, exact_opt));
        assert!(with_exact_opt(true, exact_opt));
        // Nested: the inner choice wins, the outer one comes back after it.
        with_exact_opt(false, || {
            assert!(with_exact_opt(true, exact_opt));
            assert!(!exact_opt());
        });
        assert_eq!(exact_opt(), before);
        // Restored on unwind too (a pipeline worker catches translation panics).
        let caught = std::panic::catch_unwind(|| with_exact_opt(!before, || panic!("translation fault")));
        assert!(caught.is_err());
        assert_eq!(exact_opt(), before);
        // Another thread does not see this thread's choice.
        with_exact_opt(!before, || {
            let other = std::thread::spawn(exact_opt).join().expect("thread");
            assert_eq!(other, before);
        });
    }

    #[test]
    fn exact_opt_is_a_keyed_switch() {
        assert!(crate::SWITCHES.contains(&"REVIVE_EXACT_OPT"));
    }
}

#[cfg(test)]
mod mesh_outputs_once_tests {
    use super::{mesh_outputs_once, mesh_outputs_once_on, parse_mesh_outputs_once, with_mesh_outputs_once};

    /// `REVIVE_MESH_OUTPUTS_ONCE`: on unless it says off, on an AMD card only; `here` on any.
    #[test]
    fn mesh_outputs_once_is_on_for_amd_unless_the_switch_says_off() {
        for on in [None, Some("1"), Some(" 1 "), Some("on"), Some("yes"), Some("2")] {
            assert_eq!(parse_mesh_outputs_once(on), (true, false), "{on:?}");
        }
        for off in [Some(""), Some("0"), Some("0 "), Some("off"), Some("OFF"), Some("false"), Some("No")] {
            assert_eq!(parse_mesh_outputs_once(off), (false, false), "{off:?}");
        }
        for here in [Some("here"), Some(" HERE\n")] {
            assert_eq!(parse_mesh_outputs_once(here), (true, true), "{here:?}");
        }
        for (asked, amd, on) in [
            ((true, false), true, true),
            ((true, false), false, false),
            ((true, true), false, true),
            ((true, true), true, true),
            ((false, false), true, false),
            ((false, false), false, false),
        ] {
            assert_eq!(mesh_outputs_once_on(asked, amd), on, "{asked:?} on an AMD card: {amd}");
        }
        assert!(crate::SWITCHES.contains(&"REVIVE_MESH_OUTPUTS_ONCE"));
    }

    #[test]
    fn with_mesh_outputs_once_overrides_this_thread_and_restores_it() {
        let before = mesh_outputs_once();
        assert!(!with_mesh_outputs_once(false, mesh_outputs_once));
        assert!(with_mesh_outputs_once(true, mesh_outputs_once));
        with_mesh_outputs_once(false, || {
            assert!(with_mesh_outputs_once(true, mesh_outputs_once));
            assert!(!mesh_outputs_once());
        });
        assert_eq!(mesh_outputs_once(), before);
        // Restored on unwind too (a pipeline worker catches translation panics).
        let caught = std::panic::catch_unwind(|| with_mesh_outputs_once(!before, || panic!("translation fault")));
        assert!(caught.is_err());
        assert_eq!(mesh_outputs_once(), before);
    }
}
