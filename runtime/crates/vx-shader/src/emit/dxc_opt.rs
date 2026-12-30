//! Selective LLVM optimization pass over emitted DXIL bitcode via
//! `dxcompiler.dll`'s `IDxcOptimizer` (`REVIVE_DXC_OPT`).
//!
//! `vx-shader` lifts console GFX10 ISA one instruction at a time and runs its
//! own exact clean-up passes (`emit::bitcode::opt`). Feeding complex multi-block
//! LLVM 3.7 DXIL bitcode through `IDxcOptimizer::RunOptimizer` with a
//! conservative, DXIL-1.6-safe, IEEE-strict pass pipeline simplifies cross-block
//! SSA phi webs, multi-term associative chains, and convergent CFG diamonds
//! (`-6.8%` to `-16.5%` bitcode shrinkage on heavy shaders) before container
//! assembly and caching in `shaders.data`.
//!
//! Four-mode `REVIVE_DXC_OPT` policy:
//! - `0` / `off` / `false` / `no`: completely disabled (`dxcompiler.dll` is not
//!   probed or loaded).
//! - Unset / empty / `auto` (default): run across all shaders whenever
//!   `dxcompiler.dll` is available (`DEFAULT_PASSES` below 80 console VGPRs,
//!   `PRESSURE_SAFE_PASSES` omitting `-licm` when `native_vgprs >= 80`,
//!   `preserve_vgpr_pressure`, or an `Aggressive*` block-local profile is
//!   active), degrading silently to `Off` when `dxcompiler.dll` is absent.
//! - `1` / `all` / `on` / `true` / `yes`: explicit force-all mode for A/B
//!   testing (`DEFAULT_PASSES` unless `preserve_vgpr_pressure` is set on the
//!   module).
//! - `selective`: cold-compile budget mode. Runs only on heavy multi-block
//!   (`>= 24` reachable blocks), low/moderate-VGPR (`< 88` console VGPRs,
//!   non-`Aggressive*`) modules (`DEFAULT_PASSES` below 80 VGPRs,
//!   `PRESSURE_SAFE_PASSES` omitting `-licm` on `NoHoist*` or `80..87` VGPRs),
//!   keeping the output only when it strictly shrinks bitcode (`< 170 ms` total
//!   cold-compile budget across the 19,058-shader corpus).
//!
//! Uses one-time process initialization of `dxcompiler.dll`'s pass registry
//! followed by lock-free thread-local `IDxcOptimizer` instances so parallel
//! shader translation workers never serialize on a global mutex.
//!
//! `dxcompiler.dll` is not bundled in the ReVIve portable zip
//! (`packaging/allowlist.txt`). If `dxcompiler.dll` is absent or refuses a
//! module, translation degrades silently with zero errors to the un-optimized
//! bitcode, and [`dxc_opt_cache_key`] folds the resolved effective mode plus
//! loaded `dxcompiler.dll` binary fingerprint into both `vx-gpu` `shader_cache`
//! and `pipeline::manifest`.
//!
//! `dxcompiler.dll` lookup order:
//! 1. `REVIVE_DXCOMPILER` if set and non-empty,
//! 2. beside the current executable,
//! 3. newest Windows Kits `bin\<version>\x64\dxcompiler.dll`,
//! 4. standard DLL search path (`dxcompiler.dll`).

#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::ffi::{OsString, c_void};
    use std::io::Read;
    use std::os::windows::ffi::OsStringExt;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetProcAddress, LoadLibraryW,
    };

    type Hresult = i32;
    type ModuleHandle = *mut c_void;

    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);

    // {AE2CD79F-CC22-453F-9B6B-B124E7A5204C}
    const CLSID_DXC_OPTIMIZER: Guid = Guid(
        0xae2c_d79f,
        0xcc22,
        0x453f,
        [0x9b, 0x6b, 0xb1, 0x24, 0xe7, 0xa5, 0x20, 0x4c],
    );
    // {25740E2E-9CBA-401B-9119-4FB42F39F270}
    const IID_IDXC_OPTIMIZER: Guid = Guid(
        0x2574_0e2e,
        0x9cba,
        0x401b,
        [0x91, 0x19, 0x4f, 0xb4, 0x2f, 0x39, 0xf2, 0x70],
    );

    type CreateInstance =
        unsafe extern "system" fn(*const Guid, *const Guid, *mut *mut c_void) -> Hresult;

    type Object = *mut *const usize;

    unsafe fn method<F: Copy>(obj: Object, slot: usize) -> F {
        // SAFETY: caller names a valid vtable slot of the COM interface.
        unsafe { std::mem::transmute_copy(&*(*obj).add(slot)) }
    }

    unsafe fn release(obj: Object) {
        if !obj.is_null() {
            // SAFETY: slot 2 of every COM interface is IUnknown::Release.
            unsafe { method::<unsafe extern "system" fn(Object) -> u32>(obj, 2)(obj) };
        }
    }

    #[repr(C)]
    struct Blob {
        vtable: *const BlobVtable,
        data: *const u8,
        len: usize,
    }

    const IUNKNOWN: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46];
    const IDXC_BLOB: [u8; 16] = [
        0x08, 0xfb, 0xa5, 0x8b, 0x95, 0x51, 0xe2, 0x40, 0xac, 0x58, 0x0d, 0x98, 0x9c, 0x3a, 0x01,
        0x02,
    ];

    unsafe extern "system" fn blob_qi(
        this: *mut Blob,
        iid: *const [u8; 16],
        out: *mut *mut c_void,
    ) -> Hresult {
        // SAFETY: caller provides valid pointers.
        unsafe {
            if *iid == IUNKNOWN || *iid == IDXC_BLOB {
                *out = this.cast();
                0
            } else {
                *out = std::ptr::null_mut();
                0x8000_4002_u32 as i32 // E_NOINTERFACE
            }
        }
    }

    unsafe extern "system" fn blob_ref(_: *mut Blob) -> u32 {
        1
    }

    unsafe extern "system" fn blob_ptr(this: *mut Blob) -> *const u8 {
        // SAFETY: `this` is our stack-allocated Blob.
        unsafe { (*this).data }
    }

    unsafe extern "system" fn blob_len(this: *mut Blob) -> usize {
        // SAFETY: `this` is our stack-allocated Blob.
        unsafe { (*this).len }
    }

    #[repr(C)]
    struct BlobVtable {
        qi: unsafe extern "system" fn(*mut Blob, *const [u8; 16], *mut *mut c_void) -> Hresult,
        add_ref: unsafe extern "system" fn(*mut Blob) -> u32,
        release: unsafe extern "system" fn(*mut Blob) -> u32,
        ptr: unsafe extern "system" fn(*mut Blob) -> *const u8,
        len: unsafe extern "system" fn(*mut Blob) -> usize,
    }

    static BLOB_VTABLE: BlobVtable = BlobVtable {
        qi: blob_qi,
        add_ref: blob_ref,
        release: blob_ref,
        ptr: blob_ptr,
        len: blob_len,
    };

    /// Conservative, DXIL-1.6-safe, IEEE-strict LLVM passes for low/moderate-VGPR
    /// programs.
    ///
    /// Uses `-simplify-inst` instead of raw `-instcombine` because LLVM's
    /// `-instcombine` can synthesize non-DXIL intrinsics such as
    /// `llvm.bswap.i32` on byte-permute patterns (`v_perm_b32`).
    pub const DEFAULT_PASSES: &[&str] = &[
        "-early-cse",
        "-sccp",
        "-simplify-inst",
        "-reassociate",
        "-simplifycfg",
        "-gvn",
        "-licm",
        "-correlated-propagation",
        "-bdce",
        "-simplify-inst",
        "-simplifycfg",
        "-adce",
        "-dce",
        "-strip-dead-prototypes",
        "-globaldce",
    ];

    /// Register-pressure-safe, DXIL-1.6-safe, IEEE-strict LLVM passes for
    /// `LicmMode::None` (`NoHoist*` / `Aggressive*`) and `>= 80` VGPR programs
    /// ([`super::PRESSURE_SAFE_NATIVE_VGPRS`] under [`super::DxcOptMode::Auto`],
    /// or `80..87` under [`super::DxcOptMode::Selective`]).
    ///
    /// Retains `-early-cse`, `-sccp`, `-simplify-inst`, `-reassociate`,
    /// `-simplifycfg`, and `-gvn` for full SSA simplification while omitting
    /// `-licm` so LLVM does not re-hoist loop-invariant `cbufferLoadLegacy` /
    /// ALU expressions across high-VGPR loops.
    pub const PRESSURE_SAFE_PASSES: &[&str] = &[
        "-early-cse",
        "-sccp",
        "-simplify-inst",
        "-reassociate",
        "-simplifycfg",
        "-gvn",
        "-correlated-propagation",
        "-bdce",
        "-simplify-inst",
        "-simplifycfg",
        "-adce",
        "-dce",
        "-strip-dead-prototypes",
        "-globaldce",
    ];

    #[derive(Clone, Copy)]
    pub(super) struct RuntimeInfo {
        pub pass_count: u32,
        pub dll_size: u64,
        pub pe_head_digest: [u8; 32],
    }

    struct LoadedRuntime {
        create: CreateInstance,
        info: RuntimeInfo,
    }

    /// Fingerprints the actually loaded `dxcompiler.dll` module (`file size` +
    /// BLAKE3 of its first 4096 DOS/PE/COFF header bytes) once per process.
    fn fingerprint_loaded_module(module: ModuleHandle) -> (u64, [u8; 32]) {
        const ROOM: usize = 32_768;
        let mut buf = vec![0u16; ROOM];
        // SAFETY: `module` is a live HMODULE returned by `LoadLibraryW`, and `buf` holds `ROOM` u16s.
        let len = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), ROOM as u32) } as usize;
        let Some(slice) = buf.get(..len).filter(|s| !s.is_empty() && s.len() < ROOM) else {
            return (0, [0u8; 32]);
        };
        let path = PathBuf::from(OsString::from_wide(slice));
        let dll_size = std::fs::metadata(&path).map_or(0, |m| m.len());
        let mut head = [0u8; 4096];
        let pe_head_digest = match std::fs::File::open(&path) {
            Ok(mut f) => {
                let mut read = 0usize;
                while read < head.len() {
                    match f.read(&mut head[read..]) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => read += n,
                    }
                }
                *blake3::hash(&head[..read]).as_bytes()
            }
            Err(_) => [0u8; 32],
        };
        (dll_size, pe_head_digest)
    }

    /// Numeric Windows Kits SDK version key (`...\bin\<version>\x64\dxcompiler.dll`)
    /// so 5-digit builds (`10.0.26100.0`) sort above 4-digit builds (`10.0.9999.0`).
    pub(super) fn kit_version_key(dxcompiler_path: &Path) -> [u32; 4] {
        let Some(ver_os) = dxcompiler_path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
        else {
            return [0; 4];
        };
        let ver = ver_os.to_string_lossy();
        let mut parts = [0u32; 4];
        for (dst, seg) in parts.iter_mut().zip(ver.split('.')) {
            let Ok(n) = seg.parse::<u32>() else {
                return [0; 4];
            };
            *dst = n;
        }
        parts
    }

    /// Cached `DxcCreateInstance` entry point and binary identity loaded once per
    /// process, with one warm-up `IDxcOptimizer` pass-registry query completed
    /// inside `OnceLock` so concurrent thread-local optimizers never race on
    /// first-use LLVM `PassRegistry` initialization.
    fn loaded_runtime() -> Option<&'static LoadedRuntime> {
        static RUNTIME: OnceLock<Option<LoadedRuntime>> = OnceLock::new();
        RUNTIME
            .get_or_init(|| {
                let (create, module) =
                    load_create_instance_with_module(DxcOptimizer::default_path().as_deref())
                        .ok()?;
                let warm = DxcOptimizer::from_create(create).ok()?;
                let pass_count = warm.available_pass_count().ok()?;
                if pass_count == 0 {
                    return None;
                }
                drop(warm);
                let (dll_size, pe_head_digest) = fingerprint_loaded_module(module);
                Some(LoadedRuntime {
                    create,
                    info: RuntimeInfo {
                        pass_count,
                        dll_size,
                        pe_head_digest,
                    },
                })
            })
            .as_ref()
    }

    pub(super) fn runtime_info() -> Option<RuntimeInfo> {
        loaded_runtime().map(|r| r.info)
    }

    fn create_instance_fn() -> Option<CreateInstance> {
        loaded_runtime().map(|r| r.create)
    }

    fn load_create_instance_with_module(
        path: Option<&Path>,
    ) -> Result<(CreateInstance, ModuleHandle), String> {
        let name: Vec<u16> = path
            .map_or_else(|| "dxcompiler.dll".into(), |p| p.as_os_str().to_owned())
            .to_string_lossy()
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: NUL-terminated UTF-16 DLL path, standard Win32 loader calls.
        unsafe {
            let module = LoadLibraryW(name.as_ptr());
            if module.is_null() {
                return Err(format!("cannot load {}", String::from_utf16_lossy(&name)));
            }
            let proc = GetProcAddress(module, c"DxcCreateInstance".as_ptr().cast())
                .ok_or("dxcompiler.dll lacks DxcCreateInstance")?;
            let create = std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                CreateInstance,
            >(proc);
            Ok((create, module))
        }
    }

    fn load_create_instance(path: Option<&Path>) -> Result<CreateInstance, String> {
        load_create_instance_with_module(path).map(|(create, _)| create)
    }

    pub struct DxcOptimizer {
        object: Object,
    }

    impl DxcOptimizer {
        /// Where `dxcompiler.dll` is searched for by default.
        pub fn default_path() -> Option<PathBuf> {
            if let Some(p) = std::env::var_os("REVIVE_DXCOMPILER")
                && !p.is_empty()
            {
                return Some(p.into());
            }
            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                let beside = dir.join("dxcompiler.dll");
                if beside.exists() {
                    return Some(beside);
                }
            }
            let kits = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
            let mut versions: Vec<PathBuf> = std::fs::read_dir(&kits)
                .ok()?
                .filter_map(Result::ok)
                .map(|e| e.path().join(r"x64\dxcompiler.dll"))
                .filter(|p| p.exists())
                .collect();
            versions.sort_by(|a, b| {
                kit_version_key(a)
                    .cmp(&kit_version_key(b))
                    .then_with(|| a.cmp(b))
            });
            versions.pop()
        }

        /// Loads `IDxcOptimizer` from `path` (or `dxcompiler.dll` on the DLL search path).
        pub fn load(path: Option<&Path>) -> Result<Self, String> {
            let create = load_create_instance(path)?;
            Self::from_create(create)
        }

        fn from_create(create: CreateInstance) -> Result<Self, String> {
            // SAFETY: COM factory call returning an owned IDxcOptimizer pointer.
            unsafe {
                let mut object = std::ptr::null_mut();
                let hr = create(&CLSID_DXC_OPTIMIZER, &IID_IDXC_OPTIMIZER, &mut object);
                if hr < 0 || object.is_null() {
                    return Err(format!("DxcCreateInstance(optimizer) failed: {hr:#x}"));
                }
                Ok(DxcOptimizer {
                    object: object.cast(),
                })
            }
        }

        /// Queries `IDxcOptimizer::GetAvailablePassCount` (vtable slot 3),
        /// warming DXC's internal LLVM pass registry.
        pub fn available_pass_count(&self) -> Result<u32, String> {
            // SAFETY: IDxcOptimizer::GetAvailablePassCount is vtable slot 3.
            unsafe {
                let mut count = 0u32;
                let get_count: unsafe extern "system" fn(Object, *mut u32) -> Hresult =
                    method(self.object, 3);
                let hr = get_count(self.object, &mut count);
                if hr < 0 {
                    Err(format!("IDxcOptimizer::GetAvailablePassCount failed: {hr:#x}"))
                } else {
                    Ok(count)
                }
            }
        }

        /// Runs the named LLVM pass options on raw LLVM 3.7 DXIL `bitcode` and
        /// returns the optimized bitcode bytes.
        pub fn optimize(&mut self, bitcode: &[u8], passes: &[&str]) -> Result<Vec<u8>, String> {
            let mut blob = Blob {
                vtable: &BLOB_VTABLE,
                data: bitcode.as_ptr(),
                len: bitcode.len(),
            };
            let wide_opts: Vec<Vec<u16>> = passes
                .iter()
                .map(|s| s.encode_utf16().chain([0]).collect())
                .collect();
            let opt_ptrs: Vec<*const u16> = wide_opts.iter().map(|w| w.as_ptr()).collect();

            // SAFETY: IDxcOptimizer::RunOptimizer is vtable slot 5:
            // (this, pBlob, ppOptions, optionCount, ppOutputModule, ppOutputText).
            unsafe {
                let mut out_mod: Object = std::ptr::null_mut();
                let run: unsafe extern "system" fn(
                    Object,
                    *mut Blob,
                    *const *const u16,
                    u32,
                    *mut Object,
                    *mut Object,
                ) -> Hresult = method(self.object, 5);
                let hr = run(
                    self.object,
                    &mut blob,
                    opt_ptrs.as_ptr(),
                    opt_ptrs.len() as u32,
                    &mut out_mod,
                    std::ptr::null_mut(),
                );
                if hr < 0 || out_mod.is_null() {
                    if !out_mod.is_null() {
                        release(out_mod);
                    }
                    return Err(format!("IDxcOptimizer::RunOptimizer failed: {hr:#x}"));
                }
                let ptr: unsafe extern "system" fn(Object) -> *const u8 = method(out_mod, 3);
                let len: unsafe extern "system" fn(Object) -> usize = method(out_mod, 4);
                let bytes = std::slice::from_raw_parts(ptr(out_mod), len(out_mod));
                let result = if bytes.len() >= 4
                    && bytes.len() % 4 == 0
                    && bytes[..4] == [0x42, 0x43, 0xC0, 0xDE]
                {
                    Ok(bytes.to_vec())
                } else {
                    Err(format!(
                        "IDxcOptimizer returned non-bitcode output ({} bytes)",
                        bytes.len()
                    ))
                };
                release(out_mod);
                result
            }
        }
    }

    impl Drop for DxcOptimizer {
        fn drop(&mut self) {
            // SAFETY: we own one COM reference.
            unsafe { release(self.object) };
        }
    }

    thread_local! {
        static TLS_OPT: RefCell<Option<Option<DxcOptimizer>>> = const { RefCell::new(None) };
    }

    /// Runs `DEFAULT_PASSES` (or `PRESSURE_SAFE_PASSES` when
    /// `preserve_vgpr_pressure` is true) on `bitcode` using a lock-free
    /// thread-local `IDxcOptimizer` instance (initialized after one-time
    /// `OnceLock` registry warm-up). Returns `None` if `dxcompiler.dll` is
    /// unavailable or rejects the module.
    pub fn optimize_bitcode_for_pressure(
        bitcode: &[u8],
        preserve_vgpr_pressure: bool,
    ) -> Option<Vec<u8>> {
        let create = create_instance_fn()?;
        let passes = if preserve_vgpr_pressure {
            PRESSURE_SAFE_PASSES
        } else {
            DEFAULT_PASSES
        };
        TLS_OPT.with(|cell| {
            let mut slot = cell.borrow_mut();
            let opt = slot.get_or_insert_with(|| DxcOptimizer::from_create(create).ok());
            opt.as_mut()?.optimize(bitcode, passes).ok()
        })
    }

    /// Runs `DEFAULT_PASSES` on `bitcode` using a lock-free thread-local
    /// `IDxcOptimizer` instance.
    pub fn optimize_bitcode(bitcode: &[u8]) -> Option<Vec<u8>> {
        optimize_bitcode_for_pressure(bitcode, false)
    }
}

#[cfg(windows)]
pub use win::{
    DEFAULT_PASSES, DxcOptimizer, PRESSURE_SAFE_PASSES, optimize_bitcode,
    optimize_bitcode_for_pressure,
};

#[cfg(not(windows))]
pub fn optimize_bitcode(_bitcode: &[u8]) -> Option<Vec<u8>> {
    None
}

#[cfg(not(windows))]
pub fn optimize_bitcode_for_pressure(
    _bitcode: &[u8],
    _preserve_vgpr_pressure: bool,
) -> Option<Vec<u8>> {
    None
}

/// Mode for `REVIVE_DXC_OPT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DxcOptMode {
    /// `REVIVE_DXC_OPT=0` / `off` / `false` / `no`: completely disabled.
    Off = 0,
    /// Unset / empty / `auto` (default): run across all shaders whenever
    /// `dxcompiler.dll` is available (selecting `PRESSURE_SAFE_PASSES` without
    /// `-licm` whenever `native_vgprs >= 80`, `preserve_vgpr_pressure`, or
    /// `forbid_cross_block_cse` holds), degrading silently when absent.
    Auto = 1,
    /// `REVIVE_DXC_OPT=1` / `all` / `on` / `true` / `yes`: force optimization
    /// across all shaders (`DEFAULT_PASSES` unless `preserve_vgpr_pressure` is set).
    All = 2,
    /// `REVIVE_DXC_OPT=selective`: selective optimization on heavy
    /// multi-block, low/moderate-VGPR modules with a strict bitcode-shrink guard.
    Selective = 3,
}

impl DxcOptMode {
    /// Parses `REVIVE_DXC_OPT`. Unset, empty, `"auto"`, or unknown values
    /// select [`Self::Auto`].
    pub fn parse(raw: Option<&str>) -> Self {
        let Some(s) = raw else {
            return Self::Auto;
        };
        match s.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" => Self::Off,
            "1" | "all" | "on" | "true" | "yes" => Self::All,
            "selective" => Self::Selective,
            "" | "auto" => Self::Auto,
            _ => Self::Auto,
        }
    }
}

/// Minimum reachable live basic blocks for [`DxcOptMode::Selective`] to run
/// `IDxcOptimizer`.
///
/// Single-block and shallow (`< 24` block) programs are skipped only in
/// [`DxcOptMode::Selective`]; [`DxcOptMode::Auto`] optimizes all block counts.
pub const MIN_AUTO_BLOCKS: usize = 24;

/// Exclusive console GFX10 VGPR ceiling (`native_vgprs < 88`) for
/// [`DxcOptMode::Selective`].
///
/// [`DxcOptMode::Auto`] instead optimizes all VGPR counts while switching to
/// `PRESSURE_SAFE_PASSES` (omitting `-licm`) at `>=`
/// [`PRESSURE_SAFE_NATIVE_VGPRS`].
pub const MAX_AUTO_NATIVE_VGPRS: u32 = 88;

/// Console GFX10 VGPR count at or above which [`DxcOptMode::Auto`] and
/// [`DxcOptMode::Selective`] always run `PRESSURE_SAFE_PASSES` (omitting
/// `-licm`).
pub const PRESSURE_SAFE_NATIVE_VGPRS: u32 = 80;

/// Deterministic IR complexity and register-pressure summary of an emitted
/// module evaluated by [`plan_optimization`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DxcOptModuleStats {
    /// Live basic blocks reachable from entry block `0`.
    pub reachable_blocks: usize,
    /// Pre-DXC LLVM 3.7 bitcode length in bytes.
    pub bitcode_bytes: usize,
    /// Console GFX10 VGPR demand declared by the shader binary (`None` for synthetic modules).
    pub native_vgprs: Option<u32>,
    /// Whether `emit::bitcode::opt` disabled loop hoisting (`LicmMode::None`, e.g. `NoHoist*`).
    pub preserve_vgpr_pressure: bool,
    /// Whether the resolved [`OptProfile`](crate::emit::by_hash::OptProfile) restricts CSE
    /// strictly to single basic blocks (`Aggressive*`).
    pub forbid_cross_block_cse: bool,
}

/// Pass-pipeline and post-DXC acceptance policy selected by [`plan_optimization`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DxcOptPlan {
    /// Use `PRESSURE_SAFE_PASSES` (omitting `-licm`) instead of `DEFAULT_PASSES`.
    pub pressure_safe: bool,
    /// Keep DXC output only when `opt_bc.len() < bitcode.len()`.
    pub require_shrink: bool,
}

/// Decides whether `IDxcOptimizer` should run under `mode` for a module with
/// `stats`, and selects its pass pipeline and size-regression guard.
pub fn plan_optimization(mode: DxcOptMode, stats: DxcOptModuleStats) -> Option<DxcOptPlan> {
    if stats.bitcode_bytes < 4 {
        return None;
    }
    match mode {
        DxcOptMode::Off => None,
        DxcOptMode::Auto => {
            let pressure_safe = stats.preserve_vgpr_pressure
                || stats.forbid_cross_block_cse
                || stats
                    .native_vgprs
                    .is_some_and(|v| v >= PRESSURE_SAFE_NATIVE_VGPRS);
            Some(DxcOptPlan {
                pressure_safe,
                require_shrink: false,
            })
        }
        DxcOptMode::All => Some(DxcOptPlan {
            pressure_safe: stats.preserve_vgpr_pressure,
            require_shrink: false,
        }),
        DxcOptMode::Selective => {
            if stats.reachable_blocks < MIN_AUTO_BLOCKS
                || stats.forbid_cross_block_cse
                || stats.native_vgprs.is_some_and(|v| v >= MAX_AUTO_NATIVE_VGPRS)
            {
                return None;
            }
            let pressure_safe = stats.preserve_vgpr_pressure
                || stats
                    .native_vgprs
                    .is_some_and(|v| v >= PRESSURE_SAFE_NATIVE_VGPRS);
            Some(DxcOptPlan {
                pressure_safe,
                require_shrink: true,
            })
        }
    }
}

/// Checks whether an optimized bitcode buffer of `opt_len` bytes passes `plan`'s
/// size-regression guard against `raw_len`.
#[inline]
pub fn accepts_optimized_len(plan: DxcOptPlan, raw_len: usize, opt_len: usize) -> bool {
    opt_len >= 4 && opt_len % 4 == 0 && (!plan.require_shrink || opt_len < raw_len)
}

/// Resolved runtime `IDxcOptimizer` identity folded into both
/// `vx_gpu::shader_cache::build` and `vx_gpu::pipeline::manifest::translation_settings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DxcOptCacheIdentity {
    /// Effective mode after probing `dxcompiler.dll` (`Off` when disabled or when
    /// `dxcompiler.dll` is absent/unusable, as in portable zip installs without a
    /// Windows SDK).
    pub effective_mode: DxcOptMode,
    /// Byte length of the loaded `dxcompiler.dll` (`0` when `effective_mode == Off`).
    pub dll_size: u64,
    /// Available LLVM pass count reported by `IDxcOptimizer::GetAvailablePassCount`
    /// (`0` when `effective_mode == Off`).
    pub pass_count: u32,
    /// BLAKE3 digest of the loaded `dxcompiler.dll`'s first 4096 PE header bytes
    /// (`[0; 32]` when `effective_mode == Off`).
    pub pe_head_digest: [u8; 32],
}

impl DxcOptCacheIdentity {
    /// Canonical identity when `REVIVE_DXC_OPT=0` or `dxcompiler.dll` is absent.
    pub const OFF: Self = Self {
        effective_mode: DxcOptMode::Off,
        dll_size: 0,
        pass_count: 0,
        pe_head_digest: [0u8; 32],
    };

    /// Fixed-width 32-byte BLAKE3 digest of this resolved runtime identity.
    pub fn digest(&self) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        h.update(b"vx-dxc-opt-v1");
        h.update(&[self.effective_mode as u8]);
        h.update(&self.dll_size.to_le_bytes());
        h.update(&self.pass_count.to_le_bytes());
        h.update(&self.pe_head_digest);
        *h.finalize().as_bytes()
    }
}

#[cfg(test)]
thread_local! {
    static TEST_DXC_OPT_MODE: std::cell::Cell<Option<DxcOptMode>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_test_dxc_opt_mode<R>(mode: DxcOptMode, f: impl FnOnce() -> R) -> R {
    crate::with_translation_setting(&TEST_DXC_OPT_MODE, Some(mode), f)
}

/// Configured `REVIVE_DXC_OPT` mode (before probing `dxcompiler.dll`).
///
/// Under `#[cfg(test)]`, defaults to [`DxcOptMode::Off`] unless overridden via
/// [`with_test_dxc_opt_mode`] so unit tests inspecting raw unabbreviated
/// `bitcode::write` records remain deterministic across host SDK setups.
pub fn dxc_opt_mode() -> DxcOptMode {
    #[cfg(test)]
    {
        TEST_DXC_OPT_MODE.get().unwrap_or(DxcOptMode::Off)
    }
    #[cfg(not(test))]
    {
        static MODE: std::sync::OnceLock<DxcOptMode> = std::sync::OnceLock::new();
        *MODE.get_or_init(|| {
            let raw = std::env::var_os("REVIVE_DXC_OPT");
            let lossy = raw.as_ref().map(|v| v.to_string_lossy());
            DxcOptMode::parse(lossy.as_deref())
        })
    }
}

/// Whether a usable `dxcompiler.dll` exposing `IDxcOptimizer` is available on this host.
pub fn dxc_opt_available() -> bool {
    #[cfg(windows)]
    {
        win::runtime_info().is_some()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Effective `IDxcOptimizer` mode for this process (`Off` when explicitly disabled
/// or when `dxcompiler.dll` is unavailable). Never loads `dxcompiler.dll` when
/// `REVIVE_DXC_OPT` is `Off`.
pub fn dxc_opt_effective_mode() -> DxcOptMode {
    let mode = dxc_opt_mode();
    if mode == DxcOptMode::Off {
        return DxcOptMode::Off;
    }
    if dxc_opt_available() {
        mode
    } else {
        DxcOptMode::Off
    }
}

/// Whether `IDxcOptimizer` is active and `dxcompiler.dll` is available
/// (`dxc_opt_effective_mode() != DxcOptMode::Off`).
pub fn dxc_opt_enabled() -> bool {
    dxc_opt_effective_mode() != DxcOptMode::Off
}

/// Resolved runtime `IDxcOptimizer` identity for cache-key isolation.
pub fn dxc_opt_cache_identity() -> DxcOptCacheIdentity {
    let mode = dxc_opt_mode();
    if mode == DxcOptMode::Off {
        return DxcOptCacheIdentity::OFF;
    }
    #[cfg(windows)]
    {
        match win::runtime_info() {
            Some(info) => DxcOptCacheIdentity {
                effective_mode: mode,
                dll_size: info.dll_size,
                pass_count: info.pass_count,
                pe_head_digest: info.pe_head_digest,
            },
            None => DxcOptCacheIdentity::OFF,
        }
    }
    #[cfg(not(windows))]
    {
        DxcOptCacheIdentity::OFF
    }
}

/// 32-byte BLAKE3 digest of [`dxc_opt_cache_identity`], hashed into both
/// `vx_gpu::shader_cache::build` and `vx_gpu::pipeline::manifest::translation_settings`.
pub fn dxc_opt_cache_key() -> [u8; 32] {
    #[cfg(test)]
    if TEST_DXC_OPT_MODE.get().is_some() {
        return dxc_opt_cache_identity().digest();
    }
    static KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    *KEY.get_or_init(|| dxc_opt_cache_identity().digest())
}

/// Counts live basic blocks reachable from entry block `0` in `m`.
///
/// `Module` retains unreachable dead blocks in its arena after branch folding
/// and jump forwarding (`Module::write` serializes only blocks reachable from
/// `0`), so walking `Module::term` from `0` measures actual emitted CFG size.
pub(crate) fn reachable_block_count(m: &super::bitcode::Module) -> usize {
    let total = m.block_count();
    if total == 0 {
        return 0;
    }
    let mut seen = vec![false; total];
    let mut stack = Vec::with_capacity(total.min(64));
    seen[0] = true;
    stack.push(0);
    let mut count = 0usize;
    while let Some(b) = stack.pop() {
        count += 1;
        match m.term(b) {
            Some(super::bitcode::Term::Br(t)) => {
                if t < total && !seen[t] {
                    seen[t] = true;
                    stack.push(t);
                }
            }
            Some(super::bitcode::Term::CondBr(_, t, f)) => {
                if t < total && !seen[t] {
                    seen[t] = true;
                    stack.push(t);
                }
                if f < total && !seen[f] {
                    seen[f] = true;
                    stack.push(f);
                }
            }
            Some(super::bitcode::Term::Ret) | None => {}
        }
    }
    count
}

fn is_aggressive_block_local_profile(p: super::by_hash::OptProfile) -> bool {
    matches!(
        p,
        super::by_hash::OptProfile::Aggressive
            | super::by_hash::OptProfile::AggressiveRemat
            | super::by_hash::OptProfile::AggressiveSinkRemat
            | super::by_hash::OptProfile::AggressiveSinkRematWide
    )
}

/// Runs `IDxcOptimizer` on `bitcode` emitted from `m` when eligible under
/// [`dxc_opt_effective_mode`], enforcing strict bitcode shrinkage in
/// [`DxcOptMode::Selective`].
pub(crate) fn optimize_emitted_module(
    m: &super::bitcode::Module,
    bitcode: &[u8],
) -> Option<Vec<u8>> {
    let mode = dxc_opt_effective_mode();
    let stats = match mode {
        DxcOptMode::Off => return None,
        DxcOptMode::Selective => {
            if m.block_count() < MIN_AUTO_BLOCKS
                || m.native_vgprs.is_some_and(|v| v >= MAX_AUTO_NATIVE_VGPRS)
            {
                return None;
            }
            let forbid_cross_block_cse =
                is_aggressive_block_local_profile(super::by_hash::current_opt_profile());
            if forbid_cross_block_cse {
                return None;
            }
            DxcOptModuleStats {
                reachable_blocks: reachable_block_count(m),
                bitcode_bytes: bitcode.len(),
                native_vgprs: m.native_vgprs,
                preserve_vgpr_pressure: m.preserve_vgpr_pressure,
                forbid_cross_block_cse,
            }
        }
        DxcOptMode::Auto => DxcOptModuleStats {
            reachable_blocks: m.block_count(),
            bitcode_bytes: bitcode.len(),
            native_vgprs: m.native_vgprs,
            preserve_vgpr_pressure: m.preserve_vgpr_pressure,
            forbid_cross_block_cse: is_aggressive_block_local_profile(
                super::by_hash::current_opt_profile(),
            ),
        },
        DxcOptMode::All => DxcOptModuleStats {
            reachable_blocks: m.block_count(),
            bitcode_bytes: bitcode.len(),
            native_vgprs: m.native_vgprs,
            preserve_vgpr_pressure: m.preserve_vgpr_pressure,
            forbid_cross_block_cse: false,
        },
    };
    let plan = plan_optimization(mode, stats)?;
    let opt_bc = optimize_bitcode_for_pressure(bitcode, plan.pressure_safe)?;
    accepts_optimized_len(plan, bitcode.len(), opt_bc.len()).then_some(opt_bc)
}

#[cfg(test)]
mod mode_tests {
    use super::*;
    use crate::emit::bitcode::{Module, Term, pred};

    #[test]
    fn dxc_opt_mode_parses_all_tristate_values() {
        for auto_val in [
            None,
            Some(""),
            Some("   "),
            Some("auto"),
            Some("AUTO"),
            Some("Auto\n"),
            Some("unknown"),
        ] {
            assert_eq!(DxcOptMode::parse(auto_val), DxcOptMode::Auto);
        }
        for off_val in ["0", "off", "OFF", "false", "False", "no", " NO "] {
            assert_eq!(DxcOptMode::parse(Some(off_val)), DxcOptMode::Off);
        }
        for all_val in ["1", "all", "ALL", "on", "ON", "true", "True", "yes", " YES "] {
            assert_eq!(DxcOptMode::parse(Some(all_val)), DxcOptMode::All);
        }
        for sel_val in ["selective", "SELECTIVE", " Selective "] {
            assert_eq!(DxcOptMode::parse(Some(sel_val)), DxcOptMode::Selective);
        }
    }

    #[test]
    fn auto_and_selective_eligibility_policies() {
        for blocks in [0, 1, 12, 23] {
            let s = DxcOptModuleStats {
                reachable_blocks: blocks,
                bitcode_bytes: 2048,
                native_vgprs: Some(32),
                preserve_vgpr_pressure: false,
                forbid_cross_block_cse: false,
            };
            assert_eq!(plan_optimization(DxcOptMode::Selective, s), None);
            for full_mode in [DxcOptMode::Auto, DxcOptMode::All] {
                assert_eq!(
                    plan_optimization(full_mode, s),
                    Some(DxcOptPlan {
                        pressure_safe: false,
                        require_shrink: false,
                    })
                );
            }
            assert_eq!(plan_optimization(DxcOptMode::Off, s), None);
        }

        // Corpus multi-block winners (< 80 VGPRs -> DEFAULT_PASSES + require_shrink under Selective).
        for (vgprs, blocks) in [(49, 1605), (62, 38), (70, 32), (26, 36), (48, 47), (79, 24)] {
            let s = DxcOptModuleStats {
                reachable_blocks: blocks,
                bitcode_bytes: 8192,
                native_vgprs: Some(vgprs),
                preserve_vgpr_pressure: false,
                forbid_cross_block_cse: false,
            };
            assert_eq!(
                plan_optimization(DxcOptMode::Selective, s),
                Some(DxcOptPlan {
                    pressure_safe: false,
                    require_shrink: true,
                })
            );
        }

        // [80, 88) VGPRs or NoHoistWide (preserve_vgpr_pressure) -> PRESSURE_SAFE_PASSES under
        // both Selective (with require_shrink) and Auto (without require_shrink), while All only
        // follows preserve_vgpr_pressure.
        for (vgprs, preserve) in [(80, false), (84, false), (87, false), (68, true)] {
            let s = DxcOptModuleStats {
                reachable_blocks: 32,
                bitcode_bytes: 8192,
                native_vgprs: Some(vgprs),
                preserve_vgpr_pressure: preserve,
                forbid_cross_block_cse: false,
            };
            assert_eq!(
                plan_optimization(DxcOptMode::Selective, s),
                Some(DxcOptPlan {
                    pressure_safe: true,
                    require_shrink: true,
                })
            );
            assert_eq!(
                plan_optimization(DxcOptMode::Auto, s),
                Some(DxcOptPlan {
                    pressure_safe: true,
                    require_shrink: false,
                })
            );
            assert_eq!(
                plan_optimization(DxcOptMode::All, s),
                Some(DxcOptPlan {
                    pressure_safe: preserve,
                    require_shrink: false,
                })
            );
        }

        // Aggressive* (block-local CSE only): skipped under Selective, pressure_safe under Auto
        // even when preserve_vgpr_pressure is false and native_vgprs < 80.
        for preserve in [false, true] {
            let agg = DxcOptModuleStats {
                reachable_blocks: 16,
                bitcode_bytes: 8192,
                native_vgprs: Some(56),
                preserve_vgpr_pressure: preserve,
                forbid_cross_block_cse: true,
            };
            assert_eq!(plan_optimization(DxcOptMode::Selective, agg), None);
            assert_eq!(
                plan_optimization(DxcOptMode::Auto, agg),
                Some(DxcOptPlan {
                    pressure_safe: true,
                    require_shrink: false,
                })
            );
            assert_eq!(
                plan_optimization(DxcOptMode::All, agg),
                Some(DxcOptPlan {
                    pressure_safe: preserve,
                    require_shrink: false,
                })
            );
        }

        // >= 88 VGPRs (including 112+ and 128 VGPR compute shaders with OptProfile::Auto where
        // preserve_vgpr_pressure == false): skipped under Selective, optimized with
        // PRESSURE_SAFE_PASSES (no -licm) across all block counts under Auto.
        for blocks in [8, 23, 64] {
            for vgprs in [88, 96, 111, 112, 128, 144] {
                for preserve in [false, true] {
                    let s = DxcOptModuleStats {
                        reachable_blocks: blocks,
                        bitcode_bytes: 16384,
                        native_vgprs: Some(vgprs),
                        preserve_vgpr_pressure: preserve,
                        forbid_cross_block_cse: false,
                    };
                    assert_eq!(plan_optimization(DxcOptMode::Selective, s), None);
                    assert_eq!(
                        plan_optimization(DxcOptMode::Auto, s),
                        Some(DxcOptPlan {
                            pressure_safe: true,
                            require_shrink: false,
                        })
                    );
                    assert_eq!(
                        plan_optimization(DxcOptMode::All, s),
                        Some(DxcOptPlan {
                            pressure_safe: preserve,
                            require_shrink: false,
                        })
                    );
                }
            }
        }
    }

    #[test]
    fn shrink_guard_rejects_net_negative_bitcode_growth() {
        let auto_plan = DxcOptPlan {
            pressure_safe: true,
            require_shrink: true,
        };
        let all_plan = DxcOptPlan {
            pressure_safe: true,
            require_shrink: false,
        };
        assert!(!accepts_optimized_len(auto_plan, 10_000, 10_180));
        assert!(!accepts_optimized_len(auto_plan, 10_000, 10_120));
        assert!(!accepts_optimized_len(auto_plan, 10_000, 10_000));
        assert!(!accepts_optimized_len(auto_plan, 10_000, 9_998));
        assert!(accepts_optimized_len(auto_plan, 10_000, 9_468));
        assert!(accepts_optimized_len(all_plan, 10_000, 10_180));
    }

    #[test]
    fn reachable_block_count_excludes_dead_arena_blocks() {
        let mut m = Module::default();
        let blocks: Vec<usize> = (0..30).map(|_| m.new_block()).collect();
        let one = m.i32(1);
        let cond = m.cmp(blocks[1], pred::EQ, one, one);
        m.terminate(blocks[0], Term::Br(blocks[1]));
        m.terminate(blocks[1], Term::CondBr(cond, blocks[2], blocks[3]));
        m.terminate(blocks[2], Term::Br(blocks[1]));
        m.terminate(blocks[3], Term::Ret);
        for &dead in &blocks[4..] {
            m.terminate(dead, Term::Ret);
        }
        assert_eq!(m.block_count(), 30);
        assert_eq!(reachable_block_count(&m), 4);
    }

    #[test]
    fn cache_identity_isolates_dll_presence_mode_and_version() {
        let off = DxcOptCacheIdentity::OFF;
        let auto_v1 = DxcOptCacheIdentity {
            effective_mode: DxcOptMode::Auto,
            dll_size: 14_722_664,
            pass_count: 146,
            pe_head_digest: [0x3a; 32],
        };
        let all_v1 = DxcOptCacheIdentity {
            effective_mode: DxcOptMode::All,
            ..auto_v1
        };
        let auto_v2 = DxcOptCacheIdentity {
            pe_head_digest: [0x7c; 32],
            ..auto_v1
        };
        let keys = [
            off.digest(),
            auto_v1.digest(),
            all_v1.digest(),
            auto_v2.digest(),
        ];
        for i in 0..keys.len() {
            for j in (i + 1)..keys.len() {
                assert_ne!(keys[i], keys[j]);
            }
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::emit::bitcode::{Attr, Bin, Term, pred};
    use crate::emit::shader::Shader;
    use crate::emit::validator::Validator;
    use crate::{Container, DxilProgram, FourCC};

    fn sample_shader_container(k1: u32, k2: u32) -> Vec<u8> {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let i32t = s.t.i32;
        let zero = s.m.i32(0);
        let tid = s.op(b, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero]);
        let c1 = s.m.i32(k1);
        let c2 = s.m.i32(k2);
        let csum = s.m.i32(k1 + k2);
        let a = s.m.bin(b, Bin::Add, tid, c1);
        let c = s.m.bin(b, Bin::Add, a, c2);
        let d = s.m.bin(b, Bin::Sub, c, csum);
        let h = s.root_uav_handle(0);
        let u = s.m.undef(i32t);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        let void = s.t.void;
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[h, zero, u, d, u, u, u, mask, align],
        );
        s.m.terminate(b, Term::Ret);
        s.finish()
    }

    fn multiblock_diamond_shader_container(diamonds: u32) -> Vec<u8> {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        s.m.set_native_vgprs(48);
        let i32t = s.t.i32;
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let mut cur = s.entry;
        let mut acc = s.op(cur, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero]);
        for step in 0..diamonds {
            let left = s.m.new_block();
            let right = s.m.new_block();
            let join = s.m.new_block();
            let sh = s.m.i32(step & 15);
            let shifted = s.m.bin(cur, Bin::LShr, acc, sh);
            let bit = s.m.bin(cur, Bin::And, shifted, one);
            let cond = s.m.cmp(cur, pred::EQ, bit, zero);
            s.m.terminate(cur, Term::CondBr(cond, left, right));

            let k1 = s.m.i32(step * 3 + 5);
            let k2 = s.m.i32(step * 7 + 11);
            let l1 = s.m.bin(left, Bin::Add, acc, k1);
            let l2 = s.m.bin(left, Bin::Add, l1, k2);
            s.m.terminate(left, Term::Br(join));

            let r1 = s.m.bin(right, Bin::Add, acc, k2);
            let r2 = s.m.bin(right, Bin::Add, r1, k1);
            s.m.terminate(right, Term::Br(join));

            let phi = s.m.phi(join, i32t);
            s.m.set_phi(phi, vec![(l2, left), (r2, right)]);
            acc = phi;
            cur = join;
        }
        let h = s.root_uav_handle(0);
        let u = s.m.undef(i32t);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        let void = s.t.void;
        s.op(
            cur,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[h, zero, u, acc, u, u, u, mask, align],
        );
        s.m.terminate(cur, Term::Ret);
        s.finish()
    }

    fn rebuild_dxil_container(raw_container: &[u8], opt_bc: &[u8]) -> Vec<u8> {
        let parsed = Container::parse(raw_container).expect("parse container");
        let dxil_part = parsed.part(FourCC::DXIL).expect("DXIL part").data;
        let mut new_dxil = Vec::with_capacity(24 + opt_bc.len());
        new_dxil.extend_from_slice(&dxil_part[..4]);
        new_dxil.extend((((24 + opt_bc.len()) / 4) as u32).to_le_bytes());
        new_dxil.extend(b"DXIL");
        new_dxil.extend(0x106u32.to_le_bytes());
        new_dxil.extend(16u32.to_le_bytes());
        new_dxil.extend((opt_bc.len() as u32).to_le_bytes());
        new_dxil.extend(opt_bc);

        let parts: Vec<([u8; 4], Vec<u8>)> = parsed
            .parts
            .iter()
            .map(|p| {
                if p.fourcc == FourCC::DXIL {
                    (p.fourcc.0, new_dxil.clone())
                } else {
                    (p.fourcc.0, p.data.to_vec())
                }
            })
            .collect();
        let part_refs: Vec<(&[u8; 4], &[u8])> =
            parts.iter().map(|(t, d)| (t, d.as_slice())).collect();
        crate::emit::container::build(&part_refs)
    }

    #[test]
    fn dxc_optimizer_produces_valid_dxil_and_simplifies_ir() {
        let Some(opt_path) = DxcOptimizer::default_path() else {
            return;
        };
        let mut opt = DxcOptimizer::load(Some(&opt_path)).expect("load IDxcOptimizer");
        assert!(opt.available_pass_count().expect("pass count") > 0);

        let raw_container = sample_shader_container(5, 7);
        let parsed = Container::parse(&raw_container).expect("parse container");
        let dxil_part = parsed.part(FourCC::DXIL).expect("DXIL part").data;
        let prog = DxilProgram::parse(dxil_part).expect("parse DXIL program");

        let opt_bc = opt
            .optimize(prog.bitcode, DEFAULT_PASSES)
            .expect("IDxcOptimizer::optimize");
        assert!(opt_bc.starts_with(&[0x42, 0x43, 0xC0, 0xDE]));
        assert_eq!(opt_bc.len() % 4, 0);

        let mut rebuilt = rebuild_dxil_container(&raw_container, &opt_bc);
        if let Some(val_path) = Validator::default_path() {
            let mut val = Validator::load(Some(&val_path)).expect("load Validator");
            val.validate(&mut rebuilt)
                .expect("optimized DXIL must pass dxil.dll validation");
        }
    }

    #[test]
    fn dxc_optimizer_runs_lock_free_across_threads() {
        if DxcOptimizer::default_path().is_none() {
            return;
        }
        let containers: Vec<Vec<u8>> = (1..=8u32)
            .map(|i| sample_shader_container(i * 3, i * 5))
            .collect();
        let handles: Vec<_> = (0..4usize)
            .map(|t| {
                let batch = containers.clone();
                std::thread::spawn(move || {
                    let mut outputs = Vec::with_capacity(batch.len());
                    for raw in &batch {
                        let parsed = Container::parse(raw).expect("parse container");
                        let dxil_part = parsed.part(FourCC::DXIL).expect("DXIL part").data;
                        let prog = DxilProgram::parse(dxil_part).expect("parse DXIL program");
                        let opt_bc = optimize_bitcode(prog.bitcode).unwrap_or_else(|| {
                            panic!("thread {t}: optimize_bitcode returned None")
                        });
                        assert!(opt_bc.starts_with(&[0x42, 0x43, 0xC0, 0xDE]));
                        outputs.push(rebuild_dxil_container(raw, &opt_bc));
                    }
                    outputs
                })
            })
            .collect();
        let val_path = Validator::default_path();
        let mut val = val_path
            .as_deref()
            .and_then(|p| Validator::load(Some(p)).ok());
        for h in handles {
            let batch = h.join().expect("worker thread must not panic");
            for mut container in batch {
                if let Some(v) = val.as_mut() {
                    v.validate(&mut container)
                        .expect("thread-local optimized DXIL must validate");
                }
            }
        }
    }

    #[test]
    fn dxc_optimizer_pressure_safe_passes_omit_licm_and_validate() {
        assert!(DEFAULT_PASSES.contains(&"-licm"));
        assert!(!PRESSURE_SAFE_PASSES.contains(&"-licm"));
        assert!(PRESSURE_SAFE_PASSES.contains(&"-early-cse"));
        assert!(PRESSURE_SAFE_PASSES.contains(&"-gvn"));

        if DxcOptimizer::default_path().is_none() {
            return;
        }

        let raw_container = sample_shader_container(11, 29);
        let parsed = Container::parse(&raw_container).expect("parse container");
        let dxil_part = parsed.part(FourCC::DXIL).expect("DXIL part").data;
        let prog = DxilProgram::parse(dxil_part).expect("parse DXIL program");

        let pressure_bc =
            optimize_bitcode_for_pressure(prog.bitcode, true).expect("pressure-safe passes");
        assert!(pressure_bc.starts_with(&[0x42, 0x43, 0xC0, 0xDE]));
        assert_eq!(pressure_bc.len() % 4, 0);

        let mut rebuilt = rebuild_dxil_container(&raw_container, &pressure_bc);
        if let Some(val_path) = Validator::default_path() {
            let mut val = Validator::load(Some(&val_path)).expect("load Validator");
            val.validate(&mut rebuilt)
                .expect("pressure-safe optimized DXIL must pass dxil.dll validation");
        }
    }

    #[test]
    fn auto_optimizes_all_and_selective_skips_single_block() {
        if !dxc_opt_available() {
            return;
        }
        // 1-block shader: Selective skips it (identical to Off), while Auto optimizes it.
        let single_off = with_test_dxc_opt_mode(DxcOptMode::Off, || sample_shader_container(5, 7));
        let single_sel =
            with_test_dxc_opt_mode(DxcOptMode::Selective, || sample_shader_container(5, 7));
        assert_eq!(single_off, single_sel);

        let mut single_auto =
            with_test_dxc_opt_mode(DxcOptMode::Auto, || sample_shader_container(5, 7));
        let single_all =
            with_test_dxc_opt_mode(DxcOptMode::All, || sample_shader_container(5, 7));
        assert_eq!(single_auto, single_all);

        // 10-diamond shader (1 + 10 * 3 = 31 reachable blocks >= 24, 48 VGPRs < 88):
        // Both Auto and Selective run IDxcOptimizer, collapse the associative diamonds,
        // shrink DXIL, and pass dxil.dll validation.
        let multi_off =
            with_test_dxc_opt_mode(DxcOptMode::Off, || multiblock_diamond_shader_container(10));
        let mut multi_auto =
            with_test_dxc_opt_mode(DxcOptMode::Auto, || multiblock_diamond_shader_container(10));
        let mut multi_sel = with_test_dxc_opt_mode(DxcOptMode::Selective, || {
            multiblock_diamond_shader_container(10)
        });
        assert!(
            multi_auto.len() < multi_off.len(),
            "Auto mode must shrink 31-block diamond container ({} vs {} bytes)",
            multi_auto.len(),
            multi_off.len()
        );
        assert_eq!(multi_auto, multi_sel);
        if let Some(val_path) = Validator::default_path() {
            let mut val = Validator::load(Some(&val_path)).expect("load Validator");
            val.validate(&mut single_auto)
                .expect("Auto-optimized single-block DXIL must pass dxil.dll validation");
            val.validate(&mut multi_auto)
                .expect("Auto-optimized multi-block DXIL must pass dxil.dll validation");
            val.validate(&mut multi_sel)
                .expect("Selective-optimized multi-block DXIL must pass dxil.dll validation");
        }
    }

    fn loop_hoist_candidate_container(native_vgprs: u32) -> Vec<u8> {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        s.m.set_native_vgprs(native_vgprs);
        let i32t = s.t.i32;
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let eight = s.m.i32(8);
        let entry = s.entry;
        let loop_hdr = s.m.new_block();
        let exit = s.m.new_block();

        let tid = s.op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero]);
        let tid_y = s.op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[one]);
        let bound = s.m.bin(entry, Bin::Or, tid_y, eight);
        let enter_loop = s.m.cmp(entry, pred::IUGT, tid, zero);
        let uav = s.root_uav_handle(0);
        s.m.terminate(entry, Term::CondBr(enter_loop, loop_hdr, exit));

        let idx = s.m.phi(loop_hdr, i32t);
        let acc = s.m.phi(loop_hdr, i32t);
        // Pure loop-invariant ALU chain inside `loop_hdr` behind a conditional loop
        // guard: DEFAULT_PASSES (`-licm`) splits a preheader and hoists this chain out
        // of `loop_hdr`, whereas PRESSURE_SAFE_PASSES omits `-licm` and keeps it in place.
        let mut inv = s.m.bin(loop_hdr, Bin::Add, tid, eight);
        for step in 0..4u32 {
            let k = s.m.i32(step * 17 + 3);
            let t1 = s.m.bin(loop_hdr, Bin::Xor, inv, k);
            inv = s.m.bin(
                loop_hdr,
                Bin::Add,
                t1,
                if step & 1 == 0 { tid } else { tid_y },
            );
        }
        let next_acc = s.m.bin(loop_hdr, Bin::Add, acc, inv);
        let next_idx = s.m.bin(loop_hdr, Bin::Add, idx, one);
        s.m.set_phi(idx, vec![(zero, entry), (next_idx, loop_hdr)]);
        s.m.set_phi(acc, vec![(zero, entry), (next_acc, loop_hdr)]);
        let again = s.m.cmp(loop_hdr, pred::IULT, next_idx, bound);
        s.m.terminate(loop_hdr, Term::CondBr(again, loop_hdr, exit));

        let out_val = s.m.phi(exit, i32t);
        s.m.set_phi(out_val, vec![(zero, entry), (next_acc, loop_hdr)]);
        let u = s.m.undef(i32t);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        let void = s.t.void;
        s.op(
            exit,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[uav, zero, u, out_val, u, u, u, mask, align],
        );
        s.m.terminate(exit, Term::Ret);
        s.finish()
    }

    #[test]
    fn auto_omits_licm_on_high_vgpr_and_aggressive_profiles_while_all_hoists() {
        if !dxc_opt_available() {
            return;
        }
        // 128 VGPRs with preserve_vgpr_pressure == false (matching OptProfile::Auto on
        // compute e5008781a83e9e6d): Auto must select PRESSURE_SAFE_PASSES (no -licm),
        // while All forces DEFAULT_PASSES (with -licm).
        let raw_128 =
            with_test_dxc_opt_mode(DxcOptMode::Off, || loop_hoist_candidate_container(128));
        let parsed_raw = Container::parse(&raw_128).expect("parse raw");
        let raw_bc = DxilProgram::parse(parsed_raw.part(FourCC::DXIL).unwrap().data)
            .expect("parse raw dxil")
            .bitcode;
        let expected_pressure_bc =
            optimize_bitcode_for_pressure(raw_bc, true).expect("pressure-safe");
        let expected_default_bc =
            optimize_bitcode_for_pressure(raw_bc, false).expect("default passes");
        assert_ne!(
            expected_pressure_bc, expected_default_bc,
            "-licm must distinguish DEFAULT_PASSES from PRESSURE_SAFE_PASSES on loop-invariant body"
        );

        let mut auto_128 =
            with_test_dxc_opt_mode(DxcOptMode::Auto, || loop_hoist_candidate_container(128));
        let mut all_128 =
            with_test_dxc_opt_mode(DxcOptMode::All, || loop_hoist_candidate_container(128));
        assert_eq!(
            auto_128,
            rebuild_dxil_container(&raw_128, &expected_pressure_bc)
        );
        assert_eq!(
            all_128,
            rebuild_dxil_container(&raw_128, &expected_default_bc)
        );

        // 48 VGPRs under an Aggressive* profile (`0x6bb493a39685ddcc` -> AggressiveRemat):
        // optimize_emitted_module passes forbid_cross_block_cse = true in Auto mode,
        // selecting PRESSURE_SAFE_PASSES even on a Module whose preserve_vgpr_pressure is false.
        let mut synth_mod = super::super::bitcode::Module::default();
        synth_mod.set_native_vgprs(48);
        assert!(!synth_mod.preserve_vgpr_pressure);
        let agg_guard = crate::emit::by_hash::enter_hash(0x6bb4_93a3_9685_ddcc);
        let agg_opt_bc = with_test_dxc_opt_mode(DxcOptMode::Auto, || {
            optimize_emitted_module(&synth_mod, raw_bc).expect("Auto on Aggressive profile")
        });
        let mut auto_48_container =
            with_test_dxc_opt_mode(DxcOptMode::Auto, || loop_hoist_candidate_container(48));
        drop(agg_guard);
        assert_eq!(agg_opt_bc, expected_pressure_bc);

        if let Some(val_path) = Validator::default_path() {
            let mut val = Validator::load(Some(&val_path)).expect("load Validator");
            val.validate(&mut auto_128)
                .expect("Auto pressure-safe 128-VGPR DXIL must validate");
            val.validate(&mut all_128)
                .expect("All default-pass 128-VGPR DXIL must validate");
            val.validate(&mut auto_48_container)
                .expect("Auto Aggressive-profile DXIL must validate");
        }
    }
}
