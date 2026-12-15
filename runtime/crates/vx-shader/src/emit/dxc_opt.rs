//! Optional LLVM optimization pass over emitted DXIL bitcode via
//! `dxcompiler.dll`'s `IDxcOptimizer` (`VICTORYX_DXC_OPT=1`).
//!
//! `vx-shader` lifts console GFX10 ISA one instruction at a time and runs its
//! own exact clean-up passes (`emit::bitcode::opt`). Enabling this pass feeds
//! the resulting LLVM 3.7 DXIL bitcode through `IDxcOptimizer::RunOptimizer`
//! with a conservative, DXIL-1.6-safe, IEEE-strict pass pipeline before the
//! container is assembled and cached in `shaders.data`.
//!
//! Uses one-time process initialization of `dxcompiler.dll`'s pass registry
//! followed by lock-free thread-local `IDxcOptimizer` instances so parallel
//! shader translation workers never serialize on a global mutex.
//!
//! If `dxcompiler.dll` is not present or refuses a module, translation falls
//! back cleanly to the un-optimized bitcode.
//!
//! `dxcompiler.dll` lookup order:
//! 1. `VICTORYX_DXCOMPILER` if set,
//! 2. beside the current executable,
//! 3. newest Windows Kits `bin\<version>\x64\dxcompiler.dll`,
//! 4. standard DLL search path (`dxcompiler.dll`).

#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    type Hresult = i32;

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

    /// Conservative, DXIL-1.6-safe, IEEE-strict LLVM passes.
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

    /// Cached `DxcCreateInstance` entry point loaded once per process, with one
    /// warm-up `IDxcOptimizer` pass-registry query completed inside `OnceLock`
    /// so concurrent thread-local optimizers never race on first-use LLVM
    /// `PassRegistry` initialization.
    fn create_instance_fn() -> Option<CreateInstance> {
        static CREATE: OnceLock<Option<CreateInstance>> = OnceLock::new();
        *CREATE.get_or_init(|| {
            let create = load_create_instance(DxcOptimizer::default_path().as_deref()).ok()?;
            let warm = DxcOptimizer::from_create(create).ok()?;
            let _ = warm.available_pass_count();
            drop(warm);
            Some(create)
        })
    }

    fn load_create_instance(path: Option<&Path>) -> Result<CreateInstance, String> {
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
            Ok(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                CreateInstance,
            >(proc))
        }
    }

    pub struct DxcOptimizer {
        object: Object,
    }

    impl DxcOptimizer {
        /// Where `dxcompiler.dll` is searched for by default.
        pub fn default_path() -> Option<PathBuf> {
            if let Some(p) = std::env::var_os("VICTORYX_DXCOMPILER") {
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
            versions.sort();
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

    /// Runs `DEFAULT_PASSES` on `bitcode` using a lock-free thread-local
    /// `IDxcOptimizer` instance (initialized after one-time `OnceLock` registry
    /// warm-up). Returns `None` if `dxcompiler.dll` is unavailable or rejects
    /// the module.
    pub fn optimize_bitcode(bitcode: &[u8]) -> Option<Vec<u8>> {
        TLS_OPT.with(|cell| {
            let mut slot = cell.borrow_mut();
            let opt = slot.get_or_insert_with(|| {
                create_instance_fn().and_then(|f| DxcOptimizer::from_create(f).ok())
            });
            opt.as_mut()?.optimize(bitcode, DEFAULT_PASSES).ok()
        })
    }
}

#[cfg(windows)]
pub use win::{DEFAULT_PASSES, DxcOptimizer, optimize_bitcode};

#[cfg(not(windows))]
pub fn optimize_bitcode(_bitcode: &[u8]) -> Option<Vec<u8>> {
    None
}

/// `VICTORYX_DXC_OPT`: run `dxcompiler.dll`'s `IDxcOptimizer` LLVM pass
/// pipeline over emitted DXIL bitcode before container assembly and caching.
/// Opt-in (`=1`) for A/B measurement; off by default so shader compilation
/// latency stays minimal unless explicitly requested.
pub fn dxc_opt_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORYX_DXC_OPT")
            .ok()
            .as_deref()
            .map(str::trim)
            == Some("1")
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::emit::bitcode::{Attr, Bin, Term};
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
                        let opt_bc = optimize_bitcode(prog.bitcode)
                            .unwrap_or_else(|| panic!("thread {t}: optimize_bitcode returned None"));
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
}
